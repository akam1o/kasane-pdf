//! A reference in the input to an undefined object (ISO 32000-1
//! §7.3.10: the null object) never comes to name an object an edit
//! makes, whatever the order the writers walk the document in.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{redact, remove_region, Document, Error, Limits, Object, Rect, RedactOptions};

/// The first numbers an edit hands out (downward from u32::MAX - 1).
const TOP: u64 = u32::MAX as u64 - 1;

/// Page A (object 3, 100 × 100) and page B (object 4, 250 × 120),
/// listed in `kids` order; `a` and `b` are extra entries of each page.
fn two_pages(kids: &str, a: &str, b: &str, extra: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut o = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            format!("<< /Type /Pages /Kids [{kids}] /Count 2 /MediaBox [0 0 250 120] >>")
                .into_bytes(),
        ),
        (
            3,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R {a} >>")
                .into_bytes(),
        ),
        (
            4,
            format!("<< /Type /Page /Parent 2 0 R /Contents 6 0 R {b} >>").into_bytes(),
        ),
        (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
        (6, stream_obj("", b"0 0 1 rg 100 50 20 20 re f")),
    ];
    o.extend(extra.iter().cloned());
    build_pdf(&o)
}

const ORDERS: [&str; 2] = ["3 0 R 4 0 R", "4 0 R 3 0 R"];

fn page(d: &Document, a: bool) -> usize {
    d.pages()
        .iter()
        .position(|p| (p.media_box().urx == 100.0) == a)
        .unwrap()
}

/// Each element of page A's or B's `/Annots`: its `/Subtype`, or "null".
fn annots(d: &Document, a: bool) -> Vec<String> {
    let p = &d.pages()[page(d, a)];
    let pd = d.resolve(p.object_ref().unwrap()).unwrap();
    let Some(v) = pd.as_dict().unwrap().get(b"Annots".as_slice()).cloned() else {
        return vec![];
    };
    let Object::Array(v) = d.deref(&v).unwrap() else {
        return vec!["<not an array>".into()];
    };
    v.iter()
        .map(|x| match d.deref(x).unwrap() {
            Object::Null => "null".into(),
            Object::Dict(e) => e
                .get(b"Subtype".as_slice())
                .and_then(|s| s.as_name())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .unwrap_or_else(|| "dict".into()),
            o => format!("{o:?}"),
        })
        .collect()
}

fn square_on_a(pdf: &[u8]) -> Result<Vec<u8>, Error> {
    let d = Document::from_bytes(pdf).unwrap();
    let mut e = d.edit().unwrap();
    let r = Rect {
        llx: 10.0,
        lly: 10.0,
        urx: 50.0,
        ury: 50.0,
    };
    e.add_square(page(&d, true), r, [1.0, 0.0, 0.0], 1.0)
        .unwrap();
    e.rewrite()
}

fn square_on_a_incremental(pdf: &[u8]) -> Result<Vec<u8>, Error> {
    let d = Document::from_bytes(pdf).unwrap();
    let mut e = d.edit().unwrap();
    let r = Rect {
        llx: 10.0,
        lly: 10.0,
        urx: 50.0,
        ury: 50.0,
    };
    e.add_square(page(&d, true), r, [1.0, 0.0, 0.0], 1.0)
        .unwrap();
    e.save_incremental()
}

#[test]
fn an_undefined_reference_on_another_page_stays_null() {
    // The edit makes A's /Annots array, the annotation and its
    // appearance stream: each of their numbers, referred to from B.
    for n in TOP - 2..=TOP {
        for kids in ORDERS {
            let pdf = two_pages(kids, "", &format!("/Annots [{n} 0 R]"), &[]);
            let out = Document::from_bytes(&square_on_a(&pdf).unwrap()).unwrap();
            assert_eq!(annots(&out, false), ["null"], "{n} {kids}");
            assert_eq!(annots(&out, true), ["Square"], "{n} {kids}");
            let inc = Document::from_bytes(&square_on_a_incremental(&pdf).unwrap()).unwrap();
            assert_eq!(annots(&inc, false), ["null"], "{n} {kids}");
            assert_eq!(annots(&inc, true), ["Square"], "{n} {kids}");
        }
    }
}

