//! Verification invariants of `redact` that do not rely on what the
//! redaction recorded about its own edits: each compares the input with
//! the written output, re-parsed.
//!
//! - **Use** ([`check_use`]): every stream an edited page *used* in the
//!   input to picture or spell content (as [`crate::redact_usage`] walks
//!   it, undecidable points counted as used) is, in the output, either
//!   used again or gone. A copy the output carries but does not use —
//!   kept through some other reference, under any role, at any object
//!   number — fails: that is how removed data has stayed in past
//!   versions (an aliased content stream, an annotation appearance, a
//!   glyph procedure, a mask, a thumbnail). Streams are compared by the
//!   SHA-256 of their stored and decoded bytes; empty ones carry nothing
//!   and are not compared.
//! - **Non-interference** (also [`check_use`]): every page not edited
//!   draws, in the output, from the same content-bearing streams as in
//!   the input (by digest). An edit of a shared object must not change
//!   another page's drawing. Exceptions: a thumbnail, removed from every
//!   page sharing an edited page's; a font's code data and program (a
//!   Type 3 font that loses glyphs no page shows gets a new
//!   `/ToUnicode` on every page using it).
//! - **Removed annotations** ([`check_removed_annotations`]): an
//!   annotation an edited page had and no longer has is in no dictionary
//!   of the output, a stream's included.
//! - **Reachability** ([`check_reachable`]): every object of the output
//!   is reachable from the trailer (the rewrite writes nothing else; an
//!   unreachable object is data any parser still reads).
//!
//! What these do not establish — that no *re-encoded* copy of removed
//! data remains, or that interpreted data (font programs, ICC
//! profiles) holds nothing about the removed content — is stated in
//! `docs/redaction-safety-model.md`.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::document::Document;
use crate::error::Error;
use crate::limits::Limits;
use crate::object::{IndirectRef, Object};
use crate::redact_usage::{usage, usage_of, Bound, Usage, Use};
use crate::remove_region::sha256;

fn fail(detail: String) -> Error {
    Error::Unsupported {
        feature: "redaction output failed verification",
        detail,
    }
}

