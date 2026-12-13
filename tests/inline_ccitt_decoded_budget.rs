//! The trial decodes that find where an inline CCITT image ends (the
//! data is tried up to each delimited `EI` until it decodes whole) count
//! against `max_total_decoded_bytes`: the rows each trial decoded — kept
//! or discarded — and the whole image must fit what is left before a
//! trial starts. A refusal ends the parse: never a reason to try the next
//! `EI`. Synthetic documents; the data is Group 4 of an 8 × 16 white
//! image mask, one `1` bit (V0) a row: 0xFF is 8 rows, 1 byte each.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{render_page, Document, Error, Limits, RenderOptions};

const HEAD: &[u8] =
    b"q 8 0 0 16 0 0 cm BI /W 8 /H 16 /IM true /F /CCF /DP << /K -1 /Columns 8 >> ID ";
/// The image's rows, 1 byte each.
const IMAGE: u64 = 16;

fn page(data: &[u8]) -> (Vec<u8>, u64) {
    let content = [HEAD, data].concat();
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
        ),
        (4, stream_obj("", &content)),
    ]);
    (pdf, content.len() as u64)
}

fn render(pdf: &[u8], budget: u64) -> Result<(), Error> {
    let l = Limits::default().with_max_total_decoded_bytes(budget);
    let d = Document::from_bytes_with_limits(pdf, l)?;
    render_page(&d, &d.pages()[0], &RenderOptions::default()).map(|_| ())
}

fn refused(r: &Result<(), Error>) -> bool {
    matches!(
        r,
        Err(Error::LimitExceeded {
            limit: "max_total_decoded_bytes",
            ..
        })
    )
}

/// The smallest budget whose outcome is not a budget refusal, and that
/// outcome.
fn first_beyond_the_budget(pdf: &[u8]) -> (u64, Result<(), Error>) {
    for n in 1..4096 {
        let r = render(pdf, n);
        if !refused(&r) {
            return (n, r);
        }
    }
    panic!("refused at every budget");
}

#[test]
fn the_accepted_trial_is_paid_besides_the_render() {
    // One EI: the trial (16) and the render's own decode (16).
    let (pdf, content) = page(b"\xff\xff EI Q");
    let (n, r) = first_beyond_the_budget(&pdf);
    r.unwrap();
    assert_eq!(n, content + IMAGE + IMAGE);
}

#[test]
fn a_discarded_trial_is_paid() {
    // The first EI ends the data after 8 of 16 rows: discarded (8
    // bytes). The second takes in ` EI ` as data too, which is not valid
    // Group 4 data (the decoder rejects damaged data): discarded as well,
    // after its 8 rows. Before the second trial the whole image must
    // still fit what the first left; then the parse fails on the data.
    // (Strict decoding makes ` EI ` invalid data, so this no longer
    // covers a discarded trial followed by an accepted one.)
    let (pdf, content) = page(b"\xff EI \xff EI Q");
    let (n, r) = first_beyond_the_budget(&pdf);
    assert_eq!(n, content + 8 + IMAGE);
    assert!(matches!(r, Err(Error::Parse(_))), "{r:?}");
    // One byte less: refused for the budget at the second trial.
    assert!(refused(&render(&pdf, n - 1)));
}

#[test]
fn the_image_must_fit_before_a_trial_and_a_refusal_ends_the_parse() {
    // No EI closes the image: the one trial needs the whole image's room
    // first (it decodes 8 rows); with it, the parse fails on the data.
    let (pdf, content) = page(b"\xff EI Q");
    let (n, r) = first_beyond_the_budget(&pdf);
    assert_eq!(n, content + IMAGE);
    assert!(matches!(r, Err(Error::Parse(_))), "{r:?}");
    // One byte less: refused for the budget, not read as "no EI found".
    assert!(refused(&render(&pdf, n - 1)));
}

#[test]
fn an_image_beyond_the_image_limits_asks_no_room() {
    // Its trials fail before decoding a row: it is not a budget refusal
    // (as before, no EI is found to close it).
    let (pdf, content) = page(b"\xff\xff EI Q");
    let l = Limits::default()
        .with_max_total_decoded_bytes(content + 1)
        .with_max_image_bytes(8);
    let d = Document::from_bytes_with_limits(&pdf, l).unwrap();
    let r = render_page(&d, &d.pages()[0], &RenderOptions::default()).map(|_| ());
    assert!(matches!(r, Err(Error::Parse(_))), "{r:?}");
}
