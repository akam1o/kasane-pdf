//! Type 1 and Type 3 `/Widths` entries read under a work limit (#99
//! propagates `LimitExceeded` from them instead of taking a zero
//! advance): text extraction refuses, the redaction diagnosis is
//! incomplete or refused, and `redact` refuses the page — never a
//! partial result presented as complete. With room, the advances (the
//! text geometry) are those of the widths. Synthetic documents only.

use kasane_pdf::{
    diagnose_redaction, extract_text, redact, Document, Error, Limits, RedactOptions, TextOptions,
};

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

const TYPE1: &[u8] =
    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding \
    /FirstChar 65 /LastChar 66 /Widths [6 0 R 6 0 R] >>";
const TYPE3: &[u8] = b"<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 700] /FontMatrix [.001 0 0 .001 0 0] \
    /CharProcs << /A 7 0 R /B 7 0 R >> /Encoding << /Differences [65 /A /B] >> /FirstChar 65 /LastChar 66 \
    /Widths [6 0 R 6 0 R] /Resources << >> >>";

fn tight() -> Limits {
    Limits::default().with_max_total_decoded_bytes(3000)
}

/// With room the advances are the widths; under the limit extraction
/// refuses, the diagnosis is incomplete for the limit, and `redact`
/// refuses for the limit — never a result with zero-width glyphs, or a
/// complete diagnosis.
fn width_reads_cut_short_are_refusals_not_results(name: &str, font: &[u8]) {
    let pdf = doc(font);
    // With room: the advances are the widths (600 / 1000 x 10).
    let d = Document::from_bytes(&pdf).unwrap();
    let t = extract_text(&d, &d.pages()[0], &TextOptions::new()).unwrap();
    assert_eq!(t.chars.len(), 2, "{name}");
    for c in &t.chars {
        assert!(
            (c.advance.0 - 6.0).abs() < 0.01,
            "{name}: advance {}",
            c.advance.0
        );
    }
    assert!(
        (t.chars[1].origin.0 - t.chars[0].origin.0 - 6.0).abs() < 0.01,
        "{name}"
    );

    // Under the limit: refused, never zero-width glyphs.
    let d = Document::from_bytes_with_limits(&pdf, tight()).unwrap();
    let e = extract_text(&d, &d.pages()[0], &TextOptions::new().with_limits(tight()));
    assert!(
        matches!(e, Err(Error::LimitExceeded { .. })),
        "{name}: extraction {:?}",
        e.map(|t| t.chars.len())
    );
    // The diagnosis: incomplete because of the limit (or refused for it).
    let rect = (10.0, 90.0, 290.0, 130.0);
    match diagnose_redaction(&d, 0, &[rect], &tight()) {
        Err(e) => assert!(
            matches!(e, Error::LimitExceeded { .. }),
            "{name}: diagnosis {e:?}"
        ),
        Ok(diag) => {
            let why = diag.incomplete.map(|i| i.reason).unwrap_or_default();
            assert!(
                why.contains("max_total_decoded_bytes"),
                "{name}: diagnosis incomplete: {why:?}"
            );
        }
    }
    // `redact` of that text: refused for the limit (no partial edit).
    let r = redact(
        &d,
        &[(0, vec![rect])],
        &RedactOptions::new().with_limits(tight()),
    );
    assert!(
        matches!(r, Err(Error::LimitExceeded { .. })),
        "{name}: redact {:?}",
        r.err()
    );
}

#[test]
fn type1_width_reads_cut_short_are_refusals_not_results() {
    width_reads_cut_short_are_refusals_not_results("Type 1", TYPE1);
}

#[test]
fn type3_width_reads_cut_short_are_refusals_not_results() {
    width_reads_cut_short_are_refusals_not_results("Type 3", TYPE3);
}
