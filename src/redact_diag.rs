//! Pre-redaction diagnosis — **not** a redaction engine and **not** a
//! safety guarantee.
//!
//! `diagnose_redaction` inspects one page's content streams and the
//! resources reachable from them, reporting what a future redaction
//! would have to handle: which characters, images, path paintings and
//! Form XObject invocations overlap the given rectangles, which
//! structures block exact processing, which occurrences cannot be
//! localised, which parts of the document were never examined, and
//! which objects are *shared* so touching them affects other pages or
//! other positions.
//!
//! A clean report means *only* "the scan completed and found no
//! obstacle in the examined scope". It does **not** mean a redaction
//! would succeed, and it never certifies the output is free of the
//! target information.
//!
//! Coordinates are PDF user space, unrotated and un-cropped — the same
//! convention as [`crate::text_extract`] and `inspect`: +x right,
//! +y up, CropBox offsets are not rebased, `/Rotate` is not applied,
//! and there is no DPI involved.

use crate::document::Document;
use crate::error::Error;
use crate::limits::Limits;
use crate::object::{IndirectRef, Object};
use crate::page::{Page, Rect};
use std::collections::{BTreeMap, BTreeSet, HashMap};

// -------------------------------------------------------------------
// Public result types
// -------------------------------------------------------------------

/// One step in a `Do` invocation chain — the resource name used, the
/// resolved object ref, and the op index of the `Do` that produced
/// it. `op_index` disambiguates two calls to the same form (or two
/// names for the same object) at the same nesting level.
///
/// `Ord` is derived so a `form_path` vector can key the per-op state
/// snapshots `remove_text` uses (`BTreeMap<(Vec<FormFrame>, usize), _>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FormFrame {
    /// The `/XObject` resource name used for the `Do`.
    pub name: Vec<u8>,
    /// The form's indirect ref, when resolvable.
    pub xobj: Option<IndirectRef>,
    /// The `Do` op's index in its own stream — the call-site
    /// position that separates two invocations of the same object.
    pub op_index: usize,
}

/// The kind of a diagnosed occurrence.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TargetKind {
    /// A character shown by `Tj`/`TJ`/`'`/`"`.
    Text,
    /// An `/Image` XObject `Do` call.
    Image,
    /// A path painted by a fill/stroke op (`re`, `m`/`l`/`c`, `S`, `f`…).
    Path,
    /// A `/Form` XObject `Do` call (the invocation itself — its inner
    /// occurrences are reported separately with a `form_path` prefix).
    Form,
    /// A shading `sh` or other painted entity we cannot enumerate —
    /// reported as a blocker instead of a target when it blocks.
    Other,
    /// A shading `sh` (redaction): the bounds are what it may paint
    /// (its clip, its `/BBox`).
    Shading,
}

/// Where inside the logical content stream an occurrence was found.
///
/// `op_index` is the index into `Document::page_operations` — a
/// *logical* index across the concatenated `/Contents` array (the
/// engine already treats the array as one stream, §7.4.1). For a
/// Form-nested occurrence `op_index` is the index inside that form's
/// own stream; `form_path` says which form.
#[derive(Debug, Clone)]
pub struct Site {
    /// Indirect refs of the page's `/Contents` stream(s) — every
    /// element when it is an array, since the logical index does not
    /// identify which element an op came from. Empty for a direct
    /// stream (rare) or a non-stream context.
    pub contents: Vec<IndirectRef>,
    /// Index of the operation inside the parsed op list for the
    /// stream named by `form_path.last()` (or the page's logical
    /// content when `form_path` is empty).
    pub op_index: usize,
    /// `Do` invocation chain that led here — outermost first. Empty at
    /// page level. Each [`FormFrame`] carries the call-site `op_index`
    /// so two `Do`s of the same form are distinct sites.
    pub form_path: Vec<FormFrame>,
    /// For a `Text` target: the index of the character code within the
    /// `Tj`/`TJ`/`'`/`"` string operand — `0` for the first code. The
    /// same op index covers every code in a multi-code string; this
    /// is what tells them apart. `None` for non-text targets.
    pub code_index: Option<usize>,
}

/// A diagnosed occurrence with a determined page-space footprint.
#[derive(Debug, Clone)]
pub struct Target {
    /// What kind of paint this is.
    pub kind: TargetKind,
    /// Where in the content it was emitted.
    pub site: Site,
    /// Conservative axis-aligned bounding box in user space
    /// `(llx, lly, urx, ury)`. For images this is the unit square
    /// under the CTM (the *whole* image, not the pixels actually
    /// drawn); for text the glyph outline bbox or the estimated cell;
    /// for paths the path bounds inflated by stroke attributes.
    pub bounds: (f64, f64, f64, f64),
    /// Indices of the input rectangles this bounds intersects
    /// (empty when it does not overlap any).
    pub hits: Vec<usize>,
    /// Kind-specific detail, serialisable for the CLI.
    pub detail: TargetDetail,
}

/// A clip a cut shading is painted under (user space): first `area`
/// (`re W n`; `None` when the clip in force is already the area — a
/// second clip on the same edge would anti-alias it twice), then, with
/// holes, `outer` and the holes even-odd (`re … W* n`) — the area less
/// the holes, painted once.
#[derive(Debug, Clone)]
pub(crate) struct ShadingClip {
    pub(crate) area: Option<(f64, f64, f64, f64)>,
    pub(crate) outer: (f64, f64, f64, f64),
    pub(crate) holes: Vec<(f64, f64, f64, f64)>,
}

/// Kind-specific payload of a [`Target`].
#[derive(Debug, Clone)]
pub enum TargetDetail {
    /// A shown character.
    Text {
        /// The raw character code (0–255 simple, 0–65535 composite).
        code: u32,
        /// Resolved Unicode, or `None` when unresolvable — the code is
        /// never lost even when Unicode is.
        unicode: Option<String>,
        /// `/Resources /Font` key this glyph was shown with.
        font: Vec<u8>,
        /// Rendering mode (0–7; 3 = invisible).
        render_mode: u8,
        /// Glyph origin in user space.
        origin: (f64, f64),
        /// The bounds source.
        bounds_kind: TextBounds,
    },
    /// An `/Image` XObject `Do` call.
    Image {
        /// The indirect ref of the image stream, when resolvable.
        xobj: Option<IndirectRef>,
        /// The resource name used for the call.
        name: Vec<u8>,
        /// `/Width` `/Height` in samples.
        size: (i64, i64),
        /// Attributes that block exact processing (`/Mask`, `/SMask`,
        /// `/ImageMask`, `/OC`, unsupported filter/colour space).
        blockers: Vec<String>,
        /// The CTM at the `Do` call site — recorded by the walker so
        /// callers do not need to re-walk the content stream to
        /// recover it (removes the O(images × ops) rescan).
        ctm: crate::matrix::Matrix,
    },
    /// A painted path.
    Path {
        /// The painting op (`S`, `f`, `B`, …).
        op: &'static str,
        /// Whether the path bounds include the stroke outline
        /// inflation (line width / cap / join / CTM scaling).
        stroked: bool,
    },
    /// A `/Form` XObject `Do` invocation.
    Form {
        /// The form stream's ref when resolvable.
        xobj: Option<IndirectRef>,
        /// Resource name used for the call.
        name: Vec<u8>,
        /// The form's `/BBox` mapped into page space.
        bbox: (f64, f64, f64, f64),
        /// The `/Matrix` concatenated for this call.
        matrix: [f64; 6],
    },
    /// Anything painted we cannot enumerate precisely.
    Other {
        /// Description of what was seen.
        what: String,
    },
}

/// Where a text target's bounds came from — the reported rectangle is
/// never silently a "safe" redaction region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextBounds {
    /// The glyph's *outline* bbox — ink extent only. Stroke-mode text
    /// (render modes 1/2/5/6) may paint outside this, and spacing
    /// areas are not covered.
    Outline,
    /// Estimated character *cell* — origin + advance + font ascent,
    /// used when the glyph has no outline (space, .notdef) or the
    /// outline could not be computed. An estimate, not an ink extent.
    Cell,
}

/// An occurrence that could not be localised to page space.
#[derive(Debug, Clone)]
pub struct Uncertain {
    /// What was seen.
    pub kind: TargetKind,
    /// Where it was emitted.
    pub site: Site,
    /// Why the position is undetermined.
    pub reason: String,
}

/// A structure that *blocks* exact processing — not merely a missing
/// feature but something whose presence means any redaction would
/// operate on unknown semantics.
#[derive(Debug, Clone)]
pub struct Blocker {
    /// Where it was encountered.
    pub site: Option<Site>,
    /// The construct (`/ActualText`, `/OC`, `unsupported XObject`,
    /// `inline image`, `ExtGState`, `pattern`, `shading`,
    /// `singular CTM`, `UserUnit`, `/Annots`, …).
    pub what: String,
    /// Detail.
    pub detail: String,
}

/// A resource used at more than one site — touching it affects every
/// call site, not just the diagnosed one.
#[derive(Debug, Clone)]
pub struct SharedUse {
    /// The shared object.
    pub obj: IndirectRef,
    /// What kind it is (`Image`, `Form`, `Font`, `ExtGState`, …).
    pub kind: String,
    /// The sites that invoked it (`form_path` distinguishes positions).
    pub sites: Vec<Site>,
    /// Page indices (0-based) other than the diagnosed page where the
    /// same object was found — searched up to a bounded page count,
    /// see [`Diagnosis::shared_scope`].
    pub other_pages: Vec<usize>,
}

/// How far the shared-resource scan reached.
#[derive(Debug, Clone)]
pub struct SharedScope {
    /// Pages actually scanned for cross-page sharing (0-based indices).
    pub pages_scanned: usize,
    /// Total page count in the document.
    pub pages_total: usize,
    /// Whether the scan was truncated by `max_diag_share_pages` or
    /// `max_diag_share_refs` — `true` means *unscanned* pages may still
    /// share objects, so "not reported as shared" is not a guarantee.
    pub truncated: bool,
}

/// A page annotation overlapping (or not) the diagnosis rectangles.
#[derive(Debug, Clone)]
pub struct AnnotInfo {
    /// `/Subtype` name (`Link`, `Square`, `Widget`, …).
    pub subtype: String,
    /// `/Rect` in user space, or `None` when missing/malformed.
    pub rect: Option<(f64, f64, f64, f64)>,
    /// Indices of the input rectangles this `/Rect` intersects.
    /// The Rect is the annotation's outer frame, **not** the extent of
    /// all data it carries (appearance, popups, contents, actions) —
    /// overlapping or non-overlapping says nothing about those.
    pub hits: Vec<usize>,
    /// Whether the annotation dict carries extra payloads
    /// (`/Contents`, `/A`, `/AP`, `/AA`, `/Popup`) a redaction must
    /// also reason about.
    pub extra_keys: Vec<String>,
}

/// Why the scan did not complete.
#[derive(Debug, Clone)]
pub struct Incomplete {
    /// What stopped the walk.
    pub reason: String,
    /// The op index range that was *not* examined (from this index
    /// onward), when known.
    pub from_op: Option<usize>,
}

/// The full diagnosis result.
///
/// Nothing here is a boolean "safe to redact": `targets` lists what
/// *would* be affected, `blockers` what makes exact processing
/// impossible, `uncertain` what could not be localised, `incomplete`
/// what was never scanned, `unexamined` whole document areas never
/// evaluated, and `shared` objects that must not be edited because
/// other sites use them; `data` what of the whole document `redact`
/// reads and what it carries unread.
#[non_exhaustive]
#[derive(Debug)]
pub struct Diagnosis {
    /// Validated input rectangles (echoed back).
    pub rects: Vec<Rect>,
    /// Occurrences localised to page space, in content order.
    /// `hits` lists which input rects each overlaps.
    pub targets: Vec<Target>,
    /// Occurrences whose page position could not be determined.
    pub uncertain: Vec<Uncertain>,
    /// Structures that block exact processing, in encounter order.
    pub blockers: Vec<Blocker>,
    /// Objects invoked from more than one site or page.
    pub shared: Vec<SharedUse>,
    /// How far the cross-page sharing scan reached.
    pub shared_scope: SharedScope,
    /// Page annotations with their `/Rect` overlap.
    pub annotations: Vec<AnnotInfo>,
    /// Document areas never evaluated by this page-space scan:
    /// `/Info`, `/XMP`, attachments, form values, structure tree /
    /// alternate text, JavaScript/actions, font-embedded data, and
    /// same-content data on other pages. Each entry is a fixed label
    /// — "not examined" is **not** "absent".
    pub unexamined: Vec<&'static str>,
    /// `Some` when the walk ended before the content stream was fully
    /// scanned — `targets`/`blockers` are then *partial* and must not
    /// be treated as "nothing found".
    pub incomplete: Option<Incomplete>,
    /// The whole document's data by what `redact` does with it:
    /// searched, interpreted, carried uninspected, or not carried
    /// ([`crate::uninspected_data`]). Not complete
    /// (`data.complete == false`) when it could not be computed.
    pub data: crate::redact_inventory::DataInventory,
}

// -------------------------------------------------------------------
// Rect validation
// -------------------------------------------------------------------

/// Validate one user-supplied rectangle: finite, and strictly
/// positive width/height with `urx > llx`, `ury > lly`. Corners are
/// **not** swapped — a reversed rect is a caller bug, not something
/// to silently fix.
/// `pub(crate)` — `remove_text` validates its `--rect` inputs the same way.
pub(crate) fn check_rect(i: usize, llx: f64, lly: f64, urx: f64, ury: f64) -> Result<Rect, Error> {
    for (j, v) in [llx, lly, urx, ury].iter().enumerate() {
        if !v.is_finite() {
            return Err(Error::Structure(format!(
                "rect {i} component {j} is not finite ({v})"
            )));
        }
    }
    let r = Rect { llx, lly, urx, ury };
    if r.width() <= 0.0 || r.height() <= 0.0 {
        return Err(Error::Structure(format!(
            "rect {i} must satisfy llx<urx and lly<ury (got {} {} {} {})",
            llx, lly, urx, ury
        )));
    }
    Ok(r)
}

/// Axis-aligned bbox intersection — the *conservative* overlap test
/// used for every target. Touching edges count as overlapping: a
/// zero-area contact still reports the hit because stroke outlines,
/// clips and estimates mean the real coverage may reach inside.
/// `pub(crate)` — `remove_text` uses the same conservative overlap test.
pub(crate) fn intersects(b: &(f64, f64, f64, f64), r: &Rect) -> bool {
    b.0 <= r.urx && b.2 >= r.llx && b.1 <= r.ury && b.3 >= r.lly
}

// -------------------------------------------------------------------
// Entry point
// -------------------------------------------------------------------

/// Diagnose `page_index` (0-based) of `doc` against `rects` (user
/// space, +x right +y up, unrotated, un-cropped). Never mutates the
/// document or re-saves anything.
///
/// Returns `Err` on invalid input (empty rect list, non-finite or
/// non-positive rects, out-of-range page) and on structural parse
/// failures — a diagnosis that cannot read the content cannot report
/// on it. When the walk is interrupted mid-stream the result carries
/// `incomplete` instead of `Err`, so callers can distinguish
/// "nothing found" from "could not finish".
///
/// The diagnosis carries the document's content — every text target's
/// character code, Unicode text and position: handle it as you handle
/// the document.
pub fn diagnose_redaction(
    doc: &Document,
    page_index: usize,
    rects: &[(f64, f64, f64, f64)],
    limits: &Limits,
) -> Result<Diagnosis, Error> {
    limits.validate()?;
    // One operation (inspection, edit, output rewrite): one decoded-bytes
    // budget, which nested scopes (the rewrite's) never reset.
    let _budget = doc.decoded_budget_scope();
    let _fonts = doc.font_cache_scope();
    // ---- input validation ----------------------------------------
    if rects.is_empty() {
        return Err(Error::Structure("at least one --rect is required".into()));
    }
    if rects.len() as u64 > limits.max_diag_rects {
        return Err(Error::LimitExceeded {
            limit: "max_diag_rects",
            max: limits.max_diag_rects,
        });
    }
    let mut validated = Vec::with_capacity(rects.len());
    for (i, r) in rects.iter().enumerate() {
        validated.push(check_rect(i, r.0, r.1, r.2, r.3)?);
    }
    let page = doc.pages().get(page_index).ok_or_else(|| {
        Error::Structure(format!(
            "page {} does not exist (document has {} pages)",
            page_index + 1,
            doc.page_count()
        ))
    })?;

    let mut diag = Diagnosis {
        rects: validated.clone(),
        targets: Vec::new(),
        uncertain: Vec::new(),
        blockers: Vec::new(),
        shared: Vec::new(),
        shared_scope: SharedScope {
            pages_scanned: 0,
            pages_total: doc.page_count(),
            truncated: false,
        },
        annotations: Vec::new(),
        unexamined: Vec::new(),
        incomplete: None,
        data: Default::default(),
    };

    // ---- page-level blockers -------------------------------------
    if let Some(uu) = page_dict_entry(doc, page, b"UserUnit")? {
        match uu.as_number() {
            Some(v) if (v - 1.0).abs() > f64::EPSILON => diag.blockers.push(Blocker {
                site: None,
                what: "/UserUnit".into(),
                detail: format!("UserUnit {v} — coordinates are not default units"),
            }),
            Some(_) => {}
            None => {
                return Err(Error::Structure("/UserUnit is not a number".into()));
            }
        }
    }
    if let Some(annots) = page_dict_entry(doc, page, b"Annots")? {
        collect_annots(doc, &annots, &validated, &mut diag)?;
    }

    // ---- content walk ---------------------------------------------
    let ops = doc.page_operations(page)?;
    // Snapshots are off for the diagnosis — it reports targets and
    // never rewrites ops, so `show_states` stays empty.
    let mut walker = DiagWalker::new_diag_only(doc, page, limits, &validated);
    match walker.run(&ops) {
        Ok(()) => {}
        Err(e) => {
            // Convert a mid-stream failure into `incomplete` so the
            // caller sees the partial result *and* knows it is partial —
            // never "nothing found". Hard structural failures (page
            // parse itself) still return Err via `?` above.
            diag.incomplete = Some(Incomplete {
                reason: format!("{e}"),
                from_op: Some(walker.op_index),
            });
        }
    }
    diag.targets = walker.targets;
    diag.uncertain = walker.uncertain;
    diag.blockers.extend(walker.blockers);
    let site_map = walker.site_map;

    // ---- shared-resource analysis --------------------------------
    // Any object invoked from >=2 distinct sites on this page, or from
    // this page plus another, is "shared": editing it affects every
    // call site. The cross-page scan is bounded by limits — a
    // truncated scan is *not* a "not shared" guarantee.
    collect_shared(doc, page_index, &site_map, limits, &mut diag)?;

    // ---- the document's data ---------------------------------------
    // Not computed (a limit, an unreadable object): left incomplete.
    if let Ok(d) = crate::redact_inventory::uninspected_data(doc, limits) {
        diag.data = d;
    }

    // ---- unexamined areas ----------------------------------------
    diag.unexamined = vec![
        "/Info and /XMP metadata",
        "embedded files and attachments",
        "form field values",
        "structure tree and alternate text (/Alt, /ActualText outside walked streams)",
        "JavaScript and action dictionaries",
        "font-embedded data (ToUnicode, metadata in font streams)",
        "identical content duplicated on other pages or under other objects",
        "annotation appearances, popups and action payloads",
        "named destinations and link target text outside this page",
    ];
    Ok(diag)
}

// -------------------------------------------------------------------
// Page annotations
// -------------------------------------------------------------------

/// Collect `/Annots` entries with their subtype, Rect and rect hits.
/// A dangling or non-dict annot is a *blocker* — the diagnosis still
/// reports it, but nothing about that annotation is "understood".
fn collect_annots(
    doc: &Document,
    annots_obj: &Object,
    rects: &[Rect],
    diag: &mut Diagnosis,
) -> Result<(), Error> {
    let items = match annots_obj {
        Object::Array(a) => a.clone(),
        other => {
            return Err(Error::Structure(format!(
                "page /Annots is not an array ({other:?})"
            )))
        }
    };
    for (i, entry) in items.iter().enumerate() {
        let site = Site {
            contents: Vec::new(),
            op_index: usize::MAX,
            form_path: Vec::new(),
            code_index: None,
        };
        let aobj = match entry {
            Object::Ref(r) => match doc.resolve(*r) {
                Ok(o) => o,
                Err(e) => {
                    diag.blockers.push(Blocker {
                        site: Some(site.clone()),
                        what: "annotation".into(),
                        detail: format!("annot {i} ({r}) does not resolve: {e}"),
                    });
                    continue;
                }
            },
            o => o.clone(),
        };
        let adict = match aobj.as_dict() {
            Some(d) => d,
            None => {
                diag.blockers.push(Blocker {
                    site: Some(site.clone()),
                    what: "annotation".into(),
                    detail: format!("annot {i} is not a dictionary"),
                });
                continue;
            }
        };
        let subtype = adict
            .get(b"Subtype".as_slice())
            .and_then(|o| o.as_name())
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .unwrap_or_else(|| "unknown".into());
        let rect = adict
            .get(b"Rect".as_slice())
            .and_then(crate::page::Rect::from_object)
            .map(|r| (r.llx, r.lly, r.urx, r.ury));
        let hits = rect.map(|b| hits_for(&b, rects)).unwrap_or_default();
        let extra_keys: Vec<String> = [
            b"Contents".as_slice(),
            b"A".as_slice(),
            b"AP".as_slice(),
            b"AA".as_slice(),
            b"Popup".as_slice(),
            b"Dest".as_slice(),
        ]
        .iter()
        .filter(|k| adict.contains_key(**k))
        .map(|k| format!("/{}", String::from_utf8_lossy(k)))
        .collect();
        diag.annotations.push(AnnotInfo {
            subtype,
            rect,
            hits,
            extra_keys,
        });
    }
    Ok(())
}

/// Collect the indirect refs behind a page's `/Contents` — a single
/// stream → one ref; an array → every ref element (non-ref elements
/// are skipped, they carry no identity). Used by `Site::contents`.
/// `pub(crate)` — `remove_text` needs the same `/Contents` element list.
pub(crate) fn contents_refs(page: &Page) -> Vec<IndirectRef> {
    let mut out = Vec::new();
    match page.contents() {
        Some(Object::Ref(r)) => out.push(*r),
        Some(Object::Array(a)) => {
            for e in a {
                if let Object::Ref(r) = e {
                    out.push(*r);
                }
            }
        }
        _ => {}
    }
    out
}

/// `page_dict_entry` variant kept local to avoid a circular import —
/// resolve one key through the page dict the way `render.rs` does.
/// `pub(crate)` — `remove_text` checks the same page-level keys (/Annots).
pub(crate) fn page_dict_entry(
    doc: &Document,
    page: &Page,
    key: &[u8],
) -> Result<Option<Object>, Error> {
    let r = match page.object_ref() {
        Some(r) => r,
        None => return Ok(None),
    };
    let obj = doc.resolve(r)?;
    let dict = obj
        .as_dict()
        .ok_or_else(|| Error::Structure("page object is not a dictionary".into()))?;
    match dict.get(key) {
        None => Ok(None),
        Some(o) => Ok(Some(doc.deref(o)?)),
    }
}

// -------------------------------------------------------------------
// Sharing analysis
// -------------------------------------------------------------------

