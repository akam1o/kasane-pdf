//! `redact` returns a redaction only when its checks of the output were
//! complete: a copy of removed content kept where nothing reads it is
//! found whatever its encoding — a stream whose data does not decode
//! (a wrong or missing zlib checksum, a cut deflate stream) cannot be
//! checked and refuses, and so does a work limit reached checking.
//! Normal documents are redacted as before, at every budget that covers
//! the work. Synthetic documents only.

mod common;

use common::build_pdf;
use kasane_pdf::{redact, Document, Error, Limits, RedactOptions};
use std::io::Write;

const MARK: &[u8] = b"page-0-MARKER";

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut z = Vec::new();
    let mut e = flate2::write::ZlibEncoder::new(&mut z, flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap();
    z
}

fn flate_obj(body: &[u8]) -> Vec<u8> {
    let mut o = format!(
        "<< /Filter /FlateDecode /Length {} >>\nstream\n",
        body.len()
    )
    .into_bytes();
    o.extend(body);
    o.extend(b"\nendstream");
    o
}

fn content(i: u32) -> Vec<u8> {
    let mut c = format!("0 0 1 rg 10 10 20 20 re f % page-{i}-MARKER\n").into_bytes();
    c.resize(2000, b' ');
    c
}

/// How the copy of page 0's original content is kept.
#[derive(Clone, Copy, Debug)]
enum Copy {
    None,
    /// The same bytes, ASCIIHex.
    Hex,
    /// Flate with a wrong Adler-32.
    WrongChecksum,
    /// Flate without its Adler-32.
    MissingChecksum,
}

/// `pages` pages of Flate content; the last page keeps `copy` of page
/// 0's original content under a key nothing reads.
fn doc(pages: u32, copy: Copy) -> Vec<u8> {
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
        let extra = if !matches!(copy, Copy::None) && i == pages - 1 {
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
        objs.push((4 + 2 * i, flate_obj(&zlib(&content(i)))));
    }
    let z = zlib(&content(0));
    match copy {
        Copy::None => {}
        Copy::Hex => {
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
        Copy::WrongChecksum => {
            let mut w = z.clone();
            let n = w.len();
            w[n - 1] ^= 0xff;
            objs.push((99, flate_obj(&w)));
        }
        Copy::MissingChecksum => objs.push((99, flate_obj(&z[..z.len() - 4]))),
    }
    build_pdf(&objs)
}

const WHOLE: (f64, f64, f64, f64) = (0.0, 0.0, 100.0, 100.0);

fn at(pdf: &[u8], budget: Option<u64>, opts: RedactOptions) -> Result<Vec<u8>, Error> {
    let l = match budget {
        Some(n) => Limits::default().with_max_total_decoded_bytes(n),
        None => Limits::default(),
    };
    let d = Document::from_bytes_with_limits(pdf, l.clone())?;
    redact(&d, &[(0, vec![WHOLE])], &opts.with_limits(l)).map(|r| r.output)
}

/// The marker, in the raw bytes or in any stream decoded the way lenient
/// readers do (zlib without insisting on its checksum).
fn holds_mark(pdf: &[u8]) -> bool {
    let hex: String = MARK.iter().map(|b| format!("{b:02x}")).collect();
    if pdf.windows(MARK.len()).any(|w| w == MARK)
        || pdf.windows(hex.len()).any(|w| w == hex.as_bytes())
    {
        return true;
    }
    let mut i = 0;
    while let Some(k) = pdf[i..].windows(6).position(|w| w == b"stream") {
        // `stream` (not the end of `endstream`), then CRLF or LF (§7.3.8.1)
        if i + k >= 3 && &pdf[i + k - 3..i + k] == b"end" {
            i += k + 6;
            continue;
        }
        let mut start = i + k + 6;
        if pdf.get(start) == Some(&b'\r') {
            start += 1;
        }
        if pdf.get(start) != Some(&b'\n') {
            i = start;
            continue;
        }
        start += 1;
        let end = pdf[start..]
            .windows(9)
            .position(|w| w == b"endstream")
            .map_or(pdf.len(), |e| start + e);
        if end > start + 2 {
            let mut out = Vec::new();
            let _ = std::io::Read::read_to_end(
                &mut flate2::read::DeflateDecoder::new(&pdf[start + 2..end]),
                &mut out,
            );
            if out.windows(MARK.len()).any(|w| w == MARK) {
                return true;
            }
        }
        i = end;
    }
    false
}

#[test]
fn a_copy_whose_checksum_is_wrong_or_missing_is_never_accepted() {
    for copy in [Copy::WrongChecksum, Copy::MissingChecksum] {
        let pdf = doc(2, copy);
        for opts in [
            RedactOptions::new(),
            RedactOptions::new().refuse_uninspected(false),
        ] {
            let r = at(&pdf, None, opts);
            assert!(
                matches!(&r, Err(Error::Unsupported { feature, .. }) if feature.contains("cannot be checked")),
                "{copy:?}: {r:?}"
            );
        }
    }
}

#[test]
fn a_kept_copy_is_never_accepted_at_any_budget() {
    // The budget path, the decoder path, and both together.
    for copy in [Copy::Hex, Copy::WrongChecksum, Copy::MissingChecksum] {
        let pdf = doc(8, copy);
        for n in (500..40_000).step_by(500).map(Some).chain([None]) {
            if let Ok(out) = at(&pdf, n, RedactOptions::new()) {
                assert!(!holds_mark(&out), "{copy:?}: copy accepted at {n:?}");
            }
        }
    }
}

/// The smallest budget a redaction of `pdf` is done at.
fn threshold(pdf: &[u8]) -> u64 {
    let (mut lo, mut hi) = (1u64, 1 << 24);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if at(pdf, Some(mid), RedactOptions::new()).is_ok() {
            hi = mid
        } else {
            lo = mid + 1
        }
    }
    lo
}

