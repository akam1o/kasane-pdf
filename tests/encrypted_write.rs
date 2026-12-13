//! Writing an encrypted document: the output keeps the document's
//! encryption (its `/Encrypt` dictionary, `/ID`, key and methods) and
//! reopens with the same password; what was written is encrypted (no
//! plaintext string in the file) and decrypts to what the edit made.

mod common;

use common::fixture;
use kasane_pdf::{extract_text, Dict, Document, Object, OpenOptions, Rect, TextOptions};

fn bytes(name: &str) -> Vec<u8> {
    std::fs::read(fixture(&format!("encrypted/{name}"))).unwrap()
}

/// Every fixture with its password (`None`: the empty user password).
const FIXTURES: &[(&str, Option<&str>)] = &[
    ("enc_r2_rc4_40.pdf", None),
    ("enc_r3_rc4_128.pdf", Some("usr")),
    ("enc_r4_aes128.pdf", Some("usr")),
    ("enc_r4_aes128_objstm.pdf", None),
    ("enc_r4_rc4_objstm.pdf", None),
    ("enc_r5_aes256.pdf", None),
    ("enc_r6_aes256.pdf", Some("usr")),
    ("enc_r6_aes256_empty.pdf", None),
];

fn open(data: &[u8], pw: Option<&str>) -> Document {
    let o = match pw {
        Some(p) => OpenOptions::new().with_password(p),
        None => OpenOptions::new(),
    };
    Document::open(data, &o).unwrap()
}

const TITLE: &[u8] = b"kasane-edited-title";