#[test]
fn an_undefined_reference_on_the_edited_page_stays_null() {
    for n in TOP - 2..=TOP {
        for kids in ORDERS {
            let pdf = two_pages(kids, &format!("/Annots [{n} 0 R]"), "", &[]);
            let out = Document::from_bytes(&square_on_a(&pdf).unwrap()).unwrap();
            assert_eq!(annots(&out, true), ["null", "Square"], "{n} {kids}");
            let inc = Document::from_bytes(&square_on_a_incremental(&pdf).unwrap()).unwrap();
            assert_eq!(annots(&inc, true), ["null", "Square"], "{n} {kids}");
        }
    }
}

#[test]
fn references_that_do_not_meet_an_edit_number_are_kept() {
    for kids in ORDERS {
        // Defined, an undefined low number, the edit's number at another
        // generation.
        let text = (
            7,
            b"<< /Type /Annot /Subtype /Text /Rect [0 0 5 5] >>".to_vec(),
        );
        for (b, extra, want) in [
            ("/Annots [7 0 R]", vec![text.clone()], "Text"),
            ("/Annots [1000 0 R]", vec![], "null"),
            (&format!("/Annots [{TOP} 1 R]") as &str, vec![], "null"),
        ] {
            let pdf = two_pages(kids, "", b, &extra);
            let out = Document::from_bytes(&square_on_a(&pdf).unwrap()).unwrap();
            assert_eq!(annots(&out, false), [want], "{b} {kids}");
            assert_eq!(annots(&out, true), ["Square"], "{b} {kids}");
        }
        // No edit: the rewrite keeps the null reference.
        let pdf = two_pages(kids, "", &format!("/Annots [{TOP} 0 R]"), &[]);
        let d = Document::from_bytes(&pdf).unwrap();
        let out = Document::from_bytes(&kasane_pdf::rewrite(&d).unwrap()).unwrap();
        assert_eq!(annots(&out, false), ["null"]);
    }
}

#[test]
fn an_undefined_reference_read_after_the_edit_refuses_the_write() {
    // B's /Annots array is an object nothing reads before the edit is
    // made: the edit takes the number, the writer then reads the
    // reference. The two cannot be told apart in what the edit copied,
    // so the write is refused — never a wrong target.
    for kids in ORDERS {
        let arr = (7, format!("[{TOP} 0 R]").into_bytes());
        let pdf = two_pages(kids, "", "/Annots 7 0 R", &[arr]);
        let e = square_on_a(&pdf).unwrap_err();
        assert!(
            e.to_string()
                .contains("undefined object the input refers to"),
            "{e}"
        );
    }
}

#[test]
fn an_undefined_reference_at_the_next_number_survives_an_incremental_save() {
    // An incremental save numbers its objects from /Size (here 7): a
    // reference to 7 read from the input stays null.
    for kids in ORDERS {
        let pdf = two_pages(kids, "", "/Annots [7 0 R]", &[]);
        let inc = Document::from_bytes(&square_on_a_incremental(&pdf).unwrap()).unwrap();
        assert_eq!(annots(&inc, false), ["null"], "{kids}");
        assert_eq!(annots(&inc, true), ["Square"], "{kids}");
    }
}

