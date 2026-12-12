//! Model-based tests for writing an edited document (`Edit::rewrite`,
//! `Edit::save_incremental`, `Edit::save_incremental_checked`).
//!
//! A seeded generator builds documents whose meaning the test can
//! compare before and after an edit: several pages in a random `/Kids`
//! order, object numbers in a random order with gaps, shared resources
//! and forms, existing annotations, and objects that draw nothing but
//! hold references — to defined objects, to undefined numbers (in the
//! gaps, at and just above `/Size`, and at the top of the number range,
//! where the edit session numbers its own objects), to another
//! generation, and through reference chains; optionally every
//! non-stream object in an object stream with a cross-reference stream.
//! The edit adds `/Square` annotations to some pages (and, for an
//! incremental save, sets `/Info`).
//!
//! Oracle, for an edit that is written:
//! - the output parses strictly, with the same number of pages;
//! - everything reachable from the catalog, references resolved as
//!   §7.3.10 resolves them (an undefined object is null), is the same
//!   as in the input — except `/Annots` (and the backlinks `/Parent`,
//!   `/P`), which are compared on their own: each page's annotations
//!   are the input's, unchanged and in order, followed by exactly the
//!   squares added to that page;
//! - an incremental save keeps the input bytes as a prefix.
//!
//! An edit that is not written must be refused for a reason the input
//! contains: for an incremental save, a reference of another generation
//! in an object it changes; for either writer, an undefined reference
//! read only after its number was given out — never one in an object
//! the document had read before (the catalog, the page tree, the pages,
//! the first edited page's `/Annots`), whose number the edit must have
//! avoided. The test counts the refusals and requires most cases to be
//! written.
//!
//! The documented limit of an incremental save — an object it does not
//! read keeps an undefined reference to a number at or above `/Size`,
//! which then names the new revision's object if the save writes that
//! number (§7.5.6) — is excluded by construction: in unchecked
//! incremental cases only a page dictionary (read when the document
//! opens) refers to `/Size` ..= `/Size + 3`, the numbers the save gives
//! out. (References at the top of the number range stay: the save
//! numbers upward from `/Size`.) `tests/edit_undefined_refs.rs` pins
//! that behaviour. A checked incremental save reads every reachable
//! object first, so its cases get such references anywhere, and it must
//! never refuse for a late-read reference (`add_square` numbers its
//! objects after the check).
//!
//! `KASANE_EDIT_MODEL_SEEDS` sets the number of seeds (default 300);
//! `KASANE_EDIT_MODEL_ONLY` runs one seed.

use kasane_pdf::{Dict, Document, IndirectRef, Object, Rect};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            v.swap(i, j);
        }
    }
}

/// One object of the generated document: its number and body; a stream
/// body is never put in an object stream.
struct Obj {
    num: u32,
    body: Vec<u8>,
    stream: bool,
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut b = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    b.extend_from_slice(data);
    b.extend_from_slice(b"\nendstream");
    b
}

/// A classic cross-reference table, one subsection per object, plus a
/// free entry for each number in `free`.
fn classic(objs: &[Obj], free: &[u32], size: u32, root: u32) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut rows: Vec<(u32, String)> = Vec::new();
    for o in objs {
        rows.push((o.num, format!("{:010} 00000 n \n", out.len())));
        out.extend(format!("{} 0 obj\n", o.num).as_bytes());
        out.extend_from_slice(&o.body);
        out.extend_from_slice(b"\nendobj\n");
    }
    for f in free {
        rows.push((*f, "0000000000 00001 f \n".to_string()));
    }
    rows.push((0, "0000000000 65535 f \n".to_string()));
    rows.sort();
    let x = out.len();
    out.extend_from_slice(b"xref\n");
    for (n, row) in rows {
        out.extend(format!("{n} 1\n{row}").as_bytes());
    }
    out.extend(
        format!("trailer\n<< /Size {size} /Root {root} 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes(),
    );
    out
}

