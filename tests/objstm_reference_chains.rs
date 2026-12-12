//! A member of an object stream whose value is a reference (`5 0 obj
//! 7 0 R` stored compressed) is a link of a reference chain like any
//! other: `Document::resolve` follows it, whether the next link is
//! compressed or not, and detects a cycle through it.

use kasane_pdf::{Document, Error, IndirectRef, Limits, Object};

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut b = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    b.extend_from_slice(data);
    b.extend_from_slice(b"\nendstream");
    b
}

/// `plain` objects, and `packed` ones in object stream 50, with a
/// cross-reference stream (object 51).
fn pdf(plain: &[(u32, Vec<u8>)], packed: &[(u32, &str)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut rows: Vec<(u32, u8, u32, u16)> = Vec::new();
    let (mut head, mut body) = (String::new(), String::new());
    for (i, (n, o)) in packed.iter().enumerate() {
        head.push_str(&format!("{n} {} ", body.len()));
        body.push_str(o);
        body.push(' ');
        rows.push((*n, 2, 50, i as u16));
    }
    let objstm = stream(
        &format!("/Type /ObjStm /N {} /First {}", packed.len(), head.len()),
        format!("{head}{body}").as_bytes(),
    );
    for (n, b) in plain.iter().chain(std::iter::once(&(50, objstm))) {
        rows.push((*n, 1, out.len() as u32, 0));
        out.extend(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(b);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    rows.push((51, 1, x as u32, 0));
    rows.sort();
    let (mut index, mut data) = (String::new(), Vec::new());
    for (n, t, f, g) in rows {
        index.push_str(&format!("{n} 1 "));
        data.push(t);
        data.extend(f.to_be_bytes());
        data.extend(g.to_be_bytes());
    }
    out.extend_from_slice(b"51 0 obj\n");
    out.extend(stream(
        &format!("/Type /XRef /W [1 4 2] /Index [{index}] /Size 52 /Root 1 0 R"),
        &data,
    ));
    out.extend(format!("\nendobj\nstartxref\n{x}\n%%EOF\n").as_bytes());
    out
}

/// A one-page document whose page draws content stream 9 and holds
/// `extra` in its `/X` entry; `packed` are the object stream's members.
fn doc(contents: &str, packed: &[(u32, &str)]) -> Vec<u8> {
    let page =
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents {contents} >>");
    let mut all: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        (3, page),
    ];
    all.extend(packed.iter().map(|(n, o)| (*n, o.to_string())));
    let packed: Vec<(u32, &str)> = all.iter().map(|(n, o)| (*n, o.as_str())).collect();
    pdf(&[(9, stream("", b"0 0 1 rg 0 0 50 50 re f"))], &packed)
}

fn r(n: u32) -> IndirectRef {
    IndirectRef {
        number: n,
        generation: 0,
    }
}

#[test]
fn a_reference_in_an_object_stream_is_followed() {
    // 10 (compressed) -> 11 (compressed) -> 12 (compressed, a dictionary);
    // 13 (compressed) -> 9 (a plain stream).
    let d = Document::from_bytes(&doc(
        "13 0 R",
        &[
            (10, "11 0 R"),
            (11, "12 0 R"),
            (12, "<< /K 1 >>"),
            (13, "9 0 R"),
        ],
    ))
    .unwrap();
    for n in [10, 11, 12] {
        let o = d.resolve(r(n)).unwrap();
        assert_eq!(
            o.as_dict().and_then(|x| x.get(b"K".as_slice())),
            Some(&Object::Integer(1)),
            "{n}: {o:?}"
        );
    }
    assert!(matches!(d.resolve(r(13)).unwrap(), Object::Stream { .. }));
    // The page's content, reached through the compressed link, is read.
    let c = d.page_contents(&d.pages()[0]).unwrap();
    assert_eq!(c, vec![b"0 0 1 rg 0 0 50 50 re f".to_vec()]);
}

#[test]
fn a_chain_from_a_plain_object_into_an_object_stream_is_followed() {
    // 20 (plain) -> 21 (compressed) -> 22 (compressed, a dictionary).
    let mut plain = vec![(9, stream("", b"0 0 1 rg 0 0 50 50 re f"))];
    plain.push((20, b"21 0 R".to_vec()));
    let packed = [
        (1, "<< /Type /Catalog /Pages 2 0 R >>"),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 9 0 R >>",
        ),
        (21, "22 0 R"),
        (22, "<< /K 2 >>"),
    ];
    let d = Document::from_bytes(&pdf(&plain, &packed)).unwrap();
    let o = d.resolve(r(20)).unwrap();
    assert_eq!(
        o.as_dict().and_then(|x| x.get(b"K".as_slice())),
        Some(&Object::Integer(2))
    );
}

#[test]
fn a_cycle_through_an_object_stream_is_detected() {
    let d = Document::from_bytes(&doc("9 0 R", &[(30, "31 0 R"), (31, "30 0 R")])).unwrap();
    assert!(
        matches!(d.resolve(r(30)), Err(Error::CycleDetected { .. })),
        "{:?}",
        d.resolve(r(30))
    );
}

#[test]
fn a_reference_to_an_undefined_object_in_an_object_stream_is_null() {
    // §7.3.10: the chain ends at an undefined object, the null object.
    let d = Document::from_bytes(&doc("9 0 R", &[(40, "45 0 R")])).unwrap();
    assert_eq!(d.resolve(r(40)).unwrap(), Object::Null);
}

#[test]
fn each_compressed_link_counts_against_the_reference_budget() {
    // Three links: within a budget of three resolutions it resolves;
    // the page tree and catalog spend some first, so find the opening
    // cost and give exactly what the chain needs, then one less.
    let bytes = doc(
        "9 0 R",
        &[(10, "11 0 R"), (11, "12 0 R"), (12, "<< /K 1 >>")],
    );
    let cost = |depth: u64| {
        Document::from_bytes_with_limits(&bytes, Limits::default().with_max_reference_depth(depth))
            .ok()
            .map(|d| d.resolve(r(10)).is_ok())
    };
    let open = (1..200).find(|&n| cost(n).is_some()).unwrap();
    let need = (open..open + 10).find(|&n| cost(n) == Some(true)).unwrap();
    assert!(need >= open + 3, "open {open}, need {need}");
    assert_eq!(cost(need - 1), Some(false));
}
