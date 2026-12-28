//! Document loading: header → startxref → xref chain → trailer →
//! catalog → page tree.
//!
//! [`Document::from_bytes`] is the single entry point. It either returns
//! a fully consistent [`Document`] or an error — partial parse results
//! are never exposed. All limits come from [`Limits`].

use crate::content::{self, Operation};
use crate::error::{Error, MissingReference};
use crate::filter;
use crate::limits::Limits;
use crate::object::{Dict, IndirectRef, Object};
use crate::objstm::ObjectStream;
use crate::page::{Page, Rect};
use crate::parser::Parser;
use crate::xref::{self, XrefTable};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Inheritable page attributes accumulated down the page tree
/// (ISO 32000-1:2008, Table 30).
#[derive(Debug, Default, Clone)]
struct InheritedAttrs {
    media_box: Option<Rect>,
    crop_box: Option<Rect>,
    rotate: Option<i64>,
    resources: Option<Object>,
}

/// A fully parsed PDF document.
///
/// Owns the input bytes plus the xref table and trailer. Object
/// resolution is lazy through [`Document::resolve`]; the page tree is
/// walked eagerly at load time (it is small and security-sensitive, so
/// validating it up front is deliberate).
#[derive(Debug)]
pub struct Document {
    data: Vec<u8>,
    xref: XrefTable,
    catalog: Dict,
    pages: Vec<Page>,
    limits: Limits,
    /// `%PDF-M.m` header version from the input file —
    /// `None` when the token after `%PDF-` was malformed (the file
    /// still parses; the writer must refuse rather than guess).
    header_version: Option<(u8, u8)>,
    /// Remaining indirect-reference resolution budget.
    ref_budget: std::cell::Cell<u64>,
    /// How many times the reference or decoded-bytes budget refused a
    /// read (counted where the error is made, whether or not a caller
    /// then swallows it): `budget_refusals`.
    budget_refusals: std::cell::Cell<u64>,
    /// The budget of the last refusal and its maximum.
    last_refusal: std::cell::Cell<Option<(&'static str, u64)>>,
    /// Remaining decoded-bytes budget: `max_total_decoded_bytes` minus
    /// what the cached object streams retain, refreshed at the start
    /// and end of every top-level operation (see
    /// [`Document::decoded_budget_scope`]); between operations it
    /// bounds the document-level decodes (xref streams, lookups).
    decoded_budget: std::cell::Cell<u64>,
    /// Decoded bytes the object-stream cache holds on to.
    objstm_cached_bytes: std::cell::Cell<u64>,
    /// Nesting depth of [`Document::decoded_budget_scope`] guards.
    budget_scope_depth: std::cell::Cell<u32>,
    /// What the current top-level operation has read
    /// ([`Document::decoded_budget_scope`]).
    reads: std::cell::RefCell<OperationReads>,
    /// Re-entrancy guard for resolving an indirect stream `/Length`
    /// while parsing a stream (a `/Length` that points at another
    /// stream whose `/Length` points back must not recurse).
    length_resolve_depth: std::cell::Cell<u8>,
    /// Cache of decoded object streams, keyed by object-stream number.
    /// Bounded implicitly by the decoded-bytes budget.
    objstm_cache: std::cell::RefCell<HashMap<u32, ObjectStream>>,
    /// `Some` when the file was opened through
    /// [`Document::from_bytes_recovering`] *and* the strict parse
    /// failed — the cross-reference table was rebuilt by scanning.
    recovery: Option<crate::xref::RecoveryReport>,
    /// Opened through [`Document::from_bytes_recovering`]: objects not
    /// closed by `endobj` are accepted when loaded later.
    lenient: bool,
    /// Non-fatal findings of every operation on this document (see
    /// [`crate::Warning`]), read with [`Document::take_warnings`].
    warnings: std::cell::RefCell<crate::warning::WarningSink>,
    /// Open [`Document::font_cache_scope`] guards; the fonts this
    /// document loads are kept while one is open (see [`FONT_CACHE`]).
    font_cache_depth: std::cell::Cell<u32>,
    /// Literal strings parsed in objects that held an unescaped
    /// carriage return (read as a line feed; not every reader does).
    raw_cr_object_strings: std::cell::Cell<u64>,
    /// Numbers of undefined objects (no cross-reference entry for the
    /// number at all) that an object read from the file refers to —
    /// null by §7.3.10. The writers never give a number of theirs to
    /// one of these: a reference in the input must not come to name an
    /// object an edit made. Only grows (not undone by `peek`).
    undefined_numbers: std::cell::RefCell<HashSet<u32>>,
    /// The authenticated security handler of an encrypted document;
    /// every object read from the file is decrypted through it.
    crypt: Option<crate::crypt::Crypt>,
}

/// Options for [`Document::open`].
///
/// Construct with [`OpenOptions::new`] and the `with_*` methods; the
/// struct is `#[non_exhaustive]` so options can be added. `Debug` never
/// shows the password.
#[non_exhaustive]
#[derive(Clone, Default)]
pub struct OpenOptions {
    /// Resource bounds for the document and everything done with it.
    pub limits: Limits,
    /// Password for an encrypted document, tried as the user password
    /// and then as the owner password. `None` tries the empty user
    /// password, as every reader does. Bytes, normally UTF-8 text: for
    /// revisions 5–6 the SASLprep (RFC 4013) form is tried first, for
    /// revisions 2–4 the PDFDocEncoding form after the bytes as given
    /// (see `docs/plans/encryption.md` § Passwords).
    password: Option<zeroize::Zeroizing<Vec<u8>>>,
    /// Use [`Document::from_bytes_recovering`]'s recovery mode.
    pub recovery: bool,
}

impl std::fmt::Debug for OpenOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenOptions")
            .field("limits", &self.limits)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("recovery", &self.recovery)
            .finish()
    }
}

impl OpenOptions {
    /// The defaults: default limits, no password, strict mode.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the resource bounds.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The password to open an encrypted document with (user or owner).
    /// Held in a buffer that is zeroed when the options are dropped.
    #[must_use]
    pub fn with_password(mut self, password: impl AsRef<[u8]>) -> Self {
        self.password = Some(zeroize::Zeroizing::new(password.as_ref().to_vec()));
        self
    }

    /// Open in recovery mode (see [`Document::from_bytes_recovering`]).
    #[must_use]
    pub fn with_recovery(mut self, recovery: bool) -> Self {
        self.recovery = recovery;
        self
    }
}

#[derive(Default)]
struct FontCache {
    fonts: HashMap<(IndirectRef, crate::Limits), CachedFont>,
    /// What the cached fonts decoded (their programs, CMaps …).
    bytes: u64,
}

thread_local! {
    /// The fonts each document loaded while a font cache scope is open
    /// on it, by the document's address. Fonts are not `Send`, so they
    /// stay in the thread: a document keeps none in itself (it stays
    /// `Send`), and its entry goes when its outermost scope ends — a
    /// scope borrows the document, which can then be neither moved nor
    /// dropped (nor its address reused) while the entry exists.
    static FONT_CACHE: std::cell::RefCell<HashMap<usize, FontCache>> =
        std::cell::RefCell::new(HashMap::new());
}

/// A loaded font and what its load recorded: the warnings kept and how
/// many more the bounded warning list dropped.
#[derive(Clone)]
pub(crate) struct CachedFont {
    pub(crate) font: crate::font::Font,
    pub(crate) warnings: Vec<crate::Warning>,
    pub(crate) dropped: u64,
    /// Recovery rules applied while it loaded, retained or not.
    pub(crate) recoveries: u64,
}

/// The decoded bytes a document's font cache may keep alive, and the
/// fonts (a font also holds dictionaries and tables its decoded bytes
/// do not count); fonts beyond either are loaded each time, as without
/// the cache.
const FONT_CACHE_BYTES: u64 = 64 << 20;
const FONT_CACHE_FONTS: usize = 2048;

/// Keeps the fonts its document loads until the outermost such guard on
/// that document is dropped.
pub(crate) struct FontCacheScope<'a> {
    doc: &'a Document,
}

impl Drop for FontCacheScope<'_> {
    fn drop(&mut self) {
        let depth = self.doc.font_cache_depth.get().saturating_sub(1);
        self.doc.font_cache_depth.set(depth);
        if depth == 0 {
            let key = self.doc as *const Document as usize;
            FONT_CACHE.with(|c| c.borrow_mut().remove(&key));
        }
    }
}

impl Document {
    /// Parse `data` with default [`Limits`].
    pub fn from_bytes(data: &[u8]) -> Result<Document, Error> {
        Self::from_bytes_with_limits(data, Limits::default())
    }

    /// Parse `data` with explicit [`Limits`].
    ///
    /// Errors:
    /// * [`Error::NotPdf`] — no `%PDF-` header in the first 1024 bytes.
    /// * [`Error::Parse`]/[`Error::UnexpectedEof`]/[`Error::Structure`] —
    ///   malformed or truncated input.
    /// * [`Error::Encrypted`] — the document is encrypted and the empty
    ///   user password does not open it (use [`Document::open`] with a
    ///   password). An encrypted document that opens with the empty
    ///   user password is read; see [`Document::encryption`].
    /// * [`Error::Unsupported`] — a valid feature the parser does not
    ///   implement (e.g. a non-Standard security handler).
    /// * [`Error::MissingReference`] — a required indirect object is
    ///   absent from the xref table.
    /// * [`Error::CycleDetected`]/[`Error::LimitExceeded`] — hostile
    ///   structure (reference loops, `/Prev` loops, oversized trees).
    pub fn from_bytes_with_limits(data: &[u8], limits: Limits) -> Result<Document, Error> {
        Self::from_bytes_inner(data, limits, false, None)
    }

    /// Parse `data` with [`OpenOptions`]: limits, a password for an
    /// encrypted document, strict or recovery mode.
    ///
    /// Authentication happens before anything else is read; a password
    /// that opens neither as user nor as owner password is
    /// [`Error::Encrypted`] and no document is returned. The password
    /// appears in no error or warning.
    pub fn open(data: &[u8], options: &OpenOptions) -> Result<Document, Error> {
        let pw = options.password.as_deref().map(|p| p.as_slice());
        if options.recovery {
            Self::recovering_inner(data, options.limits.clone(), pw)
        } else {
            Self::from_bytes_inner(data, options.limits.clone(), false, pw)
        }
    }

    /// How the document is encrypted and which password opened it;
    /// `None` for an unencrypted document. Permissions in it are
    /// advisory — see [`crate::EncryptionInfo`].
    pub fn encryption(&self) -> Option<crate::EncryptionInfo> {
        self.crypt.as_ref().map(|c| c.info().clone())
    }

    #[cfg(test)]
    pub(crate) fn file_key_for_test(&self) -> Option<Vec<u8>> {
        self.crypt.as_ref().map(|c| c.key_for_test())
    }

    /// Whether the document is encrypted (the writers keep its
    /// encryption; redaction refuses it).
    pub(crate) fn is_encrypted(&self) -> bool {
        self.crypt.is_some()
    }

    /// The security handler of an encrypted document.
    pub(crate) fn crypt(&self) -> Option<&crate::crypt::Crypt> {
        self.crypt.as_ref()
    }