/// Every non-stream object in one object stream, with a cross-reference
/// stream (`/W [1 4 2]`).
fn with_objstm(objs: &[Obj], size: u32, root: u32) -> Vec<u8> {
    // Clear of the numbers the generator refers to (up to size + 3).
    let objstm = size + 10;
    let xrefnum = size + 11;
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut rows: Vec<(u32, u8, u32, u16)> = Vec::new();
    let (mut head, mut body) = (String::new(), Vec::<u8>::new());
    let mut packed = 0u16;
    for o in objs.iter().filter(|o| !o.stream) {
        head.push_str(&format!("{} {} ", o.num, body.len()));
        body.extend_from_slice(&o.body);
        body.push(b' ');
        rows.push((o.num, 2, objstm, packed));
        packed += 1;
    }
    let mut data = head.clone().into_bytes();
    data.extend_from_slice(&body);
    let plain: Vec<(u32, Vec<u8>)> = objs
        .iter()
        .filter(|o| o.stream)
        .map(|o| (o.num, o.body.clone()))
        .chain(std::iter::once((
            objstm,
            stream(
                &format!("/Type /ObjStm /N {packed} /First {}", head.len()),
                &data,
            ),
        )))
        .collect();
    for (n, b) in plain {
        rows.push((n, 1, out.len() as u32, 0));
        out.extend(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(&b);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    rows.push((xrefnum, 1, x as u32, 0));
    rows.push((0, 0, 0, 65535));
    rows.sort();
    let mut index = String::new();
    let mut entries = Vec::new();
    for (n, t, f, g) in rows {
        index.push_str(&format!("{n} 1 "));
        entries.push(t);
        entries.extend(f.to_be_bytes());
        entries.extend(g.to_be_bytes());
    }
    out.extend(format!("{xrefnum} 0 obj\n").as_bytes());
    out.extend(stream(
        &format!(
            "/Type /XRef /W [1 4 2] /Index [{index}] /Size {} /Root {root} 0 R",
            xrefnum + 1
        ),
        &entries,
    ));
    out.extend(format!("\nendobj\nstartxref\n{x}\n%%EOF\n").as_bytes());
    out
}

/// A generated case: the document, the pages (in page order) to add a
/// square to, and whether it is saved incrementally.
struct Case {
    pdf: Vec<u8>,
    squares: Vec<usize>,
    incremental: bool,
    /// Saved with `save_incremental_checked` (an incremental case).
    checked: bool,
    info: bool,
    /// The numbers the input defines (in use, free, or containers).
    defined: std::collections::BTreeSet<u32>,
}

fn generate(seed: u64) -> Case {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let incremental = r.chance(1, 2);
    // From its own stream, so that the other choices stay as they were.
    let checked = incremental && Rng((seed ^ 0xC4EC_4ED5_A7E1_0001) | 1).chance(1, 2);
    let objstm = r.chance(1, 3);
    let pages = 1 + r.below(4) as usize;
    // Logical objects: 0 catalog, 1 page root, pages, their contents,
    // shared resources, a shared form, existing annotations, extra
    // holders of references.
    let holders = 2 + r.below(5) as usize;
    let annots = r.below(4) as usize;
    let logical = 2 + 2 * pages + 2 + annots + holders + 1;
    // Numbers: a shuffled set with gaps, below 600.
    let mut nums: Vec<u32> = (1..600).collect();
    r.shuffle(&mut nums);
    nums.truncate(logical);
    let num = |i: usize| nums[i];
    let (cat, root) = (0, 1);
    let page = |p: usize| 2 + p;
    let contents = |p: usize| 2 + pages + p;
    let res = 2 + 2 * pages;
    let form = res + 1;
    let annot = |a: usize| form + 1 + a;
    let holder = |h: usize| form + 1 + annots + h;
    let annots_array = form + 1 + annots + holders;
    let size = *nums.iter().max().unwrap() + 1;
    let defined: std::collections::BTreeSet<u32> = nums.iter().copied().collect();
    let gaps: Vec<u32> = (1..size).filter(|n| !defined.contains(n)).collect();
    // Free entries only in a classic table.
    let free: Vec<u32> = if objstm {
        Vec::new()
    } else {
        gaps.iter().copied().filter(|_| r.chance(1, 8)).collect()
    };
    let mut known = defined.clone();
    known.extend(free.iter().copied());
    known.extend([size + 10, size + 11]);
    // `read`: the object holding the reference is read before the edit
    // numbers its objects (a page dictionary), so even an incremental
    // save must avoid the number.
    let target = |r: &mut Rng, read: bool| -> String {
        // The top of the number range (where an edit numbers its
        // objects) only in crafted files: rarely.
        match r.below(40) {
            0 => format!("{} 0 R", u32::MAX as u64 - 1 - r.below(6)),
            1..=4 if !incremental || checked || read => format!("{} 0 R", size + r.below(4) as u32),
            5..=10 => format!("{} 0 R", gaps[r.below(gaps.len() as u64) as usize]),
            11..=14 => format!("{} 1 R", nums[r.below(nums.len() as u64) as usize]),
            _ => format!("{} 0 R", nums[r.below(nums.len() as u64) as usize]),
        }
    };
    let mut objs: Vec<Obj> = Vec::new();
    let mut push = |i: usize, body: Vec<u8>, stream: bool| {
        objs.push(Obj {
            num: num(i),
            body,
            stream,
        })
    };

    // Holders: dictionaries of references, or a bare reference (a chain).
    let mut holder_bodies = Vec::new();
    for h in 0..holders {
        let body = if r.chance(1, 4) {
            format!("{} 0 R", num(holder((h + 1) % holders)))
        } else {
            let n = 1 + r.below(4);
            let mut d = String::from("<<");
            for k in 0..n {
                d.push_str(&format!(" /J{k} {}", target(&mut r, false)));
            }
            d.push_str(" >>");
            d
        };
        holder_bodies.push(body);
    }
    // A chain of bare references only: a cycle refuses the rewrite.
    if holder_bodies.iter().all(|b| b.ends_with(" R")) {
        holder_bodies[0] = "<< /J0 null >>".into();
    }
    for (h, b) in holder_bodies.into_iter().enumerate() {
        push(holder(h), b.into_bytes(), false);
    }
    let pick_holder =
        |r: &mut Rng| format!("{} 0 R", num(holder(r.below(holders as u64) as usize)));

    push(
        cat,
        format!(
            "<< /Type /Catalog /Pages {} 0 R /PieceInfo {} >>",
            num(root),
            pick_holder(&mut r)
        )
        .into_bytes(),
        false,
    );
    let mut kids: Vec<usize> = (0..pages).collect();
    r.shuffle(&mut kids);
    let kids_s: Vec<String> = kids
        .iter()
        .map(|&p| format!("{} 0 R", num(page(p))))
        .collect();
    push(
        root,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} /MediaBox [0 0 200 200] >>",
            kids_s.join(" ")
        )
        .into_bytes(),
        false,
    );
    push(
        res,
        format!(
            "<< /XObject << /Fm {} 0 R >> /X {} >>",
            num(form),
            target(&mut r, false)
        )
        .into_bytes(),
        false,
    );
    push(
        form,
        stream(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 50 50] /Extra {}",
                target(&mut r, false)
            ),
            b"0 1 0 rg 0 0 50 50 re f",
        ),
        true,
    );
    for a in 0..annots {
        push(
            annot(a),
            format!(
                "<< /Type /Annot /Subtype /Text /Rect [0 0 10 10] /Z {} >>",
                target(&mut r, false)
            )
            .into_bytes(),
            false,
        );
    }
    let mut annots_left: Vec<usize> = (0..annots).collect();
    let mut array_used = false;
    for p in 0..pages {
        push(
            contents(p),
            stream(
                "",
                format!("q 0 0 1 rg {} 10 30 30 re f Q /Fm Do", 10 + 5 * p).as_bytes(),
            ),
            true,
        );
        let resources = if r.chance(2, 3) {
            format!("{} 0 R", num(res))
        } else {
            format!("<< /XObject << /Fm {} 0 R >> >>", num(form))
        };
        let mut extra = String::new();
        if r.chance(1, 2) {
            extra.push_str(&format!(" /PieceInfo {}", pick_holder(&mut r)));
        }
        if r.chance(1, 3) {
            extra.push_str(&format!(" /Y {}", target(&mut r, true)));
        }
        // Existing annotations: defined ones, and references of every kind.
        if r.chance(1, 2) {
            let mut elems = Vec::new();
            while let Some(a) = annots_left.pop() {
                elems.push(format!("{} 0 R", num(annot(a))));
                if r.chance(1, 2) {
                    break;
                }
            }
            if r.chance(1, 2) {
                elems.push(target(&mut r, false));
            }
            if !array_used && r.chance(1, 3) {
                array_used = true;
                push(
                    annots_array,
                    format!("[{}]", elems.join(" ")).into_bytes(),
                    false,
                );
                extra.push_str(&format!(" /Annots {} 0 R", num(annots_array)));
            } else {
                extra.push_str(&format!(" /Annots [{}]", elems.join(" ")));
            }
        }
        push(
            page(p),
            format!(
                "<< /Type /Page /Parent {} 0 R /Contents {} 0 R /Resources {resources}{extra} >>",
                num(root),
                num(contents(p))
            )
            .into_bytes(),
            false,
        );
    }
    if !array_used {
        push(annots_array, b"[]".to_vec(), false);
    }
    let pdf = if objstm {
        with_objstm(&objs, size, num(cat))
    } else {
        classic(&objs, &free, size, num(cat))
    };
    // Squares on 1..=pages pages (page order indices), some twice.
    let mut squares = Vec::new();
    for p in 0..pages {
        if r.chance(1, 2) {
            squares.push(p);
            if r.chance(1, 4) {
                squares.push(p);
            }
        }
    }
    if squares.is_empty() {
        squares.push(r.below(pages as u64) as usize);
    }
    let info = incremental && r.chance(1, 3);
    Case {
        pdf,
        squares,
        incremental,
        checked,
        info,
        defined: known,
    }
}

