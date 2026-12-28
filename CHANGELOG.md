# Changelog

All notable changes to this project are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Recovery mode: two rules (`RecoveryRule::FlateChecksumIgnored`,
  `RecoveryRule::IgnoredShowWithoutFont`). A Flate stream whose deflate
  data is complete but whose Adler-32 checksum is wrong or missing is
  decoded as written (content, forms, fonts, profiles and image data;
  not cross-reference, object or function streams); a `Tj` or `TJ`
  before any `Tf` shows nothing and moves nothing — each as Poppler,
  MuPDF and pdf.js read it. Strict mode is unchanged. Redaction reads
  the first in full where it rewrites the stream and refuses where its
  output would copy it unchanged; it refuses the second
  (`docs/recovery-mode.md`, R9 and R10).
- Recovery mode: a catalog `/AcroForm` that is not a dictionary, or
  refers to null or an undefined object, is read as absent
  (`RecoveryRule::IgnoredInvalidAcroForm`), as Poppler, MuPDF and
  pdf.js read it; strict mode still refuses to render such a page with
  annotations or extract its annotation text.
  Redaction refuses such a document (`docs/recovery-mode.md`, R11).
- Recovery mode: an annotation whose `/AP /N` has two or more states,
  one of them `/Off`, with no `/AS` naming a state and (a widget) no
  field `/V` — which Poppler, MuPDF and pdf.js draw differently, and
  strict mode refuses — is drawn as two of them draw it
  (`RecoveryRule::UnselectedAppearanceState`): a check box or radio
  button draws `/Off`, as Poppler and pdf.js (nothing under
  `/NeedAppearances`, as all three); any other annotation, a push button
  included, draws nothing, as MuPDF and pdf.js. The first rule
  adopted from a majority rather than a shared reading. Redaction refuses
  such a document (`docs/recovery-mode.md`, R12).
- Recovery mode: a `/ToUnicode` CMap without `begincodespacerange` is
  read with the font's code width — one byte for a simple font, two for
  a composite font with two-byte codes only
  (`RecoveryRule::ToUnicodeCodespaceAssumed`) — as Poppler, MuPDF and
  pdf.js read it; strict mode, and a composite font with codes of other
  widths, still refuse it. Redaction refuses text in such a font (`docs/recovery-mode.md`,
  R13).
- Rendering: a soft mask's `/Matte` (ISO 32000-1 §11.6.5.3) is read: the
  image's colour, preblended with the matte colour, is un-blended,
  c = m + (c′ − m)/α, on the decoded values in the image's own colour
  space before conversion, at 16-bit precision whatever the image's
  depth (it was refused as unsupported). A mask of another size than its
  image or a `/Matte` of the wrong length is a structure error;
  `/Matte` on an Indexed image stays unsupported. Redaction still
  refuses to rewrite such an image.
- Rendering and text: a negative `Tf` size (§9.3.1: a scale factor)
  mirrors the glyphs on both axes and runs the advance the other way,
  as the readers draw it; it was refused as a structure error. A zero
  size stays an error. Redaction refuses such text as unsupported (its
  walker measures glyphs drawn upright).
- The writers keep a document's encryption: `rewrite`, `rewrite_with`,
  `Edit::rewrite`, `Edit::save_incremental` and
  `Edit::save_incremental_checked` write an encrypted document (Standard
  security handler, R2–R6, RC4 / AES-128 / AES-256) encrypted with its
  own key and methods, its `/Encrypt` dictionary and `/ID` carried, so
  the output opens with the same passwords. They refused every
  encrypted document. AES initialisation vectors are derived from the
  key, the object and the plaintext (reproducible output, no random
  source). `/P` is kept and, as before, not enforced. Still refused
  (`refusal_reason()` = `Encrypted`): `redact`, usage-rights removal, a
  key zero-padded in recovery mode, a stream naming its own crypt
  filter with a method other than its type's default. With RC4, written
  objects reuse the keystreams of the input's objects of the same
  number (`docs/encryption.md`, *Writing*).
- Text and rendering: a `/ToUnicode` CMap whose codespace mixes 1- and
  2-byte ranges (Adobe TN 5014; Distiller writes `<00> <EF>` beside
  `<F000> <FFFF>` for simple fonts) is read. A mapping's source must be
  of a declared width; codes are looked up by value whatever their
  width, as Poppler and MuPDF do (a value defined at both widths takes
  its later definition). It was refused as unsupported, failing the
  page. Type 3 redaction still refuses such a CMap.
- Text and rendering: in a `/ToUnicode` CMap whose codespace has one
  width, a mapping's source wider than it, of an even number of digits,
  is read by its value (`<0041>` in a one-byte CMap maps code 0x41),
  and one whose value is beyond the codespace maps nothing when the
  font's codes are no wider (a simple font, a composite font of two-byte
  codes), as Poppler, MuPDF and pdf.js read them. Such a CMap was
  refused as unsupported, failing the page. A bfrange running from the
  codespace beyond it, a wider source of an odd number of digits, and a
  wider source in a mixed codespace, are still refused.

### Changed
- An indirect object read from the file again within one operation (a
  render, a text extraction, a redaction, a rewrite …) is charged what
  the read cost to `max_total_decoded_bytes`: the bytes lexed or the
  estimated size of the objects built, the larger (a stream's data aside,
  which is charged when decoded), or for an object-stream member its
  estimated size. The first read of each is free, and so is
  a read of under 4 KiB. A resource named at every operator of a content
  stream was read anew each time, uncharged. Within an operation the
  resources and resource-category dictionaries a lookup reads are now
  kept (up to 16 MiB), for every reader; rendering and text extraction
  read the XObjects, patterns and the resources named by `gs`, `sh` and
  `BDC` once through the painting's bounded object cache, and parse a
  colour space selected by name (`cs`, `CS`) once each time the resources
  change. A repeated pass of a DeviceCMYK group reads again what the
  first pass read, recording its warnings again.
- Rendering, text extraction and redaction (its walks and its checks of
  what the pages use) read each XObject once per painting — each pass of
  a DeviceCMYK page group, and the RGB painting after it, reads it again
  — through the same bounded cache as annotations: one object too large
  for the bound is kept until another replaces it, and a read again after
  the cache was emptied, or of large objects used in turn, is charged to
  `max_total_decoded_bytes`. Finding which XObjects the pages draw reads
  each once. A stream decode, and an image's samples, are charged the
  larger of what was read and what was delivered, so stream data that
  decodes to almost nothing (a padded ASCIIHex stream) is charged its
  reading at each draw. An XObject drawn many times cost a read of its
  data at each draw before (9 000 draws of a 32 MB image: 19 s to extract
  the text, 26 s for `diagnose_redaction`; 4 000 draws: 9 s for `redact`;
  now milliseconds).
- Rendering: the pre-scan for blend modes follows resources nested no
  deeper than `max_xobject_depth`, the depth the renderer draws; deeper
  nesting takes the transparent page backdrop, which is always correct.
- Rendering and text extraction: a page reads each annotation, `/AP` and
  `/N` object once — references that chain to one object share a single
  copy — borrows direct ones in place, and lists the live states of each
  appearance state dictionary once (recovery rule R12 reads them from that
  list), reading each state's object once to tell whether it is null.
  What it keeps is bounded (about 64 MB, then it starts again); an object
  read again after that, or one too large to keep used again, is charged,
  estimated, to `max_total_decoded_bytes` (shared with the page's image
  decoding), so objects that together exceed the bound, used in turn,
  fail the page with `LimitExceeded` once that budget is spent instead of
  costing uses × size of work; an object used once is never charged. The
  pre-scan for blend modes follows reference chains link by link, so
  aliases of one object are scanned once in each role they are read in.
  An annotation listed many times, or many annotations sharing one large
  state dictionary or state stream, directly or through chains, now cost
  about what one does (2 000 uses of 20 000 states took over a minute, or
  exhausted the reference budget and failed the page).
- Rendering: an `/AcroForm /NeedAppearances` given by reference is
  resolved (it was read as false), so variable-text fields under it are
  regenerated, as when it is direct. A reference to an undefined object
  still reads as false; one that does not resolve (a cycle, a broken
  object) fails the page, as a broken `/DR` or `/DA` does.
- Rendering: an annotation's `/AS` given by reference is resolved as a
  name, as Poppler, MuPDF and pdf.js read it (it was read as absent: the
  annotation drew nothing, the state its `/V` named, or failed the page).
  Check boxes and radio buttons drawn without an appearance stream read
  it the same way; an `/AS` that does not resolve (a reference cycle, a
  broken object) selects no state, as in the three readers. Redaction
  already resolved it.
- Rendering: an annotation whose `/AP /N` has several states, no `/AS`
  and no `/Off` state draws nothing when it is not a widget, or is a
  widget whose field has no `/V` — as Poppler, MuPDF and pdf.js draw it
  — instead of failing the page. With an `/Off` state the readers
  differ, and it stays refused (a name or string `/V` is read as
  before).
- Rendering: whether a three-component JPEG (`/DCTDecode`) is YCbCr-coded
  is decided by the Adobe APP14 transform byte, then `/DecodeParms
  /ColorTransform`, then component identifiers 'R', 'G', 'B' — as
  pdf.js reads it, and Poppler and MuPDF wherever they agree — not by
  the decoder's guess. An APP14 transform 0 or `/ColorTransform 0` with
  identifiers 1, 2, 3 is now drawn untransformed, as the three readers
  draw it (it was converted); 'R', 'G', 'B' identifiers with APP14 1
  are now converted (as Poppler and pdf.js; MuPDF does not), and
  identifiers such as 1, 34, 35 or 'r', 'g', 'b', refused before, are
  read as YCbCr (as pdf.js). APP14 transform 2 and higher, and a marker
  walk the decoder gets past but kasane's does not, stay with the
  decoder's choice. The image edit path reads 'R', 'G', 'B' identifiers
  the same way: such an image is no longer colour-converted when
  edited, and one that is chroma-subsampled is now refused by image
  redaction and region edits (it was edited, converted).
- Rendering: a Text annotation (sticky note) without `/AP` draws
  nothing, as pdf.js draws it on the page, instead of failing the page;
  Poppler and MuPDF each draw an icon of their own (`docs/limitations.md`).
- Text: a code a font's `/ToUnicode` does not define falls back to the
  font's own mapping, as it would without a CMap; it was left
  unresolved. For simple fonts (glyph names) this is how Poppler, MuPDF
  and pdf.js read it; for composite fonts (character collection,
  embedded program) readers show nothing, and kasane-pdf now reports
  the glyph's text. A mapping that is not valid UTF-16BE stays
  unresolved, as does the code of an entry whose destination is
  malformed, and every code of a CMap that skipped an entry whose
  source is (readers fall back to glyph names there). Redaction's
  leftover-text check searches the text now resolved.
- Image decoders updated: `hayro-ccitt` 0.6, `hayro-jbig2` 0.5,
  `hayro-jpeg2000` 0.6 (upstream fixes to Group 3 end-of-line and
  byte-aligned rows, JBIG2 refinement, halftone and pattern regions, and
  malformed-input time and memory use). CCITT and JBIG2 data are decoded
  in the decoders' strict modes: data that violates T.4 / T.6 / T.88 is
  an error, as a damaged CCITT row already was. Some data that decoded
  before is now refused, for example:
  - CCITT: an invalid run code (it was retried with the other colour's
    code table), a code that runs past the end of its row, Group 3 data
    with end-of-line markers that misses one between rows; an inline
    image whose data is refused leaves no `EI` to end it, so the page's
    content fails to parse;
  - JBIG2: reserved flag bits, a missing referred-to segment, a
    necessary extension segment, an MMR region that stops short of its
    height, arithmetic-coded data read far past its end (it was padded);
    a stream with the file header must hold exactly one page (pages were
    merged); a page-information segment in `/JBIG2Globals` (which holds
    global segments only, §7.4.7) is no longer read.

  Newly read: JBIG2 text regions with more instances, bitmaps up to 2²²
  pixels a side (the image limits still apply), Group 4 rows preceded by
  end-of-line markers; JPEG 2000 progression-order changes, regions of
  interest, PPM markers across segments, more than 4 channels, and a
  codestream cut short is drawn from the data that is there (lenient, as
  before; JPEG 2000 is not rewritten by image redaction). The JBIG2
  decoder's working memory is limited to `max_total_decoded_bytes` for
  the globals and for the page (`Error::LimitExceeded`). On the 511-file
  compatibility corpus no file's result changes.

### Fixed
- Rendering: a JPEG 2000 image with an `/Indexed` colour space
  (ISO 32000-1 §7.4.9) takes the codestream's values as the indices of
  the PDF's lookup table. A JP2 palette (`pclr`) was applied first, so
  the image had the palette's three or four channels and was refused
  (`… has 3 channels, /ColorSpace has 1`); samples of fewer than 8 bits
  were scaled to 8 bits, which selected other entries. More than 8 bits
  per index is refused as unsupported. Without an `/Indexed` space the
  palette is applied as before.
- Optional content: a group's or a membership dictionary's `/Type` may
  be stored indirectly (§7.3.10). `rewrite` refused such a group
  (`… is not /Type /OCG`), and the renderer read such an `/OCMD` as a
  group, so its policy or visibility expression was not evaluated.
  `diagnose_redaction` did not report content under such a dictionary
  as needing its visibility evaluated, and redaction's check of what
  the pages use counted it as hidden.
- Rendering, text extraction and region redaction: a path segment (`l`,
  `c`, `v`, `y`) right after `h` or `re` begins a new subpath at the
  closed subpath's start (§8.5.2.1: the current point is left there), as
  Poppler, MuPDF and pdf.js draw it. It was refused as having no current
  point. A segment before any `m` or `re` is still refused.
- Rendering: a `v` curve takes the current point as its first control
  point (§8.5.2.2); (x2, y2) was used for both, so the curve bent
  elsewhere than Poppler, MuPDF and pdf.js draw it. The redaction walkers
  already bounded it by the current point.

## [0.15.0] - 2026-12-13

### Added
- `Edit::save_incremental_checked()`: an incremental save that first
  reads every object reachable from the trailer or from what the
  session changed (values the caller supplied included), so that the
  new revision's object numbers pass by every undefined object the
  document refers to — `save_incremental` checks only the objects read
  so far, and an unread undefined reference to a number at or above
  `/Size` can name the new object (§7.5.6). It refuses, writing
  nothing, when it cannot read everything: a reachable object that
  cannot be read, more distinct references than `max_output_objects`,
  or `max_reference_depth`. `save_incremental` is unchanged
  (`docs/features/writer-guarantees.md`).