    /// Drop the object-stream cache filled while the `/Encrypt`
    /// dictionary was resolved: an object stream read before the key
    /// existed was not decrypted (§7.6 forbids `/Encrypt` in an object
    /// stream, so this only matters for hostile files).
    fn forget_pre_key_objects(&self) {
        if self.crypt.is_some() {
            self.objstm_cache.borrow_mut().clear();
            self.objstm_cached_bytes.set(0);
        }
    }

    /// Authenticate against the trailer's `/Encrypt` dictionary, if
    /// any, before anything else is read.
    fn install_crypt(&mut self, password: Option<&[u8]>) -> Result<(), Error> {
        let Some(mut enc) = self.xref.trailer.get(b"Encrypt".as_slice()).cloned() else {
            return Ok(());
        };
        // Follow a reference chain by hand: the object the dictionary
        // is finally read from is the one exempt from decryption.
        let mut encrypt_ref = None;
        let mut hops = 0;
        while let Object::Ref(r) = enc {
            hops += 1;
            if hops > 32 {
                return Err(Error::Structure("/Encrypt reference chain too long".into()));
            }
            encrypt_ref = Some(r);
            enc = self
                .resolve_indirect_no_ref_follow(r)
                .map_err(|e| match e {
                    Error::MissingReference(_) => Error::Structure(
                        "/Encrypt must be a direct object or an uncompressed object (§7.5.7)"
                            .into(),
                    ),
                    e => e,
                })?;
        }
        let d = enc
            .as_dict()
            .ok_or_else(|| Error::Structure("/Encrypt is not a dictionary".into()))?;
        let (crypt, warnings) =
            crate::crypt::Crypt::open(d, encrypt_ref, &self.xref.trailer, password)?;
        self.warnings.borrow_mut().extend(warnings);
        self.crypt = Some(crypt);
        if self.crypt.as_ref().is_some_and(|c| c.has_short_key()) {
            self.settle_short_key()?;
        }
        Ok(())
    }

    /// A revision-4 key shorter than 128 bits has two readings (see
    /// `RecoveryRule::PaddedShortEncryptionKey`). The first uncompressed
    /// `/FlateDecode` stream decides: if it inflates under the key as
    /// specified — or no stream gives evidence — the specified reading
    /// stands. If only the zero-padded key yields valid data, strict
    /// mode refuses the file (its data does not decrypt as ISO 32000
    /// specifies) and recovery mode switches to the padded key, recorded.
    fn settle_short_key(&mut self) -> Result<(), Error> {
        // At most 256 distinct objects: entries sharing an offset are
        // parsed once (a hostile table may point them all at one large
        // stream).
        let mut seen = std::collections::HashSet::new();
        let offsets: Vec<(IndirectRef, u64)> = self
            .xref
            .iter_entries()
            .filter_map(|(r, e)| match e {
                crate::xref::XrefEntry::InUse { offset } => Some((r, offset)),
                _ => None,
            })
            .filter(|(_, offset)| seen.insert(*offset))
            .take(256)
            .collect();
        let mut verdict = None;
        for (r, offset) in offsets {
            let Ok(io) = self.parse_raw_at(r, offset) else {
                continue;
            };
            if let Object::Stream { dict, data } = &io.object {
                let crypt = self.crypt.as_ref().expect("installed");
                if let Some(v) = crypt.probe_short_key(io.object_ref, dict, data) {
                    verdict = Some(v);
                    break;
                }
            }
        }
        if verdict != Some((false, true)) {
            return Ok(());
        }
        if !self.lenient {
            return Err(Error::Unsupported {
                feature: "encryption",
                detail: "revision-4 key shorter than 128 bits whose data decrypts only with \
                         the key zero-padded (Acrobat's reading, not ISO 32000's); \
                         recovery mode reads it"
                    .into(),
            });
        }
        let w = self.crypt.as_mut().expect("installed").pad_short_key();
        self.warnings.borrow_mut().push(w);
        Ok(())
    }

    /// The indirect object at `offset` as stored (not decrypted).
    fn parse_raw_at(
        &self,
        r: IndirectRef,
        offset: u64,
    ) -> Result<crate::parser::IndirectObject, Error> {
        let length_of = |r: IndirectRef| self.indirect_stream_length(r);
        let mut parser = Parser::new(&self.data, &self.limits);
        parser.with_length_resolver(&length_of);
        if self.lenient {
            parser.tolerate_missing_endobj();
        }
        parser.seek(Self::object_offset(offset, self.data.len(), r)?);
        let obj = parser.parse_indirect_object();
        self.note_raw_cr(parser.raw_cr_strings());
        obj?.ok_or_else(|| {
            Error::Parse(format!(
                "no indirect object at xref offset {offset} (for {r})"
            ))
        })
    }

    /// The load pipeline over the file's own cross-reference table;
    /// `lenient` switches the recovery rules on (page attributes,
    /// content streams, objects without `endobj`).
    fn from_bytes_inner(
        data: &[u8],
        limits: Limits,
        lenient: bool,
        password: Option<&[u8]>,
    ) -> Result<Document, Error> {
        limits.validate()?;
        if data.len() > limits.max_input_bytes {
            return Err(Error::LimitExceeded {
                limit: "max_input_bytes",
                max: limits.max_input_bytes as u64,
            });
        }

        let mut parser = Parser::new(data, &limits);
        let header_version = parser.check_header()?;
        let startxref = parser.find_startxref()?;

        let mut xref = xref::read_xref_chain(data, &limits, startxref)?;
        let xref_warnings = std::mem::take(&mut xref.warnings);

        let mut doc = Document {
            data: data.to_vec(),
            xref,
            catalog: Dict::new(),
            pages: Vec::new(),
            header_version,
            ref_budget: std::cell::Cell::new(limits.max_reference_depth),
            budget_refusals: std::cell::Cell::new(0),
            last_refusal: std::cell::Cell::new(None),
            decoded_budget: std::cell::Cell::new(limits.max_total_decoded_bytes),
            objstm_cached_bytes: std::cell::Cell::new(0),
            budget_scope_depth: std::cell::Cell::new(0),
            reads: Default::default(),
            length_resolve_depth: std::cell::Cell::new(0),
            objstm_cache: std::cell::RefCell::new(HashMap::new()),
            warnings: std::cell::RefCell::new(Default::default()),
            font_cache_depth: std::cell::Cell::new(0),
            raw_cr_object_strings: std::cell::Cell::new(0),
            undefined_numbers: std::cell::RefCell::new(HashSet::new()),
            recovery: None,
            lenient,
            limits,
            crypt: None,
        };

        doc.warnings.borrow_mut().extend(xref_warnings);
        doc.note_undefined_refs(&Object::Dict(doc.xref.trailer.clone()));
        doc.install_crypt(password)?;
        doc.forget_pre_key_objects();
        doc.load_catalog()?;
        doc.load_pages()?;
        Ok(doc)
    }

    /// Parse `data` strictly; if that fails for a structural reason,
    /// rebuild the cross-reference table by scanning the file for
    /// object definitions (see [`crate::xref::RecoveryReport`]) and
    /// load the document from it.
    ///
    /// Recovery is **not** attempted for [`Error::NotPdf`],
    /// [`Error::Encrypted`] or [`Error::LimitExceeded`] — those are
    /// not damage. A recovered document reports how it was rebuilt via
    /// [`Document::recovery`]; a document that parsed strictly reports
    /// `None`. Everything downstream (rendering, extraction, rewrite)
    /// runs under the same limits and cycle checks as a strict parse.
    pub fn from_bytes_recovering(data: &[u8]) -> Result<Document, Error> {
        Self::from_bytes_recovering_with_limits(data, Limits::default())
    }

    /// [`Document::from_bytes_recovering`] with explicit [`Limits`].
    pub fn from_bytes_recovering_with_limits(
        data: &[u8],
        limits: Limits,
    ) -> Result<Document, Error> {
        Self::recovering_inner(data, limits, None)
    }

    fn recovering_inner(
        data: &[u8],
        limits: Limits,
        password: Option<&[u8]>,
    ) -> Result<Document, Error> {
        limits.validate()?;
        // First over the file's own cross-reference table with the
        // recovery rules on (identical to a strict parse on conforming
        // input — the rules only fire on malformed constructs, each
        // recorded); the table is rebuilt only when that fails.
        let strict_error = match Self::from_bytes_inner(data, limits.clone(), true, password) {
            Ok(doc) => return Ok(doc),
            Err(e @ (Error::NotPdf | Error::Encrypted | Error::LimitExceeded { .. })) => {
                return Err(e)
            }
            Err(e) => e,
        };
        let mut parser = Parser::new(data, &limits);
        let header_version = parser.check_header()?;
        let (xref, report) = xref::reconstruct(data, &limits, &strict_error)?;
        let mut doc = Document {
            data: data.to_vec(),
            xref,
            catalog: Dict::new(),
            pages: Vec::new(),
            header_version,
            ref_budget: std::cell::Cell::new(limits.max_reference_depth),
            budget_refusals: std::cell::Cell::new(0),
            last_refusal: std::cell::Cell::new(None),
            decoded_budget: std::cell::Cell::new(limits.max_total_decoded_bytes),
            objstm_cached_bytes: std::cell::Cell::new(0),
            budget_scope_depth: std::cell::Cell::new(0),
            reads: Default::default(),
            length_resolve_depth: std::cell::Cell::new(0),
            objstm_cache: std::cell::RefCell::new(HashMap::new()),
            warnings: std::cell::RefCell::new(Default::default()),
            font_cache_depth: std::cell::Cell::new(0),
            raw_cr_object_strings: std::cell::Cell::new(0),
            undefined_numbers: std::cell::RefCell::new(HashSet::new()),
            recovery: Some(report),
            lenient: true,
            limits,
            crypt: None,
        };
        doc.note_undefined_refs(&Object::Dict(doc.xref.trailer.clone()));
        // A rebuilt table never bypasses authentication.
        doc.install_crypt(password)?;
        doc.forget_pre_key_objects();
        doc.load_catalog()?;
        doc.load_pages()?;
        Ok(doc)
    }

    /// Non-fatal findings recorded since the last call (or since the
    /// document was loaded): deviations from ISO 32000-1 that the
    /// engine processed exactly and recorded instead of refusing (see
    /// [`crate::Warning`] for the list). Every operation on the
    /// document — render, extraction, rewrite, incremental save —
    /// appends to the same list; call this after the operation whose
    /// findings you want. Bounded by [`crate::warning::MAX_WARNINGS`];
    /// see [`Document::warnings_dropped`].
    ///
    /// A warning can quote what it skipped (an unknown operator, a
    /// malformed ToUnicode entry): handle warnings as you handle the
    /// document.
    pub fn take_warnings(&self) -> Vec<crate::Warning> {
        std::mem::take(&mut self.warnings.borrow_mut().list)
    }

    /// The warnings recorded so far, without clearing them.
    pub fn warnings(&self) -> Vec<crate::Warning> {
        self.warnings.borrow().list.clone()
    }

    /// Warnings that were not retained because the list was full
    /// (`MAX_WARNINGS`); never reset.
    pub fn warnings_dropped(&self) -> u64 {
        self.warnings.borrow().dropped
    }

