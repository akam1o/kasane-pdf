//! Non-fatal findings: input that deviates from ISO 32000-1 in a way
//! the engine can process *exactly* anyway, recorded instead of
//! refused.
//!
//! The strict parser still refuses everything it cannot process
//! exactly (`Error::Structure`, `Error::Unsupported`, …). A
//! [`Warning`] is the third outcome between a clean pass and a
//! refusal: the result is complete and correct for the bytes that are
//! there, but the file was not conforming and a reader that wants to
//! know should look. Warnings accumulate on the [`Document`] that
//! produced them (every operation — render, extract, rewrite — appends
//! to the same list) and are read with [`Document::take_warnings`] or
//! [`Document::warnings`]. The list is bounded by
//! [`MAX_WARNINGS`]; overflow is counted, never lost silently
//! ([`Document::warnings_dropped`]).
//!
//! What is *not* a warning: an approximation the renderer had to make
//! (a substituted font, an ICC profile it could not evaluate) — those
//! are reported on the result itself (`RenderedPage::font_substitutions`,
//! `RenderedPage::color_approximations`); a damaged cross-reference
//! table rebuilt by `Document::from_bytes_recovering` — that is a
//! `RecoveryReport`.
//!
//! [`Document`]: crate::Document
//! [`Document::take_warnings`]: crate::Document::take_warnings
//! [`Document::warnings`]: crate::Document::warnings
//! [`Document::warnings_dropped`]: crate::Document::warnings_dropped

use std::fmt;

/// Most warnings a [`Document`](crate::Document) retains; further ones
/// are counted in `warnings_dropped()`.
pub const MAX_WARNINGS: usize = 1024;

/// A non-fatal deviation from the specification that the engine
/// processed exactly and recorded.
///
/// New variants may be added in minor releases; match with a wildcard
/// arm.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// A `/FlateDecode` stream ended after a complete sync-flush block
    /// (`00 00 FF FF`) without the final block and the Adler-32
    /// checksum (§7.4.4.2 requires a complete zlib stream). Every
    /// deflate block before the end was complete, so `decoded_bytes`
    /// bytes were decoded exactly as written; what cannot be verified
    /// is the checksum. A stream that ends *inside* a block is still
    /// refused with `Error::Parse`.
    UnterminatedFlateStream {
        /// Bytes the stream decoded to.
        decoded_bytes: usize,
    },
    /// A `bfchar` / `bfrange` entry of a `/ToUnicode` CMap (§9.10.3)
    /// could not be read — a hex string that is not hexadecimal, a
    /// destination that is not UTF-16BE — and was skipped. Codes it
    /// would have mapped stay unmapped (`CharInfo::unicode == None`);
    /// nothing is guessed in their place.
    MalformedToUnicodeEntry {
        /// What was wrong, as the parser saw it.
        detail: String,
    },
    /// An indirect reference to an object the file does not define —
    /// no cross-reference entry for that object number and generation,
    /// or a free entry. §7.3.10 requires a conforming reader to treat
    /// such a reference as the null object, so the engine does, and
    /// records it once per reference. A reference whose entry *exists*
    /// but points at damage is still `Error::Parse` /
    /// `Error::MissingReference` (that is corruption, not an undefined
    /// object).
    UndefinedReference {
        /// The reference that resolved to null.
        reference: crate::IndirectRef,
    },
    /// A content stream ended with a block still open — `q` without
    /// `Q`, `BT` without `ET`, `BMC`/`BDC` without `EMC`, `BX` without
    /// `EX`. The closing operators were supplied at the end of the
    /// stream, where nothing further could depend on them, so the
    /// result is exact; the file is not conforming (§7.8.2).
    UnterminatedContentBlock {
        /// Which block(s), as the parser saw them.
        detail: String,
    },
    /// A rendering intent that is not one of the four names of
    /// §8.6.5.8. Treated as `RelativeColorimetric`, the intent a
    /// reader falls back to; this engine applies no colour management
    /// that would depend on it, so the output is unaffected.
    UnknownRenderingIntent {
        /// The name as written.
        name: String,
    },
    /// A stream filter's input ended with a fragment that encodes no
    /// data — an `ASCII85Decode` final group of one character (§7.4.3
    /// allows 2 to 4). Every byte the stream encodes was produced; the
    /// fragment was ignored.
    IgnoredFilterFragment {
        /// The filter.
        filter: &'static str,
        /// What the fragment was.
        detail: String,
    },
    /// A recovery-mode rule was applied: the input was reinterpreted
    /// the way every major reader does, without a basis in the
    /// specification. Recorded only on a document opened with
    /// `Document::from_bytes_recovering` (see
    /// `Document::recovery_mode`); a strict document refuses the same
    /// input with an error.
    RecoveryApplied {
        /// Which rule.
        rule: RecoveryRule,
        /// What was found.
        detail: String,
    },
    /// A string of the encryption dictionary is longer than its
    /// revision specifies (`/O` `/U`: 32 bytes for revisions 2–4, 48 for
    /// 5–6; `/OE` `/UE`: 32; `/Perms`: 16 — ISO 32000-2 Tables 21–22).
    /// Some writers pad them; the specified leading bytes are used and
    /// the rest is ignored, as every reader does.
    OverlongEncryptionEntry {
        /// The entry (`O`, `U`, `OE`, `UE` or `Perms`).
        key: &'static str,
        /// Its length in bytes.
        length: usize,
        /// The length the revision specifies.
        specified: usize,
    },
    /// Literal strings in a content stream or in objects hold an
    /// unescaped carriage return (for objects, reported once per
    /// document with the count at that point). kasane reads one — alone or as CRLF — as a single line
    /// feed, as §7.3.4.2 says; Poppler and pdf.js keep the bytes. The
    /// strings' bytes (glyph codes, and the positions that follow from
    /// them) therefore differ between readers; `redact` refuses them.
    LiteralStringCarriageReturn {
        /// How many such strings.
        strings: u64,
    },
}

