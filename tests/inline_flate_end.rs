//! Where inline FlateDecode image data ends: at the first of (at most
//! 256) whitespace-delimited `EI`s whose preceding bytes are a complete
//! zlib stream (§8.9.7). The data is inflated once, whatever the number
//! of candidates, and what that inflate delivers counts against the
//! operation's `max_total_decoded_bytes`; a budget refusal ends the
//! parse — it is never a reason to try another candidate. Synthetic
//! documents only.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{Document, Error, Limits, Operation};
use std::io::Write;

fn zlib(data: &[u8], level: flate2::Compression) -> Vec<u8> {
    let mut z = Vec::new();
    let mut e = flate2::write::ZlibEncoder::new(&mut z, level);
    e.write_all(data).unwrap();
    e.finish().unwrap();
    z
}

const HEAD: &[u8] = b"q 1 0 0 1 0 0 cm BI /W 4 /H 4 /CS /G /BPC 8 /F /Fl ID ";

/// A page whose content is HEAD, `data`, then `tail`.
fn page(data: &[u8], tail: &[u8]) -> (Vec<u8>, u64) {
    let content = [HEAD, data, tail].concat();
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

fn ops(pdf: &[u8], limits: Limits) -> Result<Vec<Operation>, Error> {
    let d = Document::from_bytes_with_limits(pdf, limits)?;
    d.page_operations(&d.pages()[0])
}

/// The inline image's data bytes, and the operator after it.
fn image_data(ops: &[Operation]) -> (Vec<u8>, String) {
    let i = ops
        .iter()
        .position(|o| matches!(o, Operation::InlineImage { .. }))
        .expect("an inline image");
    let Operation::InlineImage { data, .. } = &ops[i] else {
        unreachable!()
    };
    (data.clone(), format!("{:?}", ops[i + 1]))
}

fn budget(n: u64) -> Limits {
    Limits::default().with_max_total_decoded_bytes(n)
}

#[test]
fn the_data_ends_where_its_zlib_stream_does() {
    let z = zlib(&[0x80; 16], flate2::Compression::best());
    let (pdf, _) = page(&z, b" EI Q");
    let (data, next) = image_data(&ops(&pdf, Limits::default()).unwrap());
    assert_eq!(data, z);
    assert!(
        next.contains("RestoreState") || next.contains("Q"),
        "{next}"
    );
}

#[test]
fn an_ei_inside_the_compressed_bytes_is_not_the_end() {
    // A stored (uncompressed) deflate block carries ` EI ` verbatim:
    // a delimited EI before the stream's end.
    let z = zlib(b"ab EI cdefghijklm", flate2::Compression::none());
    assert!(z.windows(4).any(|w| w == b" EI "));
    let (pdf, _) = page(&z, b" EI Q");
    let (data, _) = image_data(&ops(&pdf, Limits::default()).unwrap());
    assert_eq!(data, z);
}

#[test]
fn no_complete_stream_no_image() {
    let z = zlib(&[0x80; 16], flate2::Compression::best());
    for (name, data, tail) in [
        // cut short: the delimited EI comes before the stream's end
        ("truncated", &z[..z.len() - 3], &b" EI Q"[..]),
        // trailing bytes: no EI closes exactly the stream
        (
            "junk",
            &[&z[..], &b"x"[..]].concat()[..],
            &b" EI  EI  EI Q"[..],
        ),
        // no delimited EI at all
        ("no EI", &z[..], &b"Q"[..]),
    ] {
        let (pdf, _) = page(data, tail);
        let r = ops(&pdf, Limits::default());
        assert!(matches!(r, Err(Error::Parse(_))), "{name}: {r:?}");
    }
}

#[test]
fn a_stream_beyond_max_stream_bytes_closes_nothing() {
    let z = zlib(&vec![0; 4096], flate2::Compression::best());
    let (pdf, _) = page(&z, b" EI Q");
    ops(&pdf, Limits::default().with_max_stream_bytes(4096)).unwrap();
    let r = ops(&pdf, Limits::default().with_max_stream_bytes(4095));
    assert!(matches!(r, Err(Error::Parse(_))), "{r:?}");
}

/// The smallest budget page_operations is done at, and the outcome one
/// byte below it.
fn threshold(pdf: &[u8]) -> (u64, Result<Vec<Operation>, Error>) {
    let (mut lo, mut hi) = (1u64, 1 << 24);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if ops(pdf, budget(mid)).is_ok() {
            hi = mid
        } else {
            lo = mid + 1
        }
    }
    (lo, ops(pdf, budget(lo - 1)))
}

#[test]
fn the_inflate_is_paid_once_whatever_the_candidates() {
    // 4096 bytes inflated: the content's own bytes plus 4096, with one
    // candidate or 200 (the 199 before it fail: junk precedes them).
    let z = zlib(&vec![7; 4096], flate2::Compression::best());
    let (one, n1) = page(&z, b" EI Q");
    let (t1, below) = threshold(&one);
    assert_eq!(t1, n1 + 4096);
    assert!(
        matches!(
            below,
            Err(Error::LimitExceeded {
                limit: "max_total_decoded_bytes",
                ..
            })
        ),
        "{below:?}"
    );
    // Candidates before the stream ends: delimited EIs inside a stored
    // block, 200 of them.
    let payload: Vec<u8> = b" EI ".repeat(200);
    let zs = zlib(&payload, flate2::Compression::none());
    let (many, nm) = page(&zs, b" EI Q");
    let (data, _) = image_data(&ops(&many, Limits::default()).unwrap());
    assert_eq!(data, zs);
    let (tm, below) = threshold(&many);
    assert_eq!(tm, nm + payload.len() as u64);
    assert!(
        matches!(
            below,
            Err(Error::LimitExceeded {
                limit: "max_total_decoded_bytes",
                ..
            })
        ),
        "a refusal is not a reason to try another EI: {below:?}"
    );
}