    /// Run `f` (a read-only inspection after an operation, like
    /// `rewrite_with`'s report) and then put back what it consumed or
    /// recorded on the document: the reference-resolution budget, the
    /// warnings, and the object streams it decoded into the cache (they
    /// count against later operations' decoded budget). The document is then as the operation left it, so the
    /// inspection is not a side channel (a later operation hitting a
    /// limit sooner, warnings the operation itself did not record).
    pub(crate) fn without_side_effects<T>(&self, f: impl FnOnce() -> T) -> T {
        let budget = self.ref_budget.get();
        let (list, dropped) = {
            let w = self.warnings.borrow();
            (w.list.clone(), w.dropped)
        };
        // Object streams decoded by `f` leave the cache again, so a later
        // operation's decoded budget (which the cache counts against) is
        // what it would have been.
        let cached: std::collections::HashSet<u32> =
            self.objstm_cache.borrow().keys().copied().collect();
        let cached_bytes = self.objstm_cached_bytes.get();
        let reads = self.reads.borrow().clone();
        let _scope = self.decoded_budget_scope();
        let out = f();
        *self.reads.borrow_mut() = reads;
        self.ref_budget.set(budget);
        self.objstm_cache
            .borrow_mut()
            .retain(|k, _| cached.contains(k));
        self.objstm_cached_bytes.set(cached_bytes);
        let mut w = self.warnings.borrow_mut();
        w.list = list;
        w.dropped = dropped;
        out
    }

    /// Run `f` (a scan ahead of an operation's own reads) and forget the
    /// objects it read: the operation's first read of each is still free
    /// ([`Document::charge_reread`]). Its reads again are charged.
    pub(crate) fn reads_untracked<T>(&self, f: impl FnOnce() -> T) -> T {
        let read = self.reads.borrow().objects.clone();
        let out = f();
        self.reads.borrow_mut().objects = read;
        out
    }

    /// Run `f` and put back every counter it moved — the reference
    /// budget, the decoded budget (without opening a scope of its own:
    /// the caller's stays as it was), the object streams it decoded into
    /// the cache, the warnings and recoveries, the unescaped-CR count —
    /// so that the document is exactly as before: a probe that must
    /// leave no trace.
    pub(crate) fn peek<T>(&self, f: impl FnOnce() -> T) -> T {
        let budget = self.ref_budget.get();
        let decoded = self.decoded_budget.get();
        let raw_cr = self.raw_cr_object_strings.get();
        let (list, dropped, recoveries) = {
            let w = self.warnings.borrow();
            (w.list.clone(), w.dropped, w.recoveries)
        };
        let cached: std::collections::HashSet<u32> =
            self.objstm_cache.borrow().keys().copied().collect();
        let cached_bytes = self.objstm_cached_bytes.get();
        let reads = self.reads.borrow().clone();
        let out = f();
        *self.reads.borrow_mut() = reads;
        self.ref_budget.set(budget);
        self.decoded_budget.set(decoded);
        self.raw_cr_object_strings.set(raw_cr);
        self.objstm_cache
            .borrow_mut()
            .retain(|k, _| cached.contains(k));
        self.objstm_cached_bytes.set(cached_bytes);
        let mut w = self.warnings.borrow_mut();
        w.list = list;
        w.dropped = dropped;
        w.recoveries = recoveries;
        out
    }

    /// How many recovery rules have been applied so far (a count that
    /// only grows): compared before and after a step, whether the step
    /// applied one.
    pub(crate) fn recoveries_recorded(&self) -> u64 {
        self.warnings.borrow().recoveries
    }

    /// Record a warning (engine-internal producers that have no
    /// stream of their own, e.g. the ToUnicode parser).
    pub(crate) fn push_warning(&self, w: crate::Warning) {
        self.warnings.borrow_mut().push(w);
    }

    /// Count literal strings with an unescaped CR read in objects; the
    /// first is reported.
    fn note_raw_cr(&self, n: u64) {
        if n == 0 {
            return;
        }
        let before = self.raw_cr_object_strings.get();
        self.raw_cr_object_strings.set(before.saturating_add(n));
        if before == 0 {
            self.push_warning(crate::Warning::LiteralStringCarriageReturn { strings: n });
        }
    }

    /// Literal strings with an unescaped CR read in objects so far.
    pub(crate) fn raw_cr_object_strings(&self) -> u64 {
        self.raw_cr_object_strings.get()
    }

    /// Run `f`, returning what it returned, the warnings it recorded
    /// (also recorded on the document), how many it could not retain,
    /// and how many recovery rules it applied (retained or not).
    pub(crate) fn capture_warnings<T>(
        &self,
        f: impl FnOnce() -> T,
    ) -> (T, Vec<crate::Warning>, u64, u64) {
        let outer = std::mem::take(&mut *self.warnings.borrow_mut());
        let r = f();
        let inner = std::mem::replace(&mut *self.warnings.borrow_mut(), outer);
        self.replay_warnings(&inner.list, inner.dropped, inner.recoveries);
        (r, inner.list, inner.dropped, inner.recoveries)
    }

    /// Record `warnings` again, `dropped` more the list had no room for,
    /// and `recoveries` recovery rules in all (those among `warnings`
    /// included).
    fn replay_warnings(&self, warnings: &[crate::Warning], dropped: u64, recoveries: u64) {
        let mut sink = self.warnings.borrow_mut();
        let before = sink.recoveries;
        for w in warnings {
            sink.push(w.clone());
        }
        sink.dropped = sink.dropped.saturating_add(dropped);
        sink.recoveries = before.saturating_add(recoveries);
    }

