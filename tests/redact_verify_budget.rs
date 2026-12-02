//! A work limit reached while `redact` checks its own output (the
//! digests of the streams the edited pages use, and of removed XFA
//! packets) refuses the redaction: it is never read as a stream that
//! cannot be decoded, which would weaken the check the less budget is
//! left. So over `max_total_decoded_bytes`, a redaction is refused up to
//! some budget and done from there on, the same every time.
//! Synthetic documents only.

use kasane_pdf::{redact, Document, Error, Limits, RedactOptions};

/// A PDF of plain objects `objs` (number, body) and object `inner`
/// stored in an object stream (padded with `pad` bytes, so that decoding
/// it costs decoded bytes), with a cross-reference stream; the object
/// stream and the cross-reference stream take the next two numbers.
fn with_object_stream(objs: &[(u32, Vec<u8>)], inner: (u32, &[u8]), pad: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = std::collections::BTreeMap::new();
    for (n, body) in objs {
        offs.insert(*n, out.len());
        out.extend(format!("{n} 0 obj\n").as_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let top = objs.iter().map(|o| o.0).chain([inner.0]).max().unwrap();
    let (os, xn) = (top + 1, top + 2);
    let header = format!("{} 0 ", inner.0).into_bytes();
    let mut data = header.clone();
    data.extend(inner.1);
    data.extend(vec![b' '; pad + 1]);
    offs.insert(os, out.len());
    out.extend(
        format!(
            "{os} 0 obj\n<< /Type /ObjStm /N 1 /First {} /Length {} >>\nstream\n",
            header.len(),
            data.len()
        )
        .as_bytes(),
    );
    out.extend(&data);
    out.extend(b"\nendstream\nendobj\n");
    let x_off = out.len();
    offs.insert(xn, x_off);
    let row = |t: u8, v: u32, g: u16| {
        [
            t,
            (v >> 24) as u8,
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
            (g >> 8) as u8,
            g as u8,
        ]
    };
    let mut xs = Vec::new();
    for n in 0..=xn {
        xs.extend(if n == 0 {
            row(0, 0, 0xffff)
        } else if n == inner.0 {
            row(2, os, 0)
        } else if let Some(o) = offs.get(&n) {
            row(1, *o as u32, 0)
        } else {
            row(0, 0, 0)
        });
    }
    out.extend(
        format!(
            "{xn} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            xn + 1,
            xs.len()
        )
        .as_bytes(),
    );
    out.extend(&xs);
    out.extend(format!("\nendstream\nendobj\nstartxref\n{x_off}\n%%EOF\n").as_bytes());
    out
}

fn stream_body(dict: &str, data: &[u8]) -> Vec<u8> {
    [
        format!("<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes(),
        data,
        b"\nendstream",
    ]
    .concat()
}

/// One page (300 x 200) showing "AB" with `font` (object 5) whose
/// /Widths entries are object 6 (600), kept in an object stream that
/// decodes to 6,008 bytes (6,000 of padding): beyond `tight()`, which the
/// 32-byte content stream alone is not.
fn doc(font: &[u8]) -> Vec<u8> {
    with_object_stream(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R \
                  /Resources << /Font << /F 5 0 R >> >> >>"
                    .to_vec(),
            ),
            (4, stream_body("", b"BT /F 10 Tf 20 100 Td (AB) Tj ET")),
            (5, font.to_vec()),
            (7, stream_body("", b"600 0 0 0 600 700 d1 0 0 600 700 re f")),
        ],
        (6, b"600"),
        6000,
    )
}

const TYPE3: &[u8] = b"<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 700] /FontMatrix [.001 0 0 .001 0 0] \
    /CharProcs << /A 7 0 R /B 7 0 R >> /Encoding << /Differences [65 /A /B] >> /FirstChar 65 /LastChar 66 \
    /Widths [6 0 R 6 0 R] /Resources << >> >>";

const RECT: (f64, f64, f64, f64) = (10.0, 90.0, 290.0, 130.0);

fn redact_at(pdf: &[u8], budget: u64, opts: RedactOptions) -> Result<(), Error> {
    let l = Limits::default().with_max_total_decoded_bytes(budget);
    let d = Document::from_bytes_with_limits(pdf, l.clone())?;
    redact(&d, &[(0, vec![RECT])], &opts.with_limits(l)).map(|_| ())
}

#[test]
fn a_type3_redaction_is_monotone_in_the_budget() {
    let pdf = doc(TYPE3);
    let mut done_at = None;
    for n in 5800..6600 {
        match redact_at(&pdf, n, RedactOptions::new()) {
            Ok(()) => {
                done_at.get_or_insert(n);
            }
            Err(Error::LimitExceeded {
                limit: "max_total_decoded_bytes",
                ..
            }) => {
                assert!(
                    done_at.is_none(),
                    "done at {}, refused at {n}",
                    done_at.unwrap()
                );
            }
            Err(e) => panic!("{n}: {e:?}"),
        }
    }
    let at = done_at.expect("done within the range");
    // The same every time (no order-dependent refusal).
    for _ in 0..5 {
        assert!(redact_at(&pdf, at, RedactOptions::new()).is_ok());
        assert!(redact_at(&pdf, at - 1, RedactOptions::new()).is_err());
    }
}

#[test]
fn a_removed_xfa_packet_beyond_the_budget_refuses() {
    use std::io::Write;
    // An XFA packet that inflates to 20,000 bytes, removed with the
    // scripts: its digests (searched for elsewhere) need it decoded,
    // and the limit is the refusal. (Before, the same budget was
    // refused by an earlier check of the packet, under another error.)
    let mut z = Vec::new();
    let mut e = flate2::write::ZlibEncoder::new(&mut z, flate2::Compression::default());
    e.write_all(&b"<xdp:xdp/>".repeat(2000)).unwrap();
    e.finish().unwrap();
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [] /XFA 6 0 R >> >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << >> >>"
                .to_vec(),
        ),
        (4, stream_body("", b"0 0 1 rg 20 100 50 20 re f")),
    ];
    let mut x = format!("<< /Filter /FlateDecode /Length {} >>\nstream\n", z.len()).into_bytes();
    x.extend(&z);
    x.extend(b"\nendstream");
    objs.push((6, x));
    let pdf = plain(&objs);
    let opts = || RedactOptions::new().remove_javascript(true);
    redact_at(&pdf, 1 << 20, opts()).expect("with room");
    let r = redact_at(&pdf, 10_000, opts());
    assert!(
        matches!(
            r,
            Err(Error::LimitExceeded {
                limit: "max_total_decoded_bytes",
                ..
            })
        ),
        "{r:?}"
    );
}

