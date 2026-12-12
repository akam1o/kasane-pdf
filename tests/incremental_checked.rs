//! `Edit::save_incremental_checked`: an incremental save that first
//! reads every object reachable from the trailer or from what the
//! session changed, so that no undefined reference in the document comes
//! to name an object the new revision adds — and that refuses when it
//! cannot read everything.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{Document, Error, Limits, Object, Rect};

/// The first numbers an edit hands out (downward from u32::MAX - 1).
const TOP: u64 = u32::MAX as u64 - 1;

const R: Rect = Rect {
    llx: 10.0,
    lly: 10.0,
    urx: 50.0,
    ury: 50.0,
};

/// One page (object 3); the catalog's `/Foo` is object 7, which nothing
/// reads when the document opens; `extra` objects are added.
fn doc_with_foo(foo: &[u8], extra: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut o = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R /Foo 7 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec(),
        ),
        (4, stream_obj("", b"0 0 1 rg 0 0 50 50 re f")),
        (7, foo.to_vec()),
    ];
    o.extend(extra.iter().cloned());
    build_pdf(&o)
}

fn square(d: &Document, limits: Option<Limits>, checked: bool) -> Result<Vec<u8>, Error> {
    let mut e = match limits {
        Some(l) => d.edit_with_limits(l).unwrap(),
        None => d.edit().unwrap(),
    };
    e.add_square(0, R, [1.0, 0.0, 0.0], 1.0).unwrap();
    if checked {
        e.save_incremental_checked()
    } else {
        e.save_incremental()
    }
}

/// `/Foo /X` of the output, resolved.
fn foo_x(out: &[u8]) -> Object {
    let d = Document::from_bytes(out).unwrap();
    let foo = d
        .deref(d.catalog().get(b"Foo".as_slice()).unwrap())
        .unwrap();
    d.deref(foo.as_dict().unwrap().get(b"X".as_slice()).unwrap())
        .unwrap()
}

fn squares(out: &[u8]) -> usize {
    let d = Document::from_bytes(out).unwrap();
    let p = d.resolve(d.pages()[0].object_ref().unwrap()).unwrap();
    match p.as_dict().unwrap().get(b"Annots".as_slice()) {
        Some(a) => match d.deref(a).unwrap() {
            Object::Array(v) => v.len(),
            _ => 0,
        },
        None => 0,
    }
}

#[test]
fn an_unread_undefined_reference_at_the_next_number_stays_null() {
    // /Size is 8: the new revision's first object would be 8. Object 7
    // (not read when the document opens) refers to 8, undefined. The
    // unchecked save gives 8 to a new object and the reference names it
    // (the documented limit); the checked one reads 7 first and passes
    // 8 by.
    let pdf = doc_with_foo(b"<< /X 8 0 R >>", &[]);
    let plain = square(&Document::from_bytes(&pdf).unwrap(), None, false).unwrap();
    assert!(!matches!(foo_x(&plain), Object::Null));
    let checked = square(&Document::from_bytes(&pdf).unwrap(), None, true).unwrap();
    assert!(checked.starts_with(&pdf));
    assert_eq!(foo_x(&checked), Object::Null);
    assert_eq!(squares(&checked), 1);
}

#[test]
fn a_reference_behind_a_chain_is_read() {
    // 7 -> 9 (a bare reference) -> 10 (a dictionary) referring to 11,
    // the first number the save would give out (/Size is 11).
    let pdf = doc_with_foo(
        b"9 0 R",
        &[(9, b"10 0 R".to_vec()), (10, b"<< /X 11 0 R >>".to_vec())],
    );
    let checked = square(&Document::from_bytes(&pdf).unwrap(), None, true).unwrap();
    assert_eq!(foo_x(&checked), Object::Null);
}

#[test]
fn an_undefined_reference_at_the_top_of_the_range_does_not_refuse() {
    // The edit's own placeholder numbers start at the top of the range.
    // `add_square` numbers its objects when the save commits them, after
    // the walk: the walk finds the reference first and the numbers pass
    // it by — reading more does not turn it into a refusal.
    let pdf = doc_with_foo(format!("<< /X {TOP} 0 R >>").as_bytes(), &[]);
    let checked = square(&Document::from_bytes(&pdf).unwrap(), None, true).unwrap();
    assert_eq!(foo_x(&checked), Object::Null);
    assert_eq!(squares(&checked), 1);
}