const SKIP: [&[u8]; 3] = [b"Annots", b"Parent", b"P"];

/// The canonical form of `o`, references resolved as §7.3.10 resolves
/// them; `/Annots`, `/Parent` and `/P` are left out (compared apart).
fn canon(doc: &Document, o: &Object, depth: usize, path: &mut Vec<IndirectRef>, out: &mut String) {
    if depth > 48 {
        out.push('…');
        return;
    }
    match o {
        Object::Ref(r) => {
            if let Some(k) = path.iter().position(|p| p == r) {
                out.push_str(&format!("<cycle{}>", path.len() - k));
                return;
            }
            match doc.resolve(*r) {
                Ok(v) => {
                    path.push(*r);
                    canon(doc, &v, depth + 1, path, out);
                    path.pop();
                }
                Err(e) => out.push_str(&format!("<err {e}>")),
            }
        }
        Object::Array(a) => {
            out.push('[');
            for x in a {
                canon(doc, x, depth + 1, path, out);
                out.push(' ');
            }
            out.push(']');
        }
        Object::Dict(d) | Object::Stream { dict: d, .. } => {
            out.push_str("<<");
            for (k, v) in d {
                if SKIP.contains(&k.as_slice()) || k.as_slice() == b"Length" {
                    continue;
                }
                out.push_str(&format!("/{} ", String::from_utf8_lossy(k)));
                canon(doc, v, depth + 1, path, out);
                out.push(' ');
            }
            out.push_str(">>");
            if let Object::Stream { data, .. } = o {
                out.push_str(&format!("{:?}", data));
            }
        }
        other => out.push_str(&format!("{other:?}")),
    }
}

