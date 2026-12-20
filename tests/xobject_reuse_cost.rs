//! An XObject drawn many times costs what one read costs, plus what
//! each draw decodes, and a decode is charged the larger of what it
//! read and what it delivered (`max_total_decoded_bytes`).

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{
    diagnose_redaction, extract_text, render_page, Document, Error, Limits, RenderOptions,
    TextOptions,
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

/// A 32 MB image of 1 × 1 samples (the rest of its data unused).
fn big_image() -> Vec<u8> {
    let mut data = vec![0u8; 32 << 20];
    data[0] = 255;
    stream_obj(
        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray \
         /BitsPerComponent 8",
        &data,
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