#[test]
fn the_bytes_do_not_depend_on_what_the_caller_read() {
    // The unchecked save avoids what has been read; the checked one has
    // read everything reachable either way.
    let pdf = doc_with_foo(b"<< /X 8 0 R /Y 9 0 R >>", &[]);
    let fresh = Document::from_bytes(&pdf).unwrap();
    let warm = Document::from_bytes(&pdf).unwrap();
    warm.deref(warm.catalog().get(b"Foo".as_slice()).unwrap())
        .unwrap();
    assert_eq!(
        square(&fresh, None, true).unwrap(),
        square(&warm, None, true).unwrap()
    );
    let (fresh, warm2) = (
        Document::from_bytes(&pdf).unwrap(),
        Document::from_bytes(&pdf).unwrap(),
    );
    warm2
        .deref(warm2.catalog().get(b"Foo".as_slice()).unwrap())
        .unwrap();
    assert_ne!(
        square(&fresh, None, false).unwrap(),
        square(&warm2, None, false).unwrap(),
        "the unchecked save depends on it (documented)"
    );
}

#[test]
fn a_reachable_object_that_cannot_be_read_refuses() {
    // Object 7 is reachable but its body is damaged: the unchecked save
    // never reads it; the checked one cannot complete its check.
    let pdf = doc_with_foo(b"<< /X [1 2", &[]);
    assert!(square(&Document::from_bytes(&pdf).unwrap(), None, false).is_ok());
    let e = square(&Document::from_bytes(&pdf).unwrap(), None, true).unwrap_err();
    assert!(
        !matches!(e, Error::Unsupported { .. } | Error::SignaturePolicy { .. }),
        "a read error: {e}"
    );
}

#[test]
fn an_unreachable_damaged_object_does_not_refuse() {
    // Object 9 is defined but nothing refers to it: it is not part of
    // the document, so the check does not read it.
    let pdf = doc_with_foo(b"<< /X 8 0 R >>", &[(9, b"<< /X [1 2".to_vec())]);
    let checked = square(&Document::from_bytes(&pdf).unwrap(), None, true).unwrap();
    assert_eq!(foo_x(&checked), Object::Null);
}

#[test]
fn a_walk_the_limits_stop_refuses() {
    // A chain of 20 dictionaries behind /Foo: the save itself writes 4
    // objects (page, /Annots array, annotation, appearance), within a
    // limit of 8; the walk reads more than 8.
    let mut extra = Vec::new();
    for n in 9..29u32 {
        extra.push((n, format!("<< /Next {} 0 R >>", n + 1).into_bytes()));
    }
    let pdf = doc_with_foo(b"<< /Next 9 0 R >>", &extra);
    let limits = Limits::default().with_max_output_objects(8);
    let d = Document::from_bytes(&pdf).unwrap();
    assert!(square(&d, Some(limits.clone()), false).is_ok());
    let d = Document::from_bytes(&pdf).unwrap();
    let e = square(&d, Some(limits), true).unwrap_err();
    assert!(
        matches!(
            e,
            Error::LimitExceeded {
                limit: "max_output_objects",
                ..
            }
        ),
        "{e}"
    );
}

#[test]
fn a_recovered_document_is_refused_before_the_walk() {
    let mut pdf = doc_with_foo(b"<< /X [1 2", &[]);
    // Break startxref: the document opens only by recovery.
    let at = pdf.windows(9).rposition(|w| w == b"startxref").unwrap();
    pdf.truncate(at);
    pdf.extend_from_slice(b"startxref\n1\n%%EOF\n");
    let d = Document::from_bytes_recovering(&pdf).unwrap();
    let e = square(&d, None, true).unwrap_err();
    assert!(
        matches!(
            e,
            Error::Unsupported {
                feature: "incremental save of a recovered document",
                ..
            }
        ),
        "{e}"
    );
}

