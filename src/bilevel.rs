//! Bilevel image filters: `/JBIG2Decode` (ISO 32000-1 §7.4.7, ITU-T
//! T.88) and `/CCITTFaxDecode` (§7.4.6, ITU-T T.4/T.6), decoded through
//! the pure-Rust `hayro-jbig2` / `hayro-ccitt` crates into packed
//! 1-bit-per-component rows that the image pipeline then treats like
//! any other 1 bpc `DeviceGray` or stencil-mask data.
//!
//! Output convention (what the PDF filters are specified to deliver):
//! a **0 bit is black**. JBIG2 itself codes black as 1, so the filter
//! inverts (§7.4.7: "1 bits shall be interpreted as black" *in the
//! encoded data*, and the filter "shall produce" `DeviceGray`-style
//! samples); CCITT follows `/BlackIs1` (default `false` → 0 = black).
//! `/Decode [1 0]` and `/ImageMask` then apply to these samples exactly
//! as they would to raw 1 bpc data.
//!
//! Safety: both crates are `#![forbid(unsafe_code)]`; JBIG2 bitmaps are
//! bounded to 2²² pixels a side and the decoder's working memory to
//! `max_total_decoded_bytes`. On top of that the page bitmap here is
//! allocated only after `/Width` × `/Height` pass the
//! `max_image_dimension` / `max_image_total_samples` / `max_image_bytes`
//! limits, the JBIG2 page size must equal the dictionary's, every pixel
//! write is clipped to the buffer, and a stream that does not deliver
//! every row fails rather than yielding a partial image.
//!
//! Both decoders run in their strict modes: data that violates T.4 /
//! T.6 / T.88 (a damaged CCITT row, a run past the row's end, a reserved
//! JBIG2 flag) is an error, never decoded into a guess — image redaction
//! rewrites these samples, and the readers repair damaged data each in
//! their own way.

use crate::error::Error;
use crate::limits::Limits;
use crate::object::{Dict, Object};

/// Packed MSB-first 1 bpc rows, `(width + 7) / 8` bytes each, initially
/// all 1 (white); decoders clear bits for black pixels. Writes beyond
/// the row or past the last row are ignored, never out of bounds.
struct PackedRows {
    width: u32,
    height: u32,
    row_bytes: usize,
    data: Vec<u8>,
    x: u32,
    y: u32,
}

impl PackedRows {
    fn new(width: u32, height: u32, limits: &Limits) -> Result<Self, Error> {
        if width == 0
            || height == 0
            || width > limits.max_image_dimension
            || height > limits.max_image_dimension
        {
            return Err(Error::LimitExceeded {
                limit: "max_image_dimension",
                max: limits.max_image_dimension as u64,
            });
        }
        if width as u64 * height as u64 > limits.max_image_total_samples {
            return Err(Error::LimitExceeded {
                limit: "max_image_total_samples",
                max: limits.max_image_total_samples,
            });
        }
        let row_bytes = (width as usize).div_ceil(8);
        let total = row_bytes as u64 * height as u64;
        if total > limits.max_image_bytes {
            return Err(Error::LimitExceeded {
                limit: "max_image_bytes",
                max: limits.max_image_bytes,
            });
        }
        Ok(Self {
            width,
            height,
            row_bytes,
            data: vec![0xFF; total as usize],
            x: 0,
            y: 0,
        })
    }

    /// Clear `count` bits starting at the cursor (black run), clipped
    /// to the current row, then advance.
    fn black(&mut self, count: u32) {
        if self.y < self.height && self.x < self.width {
            let x0 = self.x as usize;
            let x1 = (self.x.saturating_add(count)).min(self.width) as usize;
            let row = &mut self.data[self.y as usize * self.row_bytes..][..self.row_bytes];
            let (b0, b1) = (x0 / 8, x1 / 8);
            if b0 == b1 {
                let mask = (0xFFu16 >> (x0 % 8)) as u8 & !((0xFFu16 >> (x1 % 8)) as u8);
                row[b0] &= !mask;
            } else {
                row[b0] &= !((0xFFu16 >> (x0 % 8)) as u8);
                for b in row.iter_mut().take(b1).skip(b0 + 1) {
                    *b = 0;
                }
                if b1 < self.row_bytes {
                    row[b1] &= (0xFFu16 >> (x1 % 8)) as u8;
                }
            }
        }
        self.x = self.x.saturating_add(count);
    }

    fn white(&mut self, count: u32) {
        self.x = self.x.saturating_add(count);
    }