#[test]
fn a_normal_document_is_redacted_from_its_budget_on() {
    let pdf = doc(3, Copy::None);
    let full = at(&pdf, None, RedactOptions::new()).expect("redacted with the default limits");
    assert!(!holds_mark(&full));
    let t = threshold(&pdf);
    let below = at(&pdf, Some(t - 1), RedactOptions::new());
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
    for n in [t, t + 1] {
        assert_eq!(
            at(&pdf, Some(n), RedactOptions::new()).unwrap(),
            full,
            "{n}"
        );
    }
}

#[test]
fn independent_calls_on_one_document_each_get_the_whole_budget() {
    let pdf = doc(3, Copy::None);
    let t = threshold(&pdf);
    let l = Limits::default().with_max_total_decoded_bytes(t);
    let d = Document::from_bytes_with_limits(&pdf, l.clone()).unwrap();
    let opts = RedactOptions::new().with_limits(l.clone());
    let first = redact(&d, &[(0, vec![WHOLE])], &opts).unwrap().output;
    for _ in 0..3 {
        assert_eq!(
            redact(&d, &[(0, vec![WHOLE])], &opts).unwrap().output,
            first
        );
    }
    // A refused call leaves nothing behind for the next.
    let small = Limits::default().with_max_total_decoded_bytes(t - 1);
    let d = Document::from_bytes_with_limits(&pdf, small.clone()).unwrap();
    for _ in 0..3 {
        assert!(redact(
            &d,
            &[(0, vec![WHOLE])],
            &RedactOptions::new().with_limits(small.clone())
        )
        .is_err());
    }
}

#[test]
fn a_document_with_a_stream_nothing_decodes_but_no_copy_is_still_checked() {
    // An image-only filter on a stream nothing draws is compared by its
    // stored bytes (no reader decodes it into content): not a refusal.
    let mut pdf_objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Extra 9 0 R >>"
                .to_vec(),
        ),
        (4, flate_obj(&zlib(&content(0)))),
    ];
    pdf_objs.push((
        9,
        b"<< /Filter /JBIG2Decode /Length 3 >>\nstream\nabc\nendstream".to_vec(),
    ));
    let pdf = build_pdf(&pdf_objs);
    let out = at(&pdf, None, RedactOptions::new()).expect("redacted");
    assert!(!holds_mark(&out));
}

