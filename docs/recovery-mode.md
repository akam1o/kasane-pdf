# Recovery mode

`Document::from_bytes_recovering` (or `OpenOptions::with_recovery(true)`)
reads files that ISO 32000 forbids. It rebuilds a damaged
cross-reference table and applies the recovery rules
(`RecoveryRule`, recorded as `Warning::RecoveryApplied`) to the
constructs the standard does not allow. Strict mode (`Document::from_bytes`)
applies none of them, and refuses the same files exactly as before any
rule existed.

Drawing a file in recovery mode and redacting it safely are different
claims. Every rule states what redaction does with what it recovered;
the policy as a whole is
[`redaction-safety-model.md`](redaction-safety-model.md) § 2.8, and
`tests/redact_recovery.rs` holds a case for each rule. A rule is added
together with its cases there (R0 in
[`compatibility-roadmap.md`](compatibility-roadmap.md)).

## Rules

| rule | the construct | read as | region redaction |
|---|---|---|---|
| `MediaBoxDefault` | a page without `/MediaBox` on itself or any ancestor | US Letter | refused (the page box is inferred) |
| `IgnoredRestoreWithoutSave` | a `Q` with no saved state | ignored | allowed: every major reader ignores it, and the walker sees the whole page |
| `IgnoredUnknownOperator` | an operator kasane does not know, outside `BX`/`EX` | kept as `Operation::Unknown`, not drawn | refused (what it draws is unknown) |
| `OperatorInsidePathObject` | a state or colour operator between path construction and painting | applied where it stands | refused |
| `IgnoredInvalidAnnotation` | an `/Annots` entry that is not a dictionary, an appearance state that is not a stream | skipped | refused when the annotation meets a rect |
| `DefaultFontSubstituted` | a font resource that is missing or not a dictionary | Helvetica | refused |
| `IgnoredUndefinedProperty` | a `BDC` property name not in `/Properties` | plain marked content | refused |
| `IgnoredInvalidEncodingEntry` | a `/Differences` element that is neither an integer nor a name | skipped | allowed only when the font draws nothing that stays in the output |
| `IgnoredInvalidSoftMask` | an image `/SMask` that is not a stream | no soft mask | refused |
| `PaddedShortEncryptionKey` | a revision-4 key shorter than 128 bits | zero-padded, as Acrobat does | refused (no writer encrypts) |
| `IgnoredWrongOperandCount` (R1, v0.11) | an operator with the wrong number of operands | see below | refused |
| `UnclippedFormWithoutBBox` (R2, v0.11) | a form XObject without `/BBox`, or with `/BBox null` | drawn without the clip | refused |
| `FunctionExtraInputsIgnored` (R3, v0.11) | a type 2 or 3 function whose `/Domain` gives more than one input | the first input used | as strict mode (see below) |
| `ShadingOutputsTruncated` (R3, v0.11) | a shading function with more outputs than the colour space has components | the first outputs used | as strict mode (see below) |
| `ImageSamplesReadAtDictionarySize` (R4, v0.11) | an image whose JBIG2 page or JPEG frame is not the dictionary's size | the samples read as rows of the dictionary's size | refused where the image meets a rect |
| `NestedBeginTextResetsMatrices` (R8) | a `BT` inside a text object | the text and line matrices reset; the text object goes on | refused |
| `TemplateReadAsPage` (R6, in part) | a page tree node without `/Kids` whose `/Type` is `/Template`, linked to the root by `/Parent`, not named by the trailer | a page, with what it inherits; written as `/Type /Page` | refused |
| `FlateChecksumIgnored` (R9) | a Flate stream read through the document or as image data whose deflate data is complete but whose Adler-32 checksum is wrong, missing or partial | decoded as written | allowed when the redaction rewrites every such stream (a page's content, a form it edits); refused when the output would copy one unchanged |
| `IgnoredShowWithoutFont` (R10) | a `Tj` or `TJ` in a text object before any `Tf` | shows nothing, moves nothing | refused |
| `IgnoredInvalidAcroForm` (R11) | a catalog `/AcroForm` that is not a dictionary, or refers to null or an undefined object | read as absent | refused |
| `UnselectedAppearanceState` (R12) | an annotation whose `/AP /N` has two or more states, one `/Off`, no `/AS` naming a state and (a widget) no field `/V` | a check box or radio button: `/Off` (nothing under `/NeedAppearances`); anything else: nothing — the reading two of the three readers share | refused |
| `ToUnicodeCodespaceAssumed` (R13) | a `/ToUnicode` CMap without `begincodespacerange` | read with the font's code width (one byte for a simple font, two for a composite font with two-byte codes) | refused where text in the font is shown |

## R1 — operators with the wrong number of operands

**The construct.** An operator with a fixed number of operands, given
too few or too many (`0 0 10 re`, `9 1 0 0 1 0 0 cm`, `BT 12 Tf`).
Strict mode refuses the content stream: `Error::Parse("operator 're'
expects 4 operand(s), found 3")`.

**Readers disagree.** Measured on synthetic pages with Poppler 26.10
and MuPDF 1.28:
- **Too many operands.** Poppler uses the last operands and MuPDF the
  first: `7 60 100 Td` places the text at x 60 in Poppler and x 7 in
  MuPDF.
- **Too few operands.** Poppler skips the operator, and its text
  output for the page is empty. MuPDF draws with zeros for the missing
  operands: `2 0 0 2 0 cm` collapses what follows.

No reading is shared, so none is adopted.

**Recovery mode.** The operator is kept, uninterpreted, as
`Operation::Unknown { operator, operands }`, with every operand it was
given; nothing is completed or truncated. The renderer and the text
extractor skip it, and `IgnoredWrongOperandCount` records the operator,
the expected and found counts, and the byte offset. What depends on it
is not invented either:
- an `l` after a dropped `m` has no current point;
- a `Tj` after a dropped `Tf` has no font (R10 then shows nothing for
  it, as for any `Tj` without a font).

A page with such an `l` still fails to render with that error. It is not drawn
under a guessed state.

**Not recovered** (an error in both modes):
- **Block operators.** `q Q BT ET BMC BDC EMC BX EX` with any operand:
  dropping one would change the nesting of everything that follows.
- **Variable-arity colour operators.** `SC SCN sc scn`, whose arity
  depends on the colour space.
- **The right number of operands of the wrong type**, e.g. `(a) 2 m`.
- **Operands left over** before an inline image (`BI`) or at the end of
  the stream.

**Inside `BX … EX`** the same rule applies in recovery mode. Strict mode
still counts the operands of a known operator there.

**Region redaction** refuses every page with such an operator
(*region removal on a page with uncertain content*). This holds even far
from the rects: what an uninterpreted operator would have drawn or set
cannot be bounded. Some pages are refused earlier, by the error that
follows a dropped operator.

**Known limits.**
- A page whose content needs the dropped operator to render (a path
  without its `m`, text without its `Tf`) still does not render.
- The drawing of a page that does render may differ from every other
  reader's, which disagree among themselves.

## R2 — form XObjects without `/BBox`

**The construct.** A form XObject without the required `/BBox`
(ISO 32000-1 Table 93), or with `/BBox null`. Strict mode refuses the
page: `Error::Structure("form XObject has no /BBox")`.

**Readers disagree.** Measured on synthetic pages with Poppler 26.10
and MuPDF 1.28:
- MuPDF draws the form without a clip, with its `/Matrix`.
- Poppler reports *Bad form bounding box* and draws nothing of the
  form.

**Recovery mode.** A form painted by `Do` (from a page, another form, a
pattern or a Type 3 glyph) or used as a soft-mask group is drawn
without the clip a `/BBox` would set, as MuPDF draws it. Its `/Matrix` still applies, and so does every
clip around the `Do`, including an enclosing form's `/BBox`.
`UnclippedFormWithoutBBox` records the form's object number. Nothing
of the form is dropped, and no box is invented. An annotation
appearance without `/BBox` is not covered by this rule: it has no
placement on the page (Algorithm 8.1 maps the box to `/Rect`), and it
is skipped as before (`IgnoredInvalidAnnotation`).

**Not recovered** (an error in both modes): a `/BBox` that is present
but is not a rectangle of four finite numbers. MuPDF does not draw such
a form either.

**Region redaction** refuses every page that draws such a form, in both
modes and wherever the form draws. A form painted by `Do` is refused
with the strict cause (*form XObject has no /BBox*). A soft-mask group
or a Type 3 glyph's form is refused earlier, by the refusal those
constructs already have. The redaction geometry bounds a form by its `/BBox`. It
does not invent one, so the form's extent stays unknown.

**Known limits.** A form drawn unclipped may show more than a reader
that clips would show. Poppler shows nothing of it.

## R3 — function input and shading output counts

**The constructs.**
- **Extra inputs.** A type 2 (exponential) or type 3 (stitching)
  function takes one input (§7.10.3, § 7.10.4), but its `/Domain` gives
  more.
- **Extra outputs.** A shading whose function yields more outputs than
  its colour space has components (§ 8.7.4.5).

Strict mode refuses both (*type 2 function takes exactly one input*,
*shading /Function yields 3 outputs, colour space has 1 components*).

**Readers disagree.** Measured on synthetic pages with Poppler 26.10
and MuPDF 1.28:
- **Extra inputs.** MuPDF uses the first input. Poppler reports
  *function with more than one input* and draws nothing of the shading.
- **Extra outputs.** MuPDF uses the first outputs. Poppler reports
  *function with wrong output size* and draws nothing.
- **Too few outputs.** Poppler draws nothing. MuPDF fills the missing
  components with each function type's own defaults (for a type 2
  function, the defaults of `/C0` and `/C1`).