### Fixed
- Incremental save: an undefined reference in the dictionary of an
  object stream (`/Extends`) that the save read a member of is now
  passed by like any other, instead of possibly naming the new
  revision's object. Like any undefined reference read after the edit
  gave out its number, one that uses such a number refuses the write —
  `Edit::rewrite` included, though it drops the container.
- `Document::resolve` (and `deref`) follows a reference chain through
  an object stream: a compressed object whose value is a reference
  (`5 0 obj 7 0 R` stored in an `/ObjStm`) was returned as that bare
  reference, so a page's `/Contents`, a resource or an annotation
  reached through such a link was not read as the object it names —
  text extraction and rendering failed on it (`… is not a stream`,
  `… is not a dictionary`), and `rewrite` wrote the link as a plain
  chain instead of the target. It is now followed like a plain link,
  with the same cycle detection and one reference-budget resolution per
  link; redaction's output check now digests what such a link names,
  as its inspection does.
- `Edit::save_incremental` numbered the new objects of squares added
  to several pages in an order that changed from run to run, so the
  same edit could give different bytes; they are now numbered in page
  order.

### Documentation
- `docs/features/writer-guarantees.md`: what `rewrite`,
  `Edit::rewrite`, `Edit::save_incremental` and
  `Edit::save_incremental_checked` guarantee when they
  succeed, what they refuse and what they do not check (an incremental
  save does not read the objects it does not change), each guarantee
  with the tests behind it.
- Corrected: a full rewrite refuses a signed `/Sig` field with
  `Error::Unsupported` (`signed signature field`), not
  `SignaturePolicy` — only `/Perms` and an XFA XML signature give that;
  `Error::refusal_reason()` is `Signature` for both
  (`rewriting.md`, `editing-incremental.md`). An incremental save of an
  encrypted document is refused with `Unsupported`, not `Encrypted`
  (`editing-incremental.md`).

### Testing and tooling (no library change)
- `tests/edit_model.rs`: a seeded model test of edited writes —
  generated documents (shared resources, object streams, references to
  undefined numbers, other generations and reference chains, pages and
  numbers in random order), squares and `/Info` added, the three edit
  writers; checks that what the edit did not change keeps its meaning,
  that added annotations are on their page with their rectangle and
  appearance, that the output parses strictly and is deterministic, and
  that refusals are for reasons the input contains and could not have
  been avoided. It found the object-stream and numbering-order fixes
  above.

## [0.14.0] - 2026-12-12

### Added
- Recovery mode: a page tree node without `/Kids` whose `/Type` is
  `/Template` (Table 30 requires `/Page`; ISO 32000-2 Table 31 also
  allows `/Template`, for named pages kept outside the page tree),
  linked to the root by `/Parent` and not named by the trailer, is
  read as a page, with the attributes it inherits, as Poppler, MuPDF
  and pdf.js read it, and recorded as
  `RecoveryRule::TemplateReadAsPage` (`docs/recovery-mode.md`, R6 in
  part); `rewrite` writes it as `/Type /Page`. Any other type, or such
  a node with `/Kids`, stays an error; strict mode still refuses it;
  region redaction refuses such a document.
- Recovery mode: a `BT` inside a text object (§9.4.1 forbids it) is
  read as Poppler, MuPDF and pdf.js read it — the text and line
  matrices reset, the text object goes on — and recorded as
  `RecoveryRule::NestedBeginTextResetsMatrices`
  (`docs/recovery-mode.md`, R8). Strict mode still refuses it; region
  redaction refuses such content in recovery mode.
- `redact`: image masks (`/ImageMask true`) meeting a rect are redacted
  instead of refused: a copy with the samples inside the rects set to
  the value that paints nothing (per `/Decode` `[0 1]` or `[1 0]`), the
  rest of the mask and its colour kept. A mask painted with a pattern
  meeting a rect, or one with `/ColorSpace`, `/SMask`, more than 1 bit a
  sample or an indirect `/Decode`/`/ImageMask`, is still refused.
- `redact`: `RedactOptions::with_usage_rights(UsageRightsPolicy::Remove)`
  (CLI `--remove-usage-rights`) redacts a document with a usage-rights
  signature (`/Perms /UR`, `/UR3`) instead of refusing it. The
  signatures are removed exactly as `rewrite_with` removes them — any
  other signature, timestamp, XFA signature, `/Lock`, `/DSS`, `/Legal`,
  a shared or unconfirmed one still refuses — and checked as it checks
  them; the result is redacted; the redacted output is checked against
  the signed input (no signature left; use and non-interference). The
  rights they granted are withdrawn and reported in
  `Redaction::usage_rights_removed`; nothing is re-signed. The default
  is unchanged (refused).

### Changed
- `redact`: a NoRotate annotation drawn from a normal appearance stream
  it selects (not a widget, not a Text annotation, not NoZoom) no longer
  refuses its page. It is judged in the placements readers give it on a
  rotated page — as placed by `/Rect`, turned by each quarter turn about
  each corner of `/Rect` (Poppler, pdf.js), and fitted turned to `/Rect`
  turned as MuPDF does — what its `/BBox` hides included: clear of the
  rects in all of them it is kept; meeting one in any it meets the rect
  like any annotation (a link is removed, a markup annotation with
  `remove_annotations`; otherwise refused). NoZoom annotations, Text
  annotations' icons, widgets, NoRotate annotations without such an
  appearance, with a `/Subtype` given by reference or on a page whose
  `/Rotate` is not 0, 90, 180 or 270 are still refused.