#[test]
fn a_refused_redaction_writes_nothing() {
    let dir = std::env::temp_dir().join(format!("kasane-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("in.pdf");
    let pdf = doc(2, Copy::WrongChecksum);
    std::fs::write(&input, &pdf).unwrap();
    let run = |output: &std::path::Path| {
        std::process::Command::new(env!("CARGO_BIN_EXE_kasane-pdf"))
            .arg("redact")
            .arg(&input)
            .args(["--page", "1", "--rect", "0", "0", "100", "100", "--output"])
            .arg(output)
            .output()
            .unwrap()
    };
    // No output where there was none...
    let fresh = dir.join("fresh.pdf");
    let r = run(&fresh);
    assert!(!r.status.success());
    assert!(!fresh.exists(), "a refused redaction wrote an output");
    // ...an existing file left as it was, and the input untouched.
    let existing = dir.join("existing.pdf");
    std::fs::write(&existing, b"previous").unwrap();
    assert!(!run(&existing).status.success());
    assert_eq!(std::fs::read(&existing).unwrap(), b"previous");
    assert_eq!(std::fs::read(&input).unwrap(), pdf);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A copy under a filter kasane does not know, or `/Crypt` (readers pass
/// an unencrypted document's crypt filter through, and some skip an
/// unknown filter), cannot be checked: refused.
#[test]
fn a_copy_under_a_filter_readers_skip_is_refused() {
    let z = zlib(&content(0));
    for filters in [
        "[/Crypt /FlateDecode]",
        "[/Crypt /FlateDecode] /DecodeParms [<< /Name /Identity >> null]",
        "[/Bogus /FlateDecode]",
        "[/FlateDecode /Bogus]",
    ] {
        let mut copy =
            format!("<< /Filter {filters} /Length {} >>\nstream\n", z.len()).into_bytes();
        copy.extend(&z);
        copy.extend(b"\nendstream");
        let pdf = build_pdf(&[
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /XPriv 9 0 R >>".to_vec(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
            ),
            (4, flate_obj(&z)),
            (9, copy),
        ]);
        let r = at(&pdf, None, RedactOptions::new());
        assert!(
            matches!(&r, Err(Error::Unsupported { feature, .. }) if feature.contains("cannot be checked")),
            "{filters}: {r:?}"
        );
    }
}

/// Streams readers decode and kasane decodes as they do are checked,
/// not refused: images with PNG or TIFF predictors at 1, 4 and 16 bits
/// and five colours, an empty Flate stream — and an image-only filter after byte filters is compared by
/// the bytes before it.
#[test]
fn valid_streams_readers_decode_are_checked_not_refused() {
    let image = |parms: &str, raw: &[u8]| {
        let z = zlib(raw);
        let mut o = format!(
            "<< /Type /XObject /Subtype /Image /Width 8 /Height 2 /ColorSpace /DeviceGray \
             /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms {parms} /Length {} >>\nstream\n",
            z.len()
        )
        .into_bytes();
        o.extend(&z);
        o.extend(b"\nendstream");
        o
    };
    let carried: Vec<Vec<u8>> = vec![
        image(
            "<< /Predictor 15 /BitsPerComponent 1 /Columns 8 >>",
            b"\x00\xff\x02\x00",
        ),
        image(
            "<< /Predictor 15 /BitsPerComponent 16 /Columns 2 >>",
            b"\x00\x01\x02\x03\x04",
        ),
        image(
            "<< /Predictor 15 /Colors 5 /Columns 1 >>",
            b"\x01\x01\x02\x03\x04\x05",
        ),
        image(
            "<< /Predictor 2 /BitsPerComponent 4 /Columns 4 >>",
            b"\x11\x1f",
        ),
        image(
            "<< /Predictor 12 /Columns 4 >>",
            b"\x02\x01\x02\x03\x04\x02\x01\x01\x01\x01",
        ),
        b"<< /Filter /FlateDecode /Length 0 >>\nstream\n\nendstream".to_vec(),
        b"<< /Filter [/ASCIIHexDecode /DCTDecode] /Length 5 >>\nstream\nffd8>\nendstream".to_vec(),
    ];
    for (i, obj) in carried.into_iter().enumerate() {
        let pdf = build_pdf(&[
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /XPriv 9 0 R >>".to_vec(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
            ),
            (4, flate_obj(&zlib(&content(0)))),
            (9, obj),
        ]);
        let r = at(&pdf, None, RedactOptions::new());
        assert!(r.is_ok(), "case {i}: {r:?}");
    }
}

/// A copy hidden in front of an image-only filter (the bytes the byte
/// filters before it give are the original content) is found by those
/// bytes.
#[test]
fn a_copy_before_an_image_filter_is_found() {
    let z = zlib(&content(0));
    let hex: String = z.iter().map(|b| format!("{b:02x}")).collect();
    let mut copy = format!(
        "<< /Filter [/ASCIIHexDecode /FlateDecode /DCTDecode] /Length {} >>\nstream\n",
        hex.len() + 1
    )
    .into_bytes();
    copy.extend(hex.as_bytes());
    copy.extend(b">\nendstream");
    let pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /XPriv 9 0 R >>".to_vec(),
        ),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
        ),
        (4, flate_obj(&z)),
        (9, copy),
    ]);
    let r = at(&pdf, None, RedactOptions::new());
    assert!(r.is_err(), "redacted with the copy kept: {r:?}");
}