/// Merge `site_map` (object ref → `(kind, sites)` on this page) with a
/// bounded cross-page `/Resources` scan: a ref used here *and* on
/// another page, or twice here, is `shared`. The scan reads resource
/// dictionaries only — it does not parse other pages' content, so a
/// `Do`-level use elsewhere is not detected; that limit is part of
/// [`SharedScope`].
fn collect_shared(
    doc: &Document,
    page_index: usize,
    site_map: &BTreeMap<(u32, u16), (String, Vec<Site>)>,
    limits: &Limits,
    diag: &mut Diagnosis,
) -> Result<(), Error> {
    let want: BTreeSet<(u32, u16)> = site_map.keys().copied().collect();
    if want.is_empty() {
        diag.shared_scope.pages_scanned = 1;
        return Ok(());
    }

    // Scan other pages' /Resources for the same refs — cheap (dict
    // lookups only, no content parsing) and bounded.
    let mut pages_scanned = 0usize;
    let mut refs_seen = 0u64;
    let mut truncated = false;
    let mut other_hits: HashMap<(u32, u16), Vec<usize>> = HashMap::new();
    'pages: for (pi, p) in doc.pages().iter().enumerate() {
        if pi == page_index {
            continue;
        }
        if pages_scanned as u64 >= limits.max_diag_share_pages {
            truncated = true;
            break;
        }
        pages_scanned += 1;
        let Some(res_obj) = p.resources() else {
            continue;
        };
        let Ok(res) = doc.deref(res_obj) else {
            continue;
        };
        let Some(resd) = res.as_dict() else {
            continue;
        };
        for cat in [
            b"Font".as_slice(),
            b"XObject".as_slice(),
            b"ExtGState".as_slice(),
            b"ColorSpace".as_slice(),
            b"Pattern".as_slice(),
            b"Shading".as_slice(),
            b"Properties".as_slice(),
        ] {
            let Some(sub) = resd.get(cat) else { continue };
            let Ok(sub) = doc.deref(sub) else { continue };
            let Some(subd) = sub.as_dict() else {
                continue;
            };
            for v in subd.values() {
                refs_seen += 1;
                if refs_seen > limits.max_diag_share_refs {
                    truncated = true;
                    break 'pages;
                }
                if let Object::Ref(r) = v {
                    let key = (r.number, r.generation);
                    if want.contains(&key) {
                        other_hits.entry(key).or_default().push(pi);
                    }
                }
            }
        }
    }

    // Emit SharedUse for anything invoked ≥2 sites *or* listed in
    // another page's resources. A single-site, single-page use is not
    // shared. `other_pages` is a page index list, sorted and deduped.
    for (key, (kind, sites)) in site_map.iter() {
        let mut other_pages = other_hits.remove(key).unwrap_or_default();
        other_pages.sort_unstable();
        other_pages.dedup();
        if sites.len() >= 2 || !other_pages.is_empty() {
            diag.shared.push(SharedUse {
                obj: IndirectRef::new(key.0, key.1),
                kind: kind.clone(),
                sites: sites.clone(),
                other_pages,
            });
        }
    }
    diag.shared_scope.pages_scanned = pages_scanned + 1; // + this page
    diag.shared_scope.truncated = truncated;
    Ok(())
}

// -------------------------------------------------------------------
// Content walker
// -------------------------------------------------------------------

/// Stroke-related graphics state — `w`/`J`/`j`/`M`/`d` influence how
/// far a path's stroke extends past its construction points. These
/// are part of the graphics state (§8.4.3 Table 52) so `q`/`Q` must
/// save and restore them — an inner `w` must never inflate the outer
/// stroke's bounds.
#[derive(Clone)]
struct StrokeState {
    /// `w` — line width in user space (pre-CTM).
    width: f64,
    /// `J` — line cap (0 butt, 1 round, 2 square). Round/square extend
    /// the stroke by `w/2` beyond path endpoints.
    cap: i64,
    /// `j` — line join (0 miter, 1 round, 2 bevel). Miter extends by
    /// up to `M × w/2`.
    join: i64,
    /// `M` — miter limit, applied to the join extension.
    miter_limit: f64,
    /// `d` — the dash array and phase, `None` for a solid line (an
    /// empty array).
    dash: Option<(Vec<f64>, f64)>,
    /// Stroking paints opaquely in the Normal blend mode (`/CA` 1,
    /// `/BM` Normal or Compatible): painting a spot twice shows the
    /// same as once.
    opaque: (bool, bool),
    /// `/SA` — automatic stroke adjustment (§10.7.5) is on.
    adjust: bool,
    /// Filling is opaque (`/ca` 1): with `/BM` Normal, painting a spot
    /// twice shows the same as once.
    fill_opaque: bool,
}

/// The *whole* graphics state a diagnosis tracks — saved and restored
/// together by `q`/`Q` (§8.4.3). `text_tm`/`text_tlm`/`in_text` are
/// **not** part of the graphics state (they live inside `BT`/`ET`)
/// and are kept on `DiagWalker` directly.
#[derive(Clone)]
pub(crate) struct DiagGs {
    /// `pub(crate)` — `remove_text` needs the text state for advance math.
    pub(crate) ctm: crate::matrix::Matrix,
    /// Active clip in user space, when known — path/image/text
    /// bounds are intersected with it for the overlap test but the
    /// reported bounds stay the *whole* object (a conservative
    /// candidate, never a "safe outside" verdict).
    clip: Option<(f64, f64, f64, f64)>,
    /// `true` while every clip so far is an axis-aligned rectangle in
    /// page space, so `clip` is the clip region itself, not just its
    /// bounds.
    clip_exact: bool,
    /// Holes in the clip (page space): an even-odd clip of an outer
    /// rectangle and disjoint rectangles inside it (`clip_exact`), the
    /// region being `clip` less these.
    clip_holes: Vec<(f64, f64, f64, f64)>,
    /// Stroke state — saved/restored by `q`/`Q`.
    stroke: StrokeState,
    /// Text state — `Tc`/`Tw`/`Tz`/`TL`/`Ts`/`Tr`/`Tf`/`Tmode` are
    /// graphics-state parameters (Table 52); `Tm`/`Tlm` are not.
    /// `pub(crate)` — `remove_text` reads it for advance math.
    pub(crate) text: TextState,
    /// Redaction: the tiling pattern the fill / stroke paints with
    /// (its resource name), if any.
    tiling: [Option<Vec<u8>>; 2],
    /// Redaction: the shading pattern the fill / stroke paints with, as
    /// resolved where selected — checked again in each form it is
    /// inherited into (readers place it in either stream's space).
    shading_pat: [Option<Object>; 2],
}

impl DiagGs {
    /// The initial graphics state (§8.4.1) under `ctm`.
    fn initial(ctm: crate::matrix::Matrix) -> DiagGs {
        DiagGs {
            ctm,
            clip: None,
            clip_exact: true,
            clip_holes: Vec::new(),
            stroke: StrokeState {
                width: 1.0,
                cap: 0,
                join: 0,
                miter_limit: 10.0,
                dash: None,
                opaque: (true, true),
                adjust: false,
                fill_opaque: true,
            },
            text: TextState {
                h_scale: 1.0,
                ..Default::default()
            },
            tiling: [None, None],
            shading_pat: [None, None],
        }
    }
}

/// What a probe of content drawn elsewhere found (`probe_form`).
#[derive(Debug, PartialEq)]
pub(crate) enum Probe {
    /// Nothing in it meets a rect.
    Clear,
    /// Something in it meets a rect.
    Meets,
    /// Something in it cannot be bounded (why).
    Unbounded(String),
}

/// `pub(crate)` — `remove_text` walks the same content with the
/// same state tracking to find which codes land inside the rect. The
/// walker is *not* a public API; callers go through
/// [`diagnose_redaction`] or [`crate::remove_text::remove_text`].
pub(crate) struct DiagWalker<'a> {
    doc: &'a Document,
    limits: &'a Limits,
    rects: &'a [Rect],
    /// `/Contents` element refs for `Site::contents` — resolved once
    /// at construction (refs only, no stream decode).
    contents_refs: Vec<IndirectRef>,
    /// `pub(crate)` — `remove_text` reads the text state for advance math.
    pub(crate) gs: DiagGs,
    gs_stack: Vec<DiagGs>,
    resources: Object,
    /// Current `Do` nesting for site reporting — each frame carries
    /// the call-site `op_index` so two invocations of the same form
    /// produce distinct `Site`s.
    form_path: Vec<FormFrame>,
    xobject_depth: u32,
    xobject_invocations: u64,
    /// XObjects read once each for the walk; one read again is charged
    /// (`render::ObjectCache`).
    xobjects: crate::render::ObjectCache,
    xobject_stack: Vec<IndirectRef>,
    op_index: usize,
    /// Path being built — bounds accumulation in user space plus
    /// whether a current point exists (for `l`/`c`/`v`/`y` validity).
    path_bounds: Option<(f64, f64, f64, f64)>,
    path_has_point: bool,
    /// A clip pending (installed by the next painting op), and whether
    /// it is even-odd.
    pending_clip: Option<bool>,
    /// The path's subpaths when each is a rectangle under an
    /// axis-aligned CTM (page space), in order; `None` otherwise.
    path_rects: Option<Vec<(f64, f64, f64, f64)>>,
    /// The path being built is one `re` under an axis-aligned CTM.
    path_single_rect: bool,
    /// Targets that meet a rect only through the *bounds* of a clip
    /// that is not a rectangle: whether they show inside the rect is
    /// not decided. `redact` refuses them.
    pub(crate) clip_undecided_hits: u64,
    /// Position of the next shown character inside the current
    /// `Tj`/`TJ` string — reset per string operand so `Site::code_index`
    /// distinguishes 'A' from 'B' from 'C' in one `Tj`.
    code_index: usize,
    /// `text_tm`/`text_tlm`/`in_text` live inside `BT`/`ET` — not part
    /// of the graphics state, so not in `DiagGs`.
    text_tm: crate::matrix::Matrix,
    text_tlm: crate::matrix::Matrix,
    in_text: bool,
    /// `true` while a construct that could have changed the graphics
    /// state is unhandled — subsequent targets are reported as
    /// `uncertain` until `Q` or a form's end restores known state.
    /// `gs`/`sh`/`Pattern` colours and `Unknown` ops set this.
    uncertain_state: bool,
    /// Inside a soft mask's group (`soft_mask_blocker`), and whether
    /// it painted a shading or with a pattern: data a clip of the
    /// group may hide anywhere, so the mask is refused.
    in_mask: u32,
    mask_unbounded: bool,
    /// Probing an annotation's appearance (`form_meets_rects`): a glyph
    /// of a font without its program is bounded by a generous box around
    /// where it stands instead of being uncertain.
    probing_appearance: u32,
    /// The default space of the content stream being walked, in page
    /// space: a pattern's space is it under the pattern's `/Matrix`
    /// (§8.7.3.1) — the page's own, or a form's at its `Do`.
    pattern_base: crate::matrix::Matrix,
    /// `pub(crate)` — `remove_text` reads the per-code targets.
    pub(crate) targets: Vec<Target>,
    /// `pub(crate)` — `remove_text` refuses on any uncertain entry.
    pub(crate) uncertain: Vec<Uncertain>,
    /// `pub(crate)` — `remove_text` refuses on any blocker.
    pub(crate) blockers: Vec<Blocker>,
    /// `pub(crate)` — the text state *at each show op*
    /// (`Tj`/`TJ`/`'`/`"`), keyed by `(form_path, op_index)`. The
    /// `form_path` is the `Do` invocation chain — `[]` at page level,
    /// `[frame]` inside a form the page called directly — so a form's
    /// inner `op_index` never collides with a page-level one or with
    /// another invocation of the same form. Recorded at the exact
    /// point `show_text` reads it — after `"`'s `Tw`/`Tc` update,
    /// after `'`/`"`'s line move — so the rewrite uses the same state
    /// the diagnosis (and renderer) saw, not the state at end of
    /// stream.
    pub(crate) show_states: BTreeMap<(Vec<FormFrame>, usize), ShowTextState>,
    /// The stroke state and CTM at each painted path target, keyed
    /// like `show_states` — what `redact` needs to cut a path.
    pub(crate) path_states: BTreeMap<(Vec<FormFrame>, usize), crate::redact_geom::PathPaintState>,
    /// Shadings (`sh`, page content) crossing a rect that are cut: per
    /// op index, the clips (user space) it is painted under instead.
    pub(crate) shading_cuts: BTreeMap<usize, Vec<ShadingClip>>,
    /// The page's visible box (MediaBox ∩ CropBox): what an unclipped
    /// `sh` paints.
    page_box: (f64, f64, f64, f64),
    /// Whether `capture_show_state` records — `false` for
    /// `diagnose_redaction` (the diagnosis reports targets and never
    /// rewrites ops, so it doesn't pay the map's memory).
    record_show_states: bool,
    /// The walk serves `redact`, which only removes or cuts content:
    /// a form's `/Group` (transparency group) composites the rest the
    /// same way, so it is not a blocker; an inline image is a blocker
    /// only when it meets a rect (one elsewhere is kept as it is).
    pub(crate) redaction_mode: bool,
    /// Redaction: tiling patterns that painted a path removed whole
    /// (page content).
    pub(crate) tiling_removed: Vec<Vec<u8>>,
    /// Redaction: tiling patterns something kept may paint with.
    pub(crate) tiling_kept: std::collections::BTreeSet<Vec<u8>>,
    /// Redaction: Type 3 glyph bounds by (font, code), evaluated once.
    type3_cache: std::collections::HashMap<Type3Key, Type3Bounds>,
    /// object ref → (kind, sites) for sharing analysis.
    site_map: BTreeMap<(u32, u16), (String, Vec<Site>)>,
    /// Counting budget for reported items.
    reported: u64,
    /// Character codes processed — bounded by `max_text_codes`, the
    /// same limit `render`/`extract` honour.
    text_codes: u64,
    /// Cumulative ops `run()` has dispatched across the page *and*
    /// every `Do`'d form invocation — bounded by `max_diag_exec_ops`.
    /// Distinct from `max_operations` (per-stream *parse*): the same
    /// form invoked N times costs N× its op count here.
    exec_ops: u64,
}

/// The text state one page-level show op ran under — a snapshot of
/// `gs.text` (plus the resolved `Font`) taken at the point
/// `show_text` consumed it. `pub(crate)` — `remove_text` uses it for the
/// advance math and code decoding so selection and rewrite see the
/// *same* state.
#[derive(Clone)]
pub(crate) struct ShowTextState {
    /// Resolved font behind the `Tf` in effect (`None` → the op would
    /// have failed as "Tj before Tf" — unreachable for a completed
    /// show, kept for type simplicity).
    pub(crate) font: Option<crate::font::Font>,
    /// Font size (`Tfs`).
    pub(crate) font_size: f64,
    /// Horizontal scaling as a fraction (`Tz` ÷ 100).
    pub(crate) h_scale: f64,
    /// Character spacing (`Tc`).
    pub(crate) char_spacing: f64,
    /// Word spacing (`Tw`) — includes `"`'s update when applicable.
    pub(crate) word_spacing: f64,
}

impl ShowTextState {
    /// Snapshot the text state `show_text` is about to run under —
    /// called *inside* `exec` for each page-level show op, after any
    /// state updates the op itself performs (so `"` records its new
    /// `Tw`/`Tc`).
    fn capture(gs_text: &TextState) -> Self {
        ShowTextState {
            font: gs_text.font.clone(),
            font_size: gs_text.font_size,
            h_scale: gs_text.h_scale,
            char_spacing: gs_text.char_spacing,
            word_spacing: gs_text.word_spacing,
        }
    }
}

/// Text state we must track to position glyphs (subset of the
/// renderer's). `pub(crate)` — `remove_text` reads `font`/`font_size`/`h_scale`
/// for the advance math.
#[derive(Default, Clone)]
pub(crate) struct TextState {
    pub(crate) char_spacing: f64,
    pub(crate) word_spacing: f64,
    pub(crate) h_scale: f64,
    pub(crate) font_size: f64,
    pub(crate) render_mode: i64,
    pub(crate) rise: f64,
    pub(crate) leading: f64,
    pub(crate) font: Option<crate::font::Font>,
    pub(crate) font_name: Vec<u8>,
}

impl<'a> DiagWalker<'a> {
    /// `pub(crate)` — `remove_text` reuses the walk to enumerate text positions.
    pub(crate) fn new(
        doc: &'a Document,
        page: &'a Page,
        limits: &'a Limits,
        rects: &'a [Rect],
    ) -> Self {
        Self::build(doc, page, limits, rects, true)
    }

    /// Variant for `diagnose_redaction`: snapshots are off — the
    /// diagnosis reports targets directly and never rewrites ops, so
    /// it doesn't pay the `show_states` memory.
    pub(crate) fn new_diag_only(
        doc: &'a Document,
        page: &'a Page,
        limits: &'a Limits,
        rects: &'a [Rect],
    ) -> Self {
        Self::build(doc, page, limits, rects, false)
    }

    fn build(
        doc: &'a Document,
        page: &'a Page,
        limits: &'a Limits,
        rects: &'a [Rect],
        record_show_states: bool,
    ) -> Self {
        let resources = page
            .resources()
            .cloned()
            .unwrap_or(Object::Dict(Default::default()));
        DiagWalker {
            doc,
            limits,
            rects,
            contents_refs: contents_refs(page),
            gs: DiagGs::initial(crate::matrix::Matrix::IDENTITY),
            gs_stack: Vec::new(),
            resources,
            form_path: Vec::new(),
            xobject_depth: 0,
            xobject_invocations: 0,
            xobjects: Default::default(),
            xobject_stack: Vec::new(),
            op_index: 0,
            path_bounds: None,
            path_has_point: false,
            pending_clip: None,
            path_single_rect: false,
            path_rects: Some(Vec::new()),
            clip_undecided_hits: 0,
            code_index: 0,
            text_tm: crate::matrix::Matrix::IDENTITY,
            text_tlm: crate::matrix::Matrix::IDENTITY,
            in_text: false,
            uncertain_state: false,
            in_mask: 0,
            mask_unbounded: false,
            probing_appearance: 0,
            pattern_base: crate::matrix::Matrix::IDENTITY,
            targets: Vec::new(),
            uncertain: Vec::new(),
            blockers: Vec::new(),
            show_states: BTreeMap::new(),
            path_states: BTreeMap::new(),
            shading_cuts: BTreeMap::new(),
            page_box: {
                let (m, c) = (page.media_box(), page.crop_box());
                (
                    m.llx.min(m.urx).max(c.llx.min(c.urx)),
                    m.lly.min(m.ury).max(c.lly.min(c.ury)),
                    m.llx.max(m.urx).min(c.llx.max(c.urx)),
                    m.lly.max(m.ury).min(c.lly.max(c.ury)),
                )
            },
            record_show_states,
            redaction_mode: false,
            type3_cache: std::collections::HashMap::new(),
            tiling_removed: Vec::new(),
            tiling_kept: std::collections::BTreeSet::new(),
            site_map: BTreeMap::new(),
            reported: 0,
            text_codes: 0,
            exec_ops: 0,
        }
    }

    fn site(&self) -> Site {
        Site {
            contents: self.contents_refs.clone(),
            op_index: self.op_index,
            form_path: self.form_path.clone(),
            code_index: None,
        }
    }

    /// The site a *text* occurrence reports — `code_index` is filled
    /// by the caller since it changes per code inside one `Tj`.
    fn text_site(&self, code_index: usize) -> Site {
        let mut s = self.site();
        s.code_index = Some(code_index);
        s
    }