    /// Keep the fonts this document loads until the guard (the
    /// outermost one, when nested) is dropped.
    pub(crate) fn font_cache_scope(&self) -> FontCacheScope<'_> {
        self.font_cache_depth.set(self.font_cache_depth.get() + 1);
        FontCacheScope { doc: self }
    }

    /// The font loaded from font dictionary `r` under `limits`, if one
    /// is kept.
    pub(crate) fn cached_font(
        &self,
        r: IndirectRef,
        limits: &crate::Limits,
    ) -> Option<crate::font::Font> {
        if self.font_cache_depth.get() == 0 {
            return None;
        }
        // A limit may decide whether a font loads: the limits are part
        // of the key.
        let key = (r, limits.clone());
        let me = self as *const Document as usize;
        let hit = FONT_CACHE.with(|c| c.borrow().get(&me).and_then(|f| f.fonts.get(&key).cloned()));
        hit.map(|c| {
            self.replay_warnings(&c.warnings, c.dropped, c.recoveries);
            c.font
        })
    }

    /// Keep `font`, which decoded `bytes`, inside a font cache scope and
    /// unless the cache is full.
    pub(crate) fn cache_font(
        &self,
        r: IndirectRef,
        limits: &crate::Limits,
        font: CachedFont,
        bytes: u64,
    ) {
        if self.font_cache_depth.get() == 0 {
            return;
        }
        let me = self as *const Document as usize;
        FONT_CACHE.with(|c| {
            let mut all = c.borrow_mut();
            let c = all.entry(me).or_default();
            if c.bytes.saturating_add(bytes) > FONT_CACHE_BYTES || c.fonts.len() >= FONT_CACHE_FONTS
            {
                return;
            }
            c.bytes += bytes;
            c.fonts.insert((r, limits.clone()), font);
        });
    }

    /// What an operation adds that a repeat of it would add again — the
    /// warnings and recoveries, the unescaped-CR count, the object
    /// streams and fonts it cached — to put back with
    /// [`Document::reset_work`] before a painting is repeated over the
    /// same content (the passes of a DeviceCMYK group). The reference
    /// and decoded-bytes budgets are not put back: they bound the work
    /// really done, repeats included.
    pub(crate) fn work_mark(&self) -> WorkMark {
        let w = self.warnings.borrow();
        let me = self as *const Document as usize;
        WorkMark {
            raw_cr: self.raw_cr_object_strings.get(),
            warnings: (w.list.clone(), w.dropped, w.recoveries),
            objstms: self.objstm_cache.borrow().keys().copied().collect(),
            objstm_bytes: self.objstm_cached_bytes.get(),
            resource_dicts: self.reads.borrow().dicts.keys().copied().collect(),
            fonts: FONT_CACHE.with(|c| {
                c.borrow()
                    .get(&me)
                    .map(|f| (f.fonts.keys().cloned().collect(), f.bytes))
                    .unwrap_or_default()
            }),
        }
    }

    /// How many reads the reference and decoded-bytes budgets have
    /// refused so far. A painting repeated over the same content (the
    /// passes of a DeviceCMYK group) compares it before and after: a
    /// refusal some reader turned into a default (a width, an
    /// unreadable entry) would make the repeat differ from the first
    /// painting without an error.
    pub(crate) fn budget_refusals(&self) -> u64 {
        self.budget_refusals.get()
    }

    /// The last refusal as the error it was.
    pub(crate) fn last_refusal(&self) -> Option<Error> {
        self.last_refusal
            .get()
            .map(|(limit, max)| Error::LimitExceeded { limit, max })
    }

    /// Put back the counters [`Document::work_mark`] read.
    pub(crate) fn reset_work(&self, m: &WorkMark) {
        self.raw_cr_object_strings.set(m.raw_cr);
        let mut w = self.warnings.borrow_mut();
        w.list = m.warnings.0.clone();
        w.dropped = m.warnings.1;
        w.recoveries = m.warnings.2;
        // What was cached since is dropped too: a replay decodes it
        // again, and pays for it again.
        self.objstm_cache
            .borrow_mut()
            .retain(|k, _| m.objstms.contains(k));
        self.objstm_cached_bytes.set(m.objstm_bytes);
        {
            let mut reads = self.reads.borrow_mut();
            let reads = &mut *reads;
            reads.dicts.retain(|k, v| {
                let keep = m.resource_dicts.contains(k);
                if !keep {
                    reads.dict_bytes -= crate::object::approx_bytes(v);
                }
                keep
            });
        }
        let me = self as *const Document as usize;
        FONT_CACHE.with(|c| {
            if let Some(f) = c.borrow_mut().get_mut(&me) {
                f.fonts.retain(|k, _| m.fonts.0.contains(k));
                f.bytes = m.fonts.1;
            }
        });
    }

    /// What is left of the current operation's decoded-bytes budget.
    pub(crate) fn decoded_left(&self) -> u64 {
        self.decoded_budget.get()
    }

    /// Whether the document was opened through
    /// [`Document::from_bytes_recovering`]: besides the cross-reference
    /// rebuild (reported by [`Document::recovery`] when it happened),
    /// recovery mode applies the reinterpretations listed in
    /// [`crate::RecoveryRule`] to malformed content and page
    /// attributes, each recorded as [`crate::Warning::RecoveryApplied`].
    /// A strict document never applies them.
    pub fn recovery_mode(&self) -> bool {
        self.lenient
    }

    /// How the cross-reference table was rebuilt, when the document
    /// came from [`Document::from_bytes_recovering`] and the strict
    /// parse had failed. `None` for a strictly parsed document.
    pub fn recovery(&self) -> Option<&crate::xref::RecoveryReport> {
        self.recovery.as_ref()
    }

    // ---------------------------------------------------------------
    // Object resolution
    // ---------------------------------------------------------------

    /// Resolve one indirect reference to a clone of its definition.
    ///
    /// Chained references (`5 0 obj` containing `7 0 R`) are followed,
    /// whether a link is stored in an object stream or not. Bounded by
    /// `max_reference_depth` total resolutions and by cycle detection on
    /// the chain itself. A reference to an undefined object — a free
    /// entry, no entry, or another generation — is the null object
    /// (§7.3.10), recorded as [`crate::Warning::UndefinedReference`].
    pub fn resolve(&self, r: IndirectRef) -> Result<Object, Error> {
        self.resolve_inner(r, true, true)
    }

    /// [`Document::resolve`] without following a chain: the body of `r`
    /// as written, a reference included (`5 0 obj 7 0 R endobj`, or an
    /// object-stream member that is a reference) — for a walk that must
    /// count every link of a chain, as the writers write each link.
    pub(crate) fn resolve_one_hop(&self, r: IndirectRef) -> Result<Object, Error> {
        self.resolve_inner(r, true, false)
    }

    /// [`Document::resolve`] for the writers and the audit, where a
    /// reference to an undefined object must surface as
    /// [`Error::MissingReference`] rather than be carried forward as
    /// null: a rewrite must not quietly turn a dangling reference into
    /// `null`, and an audit must report what it could not examine.
    pub(crate) fn resolve_defined(&self, r: IndirectRef) -> Result<Object, Error> {
        self.resolve_inner(r, false, true)
    }

    /// [`Document::resolve_defined`] one hop at a time (see
    /// [`Document::resolve_one_hop`]): for a walk that must reach every
    /// link of a chain, as the writers write each one.
    pub(crate) fn resolve_defined_one_hop(&self, r: IndirectRef) -> Result<Object, Error> {
        self.resolve_inner(r, false, false)
    }

    /// [`Document::deref`] with the [`Document::resolve_defined`] rule.
    pub(crate) fn deref_defined(&self, obj: &Object) -> Result<Object, Error> {
        match obj {
            Object::Ref(r) => self.resolve_defined(*r),
            other => Ok(other.clone()),
        }
    }

    fn resolve_inner(
        &self,
        r: IndirectRef,
        undefined_is_null: bool,
        follow_chain: bool,
    ) -> Result<Object, Error> {
        let mut seen = HashSet::new();
        let mut current = r;
        loop {
            if !seen.insert(current) {
                return Err(Error::CycleDetected {
                    context: "indirect reference chain",
                });
            }
            if self.ref_budget.get() == 0 {
                self.budget_refusals.set(self.budget_refusals.get() + 1);
                self.last_refusal.set(Some((
                    "max_reference_depth",
                    self.limits.max_reference_depth,
                )));
                return Err(Error::LimitExceeded {
                    limit: "max_reference_depth",
                    max: self.limits.max_reference_depth,
                });
            }
            self.ref_budget.set(self.ref_budget.get() - 1);

            if let Some((objstm_num, index)) = self.xref.compressed_location(current) {
                // Type-2 entry: resolve via the object stream; a member
                // that is itself a reference is followed like any other
                // link of the chain.
                let object = self.resolve_compressed(current, objstm_num, index)?;
                // Copied out of the decoded object stream: its size.
                self.charge_reread(current, crate::object::approx_bytes(&object))?;
                match object {
                    Object::Ref(next) if follow_chain => {
                        current = next;
                        continue;
                    }
                    other => return Ok(other),
                }
            }

            let Some(offset) = self.xref.offset_of(current) else {
                // §7.3.10: a reference to an undefined object — no
                // entry for this number and generation, or a free
                // entry — is a reference to the null object, in strict
                // mode too. Recorded so the omission is visible. The
                // writers and the audit ask for the error instead.
                if !undefined_is_null {
                    return Err(Error::MissingReference(MissingReference {
                        reference: current,
                        context: "indirect object",
                    }));
                }
                self.push_warning(crate::Warning::UndefinedReference { reference: current });
                return Ok(Object::Null);
            };

            let length_of = |r: IndirectRef| self.indirect_stream_length(r);
            let mut parser = Parser::new(&self.data, &self.limits);
            parser.with_length_resolver(&length_of);
            if self.lenient {
                parser.tolerate_missing_endobj();
            }
            let start = Self::object_offset(offset, self.data.len(), current)?;
            parser.seek(start);
            let obj = parser.parse_indirect_object();
            let lexed = parser.pos().saturating_sub(start);
            self.note_raw_cr(parser.raw_cr_strings());
            let obj = obj?.ok_or_else(|| {
                Error::Parse(format!(
                    "no indirect object at xref offset {offset} (for {})",
                    current
                ))
            })?;
            if obj.object_ref != current {
                // The offset must point at `n g obj` for the same n and g
                // (spec). Tolerate same-number/different-generation since
                // some writers are loose; mismatching number is corrupt.
                if obj.object_ref.number != current.number {
                    return Err(Error::Parse(format!(
                        "xref offset {offset} points at {} but xref entry was for {}",
                        obj.object_ref, current
                    )));
                }
            }
            let object = match &self.crypt {
                Some(c) => c.decrypt_object(obj.object_ref, obj.object)?,
                None => obj.object,
            };
            self.note_undefined_refs(&object);
            // The bytes lexed or the objects built, the larger; a stream's
            // data is copied, and charged when decoded.
            let data = object.as_stream().map_or(0, |(_, d)| d.len());
            let built = crate::object::approx_bytes(&object);
            self.charge_reread(current, lexed.max(built).saturating_sub(data))?;
            match object {
                Object::Ref(next) if follow_chain => current = next,
                other => return Ok(other),
            }
        }
    }

    /// Within an operation, an object read again from the file costs its
    /// size, estimated, against the decoded-bytes budget, as a decode
    /// repeated does: reading is as much work as decoding, and a small
    /// content stream may name a large object at every operator. The
    /// first read is free, and so is a read of under
    /// [`REREAD_FREE_BYTES`] (the reads of which `max_reference_depth`
    /// bounds); the readers that use an object again and again keep it
    /// (the renderer's `ObjectCache`, the resource dictionaries
    /// [`Self::resolve_resource`] keeps). `bytes` is what the read cost:
    /// the bytes lexed or the objects built (estimated), the larger, a
    /// stream's data aside.
    fn charge_reread(&self, r: IndirectRef, bytes: usize) -> Result<(), Error> {
        if self.budget_scope_depth.get() == 0 || self.reads.borrow_mut().objects.insert(r) {
            return Ok(());
        }
        if bytes < REREAD_FREE_BYTES {
            return Ok(());
        }
        self.charge_decoded(bytes as u64)
    }

    /// An indirect stream `/Length` as a byte count, for the parser's
    /// stream capture. `None` when it cannot be resolved to a
    /// non-negative integer or when resolving would recurse (depth > 1);
    /// the parser then scans for `endstream` instead.
    fn indirect_stream_length(&self, r: IndirectRef) -> Option<usize> {
        let depth = self.length_resolve_depth.get();
        if depth > 1 {
            return None;
        }
        self.length_resolve_depth.set(depth + 1);
        let v = self.resolve(r).ok().and_then(|o| o.as_i64());
        self.length_resolve_depth.set(depth);
        v.filter(|n| *n >= 0).map(|n| n as usize)
    }

    /// Give the operation that is starting (a page render, a text
    /// extraction, a rewrite) the whole `max_total_decoded_bytes`
    /// budget, less what the object-stream cache retains; restore the
    /// same fresh value when it ends. Nested scopes do not reset the
    /// outer one, so a single operation is still bounded as a whole.
    /// Decoded buffers are owned by the operation and freed with it,
    /// which is why the budget is per operation and not per document
    /// lifetime — rendering every page of a long document must not
    /// run out of budget on page 40.
    pub(crate) fn decoded_budget_scope(&self) -> DecodedBudgetScope<'_> {
        let depth = self.budget_scope_depth.get();
        self.budget_scope_depth.set(depth + 1);
        if depth == 0 {
            self.decoded_budget.set(self.fresh_decoded_budget());
            *self.reads.borrow_mut() = OperationReads::default();
        }
        DecodedBudgetScope {
            doc: self,
            outer: depth == 0,
        }
    }

    fn fresh_decoded_budget(&self) -> u64 {
        self.limits
            .max_total_decoded_bytes
            .saturating_sub(self.objstm_cached_bytes.get())
    }

    /// Resolve an object stored inside an object stream (xref type 2).
    fn resolve_compressed(
        &self,
        want: IndirectRef,
        objstm_num: u32,
        index: u32,
    ) -> Result<Object, Error> {
        if !self.objstm_cache.borrow().contains_key(&objstm_num) {
            let objstm_ref = IndirectRef::new(objstm_num, 0);
            let objstm_obj = self.resolve_indirect_no_ref_follow(objstm_ref)?;
            let (dict, raw) = objstm_obj.as_stream().ok_or_else(|| {
                Error::Structure(format!("object stream {objstm_num} is not a stream"))
            })?;
            if dict.get(b"Type".as_slice()).and_then(|o| o.as_name()) != Some(b"ObjStm") {
                return Err(Error::Structure(format!(
                    "stream {objstm_num} is not /Type /ObjStm"
                )));
            }
            // The container is read too (`/Extends`, say).
            self.note_undefined_refs(&Object::Dict(dict.clone()));
            let decoded = self.decode_stream(dict, raw)?;
            let parsed = ObjectStream::parse(&decoded, dict, (want.number, index), &self.limits)?;
            self.note_raw_cr(parsed.raw_cr_strings);
            self.objstm_cached_bytes
                .set(self.objstm_cached_bytes.get() + decoded.len() as u64);
            self.objstm_cache.borrow_mut().insert(objstm_num, parsed);
        }
        let cache = self.objstm_cache.borrow();
        let os = cache.get(&objstm_num).unwrap();
        let obj = os.get(want.number).cloned().ok_or({
            Error::MissingReference(MissingReference {
                reference: want,
                context: "object stream member",
            })
        })?;
        drop(cache);
        self.note_undefined_refs(&obj);
        Ok(obj)
    }

    /// Record the undefined objects `obj` (read from the file) refers
    /// to: see `undefined_numbers`.
    pub(crate) fn note_undefined_refs(&self, obj: &Object) {
        // Only nested arrays and dictionaries wait on the stack; each
        // number is inserted on its own, so a reference repeated many
        // times costs nothing further.
        let mut numbers = self.undefined_numbers.borrow_mut();
        let mut stack = vec![obj];
        while let Some(o) = stack.pop() {
            let items: Box<dyn Iterator<Item = &Object>> = match o {
                Object::Array(a) => Box::new(a.iter()),
                Object::Dict(d) | Object::Stream { dict: d, .. } => Box::new(d.values()),
                other => Box::new(std::iter::once(other)),
            };
            for item in items {
                match item {
                    Object::Ref(r) if !self.xref.number_used(r.number) => {
                        numbers.insert(r.number);
                    }
                    Object::Array(_) | Object::Dict(_) | Object::Stream { .. } => stack.push(item),
                    _ => {}
                }
            }
        }
    }

    /// Whether an object read so far refers to the undefined object
    /// numbered `num` (see `undefined_numbers`).
    pub(crate) fn references_undefined(&self, num: u32) -> bool {
        self.undefined_numbers.borrow().contains(&num)
    }

    /// Resolve one level of indirection without following `Ref` chains
    /// (used for the object-stream container itself).
    fn resolve_indirect_no_ref_follow(&self, r: IndirectRef) -> Result<Object, Error> {
        let offset = self.xref.offset_of(r).ok_or({
            Error::MissingReference(MissingReference {
                reference: r,
                context: "object stream",
            })
        })?;
        let io = self.parse_raw_at(r, offset)?;
        // An object stream is decrypted as a whole; its members are not
        // decrypted again (§7.5.7).
        match &self.crypt {
            Some(c) => c.decrypt_object(io.object_ref, io.object),
            None => Ok(io.object),
        }
    }

    /// An xref offset as a position in the input, refused when it lies
    /// beyond the input (checked in `u64`: on 32-bit targets a cast
    /// would wrap a large offset onto an unrelated position).
    fn object_offset(offset: u64, len: usize, r: IndirectRef) -> Result<usize, Error> {
        usize::try_from(offset)
            .ok()
            .filter(|&o| o <= len)
            .ok_or_else(|| {
                Error::Parse(format!(
                    "xref offset {offset} for {r} is beyond end of input ({len} bytes)"
                ))
            })
    }

    /// `true` when `/Filter` or `/DecodeParms` is, or contains, a
    /// reference that `decode_stream` must resolve first.
    fn has_indirect_filter_keys(dict: &Dict) -> bool {
        [&b"Filter"[..], &b"DecodeParms"[..]]
            .iter()
            .filter_map(|k| dict.get(*k))
            .any(|v| match v {
                Object::Ref(_) => true,
                Object::Array(a) => a.iter().any(|o| matches!(o, Object::Ref(_))),
                _ => false,
            })
    }

    /// Decode a stream body according to its dictionary's `/Filter` and
    /// `/DecodeParms`, bounded by `max_stream_bytes` and the shared
    /// `decoded_budget`.
    pub(crate) fn decode_stream(&self, dict: &Dict, raw: &[u8]) -> Result<Vec<u8>, Error> {
        // `/Filter` and `/DecodeParms` (and their array elements) may be
        // indirect (§7.3.8.2 allows it; Word and Ghostscript use it);
        // the filter layer works on direct values only.
        let resolved;
        let dict = if Self::has_indirect_filter_keys(dict) {
            let mut d = dict.clone();
            for key in [&b"Filter"[..], &b"DecodeParms"[..]] {
                if let Some(v) = d.get(key) {
                    let v = match self.deref(v)? {
                        Object::Array(items) => Object::Array(
                            items
                                .iter()
                                .map(|o| self.deref(o))
                                .collect::<Result<Vec<_>, _>>()?,
                        ),
                        other => other,
                    };
                    d.insert(key.to_vec(), v);
                }
            }
            resolved = d;
            &resolved
        } else {
            dict
        };
        let mut warnings = Vec::new();
        let out = filter::decode_stream_with(
            dict,
            raw,
            &self.limits,
            &mut warnings,
            self.recovery_mode(),
        )?;
        self.warnings.borrow_mut().extend(warnings);
        // The larger of what the decode read and what it delivered: a
        // stream whose data decodes to almost nothing (padding, a filter
        // that stops early) still costs its reading.
        self.charge_decoded(out.len().max(raw.len()) as u64)?;
        Ok(out)
    }

    /// Refuse (and count the refusal) when `cost` decoded bytes would
    /// not fit in what is left of the operation's
    /// `max_total_decoded_bytes`; nothing is consumed. Checked before a
    /// decode whose output size is known in advance.
    pub(crate) fn check_decoded(&self, cost: u64) -> Result<(), Error> {
        if cost > self.decoded_budget.get() {
            self.budget_refusals.set(self.budget_refusals.get() + 1);
            self.last_refusal.set(Some((
                "max_total_decoded_bytes",
                self.limits.max_total_decoded_bytes,
            )));
            return Err(Error::LimitExceeded {
                limit: "max_total_decoded_bytes",
                max: self.limits.max_total_decoded_bytes,
            });
        }
        Ok(())
    }

    /// Consume `cost` decoded bytes of the operation's budget — the
    /// output of one decode — or refuse as [`Document::check_decoded`].
    /// Never given back: a decode that is repeated is paid again.
    pub(crate) fn charge_decoded(&self, cost: u64) -> Result<(), Error> {
        self.check_decoded(cost)?;
        self.decoded_budget.set(self.decoded_budget.get() - cost);
        Ok(())
    }

    /// Resolve `obj` if it is a reference; pass other values through.
    pub fn deref(&self, obj: &Object) -> Result<Object, Error> {
        match obj {
            Object::Ref(r) => self.resolve(*r),
            other => Ok(other.clone()),
        }
    }

    /// `obj` dereferenced, as [`Self::deref`] does, for a resources or
    /// resource-category dictionary: within an operation the object read
    /// is kept ([`OperationReads::dicts`]), so a lookup at every operator
    /// reads it once; one that is not a dictionary is kept as null.
    fn deref_resource_dict<'o>(&self, obj: &'o Object) -> Result<ResourceDict<'o>, Error> {
        let Object::Ref(r) = obj else {
            return Ok(ResourceDict::Borrowed(obj));
        };
        if self.budget_scope_depth.get() == 0 {
            return Ok(ResourceDict::Owned(self.resolve(*r)?));
        }
        if let Some(o) = self.reads.borrow().dicts.get(r) {
            return Ok(ResourceDict::Shared(o.clone()));
        }
        let o = self.resolve(*r)?;
        // Callers read it only as a dictionary: anything else (a large
        // stream, say) is kept as null, which no caller reads otherwise,
        // so it is not read again at every lookup.
        let o = Arc::new(if o.as_dict().is_some() {
            o
        } else {
            Object::Null
        });
        let bytes = crate::object::approx_bytes(&o);
        let mut reads = self.reads.borrow_mut();
        if reads.dict_bytes + bytes <= RESOURCE_DICT_CACHE_BYTES {
            reads.dict_bytes += bytes;
            reads.dicts.insert(*r, o.clone());
        }
        Ok(ResourceDict::Shared(o))
    }

    /// The merged trailer dictionary (newest section, older fills).
    pub fn trailer(&self) -> &Dict {
        &self.xref.trailer
    }

    /// The raw input bytes — used by the audit to re-read an
    /// earlier xref section (`read_one_section`) so superseded
    /// object bodies can be told apart from the live view.
    /// Read-only.
    pub(crate) fn raw_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Byte offsets of every xref section read, newest first
    /// (`startxref` … oldest `/Prev`). Length > 1 means the file
    /// carries incremental-update history. Used by the audit.
    pub(crate) fn xref_section_offsets(&self) -> &[u64] {
        &self.xref.section_offsets
    }

    /// The trailer dict of the *newest* xref section (the one at
    /// `startxref`) — distinct from `trailer()`, which merges older
    /// sections' keys into gaps. Used by the audit to tell a
    /// current `/Info` from one inherited via merge.
    pub(crate) fn latest_trailer(&self) -> &Dict {
        &self.xref.latest_trailer
    }

    /// Iterate every merged xref entry (newest-wins), in
    /// `(number, generation)` order. Used by the audit to list
    /// live objects without scanning `0..Size`.
    pub(crate) fn xref_entries(
        &self,
    ) -> impl Iterator<Item = (IndirectRef, crate::xref::XrefEntry)> + '_ {
        self.xref.iter_entries()
    }

    /// One xref entry's classification. Used by the audit to
    /// distinguish live/free/compressed objects.
    pub(crate) fn xref_entry_kind(&self, r: IndirectRef) -> Option<crate::xref::XrefEntry> {
        self.xref.entry_of(r)
    }

    /// The document catalog dictionary (already resolved).
    pub fn catalog(&self) -> &Dict {
        &self.catalog
    }

    /// Start an annotation-edit session over this document. The
    /// session borrows `&self` — the original bytes and this
    /// `Document` are never mutated; additions accumulate in the
    /// session's overlay until [`crate::edit::Edit::rewrite`] writes a
    /// new file.
    pub fn edit(&self) -> Result<crate::edit::Edit<'_>, Error> {
        crate::edit::Edit::new(self, self.limits.clone())
    }

    /// Like [`Self::edit`] but with explicit `Limits` — used by tests
    /// and callers that cap edit resources below the defaults.
    pub fn edit_with_limits(&self, limits: Limits) -> Result<crate::edit::Edit<'_>, Error> {
        limits.validate()?;
        crate::edit::Edit::new(self, limits)
    }

    /// The `%PDF-M.m` header version — `None` on malformed input.
    /// Used by the writer to refuse rather than guess, and by
    /// `inspect` to report the declared version.
    pub fn header_version(&self) -> Option<(u8, u8)> {
        self.header_version
    }

    /// Catalog `/Version` as `(major, minor)`.
    /// `Ok(None)` when `/Version` is absent.
    /// `Err(Unsupported)` when `/Version` is present but malformed —
    /// a malformed version is not "no version" and must not be
    /// silently dropped (shared by the writer's `effective_version`
    /// check and `inspect`'s version report).
    pub fn catalog_version(&self) -> Result<Option<(u8, u8)>, Error> {
        let name = match self.catalog().get(b"Version".as_slice()) {
            Some(o) => o,
            None => return Ok(None),
        };
        // Spec §7.5.2: /Version is a name, e.g. /1.7. Anything else is
        // malformed input we must not pretend is absent.
        let raw = name.as_name().ok_or_else(|| Error::Unsupported {
            feature: "PDF version",
            detail: "catalog /Version is not a name object".to_string(),
        })?;
        let s = std::str::from_utf8(raw).map_err(|_| Error::Unsupported {
            feature: "PDF version",
            detail: "catalog /Version is not valid UTF-8".to_string(),
        })?;
        let (maj, min) = s.split_once('.').ok_or_else(|| Error::Unsupported {
            feature: "PDF version",
            detail: format!("catalog /Version /{s} is not M.m form"),
        })?;
        let maj: u8 = maj.parse().map_err(|_| Error::Unsupported {
            feature: "PDF version",
            detail: format!("catalog /Version /{s} has non-numeric major"),
        })?;
        let min: u8 = min.parse().map_err(|_| Error::Unsupported {
            feature: "PDF version",
            detail: format!("catalog /Version /{s} has non-numeric minor"),
        })?;
        Ok(Some((maj, min)))
    }

    /// Whether object number `num` is *reserved* by the input — the
    /// xref holds an entry for it at any generation and of any type
    /// (in-use, free or compressed). A synthetic number must never
    /// reuse a reserved number: per §7.5.2 `(number, generation)`
    /// identifies an object, so allocating `(num, 0)` while the file
    /// knows `(num, g)` would let a malformed `(num, 0)` reference
    /// silently resolve to the synthetic instead of failing.
    /// The file bytes the document was loaded from.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.data
    }

    /// Offset of the newest cross-reference section (`startxref`).
    pub(crate) fn startxref(&self) -> Option<u64> {
        self.xref.section_offsets.first().copied()
    }

    pub(crate) fn number_reserved(&self, num: u32) -> bool {
        self.xref.number_used(num)
    }

    /// Pages in document order, with inherited attributes applied.
    pub fn pages(&self) -> &[Page] {
        &self.pages
    }

    /// Number of pages in the document.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    // ---------------------------------------------------------------
    // Page contents
    // ---------------------------------------------------------------

    /// Fetch the decoded contents of `page` (the page's `/Contents`
    /// stream or array of streams).
    ///
    /// - `/Contents` absent → `Ok(vec![])` (empty content).
    /// - Single stream or an array of streams → decoded bodies in order.
    /// - Each entry must be a stream object (indirect or direct); other
    ///   shapes are `Error::Structure`/`Error::MissingReference`.
    /// - Unsupported filters or decode failures are reported when (and
    ///   only when) the contents are actually requested — a document
    ///   with e.g. an unsupported image filter still parses and reports
    ///   pages normally.
    pub fn page_contents(&self, page: &Page) -> Result<Vec<Vec<u8>>, Error> {
        // One page's content is one operation: its decodes get the
        // whole decoded budget, which a caller's scope (a render, an
        // audit) would instead share.
        let _budget = self.decoded_budget_scope();
        let contents = match page.contents() {
            None => return Ok(Vec::new()),
            Some(c) => c.clone(),
        };
        let resolved = self.deref(&contents)?;
        let items: Vec<Object> = match resolved {
            Object::Array(a) => a,
            other => vec![other],
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let obj = self.deref(&item)?;
            if matches!(obj, Object::Null) {
                // §7.3.9 / §7.3.10: null (or a reference to an undefined
                // object) contributes no content.
                continue;
            }
            let (dict, raw) = obj
                .as_stream()
                .ok_or_else(|| Error::Structure("page /Contents entry is not a stream".into()))?;
            out.push(self.decode_stream(dict, raw)?);
        }
        Ok(out)
    }

    /// Parse the page's `/Contents` into typed operations.
    ///
    /// Calls [`page_contents`](Self::page_contents) then parses the
    /// concatenated streams as one logical sequence. Errors:
    /// * `Error::Unsupported` — inline images (`BI`/`ID`/`EI`)
    /// * `Error::Parse` — unknown operator, wrong arity/types
    /// * `Error::Structure` — unbalanced `q`/`Q`, `BT`/`ET`, `BX`/`EX`,
    ///   `BMC`/`BDC`/`EMC`
    /// * `Error::LimitExceeded` — too many operations or operands
    ///
    /// Parsing never returns a partial operation list: any error
    /// discards all operations parsed so far.
    pub fn page_operations(&self, page: &Page) -> Result<Vec<Operation>, Error> {
        // One page's content is one operation: its decodes get the
        // whole decoded budget, which a caller's scope (a render, an
        // audit) would instead share.
        let _budget = self.decoded_budget_scope();
        let contents = self.page_contents(page)?;
        {
            let mut warnings = Vec::new();
            let r = content::parse_content_stream(
                self,
                &contents,
                &self.limits,
                self.lenient,
                &mut warnings,
            );
            self.warnings.borrow_mut().extend(warnings);
            r
        }
    }

    /// [`page_operations`](Self::page_operations) and the warnings that
    /// parse recorded (also recorded on the document).
    pub(crate) fn page_operations_warned(
        &self,
        page: &Page,
    ) -> Result<(Vec<Operation>, Vec<crate::Warning>), Error> {
        let _budget = self.decoded_budget_scope();
        let contents = self.page_contents(page)?;
        let mut warnings = Vec::new();
        let ops = content::parse_content_stream(
            self,
            &contents,
            &self.limits,
            self.lenient,
            &mut warnings,
        )?;
        self.warnings.borrow_mut().extend(warnings.clone());
        Ok((ops, warnings))
    }

    /// Like [`page_operations`](Self::page_operations) but also returns
    /// the total number of lexer tokens consumed — operands *and*
    /// operators, so `tokens >= ops.len()`. Used by `inspect` to
    /// report the raw token count separately from the operation
    /// count.
    pub fn page_operations_counted(&self, page: &Page) -> Result<(Vec<Operation>, usize), Error> {
        // One page's content is one operation: its decodes get the
        // whole decoded budget, which a caller's scope (a render, an
        // audit) would instead share.
        let _budget = self.decoded_budget_scope();
        let contents = self.page_contents(page)?;
        {
            let mut warnings = Vec::new();
            let r = content::parse_content_stream_counted(
                self,
                &contents,
                &self.limits,
                self.lenient,
                &mut warnings,
            );
            self.warnings.borrow_mut().extend(warnings);
            r
        }
    }

    /// Like [`page_operations_counted`](Self::page_operations_counted)
    /// but also returns the exact operator token behind every
    /// `Operation` — `SC` vs `SCN`, `sc` vs `scn`, or the real name
    /// an `Unknown` op parsed. `inspect`'s `opstats` reports spec
    /// operator names, not grouped display labels.
    pub fn page_operations_named(&self, page: &Page) -> Result<crate::content::NamedOps, Error> {
        // One page's content is one operation: its decodes get the
        // whole decoded budget, which a caller's scope (a render, an
        // audit) would instead share.
        let _budget = self.decoded_budget_scope();
        let contents = self.page_contents(page)?;
        {
            let mut warnings = Vec::new();
            let r = content::parse_content_stream_named(
                self,
                &contents,
                &self.limits,
                self.lenient,
                &mut warnings,
            );
            self.warnings.borrow_mut().extend(warnings);
            r
        }
    }

    // ---------------------------------------------------------------
    // Page resources
    // ---------------------------------------------------------------

    /// Resolve a named entry inside one of a page's resource
    /// categories (ISO 32000-1:2008, §7.8.3).
    ///
    /// `category` is a top-level `/Resources` key such as `"Font"`,
    /// `"XObject"`, `"ExtGState"`, `"ColorSpace"`, `"Pattern"`,
    /// `"Shading"` or `"Properties"`; `name` is the resource name
    /// without the leading `/` (e.g. `b"F1"` for `/F1`).
    ///
    /// The page's effective resources are used — `/Resources` is an
    /// inheritable attribute (Table 30), so a page that omits it uses
    /// the nearest ancestor's dictionary *as a whole*; there is no
    /// per-key merge. The category sub-dictionary is resolved one
    /// level, then `name` is looked up and the result resolved one
    /// level and returned as the raw object — fonts, XObjects and the
    /// like are **not** interpreted or executed.
    ///
    /// Returns:
    /// * `Ok(Some(obj))` — the entry's value (resolved if indirect).
    /// * `Ok(None)` — no resources, no such category, or no such
    ///   name (or the entry is `null`).
    /// * `Err(Error::Structure)` — the resources or the category is
    ///   not a dictionary.
    /// * `Err(Error::MissingReference)` — an indirect reference in the
    ///   path is undefined.
    pub fn page_resource(
        &self,
        page: &Page,
        category: &str,
        name: &[u8],
    ) -> Result<Option<Object>, Error> {
        let resources = match page.resources() {
            None => return Ok(None),
            Some(r) => r.clone(),
        };
        self.resolve_resource(&resources, category, name)
    }

    /// Resolve `name` in `category` of an arbitrary `/Resources`
    /// dictionary — the same lookup [`Self::page_resource`] performs, but
    /// against a supplied dictionary (a Form XObject's own resources).
    ///
    /// Per §7.8.3 a form without `/Resources` inherits the caller's
    /// resource dictionary (an obsolete-but-legal ≤1.1 convention);
    /// callers pass whichever dictionary is in effect.
    ///
    /// Returns the same three-state result as [`Self::page_resource`]:
    /// `Ok(None)` for absent resources/categories/names,
    /// `Err(Error::Structure)` for a non-dictionary resources or
    /// category, `Err(Error::MissingReference)` for unresolved refs.
    pub fn resolve_resource(
        &self,
        resources: &Object,
        category: &str,
        name: &[u8],
    ) -> Result<Option<Object>, Error> {
        let res = self.deref_resource_dict(resources)?;
        let res_dict = res
            .as_dict()
            .ok_or_else(|| Error::Structure("/Resources is not a dictionary".into()))?;
        let category_obj = match res_dict.get(category.as_bytes()) {
            None => return Ok(None),
            Some(c) => self.deref_resource_dict(c)?,
        };
        let cat_dict = category_obj.as_dict().ok_or_else(|| {
            Error::Structure(format!("/Resources /{category} is not a dictionary"))
        })?;
        match cat_dict.get(name) {
            None => Ok(None),
            Some(entry) => Ok(Some(self.deref(entry)?)),
        }
    }

    /// Like [`Self::resolve_resource`] but returns the *unresolved* entry —
    /// the raw `Object` stored in the category dictionary, which may
    /// still be an `Object::Ref`. Used by the renderer to track which
    /// indirect object a `Do` call refers to (for recursion detection)
    /// without a second lookup.
    pub fn resolve_resource_raw(
        &self,
        resources: &Object,
        category: &str,
        name: &[u8],
    ) -> Result<Option<Object>, Error> {
        let res = self.deref_resource_dict(resources)?;
        let res_dict = res
            .as_dict()
            .ok_or_else(|| Error::Structure("/Resources is not a dictionary".into()))?;
        let category_obj = match res_dict.get(category.as_bytes()) {
            None => return Ok(None),
            Some(c) => self.deref_resource_dict(c)?,
        };
        let cat_dict = category_obj.as_dict().ok_or_else(|| {
            Error::Structure(format!("/Resources /{category} is not a dictionary"))
        })?;
        match cat_dict.get(name) {
            None => Ok(None),
            Some(entry) => Ok(Some(entry.clone())),
        }
    }

    // ---------------------------------------------------------------
    // Catalog and page tree
    // ---------------------------------------------------------------

    fn load_catalog(&mut self) -> Result<(), Error> {
        let root_obj = self
            .xref
            .trailer
            .get(b"Root".as_slice())
            .ok_or_else(|| Error::Structure("trailer has no /Root".into()))?
            .clone();
        let catalog = self.deref(&root_obj)?;
        let dict = catalog
            .as_dict()
            .ok_or_else(|| Error::Structure("/Root is not a dictionary".into()))?
            .clone();

        // If /Type is present it must be /Catalog (many writers omit it).
        if let Some(t) = dict.get(b"Type".as_slice()) {
            if t.as_name() != Some(b"Catalog") {
                return Err(Error::Structure(format!(
                    "/Root /Type is /{}, expected /Catalog",
                    t.as_name()
                        .map(|n| String::from_utf8_lossy(n).into_owned())
                        .unwrap_or_else(|| "<non-name>".into())
                )));
            }
        }
        self.catalog = dict;
        Ok(())
    }

    /// The page objects `RecoveryRule::TemplateReadAsPage` read as
    /// pages (none in a strictly opened document), recorded while the
    /// page tree was read. `rewrite` writes them as `/Type /Page`;
    /// region redaction refuses such a document.
    pub(crate) fn template_pages(&self) -> Vec<IndirectRef> {
        self.pages
            .iter()
            .filter(|p| p.template())
            .filter_map(|p| p.object_ref())
            .collect()
    }

    fn load_pages(&mut self) -> Result<(), Error> {
        let pages_obj = self
            .catalog
            .get(b"Pages".as_slice())
            .ok_or_else(|| Error::Structure("catalog has no /Pages".into()))?
            .clone();
        let pages_dict = self.deref(&pages_obj)?;
        let dict = pages_dict
            .as_dict()
            .ok_or_else(|| Error::Structure("/Pages is not a dictionary".into()))?
            .clone();
        let root_ref = pages_obj.as_ref();

        let mut visited: HashSet<IndirectRef> = HashSet::new();
        let mut nodes: u64 = 0;
        let mut pages = Vec::new();
        self.walk_page_tree(
            &dict,
            root_ref,
            None,
            true,
            &InheritedAttrs::default(),
            0,
            &mut visited,
            &mut nodes,
            &mut pages,
        )?;

        // Verify /Count consistency on the root node (best-effort check;
        // intermediate counts are not re-validated).
        if let Some(count) = dict.get(b"Count".as_slice()).and_then(|o| o.as_i64()) {
            if count >= 0 && count as usize != pages.len() {
                return Err(Error::Structure(format!(
                    "page tree /Count {count} but {} leaf pages found",
                    pages.len()
                )));
            }
        }
        self.pages = pages;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_page_tree(
        &self,
        node: &Dict,
        node_ref: Option<IndirectRef>,
        parent_ref: Option<IndirectRef>,
        linked_above: bool,
        inherited: &InheritedAttrs,
        depth: u32,
        visited: &mut HashSet<IndirectRef>,
        nodes: &mut u64,
        pages: &mut Vec<Page>,
    ) -> Result<(), Error> {
        if depth > self.limits.max_page_tree_depth {
            return Err(Error::LimitExceeded {
                limit: "max_page_tree_depth",
                max: self.limits.max_page_tree_depth as u64,
            });
        }
        *nodes += 1;
        if *nodes > self.limits.max_page_tree_nodes {
            return Err(Error::LimitExceeded {
                limit: "max_page_tree_nodes",
                max: self.limits.max_page_tree_nodes,
            });
        }
        if let Some(r) = node_ref {
            if !visited.insert(r) {
                return Err(Error::CycleDetected {
                    context: "page tree",
                });
            }
        }

        // Merge inheritable attributes (this node wins over ancestors).
        let mut attrs = inherited.clone();
        if let Some(obj) = node.get(b"MediaBox".as_slice()) {
            let v = self.deref(obj)?;
            attrs.media_box =
                Some(Rect::from_object(&v).ok_or_else(|| {
                    Error::Structure("/MediaBox is not a 4-number rectangle".into())
                })?);
        }
        if let Some(obj) = node.get(b"CropBox".as_slice()) {
            let v = self.deref(obj)?;
            attrs.crop_box =
                Some(Rect::from_object(&v).ok_or_else(|| {
                    Error::Structure("/CropBox is not a 4-number rectangle".into())
                })?);
        }
        if let Some(obj) = node.get(b"Rotate".as_slice()) {
            let v = self.deref(obj)?;
            let rot = v
                .as_i64()
                .ok_or_else(|| Error::Structure("/Rotate is not an integer".into()))?;
            if rot % 90 != 0 {
                return Err(Error::Structure(format!(
                    "/Rotate {rot} is not a multiple of 90"
                )));
            }
            attrs.rotate = Some(rot);
        }
        if let Some(obj) = node.get(b"Resources".as_slice()) {
            attrs.resources = Some(self.deref(obj)?);
        }

        // Determine node kind. A node with a /Kids array is intermediate
        // even if /Type is missing or wrongly says /Page; otherwise it is
        // a leaf page. Any other /Type is a structural error — except, in
        // recovery mode, /Template (a page object that ISO 32000-2 Table
        // 31 keeps outside the page tree) on an indirect node without
        // /Kids, linked by /Parent up to the root (every node naming the
        // node that lists it), and not named by the trailer: read as a
        // page, as the major readers read it. With /Kids, or without that
        // /Parent chain — through which they inherit — they differ; any
        // other type names an object with another role.
        let has_kids = node.contains_key(b"Kids".as_slice());
        let linked = node_ref.is_some()
            && linked_above
            && (depth == 0
                || (parent_ref.is_some()
                    && node.get(b"Parent".as_slice()).and_then(|o| o.as_ref()) == parent_ref));
        let named_by_trailer = || {
            self.xref
                .trailer
                .values()
                .any(|v| v.as_ref().is_some() && v.as_ref() == node_ref)
        };
        let mut template = false;
        let type_name = node.get(b"Type".as_slice()).and_then(|o| o.as_name());
        let is_intermediate = match type_name {
            Some(t) if t == b"Pages" => true,
            Some(t) if t == b"Page" => has_kids,
            None => has_kids,
            Some(t)
                if t == b"Template"
                    && self.lenient
                    && !has_kids
                    && depth > 0
                    && linked
                    && !named_by_trailer() =>
            {
                template = true;
                self.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::TemplateReadAsPage,
                    detail: format!("page {}: /Type /Template", pages.len() + 1),
                });
                false
            }
            Some(other) => {
                return Err(Error::Structure(format!(
                    "unexpected /Type /{} in page tree",
                    String::from_utf8_lossy(other)
                )))
            }
        };

        if is_intermediate {
            let kids_obj = node
                .get(b"Kids".as_slice())
                .ok_or_else(|| Error::Structure("page tree node has no /Kids".into()))?;
            let kids = self.deref(kids_obj)?;
            let kids = kids
                .as_array()
                .ok_or_else(|| Error::Structure("/Kids is not an array".into()))?;
            for kid in kids {
                let kid_obj = self.deref(kid)?;
                let kid_dict = kid_obj
                    .as_dict()
                    .ok_or_else(|| Error::Structure("/Kids entry is not a dictionary".into()))?;
                self.walk_page_tree(
                    kid_dict,
                    kid.as_ref(),
                    node_ref,
                    linked,
                    &attrs,
                    depth + 1,
                    visited,
                    nodes,
                    pages,
                )?;
            }
            return Ok(());
        }

        let degenerate =
            |r: &Rect| !(r.urx - r.llx).abs().is_normal() || !(r.ury - r.lly).abs().is_normal();
        let media_box = match attrs.media_box {
            Some(mb) if self.lenient && degenerate(&mb) => {
                // Recovery rule: a zero-area /MediaBox is as unusable as
                // a missing one; US Letter, as every major reader.
                self.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::MediaBoxDefault,
                    detail: format!("page {}: degenerate /MediaBox", pages.len() + 1),
                });
                attrs.crop_box = None;
                Rect {
                    llx: 0.0,
                    lly: 0.0,
                    urx: 612.0,
                    ury: 792.0,
                }
            }
            Some(mb) => mb,
            None if self.lenient => {
                // Recovery rule: US Letter, what every major reader
                // assumes. Table 30 requires /MediaBox, so strict mode
                // refuses below.
                self.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::MediaBoxDefault,
                    detail: format!("page {}", pages.len() + 1),
                });
                Rect {
                    llx: 0.0,
                    lly: 0.0,
                    urx: 612.0,
                    ury: 792.0,
                }
            }
            None => {
                return Err(Error::Structure(format!(
                    "page {} has no MediaBox (not set on page or any ancestor)",
                    pages.len() + 1
                )))
            }
        };
        let crop_box = match attrs.crop_box {
            Some(cb) if self.lenient && degenerate(&cb) => {
                // Recovery rule: a zero-area /CropBox would render
                // nothing; the media box is used instead.
                self.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::MediaBoxDefault,
                    detail: format!("page {}: degenerate /CropBox ignored", pages.len() + 1),
                });
                media_box
            }
            Some(cb)
                if self.lenient && {
                    // The crop box is used as its intersection with the
                    // media box (Table 30); an empty intersection renders
                    // nothing.
                    let (x0, x1) = (cb.llx.max(media_box.llx), cb.urx.min(media_box.urx));
                    let (y0, y1) = (cb.lly.max(media_box.lly), cb.ury.min(media_box.ury));
                    !(x1 - x0).is_normal() || x1 <= x0 || !(y1 - y0).is_normal() || y1 <= y0
                } =>
            {
                self.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::MediaBoxDefault,
                    detail: format!(
                        "page {}: /CropBox outside the media box ignored",
                        pages.len() + 1
                    ),
                });
                media_box
            }
            Some(cb) => cb,
            None => media_box,
        };
        let rotate = attrs.rotate.unwrap_or(0);
        let contents = node.get(b"Contents".as_slice()).cloned();
        pages.push(Page::new(
            pages.len(),
            node_ref,
            media_box,
            crop_box,
            rotate,
            attrs.resources.clone(),
            contents,
        ));
        if template {
            pages.last_mut().expect("just pushed").mark_template();
        }
        Ok(())
    }
}