**Recovery mode.**
- **Extra inputs.** The first input is used and the rest of `/Domain`
  is ignored (`FunctionExtraInputsIgnored`).
- **Extra outputs.** The first outputs are used, as many as the colour
  space has components (`ShadingOutputsTruncated`). For a `/Function`
  array, the extra members are dropped when the shading is parsed and
  are never evaluated.

Both are what MuPDF draws. The input rule is applied where the function
is parsed, so it covers every use of a one-input function: shadings,
the tint transform of a `Separation` or single-colorant `DeviceN`
space, and a soft mask's `/TR`.

**Not recovered** (an error in both modes): a shading function with
*fewer* outputs than components. The roadmap proposed padding with 0.
No value is defined for the missing components, and MuPDF does not pad
with 0 either, so no reading is shared and none is invented. A function
with too few inputs for its use (a function-based shading needs two)
stays an error too.

**Region redaction** is unchanged. It does not evaluate these
functions to place anything. A shading meeting a rect is removed or cut
by its geometry, and strict mode already redacts such a page (the
render it cannot do is not needed). Both modes give the same output,
and `tests/redact_recovery.rs` checks that the two variants of each
case are byte-identical.

**Known limits.** The colours drawn are MuPDF's reading. Poppler draws
nothing of such a shading.