/// Every live object of a document, resolved once, with its stream
/// digests (stored bytes; decoded bytes when they decode).
pub(crate) struct Index {
    pub(crate) objects: Vec<(IndirectRef, Object)>,
    /// Per stream: (stored, decoded) digests; `decoded` is `None` when
    /// the stream does not decode, and the digests are both `None` when
    /// it holds nothing but whitespace.
    pub(crate) digests: HashMap<IndirectRef, StreamDigests>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StreamDigests {
    pub(crate) stored: [u8; 32],
    pub(crate) decoded: Option<[u8; 32]>,
    /// The decoded bytes are empty or whitespace only.
    pub(crate) blank: bool,
}

/// The decoded bytes of a stream a redaction check compares, for that
/// check: what readers can read out of it. A chain of the byte filters
/// kasane decodes is decoded whole. An image-only filter (DCT, JBIG2,
/// CCITT, JPX) yields samples, not bytes: the bytes compared are those
/// before it — the stored bytes when it comes first, `None`. Any other
/// stream that does not decode here cannot be checked: a filter kasane
/// does not know or `/Crypt` (readers may skip or pass them through and
/// read the bytes), data that does not decode, a setting not decoded
/// here. Those refuse the redaction rather than tell it the stream holds
/// nothing; a work limit reached is the limit's error.
pub(crate) fn decoded_for_check(
    doc: &Document,
    dict: &crate::object::Dict,
    data: &[u8],
) -> Result<Option<Vec<u8>>, Error> {
    const IMAGE: &[&[u8]] = &[
        b"DCTDecode",
        b"DCT",
        b"JBIG2Decode",
        b"CCITTFaxDecode",
        b"CCF",
        b"JPXDecode",
    ];
    let cannot = |why: String| Error::Unsupported {
        feature: "redaction: a stream that cannot be checked",
        detail: format!("its bytes cannot be checked for removed content ({why})"),
    };
    let resolve = |o: &Object| match doc.deref(o) {
        Ok(v) => Ok(v),
        Err(e @ Error::LimitExceeded { .. }) => Err(e),
        Err(e) => Err(cannot(e.kind().as_str().to_string())),
    };
    let filter = |k: &[u8]| dict.get(k).map(resolve).transpose();
    // Some readers take `/F` and `/DP` as `/Filter` and `/DecodeParms` on
    // any stream (and `/FFilter`, `/FDecodeParms` belong to external
    // data): what they read cannot be told from the stream decoded here.
    for key in [b"F".as_slice(), b"DP", b"FFilter", b"FDecodeParms"] {
        if dict.contains_key(key) {
            return Err(cannot(format!(
                "/{} on a stream",
                String::from_utf8_lossy(key)
            )));
        }
    }
    // `/Filter` and the names in its array may be indirect (decode_stream
    // resolves them the same way).
    let named = match filter(b"Filter")? {
        Some(Object::Array(a)) => Some(Object::Array(
            a.iter().map(resolve).collect::<Result<_, _>>()?,
        )),
        other => other,
    };
    let filters = crate::filter::normalize_filters(named.as_ref())
        .map_err(|e| cannot(e.kind().as_str().to_string()))?;
    let decoded = match filters.iter().position(|f| IMAGE.contains(&f.as_slice())) {
        Some(0) => return Ok(None),
        // The byte filters before the image filter, with their parameters.
        Some(k) => {
            let mut d = dict.clone();
            let names: Vec<Object> = filters[..k]
                .iter()
                .map(|f| Object::Name(f.clone()))
                .collect();
            d.insert(b"Filter".to_vec(), Object::Array(names));
            match filter(b"DecodeParms")? {
                Some(Object::Array(a)) => {
                    let prefix: Vec<Object> = a.into_iter().take(k).collect();
                    d.insert(b"DecodeParms".to_vec(), Object::Array(prefix));
                }
                Some(_) | None => {
                    d.remove(b"DecodeParms".as_slice());
                }
            }
            doc.decode_stream(&d, data)
        }
        None => doc.decode_stream(dict, data),
    };
    let used = filters
        .iter()
        .position(|f| IMAGE.contains(&f.as_slice()))
        .unwrap_or(filters.len());
    match decoded {
        Ok(d) => {
            let stages: Vec<Object> = match filter(b"DecodeParms")? {
                Some(Object::Array(a)) => a.iter().map(resolve).collect::<Result<_, _>>()?,
                Some(d) => vec![d],
                None => Vec::new(),
            };
            // Readers decode a predicted stream that does not end on a
            // whole row in different ways (as it is, differenced, padded
            // before the row filter is undone): which bytes they read
            // cannot be told.
            let Some(at) = predicted_stage(&filters[..used], &stages) else {
                return Ok(Some(d));
            };
            if at.stage + 1 != used {
                return Err(cannot("a predictor on a stage that is not the last".into()));
            }
            let whole = match at.png {
                // TIFF: the output is the predictor's input, byte for byte.
                false => (d.len() as u128).is_multiple_of(at.row),
                // PNG: the input has a filter byte a row; it is the
                // stage's output without the predictor.
                true => {
                    let mut plain = dict.clone();
                    let names: Vec<Object> = filters[..used]
                        .iter()
                        .map(|f| Object::Name(f.clone()))
                        .collect();
                    plain.insert(b"Filter".to_vec(), Object::Array(names));
                    let mut parms: Vec<Object> = stages.iter().take(used).cloned().collect();
                    parms.resize(used, Object::Null);
                    if let Object::Dict(p) = &mut parms[at.stage] {
                        p.remove(b"Predictor".as_slice());
                    }
                    plain.insert(b"DecodeParms".to_vec(), Object::Array(parms));
                    let raw = match doc.decode_stream(&plain, data) {
                        Ok(r) => r,
                        Err(e @ Error::LimitExceeded { .. }) => return Err(e),
                        Err(e) => return Err(cannot(e.kind().as_str().to_string())),
                    };
                    (raw.len() as u128).is_multiple_of(at.row + 1)
                }
            };
            if !whole {
                return Err(cannot(
                    "a predicted stream that does not end on a whole row".into(),
                ));
            }
            Ok(Some(d))
        }
        Err(e @ Error::LimitExceeded { .. }) => Err(e),
        Err(e) => Err(cannot(e.kind().as_str().to_string())),
    }
}

/// A filter stage that applies a predictor: which, the row length in
/// bytes (without a PNG row's filter byte), PNG or TIFF.
struct Predicted {
    stage: usize,
    row: u128,
    png: bool,
}

/// The first of `filters` that applies a predictor (Flate, LZW, Brotli —
/// the only ones that read `/Predictor`; others ignore it), with
/// `stages` its parameters.
fn predicted_stage(filters: &[Vec<u8>], stages: &[Object]) -> Option<Predicted> {
    const PREDICTED: &[&[u8]] = &[b"FlateDecode", b"Fl", b"LZWDecode", b"LZW", b"BrotliDecode"];
    for (i, f) in filters.iter().enumerate() {
        if !PREDICTED.contains(&f.as_slice()) {
            continue;
        }
        let Some(Object::Dict(d)) = stages.get(i) else {
            continue;
        };
        let int = |k: &[u8], dflt: i64| d.get(k).and_then(|o| o.as_i64()).unwrap_or(dflt);
        let predictor = int(b"Predictor", 1);
        if predictor != 2 && !(10..=15).contains(&predictor) {
            continue;
        }
        // The decode validated these (a stage that decoded): no overflow
        // in 128 bits, and never zero.
        let bits = (int(b"Columns", 1).max(1) as u128)
            .saturating_mul(int(b"Colors", 1).max(1) as u128)
            .saturating_mul(int(b"BitsPerComponent", 8).max(1) as u128);
        return Some(Predicted {
            stage: i,
            row: bits.div_ceil(8),
            png: predictor != 2,
        });
    }
    None
}

impl StreamDigests {
    /// A stream whose filter is not decoded here has no decoded digest;
    /// data that does not decode, or a work limit reached, is an error
    /// ([`decoded_for_check`]) — never a stream read as holding
    /// nothing.
    fn of(doc: &Document, dict: &crate::object::Dict, data: &[u8]) -> Result<StreamDigests, Error> {
        let decoded = decoded_for_check(doc, dict, data)?;
        let blank = match &decoded {
            Some(d) => d.iter().all(|b| b.is_ascii_whitespace()),
            None => data.iter().all(|b| b.is_ascii_whitespace()),
        };
        Ok(StreamDigests {
            stored: sha256(data),
            decoded: decoded.map(|d| sha256(&d)),
            blank,
        })
    }

    fn each(&self) -> impl Iterator<Item = [u8; 32]> {
        std::iter::once(self.stored).chain(self.decoded)
    }
}

impl Index {
    /// The streams, in object order, with their digests.
    pub(crate) fn streams(&self) -> impl Iterator<Item = (IndirectRef, StreamDigests)> + '_ {
        self.objects
            .iter()
            .filter_map(|(r, _)| self.digests.get(r).map(|d| (*r, *d)))
    }

    pub(crate) fn build(doc: &Document, limits: &Limits) -> Result<Index, Error> {
        let refs: Vec<IndirectRef> = doc
            .xref_entries()
            .filter(|(_, e)| !matches!(e, crate::xref::XrefEntry::Free { .. }))
            .map(|(r, _)| r)
            .collect();
        if refs.len() as u64 > limits.max_audit_elements {
            return Err(Error::LimitExceeded {
                limit: "max_audit_elements",
                max: limits.max_audit_elements,
            });
        }
        let mut objects = Vec::with_capacity(refs.len());
        let mut digests = HashMap::new();
        for r in refs {
            let o = doc.resolve(r)?;
            if let Object::Stream { dict, data } = &o {
                digests.insert(r, StreamDigests::of(doc, dict, data)?);
            }
            objects.push((r, o));
        }
        Ok(Index { objects, digests })
    }
}

/// The reference graph of a document: who refers to whom, under which
/// key, and what the trailer reaches.
pub(crate) struct RefGraph {
    /// Per object: the objects referring to it, with the key path from
    /// the referrer's top level.
    pub(crate) parents: HashMap<IndirectRef, Vec<(Option<IndirectRef>, String)>>,
    pub(crate) reachable: HashSet<IndirectRef>,
}