fn plain(objs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (n, body) in objs {
        offs.push((*n, out.len()));
        out.extend(format!("{n} 0 obj\n").as_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let top = objs.iter().map(|o| o.0).max().unwrap();
    let x = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", top + 1).as_bytes());
    for n in 1..=top {
        match offs.iter().find(|o| o.0 == n) {
            Some((_, o)) => out.extend(format!("{o:010} 00000 n \n").as_bytes()),
            None => out.extend(b"0000000000 65535 f \n"),
        }
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
            top + 1
        )
        .as_bytes(),
    );
    out
}

#[test]
fn a_type3_redaction_is_monotone_in_the_reference_budget() {
    // The same over max_reference_depth: whether a Type 3 font is there
    // to prune is never read as "none" for the limit.
    let pdf = doc(TYPE3);
    let mut done_at = None;
    for n in 1..400 {
        let l = Limits::default().with_max_reference_depth(n);
        let r = Document::from_bytes_with_limits(&pdf, l.clone())
            .and_then(|d| redact(&d, &[(0, vec![RECT])], &RedactOptions::new().with_limits(l)));
        match r {
            Ok(_) => {
                done_at.get_or_insert(n);
            }
            Err(Error::LimitExceeded { .. }) => {
                assert!(
                    done_at.is_none(),
                    "done at {}, refused at {n}",
                    done_at.unwrap()
                );
            }
            Err(e) => panic!("{n}: {e:?}"),
        }
    }
    assert!(done_at.is_some());
}
