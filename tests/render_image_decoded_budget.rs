//! Decoded image samples count against `max_total_decoded_bytes`
//! (`Limits`: every stream an operation decodes), JPX ones included:
//! the decoder's output — colour samples and, when the codestream has
//! one, its alpha plane — is checked against what is left of the budget
//! before the decode and charged after it, or what the decode read when
//! that is more (a small JPX image's codestream is larger than its
//! samples); every decode is paid, a repeated one again (no image cache;
//! a DeviceCMYK group's two passes decode their images twice). Synthetic
//! documents only.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{extract_text, render_page, Document, Error, Limits, RenderOptions, TextOptions};

const RGB_J2K: &[u8] = b"\xff\x4f\xff\x51\x00\x2f\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x03\x07\x01\x01\x07\x01\x01\x07\x01\x01\xff\x52\x00\x0c\x00\x00\x00\x01\x01\x00\x04\x04\x00\x01\xff\x5c\x00\x04\x40\x40\xff\x64\x00\x25\x00\x01\x43\x72\x65\x61\x74\x65\x64\x20\x62\x79\x20\x4f\x70\x65\x6e\x4a\x50\x45\x47\x20\x76\x65\x72\x73\x69\x6f\x6e\x20\x32\x2e\x35\x2e\x34\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x29\x00\x01\xff\x93\xcf\xb4\x20\x11\x50\x49\x8a\x65\x20\x00\x05\xdf\x80\x28\x1c\xf2\xdb\xc7\x7f\xdf\x80\x28\x13\xff\x48\xe4\x23\xff\xd9";
const RGBA_JP2: &[u8] = b"\x00\x00\x00\x0c\x6a\x50\x20\x20\x0d\x0a\x87\x0a\x00\x00\x00\x14\x66\x74\x79\x70\x6a\x70\x32\x20\x00\x00\x00\x00\x6a\x70\x32\x20\x00\x00\x00\x2d\x6a\x70\x32\x68\x00\x00\x00\x16\x69\x68\x64\x72\x00\x00\x00\x04\x00\x00\x00\x04\x00\x04\x07\x07\x00\x00\x00\x00\x00\x0f\x63\x6f\x6c\x72\x01\x00\x00\x00\x00\x00\x10\x00\x00\x00\xb1\x6a\x70\x32\x63\xff\x4f\xff\x51\x00\x32\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x07\x01\x01\x07\x01\x01\x07\x01\x01\x07\x01\x01\xff\x52\x00\x0c\x00\x00\x00\x01\x01\x00\x04\x04\x00\x01\xff\x5c\x00\x04\x40\x40\xff\x64\x00\x25\x00\x01\x43\x72\x65\x61\x74\x65\x64\x20\x62\x79\x20\x4f\x70\x65\x6e\x4a\x50\x45\x47\x20\x76\x65\x72\x73\x69\x6f\x6e\x20\x32\x2e\x35\x2e\x34\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x36\x00\x01\xff\x93\xcf\xb4\x20\x11\x50\x49\x8a\x65\x20\x00\x05\x80\xdf\x80\x20\x14\x00\x5c\xaf\xdf\x80\x90\x1c\x46\xe8\x10\xa9\xcc\x16\x20\xd9\xa0\xf1\x3a\xdf\x5b\x4b\xab\x69\x75\xff\xd9";

/// A 4 × 4 page drawing `draws` (content operators) with `images`
/// (resource name, object body) as objects 10, 11, …; `group`: the
/// page's /Group entry, if any.
fn page(draws: &str, images: &[(&str, Vec<u8>)], group: &str) -> (Vec<u8>, u64) {
    let res: String = images
        .iter()
        .enumerate()
        .map(|(i, (n, _))| format!("/{n} {} 0 R ", 10 + i))
        .collect();
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4 4] {group} \
                 /Resources << /XObject << {res}>> /ExtGState << /S << /BM /Screen >> >> >> /Contents 4 0 R >>"
            )
            .into_bytes(),
        ),
        (4, stream_obj("", draws.as_bytes())),
    ];
    for (i, (_, body)) in images.iter().enumerate() {
        objs.push((10 + i as u32, body.clone()));
    }
    // The content stream is the only other decoded stream.
    (build_pdf(&objs), draws.len() as u64)
}

fn jpx(extra: &str, data: &[u8]) -> Vec<u8> {
    stream_obj(
        &format!("/Type /XObject /Subtype /Image /Width 4 /Height 4 /Filter /JPXDecode {extra}"),
        data,
    )
}

fn raw_rgb() -> Vec<u8> {
    stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &[200u8; 48],
    )
}

fn render(pdf: &[u8], budget: u64) -> Result<(), Error> {
    let l = Limits::default().with_max_total_decoded_bytes(budget);
    let d = Document::from_bytes_with_limits(pdf, l.clone())?;
    render_page(
        &d,
        &d.pages()[0],
        &RenderOptions::new().with_dpi(72.0).with_limits(l),
    )
    .map(|_| ())
}