/// The rule as stated, applied candidate by candidate: the first of at
/// most 256 delimited `EI`s (whitespace or the start before it; the end,
/// whitespace or a delimiter after it) whose preceding bytes — less one
/// whitespace byte — inflate to the end and consume all of them.
fn reference_end(input: &[u8], start: usize) -> Option<usize> {
    let white = |b: u8| matches!(b, 0 | 9 | 10 | 12 | 13 | 32);
    let mut tries = 0;
    let mut i = start;
    while i + 2 <= input.len() {
        let delimited = &input[i..i + 2] == b"EI"
            && (i == start || white(input[i - 1]))
            && (i + 2 == input.len()
                || white(input[i + 2])
                || matches!(input[i + 2], b'/' | b'[' | b'<' | b'(' | b'%'));
        if delimited {
            tries += 1;
            if tries > 256 {
                return None;
            }
            let end = if i > start && white(input[i - 1]) {
                i - 1
            } else {
                i
            };
            let data = &input[start..end];
            let mut d = flate2::read::ZlibDecoder::new(data);
            let mut sink = Vec::new();
            if std::io::Read::read_to_end(&mut d, &mut sink).is_ok()
                && d.total_in() == data.len() as u64
            {
                return Some(end);
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

#[test]
fn the_same_end_as_trying_every_candidate() {
    // Deterministic cases: stored blocks with EIs inside, compressed
    // data, cut short or followed by junk, data whose last byte is a
    // whitespace-class byte, EI right after the data.
    let mut seed = 0x9e37_79b9_u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut ends_white = 0;
    for case in 0..400 {
        let len = 1 + (next() % 64) as usize;
        let payload: Vec<u8> = (0..len)
            .map(|_| match next() % 5 {
                0 => b' ',
                1 => b'E',
                2 => b'I',
                3 => b'\n',
                _ => (next() % 256) as u8,
            })
            .collect();
        let level = if next() % 2 == 0 {
            flate2::Compression::none()
        } else {
            flate2::Compression::best()
        };
        let mut data = zlib(&payload, level);
        match next() % 4 {
            0 => data.truncate(data.len().saturating_sub(1 + (next() % 4) as usize)),
            1 => data.push(b'x'),
            _ => {}
        }
        if data
            .last()
            .is_some_and(|b| matches!(b, 0 | 9 | 10 | 12 | 13 | 32))
        {
            ends_white += 1;
        }
        let sep: &[u8] = match next() % 3 {
            0 => b" EI Q",
            1 => b"EI Q",
            // a later candidate, in a comment once the image has ended
            _ => b" EI % EI\nQ",
        };
        let (pdf, _) = page(&data, sep);
        let content = [HEAD, &data[..], sep].concat();
        let want = reference_end(&content, HEAD.len());
        let got = ops(&pdf, Limits::default())
            .ok()
            .map(|o| image_data(&o).0.len() + HEAD.len());
        match want {
            Some(end) => assert_eq!(got, Some(end), "case {case}"),
            None => assert_eq!(got, None, "case {case}"),
        }
    }
    assert!(ends_white > 0, "no case ended in a whitespace byte");
}

#[test]
fn at_most_256_candidates() {
    // A stored block with `m` delimited EIs inside: the stream ends at
    // candidate m + 1.
    for (m, closes) in [(255, true), (256, false)] {
        let zs = zlib(&b" EI ".repeat(m), flate2::Compression::none());
        let (pdf, _) = page(&zs, b" EI Q");
        let r = ops(&pdf, Limits::default());
        assert_eq!(r.is_ok(), closes, "{m}: {r:?}");
        if !closes {
            assert!(matches!(r, Err(Error::Parse(_))), "{r:?}");
        }
    }
}

#[test]
fn output_pending_when_the_input_runs_out_still_ends_the_image() {
    // More output than one read delivers is still owed when the bytes up
    // to the EI are all fed: 64 KiB of zeros compressed, and stored
    // blocks holding an EI, then 64 KiB more.
    let big = zlib(&vec![0; 64 * 1024], flate2::Compression::best());
    let (pdf, _) = page(&big, b" EI Q");
    let (data, _) = image_data(&ops(&pdf, Limits::default()).unwrap());
    assert_eq!(data, big);
    let mut mixed = Vec::new();
    {
        let mut e = flate2::write::ZlibEncoder::new(&mut mixed, flate2::Compression::none());
        e.write_all(b"ab EI cd").unwrap();
        e.flush().unwrap();
        e.write_all(&vec![0; 64 * 1024]).unwrap();
        e.finish().unwrap();
    }
    let (pdf, _) = page(&mixed, b" EI Q");
    let (data, _) = image_data(&ops(&pdf, Limits::default()).unwrap());
    assert_eq!(data, mixed);
}