/// Counters of a document read by [`Document::work_mark`].
#[derive(Clone)]
pub(crate) struct WorkMark {
    raw_cr: u64,
    warnings: (Vec<crate::Warning>, u64, u64),
    objstms: std::collections::HashSet<u32>,
    objstm_bytes: u64,
    resource_dicts: HashSet<IndirectRef>,
    fonts: (std::collections::HashSet<(IndirectRef, crate::Limits)>, u64),
}

/// What the current top-level operation has read, dropped when it ends.
#[derive(Clone, Debug, Default)]
struct OperationReads {
    /// The indirect objects read from the file: one read again is charged
    /// ([`Document::charge_reread`]).
    objects: HashSet<IndirectRef>,
    /// The resources and resource-category dictionaries
    /// [`Document::resolve_resource`] read, kept so that a lookup at every
    /// operator reads them once; `dict_bytes` (estimated) of them, at most
    /// [`RESOURCE_DICT_CACHE_BYTES`].
    dicts: HashMap<IndirectRef, Arc<Object>>,
    dict_bytes: usize,
}

/// The most [`OperationReads::dicts`] keeps; a dictionary that does not
/// fit is read again, charged.
const RESOURCE_DICT_CACHE_BYTES: usize = 16 << 20;

/// A read again of fewer bytes than this is uncharged
/// ([`Document::decoded_budget_scope`]): dictionaries such as a page's are
/// read several times by every operation.
const REREAD_FREE_BYTES: usize = 4096;