#[test]
fn a_region_edit_does_not_reach_a_page_with_an_undefined_content_reference() {
    // B draws its own stream and an undefined one; the content editors
    // and redaction give A a new content stream with the first number.
    for kids in ORDERS {
        let pdf = build_pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                format!("<< /Type /Pages /Kids [{kids}] /Count 2 >>").into_bytes(),
            ),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>".to_vec(),
            ),
            (
                4,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 250 120] \
                     /Contents [6 0 R {TOP} 0 R] >>"
                )
                .into_bytes(),
            ),
            (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
            (6, stream_obj("", b"0 0 1 rg 100 50 20 20 re f")),
        ]);
        let d = Document::from_bytes(&pdf).unwrap();
        let a = page(&d, true);
        let rect = (20.0, 20.0, 60.0, 60.0);
        for out in [
            remove_region(&d, a, &[rect], &Limits::default())
                .unwrap()
                .output,
            redact(&d, &[(a, vec![rect])], &RedactOptions::new())
                .unwrap()
                .output,
        ] {
            let re = Document::from_bytes(&out).unwrap();
            let b = &re.pages()[page(&re, false)];
            let pd = re.resolve(b.object_ref().unwrap()).unwrap();
            let c = re
                .deref(pd.as_dict().unwrap().get(b"Contents".as_slice()).unwrap())
                .unwrap();
            let Object::Array(c) = c else { panic!("{c:?}") };
            assert_eq!(c.len(), 2);
            assert!(
                matches!(re.deref(&c[1]).unwrap(), Object::Null),
                "{kids}: {:?}",
                c[1]
            );
        }
    }
}

#[test]
fn an_undefined_reference_in_the_copied_annotation_array_stays_null() {
    // A's own /Annots is an indirect array holding the reference: the
    // edit reads it before it hands out a number, and copies it.
    for kids in ORDERS {
        let arr = (7, format!("[{TOP} 0 R]").into_bytes());
        let pdf = two_pages(kids, "/Annots 7 0 R", "", &[arr]);
        for out in [square_on_a(&pdf), square_on_a_incremental(&pdf)] {
            let d = Document::from_bytes(&out.unwrap()).unwrap();
            assert_eq!(annots(&d, true), ["null", "Square"], "{kids}");
        }
    }
}

#[test]
fn an_undefined_trailer_info_stays_null_after_an_incremental_save() {
    // /Info names 7, undefined; /Size is 7: the new revision's objects
    // pass 7 by.
    let pdf = two_pages(ORDERS[0], "", "", &[]);
    let t = pdf
        .windows(13)
        .rposition(|w| w == b" /Root 1 0 R ")
        .unwrap();
    let mut b = pdf[..t].to_vec();
    b.extend_from_slice(b" /Root 1 0 R /Info 7 0 R ");
    b.extend_from_slice(&pdf[t + 13..]);
    let out = square_on_a_incremental(&b).unwrap();
    let d = Document::from_bytes(&out).unwrap();
    let info = d.trailer().get(b"Info".as_slice()).cloned().unwrap();
    assert!(matches!(d.deref(&info).unwrap(), Object::Null), "{info:?}");
    assert_eq!(annots(&d, true), ["Square"]);
}

#[test]
fn an_undefined_reference_of_another_generation_read_late_refuses_the_write() {
    // Read after the edit took the number at generation 0: the record is
    // by number, so the write is refused (conservative; the generation
    // would have told them apart).
    for kids in ORDERS {
        let arr = (7, format!("[{TOP} 1 R]").into_bytes());
        let pdf = two_pages(kids, "", "/Annots 7 0 R", &[arr]);
        let e = square_on_a(&pdf).unwrap_err();
        assert!(
            e.to_string()
                .contains("undefined object the input refers to"),
            "{e}"
        );
    }
}