fn refused(r: Result<(), Error>) -> bool {
    matches!(
        r,
        Err(Error::LimitExceeded {
            limit: "max_total_decoded_bytes",
            ..
        })
    )
}

/// The smallest budget that renders, and that one byte less is refused
/// for this budget (searched; the budget is monotone here).
fn threshold(pdf: &[u8]) -> u64 {
    let (mut lo, mut hi) = (1u64, 1 << 20);
    assert!(render(pdf, hi).is_ok());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if render(pdf, mid).is_ok() {
            hi = mid
        } else {
            lo = mid + 1
        }
    }
    assert!(
        refused(render(pdf, lo - 1)),
        "below the threshold: {:?}",
        render(pdf, lo - 1)
    );
    lo
}

const GRAY_J2K: &[u8] = b"\xff\x4f\xff\x51\x00\x29\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x07\x01\x01\xff\x52\x00\x0c\x00\x00\x00\x01\x00\x00\x04\x04\x00\x01\xff\x5c\x00\x04\x40\x40\xff\x64\x00\x25\x00\x01\x43\x72\x65\x61\x74\x65\x64\x20\x62\x79\x20\x4f\x70\x65\x6e\x4a\x50\x45\x47\x20\x76\x65\x72\x73\x69\x6f\x6e\x20\x32\x2e\x35\x2e\x34\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x24\x00\x01\xff\x93\xdf\x80\x98\x11\x4f\x85\xfd\xdf\xd9\xeb\xd4\xe0\x1a\x91\xe0\xd7\x57\x09\xd6\xfa\xda\x7f\xff\xd9";

const DO: &str = "q 4 0 0 4 0 0 cm /A Do Q ";

#[test]
fn a_jpx_image_costs_its_samples() {
    // 4 × 4 RGB: 48 bytes; RGBA: 48 + 16 (the alpha plane the decoder
    // delivers, used or not) — or the codestream read, when larger.
    for (data, extra, bytes) in [
        (RGB_J2K, "", 48),
        (RGBA_JP2, "", 64),
        (RGBA_JP2, "/SMaskInData 1", 64),
    ] {
        let (pdf, content) = page(DO, &[("A", jpx(extra, data))], "");
        assert_eq!(
            threshold(&pdf),
            content + bytes.max(data.len() as u64),
            "{extra}"
        );
    }
}

#[test]
fn any_image_costs_its_samples() {
    let (pdf, content) = page(DO, &[("A", raw_rgb())], "");
    assert_eq!(threshold(&pdf), content + 48);
}

#[test]
fn soft_masks_cost_their_samples() {
    // A 4 × 4 grey /SMask: 16 bytes beside the image's 48, raw or JPX
    // (the JPX image's own alpha plane, 16 more, when it has one).
    let smask = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &[128u8; 16],
    );
    let img = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
         /SMask 11 0 R",
        &[200u8; 48],
    );
    let (pdf, content) = page(DO, &[("A", img), ("M", smask)], "");
    assert_eq!(threshold(&pdf), content + 48 + 16);
    // A JPX soft mask (4 × 4 grey codestream): 16 bytes, or its
    // codestream when larger.
    let img = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
         /SMask 11 0 R",
        &[200u8; 48],
    );
    let (pdf, content) = page(DO, &[("A", img), ("M", jpx("", GRAY_J2K))], "");
    assert_eq!(
        threshold(&pdf),
        content + 48 + 16.max(GRAY_J2K.len() as u64)
    );
}

#[test]
fn stencil_masks_and_inline_images_cost_their_samples() {
    // A /Mask stencil (4 × 4, 1 bit: 4 bytes) beside the image's 48.
    let stencil = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ImageMask true /BitsPerComponent 1",
        &[0u8; 4],
    );
    let img = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
         /Mask 11 0 R",
        &[200u8; 48],
    );
    let (pdf, content) = page(DO, &[("A", img), ("M", stencil)], "");
    assert_eq!(threshold(&pdf), content + 48 + 4);
    // An inline image: its data is part of the content stream's bytes,
    // and its decode delivers its samples again (each decode's output).
    let mut draw = b"q 4 0 0 4 0 0 cm BI /W 4 /H 4 /CS /RGB /BPC 8 ID ".to_vec();
    draw.extend([b'd'; 48]); // ASCII sample bytes: the content is a str here
    draw.extend(b" EI Q");
    let draw = String::from_utf8_lossy(&draw).into_owned();
    let (pdf, content) = page(&draw, &[], "");
    assert_eq!(threshold(&pdf), content + 48);
}

#[test]
fn the_output_is_charged_whatever_the_dictionary_says() {
    // Flate data inflating to 1,048 bytes for a 4 × 4 RGB image (48 by
    // its dictionary): the bytes the decode delivered are paid.
    let mut z = Vec::new();
    {
        use std::io::Write;
        let mut e = flate2::write::ZlibEncoder::new(&mut z, flate2::Compression::default());
        e.write_all(&[200u8; 1048]).unwrap();
        e.finish().unwrap();
    }
    let img = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
         /Filter /FlateDecode",
        &z,
    );
    let (pdf, content) = page(DO, &[("A", img)], "");
    assert_eq!(threshold(&pdf), content + 1048);
}

