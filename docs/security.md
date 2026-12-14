# Security & safety posture

kasane-pdf treats every input byte as hostile. Two independent
mechanisms apply: a **`Limits` bound** on every unbounded operation,
and a **typed-refusal policy** — a construct the engine cannot process
*exactly* produces `Error::Unsupported`/`Error::Structure`, never a
partial or best-effort result presented as success.

## Resource bounds

Every unbounded size, count and depth is capped by
[`Limits`](../src/limits.rs) (see `architecture.md` § Safety / hostile
input for the full table):
input size, indirect-resolution depth, page-tree depth/nodes,
collection sizes, string/nesting depth, decoded-stream bytes (single
+ cumulative), filter-chain length, object-stream size, parsed-op and
operand-stack counts, render pixel/buffer size, path-element count,
xref section/entry counts, the diagnostic `max_diag_*` budgets, and
the edit `max_edit_*` budgets.

Text extraction adds its own bounds: annotation and field text shares
the page's `max_extracted_unicode_bytes`; form-field `/Parent` chains
are followed at most 32 levels and a cycle is refused; a font's
Unicode `cmap` is read backwards only when its subtable headers cover
at most 131 072 code points (counted from the headers, never by
enumeration — a few kilobytes of `cmap` can describe 10^10 code
points); reverse tables are built once per font. Every
`extract_text` call frees what it allocates (0.4.0 removed a
per-call leak of a placeholder pixmap present since 0.1), annotation
collection is linear in `/Annots`, and a simple font's `/FirstChar` /
`/LastChar` outside 0–255 is handled instead of panicking (also since
0.1; found by fuzzing).

Rendering (0.5.1): nesting of forms, groups, soft masks, annotation
appearances and Type 3 glyphs is bounded by `max_xobject_depth`
(default 48, chosen from a measured stack cost — see
`limitations.md`, *Nesting depth*); a stroke width or a coordinate
beyond what the rasteriser takes is narrowed exactly, skipped when off
the page, or refused — two panics in every earlier release, found by
the structured render fuzz targets (`fuzz/README.md`), which run on
every pull request (seeds plus a short run) and nightly
(`fuzz-nightly.yml`). The clip and soft masks of the graphics state,
copied by every `q` before 0.5.1 (a few bytes of content could demand
tens of GB), are shared and bounded by `max_render_buffer_bytes`; a
dashed stroke's rasterisation work is estimated and bounded before
drawing (before 0.5.1 a 15 KB content stream could take minutes).

Additionally: cycle detection on reference chains, `/Prev` chains,
and page-tree node revisits; object-stream bodies decoded once per
Document; `unsafe` is confined to four documented lifetime transmutes
in `src/font.rs` (see `architecture.md` § Safety / hostile input).

## Processing time is not bounded

`Limits` caps what is parsed, decoded, allocated and executed — bytes,
pixels, operators, invocations, depths — not elapsed time. Rendering
cost depends on geometry as well as on counts (how many path edges
cross each pixel row, how often a form is drawn, at what resolution),
so a page within every limit can still take minutes to render. 0.5.1
removed one amplification (dashed strokes, below), not the class.
Rendering untrusted input therefore needs a time limit in the
application: render in a separate process that can be terminated when
the limit expires — a rendering call has no cancellation point, so
timing out its caller or abandoning a thread leaves the computation
running — and tighten `Limits` (`max_operations`,
`max_xobject_invocations`, `max_path_elements`, `max_render_total_pixels`)
and the DPI to what the application needs.

**Dashed strokes (fixed in 0.5.1; affects 0.1.0 – 0.5.0).** Round or
square caps on a dash pattern along a long path made the rasteriser's
work grow with the square of the edges crossing each pixel row: a
15 KB content stream took over a minute to render in 0.5.0 at default
settings (60 s and more at 72 dpi on a 600 pt page; longer at higher
resolutions). 0.5.1 estimates a dashed stroke's work before drawing
it and refuses one over a bound per stroke and per page with
`Error::Unsupported { feature: "dashed stroke" }`. The estimate is a
bound on the rasteriser's work, not a time guarantee: dashed strokes
inside it have been measured at up to a few seconds.