/// A dictionary [`Document::deref_resource_dict`] returns.
enum ResourceDict<'o> {
    Borrowed(&'o Object),
    Owned(Object),
    Shared(Arc<Object>),
}

impl std::ops::Deref for ResourceDict<'_> {
    type Target = Object;
    fn deref(&self) -> &Object {
        match self {
            ResourceDict::Borrowed(o) => o,
            ResourceDict::Owned(o) => o,
            ResourceDict::Shared(o) => o,
        }
    }
}

/// Guard returned by [`Document::decoded_budget_scope`].
pub(crate) struct DecodedBudgetScope<'a> {
    doc: &'a Document,
    outer: bool,
}

impl Drop for DecodedBudgetScope<'_> {
    fn drop(&mut self) {
        let depth = self.doc.budget_scope_depth.get();
        self.doc.budget_scope_depth.set(depth.saturating_sub(1));
        if self.outer {
            self.doc.decoded_budget.set(self.doc.fresh_decoded_budget());
            *self.doc.reads.borrow_mut() = OperationReads::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catalog 1, pages 2 and page 3 plain; 10 (`11 0 R`) and 12
    /// (`45 0 R`, undefined) in object stream 50; xref stream 51.
    fn compressed_links() -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut rows = Vec::new();
        for (n, b) in [
            (1, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >>"),
            (11, "<< /K 1 >>"),
        ] {
            rows.push((n, 1u8, out.len() as u32, 0u16));
            out.extend(format!("{n} 0 obj\n{b}\nendobj\n").as_bytes());
        }
        let body = "10 0 12 7 11 0 R 45 0 R";
        rows.push((50, 1, out.len() as u32, 0));
        out.extend(format!("50 0 obj\n<< /Type /ObjStm /N 2 /First 10 /Length {} >>\nstream\n{body}\nendstream\nendobj\n", body.len()).as_bytes());
        rows.push((10, 2, 50, 0));
        rows.push((12, 2, 50, 1));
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
        out.extend(
            format!("51 0 obj\n<< /Type /XRef /W [1 4 2] /Index [{index}] /Size 52 /Root 1 0 R /Length {} >>\nstream\n", data.len()).as_bytes(),
        );
        out.extend(data);
        out.extend(format!("\nendstream\nendobj\nstartxref\n{x}\n%%EOF\n").as_bytes());
        out
    }

    #[test]
    fn one_hop_resolution_returns_a_compressed_link_as_it_is() {
        let doc = Document::from_bytes(&compressed_links()).unwrap();
        let next = Object::Ref(IndirectRef::new(11, 0));
        assert_eq!(doc.resolve_one_hop(IndirectRef::new(10, 0)).unwrap(), next);
        assert_eq!(
            doc.resolve_defined_one_hop(IndirectRef::new(10, 0))
                .unwrap(),
            next
        );
        assert!(doc
            .resolve(IndirectRef::new(10, 0))
            .unwrap()
            .as_dict()
            .is_some());
    }

    #[test]
    fn a_compressed_link_to_an_undefined_object() {
        // Null for `resolve` (§7.3.10); `resolve_defined` refuses it, as
        // it refuses a plain link to an undefined object.
        let doc = Document::from_bytes(&compressed_links()).unwrap();
        assert_eq!(doc.resolve(IndirectRef::new(12, 0)).unwrap(), Object::Null);
        assert!(matches!(
            doc.resolve_defined(IndirectRef::new(12, 0)),
            Err(Error::MissingReference { .. })
        ));
    }

    #[test]
    fn reset_work_drops_what_was_cached_since_the_mark() {
        // An object in an object stream decoded after the mark: its
        // stream is cached and its bytes charged; reset_work drops the
        // stream but refunds nothing — a replay decodes it, and pays,
        // again.
        let data = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/objstm.pdf"
        ))
        .unwrap();
        let doc = Document::from_bytes(&data).unwrap();
        // Opening the document read the stream already: start without it.
        doc.objstm_cache.borrow_mut().clear();
        doc.objstm_cached_bytes.set(0);
        let _scope = doc.decoded_budget_scope();
        let mark = doc.work_mark();
        let before = doc.decoded_left();
        doc.resolve(IndirectRef::new(5, 0)).unwrap();
        assert!(!doc.objstm_cache.borrow().is_empty());
        let after = doc.decoded_left();
        assert!(after < before);
        doc.reset_work(&mark);
        assert!(doc.objstm_cache.borrow().is_empty());
        assert_eq!(doc.objstm_cached_bytes.get(), mark.objstm_bytes);
        assert_eq!(doc.decoded_left(), after, "no refund");
        doc.resolve(IndirectRef::new(5, 0)).unwrap();
        assert!(doc.decoded_left() < after, "charged again");
    }

    #[test]
    fn reset_work_keeps_the_fonts_cached_before_the_mark() {
        // Fonts load once per (dictionary, limits): entries under three
        // limits. Outer mark after A, inner mark after B; C loaded last.
        // The inner reset keeps A and B, the outer one A; each kept font
        // is a cache hit (nothing decoded), each dropped one decodes again.
        let doc = Document::from_bytes(&font_doc(PLAIN)).unwrap();
        let _fonts = doc.font_cache_scope();
        let _scope = doc.decoded_budget_scope();
        let limits = |n: u64| crate::Limits::default().with_max_total_decoded_bytes(1 << (30 + n));
        let me = &doc as *const Document as usize;
        let cached = || FONT_CACHE.with(|c| c.borrow().get(&me).map_or(0, |f| f.fonts.len()));
        let bytes = || FONT_CACHE.with(|c| c.borrow().get(&me).map_or(0, |f| f.bytes));
        load(&doc, &limits(0)).unwrap();
        let outer = doc.work_mark();
        let (n_a, b_a) = (cached(), bytes());
        load(&doc, &limits(1)).unwrap();
        let inner = doc.work_mark();
        let (n_ab, b_ab) = (cached(), bytes());
        load(&doc, &limits(2)).unwrap();
        assert_eq!((n_a, n_ab, cached()), (1, 2, 3));
        doc.reset_work(&inner);
        assert_eq!((cached(), bytes()), (n_ab, b_ab));
        doc.reset_work(&outer);
        assert_eq!((cached(), bytes()), (n_a, b_a));
        let left = doc.decoded_left();
        load(&doc, &limits(0)).unwrap();
        assert_eq!(doc.decoded_left(), left, "A: a hit");
        load(&doc, &limits(1)).unwrap();
        assert!(doc.decoded_left() < left, "B: loaded again");
        assert_eq!(cached(), 2);
    }

    /// A one-page document drawing `/F` (object 5, a TrueType font
    /// over the bundled Liberation program, with `tounicode` as its
    /// ToUnicode CMap body).
    fn font_doc(tounicode: &str) -> Vec<u8> {
        let ff = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fonts/liberation/LiberationSans-Regular.ttf"
        ))
        .unwrap();
        let widths = vec!["500"; 95].join(" ");
        let objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Font << /F 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
            b"<< /Length 30 >>\nstream\nBT /F 10 Tf 10 10 Td (ab) Tj ET\nendstream".to_vec(),
            format!(
                "<< /Type /Font /Subtype /TrueType /BaseFont /LiberationSans /FirstChar 32 \
                 /LastChar 126 /Widths [{widths}] /Encoding /WinAnsiEncoding \
                 /FontDescriptor 6 0 R /ToUnicode 8 0 R >>"
            )
            .into_bytes(),
            b"<< /Type /FontDescriptor /FontName /LiberationSans /Flags 32 /FontBBox [-200 -300 1200 1000] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>".to_vec(),
            [format!("<< /Length {} /Length1 {} >>\nstream\n", ff.len(), ff.len()).into_bytes(), ff, b"\nendstream".to_vec()].concat(),
            [format!("<< /Length {} >>\nstream\n", tounicode.len()).into_bytes(), tounicode.as_bytes().to_vec(), b"\nendstream".to_vec()].concat(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    const PLAIN: &str = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
        1 begincodespacerange <00> <FF> endcodespacerange \
        1 beginbfchar <61> <0041> endbfchar endcmap end end";

    fn load(doc: &Document, limits: &crate::Limits) -> Result<crate::font::Font, Error> {
        let res = doc.pages()[0].resources().cloned().unwrap();
        crate::font::load_font(doc, &res, b"F", limits)
    }

    /// Inside a scope a font loads once; other limits load it afresh
    /// (and may refuse it); outside a scope, and once the outermost one
    /// ends, nothing is kept.
    #[test]
    fn fonts_are_kept_per_scope_and_limits() {
        let doc = Document::from_bytes(&font_doc(PLAIN)).unwrap();
        let d = crate::Limits::default();
        let small = crate::Limits::default().with_max_stream_bytes(1000);
        let same = |a: &crate::font::Font, b: &crate::font::Font| match (a, b) {
            (crate::font::Font::Simple(a), crate::font::Font::Simple(b)) => {
                std::rc::Rc::ptr_eq(a, b)
            }
            _ => false,
        };
        let outside = (load(&doc, &d).unwrap(), load(&doc, &d).unwrap());
        assert!(!same(&outside.0, &outside.1), "no scope, no cache");
        {
            let _s = doc.font_cache_scope();
            let a = load(&doc, &d).unwrap();
            {
                let _inner = doc.font_cache_scope();
                assert!(same(&a, &load(&doc, &d).unwrap()));
            }
            assert!(
                same(&a, &load(&doc, &d).unwrap()),
                "an inner scope keeps the fonts"
            );
            assert!(
                load(&doc, &small).is_err(),
                "other limits are not given the cached font"
            );
            assert!(same(&a, &load(&doc, &d).unwrap()));
        }
        let me = &doc as *const Document as usize;
        assert!(
            FONT_CACHE.with(|c| !c.borrow().contains_key(&me)),
            "the entry goes with the scope"
        );
    }

    /// A kept font records the warnings, and the count of those dropped,
    /// its load recorded — each time it is used.
    #[test]
    fn kept_fonts_record_their_warnings_each_time() {
        let entries: String = (0..1500)
            .map(|i| format!("<{:02x}> <41>\n", i % 256))
            .collect();
        let cmap = format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
             1 begincodespacerange <00> <FF> endcodespacerange \
             1500 beginbfchar\n{entries}endbfchar endcmap end end"
        );
        let doc = Document::from_bytes(&font_doc(&cmap)).unwrap();
        let d = crate::Limits::default();
        let _s = doc.font_cache_scope();
        let mut seen = Vec::new();
        for _ in 0..3 {
            let before = doc.warnings_dropped();
            load(&doc, &d).unwrap();
            seen.push((doc.take_warnings().len(), doc.warnings_dropped() - before));
        }
        assert!(seen[0].0 > 0 && seen[0].1 > 0, "{seen:?}");
        assert_eq!(seen[1], seen[0]);
        assert_eq!(seen[2], seen[0]);
    }

    /// A document stays movable across threads and unwind-safe.
    #[test]
    fn documents_stay_send_and_unwind_safe() {
        fn check<T: Send + std::panic::UnwindSafe>() {}
        check::<Document>();
    }

    #[test]
    fn an_inspection_leaves_no_trace() {
        // Every object of the fixture but the catalog lives in an object
        // stream: resolving one decodes and caches the stream.
        let data = include_bytes!("../tests/fixtures/objstm.pdf");
        let doc = Document::from_bytes(data).unwrap();
        let _ = doc.take_warnings();
        // Loading decoded the stream for the page tree; start without it
        // so the inspection is the one that decodes it.
        doc.objstm_cache.borrow_mut().clear();
        doc.objstm_cached_bytes.set(0);
        let (budget, bytes) = (doc.ref_budget.get(), doc.objstm_cached_bytes.get());
        let keys = doc.objstm_cache.borrow().len();
        let n = doc.without_side_effects(|| {
            let mut n = 0;
            for i in 1..10 {
                if doc
                    .resolve(IndirectRef {
                        number: i,
                        generation: 0,
                    })
                    .is_ok()
                {
                    n += 1;
                }
            }
            let _ = doc.resolve(IndirectRef {
                number: 999,
                generation: 0,
            });
            n
        });
        assert!(n > 1, "the inspection resolved objects");
        assert_eq!(keys, 0);
        assert_eq!(doc.ref_budget.get(), budget);
        assert_eq!(doc.objstm_cached_bytes.get(), bytes);
        assert_eq!(doc.objstm_cache.borrow().len(), keys);
        assert!(doc.warnings().is_empty());
    }
}