    /// `max_diag_items` bounds the *total* reported items — targets,
    /// uncertain, and blockers all count against it. Every push to
    /// `targets`/`uncertain`/`blockers` inside the walk goes through
    /// `bump_reported` so an adversarial stream cannot grow the report
    /// without bound (e.g. thousands of `gs` blockers).
    /// Redaction mode: apply the ExtGState `name` (§8.4.5) to the
    /// state the walk tracks, or say why it cannot be. The stroke
    /// parameters are applied; parameters that only change colour or
    /// compositing (blend mode, alpha, overprint, transfer, halftone,
    /// rendering intent, flatness, smoothness …) do not move what is
    /// painted where, and redaction only removes or cuts by geometry,
    /// so they are passed through. A soft mask other than `/None` (its
    /// group's content shapes what shows) and `/Font` are not handled;
    /// stroke adjustment is tracked (see `paint_path_target`).
    fn apply_ext_gstate(&mut self, name: &[u8]) -> Result<Option<&'static str>, Error> {
        let Some(gs) = self
            .doc
            .resolve_resource(&self.resources, "ExtGState", name)?
        else {
            return Ok(Some("not defined in the current resources"));
        };
        let Some(d) = gs.as_dict() else {
            return Ok(Some("not a dictionary"));
        };
        let mut st = self.gs.stroke.clone();
        let mut mask = None;
        for (k, v) in d {
            let v = self.doc.deref(v)?;
            match k.as_slice() {
                b"LW" => match v.as_number() {
                    Some(w) if w.is_finite() => st.width = w,
                    _ => return Ok(Some("/LW is not a finite number")),
                },
                b"LC" => match v.as_i64() {
                    Some(c @ 0..=2) => st.cap = c,
                    _ => return Ok(Some("/LC is not 0, 1 or 2")),
                },
                b"LJ" => match v.as_i64() {
                    Some(j @ 0..=2) => st.join = j,
                    _ => return Ok(Some("/LJ is not 0, 1 or 2")),
                },
                b"ML" => match v.as_number() {
                    Some(m) if m.is_finite() => st.miter_limit = m,
                    _ => return Ok(Some("/ML is not a finite number")),
                },
                b"D" => {
                    let parts = v.as_array().filter(|a| a.len() == 2);
                    let Some(parts) = parts else {
                        return Ok(Some("/D is not [array phase]"));
                    };
                    let arr = self.doc.deref(&parts[0])?;
                    let phase = self.doc.deref(&parts[1])?.as_number();
                    let nums: Option<Vec<f64>> = arr
                        .as_array()
                        .map(|a| a.iter().map(|x| x.as_number()).collect())
                        .unwrap_or(None);
                    match (nums, phase) {
                        (Some(n), Some(p)) => {
                            st.dash = (!n.is_empty()).then_some((n, p));
                        }
                        _ => return Ok(Some("/D is not [array phase]")),
                    }
                }
                b"CA" => st.opaque.0 = v.as_number() == Some(1.0),
                b"ca" => st.fill_opaque = v.as_number() == Some(1.0),
                b"BM" => {
                    let first = match &v {
                        Object::Array(a) => a.first().and_then(|x| x.as_name()),
                        o => o.as_name(),
                    };
                    st.opaque.1 = matches!(first, Some(b"Normal" | b"Compatible"));
                }
                b"SMask" => {
                    if v.as_name() != Some(b"None".as_slice()) {
                        mask = Some(v);
                    }
                }
                b"Font" => return Ok(Some("/Font is not handled")),
                // Stroke adjustment moves stroke edges to device pixels
                // (§10.7.5) by an amount no user-space bound covers; it
                // is tracked, and what it may move near a rect refused
                // where it is painted (strokes; fills that are cut).
                b"SA" => match v {
                    Object::Bool(b) => st.adjust = b,
                    _ => return Ok(Some("/SA is not a boolean")),
                },
                // Colour and compositing only (and keys readers ignore).
                _ => {}
            }
        }
        if let Some(m) = mask {
            if let Some(why) = self.soft_mask_blocker(&m)? {
                return Ok(Some(why));
            }
        }
        self.gs.stroke = st;
        Ok(None)
    }

    /// Redaction: why the soft mask `m` of an ExtGState cannot be kept
    /// as it is, or `None`. Its group is content (§11.6.5.2), drawn into
    /// the mask under the CTM in effect at `gs`: walked here as a form
    /// from the initial graphics state, it may draw nothing that meets
    /// a rect — the group's own `/BBox` included, and whatever its clip
    /// or `/BBox` hides (a clip hides ink, not data) — and nothing in it
    /// may be uncertain or blocked. The mask is then kept whole, never
    /// edited: what the walk found is dropped, its sites kept (an object
    /// the mask draws is used elsewhere than the page's content). A
    /// shading or a pattern colour in the group refuses it too: their
    /// data reach past what they are seen to paint.
    fn soft_mask_blocker(&mut self, m: &Object) -> Result<Option<&'static str>, Error> {
        let Some(md) = m.as_dict() else {
            return Ok(Some("a soft mask that is not a dictionary"));
        };
        if !matches!(
            md.get(b"S".as_slice()).and_then(|o| o.as_name()),
            Some(b"Luminosity" | b"Alpha")
        ) {
            return Ok(Some(
                "a soft mask whose /S is neither /Luminosity nor /Alpha",
            ));
        }
        let Some(g) = md.get(b"G".as_slice()) else {
            return Ok(Some("a soft mask without a group (/G)"));
        };
        let g_ref = g.as_ref();
        let group = self.doc.deref(g)?;
        let Some((gd, raw)) = group.as_stream() else {
            return Ok(Some("a soft mask whose group is not a stream"));
        };
        if gd.get(b"Subtype".as_slice()).and_then(|o| o.as_name()) != Some(b"Form") {
            return Ok(Some("a soft mask whose group is not a form XObject"));
        }
        let (gd, raw) = (gd.clone(), raw.to_vec());
        let meets = self.probe_form(&gd, &raw, b"SMask", g_ref, self.gs.ctm, true)? != Probe::Clear;
        Ok(meets.then_some(
            "a soft mask whose group draws inside a rect, or draws what cannot be bounded",
        ))
    }

    /// Redaction: whether anything the form `gd` draws, run under `ctm`
    /// from the initial graphics state, meets a rect — its `/BBox`
    /// included, and what its `/BBox` or a clip hides — or is uncertain
    /// or blocked. What the walk finds is dropped, its sites kept.
    /// `strict` (a soft mask's group): a shading or a pattern colour in it
    /// counts as meeting too.
    fn probe_form(
        &mut self,
        gd: &Dict,
        raw: &[u8],
        name: &[u8],
        g_ref: Option<IndirectRef>,
        ctm: crate::matrix::Matrix,
        strict: bool,
    ) -> Result<Probe, Error> {
        let marks = (
            self.targets.len(),
            self.uncertain.len(),
            self.blockers.len(),
        );
        let fresh = DiagGs::initial(ctm);
        let saved_gs = std::mem::replace(&mut self.gs, fresh);
        let saved_text = (self.text_tm, self.text_tlm, self.in_text, self.code_index);
        let saved_path = (
            self.path_bounds.take(),
            self.path_has_point,
            self.pending_clip.take(),
            self.path_rects.take(),
            self.path_single_rect,
        );
        let saved_uncertain = std::mem::replace(&mut self.uncertain_state, false);
        let saved_op = self.op_index;
        let saved_unbounded = std::mem::replace(&mut self.mask_unbounded, false);
        if strict {
            self.in_mask += 1;
        }
        self.in_text = false;
        self.path_has_point = false;
        self.path_rects = Some(Vec::new());
        self.path_single_rect = false;
        let r = self.do_form(gd, raw, name, g_ref);
        self.gs = saved_gs;
        (self.text_tm, self.text_tlm, self.in_text, self.code_index) = saved_text;
        (
            self.path_bounds,
            self.path_has_point,
            self.pending_clip,
            self.path_rects,
            self.path_single_rect,
        ) = saved_path;
        self.uncertain_state = saved_uncertain;
        self.op_index = saved_op;
        if strict {
            self.in_mask -= 1;
        }
        let unbounded = std::mem::replace(&mut self.mask_unbounded, saved_unbounded);
        r?;
        let found = if unbounded || self.targets[marks.0..].iter().any(|t| !t.hits.is_empty()) {
            Probe::Meets
        } else if let Some(b) = self.blockers.get(marks.2) {
            Probe::Unbounded(format!("{}: {}", b.what, b.detail))
        } else if let Some(u) = self.uncertain.get(marks.1) {
            Probe::Unbounded(u.reason.clone())
        } else {
            Probe::Clear
        };
        self.targets.truncate(marks.0);
        self.uncertain.truncate(marks.1);
        self.blockers.truncate(marks.2);
        Ok(found)
    }

    /// Redaction: whether what the form XObject `form` draws as placed
    /// by `ctm` (an annotation's appearance fitted to its `/Rect`) meets
    /// a rect — anything in it, what its `/BBox` or a clip hides included
    /// — or cannot be bounded. A glyph of a font without its program is
    /// bounded by its em square grown by an em on every side (a reader
    /// draws and extracts it there with a substitute).
    pub(crate) fn form_meets_rects(
        &mut self,
        form: &Object,
        ctm: crate::matrix::Matrix,
    ) -> Result<Probe, Error> {
        let f_ref = form.as_ref();
        let f = self.doc.deref(form)?;
        let Some((fd, raw)) = f.as_stream() else {
            return Ok(Probe::Unbounded(
                "an appearance that is not a stream".into(),
            ));
        };
        if fd
            .get(b"Subtype".as_slice())
            .and_then(|o| o.as_name())
            .is_some_and(|s| s != b"Form")
        {
            return Ok(Probe::Unbounded("an appearance that is not a form".into()));
        }
        let mut fd = fd.clone();
        // As readers take them: indirect /BBox and /Matrix resolved.
        for k in [b"BBox".as_slice(), b"Matrix"] {
            if let Some(v) = fd.get(k).cloned() {
                fd.insert(k.to_vec(), self.doc.deref(&v)?);
            }
        }
        let raw = raw.to_vec();
        self.probing_appearance += 1;
        let r = self.probe_form(&fd, &raw, b"AP", f_ref, ctm, false);
        self.probing_appearance -= 1;
        r
    }

    /// The tiling patterns in force count as used by what is kept.
    fn tiling_kept_now(&mut self) {
        for t in self.gs.tiling.iter().flatten() {
            self.tiling_kept.insert(t.clone());
        }
    }

    /// What `sh` with shading `name` may paint, in page space: the
    /// clip's bounds, narrowed by the shading's `/BBox` under the CTM;
    /// `None` when neither bounds it.
    fn shading_extent(&self, name: &[u8]) -> Result<Option<(f64, f64, f64, f64)>, Error> {
        let mut b = self.gs.clip;
        let sh = self
            .doc
            .resolve_resource(&self.resources, "Shading", name)?;
        let dict = match &sh {
            Some(Object::Dict(d)) => Some(d),
            Some(Object::Stream { dict, .. }) => Some(dict),
            _ => None,
        };
        if let Some(bb) = dict
            .and_then(|d| d.get(b"BBox".as_slice()))
            .and_then(|o| self.doc.deref(o).ok())
            .and_then(|o| crate::page::Rect::from_object(&o))
        {
            let m = self.gs.ctm;
            let pts = [
                m.transform(bb.llx, bb.lly),
                m.transform(bb.urx, bb.lly),
                m.transform(bb.llx, bb.ury),
                m.transform(bb.urx, bb.ury),
            ];
            let t = (
                pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
                pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
                pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
                pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
            );
            b = Some(match b {
                Some(c) => (c.0.max(t.0), c.1.max(t.1), c.2.min(t.2), c.3.min(t.3)),
                None => t,
            });
        }
        Ok(b.filter(|b| [b.0, b.1, b.2, b.3].iter().all(|v| v.is_finite())))
    }

    /// Whether shading `name` is axial: its data is its axis and function,
    /// colours along a band across the page — kept whole whatever a rect
    /// would show of it, as when it is cut (§2.1, N).
    fn is_axial(&self, name: &[u8]) -> Result<bool, Error> {
        Ok(
            match self
                .doc
                .resolve_resource(&self.resources, "Shading", name)?
            {
                Some(Object::Dict(d)) | Some(Object::Stream { dict: d, .. }) => {
                    d.get(b"ShadingType".as_slice()).and_then(|t| t.as_i64()) == Some(2)
                }
                _ => false,
            },
        )
    }

    /// Where the geometry of shading `name` lies, in page space — the
    /// positions its data names (a clip hides ink, not data; a `/BBox` is
    /// one more clip, so it is not the geometry): a function-based
    /// shading's `/Domain` (under its `/Matrix`), a radial one's two
    /// circles, a mesh's `/Decode` range of coordinates (every vertex lies
    /// in it). The colours a radial shading extends past its circles are
    /// its function's end colours, placed nowhere. An axial shading is
    /// kept as it is (`is_axial`). `None` when not read.
    fn shading_geometry(&self, name: &[u8]) -> Result<Option<(f64, f64, f64, f64)>, Error> {
        let Some(sh) = self
            .doc
            .resolve_resource(&self.resources, "Shading", name)?
        else {
            return Ok(None);
        };
        let d = match &sh {
            Object::Dict(d) => d,
            Object::Stream { dict, .. } => dict,
            _ => return Ok(None),
        };
        self.geometry_of(d, self.gs.ctm)
    }

    /// For a shading pattern used as a colour: why its shading's geometry
    /// may lie inside a rect (it meets one, or cannot be placed), or
    /// `None`. Pattern space is the default space of the content stream
    /// that selects it (`pattern_base`), under the pattern's `/Matrix`;
    /// a pattern with an `/ExtGState` holding a soft mask is refused.
    fn pattern_shading_meets(
        &self,
        pattern: Option<&Object>,
    ) -> Result<Option<&'static str>, Error> {
        let Some(p) = pattern else { return Ok(None) };
        let Some(pd) = (match p {
            Object::Dict(d) => Some(d),
            Object::Stream { dict, .. } => Some(dict),
            _ => None,
        }) else {
            return Ok(None);
        };
        if let Some(g) = pd.get(b"ExtGState".as_slice()) {
            let g = self.doc.deref(g)?;
            let mask = g
                .as_dict()
                .and_then(|g| g.get(b"SMask".as_slice()))
                .map(|m| self.doc.deref(m))
                .transpose()?;
            if mask.is_some_and(|m| m.as_name() != Some(b"None".as_slice()))
                || g.as_dict().is_none()
            {
                return Ok(Some(
                    "a shading pattern whose graphics state sets a soft mask",
                ));
            }
        }
        let Some(sh) = pd.get(b"Shading".as_slice()) else {
            return Ok(Some("a shading pattern without a shading"));
        };
        let sh = self.doc.deref(sh)?;
        let Some(d) = (match &sh {
            Object::Dict(d) => Some(d),
            Object::Stream { dict, .. } => Some(dict),
            _ => None,
        }) else {
            return Ok(Some("a shading that is not a dictionary"));
        };
        if d.get(b"ShadingType".as_slice()).and_then(|t| t.as_i64()) == Some(2) {
            return Ok(None);
        }
        let m = match pd
            .get(b"Matrix".as_slice())
            .map(|o| self.doc.deref(o))
            .transpose()?
        {
            None | Some(Object::Null) => crate::matrix::Matrix::IDENTITY,
            Some(o) => match o.as_array().and_then(|a| {
                (a.len() == 6)
                    .then(|| {
                        a.iter()
                            .map(|x| x.as_number())
                            .collect::<Option<Vec<f64>>>()
                    })
                    .flatten()
            }) {
                Some(v) => crate::matrix::Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5]),
                None => return Ok(Some("a pattern /Matrix that is not one")),
            },
        };
        Ok(match self.geometry_of(d, m.concat(self.pattern_base))? {
            Some(g) if hits_for(&g, self.rects).is_empty() => None,
            Some(_) => Some("its shading's geometry meets a rect"),
            None => Some("its shading's geometry cannot be placed"),
        })
    }

    /// [`Self::shading_geometry`] of shading dictionary `d` placed by `ctm`.
    fn geometry_of(
        &self,
        d: &Dict,
        ctm: crate::matrix::Matrix,
    ) -> Result<Option<(f64, f64, f64, f64)>, Error> {
        let nums = |k: &[u8]| -> Result<Option<Vec<f64>>, Error> {
            Ok(match d.get(k) {
                Some(o) => self.doc.deref(o)?.as_array().and_then(|a| {
                    a.iter()
                        .map(|x| x.as_number())
                        .collect::<Option<Vec<f64>>>()
                }),
                None => None,
            })
        };
        let bounds = |pts: &[(f64, f64)], m: crate::matrix::Matrix| {
            let t: Vec<(f64, f64)> = pts.iter().map(|&(x, y)| m.transform(x, y)).collect();
            let b = (
                t.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
                t.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
                t.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
                t.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
            );
            [b.0, b.1, b.2, b.3]
                .iter()
                .all(|v| v.is_finite())
                .then_some(b)
        };
        let corners = |r: [f64; 4]| [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])];
        Ok(
            match d.get(b"ShadingType".as_slice()).and_then(|t| t.as_i64()) {
                Some(1) => {
                    let dom = nums(b"Domain")?.unwrap_or(vec![0.0, 1.0, 0.0, 1.0]);
                    let m = match nums(b"Matrix")? {
                        None => crate::matrix::Matrix::IDENTITY,
                        Some(v) if v.len() == 6 => {
                            crate::matrix::Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5])
                        }
                        Some(_) => return Ok(None),
                    };
                    if dom.len() != 4 {
                        return Ok(None);
                    }
                    bounds(&corners([dom[0], dom[2], dom[1], dom[3]]), m.concat(ctm))
                }
                Some(3) => match nums(b"Coords")? {
                    Some(c) if c.len() == 6 && c[2] >= 0.0 && c[5] >= 0.0 => {
                        let (r0, r1) = (c[2], c[5]);
                        bounds(
                            &[
                                corners([c[0] - r0, c[1] - r0, c[0] + r0, c[1] + r0]),
                                corners([c[3] - r1, c[4] - r1, c[3] + r1, c[4] + r1]),
                            ]
                            .concat(),
                            ctm,
                        )
                    }
                    _ => None,
                },
                Some(4..=7) => match nums(b"Decode")? {
                    Some(v) if v.len() >= 4 => bounds(&corners([v[0], v[2], v[1], v[3]]), ctm),
                    _ => None,
                },
                _ => None,
            },
        )
    }

    /// For `sh` with the shading `name` crossing a rect, in page content:
    /// the user-space rectangles to paint it in instead — the area it
    /// paints less the rects (grown by the cut's slack), as overlapping
    /// strips — and the area's page bounds; `None` when it may not be
    /// cut. Cut only when nothing the rects showed is shown by it alone:
    /// an axial shading (type 2), whose colour depends on the position
    /// only through `s`, the position along its axis — affine in page
    /// space, so its range over a rectangle is its corners' — and whose
    /// values of `s` inside the rects are all painted outside them (each
    /// clamped to the domain, or dropped where not extended). The area
    /// must be exact: a clip that is a rectangle (or none: the page's
    /// box), an axis-aligned CTM and `/BBox`; filling opaque in the
    /// Normal blend mode when the rects overlap (it is then painted in
    /// overlapping strips; else once, the rects as holes of a clip).
    #[allow(clippy::type_complexity)]
    fn shading_cut(
        &self,
        name: &[u8],
    ) -> Result<Option<(Vec<ShadingClip>, (f64, f64, f64, f64))>, Error> {
        let m = self.gs.ctm;
        let axis = (m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0);
        if !axis || !self.gs.clip_exact || !self.gs.clip_holes.is_empty() {
            return Ok(None);
        }
        let Some(sh) = self
            .doc
            .resolve_resource(&self.resources, "Shading", name)?
        else {
            return Ok(None);
        };
        let d = match &sh {
            Object::Dict(d) => d,
            Object::Stream { dict, .. } => dict,
            _ => return Ok(None),
        };
        if d.get(b"ShadingType".as_slice()).and_then(|t| t.as_i64()) != Some(2) {
            return Ok(None);
        }
        let nums = |k: &[u8]| -> Result<Option<Vec<f64>>, Error> {
            Ok(match d.get(k) {
                Some(o) => self
                    .doc
                    .deref(o)?
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| x.as_number())
                            .collect::<Option<Vec<f64>>>()
                    })
                    .unwrap_or(None),
                None => None,
            })
        };
        let Some(c) = nums(b"Coords")?.filter(|c| c.len() == 4) else {
            return Ok(None);
        };
        let ext = match d.get(b"Extend".as_slice()) {
            Some(o) => match self.doc.deref(o)?.as_array() {
                Some([a, b]) => match (a.as_bool(), b.as_bool()) {
                    (Some(a), Some(b)) => (a, b),
                    _ => return Ok(None),
                },
                _ => return Ok(None),
            },
            None => (false, false),
        };
        // The painted area, exact.
        // Within the page's box always: what lies off the page shows
        // nothing outside the rects.
        let pb = self.page_box;
        let area = match self.shading_extent(name)? {
            Some(b) => (b.0.max(pb.0), b.1.max(pb.1), b.2.min(pb.2), b.3.min(pb.3)),
            None if self.gs.clip.is_none() => pb,
            None => return Ok(None),
        };
        if !(area.0 < area.2 && area.1 < area.3) {
            return Ok(None);
        }
        // `s` at a page point: the user point's projection on the axis.
        let Some(inv) = crate::redact_geom::invert(&m) else {
            return Ok(None);
        };
        let (dx, dy) = (c[2] - c[0], c[3] - c[1]);
        let dd = dx * dx + dy * dy;
        if !(dd.is_finite() && dd > 0.0) {
            return Ok(None);
        }
        let s_range = |b: &(f64, f64, f64, f64)| {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for (x, y) in [(b.0, b.1), (b.2, b.1), (b.0, b.3), (b.2, b.3)] {
                let (ux, uy) = inv.transform(x, y);
                let s = ((ux - c[0]) * dx + (uy - c[1]) * dy) / dd;
                lo = lo.min(s);
                hi = hi.max(s);
            }
            (lo, hi)
        };
        // The values of `s` painted over an interval: its part in [0, 1],
        // and 0 or 1 where extended beyond.
        let painted = |(lo, hi): (f64, f64)| -> (Option<(f64, f64)>, bool, bool) {
            let core = (lo.max(0.0) <= hi.min(1.0)).then(|| (lo.max(0.0), hi.min(1.0)));
            (core, lo < 0.0 && ext.0, hi > 1.0 && ext.1)
        };
        // The area less the rects (grown by the cut's slack), rect by
        // rect: as disjoint pieces (at most three more per rect) for what
        // the outside shows, or as overlapping strips to paint in.
        let slack = 2.0 * crate::redact_geom::SLACK;
        let less =
            |overlapping: bool| -> Option<(Vec<(f64, f64, f64, f64)>, Vec<(f64, f64, f64, f64)>)> {
                let mut pieces = vec![area];
                let mut inside = Vec::new();
                for r in self.rects {
                    let (x0, y0, x1, y1) =
                        (r.llx - slack, r.lly - slack, r.urx + slack, r.ury + slack);
                    let mut next = Vec::new();
                    for p in pieces {
                        if p.2 <= x0 || p.0 >= x1 || p.3 <= y0 || p.1 >= y1 {
                            next.push(p);
                            continue;
                        }
                        inside.push((p.0.max(x0), p.1.max(y0), p.2.min(x1), p.3.min(y1)));
                        let (mx0, mx1) = if overlapping {
                            (p.0, p.2)
                        } else {
                            (x0.max(p.0), x1.min(p.2))
                        };
                        for q in [
                            (p.0, p.1, x0.min(p.2), p.3),
                            (x1.max(p.0), p.1, p.2, p.3),
                            (mx0, p.1, mx1, y0.min(p.3)),
                            (mx0, y1.max(p.1), mx1, p.3),
                        ] {
                            if q.0 < q.2 && q.1 < q.3 {
                                next.push(q);
                            }
                        }
                    }
                    pieces = next;
                    if pieces.len() > 10_000 {
                        return None;
                    }
                }
                Some((pieces, inside))
            };
        let Some((pieces, inside)) = less(false) else {
            return Ok(None);
        };
        if inside.is_empty() {
            return Ok(None);
        }
        // What the outside shows: intervals of `s`, and the extended ends.
        let mut cores: Vec<(f64, f64)> = Vec::new();
        let (mut at0, mut at1) = (false, false);
        for p in &pieces {
            let (core, e0, e1) = painted(s_range(p));
            if let Some(c) = core {
                at0 |= c.0 <= 0.0;
                at1 |= c.1 >= 1.0;
                cores.push(c);
            }
            at0 |= e0;
            at1 |= e1;
        }
        cores.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<(f64, f64)> = Vec::new();
        for c in cores {
            match merged.last_mut() {
                Some(l) if c.0 <= l.1 => l.1 = l.1.max(c.1),
                _ => merged.push(c),
            }
        }
        for q in &inside {
            let (core, e0, e1) = painted(s_range(q));
            if let Some(c) = core {
                if !merged.iter().any(|l| l.0 <= c.0 && c.1 <= l.1) {
                    return Ok(None);
                }
            }
            if (e0 && !at0) || (e1 && !at1) {
                return Ok(None);
            }
        }
        // In user space (an axis-aligned CTM keeps rectangles so).
        let user = |p: &(f64, f64, f64, f64)| {
            let (a, b) = (inv.transform(p.0, p.1), inv.transform(p.2, p.3));
            (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
        };
        // The rects meeting the area as holes, when they do not overlap:
        // painted once, so translucent paint shows as before.
        let holes: Vec<(f64, f64, f64, f64)> = self
            .rects
            .iter()
            .map(|r| (r.llx - slack, r.lly - slack, r.urx + slack, r.ury + slack))
            .filter(|h| h.0 < area.2 && area.0 < h.2 && h.1 < area.3 && area.1 < h.3)
            .collect();
        let disjoint = holes.iter().enumerate().all(|(i, a)| {
            holes[i + 1..]
                .iter()
                .all(|b| a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1)
        });
        let clips = if disjoint {
            let outer = holes.iter().fold(
                (area.0 - 1.0, area.1 - 1.0, area.2 + 1.0, area.3 + 1.0),
                |o, h| {
                    (
                        o.0.min(h.0 - 1.0),
                        o.1.min(h.1 - 1.0),
                        o.2.max(h.2 + 1.0),
                        o.3.max(h.3 + 1.0),
                    )
                },
            );
            vec![ShadingClip {
                area: (self.gs.clip != Some(area)).then(|| user(&area)),
                outer: user(&outer),
                holes: holes.iter().map(user).collect(),
            }]
        } else if self.gs.stroke.fill_opaque && self.gs.stroke.opaque.1 {
            // Overlapping strips: opaque paint shows the same twice.
            let Some((strips, _)) = less(true).filter(|(s, _)| s.len() <= 1000) else {
                return Ok(None);
            };
            strips
                .iter()
                .map(|p| ShadingClip {
                    area: Some(user(p)),
                    outer: user(p),
                    holes: Vec::new(),
                })
                .collect()
        } else {
            return Ok(None);
        };
        Ok(Some((clips, area)))
    }

    /// The clip in force is exactly a rectangle (`clip_exact`) that
    /// meets no rect: nothing drawn now can paint inside one.
    fn clipped_away_from_rects(&self) -> bool {
        self.gs.clip_exact
            && self.gs.clip.is_some_and(|c| {
                // Each rect clear of the clip, or inside one of its holes.
                self.rects.iter().all(|r| {
                    hits_for(&c, std::slice::from_ref(r)).is_empty()
                        || self
                            .gs
                            .clip_holes
                            .iter()
                            .any(|h| h.0 <= r.llx && h.1 <= r.lly && r.urx <= h.2 && r.ury <= h.3)
                })
            })
    }

    fn bump_reported(&mut self) -> Result<(), Error> {
        self.reported += 1;
        if self.reported > self.limits.max_diag_items {
            return Err(Error::LimitExceeded {
                limit: "max_diag_items",
                max: self.limits.max_diag_items,
            });
        }
        Ok(())
    }

    fn push_uncertain(&mut self, u: Uncertain) -> Result<(), Error> {
        self.bump_reported()?;
        self.uncertain.push(u);
        Ok(())
    }

    fn push_blocker(&mut self, b: Blocker) -> Result<(), Error> {
        self.bump_reported()?;
        self.blockers.push(b);
        Ok(())
    }

    /// Cumulative counters the caller may read after `run` — `remove_regions`'s
    /// `remove_regions` carries each page's spend into the next
    /// page's budget so a multi-page call cannot spend N× the
    /// documented limits.
    pub(crate) fn exec_ops_consumed(&self) -> u64 {
        self.exec_ops
    }
    pub(crate) fn text_codes_consumed(&self) -> u64 {
        self.text_codes
    }
    pub(crate) fn xobject_invocations_consumed(&self) -> u64 {
        self.xobject_invocations
    }
    pub(crate) fn show_states_len(&self) -> u64 {
        self.show_states.len() as u64
    }

    pub(crate) fn run(&mut self, ops: &[crate::content::Operation]) -> Result<(), Error> {
        for (i, op) in ops.iter().enumerate() {
            self.op_index = i;
            // Cumulative execution budget — page ops and every `Do`'d
            // form's ops share one counter, so a small form invoked
            // many times cannot spin unbounded. Checked *before* the
            // op runs so an overrun leaves state untouched for the
            // `incomplete` report.
            self.exec_ops = self.exec_ops.checked_add(1).ok_or(Error::LimitExceeded {
                limit: "max_diag_exec_ops",
                max: self.limits.max_diag_exec_ops,
            })?;
            if self.exec_ops > self.limits.max_diag_exec_ops {
                return Err(Error::LimitExceeded {
                    limit: "max_diag_exec_ops",
                    max: self.limits.max_diag_exec_ops,
                });
            }
            if self.in_mask > 0 && !self.mask_unbounded {
                use crate::content::Operation as O;
                self.mask_unbounded = match op {
                    O::Shading(_) => true,
                    O::SetColorSpaceStroke(n) | O::SetColorSpaceFill(n) => {
                        is_pattern_name(self.doc, &self.resources, n)?
                    }
                    O::SetColorStroke(v) | O::SetColorFill(v) => {
                        v.iter().any(|o| matches!(o, Object::Name(_)))
                    }
                    _ => false,
                };
            }
            self.exec(op)?;
        }
        Ok(())
    }

    fn exec(&mut self, op: &crate::content::Operation) -> Result<(), Error> {
        use crate::content::Operation as O;
        // §8.2 Figure 9: inside a path object only construction, clip
        // and painting ops may appear. Another op there (a `cm`
        // between `re` and `f`) is placed differently by different
        // readers — refused, as the renderer does.
        if (self.path_bounds.is_some() || self.path_has_point || self.pending_clip.is_some())
            && !matches!(
                op,
                O::MoveTo(..)
                    | O::LineTo(..)
                    | O::CurveTo(..)
                    | O::CurveToV(..)
                    | O::CurveToY(..)
                    | O::ClosePath
                    | O::Rectangle(..)
                    | O::Clip
                    | O::ClipEvenOdd
                    | O::Stroke
                    | O::CloseAndStroke
                    | O::Fill
                    | O::FillEvenOdd
                    | O::FillAndStroke
                    | O::FillAndStrokeEvenOdd
                    | O::CloseFillAndStroke
                    | O::CloseFillAndStrokeEvenOdd
                    | O::EndPath
            )
        {
            return Err(Error::Structure(format!(
                "{} is not allowed inside a path object (§8.2 Figure 9)",
                op.name()
            )));
        }
        match op {
            O::SaveState => {
                if self.gs_stack.len() >= self.limits.max_gsave_depth {
                    return Err(Error::LimitExceeded {
                        limit: "max_gsave_depth",
                        max: self.limits.max_gsave_depth as u64,
                    });
                }
                self.gs_stack.push(self.gs.clone());
            }
            O::RestoreState => {
                let popped = self
                    .gs_stack
                    .pop()
                    .ok_or_else(|| Error::Structure("Q without matching q".into()))?;
                self.gs = popped;
                // State restored → geometry is trustworthy again. Any
                // earlier `uncertain_state` is cleared by the *restore*
                // itself, which is exactly why the flag exists.
                self.uncertain_state = false;
            }
            O::ConcatMatrix(m) => {
                if !m.is_finite() {
                    // A non-finite transform means later geometry
                    // cannot be trusted at all — stop the walk.
                    return Err(Error::Structure(
                        "non-finite cm operands — cannot continue diagnosis".into(),
                    ));
                }
                // CTM' = cm × CTM: the operand applies first.
                self.gs.ctm = m.concat(self.gs.ctm);
            }
            O::SetLineWidth(w) => self.gs.stroke.width = *w,
            O::SetLineCap(c) => self.gs.stroke.cap = *c,
            O::SetLineJoin(j) => self.gs.stroke.join = *j,
            O::SetMiterLimit(m) => self.gs.stroke.miter_limit = *m,
            O::SetDash { dashes, phase } => {
                self.gs.stroke.dash = (!dashes.is_empty()).then(|| (dashes.clone(), *phase));
            }
            O::SetFlatness(_) | O::SetRenderingIntent(_) => {}
            O::Type3SetWidth { .. } | O::Type3SetWidthAndBox { .. } => {
                // d0/d1 only appear inside a Type3 CharProc; at page
                // level they carry no geometry → ignore.
            }
            // Redaction: a pattern paints only inside the path or glyph
            // it fills (§8.7.2), so a Pattern colour space moves
            // nothing; the selected pattern is checked at `scn`.
            O::SetColorSpaceStroke(_) | O::SetColorSpaceFill(_) if self.redaction_mode => {
                let side = usize::from(matches!(op, O::SetColorSpaceStroke(_)));
                self.gs.tiling[side] = None;
                self.gs.shading_pat[side] = None;
            }
            O::SetColorStroke(ops) | O::SetColorFill(ops)
                if self.redaction_mode && matches!(ops.last(), Some(Object::Name(_))) =>
            {
                let Some(Object::Name(n)) = ops.last() else {
                    unreachable!("matched above")
                };
                // A shading pattern (without its own ExtGState) carries
                // colours only. A tiling
                // pattern's cell is content of its own — what it shows
                // inside a rect would stay in the file — so it is not
                // handled.
                let pattern = self.doc.resolve_resource(&self.resources, "Pattern", n)?;
                let shading = pattern.as_ref().is_some_and(|p| {
                    let d = match p {
                        Object::Dict(d) => Some(d),
                        Object::Stream { dict, .. } => Some(dict),
                        _ => None,
                    };
                    d.is_some_and(|d| {
                        d.get(b"PatternType".as_slice()).and_then(|t| t.as_i64()) == Some(2)
                            // Its own graphics state may carry a soft
                            // mask (content); not evaluated.
                            && !d.contains_key(b"ExtGState".as_slice())
                    })
                });
                // A tiling pattern's cell is content of its own: what
                // it paints is decided where it is used (`tiling_paint`).
                // Its shading's own geometry (a mesh's vertices, a sampled
                // function's domain): data placed where it lies, whatever
                // path it fills — refused where it meets a rect. An axial
                // shading is colours along a band (§2.1, N).
                let shading_type = pattern.as_ref().is_some_and(|p| {
                    let d = match p {
                        Object::Dict(d) => Some(d),
                        Object::Stream { dict, .. } => Some(dict),
                        _ => None,
                    };
                    d.is_some_and(|d| {
                        d.get(b"PatternType".as_slice()).and_then(|t| t.as_i64()) == Some(2)
                    })
                });
                if shading_type {
                    if let Some(why) = self.pattern_shading_meets(pattern.as_ref())? {
                        self.push_blocker(Blocker {
                            site: Some(self.site()),
                            what: "shading pattern".into(),
                            detail: format!("/{} — {why}", String::from_utf8_lossy(n)),
                        })?;
                        self.uncertain_state = true;
                    }
                }
                let side = usize::from(matches!(op, O::SetColorStroke(_)));
                self.gs.tiling[side] = (!shading).then(|| n.clone());
                self.gs.shading_pat[side] = if shading_type { pattern.clone() } else { None };
            }
            O::SetColorSpaceStroke(n) | O::SetColorSpaceFill(n) => {
                // A Pattern colour space means subsequent SC/sc paints
                // a *pattern* — its extent is whatever the pattern
                // paints, not the path bounds. Block + mark subsequent
                // positions uncertain: the paint's coverage is unknown.
                if is_pattern_name(self.doc, &self.resources, n)? {
                    self.push_blocker(Blocker {
                        site: Some(self.site()),
                        what: "pattern colour space".into(),
                        detail: format!(
                            "/{} — pattern fills paint outside the path bbox",
                            String::from_utf8_lossy(n)
                        ),
                    })?;
                    self.uncertain_state = true;
                }
            }
            O::SetColorFill(_) | O::SetGrayFill(_) | O::SetRgbFill(..) | O::SetCmykFill(..) => {
                self.gs.tiling[0] = None;
                self.gs.shading_pat[0] = None;
            }
            O::SetColorStroke(_)
            | O::SetGrayStroke(_)
            | O::SetRgbStroke(..)
            | O::SetCmykStroke(..) => {
                self.gs.tiling[1] = None;
                self.gs.shading_pat[1] = None;
            }
            O::MoveTo(x, y) => {
                self.path_single_rect = false;
                self.path_rects = None;
                self.path_point(*x, *y);
                self.path_has_point = true;
            }
            O::LineTo(x, y) => {
                // No longer rectangles alone: a segment may follow a `re`.
                self.path_single_rect = false;
                self.path_rects = None;
                if !self.path_has_point {
                    return Err(Error::Structure(
                        "l without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path_point(*x, *y);
            }
            O::CurveTo(x1, y1, x2, y2, x3, y3) => {
                // No longer rectangles alone: a segment may follow a `re`.
                self.path_single_rect = false;
                self.path_rects = None;
                if !self.path_has_point {
                    return Err(Error::Structure(
                        "c without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path_point(*x1, *y1);
                self.path_point(*x2, *y2);
                self.path_point(*x3, *y3);
            }
            O::CurveToV(x2, y2, x3, y3) => {
                // No longer rectangles alone: a segment may follow a `re`.
                self.path_single_rect = false;
                self.path_rects = None;
                if !self.path_has_point {
                    return Err(Error::Structure(
                        "v without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path_point(*x2, *y2);
                self.path_point(*x3, *y3);
            }
            O::CurveToY(x1, y1, x2, y2) => {
                // No longer rectangles alone: a segment may follow a `re`.
                self.path_single_rect = false;
                self.path_rects = None;
                if !self.path_has_point {
                    return Err(Error::Structure(
                        "y without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path_point(*x1, *y1);
                self.path_point(*x2, *y2);
            }
            O::Rectangle(x, y, w, h) => {
                let m = self.gs.ctm;
                self.path_single_rect = self.path_bounds.is_none()
                    && ((m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0));
                if (m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0) {
                    let (p, q) = (m.transform(*x, *y), m.transform(*x + *w, *y + *h));
                    if let Some(v) = &mut self.path_rects {
                        v.push((p.0.min(q.0), p.1.min(q.1), p.0.max(q.0), p.1.max(q.1)));
                    }
                } else {
                    self.path_rects = None;
                }
                // All four corners: under a rotated or skewed CTM two
                // opposite corners do not bound the rectangle.
                self.path_point(*x, *y);
                self.path_point(*x + *w, *y);
                self.path_point(*x, *y + *h);
                self.path_point(*x + *w, *y + *h);
                // The current point is left at the first corner (§8.5.2.1),
                // already in the bounds.
                self.path_has_point = true;
            }
            // The current point goes back to the subpath's start, already
            // in the bounds.
            O::ClosePath => {}
            O::Clip | O::ClipEvenOdd => {
                // A clip path constrains later painting — record its
                // bounds as the clip rect (conservative: the *path*
                // bounds, exact intersection is not computed).
                self.pending_clip = Some(matches!(op, O::ClipEvenOdd));
            }
            O::Stroke
            | O::CloseAndStroke
            | O::Fill
            | O::FillEvenOdd
            | O::FillAndStroke
            | O::FillAndStrokeEvenOdd
            | O::CloseFillAndStroke
            | O::CloseFillAndStrokeEvenOdd
            | O::EndPath => {
                self.paint_path_target(op)?;
            }
            O::BeginText => {
                self.in_text = true;
                self.text_tm = crate::matrix::Matrix::IDENTITY;
                self.text_tlm = crate::matrix::Matrix::IDENTITY;
            }
            O::EndText => self.in_text = false,
            O::SetTextFont { font, size } => {
                let f = crate::font::load_font(self.doc, &self.resources, font, self.limits)?;
                if self.redaction_mode && f.assumed_tounicode_codespace() {
                    return Err(Error::Unsupported {
                        feature:
                            "redaction of text in a font whose /ToUnicode was read by recovery",
                        detail: format!(
                            "/{} — its /ToUnicode declares no codespace (recovery mode)",
                            String::from_utf8_lossy(font)
                        ),
                    });
                }
                if let (true, Some(why)) = (self.redaction_mode, f.reader_dependent_cmap()) {
                    return Err(Error::Unsupported {
                        feature: "redaction of text in a CMap readers read differently",
                        detail: format!(
                            "/{} — its CMap has {why}: Poppler, MuPDF and pdf.js do not \
                             agree on its codes, so on where its glyphs fall",
                            String::from_utf8_lossy(font)
                        ),
                    });
                }
                if self.redaction_mode && f.reader_dependent_codes() {
                    return Err(Error::Unsupported {
                        feature: "redaction of text in a CMap with codes written as strings",
                        detail: format!(
                            "/{} — readers do not agree on its codes, so on where its glyphs fall",
                            String::from_utf8_lossy(font)
                        ),
                    });
                }
                self.gs.text.font = Some(f);
                self.gs.text.font_name = font.clone();
                self.gs.text.font_size = *size;
            }
            O::SetCharSpacing(v) => self.gs.text.char_spacing = *v,
            O::SetWordSpacing(v) => self.gs.text.word_spacing = *v,
            O::SetHorizontalScaling(v) => self.gs.text.h_scale = *v / 100.0,
            O::SetTextLeading(v) => self.gs.text.leading = *v,
            O::SetTextRenderingMode(m) => self.gs.text.render_mode = *m,
            O::SetTextRise(v) => self.gs.text.rise = *v,
            O::MoveTextPosition(x, y) => {
                let t = crate::matrix::Matrix::new(1.0, 0.0, 0.0, 1.0, *x, *y);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
            }
            O::MoveTextPositionAndSetLeading(x, y) => {
                self.gs.text.leading = -*y;
                let t = crate::matrix::Matrix::new(1.0, 0.0, 0.0, 1.0, *x, *y);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
            }
            O::SetTextMatrix(m) => {
                self.text_tm = *m;
                self.text_tlm = *m;
            }
            O::NextLine => {
                let t = crate::matrix::Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -self.gs.text.leading);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
            }
            O::ShowText(bytes) => {
                // A `Tj`'s string is one run — `code_index` restarts at
                // 0 for each op so two `Tj`s in one stream each count
                // from 0.
                self.code_index = 0;
                self.capture_show_state()?;
                self.show_text(bytes)?;
            }
            O::ShowTextAdjusted(items) => {
                // A `TJ` array is *one* op — the code index runs across
                // every `Text` element so `[(A) 100 (B)]` reports 'A'
                // at index 0 and 'B' at index 1 (numeric elements
                // produce no codes and do not advance the index).
                self.code_index = 0;
                self.capture_show_state()?;
                for it in items {
                    match it {
                        crate::content::TJItem::Text(b) => self.show_text(b)?,
                        crate::content::TJItem::Kern(n) => {
                            let t = &self.gs.text;
                            let tx = -*n / 1000.0 * t.font_size * t.h_scale;
                            let tm = crate::matrix::Matrix::new(1.0, 0.0, 0.0, 1.0, tx, 0.0);
                            self.text_tm = tm.concat(self.text_tm);
                        }
                    }
                }
            }
            O::NextLineShowText(text) => {
                self.code_index = 0;
                let t = crate::matrix::Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -self.gs.text.leading);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
                self.capture_show_state()?;
                self.show_text(text)?;
            }
            O::SetSpacingNextLineShowText {
                word_spacing,
                char_spacing,
                text,
            } => {
                self.code_index = 0;
                self.gs.text.word_spacing = *word_spacing;
                self.gs.text.char_spacing = *char_spacing;
                let t = crate::matrix::Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -self.gs.text.leading);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
                self.capture_show_state()?;
                self.show_text(text)?;
            }
            O::Do(n) => {
                // An image mask or a form may paint with the colour in
                // force: a tiling pattern there stays used. Other images
                // carry their own colours.
                if self.redaction_mode && self.gs.tiling.iter().any(Option::is_some) {
                    let x = self.doc.resolve_resource(&self.resources, "XObject", n)?;
                    let own_colours = matches!(&x, Some(Object::Stream { dict, .. })
                        if dict.get(b"Subtype".as_slice()).and_then(|s| s.as_name())
                            == Some(b"Image".as_slice())
                            && !image_mask(self.doc, dict));
                    if !own_colours {
                        self.tiling_kept_now();
                    }
                }
                self.do_xobject(n)?
            }
            O::InlineImage { dict, .. }
                if image_mask(self.doc, dict) && {
                    self.tiling_kept_now();
                    false
                } => {}
            O::InlineImage { .. } => {
                // Paints the unit square under the CTM like an image
                // XObject, but carries no resource name the removal
                // family could address — report it as a blocker.
                // Redaction keeps none, wherever it lies: readers do not all
                // end its data where the parser does, and what one reads as
                // content there was never read here.
                self.push_blocker(Blocker {
                    site: Some(self.site()),
                    what: "inline image (BI/ID/EI)".into(),
                    detail: if self.redaction_mode {
                        "readers do not all find the end of inline image data where it is read here"
                            .into()
                    } else {
                        "inline image data cannot be addressed by name for removal".into()
                    },
                })?;
            }
            // Redaction: a shading fills the clip; under a clip that is
            // exactly a rectangle meeting no rect it paints none of them.
            // A shading under a clip that keeps it from every rect paints
            // none of them — kept when nothing of its own geometry (what
            // it would paint unclipped: a clip hides ink, not data) meets
            // one either; otherwise it is handled as one crossing a rect.
            O::Shading(n)
                if self.redaction_mode
                    && self.clipped_away_from_rects()
                    && (self.is_axial(n)?
                        || self
                            .shading_geometry(n)?
                            .is_some_and(|g| hits_for(&g, self.rects).is_empty())) => {}
            // Redaction: a shading wholly inside a rect (what it may
            // paint — its clip's bounds, its /BBox — inside one) is
            // removed whole. One crossing a rect is refused — its
            // function and geometry are data a clip would only hide —
            // unless it is an axial one cut below (`shading_cut`).
            O::Shading(n)
                if self.redaction_mode
                    && self.xobject_stack.is_empty()
                    && self.shading_extent(n)?.is_some_and(|b| {
                        self.rects
                            .iter()
                            .any(|r| b.0 >= r.llx && b.1 >= r.lly && b.2 <= r.urx && b.3 <= r.ury)
                    }) =>
            {
                let b = self.shading_extent(n)?.expect("checked");
                self.bump_reported()?;
                self.targets.push(Target {
                    kind: TargetKind::Shading,
                    site: self.site(),
                    bounds: b,
                    hits: hits_for(&b, self.rects),
                    detail: TargetDetail::Other {
                        what: format!("sh /{}", String::from_utf8_lossy(n)),
                    },
                });
            }
            // Redaction: an axial shading crossing a rect whose colours
            // inside are all shown outside too is cut (`shading_cut`).
            O::Shading(n)
                if self.redaction_mode
                    && self.xobject_stack.is_empty()
                    && matches!(self.shading_cut(n), Ok(Some(_))) =>
            {
                let (pieces, b) = self.shading_cut(n)?.expect("checked");
                self.shading_cuts.insert(self.op_index, pieces);
                self.bump_reported()?;
                self.targets.push(Target {
                    kind: TargetKind::Shading,
                    site: self.site(),
                    bounds: b,
                    hits: hits_for(&b, self.rects),
                    detail: TargetDetail::Other {
                        what: format!("sh /{} (cut)", String::from_utf8_lossy(n)),
                    },
                });
            }
            O::Shading(n) => {
                let detail = match self.shading_extent(n)? {
                    Some(_) if self.redaction_mode && !self.xobject_stack.is_empty() => format!(
                        "/{} in a form — a shading is removed only from page content",
                        String::from_utf8_lossy(n)
                    ),
                    Some(_) if self.redaction_mode => format!(
                        "/{} crosses a rect — its function and geometry inside cannot be \
                         separated from the rest (a clip would only hide them)",
                        String::from_utf8_lossy(n)
                    ),
                    _ => format!(
                        "/{} — shading fills an area we cannot bound",
                        String::from_utf8_lossy(n)
                    ),
                };
                self.push_blocker(Blocker {
                    site: Some(self.site()),
                    what: "shading (sh)".into(),
                    detail,
                })?;
                self.uncertain_state = true;
            }
            O::SetExtGState(n) if self.redaction_mode => {
                if let Some(why) = self.apply_ext_gstate(n)? {
                    self.push_blocker(Blocker {
                        site: Some(self.site()),
                        what: "ExtGState (gs)".into(),
                        detail: format!("/{} — {why}", String::from_utf8_lossy(n)),
                    })?;
                    self.uncertain_state = true;
                }
            }
            O::SetExtGState(n) => {
                // An uninterpreted `gs` may change the line width,
                // blending, or any other graphics-state parameter —
                // subsequent positions are uncertain until `Q` or a
                // form's end restores state.
                self.push_blocker(Blocker {
                    site: Some(self.site()),
                    what: "ExtGState (gs)".into(),
                    detail: format!(
                        "/{} — transparency/blend state is not implemented",
                        String::from_utf8_lossy(n)
                    ),
                })?;
                self.uncertain_state = true;
            }
            O::MarkedContentPoint(_) => {}
            O::DesignatedMarkedContentPoint { tag, properties } => {
                self.marked_content(tag, properties, false)?;
            }
            O::BeginMarkedContentWithProps { tag, properties } => {
                self.marked_content(tag, properties, true)?;
            }
            // begin/end marked-content without properties carry no
            // payload we must evaluate.
            O::BeginMarkedContent(_)
            | O::EndMarkedContent
            | O::BeginCompatibility
            | O::EndCompatibility => {}
            O::Unknown { .. } => {
                // `Unknown` ops reach here inside `BX … EX` and, in
                // recovery mode, for an unknown operator anywhere or a
                // known one with the wrong number of operands (R1). What
                // it would have drawn or set is not known: an uncertain
                // entry, which refuses region removal. (An op that *would* change
                // state still reports as a blocker if it's one we
                // know — `gs`, `sh`, Pattern — those set
                // `uncertain_state` directly.)
                self.push_uncertain(Uncertain {
                    kind: TargetKind::Other,
                    site: self.site(),
                    reason: "an operator not interpreted (unknown, or with the wrong number of \
                             operands)"
                        .into(),
                })?;
            }
        }
        Ok(())
    }

    /// The rects that `b` meets where it can be visible: `b` is
    /// first intersected with the active clip's bounds (a superset of
    /// the clip region, so a miss means nothing of `b` shows inside a
    /// rect). Content clipped away from every rect is not a hit — its
    /// visible part is outside them, and removing it would damage
    /// content outside the rects.
    ///
    /// When the clip is not a rectangle its bounds can still meet a
    /// rect where nothing shows; such a hit is counted in
    /// `clip_undecided_hits`.
    fn visible_hits(&mut self, b: &(f64, f64, f64, f64)) -> Vec<usize> {
        // Redaction: a clip hides ink, not data — text is extracted,
        // image samples and path coordinates read, wherever they stand.
        // Whatever meets a rect is a hit, clipped or not.
        if self.redaction_mode {
            return hits_for(b, self.rects);
        }
        match self.gs.clip {
            None => hits_for(b, self.rects),
            Some(c) => {
                let v = (b.0.max(c.0), b.1.max(c.1), b.2.min(c.2), b.3.min(c.3));
                if v.0 > v.2 || v.1 > v.3 {
                    Vec::new()
                } else {
                    let hits = hits_for(&v, self.rects);
                    if !hits.is_empty() && !self.gs.clip_exact {
                        self.clip_undecided_hits += 1;
                    }
                    hits
                }
            }
        }
    }

    fn path_point(&mut self, x: f64, y: f64) {
        let (ux, uy) = self.gs.ctm.transform(x, y);
        match &mut self.path_bounds {
            None => self.path_bounds = Some((ux, uy, ux, uy)),
            Some(b) => {
                b.0 = b.0.min(ux);
                b.1 = b.1.min(uy);
                b.2 = b.2.max(ux);
                b.3 = b.3.max(uy);
            }
        }
    }

    /// Whether some part of the page-space rectangle `b` outside every
    /// rect holds the bounds of one period of the tiling pattern `n`
    /// (its `/XStep` × `/YStep` cell under its `/Matrix`, page content's
    /// pattern space being default user space).
    fn tiling_period_shown(&self, n: &[u8], b: &(f64, f64, f64, f64)) -> Result<bool, Error> {
        let Some(p) = self.doc.resolve_resource(&self.resources, "Pattern", n)? else {
            return Ok(false);
        };
        let Object::Stream { dict, .. } = p else {
            return Ok(false);
        };
        if dict.get(b"PatternType".as_slice()).and_then(|t| t.as_i64()) != Some(1) {
            return Ok(false);
        }
        let num = |k: &[u8]| -> Result<Option<f64>, Error> {
            Ok(match dict.get(k) {
                Some(o) => self.doc.deref(o)?.as_number(),
                None => None,
            })
        };
        let (Some(xs), Some(ys)) = (num(b"XStep")?, num(b"YStep")?) else {
            return Ok(false);
        };
        let m = match dict.get(b"Matrix".as_slice()) {
            Some(o) => {
                let a = self.doc.deref(o)?;
                let v: Vec<f64> = a
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_number()).collect())
                    .unwrap_or_default();
                if v.len() != 6 {
                    return Ok(false);
                }
                v
            }
            None => vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        };
        // The period's two vectors in page space, and their bounds.
        let (v1, v2) = ((m[0] * xs, m[1] * xs), (m[2] * ys, m[3] * ys));
        let (w, h) = (v1.0.abs() + v2.0.abs(), v1.1.abs() + v2.1.abs());
        if !(w.is_finite() && h.is_finite()) || xs == 0.0 || ys == 0.0 {
            return Ok(false);
        }
        // What the fill shows: `b` within the clip (known exactly, else
        // not decided) and the page's box.
        if !self.gs.clip_exact || !self.gs.clip_holes.is_empty() {
            return Ok(false);
        }
        let pb = self.page_box;
        let mut v = (b.0.max(pb.0), b.1.max(pb.1), b.2.min(pb.2), b.3.min(pb.3));
        if let Some(c) = self.gs.clip {
            v = (v.0.max(c.0), v.1.max(c.1), v.2.min(c.2), v.3.min(c.3));
        }
        // Less the rects (rect by rect), as rectangles with an area.
        let mut parts = vec![v];
        for r in self.rects {
            let mut next = Vec::new();
            for p in parts {
                if p.2 <= r.llx || p.0 >= r.urx || p.3 <= r.lly || p.1 >= r.ury {
                    next.push(p);
                    continue;
                }
                let (x0, x1) = (r.llx.max(p.0), r.urx.min(p.2));
                next.extend(
                    [
                        (p.0, p.1, r.llx.min(p.2), p.3),
                        (r.urx.max(p.0), p.1, p.2, p.3),
                        (x0, p.1, x1, r.lly.min(p.3)),
                        (x0, r.ury.max(p.1), x1, p.3),
                    ]
                    .into_iter()
                    .filter(|q| q.0 < q.2 && q.1 < q.3),
                );
            }
            if next.len() > 1000 {
                return Ok(false);
            }
            parts = next;
        }
        // With a point of margin for the cut's own slack.
        Ok(parts
            .iter()
            .any(|p| p.2 - p.0 >= w + 1.0 && p.3 - p.1 >= h + 1.0))
    }

    fn paint_path_target(&mut self, op: &crate::content::Operation) -> Result<(), Error> {
        use crate::content::Operation as O;
        let is_paint = !matches!(op, O::EndPath);
        let stroked = matches!(
            op,
            O::Stroke
                | O::CloseAndStroke
                | O::FillAndStroke
                | O::FillAndStrokeEvenOdd
                | O::CloseFillAndStroke
                | O::CloseFillAndStrokeEvenOdd
        );
        if is_paint {
            if let Some(mut b) = self.path_bounds {
                // Stroke extent: the outline of a `w`-wide stroke may
                // extend past the construction points by up to
                // `w/2` (butt/round/square cap) or `M × w/2` at a
                // miter join — under the *largest* CTM stretch, not
                // `sqrt(|det|)` which under-reports non-uniform
                // scaling.
                //
                // A `w` of 0 is a device-pixel hairline — its coverage
                // is resolution-dependent and *cannot* be bounded in
                // user space, so a stroked target at `w == 0` is
                // `uncertain`, not a certain `Target` whose bounds we
                // would then call "safe outside". A fill-only path is
                // unaffected — it does not stroke. For fill+stroke
                // (`B`, `b`, `B*`, `b*`) the whole occurrence reports
                // uncertain — the fill's bounds are known but the
                // stroke's un-evaluated reach must not be dropped.
                //
                // Redaction takes a hairline as its zero-width centreline
                // and stroke adjustment as what it is: both only move
                // ink at device-pixel scale, so geometry stays exact in
                // user space (removed or cut there), the kept stroke's
                // own ink possibly snapped by a pixel — the limit every
                // kept edge has (see the redaction docs).
                if stroked && self.gs.stroke.width == 0.0 && !self.redaction_mode {
                    self.push_uncertain(Uncertain {
                        kind: TargetKind::Path,
                        site: self.site(),
                        reason: "hairline stroke (w=0) — device-resolution dependent \
                                 extent cannot be bounded in user space"
                            .into(),
                    })?;
                } else {
                    let inflate = if stroked {
                        stroke_reach(&self.gs.stroke) * ctm_max_scale(&self.gs.ctm)
                    } else {
                        0.0
                    };
                    if inflate.is_finite() {
                        b.0 -= inflate;
                        b.1 -= inflate;
                        b.2 += inflate;
                        b.3 += inflate;
                    }
                    if self.uncertain_state {
                        self.push_uncertain(Uncertain {
                            kind: TargetKind::Path,
                            site: self.site(),
                            reason: "graphics state was changed by an unhandled construct".into(),
                        })?;
                    } else {
                        // A tiling pattern paints its cell: a path it
                        // paints may only be removed whole (its cell then
                        // left unused), stay clear of the rects, or — a
                        // rectangle — be cut where a whole period stays
                        // shown outside (`tiling_period_shown`).
                        if self.redaction_mode {
                            let fills = !matches!(op, O::Stroke | O::CloseAndStroke);
                            let sides = [fills, stroked];
                            let tiled = (0..2).any(|i| sides[i] && self.gs.tiling[i].is_some());
                            // A path of axis-aligned rectangles meets a
                            // rect only if one of them does (a cut's
                            // pieces lie around it).
                            let meets = match (&self.path_rects, stroked) {
                                (Some(v), false) if !v.is_empty() => {
                                    v.iter().any(|p| !hits_for(p, self.rects).is_empty())
                                }
                                _ => !hits_for(&b, self.rects).is_empty(),
                            };
                            let inside = self.rects.iter().any(|r| {
                                b.0 >= r.llx && b.1 >= r.lly && b.2 <= r.urx && b.3 <= r.ury
                            });
                            // A rectangle filled with a tiling pattern
                            // crossing a rect is cut like any rectangle
                            // when what stays outside still shows a
                            // whole period of the pattern: every part of
                            // the cell the rect showed is shown there
                            // too, so the cut removes nothing only it
                            // held.
                            let periodic = tiled
                                && meets
                                && !inside
                                && fills
                                && self.xobject_stack.is_empty()
                                && self.path_single_rect
                                && !(stroked && self.gs.tiling[1].is_some())
                                && match (self.gs.tiling[0].clone(), self.path_bounds) {
                                    // The fill's own bounds (a stroke's reach
                                    // shows no more of the fill).
                                    (Some(n), Some(fb)) => self.tiling_period_shown(&n, &fb)?,
                                    _ => false,
                                };
                            // A kept cell is not walked: what it draws (an
                            // inline image's data read another way by a
                            // reader included) is clipped to its /BBox and
                            // shown in every period, so a whole period
                            // outside shows all of it there.
                            if periodic {
                                if let Some(n) = &self.gs.tiling[0] {
                                    self.tiling_kept.insert(n.clone());
                                }
                            } else if tiled && meets && (!inside || !self.xobject_stack.is_empty())
                            {
                                self.push_uncertain(Uncertain {
                                    kind: TargetKind::Path,
                                    site: self.site(),
                                    reason: "a path painted with a tiling pattern crossing a \
                                             rect (or in a form) — its cell is content a cut \
                                             would only hide"
                                        .into(),
                                })?;
                            } else if tiled && meets {
                                for (side, t) in sides.iter().zip(&self.gs.tiling) {
                                    if let (true, Some(n)) = (side, t) {
                                        self.tiling_removed.push(n.clone());
                                    }
                                }
                            } else if tiled {
                                for (side, t) in sides.iter().zip(&self.gs.tiling) {
                                    if let (true, Some(n)) = (side, t) {
                                        self.tiling_kept.insert(n.clone());
                                    }
                                }
                            }
                        }
                        let hits = self.visible_hits(&b);
                        self.bump_reported()?;
                        if !hits.is_empty() {
                            let s = &self.gs.stroke;
                            self.path_states.insert(
                                (self.form_path.clone(), self.op_index),
                                crate::redact_geom::PathPaintState {
                                    ctm: self.gs.ctm,
                                    width: s.width,
                                    cap: s.cap,
                                    join: s.join,
                                    miter_limit: s.miter_limit,
                                    dash: s.dash.clone(),
                                    opaque: s.opaque.0 && s.opaque.1,
                                },
                            );
                        }
                        self.targets.push(Target {
                            kind: TargetKind::Path,
                            site: self.site(),
                            bounds: b,
                            hits,
                            detail: TargetDetail::Path {
                                op: op.name(),
                                stroked,
                            },
                        });
                    }
                }
            }
        }
        // Install a pending clip as the *path's* bounds (approximation).
        if let Some(even_odd) = self.pending_clip.take() {
            // An even-odd clip of an outer rectangle and disjoint
            // rectangles inside it: the outer less the holes, exact.
            let frame = match (&self.path_rects, even_odd) {
                (Some(v), true) if v.len() >= 2 && self.gs.clip_holes.is_empty() => {
                    let o = v[0];
                    let holes = &v[1..];
                    let inside = holes
                        .iter()
                        .all(|h| o.0 <= h.0 && o.1 <= h.1 && h.2 <= o.2 && h.3 <= o.3);
                    let disjoint = holes.iter().enumerate().all(|(i, a)| {
                        holes[i + 1..]
                            .iter()
                            .all(|b| a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1)
                    });
                    (inside && disjoint).then(|| holes.to_vec())
                }
                _ => None,
            };
            if let Some(holes) = frame {
                self.gs.clip_holes = holes;
            } else if !self.path_single_rect {
                self.gs.clip_exact = false;
            }
            if let Some(b) = self.path_bounds {
                self.gs.clip = Some(match self.gs.clip {
                    None => b,
                    Some(c) => (c.0.max(b.0), c.1.max(b.1), c.2.min(b.2), c.3.min(b.3)),
                });
            }
        }
        self.path_bounds = None;
        self.path_has_point = false;
        self.path_rects = Some(Vec::new());
        self.path_single_rect = false;
        Ok(())
    }

    /// Show one string's codes — `code_index` is *not* reset here so
    /// the caller (a `Tj`, or one element of a `TJ` array) decides the
    /// numbering scope. `Tj`/`'`/`"` reset to 0 before the call; `TJ`
    /// resets once for the whole array so `[(A) 100 (B)]` numbers the
    /// 'A' 0 and the 'B' 1 — two occurrences of the same op stay
    /// distinct sites.
    fn show_text(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if !self.in_text {
            return Err(Error::Structure("Tj outside a text object".into()));
        }
        let font = self
            .gs
            .text
            .font
            .clone()
            .ok_or_else(|| Error::Structure("Tj before Tf — no font selected".into()))?;
        let size = self.gs.text.font_size;
        if size.is_finite() && size < 0.0 {
            // Drawn mirrored (§9.3.1); the walker measures glyphs as drawn
            // upright and does not redact such text.
            return Err(Error::Unsupported {
                feature: "redaction of text with a negative font size",
                detail: format!("Tf {size}"),
            });
        }
        if !(size.is_finite() && size > 0.0) {
            return Err(Error::Structure("Tj before Tf — no font size".into()));
        }
        let mut pos = 0;
        while pos < bytes.len() {
            let (code, len) = font.read_code(bytes, pos)?;
            if self.redaction_mode {
                if let Some(why) = font.reader_dependent_code(code) {
                    return Err(Error::Unsupported {
                        feature: "redaction of text with a code its CMap does not map",
                        detail: format!(
                            "/{} shows a code {why}: readers do not agree on its glyph \
                             or its width, so on where the glyphs after it fall",
                            String::from_utf8_lossy(&self.gs.text.font_name)
                        ),
                    });
                }
            }
            pos += len;
            self.text_codes += 1;
            if self.text_codes > self.limits.max_text_codes {
                return Err(Error::LimitExceeded {
                    limit: "max_text_codes",
                    max: self.limits.max_text_codes,
                });
            }
            self.show_glyph(&font, code)?;
            self.code_index += 1;
        }
        Ok(())
    }

    /// Record the text state the current show op is about to run
    /// under — keyed by `(form_path, op_index)` so the same form's
    /// inner ops under different invocations get distinct snapshots.
    /// Bounded by `max_show_states`; an existing key (same op, same
    /// invocation) replaces without counting. Skipped entirely when
    /// `record_show_states` is `false` (`diagnose_redaction` — the
    /// map is only needed by `remove_text`'s rewrite).
    fn capture_show_state(&mut self) -> Result<(), Error> {
        if !self.record_show_states {
            return Ok(());
        }
        let key = (self.form_path.clone(), self.op_index);
        if !self.show_states.contains_key(&key)
            && self.show_states.len() as u64 >= self.limits.max_show_states
        {
            return Err(Error::LimitExceeded {
                limit: "max_show_states",
                max: self.limits.max_show_states,
            });
        }
        self.show_states
            .insert(key, ShowTextState::capture(&self.gs.text));
        Ok(())
    }

    /// Position one character code and record the target — mirrors the
    /// renderer's `show_glyph` math but reports instead of painting.
    fn show_glyph(&mut self, font: &crate::font::Font, code: u32) -> Result<(), Error> {
        // Copy the scalars out of `gs.text` up front — we mutate
        // `self` (report, site_map) while the glyph positions itself.
        let (font_size, h_scale, rise, char_spacing, word_spacing, render_mode, font_name) = {
            let t = &self.gs.text;
            (
                t.font_size,
                t.h_scale,
                t.rise,
                t.char_spacing,
                t.word_spacing,
                t.render_mode,
                t.font_name.clone(),
            )
        };
        // Glyph → page transform: Trm × CTM (§9.4.4).
        let trm = crate::matrix::Matrix::new(font_size * h_scale, 0.0, 0.0, font_size, 0.0, rise)
            .concat(self.text_tm)
            .concat(self.gs.ctm);
        if !trm.is_finite() {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Text,
                site: self.text_site(self.code_index),
                reason: "non-finite text rendering matrix".into(),
            })?;
            // Advance still runs — the next glyph's position is known
            // even if this one's isn't.
            self.advance_glyph(font, code, font_size, h_scale, char_spacing, word_spacing);
            return Ok(());
        }
        let origin = trm.transform(0.0, 0.0);
        // Readers place glyphs under a strongly anisotropic text matrix
        // unreliably (Poppler draws a 0.1 × 10 scaled glyph far from
        // where its outline lies): redaction refuses beyond 16:1.
        // Each factor is checked: a CTM can cancel a text matrix's
        // stretch in the product, and readers still draw it distorted.
        let text_space =
            crate::matrix::Matrix::new(font_size * h_scale, 0.0, 0.0, font_size, 0.0, rise)
                .concat(self.text_tm);
        if self.redaction_mode
            && [
                anisotropy(&trm),
                anisotropy(&text_space),
                anisotropy(&self.gs.ctm),
            ]
            .iter()
            .any(|r| *r > 16.0)
        {
            return self.glyph_error(
                code,
                Error::Unsupported {
                    feature: "strongly anisotropic text",
                    detail: "the text matrix stretches one axis over 16 times the other; \
                             readers do not agree where such glyphs are drawn"
                        .into(),
                },
            );
        }
        // A Type 3 glyph is a content stream that may paint anywhere
        // (and draw images); its extent is not evaluated, so it is not
        // estimated either.
        // A Type 3 glyph is a content stream that may paint anywhere.
        // Redaction evaluates the CharProcs it can bound exactly
        // (`type3_glyph_bounds`); the glyph is then taken by that ink
        // united with its advance cell (where extraction places it).
        let mut type3_bounds: Option<(f64, f64, f64, f64)> = None;
        if let Some(t3) = font.as_type3() {
            if !self.redaction_mode {
                return self.glyph_error(
                    code,
                    Error::Unsupported {
                        feature: "Type 3 glyph",
                        detail: "its CharProc may paint anywhere; the extent is not evaluated"
                            .into(),
                    },
                );
            }
            // The CharProc inherits the line state it is shown with
            // (§9.6.4: it runs in the graphics state of the show).
            let s = &self.gs.stroke;
            let inherited = (s.width, s.cap, s.join, s.miter_limit, s.adjust);
            // Keyed by the CharProc object and that state: the bounds
            // depend on nothing else.
            let key = match t3.charproc_entry(code as u8) {
                Some(Object::Ref(r)) => Some((
                    *r,
                    [
                        inherited.0.to_bits(),
                        inherited.1 as u64,
                        inherited.2 as u64,
                        inherited.3.to_bits(),
                        inherited.4 as u64,
                    ],
                )),
                _ => None,
            };
            let glyph = match key.and_then(|k| self.type3_cache.get(&k).cloned()) {
                Some(g) => g,
                None => {
                    let charproc = match t3.charproc(self.doc, code as u8) {
                        Ok(c) => c,
                        Err(e @ Error::LimitExceeded { .. }) => return Err(e),
                        Err(e) => return self.glyph_error(code, e),
                    };
                    // Its ops count against the page's budget, whether
                    // the evaluation succeeds or not.
                    let mut ops = 0;
                    let g = match &charproc {
                        Some((d, raw)) => {
                            let left = self.limits.max_diag_exec_ops.saturating_sub(self.exec_ops);
                            type3_glyph_bounds(
                                self.doc,
                                d,
                                raw,
                                self.limits,
                                inherited,
                                left,
                                &mut ops,
                            )
                        }
                        None => Ok((None, Vec::new())),
                    };
                    self.exec_ops = self.exec_ops.saturating_add(ops.max(1));
                    if self.exec_ops > self.limits.max_diag_exec_ops {
                        return Err(Error::LimitExceeded {
                            limit: "max_diag_exec_ops",
                            max: self.limits.max_diag_exec_ops,
                        });
                    }
                    let g = match g {
                        Ok(b) => Ok(b),
                        Err(e @ Error::LimitExceeded { .. }) => return Err(e),
                        Err(e) => Err(e.to_string()),
                    };
                    if let Some(k) = key {
                        self.type3_cache.insert(k, g.clone());
                    }
                    g
                }
            };
            let (glyph, images) = match glyph {
                Ok(g) => g,
                Err(detail) => {
                    return self.glyph_error(
                        code,
                        Error::Unsupported {
                            feature: "Type 3 glyph",
                            detail,
                        },
                    )
                }
            };
            // Each `Do` must draw an image, resolved as a reader does:
            // against the font's /Resources, else the resources in
            // force.
            if !images.is_empty() {
                let res = t3
                    .resources()
                    .cloned()
                    .unwrap_or_else(|| self.resources.clone());
                for name in &images {
                    let is_image = match self.doc.resolve_resource(&res, "XObject", name) {
                        Ok(Some(Object::Stream { dict, .. })) => {
                            dict.get(b"Subtype".as_slice()).and_then(|s| s.as_name())
                                == Some(b"Image".as_slice())
                        }
                        Err(e @ Error::LimitExceeded { .. }) => return Err(e),
                        _ => false,
                    };
                    if !is_image {
                        return self.glyph_error(
                            code,
                            Error::Unsupported {
                                feature: "Type 3 glyph",
                                detail: "its CharProc draws an XObject that is not an image".into(),
                            },
                        );
                    }
                }
            }
            let to_page = t3.font_matrix().concat(trm);
            // The FontMatrix stretches the glyph too: the same 16:1
            // bound as for the text matrix (a singular one is refused).
            if anisotropy(&to_page) > 16.0 || !to_page.is_finite() {
                return self.glyph_error(
                    code,
                    Error::Unsupported {
                        feature: "strongly anisotropic text",
                        detail: "the Type 3 FontMatrix stretches one axis over 16 times the \
                                 other or is singular"
                            .into(),
                    },
                );
            }
            let w = font.width(code) / 1000.0;
            // The advance cell in text space (from 0.2 em below the
            // baseline to 1 em above), mapped by `trm`: where extraction
            // places the code.
            let mut pts: Vec<(f64, f64)> = [
                (w.min(0.0), -0.2),
                (w.max(0.0), -0.2),
                (w.min(0.0), 1.0),
                (w.max(0.0), 1.0),
            ]
            .iter()
            .map(|p| trm.transform(p.0, p.1))
            .collect();
            if let Some(b) = glyph {
                pts.extend(
                    [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])]
                        .iter()
                        .map(|p| to_page.transform(p.0, p.1)),
                );
            }
            type3_bounds = Some((
                pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
                pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
                pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
                pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
            ));
        }
        // Vertical writing places glyphs by vertical origins and
        // advances this walker does not model.
        if font.vertical() {
            return self.glyph_error(
                code,
                Error::Unsupported {
                    feature: "vertical writing mode",
                    detail: "vertical glyph positions are not evaluated".into(),
                },
            );
        }
        // A non-embedded font drawn with a bundled *substitute* has
        // outlines — but they are the substitute's, not the font the
        // file names. For redaction the real ink extent is unknown, so
        // the glyph is reported as uncertain exactly as a font with no
        // outlines was before substitution existed.
        if let Some(s) = font.substitution() {
            return self.glyph_error(
                code,
                Error::Unsupported {
                    feature: "non-embedded font (substitute outlines)",
                    detail: format!(
                        "/{} is drawn with the bundled {} — its true ink extent is unknown",
                        s.base_font, s.substitute
                    ),
                },
            );
        }
        // Distinguish "the glyph has no outline" (space, .notdef,
        // unresolvable code → a Cell estimate) from "outline lookup
        // failed" (broken font, limit, unsupported → uncertain). An
        // error is never silently swapped for a cell estimate.
        let (bounds, bounds_kind) = match font.glyph_id(code) {
            _ if type3_bounds.is_some() => (type3_bounds.expect("checked"), TextBounds::Cell),
            Ok(gid) => {
                let m = match font.glyph_matrix(gid) {
                    Ok(m) => m,
                    Err(e) => return self.glyph_error(code, e),
                };
                let mut gp = crate::font::GlyphPath::new(m);
                match font.outline(gid, &mut gp) {
                    Ok(true) => match gp.finish() {
                        Some(path) => {
                            let b = path.bounds();
                            // Readers that ignore a TrueType bearing
                            // draw the outline shifted back by it: both.
                            let shift = match font.bearing_shift(gid) {
                                Ok(s) => m.transform(s, 0.0).0 - m.transform(0.0, 0.0).0,
                                Err(e) => return self.glyph_error(code, e),
                            };
                            let (l, r) = (b.left() as f64, b.right() as f64);
                            let (l, r) = (l.min(l - shift), r.max(r - shift));
                            let (t, bo) = (b.top() as f64, b.bottom() as f64);
                            let corners = [
                                trm.transform(l, t),
                                trm.transform(r, bo),
                                trm.transform(l, bo),
                                trm.transform(r, t),
                            ];
                            (
                                (
                                    corners[0]
                                        .0
                                        .min(corners[1].0)
                                        .min(corners[2].0)
                                        .min(corners[3].0),
                                    corners[0]
                                        .1
                                        .min(corners[1].1)
                                        .min(corners[2].1)
                                        .min(corners[3].1),
                                    corners[0]
                                        .0
                                        .max(corners[1].0)
                                        .max(corners[2].0)
                                        .max(corners[3].0),
                                    corners[0]
                                        .1
                                        .max(corners[1].1)
                                        .max(corners[2].1)
                                        .max(corners[3].1),
                                ),
                                TextBounds::Outline,
                            )
                        }
                        // Empty outline path — same as no outline.
                        None => match font
                            .blank_glyph(gid)
                            .and_then(|b| font.bearing_shift(gid).map(|_| b))
                        {
                            Ok(true) => (cell_estimate(&trm), TextBounds::Cell),
                            Ok(false) => {
                                return self.glyph_error(
                                    code,
                                    Error::Unsupported {
                                        feature: "embedded TrueType font",
                                        detail: "a glyph's outline cannot be read".into(),
                                    },
                                )
                            }
                            Err(e) => return self.glyph_error(code, e),
                        },
                    },
                    // No outline → a cell *estimate*, never ink extent
                    // (a TrueType glyph with data that does not outline
                    // is not empty: uncertain).
                    Ok(false) => match font
                        .blank_glyph(gid)
                        .and_then(|b| font.bearing_shift(gid).map(|_| b))
                    {
                        Ok(true) => (cell_estimate(&trm), TextBounds::Cell),
                        Ok(false) => {
                            return self.glyph_error(
                                code,
                                Error::Unsupported {
                                    feature: "embedded TrueType font",
                                    detail: "a glyph's outline cannot be read".into(),
                                },
                            )
                        }
                        Err(e) => return self.glyph_error(code, e),
                    },
                    // Outline lookup failed — do NOT fall back to a
                    // silent estimate: the glyph may paint outside any
                    // cell we invent.
                    Err(e) => return self.glyph_error(code, e),
                }
            }
            // `glyph_id` itself failed — the code is still shown but
            // its ink extent is unknown.
            Err(e) => return self.glyph_error(code, e),
        };
        // A code readers resolve to different glyphs: wherever any of
        // them may draw.
        let (bounds, bounds_kind) = match font.unnamed_glyph_reach(code) {
            Ok(None) => (bounds, bounds_kind),
            Ok(Some(r)) => match font.glyph_matrix(ttf_parser::GlyphId(0)) {
                Ok(m) => {
                    let mut b = bounds;
                    for (x, y) in [(r[0], r[1]), (r[2], r[3]), (r[0], r[3]), (r[2], r[1])] {
                        let (gx, gy) = m.transform(x, y);
                        let (px, py) = trm.transform(gx, gy);
                        b = (b.0.min(px), b.1.min(py), b.2.max(px), b.3.max(py));
                    }
                    (b, TextBounds::Outline)
                }
                Err(e) => return self.glyph_error(code, e),
            },
            Err(e) => return self.glyph_error(code, e),
        };
        // Stroke-mode text (Tr 1, 2, 5, 6) paints a `w`-wide outline
        // outside the glyph's ink bbox — inflate for the stroke reach
        // the way a path stroke does. Clip modes 4–7 are unsupported
        // by the engine (renderer refuses them) and are blockers.
        // A `w` of 0 makes the stroke a device-pixel hairline — its
        // coverage is resolution-dependent and cannot be bounded in
        // user space, so the whole occurrence reports `uncertain`.
        // Fill-only text (Tr 0, 3) is unaffected.
        // A Type 3 glyph paints what its CharProc paints, whatever the
        // mode (its strokes are in `type3_bounds`).
        let is_stroked_text = type3_bounds.is_none()
            && (render_mode == 1 || render_mode == 2 || render_mode == 5 || render_mode == 6);
        let (bounds, bounds_kind) = if render_mode >= 4 {
            self.push_blocker(Blocker {
                site: Some(self.text_site(self.code_index)),
                what: "text clipping mode".into(),
                detail: format!("Tr {render_mode} — text-as-clip is not implemented"),
            })?;
            self.push_uncertain(Uncertain {
                kind: TargetKind::Text,
                site: self.text_site(self.code_index),
                reason: format!("Tr {render_mode} — clip-mode text extent is not implemented"),
            })?;
            (bounds, bounds_kind)
        } else if is_stroked_text && self.gs.stroke.width == 0.0 && !self.redaction_mode {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Text,
                site: self.text_site(self.code_index),
                reason: "hairline text stroke (w=0) — device-resolution dependent \
                         extent cannot be bounded in user space"
                    .into(),
            })?;
            // Still advance below — the *next* glyph's position is
            // determined by the width table, not the bounds.
            self.advance_glyph(font, code, font_size, h_scale, char_spacing, word_spacing);
            return Ok(());
        } else if render_mode == 3 && self.redaction_mode {
            // Invisible text (OCR layers) paints nothing; what places it
            // is where text selection and extraction find it. Its box is
            // the outline's (or cell's) united with a generous cell: the
            // advance widened by 0.15 em each side, 0.5 em below the
            // baseline to 1.2 em above.
            let w = font.width(code) / 1000.0;
            let c = [
                trm.transform(w.min(0.0) - 0.15, -0.5),
                trm.transform(w.max(0.0) + 0.15, -0.5),
                trm.transform(w.min(0.0) - 0.15, 1.2),
                trm.transform(w.max(0.0) + 0.15, 1.2),
            ];
            let mut b = bounds;
            for p in c {
                b.0 = b.0.min(p.0);
                b.1 = b.1.min(p.1);
                b.2 = b.2.max(p.0);
                b.3 = b.3.max(p.1);
            }
            (b, bounds_kind)
        } else if is_stroked_text {
            // The line width is in user space (§9.4.4 / §8.4.3.2), so
            // the stroke reaches past the outline by its reach under the
            // CTM, not under the text matrix (which scales by the size).
            let inflate = stroke_reach(&self.gs.stroke) * ctm_max_scale(&self.gs.ctm);
            let mut b = bounds;
            b.0 -= inflate;
            b.1 -= inflate;
            b.2 += inflate;
            b.3 += inflate;
            (b, bounds_kind)
        } else {
            (bounds, bounds_kind)
        };
        if !bounds.0.is_finite() || !bounds.1.is_finite() {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Text,
                site: self.text_site(self.code_index),
                reason: "non-finite glyph bounds".into(),
            })?;
        } else if self.uncertain_state {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Text,
                site: self.text_site(self.code_index),
                reason: "graphics state was changed by an unhandled construct".into(),
            })?;
        } else if render_mode >= 4 {
            // Already reported as a blocker + uncertain above — do not
            // also emit a normal Target for clip-mode text.
        } else {
            let hits = self.visible_hits(&bounds);
            // A glyph painted with a tiling pattern shows the cell
            // through its outline: removing the glyph leaves the cell,
            // which the walk does not follow — refused where one meets
            // a rect.
            let fills = matches!(render_mode, 0 | 2);
            let strokes = matches!(render_mode, 1 | 2);
            if self.redaction_mode
                && !hits.is_empty()
                && ((fills && self.gs.tiling[0].is_some())
                    || (strokes && self.gs.tiling[1].is_some()))
            {
                return self.glyph_error(
                    code,
                    Error::Unsupported {
                        feature: "text painted with a tiling pattern",
                        detail: "its cell content is not edited".into(),
                    },
                );
            }
            if self.redaction_mode {
                if fills {
                    if let Some(t) = &self.gs.tiling[0] {
                        self.tiling_kept.insert(t.clone());
                    }
                }
                if strokes {
                    if let Some(t) = &self.gs.tiling[1] {
                        self.tiling_kept.insert(t.clone());
                    }
                }
            }
            let (unicode, _via) = crate::text_extract::resolve_unicode(font, code);
            self.bump_reported()?;
            self.targets.push(Target {
                kind: TargetKind::Text,
                site: self.text_site(self.code_index),
                bounds,
                hits,
                detail: TargetDetail::Text {
                    code,
                    unicode,
                    font: font_name,
                    render_mode: render_mode as u8,
                    origin,
                    bounds_kind,
                },
            });
        }
        self.advance_glyph(font, code, font_size, h_scale, char_spacing, word_spacing);
        Ok(())
    }

    /// Where a glyph of a font without its program (`code`, at the
    /// current text position) can be drawn or found, in page space: its
    /// em square grown by an em on every side, its advance cell (as for
    /// invisible text, 0.15 em past the advance), the `/FontBBox` its
    /// font descriptor declares (a reader with the font installed draws
    /// that), all under the text rendering matrix, then grown by the
    /// stroke's reach under the CTM for stroked text. `None` when not
    /// finite, or for text that clips (Tr 4–7: never bounded here).
    fn glyph_box(&self, code: u32) -> Result<Option<(f64, f64, f64, f64)>, Error> {
        let t = &self.gs.text;
        if !(0..=3).contains(&t.render_mode) {
            return Ok(None);
        }
        let trm =
            crate::matrix::Matrix::new(t.font_size * t.h_scale, 0.0, 0.0, t.font_size, 0.0, t.rise)
                .concat(self.text_tm)
                .concat(self.gs.ctm);
        let w = t.font.as_ref().map_or(0.0, |f| f.width(code) / 1000.0);
        let (mut x0, mut y0, mut x1, mut y1) = (-1.0f64, -1.0f64, 2.0f64, 2.0f64);
        x0 = x0.min(w.min(0.0) - 0.15);
        x1 = x1.max(w.max(0.0) + 0.15);
        if let Some(bb) = self.descriptor_font_bbox(&t.font_name)? {
            x0 = x0.min(bb[0]);
            y0 = y0.min(bb[1]);
            x1 = x1.max(bb[2]);
            y1 = y1.max(bb[3]);
        }
        let pts = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| trm.transform(x, y));
        let mut b = (
            pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
            pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
        );
        if matches!(t.render_mode, 1 | 2) {
            let r = stroke_reach(&self.gs.stroke) * ctm_max_scale(&self.gs.ctm);
            b = (b.0 - r, b.1 - r, b.2 + r, b.3 + r);
        }
        Ok([b.0, b.1, b.2, b.3]
            .iter()
            .all(|v| v.is_finite())
            .then_some(b))
    }

    /// The `/FontBBox` (in ems) of the font descriptor of font resource
    /// `name`, when it declares one.
    fn descriptor_font_bbox(&self, name: &[u8]) -> Result<Option<[f64; 4]>, Error> {
        let Some(f) = self.doc.resolve_resource(&self.resources, "Font", name)? else {
            return Ok(None);
        };
        let Some(fd) = f
            .as_dict()
            .and_then(|d| d.get(b"FontDescriptor".as_slice()))
        else {
            return Ok(None);
        };
        let fd = self.doc.deref(fd)?;
        let Some(bb) = fd.as_dict().and_then(|d| d.get(b"FontBBox".as_slice())) else {
            return Ok(None);
        };
        Ok(crate::page::Rect::from_object(&self.doc.deref(bb)?)
            .map(|r| {
                [
                    r.llx / 1000.0,
                    r.lly / 1000.0,
                    r.urx / 1000.0,
                    r.ury / 1000.0,
                ]
            })
            .filter(|b| b.iter().all(|v| v.is_finite())))
    }

    /// Report a glyph-processing failure as `uncertain` — never
    /// silently swap an error for the cell estimate. `LimitExceeded`
    /// is re-raised (it's a resource bound, not a glyph problem);
    /// other errors mean the code *is* shown but its extent is
    /// unknown.
    fn glyph_error(&mut self, code: u32, e: Error) -> Result<(), Error> {
        if matches!(e, Error::LimitExceeded { .. }) {
            return Err(e);
        }
        let unembedded =
            matches!(&e, Error::Unsupported { feature, .. } if feature.starts_with("non-embedded"));
        let far = self.probing_appearance > 0
            && unembedded
            && self
                .glyph_box(code)?
                .is_some_and(|b| hits_for(&b, self.rects).is_empty());
        // `site` says where the glyph is.
        if !far {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Text,
                site: self.text_site(self.code_index),
                reason: format!("a glyph's outline cannot be evaluated: {e}"),
            })?;
        }
        // Still advance — the *next* glyph's origin is determined by
        // the font's width table, which is separate from outlines.
        let (fs, hs, cs, ws) = {
            let t = &self.gs.text;
            (t.font_size, t.h_scale, t.char_spacing, t.word_spacing)
        };
        let font = self.gs.text.font.clone();
        if let Some(f) = font {
            self.advance_glyph(&f, code, fs, hs, cs, ws);
        }
        Ok(())
    }

    /// Advance `text_tm` by the glyph's width — separated so an
    /// unresolvable *extent* never breaks the *next* glyph's origin.
    fn advance_glyph(
        &mut self,
        font: &crate::font::Font,
        code: u32,
        font_size: f64,
        h_scale: f64,
        char_spacing: f64,
        word_spacing: f64,
    ) {
        let w0 = font.width(code);
        let tw = if font.is_space_code(code) {
            word_spacing
        } else {
            0.0
        };
        let tx = ((w0 / 1000.0) * font_size + char_spacing + tw) * h_scale;
        let adv = crate::matrix::Matrix::new(1.0, 0.0, 0.0, 1.0, tx, 0.0);
        self.text_tm = adv.concat(self.text_tm);
    }

    fn do_xobject(&mut self, name: &[u8]) -> Result<(), Error> {
        if self.xobject_invocations >= self.limits.max_xobject_invocations {
            return Err(Error::LimitExceeded {
                limit: "max_xobject_invocations",
                max: self.limits.max_xobject_invocations,
            });
        }
        self.xobject_invocations += 1;
        let entry = self
            .doc
            .resolve_resource_raw(&self.resources, "XObject", name)?
            .ok_or_else(|| {
                Error::Structure(format!(
                    "/XObject /{} is not defined in the current resources",
                    String::from_utf8_lossy(name)
                ))
            })?;
        let entry_ref = entry.as_ref();
        let obj = crate::render::deref_cached(self.doc, &mut self.xobjects, &entry)?;
        let (dict, raw) = obj.as_stream().ok_or_else(|| {
            Error::Structure(format!(
                "/XObject /{} is not a stream",
                String::from_utf8_lossy(name)
            ))
        })?;
        match dict.get(b"Subtype".as_slice()).and_then(|o| o.as_name()) {
            Some(b"Form") => self.do_form(dict, raw, name, entry_ref),
            Some(b"Image") => self.do_image(dict, name, entry_ref),
            Some(other) => {
                self.push_blocker(Blocker {
                    site: Some(self.site()),
                    what: "XObject subtype".into(),
                    detail: format!(
                        "/{} — only /Form and /Image XObjects are diagnosable",
                        String::from_utf8_lossy(other)
                    ),
                })?;
                Ok(())
            }
            None => Err(Error::Structure(format!(
                "/XObject /{} has no /Subtype",
                String::from_utf8_lossy(name)
            ))),
        }
    }

    /// Image `Do`: no decode — record placement bbox, blocking attrs,
    /// and register the stream ref for sharing analysis.
    fn do_image(
        &mut self,
        dict: &Dict,
        name: &[u8],
        entry_ref: Option<IndirectRef>,
    ) -> Result<(), Error> {
        let mut blockers = Vec::new();
        for key in [
            b"Mask".as_slice(),
            b"SMask".as_slice(),
            b"SMaskInData".as_slice(),
            b"OC".as_slice(),
            b"ImageMask".as_slice(),
            b"Interpolate".as_slice(),
            // Alternate versions of the image (§8.9.5.4) and OPI
            // proxies hold the same picture elsewhere.
            b"Alternates".as_slice(),
            b"OPI".as_slice(),
        ] {
            if let Some(v) = dict.get(key) {
                if key == b"SMaskInData" && v.as_i64() == Some(0) {
                    continue;
                }
                // Redaction takes optional content as drawn, and
                // zeroes samples whether or not they are smoothed.
                if (key == b"OC" || key == b"Interpolate") && self.redaction_mode {
                    continue;
                }
                if key == b"ImageMask" && v.as_bool() == Some(false) {
                    continue;
                }
                if key == b"Interpolate" && v.as_bool() == Some(false) {
                    continue;
                }
                // A soft mask redaction edits with the image is no blocker.
                if key == b"SMask" {
                    if let Some(why) =
                        crate::remove_region::soft_mask_blocker(self.doc, v, self.limits)
                    {
                        blockers.push(format!("/SMask ({why})"));
                    }
                    continue;
                }
                blockers.push(format!("/{}", String::from_utf8_lossy(key)));
            }
        }
        // Filters and colour space decide whether the *content* is
        // examinable; a filter we do not decode still diagnoses fine —
        // we never decode anyway — but it limits *editing* options.
        let filters =
            crate::filter::normalize_filters(dict.get(b"Filter".as_slice())).unwrap_or_default();
        if !filters.is_empty() {
            blockers.push(format!(
                "filter {}",
                filters
                    .iter()
                    .map(|f| String::from_utf8_lossy(f).into_owned())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let width = dict
            .get(b"Width".as_slice())
            .and_then(|o| o.as_i64())
            .unwrap_or(0);
        let height = dict
            .get(b"Height".as_slice())
            .and_then(|o| o.as_i64())
            .unwrap_or(0);
        // Unit square under CTM → destination parallelogram's
        // axis-aligned bbox. The *whole* image extent, not the painted
        // pixels — a conservative candidate per spec.
        let corners = [
            self.gs.ctm.transform(0.0, 0.0),
            self.gs.ctm.transform(1.0, 0.0),
            self.gs.ctm.transform(0.0, 1.0),
            self.gs.ctm.transform(1.0, 1.0),
        ];
        let bounds = (
            corners[0]
                .0
                .min(corners[1].0)
                .min(corners[2].0)
                .min(corners[3].0),
            corners[0]
                .1
                .min(corners[1].1)
                .min(corners[2].1)
                .min(corners[3].1),
            corners[0]
                .0
                .max(corners[1].0)
                .max(corners[2].0)
                .max(corners[3].0),
            corners[0]
                .1
                .max(corners[1].1)
                .max(corners[2].1)
                .max(corners[3].1),
        );
        if !bounds.0.is_finite() {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Image,
                site: self.site(),
                reason: "non-finite image placement".into(),
            })?;
        } else {
            let hits = self.visible_hits(&bounds);
            // Redaction: an image mask meeting a rect has its samples
            // there made to paint nothing; painting with a pattern, the
            // pattern's content inside would only be hidden (as a path
            // cut in a pattern).
            if self.redaction_mode
                && !hits.is_empty()
                && image_mask(self.doc, dict)
                && (self.gs.tiling[0].is_some() || self.gs.shading_pat[0].is_some())
            {
                self.push_blocker(Blocker {
                    site: Some(self.site()),
                    what: "image mask".into(),
                    detail: "painted with a pattern, it meets a rect".into(),
                })?;
            }
            self.bump_reported()?;
            self.targets.push(Target {
                kind: TargetKind::Image,
                site: self.site(),
                bounds,
                hits,
                detail: TargetDetail::Image {
                    xobj: entry_ref,
                    name: name.to_vec(),
                    size: (width, height),
                    blockers,
                    ctm: self.gs.ctm,
                },
            });
        }
        if let Some(r) = entry_ref {
            let site = self.site();
            self.site_map
                .entry((r.number, r.generation))
                .or_insert_with(|| ("Image".into(), Vec::new()))
                .1
                .push(site);
        }
        Ok(())
    }

    /// Form `Do`: recurse with the same mechanics as the renderer —
    /// save gs, concat /Matrix, record BBox clip, run under the form's
    /// own /Resources. The invocation itself is a target (its BBox in
    /// page space); inner occurrences report with `form_path` set.
    fn do_form(
        &mut self,
        dict: &Dict,
        raw: &[u8],
        name: &[u8],
        entry_ref: Option<IndirectRef>,
    ) -> Result<(), Error> {
        if self.xobject_depth >= self.limits.max_xobject_depth {
            return Err(Error::LimitExceeded {
                limit: "max_xobject_depth",
                max: self.limits.max_xobject_depth as u64,
            });
        }
        // Blocking attributes that change what's painted.
        for key in [b"Group".as_slice(), b"OC".as_slice(), b"Ref".as_slice()] {
            // Redaction: a group composites the rest the same way; an
            // optional content form is taken as drawn (see
            // `marked_content`).
            if (key == b"Group" || key == b"OC") && self.redaction_mode {
                continue;
            }
            if dict.contains_key(key) {
                self.push_blocker(Blocker {
                    site: Some(self.site()),
                    what: format!("form /{}", String::from_utf8_lossy(key)),
                    detail: match key {
                        b"Group" => "group attributes (e.g. /Transparency) are not implemented",
                        b"OC" => "optional-content membership needs visibility evaluation",
                        _ => "reference XObject imports external content",
                    }
                    .into(),
                })?;
            }
        }
        let bbox = dict
            .get(b"BBox".as_slice())
            .and_then(crate::page::Rect::from_object)
            .ok_or_else(|| Error::Structure("form XObject has no /BBox".into()))?;
        let form_matrix = match dict.get(b"Matrix".as_slice()) {
            None | Some(Object::Null) => crate::matrix::Matrix::IDENTITY,
            Some(o) => matrix_from_array(o)
                .ok_or_else(|| Error::Structure("/Matrix is not a 6-number array".into()))?,
        };
        if !form_matrix.is_finite() {
            return Err(Error::Structure("/Matrix has non-finite values".into()));
        }
        if let Some(r) = entry_ref {
            if self.xobject_stack.contains(&r) {
                return Err(Error::CycleDetected {
                    context: "form XObject recursion",
                });
            }
            self.xobject_stack.push(r);
        }
        let pop_ref = entry_ref.is_some();
        // The invocation is itself a target — its painted extent is
        // the BBox under form_matrix × CTM.
        let corners = [
            (bbox.llx, bbox.lly),
            (bbox.urx, bbox.lly),
            (bbox.llx, bbox.ury),
            (bbox.urx, bbox.ury),
        ]
        .map(|(x, y)| form_matrix.concat(self.gs.ctm).transform(x, y));
        let bounds = (
            corners[0]
                .0
                .min(corners[1].0)
                .min(corners[2].0)
                .min(corners[3].0),
            corners[0]
                .1
                .min(corners[1].1)
                .min(corners[2].1)
                .min(corners[3].1),
            corners[0]
                .0
                .max(corners[1].0)
                .max(corners[2].0)
                .max(corners[3].0),
            corners[0]
                .1
                .max(corners[1].1)
                .max(corners[2].1)
                .max(corners[3].1),
        );
        if !bounds.0.is_finite() {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Form,
                site: self.site(),
                reason: "non-finite form placement".into(),
            })?;
        } else if self.uncertain_state {
            self.push_uncertain(Uncertain {
                kind: TargetKind::Form,
                site: self.site(),
                reason: "graphics state was changed by an unhandled construct".into(),
            })?;
        } else {
            let hits = self.visible_hits(&bounds);
            self.bump_reported()?;
            self.targets.push(Target {
                kind: TargetKind::Form,
                site: self.site(),
                bounds,
                hits,
                detail: TargetDetail::Form {
                    xobj: entry_ref,
                    name: name.to_vec(),
                    bbox: bounds,
                    matrix: [
                        form_matrix.a,
                        form_matrix.b,
                        form_matrix.c,
                        form_matrix.d,
                        form_matrix.e,
                        form_matrix.f,
                    ],
                },
            });
        }
        if let Some(r) = entry_ref {
            let site = self.site();
            self.site_map
                .entry((r.number, r.generation))
                .or_insert_with(|| ("Form".into(), Vec::new()))
                .1
                .push(site);
        }
        // Recurse: save the *whole* graphics state — the form inherits
        // it (§8.10.1: a form runs under the caller's CTM, clip, and
        // gstate) but changes inside it must not leak back. Also save
        // `uncertain_state`: a blocker inside a form makes the *form's*
        // content uncertain but the state returns to the caller's when
        // the form ends, so the outer flag is restored too.
        self.form_path.push(FormFrame {
            name: name.to_vec(),
            xobj: entry_ref,
            op_index: self.op_index,
        });
        let saved_resources = match dict.get(b"Resources".as_slice()) {
            None | Some(Object::Null) => None,
            Some(r) => Some(std::mem::replace(&mut self.resources, r.clone())),
        };
        self.gs_stack.push(self.gs.clone());
        let saved_uncertain = self.uncertain_state;
        // Form space → the caller's user space (/Matrix) → page.
        self.gs.ctm = form_matrix.concat(self.gs.ctm);
        let saved_base = std::mem::replace(&mut self.pattern_base, self.gs.ctm);
        // A shading pattern colour inherited from the caller: some readers
        // place it in this form's space — checked there too.
        if self.redaction_mode {
            for p in self.gs.shading_pat.clone().into_iter().flatten() {
                if let Some(why) = self.pattern_shading_meets(Some(&p))? {
                    self.push_blocker(Blocker {
                        site: Some(self.site()),
                        what: "shading pattern".into(),
                        detail: format!("inherited into a form — {why}"),
                    })?;
                    self.uncertain_state = true;
                }
            }
        }
        {
            let m = self.gs.ctm;
            if !((m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0)) {
                self.gs.clip_exact = false;
            }
        }
        // The form's BBox is its clip in *form space* — record it as
        // the current clip rect mapped to page space.
        self.gs.clip = Some(match self.gs.clip {
            None => bounds,
            Some(c) => (
                c.0.max(bounds.0),
                c.1.max(bounds.1),
                c.2.min(bounds.2),
                c.3.min(bounds.3),
            ),
        });
        let run_result = (|| {
            let decoded = self.doc.decode_stream(dict, raw)?;
            let mut warnings = Vec::new();
            let ops = crate::content::parse_content_stream(
                self.doc,
                &[decoded],
                self.limits,
                self.doc.recovery_mode(),
                &mut warnings,
            )?;
            if self.redaction_mode {
                refuse_raw_cr(&warnings)?;
            }
            for w in warnings {
                self.doc.push_warning(w);
            }
            self.xobject_depth += 1;
            let r = self.run(&ops);
            self.xobject_depth -= 1;
            r
        })();
        if let Some(r) = saved_resources {
            self.resources = r;
        }
        self.gs = self.gs_stack.pop().expect("pushed above");
        self.pattern_base = saved_base;
        self.uncertain_state = saved_uncertain;
        self.form_path.pop();
        if pop_ref {
            self.xobject_stack.pop();
        }
        run_result
    }

    /// DP/BDC properties: `/OC` (optional content) and `/Span
    /// <</ActualText …>>` both change what the content means — record
    /// them as blockers exactly as the renderer refuses them.
    fn marked_content(
        &mut self,
        tag: &[u8],
        properties: &Object,
        sequence: bool,
    ) -> Result<(), Error> {
        let resolved = match properties {
            Object::Name(n) => {
                match self
                    .doc
                    .resolve_resource(&self.resources, "Properties", n)?
                {
                    Some(o) => o,
                    // Any tag's properties may carry replacement text; an
                    // undefined entry carries none (an error only where
                    // its meaning matters: /OC, /Span).
                    None if tag != b"OC" && tag != b"Span" => return Ok(()),
                    None => {
                        return Err(Error::Structure(format!(
                            "marked-content /Properties entry /{} is undefined",
                            String::from_utf8_lossy(n)
                        )))
                    }
                }
            }
            obj @ Object::Dict(_) => obj.clone(),
            _ => return Ok(()),
        };
        let Some(dict) = resolved.as_dict() else {
            if tag != b"OC" && tag != b"Span" {
                return Ok(());
            }
            return Err(Error::Structure(
                "marked-content properties is not a dictionary".into(),
            ));
        };
        // Redaction treats content in an optional content group as
        // drawn, whether a viewer shows it or not: what meets a rect is
        // removed (hidden content too), the rest kept.
        if tag == b"OC" && !self.redaction_mode {
            match crate::optcontent::dict_type(self.doc, dict)?.as_deref() {
                Some(b"OCG") | Some(b"OCMD") => self.push_blocker(Blocker {
                    site: Some(self.site()),
                    what: "optional content (/OC)".into(),
                    detail: "OCG/OCMD membership needs visibility evaluation".into(),
                })?,
                _ => {}
            }
        }
        // Replacement text (§14.9.4) — on any tag, not only /Span —
        // and, for redaction, alternate descriptions and expansions
        // (§14.9.3, §14.9.5) may repeat what the rects remove.
        // Redaction edits a sequence whose properties are written in
        // the content (`BDC` with a dictionary): where anything inside
        // it is edited, the text keys are dropped
        // (`remove_region::strip_edited_spans`). Named properties (the
        // text would stay in the resources) and points stay refused.
        if self.redaction_mode && sequence && matches!(properties, Object::Dict(_)) {
            return Ok(());
        }
        if dict.contains_key(b"ActualText".as_slice()) {
            self.push_blocker(Blocker {
                site: Some(self.site()),
                what: "ActualText".into(),
                detail: "replacement text substitutes the shown characters".into(),
            })?;
        }
        if self.redaction_mode {
            for key in [b"Alt".as_slice(), b"E"] {
                if dict.contains_key(key) {
                    self.push_blocker(Blocker {
                        site: Some(self.site()),
                        what: format!("marked content /{}", String::from_utf8_lossy(key)),
                        detail: "an alternate description or expansion may repeat removed text"
                            .into(),
                    })?;
                }
            }
        }
        Ok(())
    }
}

