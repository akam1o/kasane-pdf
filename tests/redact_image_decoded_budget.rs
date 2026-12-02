//! The image samples a redaction edit decodes count against
//! `max_total_decoded_bytes`, as every decode of the operation does
//! (`Limits`): checked before the decode, charged with what it delivered
//! after it, every decode paid. An image the rects do not meet is not
//! decoded, so it costs nothing. The whole call — inspection, edit,
//! output rewrite — is one operation: its budget is never reset half
//! way, so a call is refused up to some budget and done from there on.
//! Synthetic documents only.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{
    redact, remove_image_region, remove_region, Document, Error, Limits, RedactOptions,
};

type Op = dyn Fn(&Document, &Limits) -> Result<(), Error>;

/// A 100 × 100 page drawing `content` with /Im (object 5) and /Im2
/// (object 7).
fn page(content: &[u8], objs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut o = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R \
              /Resources << /XObject << /Im 5 0 R /Im2 7 0 R >> >> >>"
                .to_vec(),
        ),
        (4, stream_obj("", content)),
    ];
    o.extend(objs.iter().cloned());
    build_pdf(&o)
}

/// 16 × 16 RGB: 768 sample bytes.
fn rgb_image() -> Vec<u8> {
    stream_obj(
        "/Type /XObject /Subtype /Image /Width 16 /Height 16 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8",
        &[7u8; 768],
    )
}

const SAMPLES: u64 = 768;
const ONE: &[u8] = b"q 50 0 0 50 0 0 cm /Im Do Q";
const TWICE: &[u8] = b"q 50 0 0 50 0 0 cm /Im Do Q q 50 0 0 50 0 50 cm /Im Do Q";
const TWO: &[u8] = b"q 50 0 0 50 0 0 cm /Im Do Q q 50 0 0 50 0 50 cm /Im2 Do Q";
const MEETS: (f64, f64, f64, f64) = (0.0, 0.0, 100.0, 100.0);
const AWAY: (f64, f64, f64, f64) = (60.0, 10.0, 70.0, 20.0);

fn at(pdf: &[u8], budget: u64, op: &Op) -> Result<(), Error> {
    let l = Limits::default().with_max_total_decoded_bytes(budget);
    let d = Document::from_bytes_with_limits(pdf, l.clone())?;
    op(&d, &l)
}

/// Refused for the budget: the limit itself, or the rewrite's XFA
/// signature check, which reports a packet it could not decode as such.
fn refused(r: Result<(), Error>) -> bool {
    match r {
        Err(Error::LimitExceeded { limit, .. }) => limit == "max_total_decoded_bytes",
        Err(Error::Unsupported {
            feature: "XFA packet",
            detail,
        }) => detail.contains("max_total_decoded_bytes"),
        _ => false,
    }
}

/// The smallest budget the call is done at; below it, refused for the
/// budget.
fn threshold(pdf: &[u8], op: &Op) -> u64 {
    let t = smallest_done(pdf, op, 1 << 22);
    assert!(refused(at(pdf, t - 1, op)), "{:?}", at(pdf, t - 1, op));
    t
}

/// The smallest budget up to `room` the call is done at.
fn smallest_done(pdf: &[u8], op: &Op, room: u64) -> u64 {
    at(pdf, room, op).expect("done with room");
    let (mut lo, mut hi) = (1u64, room);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if at(pdf, mid, op).is_ok() {
            hi = mid
        } else {
            lo = mid + 1
        }
    }
    lo
}

fn image_op(r: (f64, f64, f64, f64)) -> Box<Op> {
    Box::new(move |d, l| remove_image_region(d, 0, &[r], l).map(|_| ()))
}

fn region_op(r: (f64, f64, f64, f64)) -> Box<Op> {
    Box::new(move |d, l| remove_region(d, 0, &[r], l).map(|_| ()))
}

fn redact_op(r: (f64, f64, f64, f64)) -> Box<Op> {
    Box::new(move |d, l| {
        redact(
            d,
            &[(0, vec![r])],
            &RedactOptions::new().with_limits(l.clone()),
        )
        .map(|_| ())
    })
}

#[test]
fn an_edited_image_costs_its_samples_an_untouched_one_nothing() {
    for (name, op) in [("image", image_op as fn(_) -> _), ("region", region_op)] {
        let pdf = page(ONE, &[(5, rgb_image())]);
        assert_eq!(
            threshold(&pdf, &*op(MEETS)) - threshold(&pdf, &*op(AWAY)),
            SAMPLES,
            "{name}"
        );
    }
}