#[test]
fn a_number_given_out_before_the_save_that_the_walk_finds_refuses() {
    // `set_annotation_entries` copies the page's /Annots under a
    // placeholder number when it is called, before the save reads the
    // rest of the file; /Foo refers to that number. The checked save
    // cannot tell the two apart in what it would write, so it refuses
    // (documented) — it never writes a wrong target.
    let pdf = {
        let mut o = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R /Foo 7 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Annots [5 0 R] >>".to_vec(),
            ),
            (
                5,
                b"<< /Type /Annot /Subtype /Text /Rect [0 0 10 10] >>".to_vec(),
            ),
        ];
        o.push((7, format!("<< /X {TOP} 0 R >>").into_bytes()));
        build_pdf(&o)
    };
    let set = |checked: bool| {
        let d = Document::from_bytes(&pdf).unwrap();
        let mut e = d.edit().unwrap();
        let mut entries = kasane_pdf::Dict::new();
        entries.insert(b"Contents".to_vec(), Object::String(b"x".to_vec()));
        e.set_annotation_entries(0, 0, entries).unwrap();
        if checked {
            e.save_incremental_checked()
        } else {
            e.save_incremental()
        }
    };
    assert_eq!(foo_x(&set(false).unwrap()), Object::Null);
    let e = set(true).unwrap_err();
    assert!(
        matches!(
            e,
            Error::Unsupported {
                feature: "write of an edit",
                ..
            }
        ),
        "{e}"
    );
}

/// `doc_with_foo`'s objects with 1, 2, 3 and 7 in an object stream (30,
/// whose dictionary carries `objstm_extra`), a cross-reference stream
/// (31); `/Size` 32.
fn objstm_doc(foo: &str, objstm_extra: &str) -> Vec<u8> {
    let packed = [
        (
            1,
            "<< /Type /Catalog /Pages 2 0 R /Foo 7 0 R >>".to_string(),
        ),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_string(),
        ),
        (7, foo.to_string()),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut rows: Vec<(u32, u8, u32, u16)> = Vec::new();
    let (mut head, mut body) = (String::new(), String::new());
    for (i, (n, o)) in packed.iter().enumerate() {
        head.push_str(&format!("{n} {} ", body.len()));
        body.push_str(o);
        body.push(' ');
        rows.push((*n, 2, 30, i as u16));
    }
    let data = format!("{head}{body}");
    let content = b"0 0 1 rg 0 0 50 50 re f";
    for (n, b) in [
        (
            4u32,
            [
                format!("<< /Length {} >>\nstream\n", content.len()).into_bytes(),
                content.to_vec(),
                b"\nendstream".to_vec(),
            ]
            .concat(),
        ),
        (
            30,
            format!(
                "<< /Type /ObjStm /N {} /First {} /Length {} {objstm_extra} >>\nstream\n{data}\nendstream",
                packed.len(),
                head.len(),
                data.len()
            )
            .into_bytes(),
        ),
    ] {
        rows.push((n, 1, out.len() as u32, 0));
        out.extend(format!("{n} 0 obj\n").as_bytes());
        out.extend(b);
        out.extend(b"\nendobj\n");
    }
    let x = out.len();
    rows.push((31, 1, x as u32, 0));
    rows.sort();
    let (mut index, mut entries) = (String::new(), Vec::new());
    for (n, t, f, g) in rows {
        index.push_str(&format!("{n} 1 "));
        entries.push(t);
        entries.extend(f.to_be_bytes());
        entries.extend(g.to_be_bytes());
    }
    out.extend(
        format!(
            "31 0 obj\n<< /Type /XRef /W [1 4 2] /Index [{index}] /Size 32 /Root 1 0 R /Length {} >>\nstream\n",
            entries.len()
        )
        .as_bytes(),
    );
    out.extend(entries);
    out.extend(format!("\nendstream\nendobj\nstartxref\n{x}\n%%EOF\n").as_bytes());
    out
}

#[test]
fn a_reference_in_an_object_stream_member_is_read() {
    // /Foo (object 7) is compressed and refers to 32, the first number
    // the save gives out.
    let pdf = objstm_doc("<< /X 32 0 R >>", "");
    let d = Document::from_bytes(&pdf).unwrap();
    assert!(!matches!(
        foo_x(&square(&d, None, false).unwrap()),
        Object::Null
    ));
    let d = Document::from_bytes(&pdf).unwrap();
    assert_eq!(foo_x(&square(&d, None, true).unwrap()), Object::Null);
}