/// Largest stretch factor of a 2×2 matrix — the upper bound of
/// `‖M·v‖` for a unit `v`, equal to the larger column norm
/// `max(√(a²+c²), √(b²+d²))`. (The true largest singular value is
/// `≥` each column norm and `≤ √2 × max column norm`; taking the
/// column norm itself *can* under-estimate a combined shear+stretch
/// by up to √2, so we scale up by √2 for a provable upper bound.)
/// `sqrt(|det|)` — the geometric mean of the singular values — is
/// *not* conservative: under `10 0 0 0.1` it returns 1 while the
/// actual stretch is 10.
/// The ratio of a 2×2 matrix's singular values (∞ when singular).
fn anisotropy(m: &crate::matrix::Matrix) -> f64 {
    let (a, b, c, d) = (m.a, m.b, m.c, m.d);
    let s = a * a + b * b + c * c + d * d;
    let det = (a * d - b * c).abs();
    let r = (s * s - 4.0 * det * det).max(0.0).sqrt();
    let (big, small) = (((s + r) / 2.0).sqrt(), ((s - r) / 2.0).max(0.0).sqrt());
    if small > 0.0 {
        big / small
    } else {
        f64::INFINITY
    }
}

fn ctm_max_scale(m: &crate::matrix::Matrix) -> f64 {
    let c1 = (m.a * m.a + m.c * m.c).sqrt();
    let c2 = (m.b * m.b + m.d * m.d).sqrt();
    std::f64::consts::SQRT_2 * c1.max(c2)
}