**Repeated dashed strokes (D1, v0.11).** The per-page bound of 0.5.1
counted the work on the pixel rows only. Dash segments off the pixmap
cost none, yet each was still built, stroked and clipped away, so a
page could repeat strokes, each within the per-stroke bound, without
end: an 11 KB content stream of 512 long dashed rectangles took over a
minute (54–96 s) to render. The outline edges of a render's dashed
strokes are now bounded together (4 × 10⁶: the heaviest synthetic page
still within it took ≈ 0.43 s in a release build on a workstation, as
long as before; the busiest corpus page uses 74 916), counted
across the page, its forms, patterns, soft masks, glyphs and annotation
appearances, in strict and recovery mode, and refused with
`Error::Unsupported { feature: "dashed stroke" }` from the stroke that
would exceed them. Each dashed path is charged its own pieces before
it is dashed, so one that dashes to nothing still costs, a curve at
least the pieces the dasher measures it in (they grow with the
resolution scale); a stroke wide
enough to cover the page, which draws one dash, is counted for every
dash it built, by its pieces. Paths are dashed one contour at a time
and the dashes bounded as they are built; a contour the dasher returns
nothing for — it gives up past a million dashes, and the rasteriser
would draw nothing — is drawn as nothing only when it is shorter than
one dash period (with at most 1 000 pairs in the array, and no piece
near where its `f32` length could underflow), and refused otherwise, so
a stroke the dasher gave up on is not drawn as nothing; the margin of
the 1 000 pairs is checked, not proved (`limitations.md`).
As before, this is a bound on work, not time.

## Typed errors, not partial results

`Error::kind()` gives a stable machine-readable category, the
`#[non_exhaustive]` enum `ErrorKind` (`Parse`, `Structure`,
`Unsupported`, `Encrypted`, `LimitExceeded`, `InvalidArgument`,
`SignaturePolicy`, …; `as_str()` is the string the CLI prints). A
malformed file, a valid file using an unimplemented feature, a
resource bound, a caller's bad argument and a signature's policy are
*distinguishable* — automation should branch on `kind()`, not on
message text. `ErrorKind::is_malformed_input()` groups the
"the file is broken" kinds.

## What errors and diagnostics say about the document

The refusals of the editors — `redact`, `remove_region(s)`,
`remove_regions_and_document_metadata`, `remove_text`,
`remove_image_region` — and the errors they pass on name the cause and
where it is (a byte offset, an object number, an operator or glyph
index), never what the document holds: no character code, CID, glyph
id, glyph name or Unicode value of shown text, no string object (a
field name, an XFA packet name, an encoding declaration), no field
value or button state, and no bytes of a stream or a damaged token.
Names that designate structure may appear: an unsupported subtype or
filter, a resource name, a font's `/BaseFont`, one of the registered
CIDFont orderings. The CLI `redact` prints the same text. A refusal
can therefore be logged or shown to someone who does not have the
document; its `Display` and `Debug` read alike.

These, on the other hand, are **diagnostics of the document** and carry
its content — treat them as you treat the document:

- `diagnose_redaction` and the CLI `preflight-redaction`: every target's
  character code, Unicode text and position;
- `Document::take_warnings` (and the `warning:` lines of the CLI
  `render` and `text`): a recovery rule or a malformed entry can quote
  what it skipped — an unknown operator, a ToUnicode entry;
- text extraction, annotation text and the structure-tree reports,
  by definition.

`redact --explain` (corpus analysis) lists every finding of the
redaction walk, one JSON line each, under the rules of the refusals:
causes, with a byte offset or an index where the reason gives one —
never the codes or bytes. It does show *how many*
findings a page has, and of which kind.

## Three outcomes: strict pass, accepted with warnings, recovery

| outcome | how it is produced | what it means | how to see it |
|---|---|---|---|
| **strict pass** | `Document::from_bytes` + an operation returns `Ok` and `take_warnings()` is empty | the file conformed to ISO 32000-1 in everything the engine touched | nothing to read |
| **accepted with warnings** | `Ok`, and `take_warnings()` is non-empty | the input deviated from the specification, but every deviation was one the engine can process *exactly* or that the standard itself resolves: a Flate stream ending after a sync flush with the checksum missing; a `/ToUnicode` entry that could not be read (its codes stay unmapped); a reference to an undefined object (null, §7.3.10); a `q`/`BT`/`BMC`/`BX` block still open at the end of a content stream (closed there); a rendering intent outside §8.6.5.8 (RelativeColorimetric); an ASCII85 final group of one character. The result is complete and correct for the bytes present; the file is not conforming | `Document::take_warnings()` / `warnings()`; the CLI prints `warning: …` on stderr; the compatibility runner counts these files separately from a clean pass |
| **recovery** | `Document::from_bytes_recovering`; `recovery_mode()` is `true`, and `recovery()` is `Some` when the cross-reference table had to be rebuilt | the document reflects the engine's *guesses*: a rebuilt cross-reference table (`RecoveryReport`), and the recovery rules — US Letter for a page without `/MediaBox`, a stray `Q` ignored, an unknown operator dropped, a state or colour operator inside a path object applied, an invalid `/Annots` entry skipped — each recorded as `Warning::RecoveryApplied { rule, .. }`. None of them has a basis in ISO 32000-1; every major reader applies the same reading; strict mode refuses them all | `Document::recovery_mode()`, `recovery()`, the `RecoveryApplied` warnings; the incremental writer refuses a document with a rebuilt table; the compatibility runner counts a recovered render apart from a strict one |
| **approximate** | `Ok`, and `RenderedPage::font_substitutions()` or `color_approximations()` is non-empty | the input was valid and processed, but a result the specification defines could not be produced exactly: a non-embedded font drawn with a bundled substitute (Standard 14 → Liberation, Courier → Kasane Courier; Symbol / ZapfDingbats → the symbol fallback face; Adobe-Japan1 CID fonts → Noto Sans JP), an ICC profile evaluated through its alternate space | the `RenderedPage` accessors; independent of recovery — a recovered render may also be approximate, and a warning alone never makes a render "recovered" |

