//! `max_total_decoded_bytes` is per operation. Reading one page's
//! content (`page_contents`, `page_operations` and its `_counted` and
//! `_named` forms) is one: every page of a long document can be read in
//! turn, the same page again and again, each call within the budget —
//! and a call that needs more is refused. An operation over the whole
//! document (`audit_residuals`) is one too: the pages it reads share its
//! budget, never a fresh one each. Synthetic documents only.

mod common;

use common::build_pdf;
use kasane_pdf::{audit_residuals, Document, Error, Limits};
use std::io::Write;

/// A Flate content stream that decodes to `n` bytes.
fn content(n: usize) -> Vec<u8> {
    let mut data = b"0 0 1 rg 10 10 20 20 re f".to_vec();
    data.resize(n, b' ');
    let mut z = Vec::new();
    let mut e = flate2::write::ZlibEncoder::new(&mut z, flate2::Compression::default());
    e.write_all(&data).unwrap();
    e.finish().unwrap();
    let mut o = format!("<< /Filter /FlateDecode /Length {} >>\nstream\n", z.len()).into_bytes();
    o.extend(&z);
    o.extend(b"\nendstream");
    o
}

const PAGE: u64 = 2000;

/// `pages` pages, each with its own content of PAGE decoded bytes.
fn doc(pages: u32) -> Vec<u8> {
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                kids.join(" ")
            )
            .into_bytes(),
        ),
    ];
    for i in 0..pages {
        objs.push((
            3 + 2 * i,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents {} 0 R >>",
                4 + 2 * i
            )
            .into_bytes(),
        ));
        objs.push((4 + 2 * i, content(PAGE as usize)));
    }
    build_pdf(&objs)
}

fn open(pdf: &[u8], budget: u64) -> Document {
    Document::from_bytes_with_limits(pdf, Limits::default().with_max_total_decoded_bytes(budget))
        .unwrap()
}

type Read = fn(&Document, usize) -> Result<(), Error>;

const READS: [(&str, Read); 4] = [
    ("page_contents", |d, i| {
        d.page_contents(&d.pages()[i]).map(|_| ())
    }),
    ("page_operations", |d, i| {
        d.page_operations(&d.pages()[i]).map(|_| ())
    }),
    ("page_operations_counted", |d, i| {
        d.page_operations_counted(&d.pages()[i]).map(|_| ())
    }),
    ("page_operations_named", |d, i| {
        d.page_operations_named(&d.pages()[i]).map(|_| ())
    }),
];

#[test]
fn every_page_in_turn_and_again() {
    let pdf = doc(8);
    for (name, read) in READS {
        // Room for one page's content, not two.
        let d = open(&pdf, PAGE + PAGE / 2);
        for round in 0..3 {
            for i in 0..8 {
                read(&d, i).unwrap_or_else(|e| panic!("{name}: page {i}, round {round}: {e:?}"));
            }
        }
    }
}

#[test]
fn a_page_beyond_the_budget_is_refused_every_time() {
    let pdf = doc(2);
    for (name, read) in READS {
        let d = open(&pdf, PAGE - 1);
        for _ in 0..3 {
            let r = read(&d, 0);
            assert!(
                matches!(
                    r,
                    Err(Error::LimitExceeded {
                        limit: "max_total_decoded_bytes",
                        ..
                    })
                ),
                "{name}: {r:?}"
            );
        }
        // ...and refusing left nothing owed: with room, done.
        read(&open(&pdf, PAGE), 0).unwrap();
    }
}

#[test]
fn the_audit_reads_its_pages_within_one_budget() {
    let pdf = doc(3);
    // Room for two pages: the third is not audited, for the limit.
    let a = audit_residuals(&open(&pdf, 2 * PAGE + PAGE / 2), &Limits::default()).unwrap();
    let limited: Vec<_> = a.incomplete.iter().filter(|i| i.limit).collect();
    assert_eq!(limited.len(), 1, "{:?}", a.incomplete);
    assert!(limited[0].scope.contains("page 3"), "{:?}", limited[0]);
    // With room for all three, nothing is left out.
    let a = audit_residuals(&open(&pdf, 3 * PAGE + PAGE / 2), &Limits::default()).unwrap();
    assert!(
        a.incomplete.iter().all(|i| !i.scope.contains("content")),
        "{:?}",
        a.incomplete
    );
}

#[test]
fn a_page_and_its_parse_share_one_budget() {
    // Unfiltered content holding an inline CCITT image (8 × 16, 1 byte a
    // row): its bytes, then the trial decode that finds where the image
    // ends (16 bytes), count against the one call's budget.
    let content = b"q 8 0 0 16 0 0 cm BI /W 8 /H 16 /IM true /F /CCF \
                    /DP << /K -1 /Columns 8 >> ID \xff\xff EI Q";
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
        ),
        (4, common::stream_obj("", content)),
    ]);
    let n = content.len() as u64;
    for (name, read) in READS {
        let r = read(&open(&pdf, n + 16), 0);
        assert!(r.is_ok(), "{name}: {r:?}");
        let r = read(&open(&pdf, n + 15), 0);
        if name == "page_contents" {
            // No parse: its bytes alone.
            assert!(r.is_ok(), "{name}: {r:?}");
        } else {
            assert!(
                matches!(
                    r,
                    Err(Error::LimitExceeded {
                        limit: "max_total_decoded_bytes",
                        ..
                    })
                ),
                "{name}: {r:?}"
            );
        }
    }
}