/// The recovery-mode reinterpretations (see
/// [`Warning::RecoveryApplied`]). Each has one reading shared by the
/// major readers (or, where stated, by two of the three) and none in
/// ISO 32000-1; none is applied in strict mode. New rules may be added in minor releases; match with a
/// wildcard arm.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecoveryRule {
    /// A page without `/MediaBox` on itself or any ancestor (required
    /// by Table 30) is given US Letter, 612 × 792 points.
    MediaBoxDefault,
    /// A `Q` with no saved state to restore is ignored.
    IgnoredRestoreWithoutSave,
    /// An operator the engine does not know, outside a `BX`/`EX`
    /// section, is dropped with its operands.
    IgnoredUnknownOperator,
    /// A graphics-state or colour operator between path construction
    /// and the painting operator (§8.2 Figure 9 forbids it) is applied
    /// where it stands, before the path is painted.
    OperatorInsidePathObject,
    /// An `/Annots` entry that is not a dictionary, or an appearance
    /// state that is not a stream, is skipped — nothing is drawn for
    /// it (Table 164 / §12.5.5 require a dictionary and a stream).
    IgnoredInvalidAnnotation,
    /// A font resource that is missing or not a dictionary is replaced
    /// by Helvetica (drawn with the bundled substitute, reported as a
    /// substitution) so the text is shown rather than lost.
    DefaultFontSubstituted,
    /// A `BDC` property name with no entry in `/Properties` is treated
    /// as a marked-content sequence without properties (visible).
    IgnoredUndefinedProperty,
    /// A `/Differences` element that is neither an integer nor a name
    /// is skipped (§9.6.6.1).
    IgnoredInvalidEncodingEntry,
    /// An image `/SMask` that is not a stream (typically the name
    /// `/None`, which only an ExtGState may carry) is treated as no
    /// soft mask.
    IgnoredInvalidSoftMask,
    /// A revision-4 file encryption key shorter than 128 bits is
    /// extended to 16 bytes with zeros before the object keys are
    /// derived (Algorithm 1). Acrobat does this and pdf.js follows it;
    /// ISO 32000 uses the key as is, so a strict document derives the
    /// specified object keys and such a file's data does not decrypt.
    PaddedShortEncryptionKey,
    /// An operator with a fixed number of operands that opens or closes
    /// no block, given too few or too many, is kept uninterpreted
    /// ([`Operation::Unknown`](crate::Operation::Unknown), with all its
    /// operands) and not drawn. No reading is shared: Poppler uses the
    /// last operands, MuPDF the first (or zeros for missing ones), so
    /// what follows may be drawn under another state than other readers
    /// show; region redaction refuses the page.
    IgnoredWrongOperandCount,
    /// A form XObject without the required `/BBox` (Table 93), or with
    /// `/BBox null`, is drawn without the clip a `/BBox` would set (as
    /// MuPDF does; Poppler does not draw it). Its extent is not known:
    /// region redaction refuses it. A `/BBox` that is present but not a
    /// rectangle stays an error.
    UnclippedFormWithoutBBox,
    /// A type 2 or type 3 function (one input, §7.10.3–4) whose
    /// `/Domain` gives more inputs uses the first and ignores the rest
    /// (as MuPDF does; Poppler does not draw it).
    FunctionExtraInputsIgnored,
    /// A shading whose function yields more outputs than its colour
    /// space has components uses the first ones (as MuPDF does; Poppler
    /// does not draw it). Fewer outputs stay an error: no value is
    /// defined for the missing components.
    ShadingOutputsTruncated,
    /// An image whose JBIG2 page or JPEG frame is not the size its
    /// dictionary says is decoded at the codestream's own size, and its
    /// samples are read, in order, as rows of the dictionary's size — as
    /// Poppler and MuPDF both read it. Reported as an image
    /// approximation. A codestream with fewer samples than the
    /// dictionary needs stays an error (the readers pad differently).
    /// Image redaction keeps refusing such an image.
    ImageSamplesReadAtDictionarySize,
    /// A `BT` inside a text object (§9.4.1: text objects do not nest)
    /// sets the text matrix and the text line matrix to the identity,
    /// and the text object goes on until its `ET` — as Poppler, MuPDF
    /// and pdf.js read it. Region redaction refuses such content.
    NestedBeginTextResetsMatrices,
    /// A page tree node without `/Kids` whose `/Type` is `/Template` — a
    /// page object kept outside the page tree (Table 30 requires
    /// `/Page`; ISO 32000-2 Table 31 also allows `/Template`, for named
    /// pages, §12.7.7 there) — is read as a page, with the
    /// attributes it inherits, as Poppler, MuPDF and pdf.js read it,
    /// when it is an indirect object linked to the root by `/Parent`
    /// (each node naming the node that lists it) and not named by the
    /// trailer. Otherwise, and for any other type (an object with
    /// another role), it stays an error.
    /// `rewrite` and the content editors write it as `/Type /Page`
    /// (an incremental save leaves it as it is); region redaction
    /// refuses such a document.
    TemplateReadAsPage,
    /// A `/FlateDecode` stream whose deflate data is complete (its final
    /// block ends) but whose Adler-32 checksum does not match, or is
    /// missing or incomplete (RFC 1950 requires it; §7.4.4.2), is
    /// decoded as written — as Poppler, MuPDF and pdf.js read it: the
    /// streams read through the document (content, forms, fonts,
    /// profiles) and image data. Deflate data that is corrupt, or ends
    /// before its final block, stays an error; so does such a stream in
    /// a cross-reference or object stream, a function, or an image
    /// region edit. Redaction refuses a document whose output would
    /// copy such a stream unchanged.
    FlateChecksumIgnored,
    /// A `Tj` or `TJ` in a text object before any font is selected
    /// (§9.3.1 requires `Tf` first) shows nothing: no glyph drawn or
    /// extracted, the text position not moved, `TJ` numbers not
    /// applied — as Poppler, MuPDF and pdf.js read it. `'` and `"`
    /// without a font stay errors (MuPDF still moves to the next line);
    /// region redaction refuses such content.
    IgnoredShowWithoutFont,
    /// A catalog `/AcroForm` that is not a dictionary (§12.7.2: a
    /// dictionary), or a reference to null or to an undefined object, is
    /// read as absent — no `/NeedAppearances`, `/DR`, `/DA` or `/Q`, the
    /// widgets drawn as in a document without a form — as Poppler,
    /// MuPDF and pdf.js read it. Region redaction refuses such a
    /// document; filling a field stays an error.
    IgnoredInvalidAcroForm,
    /// An annotation whose `/AP /N` has two or more states, one of them
    /// `/Off`, no `/AS` naming a state and (a widget) no field `/V` —
    /// drawn differently by the readers, so refused in strict mode — is
    /// drawn as two of Poppler, MuPDF and pdf.js draw it: a check box or
    /// radio button draws `/Off`, as Poppler and pdf.js (MuPDF draws
    /// nothing; with `/NeedAppearances` all three draw nothing, and so
    /// does kasane-pdf); any other annotation, a push button included,
    /// draws nothing, as MuPDF and pdf.js (Poppler draws `/Off`). The one rule adopted from a
    /// majority, not a shared, reading. Region redaction refuses such a
    /// document.
    UnselectedAppearanceState,
    /// A `/ToUnicode` CMap without `begincodespacerange` (§9.10.3
    /// requires one) is read as a CMap of the font's code width — one
    /// byte for a simple font, two for a composite font whose CMap has
    /// two-byte codes only — each mapping's source by its value, as
    /// Poppler, MuPDF and pdf.js read it. A composite font with codes of
    /// other widths stays an error. Region redaction refuses text in such
    /// a font.
    ToUnicodeCodespaceAssumed,
}