fn title(doc: &Document) -> Option<Vec<u8>> {
    let info = doc.deref(doc.trailer().get(b"Info".as_slice())?).ok()?;
    match info.as_dict()?.get(b"Title".as_slice())? {
        Object::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn annots(doc: &Document) -> usize {
    let p = doc.resolve(doc.pages()[0].object_ref().unwrap()).unwrap();
    match p.as_dict().unwrap().get(b"Annots".as_slice()) {
        Some(a) => doc.deref(a).unwrap().as_array().map_or(0, |a| a.len()),
        None => 0,
    }
}

fn codes(doc: &Document) -> Vec<u32> {
    extract_text(doc, &doc.pages()[0], &TextOptions::default())
        .unwrap()
        .chars
        .iter()
        .map(|c| c.code)
        .collect()
}

#[test]
fn an_incremental_save_keeps_the_encryption() {
    for &(name, pw) in FIXTURES {
        let input = bytes(name);
        let doc = open(&input, pw);
        let before = annots(&doc);
        let mut e = doc.edit().unwrap();
        e.add_square(
            0,
            Rect {
                llx: 10.0,
                lly: 10.0,
                urx: 50.0,
                ury: 50.0,
            },
            [1.0, 0.0, 0.0],
            1.0,
        )
        .unwrap();
        let mut d = Dict::new();
        d.insert(b"Title".to_vec(), Object::String(TITLE.to_vec()));
        e.set_info(d).unwrap();
        let out = e
            .save_incremental()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(out.starts_with(&input), "{name}");
        if let Ok(dir) = std::env::var("KASANE_ENC_DUMP") {
            std::fs::write(format!("{dir}/inc-{name}"), &out).unwrap();
        }
        // The new revision's strings are encrypted.
        assert!(
            !out.windows(TITLE.len()).any(|w| w == TITLE),
            "{name}: plaintext title in the file"
        );
        let saved = open(&out, pw);
        assert_eq!(
            saved.encryption().unwrap(),
            doc.encryption().unwrap(),
            "{name}"
        );
        assert_eq!(title(&saved).as_deref(), Some(TITLE), "{name}");
        assert_eq!(annots(&saved), before + 1, "{name}");
        assert_eq!(codes(&saved), codes(&doc), "{name}");
    }
}

#[test]
fn a_full_rewrite_keeps_the_encryption() {
    for &(name, pw) in FIXTURES {
        let input = bytes(name);
        let doc = open(&input, pw);
        let out = kasane_pdf::rewrite(&doc).unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Ok(dir) = std::env::var("KASANE_ENC_DUMP") {
            std::fs::write(format!("{dir}/rw-{name}"), &out).unwrap();
        }
        let saved = open(&out, pw);
        assert_eq!(
            saved.encryption().unwrap(),
            doc.encryption().unwrap(),
            "{name}"
        );
        assert_eq!(title(&saved), title(&doc), "{name}");
        assert_eq!(codes(&saved), codes(&doc), "{name}");
        // The title is a string of the document: never in the clear.
        let t = title(&doc).unwrap();
        assert!(!out.windows(t.len()).any(|w| w == t), "{name}");
        // Repeatable.
        assert_eq!(
            kasane_pdf::rewrite(&open(&input, pw)).unwrap(),
            out,
            "{name}"
        );
    }
}

#[test]
fn an_edited_rewrite_keeps_the_encryption() {
    for &(name, pw) in FIXTURES {
        let doc = open(&bytes(name), pw);
        let before = annots(&doc);
        let mut e = doc.edit().unwrap();
        e.add_square(
            0,
            Rect {
                llx: 10.0,
                lly: 10.0,
                urx: 50.0,
                ury: 50.0,
            },
            [1.0, 0.0, 0.0],
            1.0,
        )
        .unwrap();
        let out = e.rewrite().unwrap_or_else(|e| panic!("{name}: {e}"));
        let saved = open(&out, pw);
        assert_eq!(annots(&saved), before + 1, "{name}");
        assert_eq!(codes(&saved), codes(&doc), "{name}");
    }
}

#[test]
fn redaction_of_an_encrypted_document_is_refused() {
    let doc = open(&bytes("enc_r6_aes256_empty.pdf"), None);
    let r = kasane_pdf::redact(
        &doc,
        &[(0, vec![(0.0, 0.0, 10.0, 10.0)])],
        &kasane_pdf::RedactOptions::new(),
    );
    assert!(
        matches!(&r, Err(kasane_pdf::Error::Unsupported { feature, .. }) if feature.contains("encrypted")),
        "{r:?}"
    );
}

/// The output decrypted by qpdf (`None` without qpdf): a reader that is
/// not kasane-pdf, so an error made alike in encryption and decryption
/// would not pass.
fn qpdf_decrypted(out: &[u8], pw: Option<&str>) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("kasane-encw-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let (src, dst) = (dir.join("in.pdf"), dir.join("out.pdf"));
    std::fs::write(&src, out).ok()?;
    let status = std::process::Command::new("qpdf")
        .arg(format!("--password={}", pw.unwrap_or("")))
        .arg("--decrypt")
        .arg("--warning-exit-0")
        .arg(&src)
        .arg(&dst)
        .status()
        .ok()?;
    let plain = std::fs::read(&dst).ok();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success(), "qpdf could not decrypt the output");
    plain
}

#[test]
fn qpdf_decrypts_what_both_writers_wrote() {
    for &(name, pw) in FIXTURES {
        let doc = open(&bytes(name), pw);
        let mut e = doc.edit().unwrap();
        let mut d = Dict::new();
        d.insert(b"Title".to_vec(), Object::String(TITLE.to_vec()));
        e.set_info(d).unwrap();
        let outs = [
            kasane_pdf::rewrite(&doc).unwrap(),
            e.save_incremental().unwrap(),
        ];
        for (i, out) in outs.iter().enumerate() {
            let Some(plain) = qpdf_decrypted(out, pw) else {
                eprintln!("qpdf not installed: skipped");
                return;
            };
            let p = Document::from_bytes(&plain).unwrap();
            assert!(p.encryption().is_none(), "{name}");
            assert_eq!(codes(&p), codes(&doc), "{name} writer {i}");
            if i == 1 {
                assert_eq!(title(&p).as_deref(), Some(TITLE), "{name}");
            } else {
                assert_eq!(title(&p), title(&doc), "{name}");
            }
        }
    }
}

#[test]
fn a_stream_nested_in_a_value_is_refused() {
    // Streams are indirect objects; one given as a direct value would
    // be written inline, outside the encryption.
    let doc = open(&bytes("enc_r6_aes256_empty.pdf"), None);
    let mut e = doc.edit().unwrap();
    let mut d = Dict::new();
    d.insert(
        b"Zz".to_vec(),
        Object::Stream {
            dict: Dict::new(),
            data: b"NESTED-PLAINTEXT".to_vec(),
        },
    );
    e.set_info(d).unwrap();
    let r = e.save_incremental();
    assert!(matches!(&r, Err(kasane_pdf::Error::Structure(_))), "{r:?}");
}