fn of(doc: &Document, o: &Object) -> String {
    let mut s = String::new();
    canon(doc, o, 0, &mut Vec::new(), &mut s);
    s
}

/// The page's annotations: the canonical form of each element.
fn annots(doc: &Document, page: usize) -> Vec<String> {
    let p = doc
        .resolve(doc.pages()[page].object_ref().unwrap())
        .unwrap();
    match p.as_dict().unwrap().get(b"Annots".as_slice()) {
        None => Vec::new(),
        Some(a) => match doc.deref(a).unwrap() {
            Object::Array(v) => v.iter().map(|x| of(doc, x)).collect(),
            o => vec![format!("<not an array: {o:?}>")],
        },
    }
}

/// The references in `o`, without following any.
fn refs_in(o: &Object, out: &mut Vec<IndirectRef>) {
    match o {
        Object::Ref(r) => out.push(*r),
        Object::Array(a) => a.iter().for_each(|x| refs_in(x, out)),
        Object::Dict(d) | Object::Stream { dict: d, .. } => {
            d.values().for_each(|x| refs_in(x, out))
        }
        _ => {}
    }
}

/// The undefined numbers the document has read a reference to before
/// the edit gives out its first number: in the catalog, the page tree
/// and the pages (read when the document opens) and in the first edited
/// page's `/Annots`.
fn read_before_allocating(case: &Case) -> std::collections::BTreeSet<u32> {
    let doc = Document::from_bytes(&case.pdf).unwrap();
    let mut refs = Vec::new();
    refs_in(&Object::Dict(doc.catalog().clone()), &mut refs);
    if let Some(root) = doc.catalog().get(b"Pages".as_slice()) {
        refs_in(&doc.deref(root).unwrap(), &mut refs);
    }
    for p in 0..doc.page_count() {
        refs_in(
            &doc.resolve(doc.pages()[p].object_ref().unwrap()).unwrap(),
            &mut refs,
        );
    }
    let first = *case.squares.iter().min().unwrap();
    let page = doc
        .resolve(doc.pages()[first].object_ref().unwrap())
        .unwrap();
    if let Some(a) = page.as_dict().unwrap().get(b"Annots".as_slice()) {
        refs_in(&doc.deref(a).unwrap(), &mut refs);
    }
    refs.iter()
        .map(|r| r.number)
        .filter(|n| !case.defined.contains(n))
        .collect()
}