## R4 — image codestreams of another size

**The construct.** An image whose `/JBIG2Decode` page or `/DCTDecode`
frame is not the size `/Width` and `/Height` give. Strict mode refuses
it (*JBIG2 page is 8x2 but the image dictionary says 16x1*, *JPEG frame
is 40x20 but the image dictionary says 20x10*).

**Readers agree when there are samples enough.** Measured on synthetic
pages with Poppler 26.10 and MuPDF 1.28, both read such an image the
same way. They decode the codestream at its own size and read its
samples, in order, as rows of the dictionary's size:
- an 8 × 2 JBIG2 page under a 16 × 1 dictionary is one row of 16 pixels;
- a 40 × 20 JPEG frame under a 20 × 10 dictionary is 10 rows, each half
  a frame row.

They disagree when the codestream holds fewer samples than the
dictionary needs: Poppler pads with white, MuPDF with black.

**Deviation from the roadmap.** The roadmap proposed trusting the
codestream's size, which would draw the 40 × 20 frame whole. Neither
reader does that, so recovery mode follows the reading they share.

**Recovery mode.** The codestream is decoded at its own size and its
samples are read as rows of the dictionary's size: whole bytes per row
for JBIG2, interleaved samples for JPEG. Samples beyond the
dictionary's image are not drawn. `ImageSamplesReadAtDictionarySize`
records both sizes, and the page's `image_approximations()` reports
it. `/Decode`, `/SMask`, masks and the image's placement apply as for
any image: the image fills the unit square of its `cm`, whatever its
samples hold.

**Not recovered** (an error in both modes):
- **Too few samples** for the dictionary's size: the readers pad
  differently.