/// How far the stroke outline may extend past a path's construction
/// points, in *user space* — `w/2` for a plain stroke, raised to
/// `miter_limit × w/2` when miter joins are in effect (§8.4.3.4: the
/// miter spike can reach `M` times the half-width at sharp corners).
/// Round and square caps still fit inside `w/2` of the *path end*;
/// miter is the only join that exceeds it.
///
/// `w == 0` never reaches here — a hairline stroke is classified
/// `uncertain` by the caller before extent is computed (its coverage
/// is device-resolution dependent, not boundable in user space).
fn stroke_reach(s: &StrokeState) -> f64 {
    let w = s.width.abs();
    let half = w / 2.0;
    if s.join == 0 {
        // Miter join — the spike reaches `miter_limit × half` when the
        // corner is sharper than the limit.
        let m = if s.miter_limit.is_finite() && s.miter_limit >= 1.0 {
            s.miter_limit
        } else {
            1.0
        };
        half * m
    } else {
        half
    }
}

/// Estimated character cell — origin, one-em advance, one-em ascent
/// mapped through `trm`. Used when a glyph has no outline (space,
/// .notdef): an *estimate* labelled `TextBounds::Cell`, never an ink
/// extent, and *not* the same thing as the advance vector — the cell
/// exists so a space or missing glyph inside the rects still reports.
fn cell_estimate(trm: &crate::matrix::Matrix) -> (f64, f64, f64, f64) {
    let origin = trm.transform(0.0, 0.0);
    // Advance point: same displacement the matrix advance uses.
    let adv = trm.transform(1.0, 0.0);
    let top = trm.transform(0.0, 1.0);
    let xs = [origin.0, adv.0, top.0];
    let ys = [origin.1, adv.1, top.1];
    (
        xs.iter().cloned().fold(f64::INFINITY, f64::min),
        ys.iter().cloned().fold(f64::INFINITY, f64::min),
        xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
        ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
    )
}