impl fmt::Display for RecoveryRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RecoveryRule::MediaBoxDefault => "page without /MediaBox given US Letter",
            RecoveryRule::IgnoredRestoreWithoutSave => "Q without a saved state ignored",
            RecoveryRule::IgnoredUnknownOperator => "unknown operator dropped",
            RecoveryRule::OperatorInsidePathObject => {
                "operator inside a path object applied before painting"
            }
            RecoveryRule::IgnoredInvalidAnnotation => "invalid annotation entry skipped",
            RecoveryRule::DefaultFontSubstituted => "missing font resource replaced by Helvetica",
            RecoveryRule::IgnoredUndefinedProperty => {
                "undefined /Properties name treated as plain marked content"
            }
            RecoveryRule::IgnoredInvalidEncodingEntry => "invalid /Differences entry skipped",
            RecoveryRule::IgnoredInvalidSoftMask => "image /SMask that is not a stream ignored",
            RecoveryRule::PaddedShortEncryptionKey => {
                "revision-4 encryption key shorter than 128 bits zero-padded to 16 bytes"
            }
            RecoveryRule::IgnoredWrongOperandCount => {
                "operator with the wrong number of operands kept uninterpreted"
            }
            RecoveryRule::UnclippedFormWithoutBBox => "form XObject without /BBox drawn unclipped",
            RecoveryRule::FunctionExtraInputsIgnored => {
                "one-input function with more inputs in /Domain: the first used"
            }
            RecoveryRule::ShadingOutputsTruncated => {
                "shading function outputs beyond the colour space's components ignored"
            }
            RecoveryRule::ImageSamplesReadAtDictionarySize => {
                "image codestream of another size read as rows of the dictionary's size"
            }
            RecoveryRule::NestedBeginTextResetsMatrices => {
                "BT inside a text object read as resetting the text matrices"
            }
            RecoveryRule::TemplateReadAsPage => {
                "/Type /Template page object in the page tree read as a page"
            }
            RecoveryRule::IgnoredShowWithoutFont => "Tj or TJ without a font shows nothing",
            RecoveryRule::IgnoredInvalidAcroForm => {
                "/AcroForm that is not a dictionary read as absent"
            }
            RecoveryRule::UnselectedAppearanceState => {
                "appearance states with /Off and no /AS drawn as most readers draw them"
            }
            RecoveryRule::ToUnicodeCodespaceAssumed => {
                "/ToUnicode without a codespace read with the font's code width"
            }
            RecoveryRule::FlateChecksumIgnored => {
                "Flate stream with a wrong or missing Adler-32 checksum decoded as written"
            }
        })
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::UnterminatedFlateStream { decoded_bytes } => write!(
                f,
                "FlateDecode stream ends after a sync flush without a final block or checksum \
                 ({decoded_bytes} bytes decoded)"
            ),
            Warning::MalformedToUnicodeEntry { detail } => {
                write!(f, "ToUnicode entry skipped: {detail}")
            }
            Warning::UndefinedReference { reference } => write!(
                f,
                "reference {} {} R to an undefined object treated as null (§7.3.10)",
                reference.number, reference.generation
            ),
            Warning::UnterminatedContentBlock { detail } => {
                write!(
                    f,
                    "content stream ended with an open block, closed at the end: {detail}"
                )
            }
            Warning::LiteralStringCarriageReturn { strings } => write!(
                f,
                "{strings} literal string(s) hold an unescaped carriage return — read as a \
                 line feed (§7.3.4.2); readers differ"
            ),
            Warning::UnknownRenderingIntent { name } => {
                write!(f, "rendering intent /{name} is not one of §8.6.5.8; treated as RelativeColorimetric")
            }
            Warning::IgnoredFilterFragment { filter, detail } => {
                write!(
                    f,
                    "{filter}: trailing fragment that encodes no data ignored ({detail})"
                )
            }
            Warning::OverlongEncryptionEntry {
                key,
                length,
                specified,
            } => write!(
                f,
                "/Encrypt /{key} is {length} bytes; the first {specified} are used"
            ),
            Warning::RecoveryApplied { rule, detail } => {
                write!(f, "recovery: {rule} ({detail})")
            }
        }
    }
}