- **A JBIG2 page whose width is not a whole number of bytes**, read in
  rows of another width. Its row padding has no established value, and
  other rows would draw it. Fewer rows of the same width are recovered.
- **A JPEG frame that is not 8-bit DCT** (lossless, or another
  precision), or whose samples do not have the dictionary's layout:
  8 bits, and the components of its colour space (one for a mask or a
  soft mask).
- **A JPEG decoded at a reduced size** (an image beyond the limits),
  whose output size comes from the dictionary.
- **A frame beyond the limits.** The frame is checked against
  `max_image_dimension`, `max_image_total_samples` and `max_image_bytes`
  before anything is decoded. For `max_image_bytes`, every buffer the
  decoder holds at once that grows with the frame is counted (planes
  padded to whole MCUs, coefficients and rows in flight, a
  colour-conversion line, the output).

**Region redaction** decodes images with the strict decoder, which
edits samples by the dictionary's geometry. It does not use the
recovered reading:
- **An image that meets a rect** is refused in both modes, with the
  strict cause.
- **An image away from the rects** is kept as it is, in both modes. Its
  placement does not depend on its samples.

**Known limits.**
- The drawing is the readers' shared reading, which is the drawing the
  dictionary's size gives. It is not the drawing the codestream's
  producer may have meant.
- The byte bound covers what grows with the frame. Buffers of a fixed
  size (metadata segments, decoder threads) are as in strict mode.

## R8 — a `BT` inside a text object

**The construct.** A `BT` before the `ET` of the text object it is in
(§9.4.1: text objects do not nest), as in `BT … (A) Tj BT … (B) Tj ET`;
often a `/Contents` array whose first part leaves its text object open.
Strict mode refuses the content stream: `Error::Structure("nested BT
without ET")`.

**Readers agree.** Measured on synthetic pages with Poppler 26.10,
MuPDF 1.28 and pdf.js 6.5: the nested `BT` sets the text matrix and the
text line matrix to the identity, as any `BT` does, and nothing else.
The text object goes on until the next `ET`: with a clipping text mode
(`Tr` 4–7), the glyphs on both sides of the nested `BT` build one clip,
applied at that `ET` (Poppler and MuPDF; the pdf.js set-up used here
draws no text clip for a non-embedded font, so it could not be checked).

**Recovery mode.** The nested `BT` is read as `1 0 0 1 0 0 Tm` within the
open text object; `NestedBeginTextResetsMatrices` records its position.

**Region redaction** (`redact`) refuses a page it edits whose content
has a recovered nested `BT`, or anything it draws — a form, an
annotation appearance, a soft-mask group or a Type 3 glyph; in a tiling
pattern's cell its use is undecided, as when the cell does not parse in
strict mode, and the output's verification fails. Pages not named are
kept as they are, as in strict mode. The walk would read it as
the readers do, but the output would carry a construct no writer
produces. The content editors (`remove_region`, `remove_text`,
`remove_image_region`), which are not redaction, write it as
`1 0 0 1 0 0 Tm` in what the edited page draws.

## R6 (in part) — a template page in the page tree

**The construct.** A node of the page tree without `/Kids` whose
`/Type` is `/Template`. Table 30 requires `/Page`; ISO 32000-2
(Table 31, §12.7.7 there; §12.7.6 in ISO 32000-1) gives `/Template`
to invisible template pages, page objects kept outside the page tree. Strict mode refuses the document:
`Error::Structure("unexpected /Type /Template in page tree")`.