/// Which input rects `bounds` overlaps — `hits_for` is the single
/// conservative intersection used for every target kind.
fn hits_for(b: &(f64, f64, f64, f64), rects: &[Rect]) -> Vec<usize> {
    rects
        .iter()
        .enumerate()
        .filter(|(_, r)| intersects(b, r))
        .map(|(i, _)| i)
        .collect()
}

/// Whether `n` names a pattern-type colour space entry in the current
/// resources — pattern fills paint outside the path bounds.
fn is_pattern_name(doc: &Document, resources: &Object, n: &[u8]) -> Result<bool, Error> {
    if n == b"Pattern" {
        return Ok(true);
    }
    let resolved = doc.resolve_resource(resources, "ColorSpace", n)?;
    Ok(matches!(resolved, Some(o) if {
        match &o {
            Object::Name(nn) => nn == b"Pattern",
            Object::Array(a) => a.first().and_then(|x| x.as_name()) == Some(b"Pattern".as_slice()),
            _ => false,
        }
    }))
}

/// Parse a `/Matrix` array into a `Matrix` — shared with `render.rs`'s
/// logic; duplicated here because that helper is private.
fn matrix_from_array(o: &Object) -> Option<crate::matrix::Matrix> {
    let a = o.as_array()?;
    if a.len() != 6 {
        return None;
    }
    let mut v = [0.0f64; 6];
    for (i, item) in a.iter().enumerate() {
        v[i] = item.as_number()?;
    }
    Some(crate::matrix::Matrix::new(
        v[0], v[1], v[2], v[3], v[4], v[5],
    ))
}