    fn next_line(&mut self) {
        self.y = self.y.saturating_add(1);
        self.x = 0;
    }
}

impl hayro_ccitt::Decoder for PackedRows {
    /// A row as the ascending positions where its colour changes,
    /// starting from white.
    fn push_row(&mut self, changes: &[u32]) {
        let mut black = false;
        for &at in changes {
            let count = at.saturating_sub(self.x);
            if black {
                self.black(count);
            } else {
                self.white(count);
            }
            black = !black;
        }
        if black {
            self.black(self.width.saturating_sub(self.x));
        }
        PackedRows::next_line(self);
    }
}

/// `/JBIG2Decode`: `data` is the PDF-embedded segment sequence (Annex
/// D.3 of T.88), `globals` the decoded `/JBIG2Globals` stream. Returns
/// `width × height` packed rows with 0 = black.
pub(crate) fn jbig2_decode(
    data: &[u8],
    globals: Option<&[u8]>,
    width: u32,
    height: u32,
    limits: &Limits,
) -> Result<Vec<u8>, Error> {
    let settings = jbig2_settings(limits);
    let globals = jbig2_globals(globals, &settings, limits)?;
    let mut file = None;
    let image = jbig2_page(data, globals.as_ref(), &settings, &mut file, limits)?;
    if image.width() != width || image.height() != height {
        return Err(Error::Structure(format!(
            "JBIG2 page is {}x{} but the image dictionary says {width}x{height}",
            image.width(),
            image.height()
        )));
    }
    jbig2_rows(&image, limits)
}

/// A JBIG2 page's width and height.
type PageSize = (u32, u32);

/// [`jbig2_decode`] for recovery mode (R4): a page of another size than
/// the dictionary's is decoded at its own size, and its packed rows are
/// read, in order, as `height` rows of `width` pixels — as Poppler and
/// MuPDF read it. Also returns the page's size when it differed. Too few
/// rows' worth of data is an error (the readers pad differently). Not
/// for image redaction, which edits samples by the dictionary's
/// geometry and keeps refusing a mismatch.
pub(crate) fn jbig2_decode_recovering(
    data: &[u8],
    globals: Option<&[u8]>,
    width: u32,
    height: u32,
    limits: &Limits,
) -> Result<(Vec<u8>, Option<PageSize>), Error> {
    let settings = jbig2_settings(limits);
    let globals = jbig2_globals(globals, &settings, limits)?;
    let mut file = None;
    let image = jbig2_page(data, globals.as_ref(), &settings, &mut file, limits)?;
    let page = (image.width(), image.height());
    if page == (width, height) {
        return Ok((jbig2_rows(&image, limits)?, None));
    }
    // A page whose width is not a whole number of bytes has padding
    // bits at each row's end, whose value the decoder does not establish
    // (readers fill them differently): read in rows of another width,
    // they would be drawn.
    if page.0 % 8 != 0 && width != page.0 {
        return Err(Error::Structure(format!(
            "JBIG2 page is {}x{} but the image dictionary says {width}x{height} \
             (rows of another width would read the page's row padding)",
            page.0, page.1
        )));
    }
    let mut rows = jbig2_rows(&image, limits)?;
    let need = u64::from(width)
        .div_ceil(8)
        .saturating_mul(u64::from(height));
    if (rows.len() as u64) < need {
        return Err(Error::Structure(format!(
            "JBIG2 page is {}x{} but the image dictionary says {width}x{height} \
             (too few samples for the dictionary's size)",
            page.0, page.1
        )));
    }
    rows.truncate(need as usize);
    Ok((rows, Some(page)))
}

/// A JBIG2 decoder error: the decoder's memory limit is the decoded-bytes
/// limit, anything else is the data's fault.
fn jbig2_error(e: hayro_jbig2::DecodeError, limits: &Limits, what: &str) -> Error {
    match e {
        hayro_jbig2::DecodeError::MemoryLimitExceeded => Error::LimitExceeded {
            limit: "max_total_decoded_bytes",
            max: limits.max_total_decoded_bytes,
        },
        e => Error::Parse(format!("JBIG2Decode: {what}{e}")),
    }
}

/// The decoder's settings: data that violates T.88 is an error, never
/// decoded into a guess (as with CCITT). Decoding the globals and
/// decoding the page may each hold up to `max_total_decoded_bytes` of
/// working memory; that memory is not charged to the operation's
/// decoded-bytes budget (the page's rows are).
fn jbig2_settings(limits: &Limits) -> hayro_jbig2::DecodeSettings {
    hayro_jbig2::DecodeSettings {
        strict: true,
        memory_limit: Some(usize::try_from(limits.max_total_decoded_bytes).unwrap_or(usize::MAX)),
        cancel: None,
    }
}