**Readers agree.** Measured on synthetic files with Poppler 26.10,
MuPDF 1.28 and pdf.js: such a node is a page. Each counts it, and draws
it at its own `/MediaBox` or the one it inherits (and its inherited
`/Rotate` and `/Resources`), with its content — the same size and the
same drawing in all three (MuPDF reports a "non-page object in page
tree" and reads it the same way). Such a node *with* `/Kids` is read
differently (MuPDF draws nothing of its kid pages; Poppler and pdf.js
draw them), and so is one whose `/Parent` chain is broken: both stay
errors.

**Recovery mode.** The node is read as a leaf page, inheriting as any
page does, when it is an indirect object, every node from it up to the
root names the node that lists it as `/Parent` (MuPDF and pdf.js
inherit through `/Parent`, Poppler through `/Kids`), and the trailer
does not name it; `TemplateReadAsPage` records the page number. The
page tree's limits (depth, node count) apply as before. `rewrite` and
the content editors write the node as what it was read as, `/Type
/Page`, so their output opens in strict mode; an incremental save
leaves it as it is.

**Only `/Template`.** A leaf of any other type stays an error in both
modes, though the readers draw it as a page too: its type names an
object with another role (an optional content group listed in `/Kids`,
say), and written as a page it would lose that role — content the
input hides would show.

**Region redaction** (`redact`) refuses such a document, before any of
its steps writes the input out and reads it again. The
other page-tree damage examined with it (a cycle, a node without
`/Kids`, a missing `/Root`, a page dictionary that does not parse) has
no reading the major readers share, and stays an error.

## R9 — a Flate stream with a bad checksum

**The construct.** A `/FlateDecode` stream whose deflate data is
complete — the final block ends — but whose zlib trailer, the Adler-32
checksum of the decoded data (RFC 1950; §7.4.4.2 requires a zlib
stream), does not match, or is cut short or missing. Strict mode
refuses the stream: `FlateDecode failed: corrupt deflate stream` (a
wrong checksum) or `incomplete deflate stream` (a missing one).

**Readers agree.** Measured on synthetic pages with Poppler 26.10,
MuPDF 1.28 and pdf.js: all three draw the full content, whether the
checksum is wrong or missing. Deflate data that is itself corrupt (an
invalid code or block type) has no shared reading (Poppler and pdf.js
decode what follows, MuPDF stops and may lose the last output), and
data that ends inside a block is drawn as its decodable prefix by all
three but is not taken up here: both stay errors.

**Recovery mode.** The data after a valid zlib header (deflate, a window
of at most 32 KiB, the header check, no preset dictionary) is decoded as
raw deflate; when the final block ends, the output is used and
`FlateChecksumIgnored` records the decoded size and whether the
checksum was wrong or missing. Bytes after the checksum's place are not
read, as after a correct checksum (a `/Length` that counts the
end-of-line). Any other failure is the strict error. A stream that ends
after a sync flush (`00 00 FF FF`) stays a
`Warning::UnterminatedFlateStream` in both modes, as before.

**Scope.** The streams read through the document — content streams,
forms, Type 3 glyphs, patterns, font programs, ICC profiles, JBIG2
globals — and image data (image XObjects, inline images, soft masks).
Not cross-reference or object streams, function streams, or the image
data an image region edit decodes: there such a stream stays an error.

**Region redaction** reads the content as decoded, in full: the walker
sees every operation. A stream the redaction rewrites (the page's
content, a form it edits) is written with a correct checksum, and the
page is redacted as any page is. A stream it copies unchanged (a form
or image outside the rects, a font program) keeps its bad checksum,
which the output's strict check cannot decode: the redaction refuses
(`a stream that cannot be checked`).

## R10 — a show without a font

**The construct.** A `Tj` or `TJ` in a text object before any `Tf`
(§9.3.1: the font and size have no initial value). Strict mode refuses
the page: `Tj before Tf — no font selected`.

**Readers agree.** Measured with Poppler 26.10, MuPDF 1.28 and pdf.js:
nothing is drawn or extracted, the text position does not move, the
numbers of a `TJ` are not applied, and a clipping mode (`7 Tr`) adds no
clip. For `'` and `"` they differ: Poppler and pdf.js skip the whole
operator, MuPDF still moves to the next line (and applies `"`'s
spacing); both stay errors.

**Recovery mode.** The `Tj` or `TJ` shows nothing; `IgnoredShowWithoutFont`
records the operator. A `Tj` after a `Tf` that R1 dropped is read the
same way.

**Region redaction** refuses such content: the redaction walker
measures every show and has no font for it.

## R11 — an `/AcroForm` that is not a dictionary

**The construct.** A catalog `/AcroForm` that is an integer, a name, an
array or another non-dictionary, or a reference to null or to an
undefined object (§12.7.2: a dictionary). Strict mode refuses to render
a page with an `/Annots` array, or extract its annotation text:
`/AcroForm is not a dictionary` (redaction goes on, and its output
keeps the entry). (A direct
`/AcroForm null` is an absent entry in both modes, as before.)

**Readers agree.** Measured with Poppler 26.10, MuPDF 1.28 and pdf.js
on synthetic files (each of those kinds, widgets with and without an
`/AP`): each reader draws every such file exactly as the same file
without `/AcroForm` — no `/NeedAppearances`, so a stored appearance is
never regenerated, and no form defaults (`/DR`, `/DA`, `/Q`).

**Recovery mode.** The form defaults are those of a document without a
form; `IgnoredInvalidAcroForm` records the kind found, once per
document. Widgets are drawn
as with no `/AcroForm`: from their `/AP`, and one without an `/AP` as
kasane draws it then. Filling a field (`set_field_value`) and removing
usage rights stay errors. A `/Fields` that is not an array is not this
rule: such a form already draws as a form with no fields.

**Region redaction** refuses such a document, before any step: the
entry would be copied into the output, which then does not render in
strict mode, and an array may name a widget the redaction removes.

## R12 — appearance states with `/Off` and no `/AS`

**The construct.** An annotation whose normal appearance (`/AP /N`) is
a dictionary of two or more states (null entries do not count), one of
them `/Off`, with no `/AS` naming a state (absent, not a name, or not
resolvable), and, for a widget, no field `/V` (inherited). §12.5.5
requires `/AS` when `/AP` has states. Strict mode refuses the page:
`annotation appearance states without /AS`. (With no `/Off` state the
three readers draw nothing, and so does strict mode.)

**Readers disagree; two of three share a reading.** Measured with
Poppler 26.10, MuPDF 1.28 and pdf.js on synthetic files (2026-12):
- a check box or radio button (`/FT /Btn` without the push-button flag;
  measured: check boxes and radio kids): Poppler and pdf.js draw `/Off`,
  MuPDF draws nothing; under `/NeedAppearances` (direct or by reference)
  all three draw nothing;
- any other annotation (measured: non-widgets, push buttons, text,
  list, combo and signature fields, widgets without `/FT`): MuPDF and
  pdf.js draw nothing, Poppler draws `/Off`.
State order, `/D` and `/R`, and the presence of `/AcroForm` change none
of this. This is the first rule adopted from a majority reading rather
than a shared one (a decision for this case, 2026-12); the
alternative is the refusal strict mode keeps.

**Recovery mode.** A check box or radio button draws its `/Off`
appearance, or nothing under `/NeedAppearances`; any other annotation
draws nothing. `UnselectedAppearanceState` is recorded for each such
annotation. A widget with a `/V` is not this rule (a name or string is
read as before; another type stays an error). A `/Subtype` given by
reference is not read as a widget's (as everywhere in kasane-pdf's
annotation drawing), so such a check box draws nothing, where Poppler
and pdf.js draw `/Off`.

