//! A work limit reached while `redact` checks its own output or takes
//! the inventory of its data refuses the redaction: it is never read as
//! "nothing drawn" or "a stream that cannot hold it", which would make
//! a check weaker — or a report wrong — the less budget is left.
//! Synthetic documents only.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{redact, Document, Error, Limits, RedactOptions};

fn image(v: u8) -> Vec<u8> {
    stream_obj(
        "/Type /XObject /Subtype /Image /Width 16 /Height 16 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8",
        &[v; 768],
    )
}

/// A page with a rectangle the rect removes and two images it keeps.
fn two_images() -> Vec<u8> {
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R \
              /Resources << /XObject << /A 5 0 R /B 6 0 R >> >> >>"
                .to_vec(),
        ),
        (
            4,
            stream_obj(
                "",
                b"0 0 1 rg 10 10 20 20 re f q 30 0 0 30 50 50 cm /A Do Q q 30 0 0 30 50 10 cm /B Do Q",
            ),
        ),
        (5, image(10)),
        (6, image(200)),
    ])
}

const RECT: (f64, f64, f64, f64) = (5.0, 5.0, 35.0, 35.0);

fn at(pdf: &[u8], budget: u64, opts: RedactOptions) -> Result<kasane_pdf::Redaction, Error> {
    let l = Limits::default().with_max_total_decoded_bytes(budget);
    let d = Document::from_bytes_with_limits(pdf, l.clone())?;
    redact(&d, &[(0, vec![RECT])], &opts.with_limits(l))
}

#[test]
fn the_inventory_is_refused_or_complete_and_right() {
    let pdf = two_images();
    let full = at(&pdf, 1 << 30, RedactOptions::new()).unwrap();
    assert_eq!(
        (full.uninspected.uninspected, full.uninspected.interpreted),
        (0, 2)
    );
    for refuse in [false, true] {
        let mut done_at = None;
        for n in (200..4000).step_by(4) {
            match at(&pdf, n, RedactOptions::new().refuse_uninspected(refuse)) {
                Ok(r) => {
                    done_at.get_or_insert(n);
                    let inv = &r.uninspected;
                    assert!(inv.complete, "{n}");
                    assert_eq!(
                        (inv.uninspected, inv.interpreted),
                        (0, 2),
                        "{n} refuse {refuse}"
                    );
                    assert_eq!(r.output, full.output, "{n}");
                }
                Err(Error::LimitExceeded {
                    limit: "max_total_decoded_bytes",
                    ..
                }) => {
                    assert!(done_at.is_none(), "done at {done_at:?}, refused at {n}");
                }
                Err(e) => panic!("{n} refuse {refuse}: {e:?}"),
            }
        }
        assert!(done_at.is_some());
    }
}

#[test]
fn a_removed_xfa_packet_copy_is_never_accepted() {
    use std::io::Write;
    let packet: Vec<u8> = b"<xdp:xdp>"
        .iter()
        .copied()
        .chain((0..20_000 - 19).map(|i| b'a' + (i % 26) as u8))
        .chain(b"</xdp:xdp>".iter().copied())
        .collect();
    let flate = |data: &[u8]| {
        let mut z = Vec::new();
        let mut e = flate2::write::ZlibEncoder::new(&mut z, flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap();
        let mut o =
            format!("<< /Filter /FlateDecode /Length {} >>\nstream\n", z.len()).into_bytes();
        o.extend(&z);
        o.extend(b"\nendstream");
        o
    };
    let mut content = b"0 0 1 rg 20 100 50 20 re f ".to_vec();
    content.extend(vec![b' '; 5000]);
    let pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [] /XFA 6 0 R >> >>".to_vec(),
        ),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R \
              /Resources << >> /ZZCopy 7 0 R >>"
                .to_vec(),
        ),
        (4, flate(&content)),
        (6, flate(&packet)),
        (7, stream_obj("", &packet)),
    ]);
    let probe = &packet[100..164];
    for n in (1_000..120_000).step_by(500).chain([1 << 30]) {
        let l = Limits::default().with_max_total_decoded_bytes(n);
        let d = Document::from_bytes_with_limits(&pdf, l.clone()).unwrap();
        let opts = RedactOptions::new().remove_javascript(true).with_limits(l);
        if let Ok(r) = redact(&d, &[(0, vec![(10.0, 90.0, 290.0, 130.0)])], &opts) {
            assert!(
                !r.output.windows(probe.len()).any(|w| w == probe),
                "copy accepted at {n}"
            );
        }
    }
}