#[test]
fn every_decode_is_paid() {
    // The same image drawn twice, two images: each edited, each decoded.
    for (name, content, objs) in [
        ("twice", TWICE, vec![(5, rgb_image())]),
        ("two", TWO, vec![(5, rgb_image()), (7, rgb_image())]),
    ] {
        for op in [image_op as fn(_) -> _, region_op] {
            let pdf = page(content, &objs);
            assert_eq!(
                threshold(&pdf, &*op(MEETS)) - threshold(&pdf, &*op(AWAY)),
                2 * SAMPLES,
                "{name}"
            );
        }
    }
}

#[test]
fn a_redaction_pays_its_image_decodes_too() {
    let pdf = page(ONE, &[(5, rgb_image())]);
    assert!(threshold(&pdf, &*redact_op(MEETS)) >= threshold(&pdf, &*redact_op(AWAY)) + SAMPLES);
    // A soft mask edited with its image: its 256 samples as well. The
    // content is padded so that the input's work, not the output
    // check's (another document's budget), sets the threshold.
    let pad = [ONE, &[b' '; 3000][..]].concat();
    let img = stream_obj(
        "/Type /XObject /Subtype /Image /Width 16 /Height 16 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /SMask 6 0 R",
        &[7u8; 768],
    );
    let mask = stream_obj(
        "/Type /XObject /Subtype /Image /Width 16 /Height 16 /ColorSpace /DeviceGray \
         /BitsPerComponent 8",
        &[200u8; 256],
    );
    let plain = page(&pad, &[(5, rgb_image())]);
    let masked = page(&pad, &[(5, img), (6, mask)]);
    // Its 256 samples decoded by the edit, and its 256 bytes decoded
    // again by the output check (the digests of what the page used).
    assert_eq!(
        threshold(&masked, &*redact_op(MEETS)) - threshold(&plain, &*redact_op(MEETS)),
        512
    );
}

#[test]
fn one_operation_one_budget() {
    // Over a budget sweep each call is refused up to one budget and done
    // from there on: no part of it (the output rewrite) starts afresh.
    let pdf = page(ONE, &[(5, rgb_image())]);
    for (name, op) in [
        ("image", image_op(MEETS)),
        ("region", region_op(MEETS)),
        ("redact", redact_op(MEETS)),
    ] {
        let t = threshold(&pdf, &*op);
        for n in (1..t).step_by(7) {
            assert!(
                refused(at(&pdf, n, &*op)),
                "{name}: done at {t}, not refused at {n}"
            );
        }
        for n in t..t + 400 {
            assert!(
                at(&pdf, n, &*op).is_ok(),
                "{name}: done at {t}, refused at {n}"
            );
        }
    }
}

#[test]
fn a_refusal_ends_the_call_and_the_next_starts_whole() {
    let pdf = page(ONE, &[(5, rgb_image())]);
    let t = threshold(&pdf, &*region_op(MEETS));
    let l = Limits::default().with_max_total_decoded_bytes(t - 1);
    let d = Document::from_bytes_with_limits(&pdf, l.clone()).unwrap();
    for _ in 0..3 {
        assert!(refused(remove_region(&d, 0, &[MEETS], &l).map(|_| ())));
        // A call that needs less is done: the refused one left nothing.
        remove_region(&d, 0, &[AWAY], &l).unwrap();
    }
}

#[test]
fn the_budget_is_checked_before_the_decode() {
    // Flate data that does not inflate, for a 16 × 16 RGB image met by
    // the rect: with room the decode fails on it; without, the budget
    // refuses it first — it was not decoded.
    let bad = stream_obj(
        "/Type /XObject /Subtype /Image /Width 16 /Height 16 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /Filter /FlateDecode",
        b"not deflate data",
    );
    let pdf = page(ONE, &[(5, bad)]);
    for (name, op) in [("image", image_op(MEETS)), ("region", region_op(MEETS))] {
        let r = at(&pdf, 1 << 20, &*op);
        assert!(
            r.is_err() && !refused(at(&pdf, 1 << 20, &*op)),
            "{name}: {r:?}"
        );
        let away = threshold(&pdf, &*image_op(AWAY));
        assert!(refused(at(&pdf, away + SAMPLES - 1, &*op)), "{name}");
    }
}