**Region redaction** (`redact`) refuses such a document, before any
step, wherever the annotation is: the drawn state is one reader's
choice against another's, and the output, which keeps the annotation,
would not render in strict mode. As with R11, the region and text
removal editors are not given this check: they already refuse a page
they edit that has `/Annots`.

## R13 — a `/ToUnicode` without a codespace

**The construct.** A `/ToUnicode` CMap with `bfchar` or `bfrange`
entries and no `begincodespacerange` (§9.10.3 requires one). Strict
mode refuses the text and the page:
`ToUnicode source code width`.

**Readers agree.** Measured with Poppler 26.10, MuPDF 1.28 and pdf.js
on synthetic files (a simple font and an `Identity-H` composite font;
sources of two, four and six hex digits, `bfchar` and `bfrange`): the
codes are read as the font reads them, and each mapping's source by its
value — `<0041>` and `<41>` both map code 0x41 — while one beyond the
font's codes (`<1241>` in a simple font) maps no code it shows.

**Recovery mode.** The CMap is read as one whose codespace is the
font's code width — one byte for a simple font, two for a composite
font whose CMap has two-byte codes only (`Identity-H`, say) — sources
by their value as in any CMap of one width (a source beyond it maps
nothing); `ToUnicodeCodespaceAssumed` records the width assumed. A
composite font with codes of other widths stays an error, and so does
a CMap that declares its codespace only after mappings.

**Region redaction** refuses text shown in such a font: the text it
reads is what recovery chose, and the walker measures every show.