#[test]
fn an_incremental_save_does_not_check_objects_it_does_not_read() {
    // Documented limit: an incremental save keeps the input as it is and
    // numbers its objects from /Size (§7.5.6); an undefined reference to
    // such a number in an object nothing reads then names the new object,
    // as with any incremental update. A full rewrite reads it and keeps
    // it null.
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R /Foo 7 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".to_vec(),
        ),
        (7, b"<< /X 8 0 R >>".to_vec()),
    ]);
    let x = |out: &[u8]| {
        let d = Document::from_bytes(out).unwrap();
        let foo = d
            .deref(d.catalog().get(b"Foo".as_slice()).unwrap())
            .unwrap();
        d.deref(foo.as_dict().unwrap().get(b"X".as_slice()).unwrap())
            .unwrap()
    };
    let d = Document::from_bytes(&pdf).unwrap();
    let mut e = d.edit().unwrap();
    let r = Rect {
        llx: 10.0,
        lly: 10.0,
        urx: 50.0,
        ury: 50.0,
    };
    e.add_square(0, r, [1.0, 0.0, 0.0], 1.0).unwrap();
    assert!(!matches!(x(&e.save_incremental().unwrap()), Object::Null));
    let d = Document::from_bytes(&pdf).unwrap();
    let mut e = d.edit().unwrap();
    e.add_square(0, r, [1.0, 0.0, 0.0], 1.0).unwrap();
    assert!(matches!(x(&e.rewrite().unwrap()), Object::Null));
}

fn plain_stream(d: &str, b: &[u8]) -> Vec<u8> {
    let mut o = format!("<< {d} /Length {} >>\nstream\n", b.len()).into_bytes();
    o.extend(b);
    o.extend(b"\nendstream");
    o
}

/// `plain` objects, and `packed` ones in object stream 90000, with a
/// cross-reference stream.
fn with_objstm(mut plain: Vec<(u32, Vec<u8>)>, packed: &[(u32, String)]) -> Vec<u8> {
    let mut b = b"%PDF-1.7\n".to_vec();
    let mut rows = Vec::new();
    let (mut h, mut s) = (String::new(), String::new());
    for (n, o) in packed {
        h.push_str(&format!("{n} {} ", s.len()));
        s.push_str(o);
        s.push(' ');
    }
    plain.push((
        90000,
        plain_stream(
            &format!("/Type /ObjStm /N {} /First {}", packed.len(), h.len()),
            format!("{h}{s}").as_bytes(),
        ),
    ));
    for (n, o) in plain {
        rows.push((n, 1u8, b.len() as u32, 0u16));
        b.extend(format!("{n} 0 obj\n").as_bytes());
        b.extend(o);
        b.extend(b"\nendobj\n");
    }
    for (i, (n, _)) in packed.iter().enumerate() {
        rows.push((*n, 2, 90000, i as u16));
    }
    let x = b.len();
    rows.push((90001, 1, x as u32, 0));
    rows.sort();
    let mut idx = String::new();
    let mut data = Vec::new();
    for (n, t, f, g) in rows {
        idx.push_str(&format!("{n} 1 "));
        data.push(t);
        data.extend(f.to_be_bytes());
        data.extend(g.to_be_bytes());
    }
    b.extend(b"90001 0 obj\n");
    b.extend(plain_stream(
        &format!("/Type /XRef /W [1 4 2] /Index [{idx}] /Size 90002 /Root 1 0 R"),
        &data,
    ));
    b.extend(format!("\nendobj\nstartxref\n{x}\n%%EOF\n").as_bytes());
    b
}

#[test]
fn an_undefined_reference_in_an_object_stream_stays_null() {
    for kids in ORDERS {
        let pdf = with_objstm(
            vec![
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (
                    2,
                    format!("<< /Type /Pages /Kids [{kids}] /Count 2 /MediaBox [0 0 250 120] >>")
                        .into_bytes(),
                ),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".to_vec(),
                ),
            ],
            &[(
                4,
                format!("<< /Type /Page /Parent 2 0 R /Annots [{TOP} 0 R] >>"),
            )],
        );
        let out = Document::from_bytes(&square_on_a(&pdf).unwrap()).unwrap();
        assert_eq!(annots(&out, false), ["null"], "{kids}");
        assert_eq!(annots(&out, true), ["Square"], "{kids}");
    }
}