impl RefGraph {
    pub(crate) fn build(doc: &Document, idx: &Index, limits: &Limits) -> Result<RefGraph, Error> {
        let mut parents: HashMap<IndirectRef, Vec<(Option<IndirectRef>, String)>> = HashMap::new();
        let mut edges: HashMap<IndirectRef, Vec<IndirectRef>> = HashMap::new();
        let mut budget: u64 = 0;
        let mut out_edges =
            |from: Option<IndirectRef>,
             o: &Object,
             parents: &mut HashMap<IndirectRef, Vec<(Option<IndirectRef>, String)>>|
             -> Result<Vec<IndirectRef>, Error> {
                let mut found = Vec::new();
                let mut stack: Vec<(&Object, String)> = vec![(o, String::new())];
                while let Some((o, path)) = stack.pop() {
                    budget += 1;
                    if budget > limits.max_audit_elements.saturating_mul(4) {
                        return Err(Error::LimitExceeded {
                            limit: "max_audit_elements",
                            max: limits.max_audit_elements,
                        });
                    }
                    match o {
                        Object::Ref(r) => {
                            let e = parents.entry(*r).or_default();
                            if e.len() < 8 {
                                e.push((from, path));
                            }
                            found.push(*r);
                        }
                        Object::Array(a) => {
                            for (i, v) in a.iter().enumerate() {
                                stack.push((v, format!("{path}[{i}]")));
                            }
                        }
                        Object::Dict(d) | Object::Stream { dict: d, .. } => {
                            for (k, v) in d {
                                stack.push((v, format!("{path}/{}", String::from_utf8_lossy(k))));
                            }
                        }
                        _ => {}
                    }
                }
                Ok(found)
            };
        let trailer = Object::Dict(doc.trailer().clone());
        let roots = out_edges(None, &trailer, &mut parents)?;
        for (r, o) in &idx.objects {
            let e = out_edges(Some(*r), o, &mut parents)?;
            edges.insert(*r, e);
        }
        let mut reachable: HashSet<IndirectRef> = HashSet::new();
        let mut queue: VecDeque<IndirectRef> = roots.into_iter().collect();
        while let Some(r) = queue.pop_front() {
            if !reachable.insert(r) {
                continue;
            }
            if let Some(next) = edges.get(&r) {
                queue.extend(next.iter().copied().filter(|n| !reachable.contains(n)));
            }
        }
        Ok(RefGraph { parents, reachable })
    }

    /// A chain of referrers from the trailer to `r`, as key paths, for
    /// messages (`/Root/PieceInfo/App/Private`); `None` if none is found.
    pub(crate) fn path_to(&self, r: IndirectRef) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = r;
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(cur) || parts.len() > 32 {
                return None;
            }
            let ps = self.parents.get(&cur)?;
            // Prefer the trailer, then a reachable referrer.
            let (from, path) = ps.iter().find(|(f, _)| f.is_none()).or_else(|| {
                ps.iter()
                    .find(|(f, _)| f.is_some_and(|f| self.reachable.contains(&f)))
            })?;
            parts.push(path.clone());
            match from {
                None => break,
                Some(f) => cur = *f,
            }
        }
        parts.reverse();
        Some(parts.concat())
    }
}

/// Every object of the output is reachable from its trailer.
pub(crate) fn check_reachable(idx: &Index, graph: &RefGraph) -> Result<(), Error> {
    for (r, _) in &idx.objects {
        if !graph.reachable.contains(r) {
            return Err(fail(format!(
                "object {r} is in the output but nothing reachable refers to it"
            )));
        }
    }
    Ok(())
}

/// Digests of the streams `u` lists, with the content-bearing roles they
/// are used in (blank streams left out).
fn used_digests(
    doc: &Document,
    u: &Usage,
    idx: Option<&Index>,
) -> Result<HashMap<[u8; 32], BTreeSet<Use>>, Error> {
    let mut out: HashMap<[u8; 32], BTreeSet<Use>> = HashMap::new();
    for (r, (roles, _)) in &u.used {
        let d = match idx.and_then(|i| i.digests.get(r)) {
            Some(d) => *d,
            None => match doc.resolve(*r)? {
                Object::Stream { dict, data } => StreamDigests::of(doc, &dict, &data)?,
                _ => continue,
            },
        };
        // An empty or whitespace-only content stream carries nothing;
        // the same bytes as samples, a palette or a function do.
        if d.blank && roles.iter().all(|r| r.content_language()) {
            continue;
        }
        for x in d.each() {
            out.entry(x).or_default().extend(roles.iter().copied());
        }
    }
    Ok(out)
}

/// The use invariant and non-interference (see the module
/// documentation): `input` the document redacted (substitutes embedded,
/// if asked), `out` the re-parsed output, `edited` the pages redacted.
pub(crate) fn check_use(
    input: &Document,
    out: &Document,
    idx: &Index,
    graph: &RefGraph,
    edited: &BTreeSet<usize>,
    limits: &Limits,
) -> Result<(), Error> {
    let is_edited = |i: usize| edited.contains(&i);
    // What the edited pages used, every undecidable point counted.
    let before = usage(input, &is_edited, Bound::Over, limits)?;
    let wanted: HashMap<[u8; 32], BTreeSet<Use>> = used_digests(input, &before, None)?
        .into_iter()
        .filter(|(_, roles)| roles.iter().any(|r| r.content_bearing()))
        .collect();
    if !wanted.is_empty() {
        // The output streams holding such data.
        let held: Vec<(IndirectRef, [u8; 32])> = idx
            .digests
            .iter()
            .filter_map(|(r, d)| {
                d.each()
                    .find(|x| wanted.contains_key(x))
                    .map(|x| (*r, x, d.blank))
            })
            .filter(|(_, x, blank)| !(*blank && wanted[x].iter().all(|u| u.content_language())))
            .map(|(r, x, _)| (r, x))
            .collect();
        if !held.is_empty() {
            let mut live: HashSet<[u8; 32]> = HashSet::new();
            // Excused only by a use that pictures or spells content too:
            // the same bytes as some font's `/ToUnicode` excuse nothing.
            let content = |m: HashMap<[u8; 32], BTreeSet<Use>>| {
                m.into_iter()
                    .filter(|(_, roles)| roles.iter().any(|r| r.content_bearing()))
                    .map(|(x, _)| x)
                    .collect::<Vec<_>>()
            };
            let after = usage(out, &is_edited, Bound::Under, limits)?;
            live.extend(content(used_digests(out, &after, Some(idx))?));
            // A shown annotation the edit left as it was keeps all its
            // own appearances, the states and down or rollover ones a
            // reader may not draw now: its data, outside the rects (the
            // same bytes elsewhere are reported).
            live.extend(kept_annotation_appearances(input, out, idx)?);
            let mut left: Vec<&(IndirectRef, [u8; 32])> =
                held.iter().filter(|(_, x)| !live.contains(x)).collect();
            if !left.is_empty() {
                // Page by page, until every copy is found used.
                for i in (0..out.pages().len()).filter(|i| !is_edited(*i)) {
                    let rest = usage_of(out, &[i], Bound::Under, limits)?;
                    live.extend(content(used_digests(out, &rest, Some(idx))?));
                    left.retain(|(_, x)| !live.contains(x));
                    if left.is_empty() {
                        break;
                    }
                }
            }
            if let Some((r, x)) = left.into_iter().min_by_key(|(r, _)| *r) {
                let roles: Vec<String> = wanted[x].iter().map(|u| format!("{u:?}")).collect();
                return Err(fail(format!(
                    "object {r} holds data an edited page used ({}) that the output carries without \
                     using it{}",
                    roles.join(", "),
                    graph
                        .path_to(*r)
                        .map(|p| format!(" (reached by {p})"))
                        .unwrap_or_default()
                )));
            }
        }
    }
    non_interference(input, out, idx, edited, limits)
}