/// The decoded `/JBIG2Globals` segments.
fn jbig2_globals(
    globals: Option<&[u8]>,
    settings: &hayro_jbig2::DecodeSettings,
    limits: &Limits,
) -> Result<Option<hayro_jbig2::Globals>, Error> {
    globals
        .map(|g| hayro_jbig2::Globals::new(g, settings))
        .transpose()
        .map_err(|e| jbig2_error(e, limits, "/JBIG2Globals: "))
}

/// The page `data` holds. `file` keeps a file-organisation stream's
/// parsed segments alive for the page that borrows them.
fn jbig2_page<'a>(
    data: &'a [u8],
    globals: Option<&'a hayro_jbig2::Globals>,
    settings: &hayro_jbig2::DecodeSettings,
    file: &'a mut Option<hayro_jbig2::File<'a>>,
    limits: &Limits,
) -> Result<hayro_jbig2::Page<'a>, Error> {
    // §7.4.7 says the embedded stream carries segments only, yet some
    // producers prepend the T.88 Annex D.4 file header (`97 4A 42 32 0D
    // 0A 1A 0A`). Its signature is unambiguous, so such a stream is read
    // in the file organisation instead of being refused as a bad segment.
    const FILE_HEADER: &[u8] = b"\x97JB2\r\n\x1a\n";
    let err = |e| jbig2_error(e, limits, "");
    if !data.starts_with(FILE_HEADER) {
        return hayro_jbig2::Page::new_embedded(data, globals, settings).map_err(err);
    }
    if globals.is_some() {
        return Err(Error::Structure(
            "JBIG2Decode: stream has a file header and /JBIG2Globals (the globals cannot be placed)".into(),
        ));
    }
    let f = file.insert(hayro_jbig2::File::new(data, settings).map_err(err)?);
    // One image is one page: which page of several to draw is not said.
    match f.page_count() {
        1 => Ok(f.page(0).expect("one page")),
        n => Err(Error::Structure(format!(
            "JBIG2Decode: stream in the file organisation has {n} pages, an image is one"
        ))),
    }
}

/// The page's packed rows (0 = black), all of them, within `limits`.
fn jbig2_rows(image: &hayro_jbig2::Page<'_>, limits: &Limits) -> Result<Vec<u8>, Error> {
    let (width, height) = (image.width(), image.height());
    // The limits are checked on the page's size before it is decoded.
    let mut rows = PackedRows::new(width, height, limits)?;
    let bitmap = image.decode().map_err(|e| jbig2_error(e, limits, ""))?;
    if (bitmap.width(), bitmap.height()) != (width, height) {
        return Err(Error::Parse(format!(
            "JBIG2Decode: page decoded as {}x{}, declared {width}x{height}",
            bitmap.width(),
            bitmap.height()
        )));
    }
    // Words of 32 pixels, the first in the most significant bit, black
    // as 1; bits past the width are unspecified and stay white here.
    for (y, words) in bitmap.rows().enumerate() {
        let row = &mut rows.data[y * rows.row_bytes..][..rows.row_bytes];
        for (i, b) in row.iter_mut().enumerate() {
            let black = words
                .get(i / 4)
                .map_or(0, |w| (w >> (24 - 8 * (i % 4))) as u8);
            *b = !black;
        }
        if width % 8 != 0 {
            if let Some(last) = row.last_mut() {
                *last |= 0xFF >> (width % 8);
            }
        }
    }
    Ok(rows.data)
}

/// `/CCITTFaxDecode` parameters (Table 11) with their defaults.
struct CcittParms {
    k: i64,
    columns: u32,
    rows: u32,
    black_is_1: bool,
    end_of_line: bool,
    byte_align: bool,
    end_of_block: bool,
}