use crate::object::Dict;

/// A CharProc object and the line state it is shown with (bits of
/// width, cap, join, miter limit, stroke adjustment).
type Type3Key = (crate::object::IndirectRef, [u64; 5]);

/// A CharProc's [`Type3Glyph`], or why it is refused.
type Type3Bounds = Result<Type3Glyph, String>;

/// A CharProc's glyph-space ink bounds (`None`: it paints nothing) and
/// the XObject names it draws.
type Type3Glyph = (Option<[f64; 4]>, Vec<Vec<u8>>);

/// The glyph-space bounds of everything a Type 3 CharProc paints —
/// `None` when it paints nothing — for `redact`, which accepts the
/// CharProcs it can bound exactly: path construction and painting
/// (fills; strokes grown by their reach — half the width, the miter
/// limit for miter joins, √2 for square caps — under the local CTM's
/// largest stretch), `q`/`Q`/`cm`, line state, colour (not a pattern),
/// clips (which decide nothing in redaction), `d0`/`d1`, flatness,
/// rendering intent, unpropertied marked content, and images — an
/// inline image or an image XObject (`Do`) paints its unit square
/// under the CTM, whatever its samples, masks or filters (the glyph is
/// removed whole, its image never edited). The `Do` names are returned
/// for the caller to check, against the resources in force, that each
/// is an image. Anything else — forms, text, shadings, ExtGState,
/// patterns, marked content with properties, a hairline (`0 w`) stroke —
/// is refused: its extent or the data it carries is not evaluated. The line state
/// starts as `inherited` (width, cap, join, miter limit and stroke
/// adjustment of the show; a stroke under adjustment is refused);
/// the op count is set in `ops_parsed` for the caller's execution
/// budget — when the parse fails, a bound on it (half the decoded
/// length); a CharProc whose bound exceeds `budget_left` is not parsed.
/// An image dictionary's `/ImageMask` (inline `/IM`) may be `true`: it
/// then paints with the colour in force. Resolved through references;
/// anything but an absent or `false` flag counts as a mask.
fn image_mask(doc: &Document, dict: &crate::object::Dict) -> bool {
    [b"ImageMask".as_slice(), b"IM"]
        .iter()
        .any(|k| match dict.get(*k) {
            None => false,
            Some(v) => !matches!(doc.deref(v), Ok(Object::Bool(false))),
        })
}