#[test]
fn a_reference_in_an_object_stream_dictionary_is_passed_by() {
    // The container's own dictionary refers to 32 (/Extends): reading
    // a member reads the container, and both saves pass 32 by.
    let pdf = objstm_doc("<< /X 1 >>", "/Extends 32 0 R");
    for checked in [false, true] {
        let d = Document::from_bytes(&pdf).unwrap();
        let out = square(&d, None, checked).unwrap();
        let o = Document::from_bytes(&out).unwrap();
        assert_eq!(
            o.resolve(kasane_pdf::IndirectRef {
                number: 32,
                generation: 0
            })
            .unwrap(),
            Object::Null,
            "checked {checked}"
        );
    }
}

/// One page; the trailer's `/Info` is object 7, which nothing reads
/// when the document opens, and refers to 8 (`/Size` is 8).
fn doc_with_info() -> Vec<u8> {
    let mut pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".to_vec(),
        ),
        (7, b"<< /Producer (p) /X 8 0 R >>".to_vec()),
    ]);
    let at = pdf.windows(7).rposition(|w| w == b"/Root 1").unwrap();
    pdf.splice(at..at, b"/Info 7 0 R ".iter().copied());
    // The xref offset is before the trailer: unchanged.
    pdf
}

fn info_x(out: &[u8]) -> Object {
    let d = Document::from_bytes(out).unwrap();
    let info = d
        .deref(d.trailer().get(b"Info".as_slice()).unwrap())
        .unwrap();
    d.deref(info.as_dict().unwrap().get(b"X".as_slice()).unwrap())
        .unwrap()
}

#[test]
fn the_trailer_info_is_read() {
    let pdf = doc_with_info();
    Document::from_bytes(&pdf).unwrap();
    // Without set_info, only the checked save reads /Info.
    let d = Document::from_bytes(&pdf).unwrap();
    assert!(!matches!(
        info_x(&square(&d, None, false).unwrap()),
        Object::Null
    ));
    let d = Document::from_bytes(&pdf).unwrap();
    assert_eq!(info_x(&square(&d, None, true).unwrap()), Object::Null);
    // With set_info the session reads /Info itself; the new /Info keeps
    // the reference, still null.
    for checked in [false, true] {
        let d = Document::from_bytes(&pdf).unwrap();
        let mut e = d.edit().unwrap();
        let mut t = kasane_pdf::Dict::new();
        t.insert(b"Title".to_vec(), Object::String(b"t".to_vec()));
        e.set_info(t).unwrap();
        let out = if checked {
            e.save_incremental_checked()
        } else {
            e.save_incremental()
        }
        .unwrap();
        assert_eq!(info_x(&out), Object::Null, "checked {checked}");
    }
}

#[test]
fn a_reference_the_caller_adds_is_read() {
    // Object 9 is defined but nothing refers to it, and it refers to 10
    // (/Size). The caller makes it reachable through an annotation; the
    // checked save reads what the caller supplied too.
    let pdf = {
        let o = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Annots [5 0 R] >>".to_vec(),
            ),
            (
                5,
                b"<< /Type /Annot /Subtype /Text /Rect [0 0 10 10] >>".to_vec(),
            ),
            (9, b"<< /X 10 0 R >>".to_vec()),
        ];
        build_pdf(&o)
    };
    let save = |checked: bool| {
        let d = Document::from_bytes(&pdf).unwrap();
        let mut e = d.edit().unwrap();
        let mut entries = kasane_pdf::Dict::new();
        entries.insert(
            b"Foo".to_vec(),
            Object::Ref(kasane_pdf::IndirectRef {
                number: 9,
                generation: 0,
            }),
        );
        e.set_annotation_entries(0, 0, entries).unwrap();
        e.add_square(0, R, [1.0, 0.0, 0.0], 1.0).unwrap();
        let out = if checked {
            e.save_incremental_checked()
        } else {
            e.save_incremental()
        }
        .unwrap();
        let o = Document::from_bytes(&out).unwrap();
        let x = o
            .resolve(kasane_pdf::IndirectRef {
                number: 9,
                generation: 0,
            })
            .unwrap();
        o.deref(x.as_dict().unwrap().get(b"X".as_slice()).unwrap())
            .unwrap()
    };
    assert!(!matches!(save(false), Object::Null));
    assert_eq!(save(true), Object::Null);
}