fn ccitt_parms(parms: Option<&Dict>) -> Result<CcittParms, Error> {
    let int = |key: &[u8], default: i64| -> Result<i64, Error> {
        match parms.and_then(|p| p.get(key)) {
            None | Some(Object::Null) => Ok(default),
            Some(o) => o.as_i64().ok_or_else(|| {
                Error::Structure(format!(
                    "CCITTFaxDecode /{} is not an integer",
                    String::from_utf8_lossy(key)
                ))
            }),
        }
    };
    let flag = |key: &[u8], default: bool| -> Result<bool, Error> {
        match parms.and_then(|p| p.get(key)) {
            None | Some(Object::Null) => Ok(default),
            Some(o) => o.as_bool().ok_or_else(|| {
                Error::Structure(format!(
                    "CCITTFaxDecode /{} is not a boolean",
                    String::from_utf8_lossy(key)
                ))
            }),
        }
    };
    let columns = int(b"Columns", 1728)?;
    let rows = int(b"Rows", 0)?;
    let damaged = int(b"DamagedRowsBeforeError", 0)?;
    if columns <= 0 || columns > u32::MAX as i64 {
        return Err(Error::Structure(format!(
            "CCITTFaxDecode /Columns {columns} is out of range"
        )));
    }
    if rows < 0 || rows > u32::MAX as i64 {
        return Err(Error::Structure(format!(
            "CCITTFaxDecode /Rows {rows} is out of range"
        )));
    }
    if damaged < 0 {
        return Err(Error::Structure(format!(
            "CCITTFaxDecode /DamagedRowsBeforeError {damaged} is negative"
        )));
    }
    // `/DamagedRowsBeforeError` is a *tolerance*: how many damaged rows
    // a decoder may repair before it must report an error. This decoder
    // repairs none, so every damaged row is reported — never more
    // lenient than the file asked for.
    Ok(CcittParms {
        k: int(b"K", 0)?,
        columns: columns as u32,
        rows: rows as u32,
        black_is_1: flag(b"BlackIs1", false)?,
        end_of_line: flag(b"EndOfLine", false)?,
        byte_align: flag(b"EncodedByteAlign", false)?,
        end_of_block: flag(b"EndOfBlock", true)?,
    })
}

/// `/CCITTFaxDecode` into `width × height` packed rows following
/// `/BlackIs1` (default: 0 = black). `/Columns` must equal the image
/// width — the filter's rows *are* the image's rows — and the stream
/// must deliver every row; data after the last needed row is ignored.
pub(crate) fn ccitt_decode(
    data: &[u8],
    parms: Option<&Dict>,
    width: u32,
    height: u32,
    limits: &Limits,
) -> Result<Vec<u8>, Error> {
    ccitt_decode_measured(data, parms, width, height, limits, &mut 0)
}

/// [`ccitt_decode`], setting `decoded` to the bytes of the rows it
/// decoded (of the image's `height`), whether it succeeds or not: 0 when
/// it failed before decoding any row.
pub(crate) fn ccitt_decode_measured(
    data: &[u8],
    parms: Option<&Dict>,
    width: u32,
    height: u32,
    limits: &Limits,
    decoded: &mut u64,
) -> Result<Vec<u8>, Error> {
    *decoded = 0;
    let p = ccitt_parms(parms)?;
    if p.columns != width {
        return Err(Error::Structure(format!(
            "CCITTFaxDecode /Columns {} does not match the image /Width {width}",
            p.columns
        )));
    }
    let encoding = match p.k {
        k if k < 0 => hayro_ccitt::EncodingMode::Group4,
        0 => hayro_ccitt::EncodingMode::Group3_1D,
        _ => hayro_ccitt::EncodingMode::Group3_2D,
    };
    let rows_to_decode = if p.rows > 0 { p.rows } else { height };
    let mut rows = PackedRows::new(width, height, limits)?;
    let settings = hayro_ccitt::DecodeSettings {
        columns: width,
        rows: rows_to_decode,
        end_of_block: p.end_of_block,
        end_of_line: p.end_of_line,
        rows_are_byte_aligned: p.byte_align,
        encoding,
        // A damaged row is an error, not repaired (see
        // `/DamagedRowsBeforeError` in `ccitt_parms`).
        strict: true,
        cancel: None,
    };
    let result = hayro_ccitt::decode(data, &mut rows, &settings);
    *decoded = rows.y.min(height) as u64 * rows.row_bytes as u64;
    // A fault after every row the image needs has been delivered (e.g.
    // garbage past the EOFB, or /Rows larger than /Height) changes no
    // pixel; a fault before that would leave rows missing.
    if let Err(e) = result {
        if rows.y < height {
            return Err(Error::Parse(format!(
                "CCITTFaxDecode: {e} after {} of {height} rows",
                rows.y
            )));
        }
    }
    if rows.y < height {
        return Err(Error::Parse(format!(
            "CCITTFaxDecode: stream ended after {} of {height} rows",
            rows.y
        )));
    }
    if p.black_is_1 {
        for b in rows.data.iter_mut() {
            *b = !*b;
        }
    }
    Ok(rows.data)
}
