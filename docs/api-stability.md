# Public API stability — the contract from 0.2 on

kasane-pdf is 0.x: by Cargo's SemVer rules a *minor* bump (0.2 → 0.3)
may break, a *patch* bump (0.2.0 → 0.2.1) may not. 0.2.0 made the
breaking changes that the 0.1 audit scheduled (recorded below and in
`docs/migration-0.2.md`), so that from here on evolution is additive.

**How it is checked.** `scripts/semver-check.py` (the full gate's
*semver-checks* job) compares the checkout with the newest release's
package from crates.io (checked against the index's SHA-256), in two
steps:
1. *detection* — every lint of cargo-semver-checks runs
   (`--release-type patch`), whatever the version numbers say, but the
   ones the tool itself calls unnecessary (minor additions at the
   default level allow, such as `inherent_method_added`: 31 of 260 with
   0.51.0), which are recorded by name; every breaking-change lint must
   be listed as run.
   `cargo semver-checks check-release` on its own runs none from 0.11.0
   to 0.12.0 ("major change") and reports success; here a lint that can
   require a major update and did not run, zero checks, a build or
   rustdoc error, or a report that cannot be read is a failure;
2. *judgement* — each finding by its lint's required update: a breaking
   one (`major`) is allowed only by a version change Cargo treats as
   incompatible (0.y → 0.y+1) **and** a `## <version>` section here that
   names the lint and each item it reports (that the text explains them
   is checked by the reviewer, not the script); an addition (`minor`) by any version, as Cargo's 0.x
   rules allow. Every finding is listed with the reason it is allowed
   or refused (the job summary and its `semver-check` artifact: lint
   ids, public item paths, versions, and on a run that did not complete
   the tail of the tool's output); nothing is suppressed.

Between releases `main` has the released version, so a breaking change
fails the full gate until the version and this file are changed with it.

What cargo-semver-checks cannot see is not checked: it has no lint for a
function parameter's type (a `u32` argument becoming `u64` passes), nor
for behaviour — pixels, glyph bounds, substitute names, error texts —
which the sections below record by hand. The tool is the latest release
(the job records its version): it must read the stable toolchain's
rustdoc JSON.

## The surface (0.2)

| area | items | notes |
|---|---|---|
| loading | `Document::from_bytes`, `from_bytes_with_limits`, `from_bytes_recovering`, `from_bytes_recovering_with_limits`; since 0.3 `Document::open(&[u8], &OpenOptions)` | `&[u8]` in, owned `Document` out (copies once; the writers and the audit re-read the original bytes) |
| inspection | `pages()`, `page_count()`, `catalog()`, `trailer()`, `resolve()`, `deref()`, `header_version()`, `catalog_version()`, `page_contents()`, `page_operations*()`, `page_resource()`, `resolve_resource*()`; `Page` accessors; `Object` / `Dict` / `IndirectRef` | the object model is the engine's own |
| recovery | `Document::recovery() -> Option<&RecoveryReport>` | `None` for a strict parse, always |
| warnings | `Warning` (`#[non_exhaustive]`), `Document::take_warnings` / `warnings` / `warnings_dropped`, `warning::MAX_WARNINGS` | |
| rendering | `render_page(&Document, &Page, &RenderOptions) -> RenderedPage`; `RenderOptions::{new, with_dpi, with_limits, validate}` with `pub dpi`, `pub limits`; `RenderedPage::{width, height, stride, pixel_format, pixels, into_rgba8, to_png, dpi, page_size_pts, font_substitutions, color_approximations}`; `PixelFormat`; `Color`, `Matrix` | backend-neutral; `pixmap()`, `into_pixmap()`, `Pixmap`, `pixmap_to_png` only with the `tiny-skia-interop` feature |
| text | `extract_text(&Document, &Page, &TextOptions)`; `TextOptions::{new, with_limits, with_hidden_content, with_region}` with `pub` fields; `ExtractedText { chars, omitted }`, `CharInfo`, `ResolveKind` | |
| writing | `rewrite`, `rewrite_with_limits`; since 0.5 `rewrite_with(&Document, &RewriteOptions) -> RewriteOutput` with `RewriteOptions` (`#[non_exhaustive]`, `pub` fields, `with_*`), `ExecutableContentPolicy`, `MultimediaPolicy`, `UsageRightsPolicy` (`#[non_exhaustive]`; `Refuse`, `Remove`), `RewriteOutput::{bytes, into_bytes, report, into_parts}` (`#[must_use]`), `RewriteReport` (accessors, `usage_rights()`, `signatures_removed()`), `UsageRightsOutcome`, `UsageRightsRemoval`, `RemovedSignature`, `SigFlagsChange`, `UsageRightsKey`, `SubFilterKind`, `UsageRight`, `OutputCheck` (`#[non_exhaustive]`, read-only fields), `ExecutableItem`, `ExecutableSummary`, `ActionClass`, `ActionKind`, `ActionOwner`, `Trigger`, `ScriptSize`, `MultimediaSubtype`, `UnclassifiedStructure`, `UnclassifiedReason`, `VersionChange`, `VersionReason` (`#[non_exhaustive]`); `Document::edit*() -> Edit`, `Edit::{add_square, set_info, remove_annotation, set_annotation_entries, set_field_value, rewrite, save_incremental}` | `Edit<'a>` borrows the document; the save methods consume it |
| signatures | `signatures() -> Vec<SignatureInfo>`, `ChangeKind`, `SignatureRule` | detection and policy only; nothing is verified |
| diagnostics / editors | `diagnose_redaction`, `audit_residuals`, `remove_text`, `remove_image_region`, `remove_region(s)`, `remove_document_metadata` and their report types; `named_destinations`, `substitution_for` | experimental editors are documented as such |
| redaction | since 0.6 `redact(&Document, &[PageSpec], &RedactOptions) -> Result<Redaction, Error>`; `RedactOptions::{new, with_limits, remove_structure_tree, refuse_copies_elsewhere, remove_annotations}` (since 0.7 `embed_substitute_fonts`, `remove_javascript`; since 0.8 `refuse_uninspected`); `Redaction` (`pub` counts, `output`, `elsewhere`, `uninspected`, `residual`); since 0.8 `uninspected_data`, `DataInventory`; `Elsewhere`, `ElsewhereLocation`, `Removed` | the guarantee is the three statements in `docs/features/redaction.md` |
| errors | `Error` (12 variants) + `Error::kind() -> ErrorKind`; `ErrorKind::{as_str, is_malformed_input}`; `MissingReference`; `SignatureRule`; since 0.5 `Error::refusal_reason() -> Option<RefusalReason>` | `std::error::Error + Send + Sync` |
| limits | `Limits` (49 `pub` fields, `Default`, `Clone`, `new`, `validate`, one `with_<field>` each) | |
| features | `cjk-fallback` (off), `tiny-skia-interop` (on) | `cjk_fallback_enabled()` reports the first at run time |

## Rules for evolving it

1. **Add, don't change.** Every option and result struct is
   `#[non_exhaustive]`; new fields go in with a `with_*` method (and a
   getter for result types) and a default that keeps old behaviour.
   Every classification enum (`Error`, `ErrorKind`, `Warning`,
   `RecoveryRule`, `SignatureRule`, `ChangeKind`, `ResolveKind`,
   `SubstKind`, `DestSource`, `TargetKind`, `PixelFormat`,
   `CryptMethod`, `Authentication`) is `#[non_exhaustive]`;
   new variants are additive.
2. **`ErrorKind::as_str()` strings never change.** They are the CLI's
   `error [<kind>]:` output and the compatibility runner's cause ids.
   Message text (`Display`) may change in any release.
3. **No third-party type in the stable surface.** The raster backend
   is reachable only behind `tiny-skia-interop`; the backend-neutral
   accessors are what examples and the README use.
4. **Validation happens at the entry point.** `Limits::validate`,
   `RenderOptions::validate` and the `TextOptions` checks run first and
   return `InvalidArgument`; a limit hit during processing is
   `LimitExceeded`; neither is ever reported as a file fault.
5. **Defaults are part of the contract.** `Limits::default()` values
   are listed in `src/limits.rs`; tightening a default is a breaking
   change (a document that loaded before may not load after).

## What 0.2.0 changed, and why

| change | class | rationale |
|---|---|---|
| `#[non_exhaustive]` on the enums and the option / result structs | breaking | the single change that makes everything after it additive |
| `Error::kind() -> ErrorKind` | breaking | an enum can be matched, hashed and extended; `as_str()` keeps the strings |
| `Error::InvalidArgument`, `Error::SignaturePolicy { rule }` | breaking (new variants were breaking on the exhaustive 0.1 enum) | a caller's mistake and a signature's rule were both reported as file / feature problems |
| `Limits::with_*` + `validate` | additive on its own; needed by `#[non_exhaustive]` | struct literals stop compiling downstream; the builder is the replacement |
| `TextOptions` replacing `&Limits` and `extract_text_all` | breaking | room for text options without a signature change each time |
| `RenderedPage` private fields + accessors; `tiny-skia-interop` | breaking | detaches the stable API from the rasteriser's major version |

## Added in 0.2.1 (additive)

- `Warning::{UndefinedReference, UnterminatedContentBlock,
  UnknownRenderingIntent, IgnoredFilterFragment, RecoveryApplied}`,
  `RecoveryRule` (`#[non_exhaustive]`), `Document::recovery_mode()`,
  `SubstKind::SymbolFallback`, `Limits::max_knockout_objects` +
  `with_max_knockout_objects`, `RenderedPage::image_approximations()`. Behaviour changes on previously refused
  input (undefined references → null, open blocks closed, knockout
  groups rendered, Symbol / ZapfDingbats substituted) are recorded in
  `CHANGELOG.md`; no signature or default changed.

## Added in 0.3.0 (additive; behaviour changes)

- `Document::open(&[u8], &OpenOptions)`, `Document::encryption()`,
  `OpenOptions` (`#[non_exhaustive]`: `new`, `with_limits`,
  `with_password`, `with_recovery`), `EncryptionInfo`
  (`#[non_exhaustive]`, `permission(bit)`), `CryptMethod` and
  `Authentication` (both `#[non_exhaustive]`),
  `Warning::OverlongEncryptionEntry`,
  `RecoveryRule::PaddedShortEncryptionKey`.
- `cargo semver-checks` against 0.2.2: no update required. The minor
  bump is for observable behaviour: encrypted files that open with the
  empty user password are returned instead of `Error::Encrypted`, and
  malformed or unsupported encryption is classified `Structure` /
  `Unsupported` ([`migration-0.3.md`](migration-0.3.md)).
- `Document::open` is the constructor that grows: new open-time options
  go on `OpenOptions`, not into new `from_bytes_*` variants.

## Added in 0.4.0 (additive; behaviour changes)

- `TextOptions::include_annotations` / `with_annotations`,
  `ExtractedText::annotations`, and the new `AnnotationText` and
  `FieldText` (both `#[non_exhaustive]`, re-exported at the crate root
  and from `text_extract`); `AnnotationText::text()`.
- `ResolveKind::FontProgram` and `ResolveKind::CharacterCollection`
  (the enum is `#[non_exhaustive]`; match with a wildcard arm).
- `cargo semver-checks` against 0.3.1: no update required. The minor
  bump is for observable behaviour: codes that were unresolved now
  resolve (never a code that already resolved), pages with a non-Normal
  blend mode and stroked text render differently (corrected), one more
  class of input is refused with `max_pattern_tiles`, and `rewrite`
  carries `/OCProperties`.

## Added in 0.15.0 (additive; behaviour changes)

Additions only (`cargo semver-checks` against 0.14.0); behaviour that
callers can observe changes, hence the minor version:
- `Document::resolve` / `deref` follow a reference chain through an
  object stream (a compressed object whose value is a reference), as
  they follow a plain one: content, resources and annotations reached
  through such a link are read — text extraction, rendering and
  redaction see what it names, and `rewrite` writes the target;
- `Edit::save_incremental` numbers the objects of squares on several
  pages in page order (the bytes no longer vary between runs), and
  passes by undefined references in an object stream's dictionary.

The additions:
- `Edit::save_incremental_checked()`: an incremental save that first
  reads every object reachable from the trailer or from what the
  session changed, and refuses when it cannot
  (`docs/features/writer-guarantees.md`).

## Added in 0.14.0 (additive; behaviour changes)

Additions only (`cargo semver-checks` against 0.13.2); behaviour that
callers can observe changes, hence the minor version:
- `max_total_decoded_bytes` now also counts decoded image samples
  (rendering, region edits, redaction) and the inline-image trial
  decodes (any content parse), a region edit or redaction is one
  budgeted operation, and a `/Widths` read a budget refuses is a
  refusal: documents near the limits may now be refused
  (`LimitExceeded`); default limits are unchanged;
- rendering: DeviceCMYK page and isolated groups blend in DeviceCMYK, a
  JPX `/SMaskInData 2` image and a colour-key mask beside a soft mask
  draw as Table 87 requires — their pixels change;
- `redact` accepts some pages it refused (NoRotate annotations drawn
  from a normal appearance, `TJ` in forms, OCMD-hidden content shown by
  every reader, image masks meeting a rect; see the CHANGELOG);
- writing an edited document: an undefined input reference stays null
  and the edit's objects keep their numbers; such a reference read only
  after the edit gave out its number refuses the write;
- recovery mode reads two more constructs (R8, R6 in part).

The additions:
- `RedactOptions::with_usage_rights(UsageRightsPolicy)`: default
  `Refuse` (the behaviour so far); `Remove` removes usage-rights
  signatures before redacting (`docs/features/redaction.md`,
  *Usage-rights signatures*). `RedactOptions`' fields are private, so
  the new one breaks no caller.
- `Redaction::usage_rights_removed: Option<UsageRightsRemoval>`
  (`Redaction` is `#[non_exhaustive]`).
- CLI `redact --remove-usage-rights`.
- `RecoveryRule::NestedBeginTextResetsMatrices` (the enum is
  `#[non_exhaustive]`; a recovery-mode behaviour only).
- `RecoveryRule::TemplateReadAsPage` (likewise).

## 0.13.2 (security fix)

- No signature changes (`cargo semver-checks` against 0.13.1).
- Behaviour: `redact` returns a redaction only when its checks of the
  output were complete: a document is refused (`Error::Unsupported`, or
  `Error::LimitExceeded` for a work limit) when a stream the checks read
  cannot be read the way readers read it, or when
  `max_total_decoded_bytes` or `max_reference_depth` is reached while it
  checks (GHSA-q3h3-hrvx-wx5j). Flate and LZW predictors at 1, 2, 4 and
  16 bits and up to 32 colours, a short last predictor row and an empty
  Flate stream now decode, in every use. A security fix, released as a
  patch as earlier security fixes with behaviour changes were.

## 0.13.1 (security fix)

- No signature changes (`cargo semver-checks` against 0.13.0).
- Behaviour: `redact` refuses a page whose content, forms or the
  appearances of the annotations it keeps draw an inline image, or that shows a Type 3 glyph drawing
  one, wherever the image lies (it kept one away from the rects); the
  error is `Error::Unsupported`. A security fix, released as a patch as
  earlier security fixes with behaviour changes were (0.5.2, 0.6.1,
  0.6.2); no other behaviour changes.

## 0.13.0 (behaviour)

- No signature changes: no public item is added, removed or changed
  (`cargo semver-checks` against 0.12.0).
- Behaviour that callers can observe changes, hence the minor version:
  - dense tiling patterns (more than 64 tiles in a fill) are drawn from
    a periodic texture: their pixels change (thin lines in small cells
    are kept, no seams or drift), and fills whose cells overlap no
    longer end in `max_pattern_tiles`;
  - lines and glyph outlines of width 0 stroked with a pattern colour
    are drawn (they were not), and pattern-coloured strokes take the
    stroking alpha (`/CA`), not `/ca`;
  - CFF glyphs whose charstrings carry `dotsection` are drawn (they were
    empty): their pixels and glyph bounds change, and so does which
    glyphs a redaction rect near them touches;
  - extracted text follows the later definition of a code a
    `/ToUnicode` CMap defines twice;
  - `redact` succeeds on pages that set a soft mask with `gs` whose
    group draws nothing that meets a rect (they were refused), and
    refuses or removes in some cases it accepted before (the security
    fixes of this version; their advisories say which).


- No signature changes: no public item is added, removed or changed
  (`cargo semver-checks` against 0.11.0: no update required).
- Behaviour that callers can observe changes, hence the minor version:
  - non-embedded Courier and Courier New (a Standard 14 name or its
    alias, every style) draw with Kasane Courier instead of Liberation
    Mono: their pixels and glyph bounds follow the new outlines (and so
    does which glyphs a redaction rect near their edge touches);
    advances and extracted text are unchanged; other fixed-pitch fonts
    keep Liberation Mono;
  - `RenderedPage::font_substitutions()` names `KasaneCourier-*` faces
    for them (the `SubstKind` is unchanged);
  - `RedactOptions::embed_substitute_fonts` embeds Kasane Courier for
    Courier text, named `KasaneCourier-*` in the output.
- The check `embed_substitute_fonts` makes of its output covers every
  font it embedded, whatever its name (a fix; no released output was
  affected).

## 0.11.0 (additive)

- `AnnotationText::shown_text()`, `AnnotationText::note()` and the
  field `AnnotationText::recovered` (the struct is `#[non_exhaustive]`)
  ([`annotation-text.md`](annotation-text.md)); `AnnotationText::text()`
  is unchanged. The CLI's `text` gains `--annotations`; its output
  without it is unchanged.
- `RecoveryRule::{IgnoredWrongOperandCount, UnclippedFormWithoutBBox,
  FunctionExtraInputsIgnored, ShadingOutputsTruncated,
  ImageSamplesReadAtDictionarySize}` ([`recovery-mode.md`](recovery-mode.md);
  the enum is `#[non_exhaustive]`).
- Behaviour: some error messages give a byte offset, an index or the
  kind of the problem instead of the values they stopped at; the error
  kinds are unchanged.
- `cargo semver-checks` against 0.10.0: no update required.

## 0.10.0

(0.9.0 was not released; its changes are part of 0.10.0.)

- Additive: `Redaction::{fields_removed, shadings_cut, xfa_removed}`
  (the struct is `#[non_exhaustive]`). `cargo semver-checks` against
  0.8.0: no semver update required.
- Behaviour: `redact` refuses more outputs it cannot verify (removed
  annotations, fields or their actions kept by other references; colour
  data and other content-bearing streams a removed drawing used, kept
  unused; copies of removed XFA packets) and accepts what it refused
  before: widgets, low-bit images, filter chains, CCITT and JBIG2
  images, filled shapes, axial shadings and tiling fills crossing a
  rect, hybrid XFA forms, the catalog `/AA` after script removal, bare
  popups, substitutes of non-embedded TrueType fonts. Callers matching
  refusal messages should match `Error::Unsupported` instead.

## 0.8.0

- Added: `uninspected_data`, `DataInventory`, `DataItem`, `DataRole`,
  `DataStatus` (all `#[non_exhaustive]`); `RedactOptions::refuse_uninspected`;
  `Redaction::{structure_texts_removed, structure_items_removed,
  uninspected, thumbnails_removed}`.
- Breaking (allowed by a minor bump): `Diagnosis` becomes
  `#[non_exhaustive]` (a struct literal no longer compiles; it is a
  result) and gains `data`. `cargo semver-checks` against 0.7.0 reports
  only that (`struct_marked_non_exhaustive`).
- Behaviour: a structure tree with alternate text is edited instead of
  refused; tagged annotations removed with a rect no longer refuse;
  edited pages lose `/Thumb`; Type 0 codes readers map differently are
  refused; CMap definition order and code length follow the readers;
  soft-masked, Separation and DeviceN images are redacted. See the
  CHANGELOG.

## 0.7.0

- Added: `RedactOptions::{embed_substitute_fonts, remove_javascript}`;
  `Redaction::{fonts_embedded, shadings_removed, javascript_removed}`;
  `TargetKind::Shading`; `Warning::LiteralStringCarriageReturn` (last
  variant, so no discriminant moves); `Limits: PartialEq + Eq + Hash`.
- Breaking (allowed by the 0.6 → 0.7 bump): `Redaction` gains fields
  and is now `#[non_exhaustive]` — a struct literal no longer compiles
  (it is a result: read its fields), and later fields are additive.
  `cargo semver-checks` against 0.6.2 reports only that.
- `Document` stays `Send` and `UnwindSafe`: the fonts it reuses are
  kept per thread for the duration of an operation, not in it.
- Behaviour: unescaped CR / CRLF in literal strings read as LF
  (§7.3.4.2); a rewrite that edits or removes anything refuses a
  document whose objects refer to an input object stream; `redact`
  refuses strings and CMaps readers disagree on, and documents running
  scripts unless `remove_javascript`; see the CHANGELOG.

## 0.6.0

- Added: `redact`, `RedactOptions`, `Redaction`, `Elsewhere`,
  `ElsewhereLocation`, `Removed` (above). Nothing removed or changed;
  `cargo semver-checks` against 0.5.2: no semver update required.
- Behaviour: glyph placement on the device grid, page pixel size
  rounded up, area-averaged minified images, real numbers written
  exactly, Standard 14 fonts without `/Widths` laid out with the AFM
  widths, `/MissingWidth` applied, `/ActualText` refused on any tag by
  the editors and the diagnosis (CHANGELOG, 0.6.0).

## 0.5.1 / 0.5.2 (no API change)

- No public item added, removed or changed. `Limits::default()`
  raises `max_xobject_depth` from 32 to 48: a loosening (a file nested
  33–48 levels deep now renders instead of `LimitExceeded`). Callers
  that set the limit themselves are unaffected.
- `max_render_buffer_bytes` now also bounds the clip and soft masks
  alive at once (an allowance of their own, beside the page and its
  layers). It was unbounded memory before; with masks now shared, only
  many distinct nested clips at a high resolution reach it, and none of
  the 511 corpus files does at 96 dpi. Recorded as a behaviour change,
  not a default change: no default value moves.
- Two inputs that panicked inside the rasteriser are now drawn or
  refused with `Error::Unsupported` (`feature` "stroke width" or
  "geometry extent"), an existing variant; a dashed stroke too costly to
  rasterise (0.5.0 took minutes) is refused with `Unsupported`
  ("dashed stroke").
- `rewrite`, `rewrite_with` and `rewrite_with_limits` do not read
  `max_xobject_depth`: their bytes and errors are unchanged. The
  editors' content walk (`diagnose_redaction`, `remove_region`,
  `remove_image_region`) shares the limit, so it too now follows forms
  up to 48 levels deep.

## Open items (additive)

- `Document::from_vec(Vec<u8>)` to hand ownership over without a copy.
- Typed `RecoveryReport` notes and typed `color_approximations`
  (today `Vec<String>`); typed `Unsupported` features.
- `TextOptions`: reading-order and grouping modes if a layout stage is
  added; `ActualText` is deliberately always applied.
- `RenderOptions`: background colour, annotation visibility switches.
- A `RenderedPage` constructor for tests outside the crate, if a need
  appears.

## How this is checked

- `cargo semver-checks check-release --baseline-version <last>` on
  every release candidate (`--release-type patch` to force the full
  list when the version was already bumped).
- `tests/public_api.rs` compiles against the public paths only and
  pins the error classification, the recovery contract, the warning
  channel, the option builders and the `RenderedPage` accessors.
- The README's code blocks are doctests (`cargo test --doc`).