The set of accepted-with-warnings deviations is deliberately small and
enumerated by the `Warning` variants; it is not a lenient mode and it
never grows to include a construct whose exact meaning is in doubt.
Approximations the renderer makes on *conforming* input (a substituted
font, an ICC profile evaluated through its alternate) are not
warnings: they are reported on `RenderedPage` so that a render is
never mistaken for a faithful one.

## Signed documents: structure, not validity

`signatures()` and the `Edit` signature policy read `/ByteRange`,
`/DocMDP` and `/FieldMDP` to decide which incremental edits a signer
permitted. Preserving the signed byte range is a *structural*
guarantee only — kasane-pdf never computes the digest, never checks
the certificate chain and never reports a signature as valid or
invalid. Use a signature validator for that question.

## Rewrite policies (v0.5.0)

The full rewrite carries scripts and actions below the document level
and refuses the document-level entry points (catalog `/AA`, a
JavaScript `/OpenAction`, `/Names /JavaScript`) and the declared
signature entry points (`/Perms`, signed `/Sig` fields, XFA XML
signatures). A signature-like dictionary outside those is not checked
today (`plans/rewrite-policy.md` §1).
`rewrite_with` (`plans/rewrite-policy.md`) keeps that as its default
(`ExecutableContentPolicy::Profile`, the same bytes and errors), and
reports every action, multimedia annotation and XFA script carried. The
report never holds script text, URLs, field names, name-tree keys or
digests. Two explicit policies:
- **Refuse scripts and external actions** (`RefuseScriptsAndExternal`).
  It refuses what the default refuses, plus every script, external
  (Launch, URI, GoToR, GoToE, SubmitForm, ImportData) or unknown action
  anywhere: page, annotation, field, outline, `/Next` chain, name tree,
  and XFA scripts. A structure it cannot classify to the end (a cycle in
  an owner tree, a chain past the walk depth) is refused too.
- **Carry executable content** (`Carry`, available). It copies scripts
  and actions verbatim. It never executes them, and it is not
  sanitizing: the output can do whatever the input could. Unknown
  actions and unclassifiable structures are refused.

The report covers the positions where a viewer runs an action (the
owners of `plans/rewrite-policy.md` §3.1). An action dictionary placed
anywhere else is carried like any other object and not listed.
`RefuseScriptsAndExternal` searches the whole document for a dictionary
with a script or external `/S` (directly or through a reference) or a
`/JS` entry, and refuses it in any position. Outside an owner, an
*unknown* `/S` cannot be told from a structure element's role, so it is
not refused there.