/// `pages` pages of Flate content (2,000 decoded bytes each, page 1's
/// with a marker); with `copy`, the last page keeps an ASCIIHex copy of
/// page 1's original content under a key nothing reads.
fn pages_doc(pages: u32, copy: bool) -> Vec<u8> {
    use std::io::Write;
    let flate = |data: &[u8]| {
        let mut z = Vec::new();
        let mut e = flate2::write::ZlibEncoder::new(&mut z, flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap();
        let mut o =
            format!("<< /Filter /FlateDecode /Length {} >>\nstream\n", z.len()).into_bytes();
        o.extend(&z);
        o.extend(b"\nendstream");
        o
    };
    let content = |i: u32| {
        let mut c = format!("0 0 1 rg 10 10 20 20 re f % page-{i}-MARKER\n").into_bytes();
        c.resize(2000, b' ');
        c
    };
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
        let extra = if copy && i == pages - 1 {
            " /Extra 99 0 R"
        } else {
            ""
        };
        objs.push((
            3 + 2 * i,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents {} 0 R{extra} >>",
                4 + 2 * i
            )
            .into_bytes(),
        ));
        objs.push((4 + 2 * i, flate(&content(i))));
    }
    if copy {
        let hex: String = content(0).iter().map(|b| format!("{b:02x}")).collect();
        let mut o = format!(
            "<< /Filter /ASCIIHexDecode /Length {} >>\nstream\n",
            hex.len() + 1
        )
        .into_bytes();
        o.extend(hex.as_bytes());
        o.extend(b">\nendstream");
        objs.push((99, o));
    }
    build_pdf(&objs)
}

#[test]
fn a_kept_copy_of_an_edited_pages_content_is_never_accepted() {
    let pdf = pages_doc(8, true);
    let whole = (0.0, 0.0, 100.0, 100.0);
    for n in (1_000..40_000).step_by(250).chain([1 << 30]) {
        let l = Limits::default().with_max_total_decoded_bytes(n);
        let d = Document::from_bytes_with_limits(&pdf, l.clone()).unwrap();
        if let Ok(r) = redact(
            &d,
            &[(0, vec![whole])],
            &RedactOptions::new().with_limits(l),
        ) {
            let hex: String = b"page-0-MARKER"
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert!(
                !r.output.windows(hex.len()).any(|w| w == hex.as_bytes()),
                "copy accepted at {n}"
            );
        }
    }
}

#[test]
fn checking_the_output_stays_bounded_by_its_pages() {
    // The smallest budget a redaction is done at grows with the pages
    // its checks read: no page read starts from a fresh budget.
    let whole = (0.0, 0.0, 100.0, 100.0);
    let t: Vec<u64> = [2u32, 8, 32]
        .iter()
        .map(|&p| {
            let pdf = pages_doc(p, false);
            let ok = |n: u64| {
                let l = Limits::default().with_max_total_decoded_bytes(n);
                let d = Document::from_bytes_with_limits(&pdf, l.clone()).unwrap();
                redact(
                    &d,
                    &[(0, vec![whole])],
                    &RedactOptions::new().with_limits(l),
                )
                .is_ok()
            };
            let (mut lo, mut hi) = (1u64, 1 << 24);
            while lo < hi {
                let m = (lo + hi) / 2;
                if ok(m) {
                    hi = m
                } else {
                    lo = m + 1
                }
            }
            lo
        })
        .collect();
    assert!(t[0] < t[1] && t[1] < t[2], "{t:?}");
    assert!(t[2] >= 32 * 2000, "{t:?}");
}