/// Why an edit was not written, if it is a reason the input contains.
fn expected_refusal(seed: u64, case: &Case, e: &kasane_pdf::Error) -> Option<&'static str> {
    let kasane_pdf::Error::Unsupported { feature, detail } = e else {
        return None;
    };
    match *feature {
        "incremental save with non-zero generation references" if case.incremental => {
            Some("reference of another generation")
        }
        "write of an edit" if case.checked => {
            panic!("seed {seed}: a checked save refused a late-read reference: {detail}")
        }
        "write of an edit" => {
            let n: u32 = detail
                .strip_prefix("object number ")
                .and_then(|d| d.split(' ').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("seed {seed}: {detail}"));
            assert!(
                !read_before_allocating(case).contains(&n),
                "seed {seed}: {n} was read before the edit numbered its objects, yet refused: {detail}"
            );
            Some("late-read undefined reference")
        }
        _ => None,
    }
}

fn check(seed: u64, stats: &mut std::collections::BTreeMap<&'static str, u64>) {
    let case = generate(seed);
    let input = Document::from_bytes(&case.pdf)
        .unwrap_or_else(|e| panic!("seed {seed}: input does not open: {e}"));
    // Each write on a document that has read nothing but what opening
    // it reads: the numbers an edit avoids depend on what was read.
    let write = |doc: &Document| {
        let mut e = doc.edit().unwrap();
        let rect = Rect {
            llx: 20.0,
            lly: 20.0,
            urx: 80.0,
            ury: 80.0,
        };
        for &p in &case.squares {
            e.add_square(p, rect, [1.0, 0.0, 0.0], 1.0).unwrap();
        }
        if case.info {
            let mut d = Dict::new();
            d.insert(b"Title".to_vec(), Object::String(b"edited".to_vec()));
            e.set_info(d).unwrap();
        }
        if case.checked {
            e.save_incremental_checked()
        } else if case.incremental {
            e.save_incremental()
        } else {
            e.rewrite()
        }
    };
    let out = match write(&input) {
        Ok(o) => o,
        Err(err) => match expected_refusal(seed, &case, &err) {
            Some(why) => {
                *stats.entry(why).or_default() += 1;
                return;
            }
            None => panic!("seed {seed}: refused for a reason the input does not contain: {err}"),
        },
    };
    *stats
        .entry(if case.checked {
            "written incrementally, checked"
        } else if case.incremental {
            "written incrementally"
        } else {
            "rewritten"
        })
        .or_default() += 1;
    let again = Document::from_bytes(&case.pdf).unwrap();
    assert!(
        write(&again).is_ok_and(|again| again == out),
        "seed {seed}: the same edit gave other bytes"
    );
    if case.incremental {
        assert!(
            out.starts_with(&case.pdf),
            "seed {seed}: input is not a prefix"
        );
    }
    let output = Document::from_bytes(&out)
        .unwrap_or_else(|e| panic!("seed {seed}: output does not parse: {e}"));
    assert_eq!(output.page_count(), input.page_count(), "seed {seed}");
    let cat_in = of(&input, &Object::Dict(input.catalog().clone()));
    let cat_out = of(&output, &Object::Dict(output.catalog().clone()));
    assert_eq!(cat_out, cat_in, "seed {seed}: the catalog's graph changed");
    let root = output
        .catalog()
        .get(b"Pages".as_slice())
        .and_then(|o| o.as_ref());
    for p in 0..input.page_count() {
        let page_ref = output.pages()[p].object_ref().unwrap();
        let page = output.resolve(page_ref).unwrap();
        let page = page.as_dict().unwrap();
        assert_eq!(
            page.get(b"Parent".as_slice()).and_then(|o| o.as_ref()),
            root,
            "seed {seed}: page {p}'s /Parent"
        );
        let pin = of(&input, &Object::Ref(input.pages()[p].object_ref().unwrap()));
        let pout = of(
            &output,
            &Object::Ref(output.pages()[p].object_ref().unwrap()),
        );
        assert_eq!(pout, pin, "seed {seed}: page {p}'s graph changed");
        let (ain, aout) = (annots(&input, p), annots(&output, p));
        let added = case.squares.iter().filter(|&&q| q == p).count();
        assert_eq!(
            aout.len(),
            ain.len() + added,
            "seed {seed}: page {p}: {aout:?} vs {ain:?}"
        );
        assert_eq!(
            aout[..ain.len()],
            ain[..],
            "seed {seed}: page {p}: the input's annotations changed"
        );
        if added == 0 {
            continue;
        }
        let elems = match output
            .deref(page.get(b"Annots".as_slice()).unwrap())
            .unwrap()
        {
            Object::Array(v) => v,
            o => panic!("seed {seed}: page {p}: /Annots {o:?}"),
        };
        for a in &elems[ain.len()..] {
            let a = output.deref(a).unwrap();
            let a = a.as_dict().unwrap();
            let get = |k: &[u8]| a.get(k).cloned();
            assert_eq!(
                get(b"Subtype"),
                Some(Object::Name(b"Square".to_vec())),
                "seed {seed}: page {p}"
            );
            assert_eq!(
                get(b"P").and_then(|o| o.as_ref()),
                Some(page_ref),
                "seed {seed}: page {p}: /P"
            );
            let rect: Vec<f64> = match get(b"Rect") {
                Some(Object::Array(v)) => v.iter().filter_map(|x| x.as_number()).collect(),
                o => panic!("seed {seed}: page {p}: /Rect {o:?}"),
            };
            assert_eq!(
                rect,
                [20.0, 20.0, 80.0, 80.0],
                "seed {seed}: page {p}: /Rect"
            );
            let n = get(b"AP")
                .and_then(|ap| output.deref(&ap).ok())
                .and_then(|ap| ap.as_dict().and_then(|d| d.get(b"N".as_slice()).cloned()));
            assert!(
                matches!(
                    n.map(|n| output.deref(&n).unwrap()),
                    Some(Object::Stream { .. })
                ),
                "seed {seed}: page {p}: /AP /N"
            );
        }
    }
    if case.info {
        let info = output
            .trailer()
            .get(b"Info".as_slice())
            .map(|i| output.deref(i).unwrap());
        let title = info
            .as_ref()
            .and_then(|i| i.as_dict())
            .and_then(|d| d.get(b"Title".as_slice()).cloned());
        assert_eq!(
            title,
            Some(Object::String(b"edited".to_vec())),
            "seed {seed}: /Info"
        );
    }
    // Everything above was read: a full rewrite leaves no reference to
    // an undefined object (each one the input had became a null object).
    if !case.incremental {
        let undefined: Vec<_> = output
            .warnings()
            .into_iter()
            .filter(|w| matches!(w, kasane_pdf::Warning::UndefinedReference { .. }))
            .collect();
        assert!(undefined.is_empty(), "seed {seed}: {undefined:?}");
    }
}

#[test]
fn edited_documents_keep_what_the_edit_did_not_change() {
    let seeds: u64 = std::env::var("KASANE_EDIT_MODEL_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let mut stats = std::collections::BTreeMap::new();
    if let Some(only) = std::env::var("KASANE_EDIT_MODEL_ONLY")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        check(only, &mut stats);
        return;
    }
    for seed in 0..seeds {
        check(seed, &mut stats);
    }
    eprintln!("edit model, {seeds} seeds: {stats:?}");
    let n = |k: &str| stats.get(k).copied().unwrap_or(0);
    let written = n("written incrementally") + n("written incrementally, checked") + n("rewritten");
    assert!(
        written * 10 >= seeds * 7,
        "too few cases written: {stats:?}"
    );
    assert!(
        n("written incrementally") > 0
            && n("written incrementally, checked") > 0
            && n("rewritten") > 0,
        "{stats:?}"
    );
}
