//! `Edit::save_incremental_checked`: an incremental save that first reads
//! every object reachable from the trailer, so that no undefined
//! reference anywhere in the file comes to name an object the new
//! revision adds — and that refuses when it cannot read everything.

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
    // 7 -> 9 (a bare reference) -> 10 (a dictionary) referring to 8.
    let pdf = doc_with_foo(
        b"9 0 R",
        &[(9, b"10 0 R".to_vec()), (10, b"<< /X 8 0 R >>".to_vec())],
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
