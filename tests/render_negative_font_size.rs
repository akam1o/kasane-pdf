//! A negative `Tf` size (ISO 32000-1 §9.3.1: the size is a scale
//! factor) mirrors the glyphs on both axes and makes the advance run
//! the other way, as the readers draw it; zero stays an error. Redaction,
//! which measures text geometry itself, keeps refusing such text.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{
    extract_text, redact, render_page, Document, Error, RedactOptions, RenderOptions, TextOptions,
};

fn page(content: &str) -> Vec<u8> {
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] \
              /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", content.as_bytes())),
        (
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        ),
    ])
}

#[test]
fn a_negative_size_mirrors_the_text() {
    let pdf = page("BT /F1 -20 Tf 100 60 Td (HH) Tj ET");
    let d = Document::from_bytes(&pdf).unwrap();
    let t = extract_text(&d, &d.pages()[0], &TextOptions::new()).unwrap();
    let text: String = t
        .chars
        .iter()
        .filter_map(|c| c.unicode.as_deref())
        .collect();
    assert_eq!(text, "HH");
    // The first glyph at the start point, the second to its left.
    assert_eq!(t.chars[0].origin, (100.0, 60.0));
    assert!(t.chars[1].origin.0 < 100.0, "{:?}", t.chars[1].origin);
    // Mirrored: the glyph lies left of and below its origin.
    let (x0, y0, x1, y1) = t.chars[0].bounds.unwrap();
    assert!(x1 <= 100.0 + 1e-6 && x0 < x1, "{:?}", t.chars[0].bounds);
    assert!(y1 <= 60.0 + 1e-6 && y0 < y1, "{:?}", t.chars[0].bounds);
    // Drawn there: ink below the baseline left of the start point,
    // none above it to the right.
    let r = render_page(&d, &d.pages()[0], &RenderOptions::default()).unwrap();
    let ink = |x0: u32, y0: u32, x1: u32, y1: u32| {
        (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .filter(|&(x, y)| r.pixmap().pixel(x, y).unwrap().red() < 128)
            .count()
    };
    // Raster rows run top-down: page y 60 is row 40, y 46 row 54.
    assert!(ink(86, 41, 100, 54) > 0);
    assert_eq!(ink(100, 26, 114, 40), 0);
}

#[test]
fn a_zero_size_is_still_an_error() {
    let pdf = page("BT /F1 0 Tf 100 60 Td (HH) Tj ET");
    let d = Document::from_bytes(&pdf).unwrap();
    let e = extract_text(&d, &d.pages()[0], &TextOptions::new()).unwrap_err();
    assert!(matches!(e, Error::Structure(_)), "{e:?}");
}

#[test]
fn redaction_refuses_negative_size_text() {
    let pdf = page("BT /F1 -20 Tf 100 60 Td (HH) Tj ET");
    let d = Document::from_bytes(&pdf).unwrap();
    let r = redact(
        &d,
        &[(0, vec![(80.0, 30.0, 110.0, 70.0)])],
        &RedactOptions::new(),
    );
    assert!(
        matches!(
            &r,
            Err(Error::Unsupported { feature, .. }) if feature.contains("negative font size")
        ),
        "{r:?}"
    );
}

#[test]
fn spacing_and_tj_adjustments_follow_the_size_s_sign() {
    // The advance is (w0 × Tfs + Tc) × Th (§9.4.4): Helvetica's H (722)
    // at −20 with Tc 2 is −14.44 + 2; a TJ number subtracts
    // n / 1000 × Tfs, here +10.
    let pdf = page("BT /F1 -20 Tf 2 Tc 100 60 Td [(H) 500 (H)] TJ ET");
    let d = Document::from_bytes(&pdf).unwrap();
    let t = extract_text(&d, &d.pages()[0], &TextOptions::new()).unwrap();
    assert_eq!(t.chars.len(), 2);
    let x = t.chars[1].origin.0;
    assert!((x - (100.0 - 14.44 + 2.0 + 10.0)).abs() < 1e-3, "{x}");
}