/// A page drawing `draw` (with /Im, and /F1 a non-embedded Helvetica),
/// its content padded with `pad` bytes (an edit writes it back short),
/// with a 2,000-byte XFA packet when `xfa`: the output rewrite decodes
/// the packet.
fn padded(xfa: bool, draw: &[u8], pad: usize) -> Vec<u8> {
    let catalog: &[u8] = if xfa {
        b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [] /XFA 8 0 R >> >>"
    } else {
        b"<< /Type /Catalog /Pages 2 0 R >>"
    };
    build_pdf(&[
        (1, catalog.to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R \
              /Resources << /XObject << /Im 5 0 R >> /Font << /F1 9 0 R >> >> >>"
                .to_vec(),
        ),
        (4, stream_obj("", &[draw, &vec![b' '; pad][..]].concat())),
        (5, rgb_image()),
        (
            9,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ),
        (8, stream_obj("", &b"<xdp:xdp/>".repeat(200))),
    ])
}

#[test]
fn the_output_rewrite_counts_in_the_same_budget() {
    // Whatever the call decoded before its rewrite, the rewrite's
    // decodes add to it: the packet raises every threshold by its 2,000
    // bytes (a rewrite starting afresh would only need the larger part).
    const VECTOR: &[u8] = b"0 0 1 rg 10 10 50 50 re f";
    const TEXT: &[u8] = b"q 50 0 0 50 0 0 cm /Im Do Q BT /F1 12 Tf 10 80 Td (A) Tj ET";
    let ops: Vec<(&str, &[u8], Box<Op>)> = vec![
        (
            "remove_text",
            VECTOR,
            Box::new(|d, l| kasane_pdf::remove_text(d, 0, &[MEETS], l).map(|_| ())),
        ),
        ("remove_image_region", ONE, image_op(MEETS)),
        ("remove_region", ONE, region_op(MEETS)),
        (
            "remove_regions",
            ONE,
            Box::new(|d, l| kasane_pdf::remove_regions(d, &[(0, vec![MEETS])], l).map(|_| ())),
        ),
        (
            "remove_regions_and_document_metadata",
            ONE,
            Box::new(|d, l| {
                kasane_pdf::remove_regions_and_document_metadata(d, &[(0, vec![MEETS])], l)
                    .map(|_| ())
            }),
        ),
        ("redact", ONE, redact_op(MEETS)),
        (
            // Redacted on the document with its fonts embedded.
            "redact, fonts embedded",
            TEXT,
            Box::new(|d, l| {
                let o = RedactOptions::new()
                    .embed_substitute_fonts(true)
                    .with_limits(l.clone());
                let r = redact(d, &[(0, vec![MEETS])], &o)?;
                assert!(r.fonts_embedded > 0);
                Ok(())
            }),
        ),
    ];
    for (name, draw, op) in ops {
        // The document the fonts are embedded in is checked only once its
        // work outweighs the fonts' own checks (on other documents).
        let pad = if name.contains("embedded") {
            2_000_000
        } else {
            3000
        };
        // (Embedding checks its fonts on another document, refusing under
        // its own error: there only where the call is done is compared.)
        let at_least = |pdf: &[u8]| {
            if name.contains("embedded") {
                smallest_done(pdf, &*op, 1 << 26)
            } else {
                threshold(pdf, &*op)
            }
        };
        let without = at_least(&padded(false, draw, pad));
        let with = at_least(&padded(true, draw, pad));
        assert!(
            with >= without + 2000,
            "{name}: {without} without the packet, {with} with it"
        );
    }
}

#[test]
fn every_call_starts_whole() {
    // At its threshold a call is done again and again on one document:
    // nothing one call decoded is left owing for the next.
    let vector = page(b"0 0 1 rg 10 10 50 50 re f", &[]);
    let image = page(ONE, &[(5, rgb_image())]);
    let ops: Vec<(&str, &[u8], Box<Op>)> = vec![
        (
            "diagnose_redaction",
            &image,
            Box::new(|d, l| kasane_pdf::diagnose_redaction(d, 0, &[MEETS], l).map(|_| ())),
        ),
        (
            "redaction_walk_findings",
            &image,
            Box::new(|d, l| {
                kasane_pdf::redaction_walk_findings(d, 0, &[MEETS], l, false).map(|_| ())
            }),
        ),
        (
            "remove_text",
            &vector,
            Box::new(|d, l| kasane_pdf::remove_text(d, 0, &[MEETS], l).map(|_| ())),
        ),
        ("remove_region", &image, region_op(MEETS)),
        ("redact", &image, redact_op(MEETS)),
    ];
    for (name, pdf, op) in ops {
        let t = threshold(pdf, &*op);
        let l = Limits::default().with_max_total_decoded_bytes(t);
        let d = Document::from_bytes_with_limits(pdf, l.clone()).unwrap();
        for i in 0..3 {
            assert!(op(&d, &l).is_ok(), "{name}: call {i} at {t}");
        }
    }
}
