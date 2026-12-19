//! Whether a three-component DCT image is YCbCr-coded: the Adobe APP14
//! transform byte, then `/ColorTransform`, then component identifiers
//! 'R', 'G', 'B', otherwise YCbCr — as pdf.js reads it, and Poppler and
//! MuPDF wherever they agree (measured on synthetic files). The
//! renderer and the image edit path read it alike.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{remove_image_region, render_page, Document, Limits, RenderOptions};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// The fixture JPEG (JFIF, YCbCr, components 1, 2, 3, no subsampling),
/// with an Adobe APP14 segment of `transform` after SOI and the
/// component identifiers of SOF0 and SOS replaced by `ids`.
fn jpeg(app14: Option<u8>, ids: Option<&[u8; 3]>) -> Vec<u8> {
    let src = fixture("dct_64x64_red_blue.jpg");
    let mut out = src[..2].to_vec();
    if let Some(t) = app14 {
        out.extend_from_slice(&[0xFF, 0xEE, 0x00, 0x0E]);
        out.extend_from_slice(b"Adobe\0");
        out.extend_from_slice(&[0x64, 0x00, 0x00, 0x00, 0x00, t]);
    }
    let mut i = 2;
    loop {
        let marker = src[i + 1];
        let len = (usize::from(src[i + 2]) << 8) | usize::from(src[i + 3]);
        let mut seg = src[i..i + 2 + len].to_vec();
        if let Some(ids) = ids {
            if marker == 0xC0 {
                for (k, id) in ids.iter().enumerate() {
                    seg[4 + 6 + 3 * k] = *id;
                }
            }
            if marker == 0xDA {
                for (k, id) in ids.iter().enumerate() {
                    seg[4 + 1 + 2 * k] = *id;
                }
            }
        }
        out.extend_from_slice(&seg);
        i += 2 + len;
        if marker == 0xDA {
            out.extend_from_slice(&src[i..]);
            return out;
        }
    }
}

fn pdf(jpg: &[u8], parms: &str) -> Vec<u8> {
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] \
              /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", b"q 64 0 0 64 0 0 cm /Im Do Q")),
        (
            5,
            stream_obj(
                &format!(
                    "/Type /XObject /Subtype /Image /Width 64 /Height 64 \
                     /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode {parms}"
                ),
                jpg,
            ),
        ),
    ])
}

/// Four sample points across the image.
fn samples(pdf: &[u8]) -> Vec<(u8, u8, u8)> {
    let doc = Document::from_bytes(pdf).unwrap();
    let r = render_page(&doc, &doc.pages()[0], &RenderOptions::default()).unwrap();
    [(8, 8), (56, 8), (8, 56), (56, 56)]
        .iter()
        .map(|&(x, y)| {
            let i = y * r.stride() + x * 4;
            let p = &r.pixels()[i..i + 4];
            (p[0], p[1], p[2])
        })
        .collect()
}

/// A name, the APP14 transform, the identifiers, `/DecodeParms`
/// entries and the samples wanted.
type Case<'a> = (
    &'a str,
    Option<u8>,
    Option<&'a [u8; 3]>,
    &'a str,
    &'a Vec<(u8, u8, u8)>,
);

#[test]
fn the_markers_and_color_transform_decide_in_order() {
    let converted = samples(&pdf(&jpeg(None, None), ""));
    let raw = samples(&pdf(
        &jpeg(None, None),
        "/DecodeParms << /ColorTransform 0 >>",
    ));
    assert_ne!(converted, raw);
    let cases: [Case; 7] = [
        // APP14 decides, whatever the identifiers and /ColorTransform.
        ("APP14 0", Some(0), None, "", &raw),
        (
            "APP14 0, /ColorTransform 1",
            Some(0),
            None,
            "/DecodeParms << /ColorTransform 1 >>",
            &raw,
        ),
        (
            "APP14 1, identifiers RGB",
            Some(1),
            Some(b"RGB"),
            "",
            &converted,
        ),
        // Without APP14: /ColorTransform 0, then the identifiers.
        (
            "/ColorTransform 1",
            None,
            None,
            "/DecodeParms << /ColorTransform 1 >>",
            &converted,
        ),
        ("identifiers RGB", None, Some(b"RGB"), "", &raw),
        (
            "identifiers RGB, /ColorTransform 1",
            None,
            Some(b"RGB"),
            "/DecodeParms << /ColorTransform 1 >>",
            &raw,
        ),
        // JFIF (in the fixture) with identifiers 1, 2, 3: converted.
        (
            "identifiers 1, 2, 3",
            None,
            Some(&[1, 2, 3]),
            "",
            &converted,
        ),
    ];
    for (name, app14, ids, parms, want) in cases {
        assert_eq!(&samples(&pdf(&jpeg(app14, ids), parms)), want, "{name}");
    }
}

#[test]
fn the_edit_path_reads_the_image_as_the_renderer_does() {
    // A region removed from the bottom-left corner: the kept samples,
    // written back uncompressed, are drawn as the renderer drew the
    // JPEG.
    for (name, app14, ids, parms) in [
        ("as is", None, None, ""),
        ("APP14 0", Some(0), None, ""),
        ("identifiers RGB", None, Some(b"RGB"), ""),
        (
            "/ColorTransform 0",
            None,
            None,
            "/DecodeParms << /ColorTransform 0 >>",
        ),
    ] {
        let input = pdf(&jpeg(app14, ids), parms);
        let doc = Document::from_bytes(&input).unwrap();
        let out = remove_image_region(&doc, 0, &[(0.0, 0.0, 4.0, 4.0)], &Limits::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let near = |a: &[(u8, u8, u8)], b: &[(u8, u8, u8)]| {
            a.iter().zip(b).all(|(x, y)| {
                [(x.0, y.0), (x.1, y.1), (x.2, y.2)]
                    .iter()
                    .all(|(p, q)| (i32::from(*p) - i32::from(*q)).abs() <= 2)
            })
        };
        let (a, b) = (samples(&input), samples(&out.output));
        assert!(near(&a, &b), "{name}: {a:?} {b:?}");
    }
}
