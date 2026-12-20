//! An XObject drawn many times costs what one read costs, plus what
//! each draw decodes, and a decode is charged the larger of what it
//! read and what it delivered (`max_total_decoded_bytes`).

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{
    diagnose_redaction, extract_text, redact, render_page, Document, Error, Limits, RedactOptions,
    RenderOptions, TextOptions,
};
use std::time::Instant;

/// A page drawing XObject `/X` (object 5) `draws` times.
fn page_drawing(draws: usize, xobject: Vec<u8>) -> Vec<u8> {
    let content = "q /X Do Q\n".repeat(draws);
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /XObject << /X 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", content.as_bytes())),
        (5, xobject),
    ])
}

/// A 32 MiB image (4096 × 8192 grey samples).
fn big_image() -> Vec<u8> {
    stream_obj(
        "/Type /XObject /Subtype /Image /Width 4096 /Height 8192 /ColorSpace /DeviceGray \
         /BitsPerComponent 8",
        &vec![128u8; 32 << 20],
    )
}

#[test]
fn a_form_decoding_to_little_is_charged_what_it_reads() {
    // 8 MB of ASCIIHex padding that decodes to nothing, drawn 2 000
    // times: each draw reads the 8 MB, so the budget ends the page
    // rather than letting it scan 16 GB.
    let mut data = vec![b' '; 8 << 20];
    data.push(b'>');
    let form = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 1 1] /Filter /ASCIIHexDecode",
        &data,
    );
    let pdf = page_drawing(2_000, form);
    let limits = Limits::default().with_max_total_decoded_bytes(256 << 20);
    let doc = Document::from_bytes_with_limits(&pdf, limits.clone()).unwrap();
    let t = Instant::now();
    let r = render_page(
        &doc,
        &doc.pages()[0],
        &RenderOptions::default().with_limits(limits),
    );
    match r {
        Err(Error::LimitExceeded { limit, .. }) => assert_eq!(limit, "max_total_decoded_bytes"),
        other => panic!("{:?}", other.map(|_| ())),
    }
    assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
}

#[test]
fn an_image_drawn_many_times_is_read_once_by_extraction() {
    // Extraction decodes no image: 9 000 draws of a 32 MB image read it
    // once, not once per draw.
    let pdf = page_drawing(9_000, big_image());
    let doc = Document::from_bytes(&pdf).unwrap();
    let t = Instant::now();
    extract_text(&doc, &doc.pages()[0], &TextOptions::new()).unwrap();
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
}

#[test]
fn an_image_drawn_many_times_is_read_once_by_the_redaction_walk() {
    let pdf = page_drawing(9_000, big_image());
    let doc = Document::from_bytes(&pdf).unwrap();
    let t = Instant::now();
    diagnose_redaction(&doc, 0, &[(0.0, 0.0, 10.0, 10.0)], &Limits::default()).unwrap();
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
}

#[test]
fn an_image_drawn_many_times_is_read_once_by_redaction() {
    let pdf = page_drawing(4_000, big_image());
    let doc = Document::from_bytes(&pdf).unwrap();
    let t = Instant::now();
    // A rectangle away from the image: nothing to edit, only the walks.
    redact(
        &doc,
        &[(0, vec![(50.0, 50.0, 60.0, 60.0)])],
        &RedactOptions::new(),
    )
    .unwrap();
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
}

#[test]
fn one_image_too_large_to_keep_drawn_again_is_not_charged_again() {
    // A 75 MB image, more than the cache keeps, drawn again and again at
    // the default budget: read once (each render still pays its decode).
    let data = vec![128u8; 5_000 * 5_000 * 3];
    let image = stream_obj(
        "/Type /XObject /Subtype /Image /Width 5000 /Height 5000 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8",
        &data,
    );
    let pdf = page_drawing(20, image.clone());
    let doc = Document::from_bytes(&pdf).unwrap();
    extract_text(&doc, &doc.pages()[0], &TextOptions::new()).unwrap();
    let pdf = page_drawing(10, image);
    let doc = Document::from_bytes(&pdf).unwrap();
    render_page(&doc, &doc.pages()[0], &RenderOptions::default()).unwrap();
}
