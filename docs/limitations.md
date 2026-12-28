# Limitations

What kasane-pdf does **not** do today, collected from the feature
files under [`features/`](features/) (each refusal there is a typed
error — nothing in this list is a silent skip). Items marked *planned*
are on the [roadmap](architecture.md#roadmap).

## Documents

- **Encryption**: the Standard security handler is read (R2–R6, RC4,
  AES-128, AES-256, crypt filters) with the empty user password or a
  password given through `Document::open` (SASLprep for R5/R6,
  PDFDocEncoding for R2–R4). Not implemented: public-key and
  third-party handlers, changing or removing the encryption (the
  writers keep it as it is; `redact` refuses encrypted documents),
  rebuilding the cross-reference table of a
  damaged encrypted file. The undocumented Acrobat padding of R4 keys
  shorter than 128 bits is a recovery rule: strict mode refuses a file
  that needs it. See
  [`plans/encryption.md`](plans/encryption.md).
- **Strict parsing**: `Document::from_bytes` follows ISO 32000-1.
  Dangling references, a wrong `startxref`, a damaged cross-reference
  table, objects not closed by `endobj` and similar faults are errors.
  `Document::from_bytes_recovering` rebuilds the cross-reference table
  by scanning and reports every assumption. A reference to an
  *undefined* object (no cross-reference entry, or a free one) is null
  in both modes, as §7.3.10 requires, and recorded as
  `Warning::UndefinedReference`; a reference whose entry points at
  damage is still an error. Recovery mode additionally applies the
  `RecoveryRule`s (US Letter for a page without `/MediaBox`, a stray
  `Q` ignored, an unknown operator dropped, a state or colour operator
  inside a path object applied, an invalid `/Annots` entry skipped),
  each recorded as `Warning::RecoveryApplied`; strict mode refuses
  every one of them.
- **Accepted with warnings** is a narrow third outcome, not a lenient
  mode: only deviations the engine can process *exactly* are
  recorded on the `Document` as a `Warning` instead of refused
  (today: a Flate stream missing its final block after a sync flush,
  a malformed `/ToUnicode` entry). Everything else that is not
  conforming is still an error in strict mode.
- **PDF 2.0**: files are read; features new in 2.0 are not interpreted.
  The rewriter writes a 2.0 document as 2.0 and carries its structures
  (associated files, document parts, page metadata) as objects (0.5); a
  version above 2.0 is refused.
- `Document` holds interior caches (`Cell`/`RefCell`) and is not
  `Sync`; use one instance per thread.

## Rendering

- **Knockout transparency groups** (`/K true`) are rendered per
  §11.4.8 (each object against the group's initial backdrop), with
  opacity kept out of each object's shape — also inside nested forms —
  and `AIS` honoured. Shape is taken from the rasterised coverage of
  one painting operator (anti-aliased edges are fractional shape); a
  nested non-knockout group counts as one object. Bounded by
  `max_knockout_objects`.
- **Shading pattern `/ExtGState`** override — refused.
- **Non-embedded fonts in `redact`**: refused, since readers choose the
  glyphs; with `embed_substitute_fonts` a Latin Standard 14 font or its
  metric-compatible alias is embedded first — Type 1, and from 0.10 a
  non-symbolic simple TrueType font (ArialMT …). A code whose glyph the
  substitute cannot name is written as its blank space glyph (readers
  draw `.notdef` differently). Symbolic TrueType, other names and CID
  fonts stay refused. In an *embedded* program (Type 1, CFF, OpenType,
  TrueType), a code the program resolves to `.notdef` is drawn
  differently by readers (MuPDF falls back to the program's own
  encoding, pdf.js to a glyph named for the same Unicode): `redact`
  (0.10) takes its extent as every glyph the program can draw, so such a
  code goes when any of them could meet a rect, and is refused when one
  of the program's glyphs cannot be read. The bounds are computed once
  per font object. A TrueType glyph whose `hmtx` bearing disagrees with
  its outline is taken at both positions readers draw it at; one whose
  bearing does not resolve (`USE_MY_METRICS` components nested past 32
  levels) or that has data but does not outline is refused.
- **Non-embedded fonts**: Symbol and ZapfDingbats draw with a bundled
  DejaVu Sans subset through their built-in encodings and the Adobe
  AFM widths (`SubstKind::SymbolFallback`) — glyph shapes differ from
  Adobe's and the substitution is always reported; non-embedded CID fonts
  are refused unless the `cjk-fallback` feature is enabled and the
  ordering is Adobe-Japan1 (GB1 / CNS1 / Korea1 are not bundled;
  `/Ordering (Identity)` can never be substituted soundly). Symbolic
  simple fonts with unknown names are refused. Substitutes change
  glyph shapes and are always reported.
- **Type 3 fonts in text clipping modes** (`Tr 4`–`7`) — refused.
- **Images**: `/Matte` on the soft mask of an Indexed image (a colour
  index cannot be un-blended), `/SMaskInData` on a non-JPX image, `/OC` on an image, `/Ref` — refused. An image larger
  than `max_image_dimension` renders only when it is a JPEG drawn small
  enough for a reduced inverse DCT (reported in `image_approximations`)
  or a plain soft mask sampled at its compositing grid; otherwise the
  limit is a `LimitExceeded`.
- **Colour**: no colour management beyond exact matrix/TRC ICC
  profiles; LUT, CMYK and Lab-PCS ICC profiles fall back to the
  `/Alternate` space and are reported in `color_approximations`.
  Non-`/Default` transfer functions are refused; black generation,
  undercolour removal, halftones and smoothness are accepted and
  ignored (no effect on this rasteriser, as in Poppler, MuPDF and
  pdf.js). DeviceCMYK uses the
  §10.3.5 conversion (no colour management: Poppler (16-corner
  interpolation) and Quartz (colour-managed) differ from it by
  ΔE00 ≈ 5–25 on saturated colours, MuPDF (ICC) similarly; the compat
  runner reports such pages, they are not defects). See **DeviceCMYK → RGB** below.
- **DeviceCMYK → RGB (known difference, kept by decision)**: DeviceCMYK
  fills and images are converted alike (`ColorSpace::to_rgb`) by the
  formula of ISO 32000-2 §10.4.2.5 (§10.3.5 in ISO 32000-1),
  `R = 1 − min(1, C + K)` (likewise G, B). Poppler and MuPDF 1.28 (ICC
  on, its default) convert to colours closer to print, so CMYK artwork,
  CMYK JPEG photos in particular, looks more saturated and darker in its
  blacks here than in those readers (the MuPDF 1.27 of an earlier
  baseline run agreed with kasane). Measured on synthetic files
  (2026-12, Poppler 26.10, MuPDF 1.28.6, pdf.js 6.5):
  - cyan 100 %: kasane (0, 255, 255); Poppler and MuPDF (0, 173, 239);
    black 100 %: kasane (0, 0, 0); Poppler (35, 31, 32), MuPDF
    (34, 31, 31);
  - over a 5⁴ grid of CMYK values, kasane differs from Poppler by 43
    levels on average (at most 115) and from MuPDF by 47 (116), the
    same for fills and images; it equals MuPDF without colour
    management (`mutool draw -N`) to within 1 level;
  - Poppler interpolates multilinearly between 16 fixed corner colours;
    MuPDF applies its default CMYK ICC profile (nearly the same
    corners, a non-linear interior); the two differ from each other by
    12 levels on average (at most 64); pdf.js is close to Poppler (11).
  The JPEG decoding itself is not the cause: CMYK JPEGs (Adobe APP14,
  inverted or not, with or without `/Decode`) give the same samples in
  kasane, Poppler, MuPDF and pdf.js. In the corpus this shows on CMYK
  JPEG pages (`en-c-opm-sf2823` pp. 1–2, `en-b-eia-steo-full` p. 28),
  accepted in the baselines (`compat/baselines/README.md`). A change of
  formula is a possible later improvement (roadmap Q3); it would also
  need a new version of the DeviceCMYK group policy, whose reference
  (MuPDF `-N`) and specification assume this formula
  ([`decisions/cmyk-group-reference.md`](decisions/cmyk-group-reference.md)).
- **Group colour spaces**: only a DeviceCMYK `/CS` of the page group or
  of an isolated, non-knockout group is honoured (blending in CMYK); a
  DeviceGray or calibrated `/CS` blends in RGB, as does a DeviceCMYK one
  with a non-separable blend mode, a knockout group, an isolated group
  in another space or a pattern selected outside it (reported in
  `color_approximations`). A soft mask's luminosity, and its `/BC`
  backdrop, are taken in RGB: its group is painted in RGB (an isolated
  DeviceCMYK group inside it, or the mask group itself when isolated
  with a DeviceCMYK `/CS`, blends in CMYK and is converted to RGB at its
  end). A page or group
  blending in CMYK is painted twice (twice the interpretation work and
  one more buffer of its size): both passes get the same buffer
  headroom, and the work budgets (`max_xobject_invocations`,
  `max_text_codes`, `max_pattern_tiles`, dashed-stroke work, decoded
  bytes, reference resolutions) count both passes and any abandoned
  attempt, so such a page can reach a limit the same page without the
  group colour space does not — a limit then fails the render (the
  buffer budget alone sends it to RGB, reported). A group painted in
  RGB after its passes were abandoned starts no passes inside it.
  A work limit reached while scanning a tiling cell's resources for
  blend modes, or reading a group's `/CS`, fails the render (it used to
  be read as an unreadable entry), as does a Type 3 or Type 1 `/Widths`
  entry over the decoded-bytes or reference budget (it read as a zero
  advance). Any read the document's budgets refuse during the passes
  fails the render, even where a reader would carry on with a default. A knockout page group with a DeviceCMYK `/CS` blends in
  RGB (reported).
- **Text**: no hinting, no shaping (ligature substitution, kerning
  from GPOS); glyphs are placed exactly where the content stream
  puts them.
- **Annotation flags**: Hidden, NoView and NoRotate are honoured. NoZoom
  has no effect: a render at a resolution is the page at magnification
  1, and `RenderOptions` carries no viewer zoom separate from `dpi`. An
  `/F` that is not an integer is read as 0 (no flags), as before.
  Poppler additionally treats every `/Text` annotation as NoRotate and
  NoZoom; kasane-pdf follows the annotation's own `/F`.
- **`/AS` through a chain of references**: an annotation's `/AS` given by
  reference is resolved as Poppler, MuPDF and pdf.js resolve it; through
  a chain (a reference to an object that is itself a reference) kasane-pdf
  follows the chain to the name, as MuPDF does, where Poppler and pdf.js
  resolve one level and select no state (measured on synthetic files,
  2026-12). kasane-pdf resolves chains this way everywhere. An `/AS` that
  does not resolve (a reference cycle, a broken object) selects no state,
  as in the three readers.
- **Appearance states without `/AS`**: an `/AP /N` with several states
  and no `/AS` is drawn as nothing only where Poppler, MuPDF and pdf.js
  agree (no `/Off` state; not a widget, or a widget whose field has no
  `/V`). Elsewhere they differ, measured on synthetic files
  (2026-12): a check box or radio button without `/V` whose states
  include `/Off` — Poppler and pdf.js draw `/Off`, MuPDF nothing; any
  other annotation with an `/Off` state (a push button, a non-widget, a
  text field) — Poppler draws `/Off`, the others nothing; a text
  field with a `/V` — Poppler and MuPDF regenerate the text, pdf.js draws
  nothing. kasane-pdf refuses the first two in strict mode; recovery mode
  draws them as two of the readers do (a check box or radio button
  `/Off`, anything else
  nothing; `UnselectedAppearanceState`, R12); for a widget with a name or
  string `/V` it draws the state the value names, else `/Off` (a button's
  value as pdf.js reads it; for a field that is not a button no reader
  draws a state); a
  `/V` of another type (an array, a number) is refused. One live state
  beside null ones (no `/AS`) is drawn, where the three readers draw
  nothing (a known difference, not yet changed).
- **Text annotations without `/AP`** (sticky notes) draw nothing. The
  icon is the viewer's own: Poppler draws one of about 24 pt at the
  rect's upper-left corner, MuPDF one of 16 pt with another look, pdf.js
  none on the page (its icons are in its HTML layer). No reader draws
  the note's `/Contents` on the page. A Text annotation with `/AP` is
  drawn from it, as before.
- **Which limits parse a page**: `render_page` and `extract_text`
  parse the page's own content streams with the `Limits` the document
  was opened with (`max_operations` and the parser bounds), and every
  nested stream (forms, patterns, Type 3 glyphs, appearances) with the
  limits passed to the call. To bound the page's own parse tighter,
  open the document with those limits. (Unchanged since 0.1.)
- **Thin strokes** are drawn at their true coverage (anti-aliased);
  Poppler and Acrobat widen strokes thinner than a device pixel to one
  pixel, so hairline and 0.1-pt drawings look lighter here. Only
  `0 w` gets the one-pixel width (§8.4.3.2).
- Mesh shadings interpolate colours in sRGB after conversion, not in
  the source space; function-based shadings are sampled on a 128×128
  grid. Both are recorded as approximations in the feature file.
- **Resource use** (robustness work planned for 0.6): a very large
  1-bit soft mask is expanded at full resolution for each use (one
  60 KB corpus page reaches 1.3 GB); 32-bit targets build (wasm32) but
  their arithmetic is not audited nor tested in CI.
- **Nesting depth.** Form XObjects, transparency groups, soft-mask
  groups, annotation appearances and Type 3 glyph procedures nest at
  most `max_xobject_depth` levels (default 48 since 0.5.1, 32 before);
  deeper is `LimitExceeded`. The interpreter recurses on the native
  stack: the default needs ≈ 1.2 MiB in a debug build and ≈ 0.25 MiB in
  release on the costliest path (soft masks), so it fits a 2 MiB thread.
  A caller raising the limit needs ≈ 25 KiB (debug) / 5 KiB (release)
  more stack per level. Tiling patterns nest at most 8 levels (fixed).
- **Tiling patterns**: a fill with at most 64 tiles executes the cell
  once per tile, each clipped to its `/BBox` with anti-aliased edges,
  so content reaching a tile's edge shows faint seams there (as in
  MuPDF). Denser fills use the periodic texture (0.13.0):
  inside it stroke adjustment (`/SA`) is not applied, and a line or
  glyph outline stroked with width 0 is one device pixel wide with bevel
  joins — on a diagonal a little more ink than the page's anti-aliased
  hairline, which covers about 0.7 of a pixel there; under a rotated or
  skewed pattern matrix each device pixel is averaged in 2 × 2 parts
  over their bounding boxes (the mean coverage is kept; edge pixels can
  differ by some levels from the exact footprint). Overlapping cells
  under a blend mode other than Normal are painted tile by tile, as are
  fills of 64 tiles or fewer. `/TilingType` 1 (constant spacing) is not
  honoured: ISO 32000 asks for its cells to be a whole number of device
  pixels apart, distorting the cell slightly; kasane places every
  pattern's cells at their exact spacing, as for `/TilingType` 2 (as
  MuPDF does). Poppler draws such a pattern whose `/BBox` equals its step
  from a tile of whole pixels, so its cells can drift from ours by a
  fraction of a pixel per step. (Whole-pixel spacing was tried and moved
  the cells by up to several pixels from MuPDF and from their exact
  position across a fill; not adopted.) A cell whose texture
  would exceed 2^21 pixels (a cell over about 1,400 device pixels
  across, with more than 64 tiles) is executed tile by tile, against
  `max_pattern_tiles`.