/// An annotation's print and its appearance streams' digests.
type PrintedAppearances = ([u8; 32], Vec<[u8; 32]>);

/// The digests of the appearance streams (every key and state) of the
/// shown annotations each output page holds unchanged: an annotation whose
/// print is that of one on the same page of the input, the stream one
/// that input annotation had too.
fn kept_annotation_appearances(
    input: &Document,
    out: &Document,
    idx: &Index,
) -> Result<HashSet<[u8; 32]>, Error> {
    // Per annotation: its print and its appearance streams' digests.
    // Input digests by reference, computed once (the output's are in
    // its index).
    let mut digests: HashMap<IndirectRef, Option<[u8; 32]>> = HashMap::new();
    let mut annots =
        |doc: &Document, i: usize, idx: Option<&Index>| -> Result<Vec<PrintedAppearances>, Error> {
            let mut v = Vec::new();
            let Some(page) = doc.pages().get(i) else {
                return Ok(v);
            };
            let Some(a) = crate::redact_diag::page_dict_entry(doc, page, b"Annots")? else {
                return Ok(v);
            };
            for x in doc.deref(&a)?.as_array().unwrap_or(&[]) {
                let Some(d) = doc.deref(x)?.as_dict().cloned() else {
                    continue;
                };
                // A hidden one (Hidden, NoView, any /OC, a /F not an integer)
                // excuses nothing: no reader shows it.
                let flags = match d.get(b"F".as_slice()).map(|f| doc.deref(f)).transpose()? {
                    None => Some(0),
                    Some(Object::Integer(i)) => Some(i),
                    Some(_) => None,
                };
                if !flags.is_some_and(|f| f & (2 | 32) == 0) || d.contains_key(b"OC".as_slice()) {
                    continue;
                }
                let mut streams = Vec::new();
                if let Some(ap) = d.get(b"AP".as_slice()) {
                    let ap = doc.deref(ap)?;
                    for v in ap
                        .as_dict()
                        .map(|a| a.values().cloned().collect::<Vec<_>>())
                        .unwrap_or_default()
                    {
                        let states: Vec<Object> = match &v {
                            Object::Ref(r) => match doc.resolve(*r)? {
                                Object::Dict(s) => s.values().cloned().collect(),
                                _ => vec![v.clone()],
                            },
                            Object::Dict(s) => s.values().cloned().collect(),
                            _ => Vec::new(),
                        };
                        for st in states {
                            let Object::Ref(r) = st else { continue };
                            // The output's from its index (a reference not
                            // in it holds no stream); the input's cached —
                            // never one for the other.
                            let dg = match idx {
                                Some(i) => i.digests.get(&r).map(|d| d.stored),
                                None => match digests.get(&r) {
                                    Some(d) => *d,
                                    None => {
                                        let d = match doc.resolve(r)? {
                                            Object::Stream { data, .. } => Some(sha256(&data)),
                                            _ => None,
                                        };
                                        digests.insert(r, d);
                                        d
                                    }
                                },
                            };
                            streams.extend(dg);
                        }
                    }
                }
                v.push((annotation_print(&d), streams));
            }
            Ok(v)
        };
    let mut kept: HashSet<[u8; 32]> = HashSet::new();
    for i in 0..out.pages().len().min(input.pages().len()) {
        // The input page's annotations by print: the streams each print
        // had.
        let mut before: HashMap<[u8; 32], HashSet<[u8; 32]>> = HashMap::new();
        for (p, had) in annots(input, i, None)? {
            before.entry(p).or_default().extend(had);
        }
        if before.is_empty() {
            continue;
        }
        for (print, streams) in annots(out, i, Some(idx))? {
            if let Some(had) = before.get(&print) {
                kept.extend(streams.iter().filter(|s| had.contains(*s)));
            }
        }
    }
    // Both digests of each such stream (stored and decoded).
    let mut all = HashSet::new();
    for d in idx.digests.values() {
        if kept.contains(&d.stored) {
            all.extend(d.each());
        }
    }
    Ok(all)
}

