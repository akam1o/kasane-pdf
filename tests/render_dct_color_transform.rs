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

/// A 32 × 16 JPEG (Pillow, quality 95, 4:2:0 subsampling, JFIF,
/// components 1, 2, 3): the left half red, the right half blue.
const JPEG_420: &[&str] = &[
    "ffd8ffe000104a46494600010100000100010000ffdb0043000201010101010201010102020202020403020202020504",
    "040304060506060605060606070908060709070606080b08090a0a0a0a0a06080b0c0b0a0c090a0a0affdb0043010202",
    "02020202050303050a0706070a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a",
    "0a0a0a0a0a0a0a0a0a0a0a0a0a0affc00011080010002003012200021101031101ffc4001f0000010501010101010100",
    "000000000000000102030405060708090a0bffc400b5100002010303020403050504040000017d010203000411051221",
    "31410613516107227114328191a1082342b1c11552d1f02433627282090a161718191a25262728292a3435363738393a",
    "434445464748494a535455565758595a636465666768696a737475767778797a838485868788898a9293949596979899",
    "9aa2a3a4a5a6a7a8a9aab2b3b4b5b6b7b8b9bac2c3c4c5c6c7c8c9cad2d3d4d5d6d7d8d9dae1e2e3e4e5e6e7e8e9eaf1",
    "f2f3f4f5f6f7f8f9faffc4001f0100030101010101010101010000000000000102030405060708090a0bffc400b51100",
    "020102040403040705040400010277000102031104052131061241510761711322328108144291a1b1c109233352f015",
    "6272d10a162434e125f11718191a262728292a35363738393a434445464748494a535455565758595a63646566676869",
    "6a737475767778797a82838485868788898a92939495969798999aa2a3a4a5a6a7a8a9aab2b3b4b5b6b7b8b9bac2c3c4",
    "c5c6c7c8c9cad2d3d4d5d6d7d8d9dae2e3e4e5e6e7e8e9eaf2f3f4f5f6f7f8f9faffda000c03010002110311003f00f8",
    "be8a28afe533fdfc3e43a28a2bfeaa0ff9af3fffd9",
];

/// The fixture JPEG (JFIF, YCbCr, components 1, 2, 3, no subsampling),
/// with an Adobe APP14 segment of `transform` after SOI and the
/// component identifiers of SOF0 and SOS replaced by `ids`.
fn jpeg(app14: Option<u8>, ids: Option<&[u8; 3]>) -> Vec<u8> {
    edit_markers(&fixture("dct_64x64_red_blue.jpg"), app14, ids)
}

fn edit_markers(src: &[u8], app14: Option<u8>, ids: Option<&[u8; 3]>) -> Vec<u8> {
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
    pdf_sized(jpg, parms, 64, 64)
}

fn pdf_sized(jpg: &[u8], parms: &str, w: u32, h: u32) -> Vec<u8> {
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] \
                 /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>"
            )
            .into_bytes(),
        ),
        (
            4,
            stream_obj("", format!("q {w} 0 0 {h} 0 0 cm /Im Do Q").as_bytes()),
        ),
        (
            5,
            stream_obj(
                &format!(
                    "/Type /XObject /Subtype /Image /Width {w} /Height {h} \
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

#[test]
fn an_untransformed_subsampled_image_is_upsampled() {
    // APP14 transform 0 on 4:2:0 data: the stored Y, Cb, Cr values
    // read as R, G, B, the chroma upsampled — red (76, 85, 255), blue
    // (29, 255, 107), as Poppler, MuPDF and pdf.js draw it.
    let src: Vec<u8> = JPEG_420
        .concat()
        .as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
        .collect();
    let doc =
        Document::from_bytes(&pdf_sized(&edit_markers(&src, Some(0), None), "", 32, 16)).unwrap();
    let r = render_page(&doc, &doc.pages()[0], &RenderOptions::default()).unwrap();
    let at = |x: usize, y: usize| {
        let i = y * r.stride() + x * 4;
        (r.pixels()[i], r.pixels()[i + 1], r.pixels()[i + 2])
    };
    let near = |a: (u8, u8, u8), b: (u8, u8, u8)| {
        [(a.0, b.0), (a.1, b.1), (a.2, b.2)]
            .iter()
            .all(|(p, q)| (i32::from(*p) - i32::from(*q)).abs() <= 8)
    };
    assert!(near(at(4, 8), (76, 85, 255)), "{:?}", at(4, 8));
    assert!(near(at(27, 8), (29, 255, 107)), "{:?}", at(27, 8));
    // The edit path does not edit such an image; with 'R', 'G', 'B'
    // identifiers (no APP14) it names them.
    let doc = Document::from_bytes(&pdf_sized(
        &edit_markers(&src, None, Some(b"RGB")),
        "",
        32,
        16,
    ))
    .unwrap();
    let e = remove_image_region(&doc, 0, &[(0.0, 0.0, 4.0, 4.0)], &Limits::default()).unwrap_err();
    assert!(
        e.to_string()
            .contains("'R', 'G', 'B' components on subsampled"),
        "{e}"
    );
}