- **Clip and soft masks** (since 0.5.1): each is one byte per page
  pixel. Saved states share them and a clip that cuts nothing keeps the
  current one, so only distinct nested clips add masks; those alive at
  once may take at most `max_render_buffer_bytes` (on their own, beside
  the page and its layers), beyond which the page is `LimitExceeded`.
  Example: a 600 pt page at 600 dpi has 25 MB masks, so about ten
  distinct clips nested inside one another; at 96 dpi, about 400.
- **Extreme geometry** (since 0.5.1): a stroke wider than 2^24 device
  pixels is drawn at a narrower width that still covers the whole page
  from every point when it is made of straight segments with round
  joins or miters within their limit (curves and bevels would change
  shape), and refused (`Unsupported`, "stroke width") otherwise; a path
  reaching beyond ±2^24 device pixels is skipped when it lies entirely
  off the page (a clip there leaves nothing visible) and refused
  (`Unsupported`, "geometry extent") otherwise. Earlier releases
  panicked inside the rasteriser on both.
- **Dashed strokes** (since 0.5.1): a dashed stroke whose rasterisation
  work is estimated too high — many dash segments crossing the same
  pixel rows (Σ over rows of edges² above 10¹³ for one stroke, or
  10¹⁴ for a page's dashed strokes together), or more than 4 × 10⁶
  outline edges — is refused (`Unsupported`, "dashed stroke") rather
  than drawn for minutes. Since D1 (v0.11) the outline edges are bounded
  for one render as a whole as well — the page and its forms, patterns,
  soft masks, glyphs and annotation appearances together, 4 × 10⁶;
  strict and recovery mode alike. Every dashed path is charged its own
  pieces before it is dashed (so one that dashes to nothing still
  costs) — a curve at least the pieces the dasher measures it in, which
  grow with the resolution scale, up to 2²⁰ where the tolerance is below
  the coordinates' rounding — and its dashes their outline edges; a
  stroke wide enough to cover the page, which draws one dash, is charged
  for every dash it built. After each contour is dashed, the dashes
  built so far (4 units each) may not exceed what is left: a cap, not a
  further charge (one contour builds at most the dasher's million). A path
  is dashed one contour at a time (the same dashes: the pattern restarts
  at every contour), so the dasher's limit — it gives up on a million
  dashes and the rasteriser would draw nothing — is not met silently: a
  contour it returns nothing for is drawn as nothing only when it is
  shorter than one dash period (its length bounded by its control
  polygon), the array has at most 1 000 pairs, and no piece of positive
  length has a control polygon under 10⁻¹⁵ per piece it may be measured
  in (a conservative threshold, far above where the dasher's `f32`
  length underflows); otherwise the stroke is
  refused. So a curve in a gap whose control polygon is longer than the
  period, or a minute contour in a gap, is refused although it would
  draw nothing. The 1 000-pair margin is not a proof: it holds while the
  dasher's `f32` length of a contour stays under a thousand times the
  contour's own (no case found). A curve whose ends coincide and that
  the dasher does not split (a loop flat enough at the scale) measures
  as nothing and draws nothing, dashed, as in earlier releases. The
  busiest corpus page uses 74 916 outline edges. A page of 90 000
  round-capped dots at 600 dpi is 5 × 10¹² (drawn, 0.4 s, as in 0.5.0).
  The bound is on estimated work, not time: strokes inside it have been
  measured at up to a few seconds, and rendering time in general is not
  bounded ([`security.md`](security.md)).
- A stroke in a **pattern** colour is drawn without its dash pattern
  (since 0.1; the outline is filled with the pattern undashed).

## Text extraction

- Positioned characters only: no layout analysis, reading order,
  word or line grouping, or search.
- A code the font cannot map to Unicode is reported as `None`, never
  guessed — including codes whose `/ToUnicode` entry was malformed
  and skipped (recorded as `Warning::MalformedToUnicodeEntry`): the
  entry's own code when its source could be read, every code the CMap
  does not map when it could not. Poppler and MuPDF fall back to the
  font's glyph names for those codes instead. A code the CMap defines
  twice takes its later definition. Text
  drawn through optional content that is OFF is excluded;
  `/ActualText` replaces the drawn codes.
- Without `/ToUnicode`, or for a code it does not define
  (`ResolveKind` tells which source answered; for a composite font
  readers show nothing for such a code):
  glyph names through the Adobe Glyph List, the embedded program's
  Unicode `cmap` read backwards, and Adobe-Japan1 CIDs (with
  `cjk-fallback`). Unresolved on purpose: names without glyph-list
  meaning (`g12`, `glyph7`), symbol-only (3,0) `cmap`s, glyphs reached
  from several unrelated code points, private-use mappings, CID-keyed
  CFF fonts of the Identity ordering, the GB1 / CNS1 / Korea1
  collections (no bundled UCS2 mapping), `cmap`s covering more than
  131 072 code points, and Japan1 codes where the embedded program
  disagrees with the collection. A glyph name is trusted as the font
  declares it (a font that names a glyph `A` but draws something else
  is reported as `A`). For simple fonts other than Type 3 the older
  name table is still consulted first, unchanged, so its readings stay
  as before: ZapfDingbats names such as `a12` read as dingbats and
  `uniXXXX` names are read as written, private-use values included.
- The codes WinAnsiEncoding leaves unused above the control codes
  (0x7F, 0x81, 0x8D, 0x8F, 0x90, 0x9D) read as the bullet, U+2022
  (Annex D.2, note 3; since v0.11), and draw the font's `bullet`. An
  embedded program without a `bullet` glyph draws `.notdef` for them;
  a CFF program falls back to the glyph its built-in encoding gives the
  code, as for any name it lacks (unchanged), while a Type 1 program no
  longer uses its built-in encoding for these six codes once the PDF's
  WinAnsiEncoding names them. Either way the text reads as the bullet,
  as for any name a subset lacks.
- Annotation text (`TextOptions::with_annotations`, `text
  --annotations`; [`annotation-text.md`](annotation-text.md)): `/RC` is
  reported as stored (XHTML, not interpreted), so a note with `/RC` and
  no `/Contents` is empty; a field's value is read per page
  (a field with widgets on several pages reports it once per page);
  buttons and signatures have no text value; appearance text exists
  only when the annotation has an appearance the renderer draws.

## Writing and editing

- **Rewrite** produces one flat revision: superseded objects, earlier
  trailers and the incremental-update history are not carried; a
  signed document is refused (an XFA packet holding an XML signature
  included); XFA forms are carried verbatim (0.5); RichMedia and
  document-level actions and scripts are refused rather than carried
  (`rewrite_with` with `ExecutableContentPolicy::Carry` carries the
  scripts; `/RichMedia` stays refused under every policy). Every other
  action is carried, and `rewrite_with` reports it. A catalog `/URI`
  base dictionary is carried and not reported (it is not an action).
  Optional content
  (`/OCProperties`) is carried when well formed and refused otherwise
  (missing `/OCGs` or `/D`, a group that is not an OCG dictionary, a
  wrong type, a cyclic or over-deep `/Order`); unknown keys are kept. A
  rewrite carrying it declares at least PDF 1.5 in the header (the
  effective version is the larger of header and catalog `/Version`; 2.0
  is written as 2.0, above is refused); an incremental save never
  changes the header.
  Preserved objects are
  carried verbatim — the rewriter is **not a sanitizer**. An input
  object stream or cross-reference stream is never rewritten as such
  (its objects are written afresh) unless an object refers to it: a
  plain rewrite then copies it; a rewrite that edits or removes anything
  (`redact`, `remove_document_metadata`, an `Edit`) refuses, since the
  copy would keep the input's objects as they were.
- **Strings readers disagree on**: a literal string with an unescaped
  carriage return is read as a line feed (§7.3.4.2; Poppler and pdf.js
  keep the CR), and an embedded CMap's codes written as literal strings
  are read like hex codes (Poppler rejects them). Rendering and
  extraction follow that reading; `redact` refuses such documents and
  fonts. In Type 0 CMaps (0.8) notdef mappings are honoured (§9.7.6.3)
  and the latest `cidchar` / `cidrange` definition of a code wins, by
  code length; `redact` refuses text showing a code readers map
  differently (notdef only, unmapped, in no codespace range, or defined
  for another code length).
- **Redaction and the structure tree** (0.8): the tree is kept; the
  elements whose content a redaction touches — and their ancestors —
  lose their text, associated files and attribute strings whole
  (elements are not split, so an element across a rect loses the
  accessibility text of its kept part too). Content outside every
  marked-content sequence relates to no element. Trees that cannot be
  edited exactly (cycles, kids of unknown kinds, a touched element
  written inside another object) are refused.
- **Redaction verification** (0.10): the use invariant compares streams
  by digest — a copy re-encoded with other filters, or the same picture
  stored differently, is not recognised; font programs, a font's code
  data and ICC profiles are not held to it (a font only the removed text
  used may stay in the page's resources with its program; it reveals
  the font's glyph repertoire); dictionaries other than annotations are
  compared only through the structure-tree and string checks.
- **Data of removed annotations** (0.10): what a removed annotation or
  field held stays when something that uses it keeps it — a kept link,
  widget or screen's action (a hidden, zero-area or off-page kept link
  counts), any kept annotation's defined keys, a form field (one without
  widgets too), an outline item, a destination, the catalog's actions
  and settings, a name tree, the structure tree. Its own data counts
  as the value of any entry defined to hold data (a URI string kept as
  another annotation's `/Contents`). Its appearance part (streams,
  resources, fonts, images, colour data) counts as used wherever the
  edited document reaches it, a private key inside a font, image or
  form included; a resource category's entries count whether the
  content uses them or not. Some unusual sharing is refused: a removed
  annotation's own data (an indirect string, a file specification)
  shared with an entry inside a kept annotation's or action's
  sub-dictionary (`/3DU`, a dash array, a launch action's `/Win`) or
  with a scalar setting (`/Lang`, `/LastModified`), or with a settings
  dictionary that has keys no reader uses (viewer preferences, mark
  information, the URI dictionary). A chain of tens of thousands of
  references to one object exceeds `max_reference_depth` and is
  refused. Readers that ignore generation numbers (MuPDF) may read a
  reference to another generation as the object kasane leaves alone.
- **Optional content membership on forms and images** (0.10): an edited
  page drawing a form or image XObject whose `/OC` is a membership
  dictionary (`/OCMD`) is refused: the output's use check counts a
  membership dictionary as off, so the form looks carried without use
  (`docs/redaction-safety-model.md`, section 4.2). 0.8.0 accepted such
  pages.
- **Appearances of kept annotations** (0.10): a shown annotation kept as
  it was keeps its own appearance streams (every state, down and
  rollover), and the same bytes as removed content there are reported;
  what an appearance it does not draw now draws in turn (a nested form,
  an image) is not excused, so such a page may be refused although the
  redaction touches no annotation (the safe direction).
- **Optional content over the output** (0.10): content under a group is
  counted as drawn only when the default viewing configuration turns
  it on, no automatic state (`/AS`) names it and its `/Usage` turns
  nothing off; a configuration with another or an empty `/Intent`, or
  `/BaseState /Unchanged`, counts as off. Some documents all readers
  draw are refused for this (the safe direction).
- **Drawn off the page** (0.10): a removed appearance or edited original
  that another page's content still draws counts as drawn even when it
  lies outside that page's boxes; it is reported in `elsewhere`, and
  `refuse_copies_elsewhere` refuses it.
- **Form fields** (0.10): a widget's field leaves the form only when no
  widget of it is left; a field keeping a widget keeps its value
  (reported in `elsewhere`) if a kept widget is shown and, for a
  button, shows the value's state; otherwise refused. Signature fields,
  JBIG2 images with shared `/JBIG2Globals` or a file header are
  refused.
- **Paths, shadings and patterns crossing a rect** (0.10): filled
  shapes are clipped (pieces of curves that straddle a cut at the
  subdivision limit become their chord); strokes are cut as before
  (dashed curves refused). An `sh` crossing a rect is cut only when it
  is an axial shading in page content, with an axis-aligned CTM and
  `/BBox`, under a rectangular clip (or none), and every value of its
  axis inside the rects is painted outside them; overlapping rects need
  opaque paint. Radial, function-based and mesh shadings, and shadings
  in forms, stay refused. A tiling pattern crossing a rect is cut only
  as the fill of one axis-aligned rectangle in page content whose part
  outside the rects holds a whole period; text, strokes and other
  shapes painted with one stay refused. Cut shadings and patterns keep
  their data whole: the shading dictionary, its function (every sample
  or coefficient), the pattern's cell stream and resources stay in the
  output and are readable with any PDF parser. The cut is accepted only
  when nothing in that data was shown by the rects alone — every
  position of the axis the rects showed, every phase of the period, is
  shown outside them on the page — so what stays is what the page still
  shows, plus what no part of the page ever showed (function values
  beyond the painted positions, a cell's content outside its `/BBox`):
  data the original carried hidden, which `redact` does not search.
- **XFA forms** (0.10): with `remove_javascript`, or when
  `remove_annotations` edits form fields, an XFA form beside its
  AcroForm is removed (`Redaction::xfa_removed`): its packets hold the
  scripts and a copy of the field values. Readers that render XFA
  (Acrobat) then show the AcroForm. A form readers must render from
  XFA alone (`/NeedsRendering true`) is refused, and so is a packet
  something else still refers to (directly or through a chain of
  references), a stream (stored or decoded) or string of the output
  holding exactly a packet's bytes, in any role, and a signed document.
  A packet's content inside larger data (part of another stream, under
  another filter than its own) is not recognised.
- **Annotations drawn away from `/Rect`** (0.10): an annotation with
  NoZoom (a Text annotation's icon included) kept on an edited page is
  refused (its appearance may be drawn elsewhere at another zoom, to no
  bound), except a popup without an appearance stream, which draws
  nothing on the page. A NoRotate annotation is refused so only when it
  is a widget or has no selected appearance stream; otherwise it is
  judged in the placements readers give it on a rotated page (each
  quarter turn about each corner of `/Rect`, and MuPDF's), and kept
  only when clear of the rects in all of them.
- **Uninspected data** (0.8): `redact` reports the data it carries
  without reading it (`Redaction::uninspected`) and refuses it with
  `refuse_uninspected`; that mode is not a proof that no copy of the
  removed content remains (images and fonts are interpreted, not
  searched; no byte search is made).
- **Nesting and size limits in `redact`** (refused, never cut short):
  forms nested more than 16 deep; a form field tree deeper than 64; a
  chain of references longer than `max_reference_depth`; the `Limits`
  of the document
  (operations, codes, images) as for rendering.
- **Complexity limits in `redact`** (0.10, refused): a filled shape
  whose cut against the rects exceeds the cut budget (many word rects
  over one large curved fill, for instance); a shading or tiling fill
  whose area outside the rects splits into too many pieces. The
  pieces grow at most linearly with the rects (measured: 223 rects over
  one shading, 0.01 s).
- **Shared objects in `redact`**: an edited form or image is copied
  for the invocation that draws it inside a rect; other invocations and
  pages keep the original, reported in `elsewhere`. A content stream an
  edited page shares with another page stays as that page's contents
  (reported). A shading or tiling pattern removed with a rect, or
  painted across one without being cut, is refused when reached from
  anywhere else (another page, a form, a pattern, shared resources). A
  cut one is never modified — only the page's content changes — so it
  may be shared; its data stays whole either way.
- **Data in what `redact` keeps**: kept annotations, form fields,
  outlines, resources (fonts, colour spaces, functions, unused resource
  entries), attachments and other kept objects are carried as they
  are: their own text, values and data stay, and `redact` searches only
  the removed text in them (`elsewhere`). A font the removed text
  used stays with its whole program (its glyph repertoire, not where
  the glyphs were drawn).
- **`refuse_copies_elsewhere` and `refuse_uninspected`**:
  `refuse_copies_elsewhere` refuses when removed text (runs of four or
  more characters) is found again in the output — other pages'
  extracted text, objects' strings — when an edited original image or
  form is still drawn, or when a page could not be searched; it does
  not find the information in another form (shorter runs, other
  encodings, text inside images or fonts).
  `refuse_uninspected` refuses when the output carries data `redact`
  does not read (listed in `Redaction::uninspected`); it does not
  search interpreted data (images, fonts). Neither is a proof that no
  copy of the removed content remains.
- **Incremental save** cannot delete bytes (a removed annotation's
  object stays in the file), refuses recovered documents, encrypted
  documents and non-zero-generation references, and only appends the
  edits the `Edit` session offers (metadata, annotations, form-field
  values). `save_incremental` does not read the objects it does not
  change, so an undefined reference there to a number the new revision
  gives out names the new object (§7.5.6); `save_incremental_checked`
  reads them all first
  ([`features/writer-guarantees.md`](features/writer-guarantees.md)).
- **Signatures** are detected, not verified: no digest or certificate
  check, no `/FieldMDP` evaluation (a document with one is refused),
  no `/UR` usage rights, no timestamp or PAdES structures. The engine
  never reports a signature as valid. `UsageRightsPolicy::Remove`
  deletes usage-rights signatures only (the rights they grant are
  withdrawn) and refuses a document with any other signature, a field
  lock, `/DSS` or `/Legal`; it never re-signs. It also costs more: the
  output is reparsed and walked before it is returned, so peak memory
  is about 2.5× and time about 10× the plain rewrite's on large
  documents.
- **Page-level editing** (insert, delete, reorder), link editing and
  other annotation subtypes — *planned*.
- The **experimental `remove_*` editors** are content editors: they
  rewrite selected operators and pixels into new objects and report
  what they changed. They do not prove the data is gone and are not
  a redaction tool; see [`security.md`](security.md).
- Output durability: the CLI writes atomically but does not fsync the
  parent directory.

## Platform

- Pure Rust library and CLI. No C API, no mobile or desktop
  application packaging — *planned, not implemented*.