#[test]
fn a_soft_mask_too_wide_for_its_row_size_is_refused() {
    // /Width × /BitsPerComponent beyond 64 bits: refused, never wrapped
    // (2^61 × 8 wraps to 0).
    for (width, bpc) in [("9223372036854775807", 16), ("2305843009213693952", 8)] {
        let smask = stream_obj(
            &format!(
                "/Type /XObject /Subtype /Image /Width {width} /Height 1 /ColorSpace /DeviceGray \
         /BitsPerComponent {bpc}"
            ),
            &[0u8; 2],
        );
        let img = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
         /SMask 11 0 R",
        &[200u8; 48],
    );
        let (pdf, _) = page(DO, &[("A", img), ("M", smask)], "");
        assert!(
            matches!(
                render(&pdf, 1 << 20),
                Err(Error::LimitExceeded {
                    limit: "max_image_bytes",
                    ..
                })
            ),
            "{width}: {:?}",
            render(&pdf, 1 << 20)
        );
    }
}

#[test]
fn every_decode_is_paid_images_and_repeats() {
    // Two images, each drawn once; one image drawn three times.
    let (pdf, content) = page(
        "q 4 0 0 4 0 0 cm /A Do Q q 4 0 0 4 0 0 cm /B Do Q",
        &[("A", jpx("", RGB_J2K)), ("B", raw_rgb())],
        "",
    );
    let j = 48.max(RGB_J2K.len() as u64);
    assert_eq!(threshold(&pdf), content + j + 48);
    let three = DO.repeat(3);
    let (pdf, content) = page(&three, &[("A", jpx("", RGB_J2K))], "");
    assert_eq!(threshold(&pdf), content + 3 * j);
    let (pdf, content) = page(&three, &[("A", raw_rgb())], "");
    assert_eq!(threshold(&pdf), content + 3 * 48);
}

#[test]
fn the_passes_of_a_cmyk_group_decode_and_pay_twice() {
    let draws = format!("/S gs {DO}");
    let group = "/Group << /S /Transparency /CS /DeviceCMYK /I true >>";
    let (rgb, content) = page(&draws, &[("A", jpx("", RGB_J2K))], "");
    let (cmyk, _) = page(&draws, &[("A", jpx("", RGB_J2K))], group);
    let j = 48.max(RGB_J2K.len() as u64);
    assert_eq!(threshold(&rgb), content + j);
    // The content is decoded once; both passes decode the image.
    assert_eq!(threshold(&cmyk), content + 2 * j);
}

#[test]
fn the_budget_is_checked_before_the_decode() {
    // A codestream whose header is whole but whose tile data is cut
    // short (past what the decoder recovers from): with room the decode
    // fails on it; without, the budget refuses it first — the decode was
    // not attempted.
    let cut = &RGB_J2K[..RGB_J2K.len() - 38];
    let (pdf, content) = page(DO, &[("A", jpx("", cut))], "");
    match render(&pdf, 1 << 20) {
        Err(Error::LimitExceeded { .. }) | Ok(()) => panic!("the cut codestream decoded"),
        Err(_) => {}
    }
    assert!(refused(render(&pdf, content + 47)));
    // The same for a byte filter: Flate data that does not inflate.
    let bad = stream_obj(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
         /Filter /FlateDecode",
        b"not deflate data",
    );
    let (pdf, content) = page(DO, &[("A", bad)], "");
    match render(&pdf, 1 << 20) {
        Err(Error::LimitExceeded { .. }) | Ok(()) => panic!("the Flate data decoded"),
        Err(_) => {}
    }
    assert!(refused(render(&pdf, content + 47)));
}

#[test]
fn a_refusal_ends_the_render_and_the_next_one_starts_whole() {
    let (pdf, content) = page(
        "q 4 0 0 4 0 0 cm /A Do Q q 4 0 0 4 0 0 cm /B Do Q",
        &[("A", jpx("", RGB_J2K)), ("B", jpx("", RGB_J2K))],
        "",
    );
    let budget = content + 48 + 47;
    let l = Limits::default().with_max_total_decoded_bytes(budget);
    let d = Document::from_bytes_with_limits(&pdf, l.clone()).unwrap();
    let opts = RenderOptions::new().with_dpi(72.0).with_limits(l);
    // The second image no longer fits: refused, not drawn without it.
    let err = render_page(&d, &d.pages()[0], &opts).unwrap_err();
    assert!(
        matches!(
            err,
            Error::LimitExceeded {
                limit: "max_total_decoded_bytes",
                ..
            }
        ),
        "{err:?}"
    );
    // The next operation has the whole budget again, and is refused again.
    let err = render_page(&d, &d.pages()[0], &opts).unwrap_err();
    assert!(matches!(err, Error::LimitExceeded { .. }), "{err:?}");
    // Text extraction decodes no image: unaffected.
    extract_text(
        &d,
        &d.pages()[0],
        &TextOptions::new().with_limits(Limits::default().with_max_total_decoded_bytes(content)),
    )
    .unwrap();
}
