//! `/JPXDecode` (ISO 32000-1 §7.4.9, ISO/IEC 15444-1) through the
//! pure-Rust `hayro-jpeg2000` crate: raw codestreams (`FF 4F FF 51`)
//! and JP2 containers, any bit depth (scaled to 8 bits by the
//! decoder), palettes resolved, channel definitions applied.
//!
//! PDF semantics layered on top (§7.4.9, Table 1 note on JPX):
//! * `/Width`/`/Height` must equal the codestream's size;
//! * `/BitsPerComponent` is ignored — the decoder delivers 8 bits;
//! * `/ColorSpace`, when present, overrides the codestream's and must
//!   have the codestream's channel count; when absent the codestream's
//!   enumerated space (Gray / sRGB / CMYK) is used, an ICC profile
//!   falls back to the device space with the same channel count and is
//!   reported as an approximation;
//! * with an `/Indexed` `/ColorSpace` the component values are its
//!   indices: a JP2 palette is not applied (the PDF's lookup table is
//!   used instead) and samples of fewer than 8 bits are not scaled;
//! * `/Decode` is ignored (the default range applies);
//! * an alpha channel is used only when `/SMaskInData` is 1 (straight)
//!   or 2 (premultiplied — undone); with 0 it is dropped.
//!
//! Safety: the crate is `#![forbid(unsafe_code)]`; the dimensions are
//! checked against `max_image_dimension` / `max_image_total_samples` /
//! `max_image_bytes` and the output against what is left of
//! `max_total_decoded_bytes` *before* decoding, and the decoded buffer
//! length is verified against them afterwards. The decoder's own
//! working memory (tiles, wavelet planes) is not bounded by these: only
//! its output is.

use crate::error::Error;
use crate::limits::Limits;

/// The colour interpretation the codestream declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JpxSpace {
    Gray,
    Rgb,
    Cmyk,
    /// An embedded ICC profile with `n` channels (not evaluated).
    Icc(u8),
    /// No usable declaration; `n` channels.
    Unknown(u8),
}

/// A decoded JPX image: 8-bit colour samples, interleaved per pixel,
/// plus the alpha plane when the codestream carries one.
pub(crate) struct JpxImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) ncomps: usize,
    pub(crate) space: JpxSpace,
    pub(crate) samples: Vec<u8>,
    pub(crate) alpha: Option<Vec<u8>>,
}

/// `budget` is asked, before the decode, whether its output — the
/// colour samples and the alpha plane, `width × height × (components +
/// alpha)` bytes, the size checked afterwards — fits in what is left of
/// the operation's decoded-bytes budget; the caller charges it once the
/// decode has succeeded. With `indices` (an `/Indexed` colour space)
/// one channel of palette indices is delivered, unscaled. A JP2 palette
/// is then not applied, and its file's channel definitions are not
/// read for an alpha channel: a palette image with a second component
/// is refused (its decoded size is not one channel's).
pub(crate) fn decode(
    data: &[u8],
    limits: &Limits,
    indices: bool,
    budget: &dyn Fn(u64) -> Result<(), Error>,
) -> Result<JpxImage, Error> {
    let settings = hayro_jpeg2000::DecodeSettings {
        resolve_palette_indices: !indices,
        ..Default::default()
    };
    let image = hayro_jpeg2000::Image::new(data, &settings)
        .map_err(|e| Error::Parse(format!("JPXDecode: {e:?}")))?;
    let depth = image.original_bit_depth();
    if indices && !(1..=8).contains(&depth) {
        return Err(Error::Unsupported {
            feature: "JPX colour space",
            detail: format!("{depth}-bit indices of an /Indexed colour space"),
        });
    }
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err(Error::Structure("JPXDecode: empty image".into()));
    }
    if width > limits.max_image_dimension || height > limits.max_image_dimension {
        return Err(Error::LimitExceeded {
            limit: "max_image_dimension",
            max: limits.max_image_dimension as u64,
        });
    }
    let samples = width as u64 * height as u64;
    if samples > limits.max_image_total_samples {
        return Err(Error::LimitExceeded {
            limit: "max_image_total_samples",
            max: limits.max_image_total_samples,
        });
    }
    let space = match image.color_space() {
        hayro_jpeg2000::ColorSpace::Gray => JpxSpace::Gray,
        hayro_jpeg2000::ColorSpace::RGB => JpxSpace::Rgb,
        hayro_jpeg2000::ColorSpace::CMYK => JpxSpace::Cmyk,
        hayro_jpeg2000::ColorSpace::Icc { num_channels, .. } => JpxSpace::Icc(*num_channels),
        hayro_jpeg2000::ColorSpace::Unknown { num_channels } => JpxSpace::Unknown(*num_channels),
    };
    let ncomps = image.color_space().num_channels() as usize;
    let has_alpha = image.has_alpha();
    let channels = ncomps + usize::from(has_alpha);
    let out_bytes = samples
        .checked_mul(channels as u64)
        .filter(|&n| ncomps != 0 && n <= limits.max_image_bytes)
        .ok_or(Error::LimitExceeded {
            limit: "max_image_bytes",
            max: limits.max_image_bytes,
        })?;
    budget(out_bytes)?;
    let mut ctx = hayro_jpeg2000::DecoderContext::default();
    let decoded = image
        .decode(&mut ctx)
        .map_err(|e| Error::Parse(format!("JPXDecode: {e:?}")))?;
    let buf = decoded
        .data_u8()
        .map_err(|e| Error::Parse(format!("JPXDecode: {e:?}")))?;
    let expect = samples as usize * channels;
    if buf.len() != expect {
        return Err(Error::Parse(format!(
            "JPXDecode: decoded {} bytes for {width}x{height}x{channels}, expected {expect}",
            buf.len()
        )));
    }
    let (mut samples_out, alpha) = if has_alpha {
        let mut colour = Vec::with_capacity(samples as usize * ncomps);
        let mut alpha = Vec::with_capacity(samples as usize);
        for px in buf.chunks_exact(channels) {
            colour.extend_from_slice(&px[..ncomps]);
            alpha.push(px[ncomps]);
        }
        (colour, Some(alpha))
    } else {
        (buf, None)
    };
    if indices && depth < 8 {
        // The decoder scaled each colour value to 8 bits (`v × 255 /
        // (2^d − 1)`, rounded): a step of at least 2, so rounding back is
        // exact. The alpha plane keeps its scale.
        let max = ((1u32 << depth) - 1) as f32;
        for v in &mut samples_out {
            *v = (*v as f32 * max / 255.0).round() as u8;
        }
    }
    Ok(JpxImage {
        width,
        height,
        ncomps,
        space,
        samples: samples_out,
        alpha,
    })
}