/// Every page not edited uses the same streams in the output as in the
/// input, by digest (a thumbnail may be gone).
fn non_interference(
    input: &Document,
    out: &Document,
    idx: &Index,
    edited: &BTreeSet<usize>,
    limits: &Limits,
) -> Result<(), Error> {
    let n = input.pages().len();
    if out.pages().len() != n {
        return Err(fail(format!(
            "the output has {} pages, the input {n}",
            out.pages().len()
        )));
    }
    let others: Vec<usize> = (0..n).filter(|i| !edited.contains(i)).collect();
    if others.is_empty() {
        return Ok(());
    }
    // Pages whose drawing is the same graph in both need no walk.
    let mut sig_in = Signatures::new(input);
    let mut sig_out = Signatures::new(out);
    let mut walk: BTreeSet<usize> = BTreeSet::new();
    for &i in &others {
        let a = sig_in.page(&input.pages()[i], limits)?;
        let b = sig_out.page(&out.pages()[i], limits)?;
        if a.is_none() || a != b {
            walk.insert(i);
        }
    }
    if walk.is_empty() {
        return Ok(());
    }
    // Everything a reader may draw, both sides: every appearance state,
    // Hidden annotations, optional content (a narrower set would let an
    // edit of hidden content on another page through).
    let sel: Vec<usize> = walk.iter().copied().collect();
    let a = usage_of(input, &sel, Bound::Complete, limits)?;
    let b = usage_of(out, &sel, Bound::Complete, limits)?;
    for &i in &walk {
        // A page whose use could not be decided (content that does not
        // parse, an operator kept uninterpreted in recovery mode) cannot
        // be shown to draw the same.
        if a.undecided_pages.contains(&i) || b.undecided_pages.contains(&i) {
            return Err(fail(format!(
                "page {} (not edited) changed, and what it draws could not be decided",
                i + 1
            )));
        }
        let set = |doc: &Document,
                   u: &Usage,
                   idx: Option<&Index>|
         -> Result<BTreeSet<(Use, [u8; 32])>, Error> {
            let mut s = BTreeSet::new();
            for (r, roles) in u.on_page(i) {
                let d = match idx.and_then(|x| x.digests.get(&r)) {
                    Some(d) => *d,
                    None => match doc.resolve(r)? {
                        Object::Stream { dict, data } => StreamDigests::of(doc, &dict, &data)?,
                        _ => continue,
                    },
                };
                // What is drawn: a font's code data may be rewritten (a
                // Type 3 font losing glyphs no page shows gets a new
                // `/ToUnicode` for every page using it).
                for role in roles.iter().filter(|r| r.content_bearing()) {
                    s.insert((*role, d.stored));
                }
            }
            Ok(s)
        };
        let before = set(input, &a, None)?;
        let after = set(out, &b, Some(idx))?;
        let lost: Vec<&(Use, [u8; 32])> = before
            .difference(&after)
            .filter(|(role, _)| *role != Use::Thumbnail)
            .collect();
        let gained: Vec<&(Use, [u8; 32])> = after.difference(&before).collect();
        if let Some((role, _)) = lost.first().or(gained.first()) {
            return Err(fail(format!(
                "page {} (not edited) draws differently in the output ({} {role:?} stream(s) \
                 changed): an edit of a shared object reached it",
                i + 1,
                lost.len() + gained.len()
            )));
        }
    }
    Ok(())
}

/// A digest of what a page draws from — its content streams, its
/// resources in force, annotations and thumbnail — as a graph
/// (references replaced by what they refer to; a page by its index; the
/// back links of each `/Annots` entry — its `/P`, `/Parent`, `/Popup`,
/// `/IRT` — left out there and nowhere else), so the same in an output
/// that renumbered its objects. `None` when the graph has a cycle or
/// is too large to digest.
struct Signatures<'a> {
    doc: &'a Document,
    /// Every page object, with its index.
    pages: HashMap<IndirectRef, usize>,
    /// By reference and whether a page may stand for its index there.
    memo: HashMap<(IndirectRef, bool), Option<[u8; 32]>>,
    /// Digesting what an annotation links to (`/Dest`, actions), where a
    /// page is a destination, by index; elsewhere a page reached means
    /// no signature (the page is walked).
    links: bool,
    open: HashSet<IndirectRef>,
    work: u64,
}

/// The keys of an annotation (an entry of a page's `/Annots`) that
/// link back to its page, field or other annotations; the signature
/// leaves them out there, and only there.
const ANNOT_BACK_LINKS: &[&[u8]] = &[b"P", b"Parent", b"Popup", b"IRT"];