/// TIFF predictor 2 encoding of `data`: one row of `columns` 1-bit or
/// 4-bit samples (`bpc`), `pad_bit` set in the row's padding.
fn tiff_sub_byte(data: &[u8], bpc: u32) -> Vec<u8> {
    // Samples are the bits (or nibbles) of `data`; differencing modulo
    // 2^bpc along the row, most significant first.
    let per_byte = 8 / bpc as usize;
    let mask = (1u16 << bpc) - 1;
    let samples: Vec<u16> = data
        .iter()
        .flat_map(|b| {
            (0..per_byte).map(move |k| ((*b as u16) >> (8 - bpc as usize * (k + 1))) & mask)
        })
        .collect();
    let n = samples.len() - 1; // the last sample is left out: padding
    let mut enc = Vec::with_capacity(n);
    for i in 0..n {
        let prev = if i == 0 { 0 } else { samples[i - 1] };
        enc.push(samples[i].wrapping_sub(prev) & mask);
    }
    let mut out = vec![0u8; data.len()];
    for (i, v) in enc.iter().enumerate() {
        let bit = i * bpc as usize;
        out[bit / 8] |= (*v as u8) << (8 - bpc as usize - bit % 8);
    }
    // The padding (the last sample's place) set: readers clear it.
    let last = out.len() - 1;
    out[last] |= mask as u8;
    out
}

fn copy_page(copy: Vec<u8>) -> Vec<u8> {
    let mut c = content(0);
    // The last byte's low bits are padding for the sub-byte copies:
    // content ending in a space (0x20) has them zero.
    *c.last_mut().unwrap() = b' ';
    build_pdf(&[
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /XPriv 9 0 R >>".to_vec(),
        ),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
        ),
        (4, flate_obj(&zlib(&c))),
        (9, copy),
    ])
}

fn stream_with(dict: &str, body: &[u8]) -> Vec<u8> {
    let mut o = format!("<< {dict} /Length {} >>\nstream\n", body.len()).into_bytes();
    o.extend(body);
    o.extend(b"\nendstream");
    o
}

/// A copy kept with TIFF predictor 2 below 8 bits, its row padding set
/// (readers clear it and read the original), or with a partial last row
/// (readers disagree on it): never redacted with the copy kept.
#[test]
fn tiff_predicted_copies_are_refused() {
    let mut c = content(0);
    *c.last_mut().unwrap() = b' ';
    for bpc in [1u32, 4] {
        let enc = tiff_sub_byte(&c, bpc);
        let columns = c.len() * 8 / bpc as usize - 1;
        let pdf = copy_page(stream_with(
            &format!(
                "/Filter /FlateDecode /DecodeParms << /Predictor 2 /BitsPerComponent {bpc} /Columns {columns} >>"
            ),
            &zlib(&enc),
        ));
        let r = at(&pdf, None, RedactOptions::new());
        assert!(r.is_err(), "bpc {bpc}: redacted with the copy kept");
    }
    // 8 bits, /Columns 7, the length not a multiple of 7.
    assert!(!c.len().is_multiple_of(7));
    let pdf = copy_page(stream_with(
        "/Filter /FlateDecode /DecodeParms << /Predictor 2 /Columns 7 >>",
        &zlib(&c),
    ));
    let r = at(&pdf, None, RedactOptions::new());
    assert!(
        matches!(&r, Err(Error::Unsupported { feature, .. }) if feature.contains("cannot be checked")),
        "{r:?}"
    );
}