/// Redaction: content whose literal strings hold an unescaped carriage
/// return is refused — §7.3.4.2 reads one (alone or in CRLF) as a line
/// feed, Poppler and pdf.js keep it, so the glyph codes and the
/// positions after them depend on the reader. So is content with a
/// recovered `BT` inside a text object (R8).
pub(crate) fn refuse_raw_cr(warnings: &[crate::Warning]) -> Result<(), Error> {
    for w in warnings {
        match w {
            crate::Warning::LiteralStringCarriageReturn { strings } => {
                return Err(Error::Unsupported {
                    feature: "redaction of content with an unescaped carriage return in a string",
                    detail: format!(
                        "{strings} literal string(s) — readers differ on whether it is a line \
                         feed (§7.3.4.2), and so on the codes shown and where"
                    ),
                });
            }
            // A recovered nested BT: the walk reads it as the readers
            // do, but the output would carry a construct none writes.
            crate::Warning::RecoveryApplied {
                rule: crate::RecoveryRule::NestedBeginTextResetsMatrices,
                ..
            } => {
                return Err(Error::Unsupported {
                    feature: "redaction of content with a BT inside a text object",
                    detail: "a recovered nested text object (§9.4.1)".into(),
                });
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn type3_glyph_bounds(
    doc: &Document,
    dict: &crate::object::Dict,
    raw: &[u8],
    limits: &Limits,
    inherited: (f64, i64, i64, f64, bool),
    budget_left: u64,
    ops_parsed: &mut u64,
) -> Result<Type3Glyph, Error> {
    use crate::content::Operation as O;
    let refuse = |what: &str| Error::Unsupported {
        feature: "Type 3 glyph",
        detail: format!("its CharProc uses {what}; only paths are evaluated"),
    };
    let decoded = doc.decode_stream(dict, raw)?;
    // An operator takes at least two bytes (itself and a delimiter):
    // half the length bounds the ops a parse of these bytes can do.
    // That bound is charged whatever the parse's outcome, and a stream
    // whose bound exceeds what is left of the budget is not parsed.
    let bound = (decoded.len() as u64).div_ceil(2).max(1);
    *ops_parsed = bound;
    if bound > budget_left {
        return Err(Error::LimitExceeded {
            limit: "max_diag_exec_ops",
            max: limits.max_diag_exec_ops,
        });
    }
    let mut warnings = Vec::new();
    let ops = crate::content::parse_content_stream(doc, &[decoded], limits, false, &mut warnings)?;
    *ops_parsed = ops.len() as u64;
    #[derive(Clone)]
    struct Gs {
        ctm: crate::matrix::Matrix,
        w: f64,
        cap: i64,
        join: i64,
        miter: f64,
    }
    let mut gs = Gs {
        ctm: crate::matrix::Matrix::IDENTITY,
        w: inherited.0,
        cap: inherited.1,
        join: inherited.2,
        miter: inherited.3,
    };
    let mut stack: Vec<Gs> = Vec::new();
    let mut path: Option<[f64; 4]> = None;
    let mut out: Option<[f64; 4]> = None;
    let mut images: Vec<Vec<u8>> = Vec::new();
    let add = |b: &mut Option<[f64; 4]>, p: (f64, f64)| {
        *b = Some(match *b {
            None => [p.0, p.1, p.0, p.1],
            Some(c) => [c[0].min(p.0), c[1].min(p.1), c[2].max(p.0), c[3].max(p.1)],
        });
    };
    for op in &ops {
        match op {
            O::SaveState => {
                if stack.len() >= limits.max_gsave_depth {
                    return Err(Error::LimitExceeded {
                        limit: "max_gsave_depth",
                        max: limits.max_gsave_depth as u64,
                    });
                }
                stack.push(gs.clone());
            }
            O::RestoreState => {
                gs = stack
                    .pop()
                    .ok_or_else(|| Error::Structure("Q without matching q".into()))?;
            }
            O::ConcatMatrix(m) => {
                if !m.is_finite() {
                    return Err(Error::Structure("non-finite cm operands".into()));
                }
                gs.ctm = m.concat(gs.ctm);
            }
            O::SetLineWidth(w) => gs.w = *w,
            O::SetLineCap(c) => gs.cap = *c,
            O::SetLineJoin(j) => gs.join = *j,
            O::SetMiterLimit(m) => gs.miter = *m,
            O::SetDash { .. }
            | O::SetFlatness(_)
            | O::SetRenderingIntent(_)
            | O::Type3SetWidth { .. }
            | O::Type3SetWidthAndBox { .. }
            | O::SetGrayStroke(_)
            | O::SetGrayFill(_)
            | O::SetRgbStroke(..)
            | O::SetRgbFill(..)
            | O::SetCmykStroke(..)
            | O::SetCmykFill(..)
            | O::MarkedContentPoint(_)
            | O::BeginMarkedContent(_)
            | O::EndMarkedContent => {}
            O::SetColorSpaceStroke(n) | O::SetColorSpaceFill(n) => {
                if n.as_slice() == b"Pattern"
                    || !matches!(n.as_slice(), b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK")
                {
                    return Err(refuse("a colour space other than a device space"));
                }
            }
            O::SetColorStroke(v) | O::SetColorFill(v) => {
                if v.iter()
                    .any(|o| !matches!(o, Object::Integer(_) | Object::Real(_)))
                {
                    return Err(refuse("a pattern colour"));
                }
            }
            O::MoveTo(x, y) | O::LineTo(x, y) => add(&mut path, gs.ctm.transform(*x, *y)),
            O::CurveTo(a, b, c, d, e, f) => {
                for (x, y) in [(*a, *b), (*c, *d), (*e, *f)] {
                    add(&mut path, gs.ctm.transform(x, y));
                }
            }
            O::CurveToV(a, b, c, d) | O::CurveToY(a, b, c, d) => {
                for (x, y) in [(*a, *b), (*c, *d)] {
                    add(&mut path, gs.ctm.transform(x, y));
                }
            }
            O::Rectangle(x, y, w, h) => {
                for (px, py) in [(*x, *y), (*x + *w, *y), (*x, *y + *h), (*x + *w, *y + *h)] {
                    add(&mut path, gs.ctm.transform(px, py));
                }
            }
            O::ClosePath | O::Clip | O::ClipEvenOdd => {}
            // An inline image's end is not read alike by every reader
            // (see `DiagWalker::run`): its glyph is not evaluated.
            O::InlineImage { .. } => {
                return Err(Error::Unsupported {
                    feature: "Type 3 glyph",
                    detail: "its CharProc draws an inline image".into(),
                })
            }
            O::Do(_) => {
                if let O::Do(n) = op {
                    images.push(n.clone());
                }
                for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                    add(&mut out, gs.ctm.transform(x, y));
                }
            }
            O::EndPath => path = None,
            O::Fill | O::FillEvenOdd => {
                if let Some(b) = path.take() {
                    add(&mut out, (b[0], b[1]));
                    add(&mut out, (b[2], b[3]));
                }
            }
            O::Stroke
            | O::CloseAndStroke
            | O::FillAndStroke
            | O::FillAndStrokeEvenOdd
            | O::CloseFillAndStroke
            | O::CloseFillAndStrokeEvenOdd => {
                // A hairline (`0 w`) is its centreline; stroke
                // adjustment moves ink at device-pixel scale only.
                if !(gs.w.is_finite() && gs.w >= 0.0) {
                    return Err(refuse("a non-finite stroke"));
                }
                let miter = if gs.join == 0 && gs.miter.is_finite() {
                    gs.miter.max(1.0)
                } else {
                    1.0
                };
                let r = gs.w / 2.0 * miter.max(std::f64::consts::SQRT_2) * ctm_max_scale(&gs.ctm);
                if let Some(b) = path.take() {
                    add(&mut out, (b[0] - r, b[1] - r));
                    add(&mut out, (b[2] + r, b[3] + r));
                }
            }
            other => return Err(refuse(other.name())),
        }
    }
    if out.is_some_and(|b| !b.iter().all(|v| v.is_finite())) {
        return Err(Error::Structure("non-finite Type 3 glyph bounds".into()));
    }
    Ok((out, images))
}

#[cfg(test)]
mod tests {
    //! Unit tests for the diagnosis helpers — the CLI path is covered
    //! by `tests/cli_preflight.rs`; here we pin the geometry and the
    //! rect-validation rules that the caller-visible contract rests
    //! on, plus the conservative bbox intersection.
    use super::*;

    /// A minimal 1-page PDF exposing one text glyph (KasaneTest.ttf)
    /// — the same TTF fixture `text_basic.pdf` uses, so the outline
    /// bounds are deterministic.
    /// Build the single-page TrueType fixture — `text_body` is the
    /// raw `/Contents` stream (defaults to `(A) Tj` at 24pt).
    fn one_glyph_pdf_with(text_body: &[u8]) -> Vec<u8> {
        let font_bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/KasaneTest.ttf"
        ))
        .unwrap();
        // Same recipe as make_fixtures.py's text_basic.
        let mut parts: Vec<Vec<u8>> = vec![b"%PDF-1.4\n".to_vec()];
        let mut offs: Vec<(u32, usize)> = Vec::new();
        macro_rules! push {
            ($n:expr, $body:expr) => {{
                offs.push(($n, parts.iter().map(|p| p.len()).sum()));
                parts.push(format!("{} 0 obj\n", $n).into_bytes());
                parts.push(($body as &[u8]).to_vec());
                parts.push(b"\nendobj\n".to_vec());
            }};
        }
        push!(1, b"<< /Type /Catalog /Pages 2 0 R >>");
        push!(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        push!(
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
              /Resources << /Font << /F1 4 0 R >> >> /Contents 9 0 R >>"
        );
        // Same widths table as the fixture: 224 entries (32..=255),
        // all 600 except space (250) — 'A' maps to 600 by index 33.
        let widths = {
            let mut w = [600u32; 224];
            w[0] = 250;
            let s = w
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            format!("[{s}]").into_bytes()
        };
        let mut font_dict = b"<< /Type /Font /Subtype /TrueType /BaseFont /KasaneTest \
              /FirstChar 32 /LastChar 255 /Widths "
            .to_vec();
        font_dict.extend_from_slice(&widths);
        font_dict.extend_from_slice(b" /FontDescriptor 5 0 R /Encoding /WinAnsiEncoding >>");
        push!(4, &font_dict);
        push!(
            5,
            b"<< /Type /FontDescriptor /FontName /KasaneTest /Flags 32 \
              /FontBBox [-100 -300 1200 1000] /ItalicAngle 0 /Ascent 800 \
              /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 6 0 R >>"
        );
        // The font stream — flate-compressed like the fixture.
        let enc = {
            use std::io::Write;
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&font_bytes).unwrap();
            e.finish().unwrap()
        };
        let mut fs = format!(
            "<< /Length {} /Filter /FlateDecode /Length1 {} >>\nstream\n",
            enc.len(),
            font_bytes.len()
        )
        .into_bytes();
        fs.extend_from_slice(&enc);
        fs.extend_from_slice(b"\nendstream");
        push!(6, &fs);
        let body = text_body;
        let mut sb = format!("<< /Length {} >>\nstream\n", body.len()).into_bytes();
        sb.extend_from_slice(body);
        sb.extend_from_slice(b"\nendstream");
        push!(9, &sb);
        let xref: usize = parts.iter().map(|p| p.len()).sum();
        parts.push(b"xref\n0 10\n0000000000 65535 f \n".to_vec());
        for n in 1..10u32 {
            if let Some((_, o)) = offs.iter().find(|(on, _)| *on == n) {
                parts.push(format!("{o:010} 00000 n \n").into_bytes());
            } else {
                parts.push(b"0000000000 00000 f \n".to_vec());
            }
        }
        parts.push(b"trailer\n<< /Size 10 /Root 1 0 R >>\n".to_vec());
        parts.push(format!("startxref\n{xref}\n%%EOF\n").into_bytes());
        parts.concat()
    }

    fn one_glyph_pdf() -> Vec<u8> {
        one_glyph_pdf_with(b"BT /F1 24 Tf 20 60 Td (A) Tj ET\n")
    }

    /// Same fixture with `(ABC) Tj` — three codes in one string.
    fn three_glyph_pdf() -> Vec<u8> {
        one_glyph_pdf_with(b"BT /F1 24 Tf 20 60 Td (ABC) Tj ET\n")
    }

    /// A Type0/Identity-H composite-font page — the codes are 2-byte
    /// (`<0041 0042>` shows CIDs 0x41 and 0x42). `code_index` counts
    /// *codes*, not bytes — two codes, indices 0 and 1.
    fn composite_pdf() -> Vec<u8> {
        let ttf = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/KasaneTest.ttf"
        ))
        .unwrap();
        let mut parts: Vec<Vec<u8>> = vec![b"%PDF-1.4\n".to_vec()];
        let mut offs: Vec<(u32, usize)> = Vec::new();
        macro_rules! push {
            ($n:expr, $body:expr) => {{
                offs.push(($n, parts.iter().map(|p| p.len()).sum()));
                parts.push(format!("{} 0 obj\n", $n).into_bytes());
                parts.push(($body as &[u8]).to_vec());
                parts.push(b"\nendobj\n".to_vec());
            }};
        }
        push!(1, b"<< /Type /Catalog /Pages 2 0 R >>");
        push!(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        push!(
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
              /Resources << /Font << /F1 4 0 R >> >> /Contents 9 0 R >>"
        );
        push!(
            4,
            b"<< /Type /Font /Subtype /Type0 /BaseFont /KasaneTest \
              /Encoding /Identity-H /DescendantFonts [5 0 R] >>"
        );
        push!(
            5,
            b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /KasaneTest \
              /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
              /FontDescriptor 6 0 R /CIDToGIDMap /Identity /DW 600 >>"
        );
        push!(
            6,
            b"<< /Type /FontDescriptor /FontName /KasaneTest /Flags 4 \
              /FontBBox [0 -200 600 800] /ItalicAngle 0 /Ascent 800 \
              /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>"
        );
        let enc = {
            use std::io::Write;
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&ttf).unwrap();
            e.finish().unwrap()
        };
        let mut fs = format!(
            "<< /Length {} /Filter /FlateDecode /Length1 {} >>\nstream\n",
            enc.len(),
            ttf.len()
        )
        .into_bytes();
        fs.extend_from_slice(&enc);
        fs.extend_from_slice(b"\nendstream");
        push!(7, &fs);
        // <0041 0042> — two 2-byte codes, CIDs 65 and 66.
        let body = b"BT /F1 24 Tf 20 60 Td <0041 0042> Tj ET\n";
        let mut sb = format!("<< /Length {} >>\nstream\n", body.len()).into_bytes();
        sb.extend_from_slice(body);
        sb.extend_from_slice(b"\nendstream");
        push!(9, &sb);
        let xref: usize = parts.iter().map(|p| p.len()).sum();
        parts.push(b"xref\n0 10\n0000000000 65535 f \n".to_vec());
        for n in 1..10u32 {
            if let Some((_, o)) = offs.iter().find(|(on, _)| *on == n) {
                parts.push(format!("{o:010} 00000 n \n").into_bytes());
            } else {
                parts.push(b"0000000000 00000 f \n".to_vec());
            }
        }
        parts.push(b"trailer\n<< /Size 10 /Root 1 0 R >>\n".to_vec());
        parts.push(format!("startxref\n{xref}\n%%EOF\n").into_bytes());
        parts.concat()
    }

    #[test]
    fn rect_validation_rules() {
        // Zero-size and reversed rects are refused — a rect is never
        // silently normalised or shrunk.
        for (llx, lly, urx, ury) in [
            (10.0, 10.0, 10.0, 20.0),  // zero width
            (10.0, 10.0, 20.0, 10.0),  // zero height
            (50.0, 0.0, 10.0, 10.0),   // llx > urx
            (0.0, 50.0, 10.0, 10.0),   // lly > ury
            (0.0, 0.0, f64::NAN, 10.), // non-finite
            (0.0, 0.0, f64::INFINITY, 10.),
        ] {
            assert!(
                check_rect(0, llx, lly, urx, ury).is_err(),
                "rect [{llx},{lly},{urx},{ury}] must be refused"
            );
        }
        assert!(check_rect(0, 0.0, 0.0, 10.0, 10.0).is_ok());
    }

    #[test]
    fn empty_rects_is_an_error() {
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf()).unwrap();
        let e = diagnose_redaction(&doc, 0, &[], &Limits::default()).unwrap_err();
        assert!(e.to_string().contains("--rect"), "{e}");
    }

    #[test]
    fn glyph_outline_bounds_are_exact() {
        // The same 'A' glyph text_basic.pdf extracts: origin (20,60),
        // advance 14.4, bounds [21.2,60,35.6,76.8] at size 24 — the
        // ink sits 1.2 right of the origin because KasaneTest's hmtx
        // lsb (50 units) exceeds the glyf xMin (0) and the outline is
        // placed at the bearing, as FreeType/Acrobat do.
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf()).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(15.0, 55.0, 40.0, 80.0)], &Limits::default()).unwrap();
        assert_eq!(d.targets.len(), 1, "{:?}", d.targets);
        let t = &d.targets[0];
        assert_eq!(t.kind, TargetKind::Text);
        assert_eq!(t.hits, vec![0]);
        match &t.detail {
            TargetDetail::Text {
                code,
                origin,
                bounds_kind,
                ..
            } => {
                assert_eq!(*code, 0x41);
                assert!((origin.0 - 20.0).abs() < 0.5);
                assert!((origin.1 - 60.0).abs() < 0.5);
                assert_eq!(*bounds_kind, TextBounds::Outline);
            }
            _ => panic!("expected text detail"),
        }
        // Ink extent matches the extract path's bounds.
        assert!((t.bounds.2 - 35.6).abs() < 0.5, "{:?}", t.bounds);
        // A rect *outside* the glyph reports no hits — and the target
        // still lists so callers see the whole picture.
        let miss = diagnose_redaction(&doc, 0, &[(100.0, 100.0, 150.0, 150.0)], &Limits::default())
            .unwrap();
        assert_eq!(miss.targets.len(), 1);
        assert!(miss.targets[0].hits.is_empty());
    }

    #[test]
    fn edge_touching_counts_as_hit() {
        // A rect touching the glyph's ink boundary is a hit —
        // conservative: stroke outlines and estimates mean the real
        // coverage may reach inside.
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf()).unwrap();
        let d = diagnose_redaction(
            &doc,
            0,
            &[(34.4, 60.0, 60.0, 80.0)], // left edge == glyph right edge
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(d.targets[0].hits, vec![0]);
    }

    #[test]
    fn incomplete_is_not_targets_empty() {
        // Unsupported font → the walk stops mid-stream. `targets`
        // stays empty *and* `incomplete` explains why — callers must
        // not read "no targets" as "nothing to redact".
        let mut parts: Vec<Vec<u8>> = vec![b"%PDF-1.4\n".to_vec()];
        let mut offs: Vec<(u32, usize)> = Vec::new();
        let mut push = |n: u32, body: &[u8]| {
            offs.push((n, parts.iter().map(|p| p.len()).sum()));
            parts.push(format!("{n} 0 obj\n").into_bytes());
            parts.push(body.to_vec());
            parts.push(b"\nendobj\n".to_vec());
        };
        push(1, b"<< /Type /Catalog /Pages 2 0 R >>");
        push(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        push(
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
              /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        );
        push(4, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
        push(
            5,
            b"<< /Length 34 >>\nstream\nBT /F1 12 Tf 10 10 Td (Hi) Tj ET\nendstream",
        );
        let xref: usize = parts.iter().map(|p| p.len()).sum();
        parts.push(b"xref\n0 6\n0000000000 65535 f \n".to_vec());
        for n in 1..6u32 {
            if let Some((_, o)) = offs.iter().find(|(on, _)| *on == n) {
                parts.push(format!("{o:010} 00000 n \n").into_bytes());
            }
        }
        parts.push(b"trailer\n<< /Size 6 /Root 1 0 R >>\n".to_vec());
        parts.push(format!("startxref\n{xref}\n%%EOF\n").into_bytes());
        let doc = crate::document::Document::from_bytes(&parts.concat()).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        // A non-embedded Type1 font *loads* (metrics only) but its
        // outline call refuses → each glyph becomes an `uncertain`
        // entry, not a certain target. `targets` stays empty — the
        // caller still must not read that as "nothing to redact".
        assert!(d.targets.is_empty(), "no certain targets expected");
        assert!(
            !d.uncertain.is_empty(),
            "non-embedded Type1 → uncertain glyphs expected"
        );
    }

    #[test]
    fn shared_scope_reports_single_page() {
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf()).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        assert_eq!(d.shared_scope.pages_total, 1);
        assert!(!d.shared_scope.truncated);
        // A single-page doc can't have cross-page sharing.
        assert!(d.shared.is_empty());
    }

    // ---- reproduction tests — these pin bugs found in the
    // first implementation and must FAIL on the pre-fix code.
    // -------------------------------------------------------------

    /// Build a single-page PDF whose `/Contents` is `body` (raw op
    /// bytes) and `/Resources` is `resources` (raw dict bytes, e.g.
    /// `<< /XObject << /F1 5 0 R >> >>`). `extra` adds further
    /// indirect objects after the four fixed ones.
    fn page_pdf(body: &[u8], resources: &[u8], extra: &[(u32, &[u8])]) -> Vec<u8> {
        let mut parts: Vec<Vec<u8>> = vec![b"%PDF-1.4\n".to_vec()];
        let mut offs: Vec<(u32, usize)> = Vec::new();
        macro_rules! push {
            ($n:expr, $body:expr) => {{
                offs.push(($n, parts.iter().map(|p| p.len()).sum()));
                parts.push(format!("{} 0 obj\n", $n).into_bytes());
                parts.push(($body as &[u8]).to_vec());
                parts.push(b"\nendobj\n".to_vec());
            }};
        }
        push!(1, b"<< /Type /Catalog /Pages 2 0 R >>");
        push!(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        let mut page_dict =
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 500] /Resources ".to_vec();
        page_dict.extend_from_slice(resources);
        page_dict.extend_from_slice(b" /Contents 4 0 R >>");
        push!(3, &page_dict);
        let mut sb = format!("<< /Length {} >>\nstream\n", body.len()).into_bytes();
        sb.extend_from_slice(body);
        sb.extend_from_slice(b"\nendstream");
        push!(4, &sb);
        for (n, b) in extra {
            push!(*n, *b);
        }
        let xref: usize = parts.iter().map(|p| p.len()).sum();
        let count = 4 + extra.len() as u32 + 1;
        parts.push(format!("xref\n0 {count}\n0000000000 65535 f \n").into_bytes());
        for n in 1..count {
            if let Some((_, o)) = offs.iter().find(|(on, _)| *on == n) {
                parts.push(format!("{o:010} 00000 n \n").into_bytes());
            } else {
                parts.push(b"0000000000 00000 f \n".to_vec());
            }
        }
        parts.push(format!("trailer\n<< /Size {count} /Root 1 0 R >>\n").into_bytes());
        parts.push(format!("startxref\n{xref}\n%%EOF\n").into_bytes());
        parts.concat()
    }

    #[test]
    fn nonuniform_ctm_stroke_extent_is_not_underestimated() {
        // A 4-unit line at (10,10)–(14,10) stroked at w=2 under
        // `10 0 0 0.1`: the path bbox is [100,1,140,1] and the stroke
        // extends ~1 pt × scale-10 horizontally — sqrt(|det|)=1 would
        // only inflate by 1. A rect inside the *extended* zone must
        // hit: conservative bounds must cover the real reach.
        let pdf = page_pdf(
            b"q\n10 0 0 0.1 0 0 cm\n2 w\n10 10 m 14 10 l S\nQ\n",
            b"<< >>",
            &[],
        );
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d = diagnose_redaction(&doc, 0, &[(88.0, 0.0, 95.0, 5.0)], &Limits::default()).unwrap();
        let path = d
            .targets
            .iter()
            .find(|t| t.kind == TargetKind::Path)
            .expect("a path target");
        assert!(
            !path.hits.is_empty(),
            "stroke extent under 10×/0.1× CTM must not be under-reported: bounds {:?}",
            path.bounds
        );
    }

    #[test]
    fn q_restores_line_width() {
        // Outer w=1 with *bevel* joins (j=1) so the reach is w/2 = 0.5;
        // inner q/Q sets w=10. The second S after Q must inflate by
        // 0.5, not 5 — the rect only covers the wrong-zone.
        // (`j 1` disables miter, which would legitimately reach 5.)
        let pdf = page_pdf(
            b"1 j\n1 w\nq\n10 w\n10 10 m 20 10 l S\nQ\n10 20 m 20 20 l S\n",
            b"<< >>",
            &[],
        );
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(10.0, 15.0, 20.0, 17.0)], &Limits::default()).unwrap();
        let second = d
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Path)
            .nth(1)
            .expect("two path targets");
        assert!(
            second.hits.is_empty(),
            "Q must restore line width — second stroke inflated by 5, not 0.5: {:?}",
            second.bounds
        );
    }

    #[test]
    fn miter_join_extends_stroke_beyond_half_width() {
        // A miter join (default j=0) with the default miter limit 10
        // may extend up to 10× w/2 at a sharp corner — the diagnosis
        // must count it. A rect placed only inside the miter's reach
        // (past the line endpoints) must hit.
        let pdf = page_pdf(b"4 w\n10 10 m 20 10 l 11 10.1 l S\n", b"<< >>", &[]);
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        // The V at (20,10)→(11,10.1) is nearly flat — its miter spike
        // reaches far past the path bbox. Reach is up to 4/2 × 10 = 20
        // in user space (CTM is identity).
        let d =
            diagnose_redaction(&doc, 0, &[(40.0, 9.0, 45.0, 11.0)], &Limits::default()).unwrap();
        let path = d
            .targets
            .iter()
            .find(|t| t.kind == TargetKind::Path)
            .expect("a path target");
        assert!(
            !path.hits.is_empty(),
            "miter reach (10× w/2) must be in the bounds: {:?}",
            path.bounds
        );
    }

    #[test]
    fn form_state_does_not_leak() {
        // The form sets w=20; if it leaks the page-level S inflates
        // by its reach. With bevel joins at the page level (j=1 →
        // reach = w/2), a leaked w=20 reaches 10 while the correct
        // w=1 reaches 0.5 — the rect covers only the wrong zone.
        let pdf = page_pdf(
            b"1 j\n1 w\nq /Fm1 Do Q\n10 100 m 20 100 l S\n",
            b"<< /XObject << /Fm1 5 0 R >> >>",
            &[(
                5,
                b"<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] \
                  /Length 16 >>\nstream\n20 w\n0 0 10 10 re S\nendstream",
            )],
        );
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(10.0, 95.0, 20.0, 97.0)], &Limits::default()).unwrap();
        let outer = d
            .targets
            .iter()
            .rfind(|t| t.kind == TargetKind::Path && t.site.form_path.is_empty())
            .expect("a page-level path target");
        assert!(
            outer.hits.is_empty(),
            "form's w=20 must not leak to page level: {:?}",
            outer.bounds
        );
    }

    #[test]
    fn same_form_twice_has_distinct_sites() {
        let pdf = page_pdf(
            b"q 1 0 0 1 100 100 cm /F1 Do Q\nq 1 0 0 1 200 200 cm /F2 Do Q\n",
            b"<< /XObject << /F1 5 0 R /F2 5 0 R >> >>",
            &[(
                5,
                b"<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] \
                  /Length 16 >>\nstream\n0 0 10 10 re f\nendstream",
            )],
        );
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 500.0, 500.0)], &Limits::default()).unwrap();
        let forms: Vec<_> = d
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Form)
            .collect();
        assert_eq!(forms.len(), 2, "{:?}", d.targets);
        // The Do ops sit at different positions — sites must differ.
        assert_ne!(forms[0].site.op_index, forms[1].site.op_index);
        // Each call's inner path must report *which* call it came
        // from — (name, ref) alone can't tell F1-5R from F2-5R.
        let inner: Vec<_> = d
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Path && !t.site.form_path.is_empty())
            .collect();
        assert_eq!(inner.len(), 2);
        assert_ne!(
            format!("{:?}", inner[0].site.form_path),
            format!("{:?}", inner[1].site.form_path),
            "inner sites of two calls to the same form must differ"
        );
    }

    #[test]
    fn unhandled_gs_makes_following_positions_uncertain() {
        // An `gs` op names an ExtGState we can't interpret — it may
        // set the line width, so any stroke after it has unknown
        // reach. The following S must land in `uncertain`, not
        // `targets`, until `Q` restores known state.
        let pdf = page_pdf(
            b"q /GS1 gs 10 10 m 20 10 l S Q\n10 20 m 20 20 l S\n",
            b"<< /ExtGState << /GS1 << /LW 50 >> >> >>",
            &[],
        );
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 500.0, 500.0)], &Limits::default()).unwrap();
        // The S inside the tainted q…Q must be uncertain — its stroke
        // width is whatever /GS1 sets (50, but we can't assume).
        assert!(
            d.uncertain.iter().any(|u| u.kind == TargetKind::Path),
            "S after unhandled gs must be uncertain: {:?}",
            d
        );
        // The S *after* Q runs under restored state — it must be a
        // normal target again.
        assert!(
            d.targets
                .iter()
                .any(|t| t.kind == TargetKind::Path && t.site.op_index > 4),
            "S after Q restores certain state: {:?}",
            d.targets
        );
    }

    #[test]
    fn tj_codes_have_distinct_positions() {
        // '(ABC) Tj' shows three glyphs from one op — each must carry
        // its own `code_index` so 'A' 'B' 'C' are three sites, not one.
        let doc = crate::document::Document::from_bytes(&three_glyph_pdf()).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        let texts: Vec<_> = d
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Text)
            .collect();
        assert_eq!(texts.len(), 3, "expected 3 text targets: {:?}", d.targets);
        // Same op_index for all three, distinct code_index.
        assert!(texts
            .iter()
            .all(|t| t.site.op_index == texts[0].site.op_index));
        let idx: Vec<_> = texts.iter().map(|t| t.site.code_index).collect();
        assert_eq!(idx, vec![Some(0), Some(1), Some(2)]);
    }

    #[test]
    fn stroke_mode_text_is_inflated() {
        // `Tr 1` (stroke only) + a wide line — the glyph's ink bbox
        // doesn't cover the stroke reach, so the reported bounds must
        // extend past it. With bevel join the reach is w/2 × trm-scale.
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf_with(
            b"BT /F1 24 Tf 20 60 Td 1 j 4 w 1 Tr (A) Tj ET\n",
        ))
        .unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        let text = d
            .targets
            .iter()
            .find(|t| t.kind == TargetKind::Text)
            .expect("a text target");
        if let TargetDetail::Text {
            bounds_kind,
            origin,
            ..
        } = &text.detail
        {
            // Outline bounds expanded by stroke reach — larger than
            // the pure-outline bbox the same glyph reports at Tr 0.
            assert_eq!(
                *bounds_kind,
                crate::redact_diag::TextBounds::Outline,
                "outline + stroke reach"
            );
            // A 4pt stroke under 24pt font, CTM identity → reach =
            // 4/2 × √2 × max_scale(trm) ≈ 2.83 × 24 ≈ 68pt in user
            // space — the inflated bbox extends well left of the
            // glyph's origin at x=20.
            assert!(
                text.bounds.0 < origin.0,
                "stroke reach must extend bounds past origin: {:?}",
                text.bounds
            );
        } else {
            panic!("expected Text detail");
        }
    }

    #[test]
    fn text_codes_limit_stops_walk_as_incomplete() {
        // A string longer than `max_text_codes` stops the walk with
        // `incomplete` — the limit is enforced, but the walk's partial
        // results are returned marked incomplete, not a hard error
        // (a LimitExceeded mid-stream is a *stopped* walk, not a
        // failed diagnosis).
        let bytes = three_glyph_pdf(); // "ABC" → 3 codes
        let doc = crate::document::Document::from_bytes(&bytes).unwrap();
        let limits = Limits {
            max_text_codes: 2,
            ..Default::default()
        };
        let d = diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &limits).unwrap();
        assert!(
            d.incomplete.is_some(),
            "max_text_codes must mark the diagnosis incomplete: {:?}",
            d.incomplete
        );
        // And the two completed glyphs are still reported — the
        // walk stopped at code 2, never silently dropped the rest.
        assert_eq!(
            d.targets
                .iter()
                .filter(|t| t.kind == TargetKind::Text)
                .count(),
            2
        );
    }

    // ---- reproduction tests — pin hairline and TJ-position
    // bugs. These FAIL on the pre-fix code.
    // --------------------------------------------------------------

    /// A `w`-0 stroke is a device-pixel hairline — its coverage is
    /// DPI-dependent and cannot be bounded in user space, so it must
    /// not report as a certain target.
    #[test]
    fn zero_width_stroke_is_uncertain_not_a_target() {
        let pdf = page_pdf(b"0 w\n10 10 m 20 10 l S\n", b"<< >>", &[]);
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 500.0, 500.0)], &Limits::default()).unwrap();
        // The hairline must not be a certain `Target` — it is
        // `uncertain` with a reason naming the device dependency.
        assert!(
            d.targets.iter().all(|t| t.kind != TargetKind::Path || {
                if let TargetDetail::Path { stroked, .. } = &t.detail {
                    !*stroked || {
                        // A *stroked* path at w=0 must not be a
                        // certain target — non-stroked ones are
                        // unaffected.
                        false
                    }
                } else {
                    true
                }
            }),
            "w=0 stroke must not be a certain target: {:?}",
            d.targets
        );
        assert!(
            d.uncertain
                .iter()
                .any(|u| u.kind == TargetKind::Path && u.reason.contains("hairline")),
            "w=0 stroke must be uncertain: {:?}",
            d.uncertain
        );
    }

    /// A fill-only path (`f`) with `w=0` must stay a normal target —
    /// the stroke width does not change a fill's bounds.
    #[test]
    fn fill_only_path_at_zero_width_stays_certain() {
        let pdf = page_pdf(b"0 w\n10 10 20 20 re f\n", b"<< >>", &[]);
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 500.0, 500.0)], &Limits::default()).unwrap();
        assert!(
            d.targets.iter().any(|t| t.kind == TargetKind::Path),
            "fill-only path must still be a target: {:?}",
            d.targets
        );
    }

    /// Fill+stroke (`B`) at `w=0` — the *fill* part is determined but
    /// the *stroke* part is a hairline. The whole occurrence reports
    /// as uncertain so the stroke's un-evaluated reach is not lost.
    #[test]
    fn fill_and_stroke_at_zero_width_is_uncertain() {
        let pdf = page_pdf(b"0 w\n10 10 20 20 re B\n", b"<< >>", &[]);
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 500.0, 500.0)], &Limits::default()).unwrap();
        assert!(
            d.uncertain
                .iter()
                .any(|u| u.kind == TargetKind::Path && u.reason.contains("hairline")),
            "fill+stroke at w=0 must be uncertain: {:?}",
            d.uncertain
        );
        // And it must *not* also appear as a certain target.
        assert!(
            d.targets.iter().all(|t| t.kind != TargetKind::Path),
            "w=0 fill+stroke must not double-report as a target"
        );
    }

    /// Stroke-mode text (`Tr 1`) at `w=0` — same hairline rule.
    #[test]
    fn stroke_mode_text_at_zero_width_is_uncertain() {
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf_with(
            b"BT /F1 24 Tf 20 60 Td 0 w 1 Tr (A) Tj ET\n",
        ))
        .unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        assert!(
            d.uncertain
                .iter()
                .any(|u| u.kind == TargetKind::Text && u.reason.contains("hairline")),
            "stroke text at w=0 must be uncertain: {:?}",
            d.uncertain
        );
        // And it must *not* also appear as a certain target.
        assert!(
            d.targets.iter().all(|t| t.kind != TargetKind::Text),
            "w=0 stroke text must not double-report as a target"
        );
    }

    /// `[(A) 100 (B)] TJ` — A and B must have *different* code_index
    /// even though they come from the same TJ op.
    #[test]
    fn tj_codes_across_array_elements_have_distinct_index() {
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf_with(
            b"BT /F1 24 Tf 20 60 Td [(A) 100 (B)] TJ ET\n",
        ))
        .unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        let texts: Vec<_> = d
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Text)
            .collect();
        assert_eq!(texts.len(), 2, "expected 2 text targets: {:?}", d.targets);
        // Same op_index for both — same TJ — but distinct code_index.
        assert!(texts
            .iter()
            .all(|t| t.site.op_index == texts[0].site.op_index));
        let idx: Vec<_> = texts.iter().map(|t| t.site.code_index).collect();
        assert_eq!(
            idx,
            vec![Some(0), Some(1)],
            "A and B in one TJ must carry distinct code_index"
        );
    }

    /// `[(A) () (A)] TJ` — a repeated character inside one TJ must
    /// still be told apart by its position.
    #[test]
    fn repeated_character_in_tj_is_distinguished() {
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf_with(
            b"BT /F1 24 Tf 20 60 Td [(A) () (A)] TJ ET\n",
        ))
        .unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        let texts: Vec<_> = d
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Text)
            .collect();
        assert_eq!(texts.len(), 2);
        let idx: Vec<_> = texts.iter().map(|t| t.site.code_index).collect();
        assert_eq!(idx, vec![Some(0), Some(1)]);
    }

    /// Hairline `uncertain` entries count against `max_diag_items` —
    /// a stream full of w=0 strokes cannot grow the report without
    /// bound.
    #[test]
    fn hairline_uncertain_counts_against_diag_items() {
        // Two w=0 strokes → two `uncertain` entries. Cap the report
        // at 1 — the second must hit LimitExceeded (→ incomplete).
        let pdf = page_pdf(
            b"0 w\n10 10 m 20 10 l S\n10 20 m 20 20 l S\n",
            b"<< >>",
            &[],
        );
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let limits = Limits {
            max_diag_items: 1,
            ..Default::default()
        };
        let d = diagnose_redaction(&doc, 0, &[(0.0, 0.0, 500.0, 500.0)], &limits).unwrap();
        assert!(
            d.incomplete.is_some(),
            "hairline items must count against max_diag_items: {:?}",
            d
        );
    }

    /// Two-byte codes in one `TJ` string — `code_index` counts codes,
    /// not bytes. `<0041 0042>` is two codes → indices 0 and 1.
    #[test]
    fn composite_tj_codes_count_per_code_not_per_byte() {
        let doc = crate::document::Document::from_bytes(&composite_pdf()).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        let texts: Vec<_> = d
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Text)
            .collect();
        assert_eq!(texts.len(), 2, "expected 2 text targets: {:?}", d.targets);
        let idx: Vec<_> = texts.iter().map(|t| t.site.code_index).collect();
        assert_eq!(idx, vec![Some(0), Some(1)]);
    }

    /// A numeric-only TJ element produces no code — the index must
    /// not skip a number for it.
    #[test]
    fn tj_numeric_element_produces_no_code_index() {
        let doc = crate::document::Document::from_bytes(&one_glyph_pdf_with(
            b"BT /F1 24 Tf 20 60 Td [100 -50] TJ ET\n",
        ))
        .unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 200.0, 200.0)], &Limits::default()).unwrap();
        assert!(
            d.targets.iter().all(|t| t.kind != TargetKind::Text),
            "numeric-only TJ must produce no text targets"
        );
    }

    #[test]
    fn bx_ex_unknown_op_does_not_taint_state() {
        // `BX … EX` brackets operators the consumer may not know —
        // §7.8.2 says they are ignored, so they do *not* change
        // graphics state. The S after must still report as a certain
        // target (only the op itself is noted as uncertain).
        let pdf = page_pdf(b"BX\nFooOp\nEX\n10 10 m 20 10 l S\n", b"<< >>", &[]);
        let doc = crate::document::Document::from_bytes(&pdf).unwrap();
        let d =
            diagnose_redaction(&doc, 0, &[(0.0, 0.0, 500.0, 500.0)], &Limits::default()).unwrap();
        assert!(
            d.targets.iter().any(|t| t.kind == TargetKind::Path),
            "path after a BX…EX unknown op must still be certain: {:?}",
            d.targets
        );
    }
}