#[test]
fn an_undefined_reference_the_caller_puts_in_info_is_passed_by() {
    // /Size is 7; the caller's /Info refers to 7. The new /Info must not
    // become object 7 (it would refer to itself).
    let pdf = doc_with_foo(b"<< /X 1 >>", &[]);
    let save = |checked: bool| {
        let d = Document::from_bytes(&pdf).unwrap();
        let mut e = d.edit().unwrap();
        let mut t = kasane_pdf::Dict::new();
        t.insert(
            b"Foo".to_vec(),
            Object::Ref(kasane_pdf::IndirectRef {
                number: 8,
                generation: 0,
            }),
        );
        e.set_info(t).unwrap();
        let out = if checked {
            e.save_incremental_checked()
        } else {
            e.save_incremental()
        }
        .unwrap();
        let o = Document::from_bytes(&out).unwrap();
        let info = o
            .deref(o.trailer().get(b"Info".as_slice()).unwrap())
            .unwrap();
        o.deref(info.as_dict().unwrap().get(b"Foo".as_slice()).unwrap())
            .unwrap()
    };
    assert!(!matches!(save(false), Object::Null));
    assert_eq!(save(true), Object::Null);
}

#[test]
fn a_walk_the_reference_budget_stops_refuses() {
    // 20 linked dictionaries behind /Foo; the reference budget opens the
    // document and covers the save's own reads, not the walk's.
    let mut extra = Vec::new();
    for n in 9..29u32 {
        extra.push((n, format!("<< /Next {} 0 R >>", n + 1).into_bytes()));
    }
    let pdf = doc_with_foo(b"<< /Next 9 0 R >>", &extra);
    let save = |depth: u64, checked: bool| -> Result<Vec<u8>, Error> {
        let d = Document::from_bytes_with_limits(
            &pdf,
            Limits::default().with_max_reference_depth(depth),
        )?;
        let mut e = d.edit()?;
        e.add_square(0, R, [1.0, 0.0, 0.0], 1.0)?;
        if checked {
            e.save_incremental_checked()
        } else {
            e.save_incremental()
        }
    };
    let depth = (1..100).find(|&n| save(n, false).is_ok()).unwrap();
    let e = save(depth, true).unwrap_err();
    assert!(
        matches!(
            e,
            Error::LimitExceeded {
                limit: "max_reference_depth",
                ..
            }
        ),
        "{e}"
    );
}

#[test]
fn a_reference_cycle_is_read_once_and_does_not_refuse() {
    // 7 -> 9 -> 7: a cycle holds no undefined reference; the walk reads
    // each object once. (A full rewrite refuses it: it cannot write a
    // chain without an end.)
    let pdf = doc_with_foo(b"9 0 R", &[(9, b"7 0 R".to_vec())]);
    let d = Document::from_bytes(&pdf).unwrap();
    assert!(square(&d, None, true).is_ok());
}

#[test]
fn a_reference_in_a_stream_dictionary_is_read() {
    // /Foo is a stream whose dictionary refers to object 9, which
    // nothing else refers to and which refers to 10 (/Size): the walk
    // must go through the stream's dictionary to read 9.
    let pdf = doc_with_foo(
        &stream_obj("/X 9 0 R", b"q Q"),
        &[(9, b"<< /Y 10 0 R >>".to_vec())],
    );
    let y = |out: &[u8]| {
        let d = Document::from_bytes(out).unwrap();
        let foo = d
            .deref(d.catalog().get(b"Foo".as_slice()).unwrap())
            .unwrap();
        let Object::Stream { dict, .. } = foo else {
            panic!("{foo:?}")
        };
        let nine = d.deref(dict.get(b"X".as_slice()).unwrap()).unwrap();
        d.deref(nine.as_dict().unwrap().get(b"Y".as_slice()).unwrap())
            .unwrap()
    };
    let d = Document::from_bytes(&pdf).unwrap();
    assert!(!matches!(
        y(&square(&d, None, false).unwrap()),
        Object::Null
    ));
    let d = Document::from_bytes(&pdf).unwrap();
    assert_eq!(y(&square(&d, None, true).unwrap()), Object::Null);
}