impl<'a> Signatures<'a> {
    fn new(doc: &'a Document) -> Self {
        Signatures {
            doc,
            pages: doc
                .pages()
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.object_ref().map(|r| (r, i)))
                .collect(),
            memo: HashMap::new(),
            links: false,
            open: HashSet::new(),
            work: 0,
        }
    }

    fn page(
        &mut self,
        page: &crate::page::Page,
        limits: &Limits,
    ) -> Result<Option<[u8; 32]>, Error> {
        let Some(pr) = page.object_ref() else {
            return Ok(None);
        };
        let pd = match self.doc.resolve(pr)? {
            Object::Dict(d) => d,
            _ => return Ok(None),
        };
        let mut parts = Vec::new();
        // The annotations: each entry's own dictionary without its back
        // links, its values digested as anywhere else.
        parts.extend_from_slice(b"Annots");
        match pd.get(b"Annots".as_slice()) {
            None => parts.push(0),
            Some(a) => {
                let a = self.doc.deref(a)?;
                let Some(a) = a.as_array() else {
                    return Ok(None);
                };
                parts.extend_from_slice(&(a.len() as u64).to_be_bytes());
                for e in a {
                    let d = self.doc.deref(e)?;
                    let Some(d) = d.as_dict() else {
                        return Ok(None);
                    };
                    let mut keys: Vec<&Vec<u8>> = d
                        .keys()
                        .filter(|k| !ANNOT_BACK_LINKS.contains(&k.as_slice()))
                        .collect();
                    keys.sort();
                    parts.push(b'<');
                    for k in keys {
                        parts.extend_from_slice(&(k.len() as u64).to_be_bytes());
                        parts.extend_from_slice(k);
                        self.links = matches!(k.as_slice(), b"Dest" | b"A" | b"AA" | b"PA");
                        let v = self.value(&d[k.as_slice()], limits);
                        self.links = false;
                        match v? {
                            Some(x) => parts.extend_from_slice(&x),
                            None => return Ok(None),
                        }
                    }
                    parts.push(b'>');
                }
            }
        }
        for k in [b"Contents".as_slice(), b"Thumb", b"Group"] {
            parts.extend_from_slice(k);
            match pd.get(k) {
                Some(v) => match self.value(v, limits)? {
                    Some(d) => parts.extend_from_slice(&d),
                    None => return Ok(None),
                },
                None => parts.push(0),
            }
        }
        parts.extend_from_slice(b"Resources");
        match page.resources() {
            Some(v) => match self.value(v, limits)? {
                Some(d) => parts.extend_from_slice(&d),
                None => return Ok(None),
            },
            None => parts.push(0),
        }
        Ok(Some(sha256(&parts)))
    }

    /// The digest of `o`: references are digested once (memoized) and
    /// written as their digest; direct values are written inline.
    fn value(&mut self, o: &Object, limits: &Limits) -> Result<Option<[u8; 32]>, Error> {
        if let Object::Ref(r) = o {
            // A page: in what an annotation links to, by its place in
            // the page tree (the same in both files); anywhere else it
            // may be read as something drawn, and is not digested.
            if let Some(i) = self.pages.get(r) {
                if !self.links {
                    return Ok(None);
                }
                let mut b = b"page".to_vec();
                b.extend_from_slice(&(*i as u64).to_be_bytes());
                return Ok(Some(sha256(&b)));
            }
            if let Some(d) = self.memo.get(&(*r, self.links)) {
                return Ok(*d);
            }
            // A cycle, or too deep a chain: no signature (the page is
            // walked).
            if self.open.len() >= 256 || !self.open.insert(*r) {
                return Ok(None);
            }
            let t = self.doc.resolve(*r)?;
            let mut buf = Vec::new();
            let ok = self.write(&t, &mut buf, limits)?;
            let d = ok.then(|| sha256(&buf));
            self.open.remove(r);
            self.memo.insert((*r, self.links), d);
            return Ok(d);
        }
        let mut buf = Vec::new();
        Ok(self.write(o, &mut buf, limits)?.then(|| sha256(&buf)))
    }

    /// Write `o` canonically into `out`; `false` on a cycle or too much
    /// work.
    fn write(&mut self, o: &Object, out: &mut Vec<u8>, limits: &Limits) -> Result<bool, Error> {
        self.work += 1;
        if self.work > limits.max_audit_elements {
            return Ok(false);
        }
        match o {
            Object::Ref(_) => match self.value(o, limits)? {
                Some(d) => {
                    out.push(b'R');
                    out.extend_from_slice(&d);
                }
                None => return Ok(false),
            },
            Object::Dict(d) | Object::Stream { dict: d, .. } => {
                if let Object::Stream { data, .. } = o {
                    out.push(b'S');
                    out.extend_from_slice(&sha256(data));
                }
                out.push(b'<');
                let mut keys: Vec<&Vec<u8>> = d.keys().collect();
                keys.sort();
                for k in keys {
                    out.extend_from_slice(&(k.len() as u64).to_be_bytes());
                    out.extend_from_slice(k);
                    if !self.write(&d[k], out, limits)? {
                        return Ok(false);
                    }
                }
                out.push(b'>');
            }
            Object::Array(a) => {
                out.push(b'[');
                out.extend_from_slice(&(a.len() as u64).to_be_bytes());
                for v in a {
                    if !self.write(v, out, limits)? {
                        return Ok(false);
                    }
                }
            }
            Object::Integer(i) => {
                out.push(b'i');
                out.extend_from_slice(&i.to_be_bytes());
            }
            Object::Real(f) => {
                out.push(b'f');
                out.extend_from_slice(&f.to_bits().to_be_bytes());
            }
            Object::Name(n) => {
                out.push(b'n');
                out.extend_from_slice(&(n.len() as u64).to_be_bytes());
                out.extend_from_slice(n);
            }
            Object::String(t) => {
                out.push(b's');
                out.extend_from_slice(&(t.len() as u64).to_be_bytes());
                out.extend_from_slice(t);
            }
            other => {
                out.push(b'.');
                out.extend_from_slice(format!("{other:?}").as_bytes());
            }
        }
        Ok(true)
    }
}

/// The print of a dictionary for [`check_removed_annotations`]: that of
/// [`crate::remove_region::annotation_print`] without the keys a stream
/// adds (a copy written as a stream's dictionary has them).
fn annotation_print(d: &crate::object::Dict) -> [u8; 32] {
    let mut d = d.clone();
    for k in [
        b"Length".as_slice(),
        b"Filter",
        b"DecodeParms",
        b"DL",
        b"FFilter",
        b"FDecodeParms",
    ] {
        d.remove(k);
    }
    // A stream's file specification, not an annotation's flags.
    if !matches!(d.get(b"F".as_slice()), Some(Object::Integer(_)) | None) {
        d.remove(b"F".as_slice());
    }
    crate::remove_region::annotation_print(&d)
}

/// The annotations the output's pages hold, by identity: the
/// references in their `/Annots`, and the objects holding direct ones
/// (a page whose `/Annots` is a direct array, an `/Annots` array object).
pub(crate) struct AnnotEntries {
    /// The references an output page's `/Annots` array lists.
    refs: HashSet<IndirectRef>,
    /// `/Annots` arrays written as objects of their own.
    arrays: HashSet<IndirectRef>,
    /// Pages whose `/Annots` is a direct array.
    pages: HashSet<IndirectRef>,
}

impl AnnotEntries {
    pub(crate) fn of(out: &Document) -> Result<AnnotEntries, Error> {
        let mut e = AnnotEntries {
            refs: HashSet::new(),
            arrays: HashSet::new(),
            pages: HashSet::new(),
        };
        for page in out.pages() {
            let Some(pr) = page.object_ref() else {
                continue;
            };
            let Object::Dict(pd) = out.resolve(pr)? else {
                continue;
            };
            // Only an array is an /Annots readers read; anything else
            // excuses nothing.
            let arr = match pd.get(b"Annots".as_slice()) {
                Some(Object::Ref(ar)) => match out.resolve(*ar)? {
                    a @ Object::Array(_) => {
                        e.arrays.insert(*ar);
                        a
                    }
                    _ => continue,
                },
                Some(a @ Object::Array(_)) => {
                    e.pages.insert(pr);
                    a.clone()
                }
                _ => continue,
            };
            for x in arr.as_array().unwrap_or(&[]) {
                if let Object::Ref(r) = x {
                    e.refs.insert(*r);
                }
            }
        }
        Ok(e)
    }

    /// The first dictionary in object `r` (`o`), a stream's included, at
    /// any depth, for which `hit` holds — leaving out the dictionaries
    /// that are themselves entries of a page's `/Annots` (what a page
    /// still holds is not a copy, whatever its content), not their
    /// values.
    pub(crate) fn find(
        &self,
        r: IndirectRef,
        o: &Object,
        hit: &dyn Fn(&crate::object::Dict) -> bool,
    ) -> bool {
        // (value, whether it is an /Annots entry, whether its elements
        // are)
        let entries_below = match o {
            Object::Array(_) => self.arrays.contains(&r),
            _ => false,
        };
        let mut stack: Vec<(&Object, bool, bool)> =
            vec![(o, self.refs.contains(&r), entries_below)];
        let page = self.pages.contains(&r) && matches!(o, Object::Dict(_));
        let mut top = true;
        while let Some((o, entry, entries)) = stack.pop() {
            match o {
                Object::Array(a) => {
                    for v in a {
                        stack.push((v, entries, false));
                    }
                }
                Object::Dict(d) | Object::Stream { dict: d, .. } => {
                    if !entry && hit(d) {
                        return true;
                    }
                    for (k, v) in d {
                        // The direct /Annots array of a page.
                        let annots = top && page && k.as_slice() == b"Annots";
                        stack.push((v, false, annots && matches!(v, Object::Array(_))));
                    }
                }
                _ => {}
            }
            top = false;
        }
        false
    }
}