- `redact`: removed text inside a form XObject has its positions folded
  with the text state the form inherits from its `Do` (font size,
  horizontal scaling, leading, rendering mode — read from the page and
  each enclosing form, once per calling stream) instead of an unknown
  state; a `TJ` advance there no longer refuses ("a TJ advance under a
  text scale not known here"). What stays unknown (an ExtGState that may
  set the font) still refuses. (#84)
- `redact` verification: content under an optional content membership
  dictionary (`/OCMD`) counts as drawn — so its copy in the output is
  not "carried without use" — when Poppler, MuPDF and pdf.js all show
  it: no `/VE`, `/P /AnyOn` (the default) or `/AllOn` over a direct
  array, every group on, listed in a well-formed `/OCProperties /OCGs`
  (no `/Configs`; every `/OCGs`, `/ON` and `/OFF` entry a listed group by
  reference) and with no `/Intent` other than `/View`. Any other OCMD
  still counts as hidden. (#85)
- Rendering, text extraction, the redaction diagnosis and `redact`: a
  Type 1 or Type 3 `/Widths` entry whose read the decoded-bytes or
  reference budget refuses is a refusal (`LimitExceeded`); it was read
  as a zero advance. A work limit reached while scanning a tiling cell's
  resources for blend modes or reading a group's `/CS` fails the render
  (it was read as an unreadable entry), and both passes of a page or
  group blending in DeviceCMYK count against every work budget
  (`docs/limitations.md`).

### Fixed
- Rendering: an oversized DCT image drawn small under a colour key
  given by reference (`/Mask 6 0 R`) was decoded with a reduced inverse
  DCT, so the key was compared against changed samples; it is now
  decoded at full size, as under a direct key array. A direct key that
  a `/SMask` overrides no longer keeps the image at full size (it was
  refused when too large).
- Writing an edited document (`Edit::rewrite`, the content editors,
  `redact`): a reference in the input to an undefined object (§7.3.10,
  null) could come to name an object the edit made, or make that object
  null, depending on page order. Such a reference now stays null, and
  the edit's objects keep their own numbers; where it is read only after
  the edit gave out its number, the write is refused.
  `Edit::save_incremental` does the same for every reference the
  document has read; an object it has not read is kept as it is, and
  an undefined reference there to a number at or above `/Size` names
  the new revision's object, as with any incremental update (§7.5.6).
- Content parsing: an `EI` straight after inline image data of a fixed
  length (from `/W` `/H` `/BPC` and the colour space, or the DCT,
  ASCIIHex or ASCII85 end marker) now ends the image instead of failing
  the parse; white space is required after `ID` only (§8.9.7). The `EI`
  must still be delimited after it. Redaction still refuses inline
  images.
- `Document::page_contents`, `page_operations`, `page_operations_counted`
  and `page_operations_named`: reading one page's content is one
  operation for `max_total_decoded_bytes`, its parse (inline CCITT trial
  decodes) included. Before, what such a call decoded stayed counted
  until the next render, extraction or rewrite, so reading every page of
  a document in turn could be refused partway through.
  `audit_residuals` and `uninspected_data` are each one operation too:
  the pages they read share their budget. An audited page left out for
  a limit is now reported with `limit: true`.
- Content parsing: where an inline FlateDecode image ends is found with
  one inflate of its data instead of one per `EI` candidate (up to 256,
  each of up to `max_stream_bytes`): the same end, without the repeated
  work. What that inflate delivers counts against
  `max_total_decoded_bytes`; a budget refusal ends the parse instead of
  trying the next `EI`.
- Redaction and region edits (`redact`, `remove_region`, `remove_regions`,
  `remove_regions_and_document_metadata`, `remove_image_region`): the
  image samples an edit decodes — soft masks edited with their image
  included — count against `max_total_decoded_bytes`; they were not
  counted. Each call (inspection, edit, output rewrite; also
  `remove_text`, `diagnose_redaction`, `redaction_walk_findings`) is one
  operation with one budget: the output rewrite no longer starts a fresh
  one half way, and a call that does not rewrite no longer leaves what it
  decoded counted against the next call on the same document. A call
  whose image decodes exceed what is left of the budget is now refused
  (`LimitExceeded`). Default limits are unchanged.
- Content parsing: the trial decodes that find where an inline CCITT
  image ends count against `max_total_decoded_bytes` — the rows each
  delivered, a discarded trial's too; they were not counted. The whole
  image must fit what is left before a trial, and a budget refusal ends
  the parse (`LimitExceeded`) instead of trying the next `EI`. Rendering
  a page with an inline CCITT image now costs at least twice its packed
  size. Default limits are unchanged.
- Rendering: decoded image samples — of images, soft masks and stencil
  masks, JPX ones (colour and alpha planes) included — count against
  `max_total_decoded_bytes`, as every decoded stream does; they were not
  counted. Each decode is paid (a repeated draw, a tiling cell, each
  pass of a DeviceCMYK group) and checked before it when its size is
  known. A page whose image decodes exceed what is left of the budget is
  now refused (`LimitExceeded`) instead of rendered. Default limits are
  unchanged. Text extraction decodes no image and is unaffected.
- Rendering: a page group or isolated transparency group whose `/CS` is
  DeviceCMYK blended in RGB; it now blends in DeviceCMYK (§11.3.4):
  colours converted to CMYK, separable blend modes on the complemented
  components, the result converted by §10.3.5 — for example magenta
  under black with Difference is green, not magenta. What cannot be
  blended there exactly (non-separable modes, knockout groups, nested
  groups in another space) is blended in RGB as before and reported in
  `color_approximations`.
- Rendering: a JPX image with `/SMaskInData 2` had its colours divided
  by their alpha after the conversion to RGB, which is right only for
  spaces that convert as the identity; they are now divided in the
  image's own colour space, before it (Table 87, §7.4.9).
- Rendering: a colour-key `/Mask` array masked an image that also has a
  soft mask (`/SMask`, or `/SMaskInData` ≠ 0); the soft mask now
  overrides it, as Table 87 and §11.6.4.3 require.
- `redact` refused long documents with Type 3 fonts with
  `max_diag_exec_ops`: the walk that finds which Type 3 glyphs the input
  and the output show counted the operations of every page against the
  one bound. Each page's operations now count on their own, as in the
  use walk of the verification; a page over the bound still refuses.

## [0.13.2] - 2026-12-02

A security fix for `redact`; no public API change. Release notes:
`docs/releases/v0.13.2.md`.

### Security
- Copies the output checks could not see into (GHSA-q3h3-hrvx-wx5j,
  Medium): `redact` checks that no copy of an edited page's original
  content stream — nor, with `remove_javascript`, of a removed XFA
  packet — remains anywhere in the output (the check of
  GHSA-cjhc-76x8-crrq). A copy it did not read the way other readers
  read it was compared by its stored bytes only, and the redaction
  returned with the copy in the file. With the default options and
  limits: a copy stored as a Flate stream whose checksum is wrong or
  missing, under `/Crypt` or a filter name kasane does not know, with
  its filter written `/F` or its parameters `/DP`, or with predictor
  rows readers complete differently (qpdf or MuPDF read the original
  from such copies). And any differently encoded copy when
  `max_total_decoded_bytes` ran out while the output was checked (with
  the default 1 GiB budget, a document whose checked content decodes to
  more than about 1 GiB; lower budgets accordingly). 0.8.0–0.13.1;
  0.6.0–0.7.0 keep such copies in any case. `redact` now returns a
  redaction only when its checks of the output were complete: it
  refuses a document when a stream it checks cannot be read the way
  readers read it (its data or its filters do not decode here, or
  readers disagree on its bytes), or when a work limit
  (`max_total_decoded_bytes`, `max_reference_depth`) is reached while
  it checks. Each redaction is one operation for
  `max_total_decoded_bytes`, and so is each check of its re-parsed
  output. `Redaction::uninspected` reports a work limit reached while
  it is taken as an error (it listed drawn images as unused, with a
  complete inventory).

### Fixed
- Streams readers decode now decode here too, in every use (rendering,
  text extraction, redaction): Flate and LZW predictors at 1, 2, 4 and
  16 bits per component and with up to 32 colours (TIFF predictor 2 and
  the PNG predictors), a last predictor row cut short (decoded as far as
  it goes), and an empty Flate stream (no content). They were errors.
  The padding bits after a row of TIFF predictor samples below 8 bits
  read zero, as readers read them.

## [0.13.1] - 2026-11-25

A security fix for `redact`; no public API change. Release notes:
`docs/releases/v0.13.1.md`.

### Security
- Inline images read differently by pdf.js (GHSA-fqfv-cg5v-p7mr, Low):
  `redact` kept an inline image (`BI … ID … EI`) away from the rects,
  reading its data as ending where its dictionary says or where the
  parser finds `EI`. pdf.js searches for `EI` with a heuristic: it can
  end the image inside its data, or run past the real end and resume at
  a later `EI` (in a string, a comment), and draw the bytes in between
  as content `redact` never read — content drawn inside a rect stayed in
  the output while the redaction reported verified (0.6.0–0.13.0, with
  the default options: in page content and in a Form XObject the page
  draws; from 0.7.0 also in a Type 3 glyph's procedure, which was
  accepted without any check; MuPDF reads some of these constructions the
  same way). `redact` now refuses a page whose content, forms or the
  appearances of the annotations it keeps draw an inline image, or that
  shows a Type 3 glyph drawing one, wherever the image lies.

## [0.13.0] - 2026-11-23

### Security
- Annotation appearances beyond their box (GHSA-pp5g-3qw2-h45w,
  Medium): `redact` decided which annotations meet a rect from their
  `/Rect` only. An appearance stream that draws beyond its `/BBox`
  (hidden there by the `/BBox` clip) at a position inside a rect, its
  annotation's `/Rect` clear of the rect, was kept with that content —
  text Poppler's `pdftotext` returns at that position — and the
  redaction reported verified (0.6.0–0.12.0). An annotation now meets a
  rect when anything its appearance streams draw does (normal, down and
  rollover, every state, what the `/BBox` or a clip hides included): it
  is removed or the redaction refused as for one whose `/Rect` meets
  it; an appearance that cannot be bounded is refused. A glyph of a
  font without its program in an appearance is bounded by its em square
  grown by an em on every side, its advance cell and its descriptor's
  `/FontBBox` (grown by the stroke for stroked text).
- Shading geometry under a clip away from the rects
  (GHSA-844w-wgrm-c4q8, Low): a shading painted with `sh` under a
  rectangular clip meeting no rect was kept whatever its own geometry —
  mesh vertices, radial circles, a function-based shading's domain and
  samples inside a rect stayed in the file (0.6.0–0.12.0; the 0.6.0
  entry below called it a deliberate exception, which the safety model
  did not list). Such a shading is now kept only when its geometry
  (its `/BBox` being one more clip) meets no rect; shading patterns used
  as a colour are checked the same way in pattern space, in the stream
  that selects them and in each form they are inherited into. A radial
  or function-based shading whose geometry covers the page now refuses
  redaction on that page. Axial shadings keep their axis and function
  (scope clarified in docs/redaction-safety-model.md, not changed).

### Added
- Redaction: a page that sets a soft mask with `gs` is redacted when the
  mask's group draws nothing that meets a rect (its `/BBox` included,
  and content its `/BBox` or a clip hides): the mask is kept whole, the
  content painted under it redacted as any other. Such a page was
  refused whatever the mask ("a soft mask is not handled"). A mask
  whose group meets a rect, paints a shading or with a pattern, or
  draws anything that cannot be bounded, is still refused, as is a mask
  the redaction leaves with nothing painted under it (the output would
  carry its group unused).

### Fixed
- CFF glyphs whose charstrings carry `dotsection` (the Type 1 hint the
  Type 2 format keeps as deprecated, to be ignored — Adobe TN 5177) are
  drawn; they were drawn empty, the charstring refused by the outline
  interpreter. Programs converted from Type 1 fonts keep it in glyphs
  with dots and accents (`i`, `!`, accented letters). The program is
  rewritten once, in memory, with the operator removed from every
  charstring and subroutine (tokenised as the interpreter reads them,
  hint-mask bytes and seac components included); a program that cannot
  be rewritten exactly, or would take more than 16 million tokens, is
  left as it was (a glyph the interpreter itself refuses is left alone,
  the others rewritten). Bare CFF (`/Type1C`, `/CIDFontType0C`);
  OpenType-wrapped CFF is not rewritten. The rewrite allocates within a
  budget of 8 bytes per program byte plus 4 MiB, charged before each
  allocation; a program it would exceed is left as it was.
- Dense tiling patterns (more than 64 tiles in a fill) are drawn from
  a periodic texture of one step of the tiling, rendered once at up to
  8 pixels per device pixel and averaged over each device pixel's
  footprint (a summed-area table of the period: exact under scaling and
  flips, approximated in 2 × 2 parts under rotation or skew), instead
  of one cell at device size stamped with a bilinear shader:
  - thin lines in cells of a pixel or two keep their coverage: they
    were drawn faintly, or not at all — the cached cell lost strokes
    thinner than a pixel when it was 2 pixels or less, and cells of
    0.9–3 pt at 48–96 dpi came out blank;
  - tiles no longer blur or drift (the cell is not rounded to whole
    pixels) and meet without seams; a line or glyph outline stroked
    with width 0 (text rendering modes 1, 2, 5, 6 included) stays one
    device pixel wide; nothing is raised to a minimum width or density;
  - cells whose `/BBox` exceeds the step — overlapping tiles, including
    a step plus the rounding TikZ writes — are drawn the same way, the
    texture holding the cell and every neighbour that overlaps into it,
    composited in the tiles' order with the fill alpha applied to each
    (translucent overlaps included); overlapping cells under a blend
    mode other than Normal are still painted tile by tile.
    Such fills executed every tile: seams, and on a large area a page
    refused at `max_pattern_tiles`. Each cell execution, neighbours
    included, still counts against `max_pattern_tiles`; the texture and
    its table count against `max_render_buffer_bytes`.
- A line or glyph outline of width 0 stroked with a pattern colour is
  drawn one device pixel wide; it was not drawn at all (the outline of
  a width-0 stroke is empty).
- A stroke in a pattern colour (any width, text outlines included) is
  painted at the stroking alpha (`/CA`); it took the nonstroking alpha
  (`/ca`) of fills.
- Text extraction: a `/ToUnicode` CMap that defines a code more than
  once (a whole-range mapping refined by later `bfchar` or `bfrange`
  entries) gives the code its later definition, as the CMap is read in
  order and as the encoding CMaps already were; the first definition was
  kept. Rendering is unchanged; the extracted text — and what
  `redact`'s text checks search — follows the later mapping.

## [0.12.0] - 2026-11-21

### Changed
- Non-embedded Courier and Courier New (a Standard 14 name or its
  alias, every style) draw with the bundled Kasane Courier — Courier
  Prime 3.018 with every character it lacks taken from Liberation Mono
  2.1.5 — instead of Liberation Mono: a Courier design (how a reader
  draws a non-embedded Courier depends on its own substitute fonts;
  `fonts/kasane-courier/README.md` gives the references compared, and
  the shapes are not Adobe's Courier). Every character drawn before is still drawn, advances and text
  extraction are unchanged, glyph bounds follow the new outlines; other
  fixed-pitch fonts keep Liberation Mono. With
  `RedactOptions::embed_substitute_fonts`, Courier text is embedded as
  Kasane Courier. `RenderedPage::font_substitutions()` names
  `KasaneCourier-*`.

### Fixed
- `RedactOptions::embed_substitute_fonts`: the check of the rewritten
  document covers every font it embedded, whatever the font's name, and
  compares each with what was written (program bytes, encoding,
  advances); it skipped fonts not named `Liberation…` — every substitute
  so far was one, so no released output was affected.

## [0.11.0] - 2026-11-19

### Security
- Refusals that quoted the document (GHSA-4q38-qhh6-c256, Low): when
  `redact`, `remove_region(s)`, `remove_regions_and_document_metadata`,
  `remove_text` or `remove_image_region` refused a page, the error's
  message could include values taken from the document — the character
  code of the first glyph whose outline could not be evaluated (for a
  simple font with a standard encoding, the character itself), bytes of
  a damaged token or stream, a ToUnicode entry, a signature field's name,
  an XFA packet's name, a button field's state, a CIDFont ordering or
  `/W` CIDs; `redact --explain` listed every such glyph's code. Nothing
  was written (the refusal was right); it matters where the message
  reaches someone without the document, such as a log (0.1.0–0.10.0).
  Refusals now give the cause and the position only; docs/security.md
  lists which interfaces carry the document's content
  (`diagnose_redaction`, `preflight-redaction`, `Document::take_warnings`).

### Added
- Recovery mode reads more damaged content, each case recorded as a
  `Warning::RecoveryApplied` (new `RecoveryRule` variants;
  docs/recovery-mode.md): an operator with the wrong number of operands
  is kept uninterpreted (`IgnoredWrongOperandCount`); a form XObject
  without `/BBox` is drawn unclipped (`UnclippedFormWithoutBBox`); a
  type 2/3 function given more inputs uses the first
  (`FunctionExtraInputsIgnored`); a shading function with more outputs
  than its colour space has components uses the first ones
  (`ShadingOutputsTruncated`); a JBIG2 page or JPEG frame of another size
  than its image dictionary says is read at the dictionary's size
  (`ImageSamplesReadAtDictionarySize`, reported as an image
  approximation). docs/recovery-mode.md states what region redaction
  does with each.
- `AnnotationText::shown_text()` (what an annotation's appearance draws)
  and `AnnotationText::note()` (a markup annotation's comment), the field
  `AnnotationText::recovered`, and the CLI's `text --annotations`
  (docs/annotation-text.md).

### Changed
- The outline work of a render's dashed strokes is bounded together
  (page, forms, Type 3 glyphs, tiling cells, soft masks and annotation
  appearances share one budget): a page repeating dashed strokes ends in
  `Error::Unsupported { feature: "dashed stroke" }` instead of rendering
  for minutes.
- Some error messages give a byte offset, an index or the kind of the
  problem instead of the values they stopped at; branch on
  `Error::kind()`, not on message text.

### Fixed
- WinAnsiEncoding's unused codes draw, and extract as, the bullet
  (ISO 32000-1 Annex D), for every simple font whose encoding is based on
  it.

## [0.10.0] - 2026-11-12

0.9.0 was prepared but never released; its changes are part of this
release.

### Security
- Removed annotations kept when JavaScript is removed (GHSA-92wc-597g-rqx9,
  Medium): with `remove_javascript`, a removed link or markup annotation that
  had a JavaScript action and that something else referred to (a private
  entry, application data, another annotation's key, a kept link's Hide
  action) was written to the output without its scripts — its text, author
  and rich text, or a link's target (0.7.0–0.8.0). Removed annotations and
  fields are now refused by identity whenever the output would still write
  them.
- Removed links' actions kept by other references (GHSA-6pgh-gg28-m4w4,
  Medium): a removed link's action or destination object that only an entry
  not acting on it referred to (a private entry, a private action's `/Next`)
  was written to the output unchanged — a URI, a launched file, a
  destination name (0.6.0–0.8.0). It is now refused; an action a kept link,
  outline item, form field or the catalog uses stays.
- Glyphs viewers draw inside the rectangle (GHSA-fqgr-r67f-vx25, Low):
  where viewers resolve or place a glyph differently from `redact`, a
  code it located outside the rectangle could be drawn inside it and was
  kept (0.6.0–0.8.0): a code an embedded Type 1, CFF, OpenType or
  TrueType program resolves to `.notdef` (MuPDF falls back to the
  program's own encoding, pdf.js to a glyph named for the same Unicode),
  a TrueType glyph whose `hmtx` bearing disagrees with its outline (MuPDF
  and Poppler draw it shifted, pdf.js in place; a bearing given through
  `USE_MY_METRICS` components was followed four levels), and with
  `embed_substitute_fonts` (0.7.0–0.8.0) a code the substitute cannot
  name, written as `.notdef`. Such a code's extent is now every glyph
  the program can draw, a TrueType glyph's both positions, and a
  substitute writes the blank space glyph; a glyph or bearing that
  cannot be read is refused. A code near a rect may go where 0.8.0 kept
  it.
- Colour data of removed appearances kept by other references
  (GHSA-2r8v-x8mp-wp79, Low): the colour table, tint or transfer function a
  removed appearance painted with stayed in the output when something that
  does not draw it referred to it (0.6.0–0.8.0); the removed drawing itself
  was removed. The output's use check now fails on it.

### Added
- `redact` cuts more of what crosses a rect instead of refusing the
  page (0.8.0 cut only disjoint axis-aligned rectangles and straight
  strokes):
  - any filled shape — curves, polygons, self-intersecting paths,
    several subpaths, overlapping or rotated rectangles — keeps its part
    outside the rects with its fill rule (`Redaction::paths_cut`);
  - an axial (type 2) shading in page content whose colours inside the
    rects are all shown outside them on the page
    (`Redaction::shadings_cut`);
  - a rectangle filled with a tiling pattern whose part outside the
    rects shows a whole period of the pattern.
  Other shadings and patterns crossing a rect stay refused; a cut
  shading or pattern keeps its data whole (`docs/limitations.md`).
- Forms: `remove_annotations` also removes widgets meeting a rect, and
  their form field when no widget of it is left — value and description
  with it (`Redaction::fields_removed`, CLI `fields removed`). With
  `remove_javascript`, or when fields are edited, an XFA form beside its
  AcroForm is removed (`Redaction::xfa_removed`): its packets hold the
  scripts and a copy of the field values. Signature fields, forms that
  render from XFA alone and field trees that cannot be edited exactly
  are refused.
- `embed_substitute_fonts` also embeds the substitute of a non-embedded,
  non-symbolic simple TrueType font named after a Standard 14 font or
  its alias (ArialMT, TimesNewRomanPSMT …).
- `redact` edits images at 1, 2 and 4 bits per component, through chains
  of general filters, and in CCITTFax or JBIG2 (without
  `/JBIG2Globals` or a file header); the edited copy is written
  unfiltered.
- `redact` verifies its output against the input alone, independently of
  what the edit recorded (`docs/redaction-safety-model.md`): every
  content-bearing stream an edited page used is drawn again by the output
  or absent from it, whatever object number or reference keeps a copy;
  pages not edited draw from the same streams; an annotation an edited
  page lost is in no dictionary of the output; every object is reachable
  from the trailer. A name that resolves to nothing counts, over the
  input, as using everything the page reaches.
- `docs/redaction-safety-model.md`: what `redact` guarantees, reports,
  does not guarantee or refuses, per surface; the verification layers.
- Tests: one regression test per published advisory
  (`tests/redact_advisories.rs`, checked against every version by
  `scripts/check-advisory-regressions.py`; results in
  `docs/security/advisory-regressions.md`); generated non-interference
  tests (`tests/redact_model.rs`) and the `redact_model` fuzz target,
  where a false success fails like a crash. They cover hidden and
  optional content, thumbnails, filled shapes, shadings and tiling fills.

### Changed
- A removed annotation or form field that anything kept still refers to
  is refused (checked by identity before writing, and against the
  rewrite's object map); a field keeping widgets must still show one,
  and a button value other than `/Off` must be the current state of a
  shown kept widget.
- Anything a removed annotation or form field held — its actions and
  their targets, indirect text and rich text, its popup, the objects of
  its appearance, streams or not — that the document keeps only through
  entries no reader uses (private data, an annotation key its subtype
  does not define, an `/AA` entry that names no trigger) is refused; the
  use is read by type from the catalog and the pages; an action, `/AA`
  dictionary or popup stays only where it is used as one, the
  annotation's own data only as the value of an entry defined to hold
  data. Limits: `docs/limitations.md`.
- With `remove_javascript`, what is left of the catalog's `/AA` after
  its scripts are removed is carried (it was refused whole).
- A NoZoom or NoRotate popup without an appearance stream, kept on an
  edited page, is no longer refused: it draws nothing on the page.
- The verification's use walk reads the graphics state as readers do:
  each parameter's latest value with the resources it was selected in;
  optional content by the default viewing configuration; a button's
  states as it presents them. Some files all readers draw are refused
  because of this (`docs/limitations.md`); for example an edited page
  drawing a form or image whose `/OC` is a membership dictionary.
- The verification checks read one index of the output (each stream
  decoded once); annotations tied to removed ones are found in linear
  time (32,000 annotations: about 4 s → 1.1 s); the uninspected-data walk no
  longer copies direct values (300,000 structure attributes: preflight
  peak memory 1.24 GB → 0.37 GB).

### Fixed
- A refusal naming a long chain of references elides the middle of
  the route past 200 characters (it was as long as the chain).

## [0.8.0] - 2026-11-10

### Security
- Removed data kept through other references (GHSA-cjhc-76x8-crrq,
  Medium): when something else in the document (a private catalog or page
  entry, `/PieceInfo`, an attachment, a structure `/MCR /Stm`) referred to
  an object `redact` replaced or removed whole, it was written to the
  output unchanged: an edited page's original content stream and a removed
  link's appearance with what it draws (0.6.0–0.7.0); masks of removed
  annotation images and content they draw through patterns or soft mask
  groups, a removed annotation's dictionary as a stream's, removed Type 3
  glyph procedures and the font's former `/ToUnicode` (0.7.0). Verification now
  fails on any such copy, and removing an annotation whose appearance draws
  through resources it shares is refused.
- Readers disagreeing on CMaps (GHSA-3f9j-35f2-6659, Low): `redact`
  (0.6.0–0.7.0) read some embedded CMap constructions differently from
  Poppler, MuPDF and pdf.js — a code defined by `cidchar` and a later
  `cidrange`, the same value at two code lengths, bf mappings, definitions
  after `endcmap`, codes passed through an Identity base, `/WMode` 2,
  odd-length hex codes, stray tokens, overlapping codespace lengths — so
  glyphs it kept could be drawn inside the rect by those readers. The
  latest definition now wins, by code length, and the other constructions
  are refused.

### Added
- `redact` keeps and edits the structure tree instead of refusing one
  with alternate text: every element the tree's references tie to
  content the edit touches
  (matched by `MCID` through `/K`, `/ParentTree`, `/IDTree`, `/MCR`,
  `/OBJR`), and its ancestors, loses `/Alt`, `/ActualText`, `/E`, `/T`,
  `/Phoneme`, `/AF` and the strings of its attribute objects; references
  to removed annotations and edited originals leave `/K`. Cycles and
  trees that cannot be edited exactly are refused; verification re-reads
  the output's tree. `Redaction::{structure_texts_removed,
  structure_items_removed}`. `remove_structure_tree` still removes the
  whole tree. Tagged links and annotations removed with a rect no longer
  refuse.
- `uninspected_data(&Document, &Limits) -> DataInventory`
  (`DataItem`, `DataRole`, `DataStatus`): every stream by what `redact`
  does with it — searched, interpreted, uninspected (listed: attachments,
  metadata, thumbnails, scripts, XFA, rich text, multimedia, application
  data, undrawn images and forms, unknown streams and entries), not
  carried. `Diagnosis::data`, `Redaction::uninspected`,
  `RedactOptions::refuse_uninspected` (CLI `--refuse-uninspected`):
  refuse an output carrying uninspected data. `preflight-redaction` and
  `redact` print the inventory.
- `redact` removes the thumbnail (`/Thumb`) of every edited page
  (`Redaction::thumbnails_removed`).
- `redact` edits images with a soft mask (`/SMask`, 8-bit DeviceGray):
  the mask's samples inside the rects are made opaque in a copy.
- `redact` edits Separation and DeviceN images.
- Type 0 CMaps honour notdef mappings (`beginnotdefchar`,
  `beginnotdefrange`, §9.7.6.3), inherited through `usecmap` too: a code
  in the codespace with no defined mapping takes the notdef CID (every
  code in a range the same one) instead of CID 0, in rendering, text
  extraction and redaction alike. Malformed notdef blocks are
  `Error::Structure`; their entries count against `max_text_codes`.

### Changed
- `redact` refuses text showing a Type 0 code that its CMap maps by no
  `cidchar` / `cidrange` (a notdef mapping, no mapping, or bytes in no
  codespace range): Poppler, MuPDF and pdf.js draw such codes with
  different glyphs and widths, so later glyphs fall in different places.
  Fonts that only declare such mappings still redact.
- An embedded CMap based on Identity-H/V (`usecmap`) inherits its
  `<0000> <FFFF>` codespace when splitting a string into codes.
- A CMap code defined both by `cidchar` and `cidrange` takes the later
  definition, as Poppler, MuPDF and pdf.js read it (the `cidchar` won
  before); mappings are matched by code length, and `redact` refuses a
  code whose value another length maps to another CID.
- `redact` takes an annotation without an appearance stream where
  readers draw it: `/Rect` and its geometry (formerly refused when the
  geometry left `/Rect`), grown by line endings and leader lines; one
  with a caption or a cloudy border is refused.
- `redact`'s verification also fails when the output holds an edited
  page's original content stream other than as a page's `/Contents`, a
  removed link's appearance, the masks of removed images, a removed Type 3
  glyph's procedure or the font's former `/ToUnicode`, a removed
  annotation's dictionary as a stream's dictionary, or an edited page's
  thumbnail — whatever refers to it; removing an annotation whose
  appearance draws through patterns, shadings, soft mask groups or Type 3
  fonts, or names resources it does not have, is refused.
- `redact` refuses text in a CMap with constructions Poppler, MuPDF and
  pdf.js read differently (bf mappings in an encoding CMap, definitions
  after `endcmap`, codes an embedded CMap passes through an Identity base (`usecmap` Identity) rather than listing them, a `/WMode`
  other than 0 or 1 or defined twice, odd-length hex codes, stray
  tokens, codespace ranges of different lengths sharing leading bytes).
- `Diagnosis` is `#[non_exhaustive]` and gains `data`; its image
  blockers list a soft mask only when `redact` cannot edit it.
- An appearance-less Highlight, Underline, StrikeOut or Squiggly reaches
  half its tallest quadrilateral's height past it in `redact`'s extent
  (Poppler and MuPDF draw a highlight's rounded ends up to 0.19 × the
  height past it).

## [0.7.0] - 2026-11-10

### Security
- Input object streams carried into the output (GHSA-vph3-9p4m-58fh, Medium):
  when an object of the input referred to one of its object streams,
  `redact` (0.6.0–0.6.2) and `remove_document_metadata` (0.1.0–0.6.2)
  wrote that stream out with the objects they had removed (annotations,
  links, `/Info`) still inside it. Such inputs are now refused.
- Readers disagreeing on literal strings (GHSA-f228-qvw7-4x37, Low): a literal
  string with an unescaped carriage return is a line feed to some readers
  and a CR to others; `redact` (0.6.0–0.6.2) could keep glyphs that MuPDF
  draws inside the rect. Such documents are now refused.
- Readers disagreeing on CMap codes (GHSA-xpph-r5fc-83rj, Low): codes written as
  literal strings in an embedded CMap are applied by MuPDF and pdf.js and
  rejected by Poppler; `redact` (0.6.0–0.6.2) could keep glyphs those
  readers draw inside the rect. Such fonts are now refused.

### Added
- `RedactOptions::remove_javascript` (CLI `--remove-javascript`,
  `Redaction::javascript_removed`): every JavaScript action and the
  `/Names /JavaScript` tree are removed instead of refusing a document
  whose catalog runs scripts; verification checks none is left.
- `RedactOptions::embed_substitute_fonts` (CLI
  `--embed-substitute-fonts`): before redacting, each non-embedded Latin
  Standard 14 Type 1 font (Times, Helvetica, Courier, and aliases such
  as Arial) is replaced document-wide by a TrueType font embedding the
  bundled Liberation face, with every code's glyph name and advance
  written out, so every reader draws exactly those glyphs at the same
  positions and the text is redacted by ink (`Redaction::fonts_embedded`).
  The output shows Liberation's glyph shapes for those fonts. Without
  the option such text stays refused.
- `redact` removes a shading (`sh`) in page content that paints only
  inside one rect — its extent the clip's bounds narrowed by its
  `/BBox` — with its `/Resources /Shading` entry and everything it
  reaches (`TargetKind::Shading`, `Redaction::shadings_removed`, CLI
  `shadings removed:`); verification checks by content digest that no
  removed shading is left. A shading crossing a rect, also painted
  outside the rects, unbounded, in a form, or sharing any object it
  reaches with anything else stays refused.

### Changed
- Literal strings: an unescaped carriage return, alone or in CRLF, is
  read as one line feed (§7.3.4.2), as an unescaped LF already was;
  `Warning::LiteralStringCarriageReturn` records such strings (in
  content, and once per document for objects). `redact` refuses a
  document holding one.
- Embedded CMaps may write codes as literal strings; they are read like
  hex codes. `redact` refuses text in such a font (readers disagree).
- A document loads each font dictionary once per set of limits and
  reuses it across operators and pages within an operation (a render,
  an extraction, a redaction; kept per thread, so `Document` stays
  `Send`) (the warnings the
  load recorded are recorded again on each use); the fonts kept are
  capped at 64 MiB of decoded data and 2,048 fonts; a reused font is not
  decoded again, so it does not count against `max_total_decoded_bytes`
  again. A page drawing one font 20,000 times no longer exceeds it.
- `redact` looks for copies of removed text (`elsewhere`) in optional
  content that is off and in annotation appearances too, and without
  evaluating glyph outlines (CR, LF and CRLF compare as one line end; a
  page whose appearances cannot be read has its own text searched and is
  listed unsearched): the Corpus redacts in 7.6 s instead of 50.3 s,
  outputs unchanged.
- `Limits` implements `PartialEq`, `Eq` and `Hash`.
- `Redaction` is `#[non_exhaustive]` (a result, read only; its new
  fields would have broken struct literals anyway).
- `redact` redacts hairlines (`0 w`) as their zero-width centreline and
  strokes, cut fills and stroked text under stroke adjustment
  (`/SA true`) as their user-space geometry, instead of refusing them:
  both only move kept ink at device-pixel scale (none found inside a
  rect beyond 1.5 device pixels from its edge, Poppler, MuPDF and
  pdf.js at 72–1200 dpi). The diagnosis still reports hairlines as
  uncertain.
- `redact` no longer refuses a page for selecting a tiling pattern: a
  path it paints clear of the rects is kept, one wholly inside a rect is
  removed with the pattern (and its `scn`), checked by digest. A
  pattern also painting kept content when one of its uses is removed,
  paths across a rect, text meeting a rect, forms and patterns sharing
  objects stay refused.
- Resource lookups borrow direct resource dictionaries instead of
  cloning them per name (a page with 1,600 fonts redacted in 0.2 s,
  was 1.0 s).

- `redact`: a round-capped piece of a cut stroke whose both ends are
  cuts is stroked with square caps, so its band ends exactly at the
  rects (it lost the round caps' corners). Square caps were already
  exact; a round-capped piece keeping one of the path's own ends still
  loses its cut cap's corners.
- `redact` cuts stroked curves crossing a rect instead of refusing them:
  by subdivision into exact sub-curves, keeping each whose control
  points' bounds grown by the stroke's reach clear the rects. Curved
  fills and dashed curves cut at a rect stay refused.
- `redact` removes stroked, fill-and-stroke and invisible text
  (`Tr` 1–3, OCR layers included) instead of refusing it: invisible
  codes by a generous box around their advance united with their
  outline, stroked ones by their outline grown by the stroke. Clipping
  text modes stay refused.
- `redact` edits images with `/Interpolate true` or `/OC` (smoothing and
  optional content do not change which samples are drawn where).
- `redact` edits DeviceCMYK, Indexed and ICCBased (N 1, 3, 4) images
  (zeroed samples carry nothing whatever colour they show; a zeroed
  index selects the palette's first colour); four-component and Indexed JPEGs stay
  refused. Pages with `/UserUnit` are redacted in their user space,
  the space the rects are given in. An ICCBased space is accepted only
  when its `/Alternate` (which a reader may fall back to) is absent or a
  device space: an Indexed alternate would make the samples palette
  indices.
- `redact` removes text in Type 3 fonts whose CharProcs are paths
  instead of refusing it: each CharProc is evaluated for the bounds of
  what it fills and strokes (strokes grown by their reach; clips in it
  decide nothing), mapped by `/FontMatrix` and united with the code's
  advance cell. CharProcs with images, XObjects, text, shadings, `gs`,
  patterns, named colour spaces, marked content with properties or
  hairline strokes stay refused, as do FontMatrices stretching one axis
  over 16:1. A CharProc starts from the line state it is shown with;
  stroke text modes do not inflate Type 3 glyphs; CharProc ops count
  against `max_diag_exec_ops`, refused CharProcs included (a CharProc
  is charged a bound on its ops — half its decoded length — before it
  is parsed, and refused unparsed when that exceeds what is left).
  A Type 3 glyph the output no longer shows loses its definition: its
  CharProc, the codes naming it (encoding, widths, ToUnicode); a font
  losing glyphs that a place the walk does not read also uses (a
  pattern, a form field's `/DR`, …) is refused.
- `redact` accepts marked-content replacement text (`/ActualText` on
  any tag, `/Alt`, `/E`) written in the content: where anything in the
  sequence is edited, the three keys are dropped (other keys such as
  `/MCID` kept) and their text is searched for elsewhere; an untouched
  sequence keeps them. Named properties and marked-content points
  carrying them stay refused.
- `redact` accepts Type 3 glyphs drawn by images (inline, or image
  XObjects from the font's resources; Chrome's bitmap glyphs, TeX's
  bitmap fonts): an image paints its unit square under the CTM. A
  removed glyph's images leave the font's resources with it (verified
  like an edited image's original: gone, or still drawn and reported).
  Forms in CharProcs, and images drawn from resources the font
  inherits by a removed glyph, stay refused.
- `redact` accepts stroke adjustment (`/SA true`) for content it does
  not change and whose ink it does not move: while it is on, any stroke (paths, stroked text, a
  Type 3 CharProc's) and any fill that would be cut at a rect are
  refused; text fills, images, fills removed whole and fills clear of
  every rect are accepted. It was refused wherever set. As without it,
  kept content within one device pixel of a rect's edge may be drawn
  into that pixel by readers that snap to their grid (documented).
- `redact` edits Indexed images with their default `/Decode [0 255]`
  and images whose `/ColorSpace` is a reference to an array (Indexed,
  ICCBased) or to `/DeviceCMYK`; a reference to a reference is refused
  wherever a colour space is read (the space, an Indexed base and its
  ICC profile, a named resource): Poppler does not follow such a chain,
  so readers would disagree on what is drawn.

### Fixed
- A rewrite that edits or removes anything (`redact`,
  `remove_document_metadata`, `Edit::rewrite`, the `remove_*` editors,
  `rewrite_with` removing usage rights) refuses a document in which an
  object refers to an input object stream or cross-reference stream:
  written out, the stream kept the input's objects as they were
  (removed annotations, the dropped `/Info`). A plain `rewrite` copies
  it as before.
- `redact` verification fails when the output carries an input object
  stream or cross-reference stream (something referred to it): it would
  hold the input's objects as they were, edited ones included.
- Content written by `redact` and the `remove_*` editors escapes every
  byte below 0x20 in literal strings; a raw CR or LF there was read
  differently by different readers, changing kept text in some.
- `diagnose_redaction` and the editors grew stroked text by the stroke's
  reach under the text matrix (font size included) instead of the CTM,
  reporting it far larger than drawn.

## [0.6.2] - 2026-11-08

A security fix for `redact`; no public API change. Release notes:
`docs/releases/v0.6.2.md`.

### Security
- **`redact` kept the positioning of removed text (0.6.0, 0.6.1,
  GHSA-9mw8-m2cr-vxqm).** The positioning and advances of removed
  glyphs stayed in the output. Between two shows still drawing glyphs,
  the text positioning is now folded into one move to the next kept
  glyph, values set only for removed text are dropped, and the empty
  text objects and saved states it leaves are removed; kept text does
  not move. A form, an image or an unknown operator inside a text
  object among removed text is refused.

## [0.6.1] - 2026-11-08

A security fix for `redact`; no public API change (`cargo
semver-checks` against 0.6.0: no semver update required). Release
notes: `docs/releases/v0.6.1.md`.

### Security
- **Content hidden by a clip inside a rect was kept (0.6.0,
  GHSA-x455-j82p-6jmv).** `redact` treated text, images and
  paths that a clip kept from showing inside every rect as not hits,
  and accepted text in a non-embedded font under a rectangular clip
  clear of the rects. A clip hides ink, not data: such text is still
  extracted and selected, such image samples and path coordinates still
  read, where they stand inside the rect. Text, images and paths are
  now hits wherever they meet a rect, clipped or not (removed, zeroed
  or cut); the non-embedded exception is withdrawn; content under a
  clip that is not a rectangle is no longer refused for that reason.
  The one deliberate exception is a shading (`sh`), still accepted
  under a rectangular clip meeting no rect (its resource is kept as it
  is).
- **Strongly anisotropic text could be kept where it is drawn inside a
  rect (0.6.0, GHSA-frr2-h56x-mr4h).** Under a text matrix stretching one axis far more than
  the other, Poppler draws glyphs away from where their outlines lie,
  so a code this crate placed outside a rect could be drawn inside it.
  `redact` refuses text whose text matrix, CTM or their product
  stretches one axis over 16 times the other.

## [0.6.0] - 2026-11-07

The first release of `redact`, positional redaction that removes what
is drawn inside page rectangles and checks the written bytes; and
rendering fidelity work since 0.5.1. No public item is removed or
changed (`cargo semver-checks` against 0.5.2: no semver update
required); the minor bump is for the new API and for observable
behaviour (glyph placement, page size, image minification, widths).
Release notes: `docs/releases/v0.6.0.md`.

### Added
- **`redact` / CLI `redact`: positional redaction**, separate from
  the experimental editors. Inside the caller's page rectangles it
  removes text codes, zeroes image samples, removes or cuts painted
  paths and removes links — never painting over anything — and checks
  the written bytes before returning them; anything it cannot process
  exactly is a typed error and no PDF. A success makes three separate
  statements (`docs/features/redaction.md`, module docs of `redact`):
  1. **the rects** (verified): the same rects, run again on the
     output, find nothing left to remove or cut;
  2. **the edited originals** (verified): no live stream of the
     output, stored or decoded, equals an edited image's or form's
     original or a removed annotation's appearance, and no dictionary
     equals a removed link or annotation — except an object the output
     still invokes elsewhere (another page, the same page outside the
     rects, an annotation appearance), which is reported. Equal digests
     are the test: a re-encoded copy of the same picture is not
     detected. The output is a single revision with no unreachable
     objects;
  3. **the rest of the document** (reported, not guaranteed):
     `elsewhere` lists removed text found again (other pages' text,
     object strings) and originals still invoked; `residual` audits
     what else the output carries.
  `/Info` and XMP metadata are always removed.
- What `redact` edits: text in an embedded font shown in fill mode
  (`Tr 0`), whole glyphs whose ink meets a rect; 8-bit DeviceGray/RGB
  images (unfiltered, Flate or one DCT, axis-aligned, unmasked), per
  page when shared; Form XObjects nested up to 16 deep, in
  per-invocation copies whose resources name only what they draw;
  paths wholly inside a rect (removed) or crossing its edge (filled
  axis-aligned rectangles cut exactly; straight strokes cut in user
  space accounting for width, caps, joins, miter limit, dash pattern
  and phase, and the CTM); `/Link` annotations meeting a rect; inline
  images, annotations and anything else clear of every rect (kept as
  written); ExtGState stroke parameters (applied) and colour or
  compositing parameters (passed through); shading patterns as colour;
  optional content (taken as drawn, hidden or not); content under a
  clip that is exactly a rectangle meeting no rect (not a hit, whatever
  it is).
- `RedactOptions`: `remove_structure_tree` (remove a structure tree
  carrying alternate text instead of refusing), `refuse_copies_elsewhere`
  (refuse whenever anything is found elsewhere), `remove_annotations`
  (remove Text, FreeText, Line, Square, Circle, Polygon, PolyLine,
  Highlight, Underline, Squiggly, StrikeOut, Caret, Stamp, Ink and
  Popup annotations meeting a rect **whole** — outside the rect too —
  with their popups and replies). `Redaction` reports the counts,
  `elsewhere` (`Elsewhere`, `ElsewhereLocation`, `Removed`) and the
  residual audit.
- Refused (typed error, no output), among others: text in a
  non-embedded font (a reader draws it with a font of its own choosing,
  so where its glyphs reach is not known), Type 3 and vertical fonts,
  text in any mode but `Tr 0`; curves, non-rectangular fills and
  corners whose join reaches a rect crossing a rect; a translucent or
  blended dashed stroke cut into pieces; non-link annotations meeting a
  rect (without `remove_annotations`), widgets, signatures and media
  meeting a rect, NoZoom / NoRotate / `/FixedPrint` annotations and
  Text annotations not removed, appearance-less annotations whose
  geometry leaves their `/Rect`; tiling patterns, shadings that may
  paint inside a rect, soft masks, `/Font` and `/SA true` set by
  ExtGState; masked, CMYK or indexed images and inline images meeting a
  rect; non-rectangular clips meeting a rect; `/ActualText`; signed or
  encrypted documents. Square and round caps cut at a rect lose up to
  half a line width of the band next to it.
- `scripts/verify-redact.py` (run on every pull request) checks
  `redact` with qpdf, pdftotext and pdftoppm;
  `scripts/eval-redact-corpus.py` evaluates it on a slice of the
  compatibility corpus.
- `/BrotliDecode` (PDF Association extension EXTN-BROTLI-1 to PDF 2.0):
  RFC 7932 data including large windows, Flate predictors, refused on
  inline images. Output and decoder memory are bounded by
  `max_stream_bytes`. New dependency `brotli-decompressor` (BSD-3-Clause
  OR MIT, no unsafe code).
- Automatic stroke adjustment for `/SA true` (§10.7.5): a filled
  axis-aligned rectangle and strokes of axis-aligned straight segments
  or rectangles get edges on whole pixels, at least one pixel apart.
  The default (`/SA false`) is unchanged.

### Changed
- A non-embedded Standard 14 font without `/Widths` (or a
  metric-compatible alias such as Arial) is laid out with the Adobe
  Core 14 AFM widths of the font its name spells (style from the name,
  not the descriptor's flags), as readers lay it out (§9.6.2.2),
  instead of the bundled substitute's advances, which only approximated
  them (by up to about 0.002 em per glyph). Rendering, text extraction and the
  editors place such text where Poppler and pdf.js do. Glyph shapes
  are still the substitute's.
- A page's pixel size is rounded up instead of to nearest, so the whole
  page box is drawn (595 × 842 pt at 96 dpi: 794 × 1123 px, was
  793 × 1123), as pdftoppm sizes it. Exact sizes do not change.
- Minified images drawn without rotation or skew (up to 8 samples per
  pixel and axis) are area-averaged instead of sampled on a grid, so
  dithered scans and halftones no longer alias.
- Glyph x is placed on a quarter pixel (a whole pixel above 50 px
  high), with the same conditions as the baseline floor below.
- Glyphs are placed on the device grid as Poppler's Splash places the
  glyphs it caches. Unrotated text only filled with a colour (`Tr` 0,
  and the fill of `Tr` 4) has its origin's device y floored, x exact;
  an uncoloured (`d1`) Type 3 glyph that fits its font's `/FontBBox`
  has x and y floored. The origin is computed in f64. Stroked, clip,
  pattern-filled, rotated and coloured Type 3 glyphs, shapes, advances
  and extracted coordinates do not change. Across the corpus SSIM
  against Poppler improves on 140 files (mean +0.027, MAE −0.006):
  Chrome prints text as Type 3 glyphs (`chrome-wiki-en-pdf`
  0.61 → 0.94, `chrome-wiki-ko-hangul` 0.60 → 0.94), `issue4061`
  0.77 → 0.99, `irs-fw9` 0.74 → 0.91; one small loss (`bug1844583`
  0.680 → 0.664, a widget border Poppler omits).
- A rewrite writes each real number as the shortest decimal that reads
  back as the same value; it rounded to 10 decimals, which changed
  values such as `.00100000005`.

### Fixed
- A simple font's code without a `/Widths` entry (outside `/FirstChar`
  … `/LastChar`) takes the descriptor's `/MissingWidth` (Table 120); it
  was advanced by 0, so the text after it was placed too far left — in
  rendering, extraction, the editors and the diagnosis.
- `/ActualText` replacement text is a blocker on any marked-content
  tag, not only `/Span`; in redaction, `/Alt` and `/E` on marked
  content are too.
- Word spacing (`Tw`) no longer applies to a two-byte code `<0020>` in
  a CMap that also has one-byte codes (§9.3.3: single-byte code 32
  only) — in rendering, extraction and the editors.
- Content rewritten by the region, text and image editors (and
  `redact`) keeps its exact numbers and names: numbers were rounded to
  four decimals (`.00014 cm` became `.0001`, moving content outside
  the edited area) and names were written unescaped (`/Im#2331` read
  back as `/Im1`, another resource).
- `diagnose_redaction` and the editors: rectangles under a rotated CTM
  are bounded by all four corners; Type 3 glyphs and vertical text are
  reported as uncertain (their extent was estimated); images with
  `/Alternates` or OPI block; content clipped away from every rect is
  not a hit; an operator other than path construction inside a path
  object is refused (§8.2).
- A `null` appearance state of an annotation is absent (§7.3.7): with
  no `/AS`, only the other states count, and none means nothing to draw
  instead of a refusal.
- A `/Link` annotation without an appearance stream now draws its
  border — `/C` as the colour, width and dash from `/BS` or `/Border`
  (default `[0 0 1]`), `/BS /S /U` as an underline — as Poppler,
  pdf.js and Acrobat do. It was silently left out, so pages with
  coloured link boxes (LaTeX hyperref's default, for example) were
  reported as exact renders while missing them. A link without `/C`,
  or with a zero width, still draws nothing.

## [0.5.2] - 2026-11-07

A security fix for the content editors and the redaction diagnosis;
no public API change (`cargo semver-checks` against 0.5.1: no semver
update required). Release notes: `docs/releases/v0.5.2.md`.

### Security
- **The content editors and `diagnose_redaction` located content drawn
  under nested transforms at the wrong coordinates (0.1.0 – 0.5.1,
  GHSA-2337-4h5g-jqwx).** Their content walker composed a nested `cm`,
  and a Form XObject's `/Matrix`, as CTM × M instead of M × CTM
  (ISO 32000-2 §8.4.4, §8.10.1). For such content `remove_text`,
  `remove_image_region`, `remove_region`, `remove_regions` and
  `remove_regions_and_document_metadata` (CLI `experimental-remove-*`)
  could leave content inside the caller's rectangles in place while
  returning `Ok`, and could edit content outside them;
  `diagnose_redaction` (CLI `preflight-redaction`) could report no
  target in a rectangle that contains painted text or images. These
  APIs are documented as content editors and a diagnosis without a
  "safe" verdict, not as redaction tools; the fix makes them locate
  content where it is drawn. Rendering and text extraction compose
  transforms correctly and were not affected.

## [0.5.1] - 2026-11-07

Rendering robustness and
a security fix; no public API change (`cargo semver-checks` against
0.5.0: no semver update required). The patch version covers behaviour
changes on hostile or extreme input; on the 511-file compatibility
corpus one file improves and every other renders, extracts and
rewrites identically. Release notes: `docs/releases/v0.5.1.md`;
plan and measurements: `docs/plans/v0.5.1.md`.

### Security
- **Dashed strokes could take minutes to render (0.1.0 – 0.5.0).**
  Round or square caps on a dash pattern along a long path made the
  rasteriser's work grow with the square of the edges crossing each
  pixel row: a 15 KB content stream took 63 s in 0.5.0 at width 100 and
  over 170 s at width 600 (release build, default settings, 600 pt page
  at 72 dpi). A dashed stroke's work is now estimated before drawing —
  Σ over pixel rows of (edges of the dash segments reaching the row)²,
  per stroke and summed over the page, and all segments' edges — and a
  stroke over a bound is refused with `Error::Unsupported` ("dashed
  stroke"), never approximated. The bound is on estimated work, not on
  time: dashed strokes inside it have been measured at up to a few
  seconds (release, 600 pt page at 72–300 dpi), and rendering time in
  general is not bounded — render untrusted documents under an
  application time limit (`docs/security.md`). A stroke that covers the
  page from every point through round or square caps draws one segment
  (every pixel fully covered, as by all of them); other dashed strokes
  draw exactly as before. Found by the nightly render fuzzing.

### Changed
- `Limits::default().max_xobject_depth` is **48** (was 32), from a
  stack measurement of every nesting path (forms, transparency groups,
  soft-mask groups, annotation appearances, Type 3 glyphs) on macOS
  arm64 and Linux x86_64: at 48 each needs less stack than 0.5.0
  needed at 32 — at most ≈ 1.2 MiB in a debug build, ≈ 0.25 MiB in
  release — so the default fits a 2 MiB thread. Documents nested 33–48
  levels deep now render instead of `LimitExceeded`
  (`diagnose_redaction` and the region removers follow them too). A
  caller's own limit is unchanged; raising it costs ≈ 25 KiB (debug) /
  5 KiB (release) of stack per level.
- The clip and soft masks held by the graphics state (one byte per
  page pixel each) are bounded: those alive at once may take at most
  `max_render_buffer_bytes`, an allowance of their own beside the page
  and its layers; beyond it, `LimitExceeded`. Shared masks (Fixed,
  below) make this reachable only by many *distinct* nested clips at a
  high resolution — e.g. 32 nested forms with ever smaller BBoxes at
  600 dpi, which 0.5.0 drew with ≈ 0.9 GB.
- New refusals on extreme input, all `Error::Unsupported` (an existing
  variant): "dashed stroke" (Security, above), "stroke width" and
  "geometry extent" (Fixed, below) — the last two replace panics.
- The content interpreter dispatches the operators that re-enter it
  (`Do`, `gs`, text showing, path painting, inline images) from a small
  stack frame, cutting the stack per nesting level by 40–60 % in debug
  builds and 10–30 % in release. No rendering change.

### Fixed
- **Clip-mask memory.** Every `q`, form, group and pattern cell copied
  the clip mask — `re W n` followed by 1000 `q` cost 1000 page-sized
  masks (2.2 GB at 600 dpi on a 600 pt page; tens of GB at the default
  pixel cap), with no limit. A saved state now shares the masks, a
  clip that cuts nothing away (such as a form BBox enclosing the clip)
  keeps the mask, and the masks are bounded (Changed, above). The same
  1000 `q`: 119 MB. Present since 0.1.
- **Panic on a stroke far wider than the page** (e.g.
  `99999999999999999999 w`), inside the rasteriser. A stroke wider than
  2^24 device pixels made of straight segments with round joins or
  miters within their limit, covering the page from every point, is
  now narrowed to a covering width (the same coverage, up to the
  rasteriser's rounding at a far edge); any other is refused with
  `Error::Unsupported` ("stroke width"). Present since 0.1; found by
  fuzzing.
- **Panic on geometry reaching about 5 × 10⁸ device pixels**, inside
  the rasteriser. A path beyond ±2^24 device pixels is now skipped
  when it lies entirely off the page (a clip there leaves nothing
  visible) and refused with `Error::Unsupported` ("geometry extent")
  otherwise. Present since 0.1; found by fuzzing.

### Testing and tooling (no library change)
- Fuzz targets `render_content` (a valid page with every resource kind
  the renderer draws, its content stream generated from the input) and
  `render_graph` (page trees and form graphs with cycles, sharing,
  soft masks, patterns, broken references and object streams; at most
  250 form invocations a page inside the target), with committed
  synthetic seeds (`fuzz/README.md`).
- CI: a render fuzz smoke job on every pull request (seeds plus 3000
  inputs per target, and a check that the seeds' pages paint), a
  Linux depth-and-stack job (debug and release), and a separate
  nightly workflow (`fuzz-nightly.yml`: 15 minutes per target daily,
  corpus kept in the Actions cache, `contents: read` only, with a
  self-test that a crash, a timeout and an out-of-memory each fail
  it). All of them run the targets through `fuzz/ci-run.sh`, which
  fails on any input libFuzzer saves, not only on its exit status
  (30 s per input).
- Stack and boundary tests for `max_xobject_depth` on every nesting
  path, run in child processes (`tests/render_xobject_depth.rs`); clip
  memory, extreme-width and dashed-stroke tests; property tests of the
  dashed-stroke and narrowing paths against the rasteriser's own
  output.

## [0.5.0] - 2026-11-05

`rewrite` now writes documents it refused before — PDF 2.0, XFA forms,
references to undefined objects (*Changed*). A document it wrote before
is written as before, unless a refusal check had missed it (*Fixed*: it
is now refused) or its trailer pushes it past `max_output_bytes`. The
new `rewrite_with` adds explicit policies: carrying executable content
and removing usage-rights signatures, each opt-in and reported. Every public API change is
additive, on `#[non_exhaustive]` types (`cargo semver-checks` against
0.4.1: no semver update required); the minor version is for the
behaviour changes under *Changed*. `rewrite_with` with the default
options gives exactly `rewrite`'s bytes and errors. Release notes:
`docs/releases/v0.5.0.md`.

### Added
- `rewrite_with(&Document, &RewriteOptions) -> Result<RewriteOutput, Error>`:
  the full rewrite under explicit policies, with a report of the
  executable content it carried. `RewriteOptions` (`#[non_exhaustive]`,
  `Default`, `with_*`) holds `ExecutableContentPolicy` (`Profile`, the
  default; `RefuseScriptsAndExternal`; `Carry`), `MultimediaPolicy`
  (`Refuse`), `UsageRightsPolicy` (`Refuse`, the default; `Remove`,
  below) and `Limits`. With the defaults the bytes and errors are
  exactly `rewrite`'s.
  - `Carry` carries document-level scripts (catalog `/AA`, a JavaScript
    `/OpenAction`, `/Names /JavaScript`) verbatim. It executes nothing
    and is **not sanitizing**.
  - `RefuseScriptsAndExternal` refuses every script, external or
    unknown action wherever it is, and XFA scripts.
  - The catalog `/RichMedia` and every signature refusal hold under
    every policy.
  - `RewriteOutput` (`#[must_use]`) gives the bytes and a
    `RewriteReport`. The report lists every carried action, multimedia
    annotation and XFA script (`ExecutableItem`: class by effect, kind,
    positional owner, `/Next` position, input and output object, script
    size, sharing), the structures that could not be classified, and
    the version change. It holds no script text, URLs, field names,
    name-tree keys or digests.
- `UsageRightsPolicy::Remove` (the default stays `Refuse`): `rewrite_with`
  deletes `/Perms /UR` and `/UR3` usage-rights signatures — and with
  them the extended rights they grant in a reader — dropping an empty
  `/Perms` and clearing `/AcroForm /SigFlags` bit 1 (every other bit
  kept). It refuses (`Error::SignaturePolicy`) a document with any
  other signature-like dictionary anywhere reachable (by structural
  markers, not handler names), a field `/Lock`, `/DSS` or `/Legal`, an
  XFA XML signature, a usage-rights signature that cannot be confirmed
  or is referenced from anywhere but `/Perms`, or a graph that cannot be
  read or searched completely. The output is reparsed and checked by
  walkers of its own before it is returned (no signature marker, no
  `/ByteRange`, every object reachable, exactly the declared removal);
  a failure returns no bytes. Nothing is verified or re-signed.
  - `RewriteReport::usage_rights() -> &UsageRightsOutcome`
    (`NotRequested`, `NonePresent`, `Removed(UsageRightsRemoval)`) and
    `signatures_removed()`. `UsageRightsRemoval` lists each removed
    signature (`RemovedSignature`: key, input object, `SubFilterKind`,
    the `UsageRight` categories, `/ByteRange` present), whether `/Perms`
    was dropped, the `SigFlagsChange`, seed values carried, the input's
    revisions and the `OutputCheck` counts. Content-free.
  - New `SignatureRule` variants: `UsageRightsNotRemovable`,
    `OtherSignaturePresent`, `SecurityStore`, `ResidualSignature`.
- `Error::refusal_reason() -> Option<RefusalReason>`: the policy
  refusals of the writers by class (signature, encryption,
  document-level script, script, external or unknown action,
  unclassified structure, multimedia), without reading messages.
- `examples/remove_usage_rights.rs`.

### Changed
- `rewrite`: a document that declares PDF 2.0 (header or catalog
  `/Version`) is written as 2.0 instead of refused, with the trailer
  `/ID` 2.0 requires (ISO 32000-2 Table 15): the input's permanent first
  identifier, the second the digest of the written body (deterministic;
  not carried by `remove_document_metadata`). Its structures — page
  `/Metadata`, associated files and embedded files, document parts —
  are carried as objects with references renumbered and sharing kept.
  A version above 2.0 is still refused; 1.x output is unchanged (no
  `/ID`). `max_output_bytes` now covers the whole written file, the
  trailer included.
- `rewrite`: a reference to an undefined object (ISO 32000-1 §7.3.10:
  no in-use or compressed cross-reference entry for that number and
  generation — absent, free, or another generation) is a reference to
  null. The reference is kept and points at a new indirect object
  whose body is `null` (one per undefined target), so array positions,
  dictionary keys and sharing are unchanged and the output has no
  dangling reference; each is recorded as
  `Warning::UndefinedReference`. Such documents were refused with
  `MissingReference`. A defined object that cannot be read (damaged
  body, missing object-stream member, reference cycle, limit) still
  fails the rewrite.
- `rewrite`: XFA forms are carried verbatim instead of refused — the
  `/XFA` stream or packet array (names, order, duplicates, stream bytes
  and filters) and `/NeedsRendering`, with renumbered references;
  nothing is parsed or regenerated. An XFA packet holding an XML
  signature — the XML-DSig namespace in a packet or in the packets
  together (a character reference, declaration or DTD can straddle
  two), character references expanded, UTF-8, UTF-16 or another
  ASCII-compatible encoding — is refused with `Error::SignaturePolicy`;
  a packet that cannot be read completely to check (filter, limits,
  external data, UTF-32 or another encoding that is not
  ASCII-compatible, a DTD) is `Error::Unsupported`. The `/Perms`
  (`/DocMDP`, `/UR`, `/UR3`) and signed-field refusals are unchanged.

### Fixed
- `rewrite`: the refusal checks (signatures, `/Perms`, scripts, XFA)
  missed an object reached through a compressed object whose value is
  a reference — `Document::deref` returns that reference — so, for
  example, a `/Perms /UR3` dictionary behind one was rewritten. They now
  follow such references to the object (64 hops at most, then a cycle
  error); the resolutions count against `max_reference_depth` like
  any other.
- `audit_residuals`: a reference chain's intermediate links (`5 0 obj
  6 0 R endobj`) were reported as unreachable objects; the reachability
  walk now resolves one hop at a time and reaches every link.
  A reference chain that closes on itself is still `CycleDetected`.

### Testing and tooling (no library change)
- Fuzz targets `rewrite_graph` (hostile object graphs: undefined, free
  and other-generation references, chains, cycles, XFA packet arrays,
  usage-rights signatures; model-based oracle), `rewrite_policy`
  (action graphs under every executable-content policy, with `Remove`
  too) and `signature_markers` (`Remove` against a ground truth of
  signature markers, near misses and placements).
- Compatibility runner: semantic round-trip categories for XFA,
  document / page / annotation / field actions, `/Names /JavaScript`,
  metadata, viewer preferences, PDF 2.0 (effective version, page
  `/Metadata`, associated files, document parts), multimedia and
  signatures; declared transformations (`transformed`, never counted as
  `pass`: T1 version raised, T2 usage rights removed); every rewrite
  configuration (`carry`, `remove-usage-rights`,
  `carry,remove-usage-rights`) measured in its own namespace, with the
  report checked against the runner's own inventory and signature
  reading; text agreement with annotation appearance text. Report only.
- `scripts/ci-regression.py`: figures per configuration; per-file
  changes of a configuration listed for review (the default stays the
  only enforced run). `scripts/usage-rights-audit.py`: qpdf and pypdf
  re-read input/output pairs for every signature marker (content-free;
  `--self-test` on a synthetic form).

## [0.4.1] - 2026-11-02

Patch release: cross-reference fixes only (`cargo semver-checks`
against 0.4.0: no semver update required). Release notes:
`docs/releases/v0.4.1.md`.

### Fixed
- **Cross-reference precedence across incremental updates** (ISO
  32000-1 §7.5.4, §7.5.6, §7.5.8; ISO 32000-2 §7.5.8.4). Per object
  number, the newest update section that lists it now decides — in use
  at a generation, compressed, or free — and older sections never
  override it. Before:
  - an update appended to a hybrid-reference file was ignored for every
    object the older section's `/XRefStm` stream listed (kasane read the
    old object while qpdf, Poppler and Quartz read the new one) — also
    after kasane's own `Edit::save_incremental`, and in `rewrite`;
  - an object freed by a newer section with the next generation (the
    §7.5.4 way to delete it) was still resolved from the older section;
  - xref-stream entries lost their generation (field 3), so `n g R` with
    `g > 0` did not resolve;
  - within one hybrid section the `/XRefStm` stream replaced the table's
    entries; the table is now searched first and the stream supplies
    only numbers the table does not list (qpdf, Poppler and Quartz agree
    when both list a number in use).
- Generations above 65535 on in-use entries, and xref-stream
  object-stream numbers or indices above 2³²−1, are refused instead of
  truncated onto another object; xref and object offsets are checked
  before conversion, so a 32-bit (wasm32) build cannot wrap an offset
  past 4 GiB onto an unrelated position. `/XRefStm` must point at a
  cross-reference stream and is honoured only in classic trailers.
- No public API change.

## [0.4.0] - 2026-11-01

Every public API change is additive on `#[non_exhaustive]` types
(`cargo semver-checks` against 0.3.1: no semver update required); the
minor version is for the behaviour changes below. Release notes:
`docs/releases/v0.4.0.md`.

### Added
- **Text without `/ToUnicode`** (text extraction only; glyph selection
  never uses it). Codes a font's `/ToUnicode` does not cover used to
  resolve only through a 216-name glyph table for simple fonts. Now:
  - every simple font, Type 3 included, maps encoding glyph names
    through the full Adobe Glyph List and Adobe's glyph-name rules
    (suffixes, ligature components, `uniXXXX…`, `uXXXX[XX]`; a name
    maps only when every part does; never private-use, controls or
    noncharacters) after the old table, which still decides for the
    names it knows — no earlier result changes;
  - a CFF program used through its built-in encoding names the glyph in
    its charset;
  - `ResolveKind::FontProgram`: the embedded program's Unicode `cmap`
    read backwards for the selected glyph (unambiguous glyphs only; a
    few equivalents such as space / no-break space decide), else its
    own glyph name (`post`, name-keyed CFF); never for a substituted
    face; bounded (`cmap`s covering more than 131 072 code points, or
    with unreadable headers, are not read backwards);
  - `ResolveKind::CharacterCollection`: Type 0 fonts of the Adobe
    registry map CIDs through `Adobe-<ordering>-UCS2` (§9.10.2 method
    3) — Adobe-Japan1 with the `cjk-fallback` feature; when the
    embedded program disagrees the code stays unresolved.
  `/ToUnicode`, when present, still decides alone. The Adobe Glyph List
  (BSD-3-Clause) is bundled as `src/agl.rs` (see NOTICE).
- **Annotation and form-field text, opt-in**:
  `TextOptions::with_annotations(true)` fills `ExtractedText::
  annotations` with one `AnnotationText` per annotation (`/Annots`
  order, each object once, popups with their parent): `/Contents`,
  `/RC` as stored, for widgets a `FieldText` (fully qualified name,
  `/FT`, `/V` and `/DV` as text — choices through `/Opt` to their
  display text — the value on the field's first widget only), and the
  characters the normal appearance draws, placed on the page.
  `AnnotationText::text()` picks one string by priority (field value,
  else `/Contents`, else the appearance) so nothing is counted twice.
  Default off: `chars` and everything else are unchanged.

### Changed
- **`rewrite` carries optional content.** A catalog `/OCProperties` was
  refused as outside the rewrite profile; a well-formed one is now
  carried verbatim with renumbered references — every group, the
  default and alternate configurations (`/BaseState`, `/ON`, `/OFF`,
  `/Order`, `/RBGroups`, `/Locked`, `/ListMode`, `/AS`, `/Intent`) and
  every content-level reference (page `/Properties`, XObject and
  annotation `/OC`, OCMDs with `/P` and `/VE`). Unknown keys are kept.
  A malformed one — missing `/OCGs` or `/D`, a group that is not an
  `/OCG` dictionary with a `/Name`, a wrong type, an `/Order` that
  contains itself, a usage application without `/Event` or
  `/Category` — is refused with `Error::Structure`; an `/Order` nested
  deeper than 32 levels or more than 262 144 configuration entries
  with `LimitExceeded`. Indirect values and `null` array entries are
  accepted (§7.3.10). A document that carries optional content is
  written with a header of at least `%PDF-1.5` (the larger of header
  and catalog `/Version`, then that floor; 2.0 is still refused); an
  incremental save never changes the header.
- **A new refusal: `max_pattern_tiles` on overlapping tiling patterns
  in Type 3 glyphs.** One corpus document (a Type 3 glyph showing text
  in a glyph-space tiling pattern) that rendered *wrongly* before now
  renders correctly only with 4 866 cell executions and is refused with
  `LimitExceeded { limit: "max_pattern_tiles" }` at the default 4 096;
  raise the limit to render it.
- **Pages that name a non-Normal blend mode** are composited on a
  transparent page group (below): their pixels may differ by ±1–2 levels
  where nothing blends.

### Fixed
- **Blend modes against the page were computed over white.** §11.4.7
  makes the page group isolated: objects composite against a
  *transparent* backdrop and the result is put on white paper at the
  end. Painting directly on white made every non-Normal blend mode
  wrong where nothing had been painted before (a group drawn with
  `/Difference` over the bare page came out in the complementary
  colour; `/Screen`, `/Lighten`, `/ColorDodge`, the non-separable modes
  … came out white). A page whose resources (forms, patterns, Type 3
  fonts, annotation appearances included) name a blend mode other than
  Normal is now rendered on a transparent backdrop and composited on
  white; other pages are painted exactly as before.
- **`/HardLight` on images, shadings and groups used a wrong formula**
  (the Screen half doubled the backdrop term). It is now
  Screen(b, 2s − 1) as §11.3.5 defines.
- **Stroked text had the wrong line width.** Glyph outlines in the
  stroking text modes (`Tr` 1, 2, 5, 6) were stroked with
  `line width × font size / 1000` in glyph space — about 7× too thin at
  12 pt, far too thick at large sizes or under a scaling text matrix —
  and without the caps, joins and dashes of the graphics state. They are
  now stroked like any path in user space (§9.3.6, §8.5.3.2).
- **A text object inside a Type 3 glyph moved the outer text.** A
  CharProc may hold its own `BT … ET`; its `BT` reset and its `Tj`
  advanced the text and line matrices of the text being shown, so the
  following glyphs of the outer string were drawn at the wrong place.
  Both matrices are now restored after the CharProc.
- **Tiling patterns counted cells that cannot reach the painted area.**
  The cell range of an overlapping (`/BBox` larger than the step)
  pattern was widened by up to two cells per side; those cells were run
  and counted against `max_pattern_tiles`. The range is now exact
  (no pixel changes; fewer cells executed).
- **Annotations with the NoRotate flag were turned with the page.** On a
  page with `/Rotate`, an annotation whose `/F` sets NoRotate (bit 5)
  is now drawn upright: its placed appearance is turned back by the page
  rotation about the upper-left corner of `/Rect` (Poppler's pivot).
  Pages without `/Rotate` and annotations without the flag are
  unchanged. NoZoom needs no change: a render is the page at
  magnification 1 at the requested resolution; there is no separate
  viewer zoom to compensate.
- **CFF fonts with a predefined charset drew `.notdef` for their
  glyphs.** A `/FontFile3 /Type1C` program whose Top DICT selects the
  ISOAdobe charset (operand 0, also the default) has no charset table;
  glyph names were not found in it, so each glyph was drawn as
  `.notdef` on pages reported as exact renders. Names now resolve
  through the predefined charset. The **Expert and ExpertSubset
  charsets are refused** (`Unsupported`) instead of being drawn as
  `.notdef`.
- **A simple font with `/FirstChar` or `/LastChar` outside 0–255
  panicked** (index out of bounds while reading `/Widths`, since 0.1;
  found by fuzzing): a malformed font dictionary crashed the caller
  instead of being handled. Widths for codes a simple font cannot show
  are now skipped and the count saturates; documents that loaded before
  load the same.
- **Every text extraction leaked a small allocation** (a 1 × 1
  placeholder pixmap, ~36 bytes per call, since extraction shared the
  renderer — 0.3.1 included). Freed with the call now.

### Known limitations
- DeviceCMYK is converted with the §10.3.5 formula, without colour
  management: CMYK pages differ from Poppler / Acrobat by ΔE00 ≈ 5–25
  on saturated colours (`docs/limitations.md`).
- Text without `/ToUnicode`: names without glyph-list meaning (`g12`),
  symbol-only `cmap`s, ambiguous glyphs and CID-keyed fonts outside the
  bundled Adobe-Japan1 collection stay unresolved — on purpose; GB1,
  CNS1 and Korea1 have no bundled UCS2 mapping.
- Annotation text: `/RC` is not interpreted; a field's value is read
  per page (a field on several pages reports it on each); appearance
  text requires the annotation's appearance to be interpretable.
- NoZoom has no effect (a render has no separate viewer zoom).
- The compat runner's colour comparison (CIEDE2000) is report-only and
  not part of the library.
- Thin strokes are drawn at their true coverage; Poppler and Acrobat
  widen them to a device pixel, so hairline drawings look lighter.
- Overlapping tiling patterns are executed cell by cell, bounded by
  `max_pattern_tiles` (one corpus document now refused; raise the
  limit to render it).
- Encrypted documents are read only; writers refuse them.

## [0.3.1] - 2026-10-31

Patch release (`cargo semver-checks` against 0.3.0: no semver update
required). Release notes: `docs/releases/v0.3.1.md`.

### Fixed
- **Type 1 fonts with a `/FontMatrix` other than `[0.001 0 0 0.001 0 0]`
  were drawn at the wrong scale and reported as exact renders** (since
  0.1). eexec (`/FontFile`) programs: the matrix was looked up in the
  encrypted Private dictionary, where it does not belong, instead of the
  cleartext font dictionary; CFF (`/FontFile3 /Type1C`) programs: the
  matrix was not read at all (1000 units/em assumed). A 2048-unit font
  came out about twice too large, glyphs overlapping. Glyph outlines now
  go through the program's full `FontMatrix` (scale, shear, non-uniform
  scale), for CID-keyed CFF including the Font DICT matrix `FDSelect`
  assigns (combined with the Top DICT matrix as FreeType does).
  Advances still come from `/Widths`. Text-extraction glyph bounds and
  the redaction diagnosis use the same matrix. A `FontMatrix` that is
  present but not six finite numbers forming an invertible matrix is
  `Error::Structure`; an absent one is still the conventional 0.001.

## [0.3.0] - 2026-10-31

Reading of encrypted documents (Standard security handler). No public
item was removed or changed in signature (`cargo semver-checks`
against 0.2.2: no semver update required); the minor version is for
the observable behaviour changes below. Upgrade notes:
`docs/migration-0.3.md`; user guide: `docs/encryption.md`; release
notes: `docs/releases/v0.3.0.md`.

### Added
- **Encrypted documents** (Standard security handler, ISO 32000-2
  §7.6): revisions 2–6 — RC4 40–128-bit, AES-128 (`/AESV2`), AES-256
  (`/AESV3`, R5 and R6) — with crypt filters, `/Identity`, the `/Crypt`
  stream filter, `/EncryptMetadata false` and unencrypted signature
  `/Contents`. Decryption only; ciphers and hashes from RustCrypto.
- `Document::open(&[u8], &OpenOptions)` with `OpenOptions`
  (`with_limits`, `with_password` — tried as user, then owner password —
  `with_recovery`); `Document::encryption() -> Option<EncryptionInfo>`
  with `CryptMethod`, `Authentication` and the advisory permission bits.
  Passwords are held in zeroed buffers and never appear in `Debug`,
  errors or warnings.
- Passwords as text: revision 5/6 passwords are normalised with
  SASLprep (RFC 4013, `stringprep` crate) and truncated to 127 bytes as
  Algorithm 2.A requires; a non-ASCII UTF-8 password for revisions 2–4
  is also tried in PDFDocEncoding. Every candidate is derived from the
  caller's password.
- `RecoveryRule::PaddedShortEncryptionKey`: a revision-4 key shorter
  than 128 bits whose data decrypts only when the key is zero-padded to
  16 bytes (Acrobat's undocumented reading) is read in recovery mode and
  recorded; strict mode refuses such a file (`Error::Unsupported`)
  instead of returning undecryptable data. Decided from the file's own
  data, so a file written as ISO 32000 specifies reads identically in
  both modes.
- `Warning::OverlongEncryptionEntry`: an `/O` `/U` `/OE` `/UE` `/Perms`
  string longer than its revision specifies (the leading bytes are
  used, as by every reader).

- CLI: `--password-file <path>` (`-`: standard input) on every
  subcommand; the document summary prints an `encryption:` line. No
  `--password <text>` option — arguments are visible to other users.
- `examples/open_encrypted.rs`; `docs/encryption.md` (user guide) and
  `docs/migration-0.3.md`, both compiled as doctests.

### Fixed
- Text extraction from a non-embedded Standard 14 font without
  `/Encoding` (drawn with a bundled substitute) now resolves codes
  through the font's built-in encoding (Table 114: StandardEncoding,
  or Symbol's / ZapfDingbats'), the same table rendering uses; they
  were reported `ResolveKind::Unresolved` before (since 0.1).

### Changed (observable behaviour)
- An encrypted document that opens with the empty user password is now
  read by `Document::from_bytes` instead of being refused with
  `Error::Encrypted`; check `doc.encryption()` to tell. `Error::Encrypted`
  now means "the password does not open it". A malformed `/Encrypt`
  dictionary is `Error::Structure`; an unknown handler, revision or crypt
  filter method is `Error::Unsupported`.
- The writers (`rewrite`, `Edit::rewrite`, `Edit::save_incremental`)
  refuse an encrypted document with `Error::Unsupported` (they would
  drop or break the encryption).
- A damaged encrypted file whose cross-reference table would have to be
  rebuilt is refused with `Error::Unsupported` (the scan would read
  ciphertext as plaintext); previously `Error::Encrypted`. The file
  counts as encrypted when *any* object the scan finds says so — an
  `/Encrypt` entry or an encryption dictionary, also inside an object
  stream — not only a surviving trailer: 0.2.1 rebuilt such a file
  with a lost trailer as an unencrypted document of ciphertext.
- A malformed `/Encrypt` dictionary never falls back to a default: a
  `/StmF` `/StrF` `/EFF` or `/Crypt` `/Name` that is present but not a
  name, an undefined crypt filter, RC4 crypt filters that disagree on
  the key length (or a short one beside `/AESV2`), a `/Length` that is
  not an integer, and an R6 dictionary without `/Perms` are
  `Error::Structure` — also with a wrong password, since no password
  could open them.

## [0.2.2] - 2026-10-31

Patch release (`cargo semver-checks` against 0.2.1: no semver update
required). Release notes: `docs/releases/v0.2.2.md`.

### Fixed
- **Panic on an empty stream without a usable `/Length`** (found by
  fuzzing; present since 0.1.0). With no direct or resolvable
  `/Length`, the parser scans for `endstream` and backs off the EOL
  before it; in `stream⏎endstream` that EOL ends the `stream` line, so
  the data end fell one byte before its start and slicing panicked —
  reachable from any input, in strict and recovery mode. The back-off
  now never passes the start of the data; such a stream is empty.

## [0.2.1] - 2026-10-30

Compatible release (`cargo semver-checks` against 0.2.0: no semver
update required). Several inputs refused by 0.2.0 now succeed; the
list is in `docs/releases/v0.2.1.md` § Behaviour changes.

### Added
- **§7.3.10 undefined references.** An indirect reference to an object
  the file does not define (no cross-reference entry for that number
  and generation, or a free entry) resolves to null in strict mode, as
  the standard requires, and is recorded once as
  `Warning::UndefinedReference`. The writers and the audit still see
  `Error::MissingReference` (`Document::resolve_defined`, crate-private)
  so a rewrite never turns a dangling reference into `null` silently.
- **Open content-stream blocks.** A stream ending inside `q`, `BT`,
  `BMC`/`BDC` or `BX` is closed at its end and recorded as
  `Warning::UnterminatedContentBlock` (nothing after the end could
  depend on the closing operator). Stray closing operators stay errors.
- **Recovery rules.** `Document::from_bytes_recovering` now also
  applies, and records as `Warning::RecoveryApplied { rule:
  RecoveryRule, .. }`, the reinterpretations every major reader makes
  and ISO 32000-1 does not sanction: US Letter for a page without
  `/MediaBox`, a stray `Q` ignored, an unknown operator dropped, a
  graphics-state or colour operator inside a path object applied, an
  invalid `/Annots` entry or appearance state skipped. Strict mode
  refuses every one of them unchanged. `Document::recovery_mode()`
  reports the mode; `recovery()` still reports only a rebuilt table.
- **Knockout transparency groups** (`/K true`, §11.4.8): each object is
  composited against the group's initial backdrop and replaces earlier
  objects within its shape; isolated and non-isolated, with the group's
  alpha, blend mode and soft mask. New bound
  `Limits::max_knockout_objects` (default 4 096).
- **Symbol and ZapfDingbats fallback.** Non-embedded Symbol /
  ZapfDingbats fonts draw with a bundled 414-glyph DejaVu Sans subset
  (`fonts/symbol-fallback/`, Bitstream Vera licence) through their
  built-in encodings (Annex D.5/D.6) and the Adobe AFM widths when the
  PDF has no `/Widths`; reported as `SubstKind::SymbolFallback`.
- `Warning::UnknownRenderingIntent` (an `/RI` or `ri` name outside
  §8.6.5.8, treated as RelativeColorimetric) and
  `Warning::IgnoredFilterFragment` (an ASCII85 final group of one
  character).
- Compatibility runner: strict / recovered / approximate render
  outcomes counted independently (a recovered render is never a strict
  one), a recovery-mode render attempt after a strict render error,
  warning and recovery-note totals.

- **Oversized images drawn small.** A JPEG whose `/Width` or `/Height`
  exceeds `max_image_dimension` (or the sample limits) while the size it
  is drawn at does not is decoded with a reduced inverse DCT (1/2, 1/4
  or 1/8: the coarsest that keeps one sample per device pixel on both
  axes, else the finest that fits the limits) and reported on the new
  `RenderedPage::image_approximations()`, which says whether the decode
  is below the drawn resolution.
  An oversized soft mask without an image filter is sampled directly
  at its compositing grid (exactly the samples a full decode would
  give). The limits are unchanged; anything else still fails with
  `LimitExceeded`.

### Fixed
- Knockout groups: opacity set inside a nested form (`ca`/`CA`, an
  ExtGState soft mask, an image's `/SMask`) reduced the object's shape
  and so under-knocked earlier objects; opacity is now kept out of the
  shape pass at any depth, and `/AIS` (previously ignored) decides
  whether those values are shape (§11.6.4.4). `/AIS` must be a boolean.
- DCT images: the JPEG frame size is checked against the image
  dictionary *before* decoding, and a progressive frame's coefficient
  memory (held at full resolution whatever the output scale) is bounded
  by `max_image_bytes` up front. Previously a frame header larger than
  the dictionary, or a large progressive frame, could allocate beyond
  `max_image_bytes` before the post-decode size check.
- A colour-keyed (`/Mask` array) JPEG is never decoded at reduced size:
  the key matches exact sample values.

### Changed
- An image's `/SMask` finer than the image is composited at the mask's
  resolution (capped at the drawn size and the image limits), with the
  image's samples repeated onto that grid — §11.6.5.3 maps the two
  independently. Previously the mask was resampled down to the image's
  grid.
- A `/SMask`, `/Contents` element, appearance state or `/AP /N` that
  is null (including through an undefined reference) is treated as
  absent rather than as a type error.

## [0.2.0] - 2026-10-24

The API-stability release: the breaking changes scheduled in
`docs/api-stability.md`, made once so that later releases can add
without breaking. Behaviour on PDF input is unchanged (the 511-file
corpus renders, extracts and rewrites identically). Every change is
mechanical; `docs/migration-0.2.md` has the one-line replacement for
each.

### Breaking
- `#[non_exhaustive]` on `Error`, `ChangeKind`, `ResolveKind`,
  `SubstKind`, `DestSource`, `TargetKind`, and on the option and
  result structs `Limits`, `RenderOptions`, `RenderedPage`,
  `ExtractedText`, `CharInfo`, `SignatureInfo`, `RecoveryReport`,
  `FontSubstitution`, `MissingReference`. Exhaustive matches need a
  wildcard arm; struct literals of `Limits` / `RenderOptions` become
  `Limits::default().with_<field>(v)` / `RenderOptions::default()
  .with_dpi(d).with_limits(l)` (fields stay `pub` for reading and
  assignment).
- `Error::kind()` returns the new `ErrorKind` enum instead of
  `&'static str`; `ErrorKind::as_str()` yields the 0.1 strings
  unchanged, so CLI output is identical.
- `extract_text(&Document, &Page, &TextOptions)`: the third argument
  is the new `TextOptions` (`with_limits`, `with_hidden_content`,
  `with_region`). `extract_text_all` is removed (=
  `with_hidden_content(true)`).
- `RenderedPage` fields are private: `width()`, `height()`, `dpi()`,
  `page_size_pts()`, `font_substitutions()`, `color_approximations()`;
  the pixel buffer through the backend-neutral `pixels()`, `stride()`,
  `pixel_format()`, `into_rgba8()`, `to_png()`; `pixmap()` /
  `into_pixmap()`, the `Pixmap` re-export and `pixmap_to_png` only
  with the new default feature `tiny-skia-interop`.
- A signature's refusal is `Error::SignaturePolicy { rule:
  SignatureRule, detail }` (`ByteRangeNotIntact`, `DocMdpNoChanges`,
  `DocMdpFormFillOnly`, `DocMdpFormFillAndAnnotations`,
  `FieldMdpNotEvaluated`, `RewriteOfSignedDocument`) instead of
  `Error::Unsupported { feature: "signed document" | "edit of a
  signed document" }`.
- An invalid `dpi` is `Error::InvalidArgument { argument: "dpi" }`
  instead of `Error::Structure`.

### Added
- `ErrorKind` (`as_str`, `is_malformed_input`), `SignatureRule`,
  `Error::InvalidArgument`, `MissingReference` re-exported.
- `Limits::new`, `Limits::validate` (rejects a zero *structural*
  bound; feature bounds may still be 0 to forbid the feature), one
  `with_<field>` per bound; `RenderOptions::new/with_dpi/with_limits/
  validate`; `TextOptions`; `PixelFormat`.
- Every entry point that takes limits or options validates them first.

### Changed
- Documentation: `docs/migration-0.2.md`, `docs/api-stability.md`
  rewritten for the 0.2 contract, README and examples on the new API.

## [0.1.1] - 2026-10-24

Additive release: no public item was removed or changed in signature
(`cargo semver-checks` against 0.1.0: no semver update required).

### Added
- `Warning` (`#[non_exhaustive]`) and the per-document warning
  channel: `Document::take_warnings`, `warnings`, `warnings_dropped`,
  `warning::MAX_WARNINGS`. A non-conforming input the engine can
  still process *exactly* is accepted and recorded instead of refused.
  Two variants: `UnterminatedFlateStream` (a `/FlateDecode` stream
  ending after a sync flush without the final block and Adler-32;
  data ending inside a block is still refused) and
  `MalformedToUnicodeEntry` (a `bfchar`/`bfrange` entry that cannot
  be read is skipped; its codes stay unmapped).
- `kasane_pdf::Pixmap` re-exports the `tiny-skia` type of
  `RenderedPage::pixmap`.
- The CLI `render` and `text` subcommands print each warning as
  `warning: …` on stderr.
- Examples `rewrite`, `recovery` and `cjk_fallback` (the last behind
  `--features cjk-fallback`); `tests/public_api.rs` exercises the
  public surface the README relies on; the README code blocks are
  compiled as doctests.
- `docs/api-stability.md` (SemVer classification of the 0.1 API),
  `docs/decisions/ttf-parser.md`, a RustSec audit job in CI.

### Changed
- `/ToUnicode` hex strings may contain white space between digits
  (§7.3.4.3); previously such a CMap failed with
  `Error::Structure("invalid hex in ToUnicode")`.
- Flate decoding failures are now distinguished: `"incomplete deflate
  stream"` (truncated inside a block) versus `"corrupt deflate
  stream"` (invalid data); both remain `Error::Parse`.
- Dependencies: `crc32fast` 1.5.3; the compatibility runner uses
  `sha2` 0.11.

### Dependencies
- `ttf-parser` 0.25.1 is kept despite RUSTSEC-2026-0192 (an
  *unmaintained* notice, not a vulnerability); the rationale and the
  migration conditions are in `docs/decisions/ttf-parser.md`, and
  `.cargo/audit.toml` ignores only that informational id.

## [0.1.0] - 2026-10-24

Initial release. The API is not yet stable (0.x): breaking changes
are possible between minor versions and are recorded here.

### Added
- Strict parser for the PDF object layer, classic and stream
  cross-reference sections, object streams, incremental updates and
  hybrid files; an explicit recovery parser (`from_bytes_recovering`)
  that reports every assumption it makes.
- Page renderer (`render_page`): paths, clipping, every colour-space
  family of ISO 32000-1 §8.6, images (Flate, LZW, ASCII, RunLength,
  DCT, JBIG2, CCITT, JPX), image masks and soft masks, transparency
  groups and blend modes, ExtGState soft masks, shadings of every
  type, tiling and shading patterns, inline images, text in TrueType,
  Type 1, CFF, OpenType, Type 0 (CID) and Type 3 fonts with rendering
  modes 0–7, optional content, annotation appearances and synthesised
  form-field / markup appearances, `/UserUnit`.
- Text extraction (`extract_text`): positioned characters with
  Unicode through `/ToUnicode`, encodings, `/ActualText`.
- Full rewrite (`rewrite`) and an `Edit` session with `/Square`
  annotations, annotation modification and removal, form-field
  values, `/Info` updates; **incremental save** that preserves the
  original bytes; signature detection and a safe-by-default policy
  for edits of signed documents (no cryptographic verification).
- Experimental content editors (`remove_text`, `remove_image_region`,
  `remove_region`, `remove_regions`, `remove_document_metadata`), the
  read-only redaction diagnosis and residual-information audit.
- Bundled Liberation fonts as substitutes for non-embedded Standard
  14-style fonts; optional `cjk-fallback` feature for non-embedded
  Adobe-Japan1 CID fonts.
- Compatibility runner (`compat/runner`) with Poppler/qpdf
  cross-checks, all-page round-trip verification and CI workflows.

### Fixed
- JPEG colour-transform tests no longer depend on the decoder's SIMD
  back-end: expectations are derived in-process (JFIF decode of the
  same coefficients, or the T.871 conversion of the decoder's own raw
  samples) instead of libjpeg-turbo sample values, which differ by
  the IDCT accuracy allowance between x86-64 and arm64.
- Nightly workflow calls `fetch-corpus.py download --dir` and passes
  the store location and credentials under the names the tool and
  boto3 read; actions pinned to commit SHAs; a consistency check runs
  on every pull request.
- CJK fallback assets are fetched from pinned commits and verified
  against `scripts/cjk-assets.sha256`.
- Test-fixture font subsets renamed internally so OFL Reserved Font
  Names are not used; provenance recorded.

### Not included
- Document creation from scratch (no page / content-stream builder),
  encryption, cryptographic signature verification, knockout
  transparency groups, non-embedded CJK fonts other than Adobe-Japan1
  (with `cjk-fallback`), page-level editing — see
  `docs/limitations.md`.

### Licence
- Apache License 2.0; bundled fonts under the SIL Open Font License
  1.1 and Adobe CMap resources under BSD-3-Clause (`NOTICE`,
  `docs/third-party.md`).

[Unreleased]: https://github.com/akam1o/kasane-pdf/compare/v0.15.0...HEAD
[0.15.0]: https://github.com/akam1o/kasane-pdf/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/akam1o/kasane-pdf/compare/v0.13.2...v0.14.0
[0.13.2]: https://github.com/akam1o/kasane-pdf/compare/v0.13.1...v0.13.2
[0.13.1]: https://github.com/akam1o/kasane-pdf/compare/v0.13.0...v0.13.1
[0.13.0]: https://github.com/akam1o/kasane-pdf/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.12.0
[0.11.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.11.0
[0.10.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.10.0
[0.8.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.8.0
[0.7.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.7.0
[0.6.2]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.6.2
[0.6.1]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.6.1
[0.6.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.6.0
[0.5.2]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.5.2
[0.5.1]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.5.1
[0.5.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.5.0
[0.4.1]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.4.1
[0.4.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.4.0
[0.3.1]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.3.1
[0.3.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.3.0
[0.2.2]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.2.2
[0.2.1]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.2.1
[0.2.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.2.0
[0.1.1]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.1.1
[0.1.0]: https://github.com/akam1o/kasane-pdf/releases/tag/v0.1.0