Neither policy lifts the `/RichMedia` or signature refusals. The
usage-rights policy is separate and must be asked for explicitly:
- **Remove usage rights** (`UsageRightsPolicy::Remove`, D1, available;
  the default stays `Refuse`). It deletes only `/Perms /UR` and `/UR3`
  usage-rights signatures. `/Perms` goes when nothing else is left in
  it, and `/AcroForm /SigFlags` bit 1 is cleared, every other bit kept.
  The rights the signature granted in a reader (saving filled forms,
  commenting, …) are withdrawn; the content is kept. Nothing is
  verified or re-signed.
  - It refuses (`Error::SignaturePolicy`) unless the whole reachable
    graph — `/Root`, `/Info` and every page, every reference including
    `/P`, `/Parent`, chain links and object-stream members — holds no
    other signature-like dictionary (`/ByteRange`; `/Type /Sig` or
    `/DocTimeStamp`; `/Contents` with `/Filter` or `/SubFilter`;
    `/Reference` with `/TransformMethod`; `/Cert` with `/Contents`;
    by structure, never by handler or field names), no field `/Lock`,
    no `/DSS` or `/Legal`, no XFA XML signature. Each removed signature
    must be one (`/TransformMethod /UR3` or `/UR` in every reference)
    and reachable only from `/Perms`. A document that cannot be read or
    searched completely is refused.
  - The output is reparsed and checked before it is returned, by walkers
    of its own: no signature marker, no `/ByteRange`, every object
    reachable and no reference dangling, the catalog's entries and the
    page count the input's, `/SigFlags` as declared, and exactly the
    objects a plain rewrite writes less the removed signatures. A
    failure is an error and no bytes are returned.
  - The removal is in the report's type
    (`RewriteReport::usage_rights()` is `UsageRightsOutcome::Removed`);
    `#[must_use]` on the output does not by itself make a caller look
    at it.
  - A usage-rights or other signature dictionary that is only in an
    earlier revision, or in no revision's graph at all, is not reachable,
    not searched and not written: the output is a single new revision.

Both are checked by the compatibility runner too: an independent action
inventory (also read with pypdf) that the report must match, and a
`signatures` snapshot of the whole reachable
graph. Every signature-like dictionary is recorded by path and number of
references, with kinds and sizes only, never signature values,
certificates or names. Only the declared removal may differ; anything
else, including a declared removal that did not happen, is a failure.
The runner's own walks are bounded:
- node, depth and decode budgets end in an error, never a partial pass;
- cycles end;
- memory stays linear in the document's graph.

## Encrypted documents

Authentication happens before the catalog is read; a password that
opens neither as user nor as owner password returns `Error::Encrypted`
and no document. Every object is decrypted as it is read, so all
`Limits` apply to the plaintext. Passwords and keys are held in zeroed
buffers and never appear in `Debug`, errors or warnings. `/P`
permissions are reported on `EncryptionInfo` and are advisory: anyone
who can open the file can read all of it. The writers keep the encryption as it is
(same `/Encrypt`, `/ID` and key; derived AES IVs): a stream that would
be written with a weaker method than it was read with is refused, and
`redact` refuses encrypted documents. With RC4, written objects reuse
the keystreams of the input's objects of the same number
([`encryption.md`](encryption.md), *Writing*). Revisions 2–4 rely on RC4
and MD5; an open document says nothing about how well it was
protected. Recovery mode never rebuilds the table of an encrypted file
(it would read ciphertext as plaintext) — judged from every object the
scan finds, not only a surviving trailer. The one encryption recovery
rule (Acrobat's padding of short revision-4 keys) applies only when the
file's own data shows that the specified key does not decrypt it.
A malformed encryption dictionary never falls back to a default that
would skip decryption: a crypt-filter name that is not a name, an
undefined filter or inconsistent key lengths are `Error::Structure`,
an unimplemented method `Error::Unsupported`. The CLI reads a password
only from a file or standard input (`--password-file`), never from its
arguments. See [`encryption.md`](encryption.md) and
[`plans/encryption.md`](plans/encryption.md).

## What the engine is **not**

- **The editors are not redaction tools.** The `experimental-remove-*`
  commands and `remove_*` APIs are *content editors*: they rewrite
  selected operations/pixels into a new object but do **not** prove the
  removed data is gone. The original stream may survive via sharing;
  `pixels_changed`/`codes_removed` report what was edited, not a
  removal guarantee. See [`features/editing-*.md`](features/).
  `redact` (CLI `redact`) is the redaction entry point: it removes
  what is drawn inside the rects, leaves no route to an edited image's
  original, refuses what it cannot process exactly, and verifies the
  written bytes — positionally: the same information elsewhere is
  reported, not removed. See [`features/redaction.md`](features/redaction.md).
- **Not a sanitizer.** `rewrite`/`rewrite_with_limits` carry every
  *reachable* object verbatim — including keys and payloads the
  engine does not interpret. "Preserved" ≠ "validated" ≠ "safe".
  See [`features/rewriting.md`](features/rewriting.md).
- **Not a "safe" verdict.** `diagnose_redaction` /
  `preflight-redaction` deliberately return no boolean verdict. A
  clean report means only "the walk finished within the examined
  scope" — see [`features/diagnosis.md`](features/diagnosis.md).
- **Not guaranteed-durable output.** The CLI write path is atomic
  (temp-file + `sync_data` + rename) but does not fsync the parent
  directory — power-loss durability is out of scope. See
  [`features/rewriting.md`](features/rewriting.md) § Save guarantees.