/// Bounded sink the engine appends to.
#[derive(Debug, Default)]
pub(crate) struct WarningSink {
    pub(crate) list: Vec<Warning>,
    pub(crate) dropped: u64,
    /// Recovery rules applied (`Warning::RecoveryApplied`), retained or
    /// not; never reset by `take_warnings`. Lets a caller tell whether a
    /// step of its own applied one.
    pub(crate) recoveries: u64,
}

impl WarningSink {
    pub(crate) fn push(&mut self, w: Warning) {
        if matches!(w, Warning::RecoveryApplied { .. }) {
            self.recoveries = self.recoveries.saturating_add(1);
        }
        // One record per undefined reference: the same dangling
        // reference is resolved again on every page that uses it.
        if matches!(w, Warning::UndefinedReference { .. }) && self.list.contains(&w) {
            return;
        }
        // One record of a catalog `/AcroForm` read as absent: it is read
        // again on every page with annotations (still counted above, as
        // each page applies the rule).
        if matches!(
            w,
            Warning::RecoveryApplied {
                rule: RecoveryRule::IgnoredInvalidAcroForm,
                ..
            }
        ) && self.list.contains(&w)
        {
            return;
        }
        if self.list.len() < MAX_WARNINGS {
            self.list.push(w);
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    pub(crate) fn extend(&mut self, ws: Vec<Warning>) {
        for w in ws {
            self.push(w);
        }
    }
}