/// An indirect `/Filter` (Word and Ghostscript write them) is resolved:
/// such streams are checked, not refused; a copy under one is found.
#[test]
fn an_indirect_filter_is_resolved() {
    for filter in ["10 0 R", "[10 0 R]"] {
        let pdf = build_pdf(&[
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /XPriv 9 0 R >>".to_vec(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
            ),
            (4, flate_obj(&zlib(&content(0)))),
            (
                9,
                stream_with(&format!("/Filter {filter}"), &zlib(b"unrelated data")),
            ),
            (10, b"/FlateDecode".to_vec()),
        ]);
        let r = at(&pdf, None, RedactOptions::new());
        assert!(r.is_ok(), "{filter}: {r:?}");
        let pdf = build_pdf(&[
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /XPriv 9 0 R >>".to_vec(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
            ),
            (4, flate_obj(&zlib(&content(0)))),
            (
                9,
                stream_with(&format!("/Filter {filter}"), &zlib(&content(0))),
            ),
            (10, b"/FlateDecode".to_vec()),
        ]);
        let r = at(&pdf, None, RedactOptions::new());
        assert!(r.is_err(), "{filter}: redacted with the copy kept");
    }
}

/// A copy whose PNG-predicted last row is cut short: readers decode it
/// differently (one pads the row with zeros before undoing the filter,
/// and with the Up filter rebuilds the original row from the one above):
/// refused.
#[test]
fn a_png_predicted_copy_with_a_short_last_row_is_refused() {
    let c = content(0); // ends in rows of spaces
    let cols = 10;
    let mut enc = Vec::new();
    let mut prev = vec![0u8; cols];
    for row in c.chunks(cols) {
        enc.push(2u8); // Up
        enc.extend(row.iter().zip(&prev).map(|(a, b)| a.wrapping_sub(*b)));
        prev = row.to_vec();
    }
    enc.truncate(enc.len() - cols); // the last row: its filter byte only
    let pdf = copy_page(stream_with(
        "/Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 10 >>",
        &zlib(&enc),
    ));
    let r = at(&pdf, None, RedactOptions::new());
    assert!(
        matches!(&r, Err(Error::Unsupported { feature, .. }) if feature.contains("cannot be checked")),
        "{r:?}"
    );
}

/// Predictor parameters on a filter that ignores them (ASCIIHex), huge
/// ones included: no overflow, no refusal for them.
#[test]
fn predictor_parameters_a_filter_ignores_are_ignored() {
    let m = i64::MAX;
    for parms in [
        "<< /Predictor 2 /Columns 7 >>".to_string(),
        format!("<< /Predictor 2 /Columns {m} /Colors {m} /BitsPerComponent {m} >>"),
    ] {
        let pdf = copy_page(stream_with(
            &format!("/Filter /ASCIIHexDecode /DecodeParms {parms}"),
            b"616263>",
        ));
        let r = at(&pdf, None, RedactOptions::new());
        assert!(r.is_ok(), "{parms}: {r:?}");
    }
}

/// A copy whose filter or its parameters are written `/F` or `/DP`
/// (abbreviations some readers take on any stream): refused.
#[test]
fn a_copy_with_abbreviated_filter_keys_is_refused() {
    let mut c = content(0);
    *c.last_mut().unwrap() = b' ';
    let z = zlib(&c);
    for dict in [
        "/F /FlateDecode",
        "/F [/FlateDecode]",
        "/Filter /FlateDecode /DP << /Predictor 2 /Columns 10 >>",
    ] {
        let pdf = copy_page(stream_with(dict, &z));
        let r = at(&pdf, None, RedactOptions::new());
        assert!(
            matches!(&r, Err(Error::Unsupported { feature, .. }) if feature.contains("cannot be checked")),
            "{dict}: {r:?}"
        );
    }
}