/// No annotation an edited page had in the input and does not have in
/// the output is still in the output, as any dictionary or a stream's
/// dictionary, whatever refers to it. The removed annotations are found
/// by comparing each edited page's annotations (prints, counted: of two
/// alike, one removed is removed), not from the edit's record; what the
/// output's pages hold is excused by identity only.
pub(crate) fn check_removed_annotations(
    input: &Document,
    out: &Document,
    idx: &Index,
    graph: &RefGraph,
    edited: &BTreeSet<usize>,
) -> Result<(), Error> {
    let prints = |doc: &Document, i: usize| -> Result<HashMap<[u8; 32], usize>, Error> {
        let mut set = HashMap::new();
        let Some(page) = doc.pages().get(i) else {
            return Ok(set);
        };
        if let Some(a) = crate::redact_diag::page_dict_entry(doc, page, b"Annots")? {
            for x in doc.deref(&a)?.as_array().unwrap_or(&[]) {
                if let Some(d) = doc.deref(x)?.as_dict() {
                    *set.entry(annotation_print(d)).or_insert(0) += 1;
                }
            }
        }
        Ok(set)
    };
    let mut removed: HashSet<[u8; 32]> = HashSet::new();
    for &i in edited {
        let kept = prints(out, i)?;
        for (p, n) in prints(input, i)? {
            if kept.get(&p).copied().unwrap_or(0) < n {
                removed.insert(p);
            }
        }
    }
    if removed.is_empty() {
        return Ok(());
    }
    let entries = AnnotEntries::of(out)?;
    for (r, o) in &idx.objects {
        if entries.find(*r, o, &|d| removed.contains(&annotation_print(d))) {
            return Err(fail(format!(
                "object {r} holds an annotation an edited page no longer has{}",
                graph
                    .path_to(*r)
                    .map(|p| format!(" (reached by {p})"))
                    .unwrap_or_default()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdf(objs: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = std::collections::BTreeMap::new();
        for (n, b) in objs {
            offs.insert(*n, out.len());
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            out.extend_from_slice(b);
            out.extend_from_slice(b"\nendobj\n");
        }
        let size = offs.keys().max().unwrap() + 1;
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for i in 1..size {
            match offs.get(&i) {
                Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
                None => out.extend_from_slice(b"0000000000 65535 f \n"),
            }
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes(),
        );
        out
    }

    fn stream(data: &str) -> Vec<u8> {
        format!("<< /Length {} >>\nstream\n{data}\nendstream", data.len()).into_bytes()
    }

    const PAGES: &[u8] = b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>";
    const P1: &[u8] = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>";
    const P2: &[u8] = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 6 0 R \
        /Annots [7 0 R] >>";
    const NOTE: &[u8] = b"<< /Type /Annot /Subtype /Text /Rect [1 1 2 2] /Contents (note) >>";

    fn input() -> Vec<u8> {
        pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
            (2, PAGES),
            (3, P1),
            (4, &stream("0 0 10 10 re f 50 50 10 10 re f")),
            (5, P2),
            (6, &stream("20 20 5 5 re f")),
            (7, NOTE),
        ])
    }

    fn check(out: &[u8]) -> Result<(), Error> {
        let l = Limits::default();
        let a = Document::from_bytes(&input()).unwrap();
        let b = Document::from_bytes(out).unwrap();
        let idx = Index::build(&b, &l)?;
        let graph = RefGraph::build(&b, &idx, &l)?;
        check_reachable(&idx, &graph)?;
        let edited: BTreeSet<usize> = [0].into();
        check_use(&a, &b, &idx, &graph, &edited, &l)?;
        check_removed_annotations(&a, &b, &idx, &graph, &edited)
    }

    /// The invariants alone — no record of the edit — accept a clean
    /// output and fail each way removed data stayed in past versions.
    #[test]
    fn invariants_without_the_edits_record() {
        let new4 = stream("0 0 10 10 re f");
        let old4 = stream("0 0 10 10 re f 50 50 10 10 re f");
        let clean = pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
            (2, PAGES),
            (3, P1),
            (4, &new4),
            (5, P2),
            (6, &stream("20 20 5 5 re f")),
            (7, NOTE),
        ]);
        check(&clean).unwrap();
        // The original content kept through a private catalog entry.
        let aliased = pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R /XPriv 8 0 R >>"),
            (2, PAGES),
            (3, P1),
            (4, &new4),
            (5, P2),
            (6, &stream("20 20 5 5 re f")),
            (7, NOTE),
            (8, &old4),
        ]);
        let e = check(&aliased).unwrap_err().to_string();
        assert!(
            e.contains("object 8 0 R") && e.contains("/Root/XPriv"),
            "{e}"
        );
        // A page not edited drawing differently.
        let changed = pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
            (2, PAGES),
            (3, P1),
            (4, &new4),
            (5, P2),
            (6, &stream("20 20 6 6 re f")),
            (7, NOTE),
        ]);
        let e = check(&changed).unwrap_err().to_string();
        assert!(e.contains("page 2 (not edited)"), "{e}");
        // An object nothing refers to.
        let orphan = pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
            (2, PAGES),
            (3, P1),
            (4, &new4),
            (5, P2),
            (6, &stream("20 20 5 5 re f")),
            (7, NOTE),
            (9, b"<< /Anything 1 >>"),
        ]);
        let e = check(&orphan).unwrap_err().to_string();
        assert!(e.contains("object 9 0 R"), "{e}");
    }

    /// An annotation the edited page lost, kept as a stream's dictionary
    /// (whatever its stream keys), fails.
    #[test]
    fn a_removed_annotation_as_a_stream_dictionary() {
        let annotated = |p1: &[u8], extra: &[(u32, &[u8])]| {
            let mut objs: Vec<(u32, &[u8])> = vec![
                (1, b"<< /Type /Catalog /Pages 2 0 R /XPriv 9 0 R >>"),
                (2, PAGES),
                (3, p1),
                (5, P2),
                (7, NOTE),
            ];
            objs.extend_from_slice(extra);
            pdf(&objs)
        };
        let l = Limits::default();
        let p1 = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Annots [8 0 R] >>";
        let annot = b"<< /Type /Annot /Subtype /Text /Rect [5 5 9 9] /Contents (removed) >>";
        let a = annotated(
            p1,
            &[(8, annot), (9, b"<< >>"), (6, &stream("20 20 5 5 re f"))],
        );
        let copy = b"<< /Type /Annot /Subtype /Text /Rect [5 5 9 9] /Contents (removed) /Length 3 \
            /Filter /ASCIIHexDecode >>\nstream\n00>\nendstream";
        let b = annotated(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>",
            &[(9, copy), (6, &stream("20 20 5 5 re f"))],
        );
        let a = Document::from_bytes(&a).unwrap();
        let b = Document::from_bytes(&b).unwrap();
        let idx = Index::build(&b, &l).unwrap();
        let graph = RefGraph::build(&b, &idx, &l).unwrap();
        let e = check_removed_annotations(&a, &b, &idx, &graph, &[0].into())
            .unwrap_err()
            .to_string();
        assert!(e.contains("object 9 0 R"), "{e}");
    }

    fn streamd(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        v.extend_from_slice(data);
        v.extend_from_slice(b"\nendstream");
        v
    }

    fn check_pair(a: &[u8], b: &[u8]) -> Result<(), Error> {
        let l = Limits::default();
        let a = Document::from_bytes(a).unwrap();
        let b = Document::from_bytes(b).unwrap();
        let idx = Index::build(&b, &l)?;
        let graph = RefGraph::build(&b, &idx, &l)?;
        check_use(&a, &b, &idx, &graph, &[0].into(), &l)
    }

    /// Non-interference compares all a reader may draw on a page not
    /// edited: content under optional content, an XObject with `/OC`, a
    /// rollover appearance. (Review.)
    #[test]
    fn non_interference_compares_everything_drawn() {
        for kind in ["xobject", "bdc", "rollover"] {
            let make = |body: &[u8]| {
                let (content, oc, resources, annots): (&[u8], &str, &str, &str) = match kind {
                    "xobject" => (b"/P Do", "/OC 8 0 R", "/XObject << /P 7 0 R >>", ""),
                    "bdc" => (
                        b"/OC /L BDC /P Do EMC",
                        "",
                        "/XObject << /P 7 0 R >> /Properties << /L 8 0 R >>",
                        "",
                    ),
                    _ => (b"", "", "", "/Annots [9 0 R]"),
                };
                let p2 = format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 6 0 R /Resources << {resources} >> {annots} >>"
                );
                let fm = streamd(
                    &format!(
                        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >> {oc}"
                    ),
                    body,
                );
                let mut objs: Vec<(u32, Vec<u8>)> = vec![
                    (1, b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [8 0 R] /D << /BaseState /ON >> >> >>".to_vec()),
                    (2, PAGES.to_vec()),
                    (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec()),
                    (4, stream("0 0 1 1 re f")),
                    (5, p2.into_bytes()),
                    (6, streamd("", content)),
                    (7, fm),
                    (8, b"<< /Type /OCG /Name (layer) >>".to_vec()),
                ];
                if kind == "rollover" {
                    objs.push((9, b"<< /Type /Annot /Subtype /Stamp /Rect [0 0 100 100] /AP << /N 10 0 R /R 7 0 R >> >>".to_vec()));
                    objs.push((
                        10,
                        streamd(
                            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >>",
                            b"",
                        ),
                    ));
                }
                let refs: Vec<(u32, &[u8])> =
                    objs.iter().map(|(n, b)| (*n, b.as_slice())).collect();
                pdf(&refs)
            };
            let e = check_pair(&make(b"0 0 10 10 re f"), &make(b"50 50 10 10 re f"))
                .unwrap_err()
                .to_string();
            assert!(e.contains("page 2 (not edited)"), "{kind}: {e}");
        }
    }

    /// The page signature leaves out back links only in `/Annots`
    /// entries: resources named `/P` and `/S` are compared. (Review.)
    #[test]
    fn signature_back_links_by_context() {
        let make = |body: &[u8]| {
            let objs: Vec<(u32, Vec<u8>)> = vec![
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (2, PAGES.to_vec()),
                (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_vec()),
                (4, stream("0 0 1 1 re f")),
                (5, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 6 0 R /Resources << /XObject << /P 7 0 R /S 8 0 R >> >> >>".to_vec()),
                (6, stream("/P Do")),
                (7, streamd("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >>", body)),
                (8, streamd("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >>", b"")),
            ];
            let refs: Vec<(u32, &[u8])> = objs.iter().map(|(n, b)| (*n, b.as_slice())).collect();
            pdf(&refs)
        };
        let e = check_pair(&make(b"0 0 10 10 re f"), &make(b"50 50 10 10 re f"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("page 2 (not edited)"), "{e}");
    }

    /// A page dictionary read as another page's shading: the signature
    /// does not stand a page for its index there. (Review.)
    #[test]
    fn a_page_used_as_a_resource_is_compared() {
        let make = |data: &[u8]| {
            let objs: Vec<(u32, Vec<u8>)> = vec![
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (2, PAGES.to_vec()),
                (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << >> /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 100 0] /Extend [true true] /Function 8 0 R >>".to_vec()),
                (4, stream("")),
                (5, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 6 0 R /Resources << /Shading << /S 3 0 R >> >> >>".to_vec()),
                (6, stream("/S sh")),
                (8, streamd("/FunctionType 0 /Domain [0 1] /Range [0 1 0 1 0 1] /Size [2] /BitsPerSample 8", data)),
            ];
            let refs: Vec<(u32, &[u8])> = objs.iter().map(|(n, b)| (*n, b.as_slice())).collect();
            pdf(&refs)
        };
        let e = check_pair(
            &make(b"\xff\x00\x00\x00\x00\xff"),
            &make(b"\x00\xff\x00\x00\x00\x00"),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("page 2 (not edited)"), "{e}");
    }
}
