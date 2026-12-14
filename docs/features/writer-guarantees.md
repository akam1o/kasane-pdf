# What the writers guarantee

kasane-pdf writes a PDF in four ways. This page states, for each, what
the output is guaranteed to keep, when the writer refuses, and what it
does not check. A guarantee is listed only when a test asserts it; the
test is named.

| Writer | Output | Used by |
|---|---|---|
| `rewrite(&Document)` | one new revision: the objects reachable from `/Root` and `/Info`, renumbered 1..N, classic xref | — |
| `Edit::rewrite()` | the same, with the session's changes in place of the objects they replace | annotation and form edits, the content editors (text, image, region), `redact` |
| `Edit::save_incremental()` | the input bytes unchanged, followed by a new revision with the changed and new objects (§7.5.6) | annotation, form and metadata edits |
| `Edit::save_incremental_checked()` (0.15.0) | the same, after reading every object reachable from the trailer — see ¹ | the same edits |

Feature-level detail: [`rewriting.md`](rewriting.md),
[`editing-incremental.md`](editing-incremental.md). Redaction adds its
own output check on top of `Edit::rewrite()`:
[`../redaction-safety-model.md`](../redaction-safety-model.md).

## Guaranteed when the write succeeds

"Meaning" below is the document's object graph read from the catalog,
each reference resolved as §7.3.10 resolves it (an undefined object is
null), streams compared by their encoded bytes and dictionaries without
`/Length`. Object numbers, object order, object streams and
cross-reference format are not part of the meaning.

| Guarantee | `rewrite` | `Edit::rewrite` | `save_incremental` | `save_incremental_checked` | Tests |
|---|---|---|---|---|---|
| the output parses in strict mode | ✅ | ✅ | ✅ | ✅ | `tests/rewrite_roundtrip.rs`, `tests/edit_model.rs`, `rewrite_graph` ² |
| no reference in the output is to an undefined object | ✅ | ✅ | — ¹ | — (they stay undefined, null) | `tests/rewrite_undefined.rs`, `tests/edit_model.rs`, `rewrite_graph` ² |
| everything the edit did not change has the same meaning | ✅ (nothing changes) | ✅ | ✅ ¹ | ✅ | `tests/edit_model.rs`, `tests/incremental_checked.rs`, `rewrite_graph` ² |
| a reference to an undefined object stays null, in the same array position or under the same key | ✅ | ✅ | ✅ for every object the `Document` read before the save ¹ | ✅ for every reachable object | `tests/rewrite_undefined.rs`, `tests/edit_undefined_refs.rs`, `tests/incremental_checked.rs`, `tests/edit_model.rs` |
| an object the edit made never takes the number of an undefined object the input refers to | — | ✅ (or the write is refused, below) | ✅ for every object the `Document` read before the save ¹ | ✅ for every reachable object (or refused, below) | `tests/edit_undefined_refs.rs`, `tests/incremental_checked.rs`, `tests/edit_model.rs` |
| each page keeps its annotations, unchanged and in order; added ones follow, each with its `/Rect`, `/P` (the page) and appearance | ✅ (nothing added) | ✅ | ✅ | ✅ | `tests/rewrite_roundtrip.rs`, `tests/edit_model.rs`, `rewrite_graph` ² |
| an encrypted input is written with its encryption: same `/Encrypt`, `/ID` and passwords, every string and stream encrypted | ✅ | ✅ | ✅ | ✅ | `tests/encrypted_write.rs` |
| the input bytes are a prefix of the output | — | — | ✅ | ✅ | `tests/incremental_save.rs`, `tests/edit_model.rs` |
| `/Info` set with `Edit::set_info` is the output's `/Info` | — | ❌ not carried (see below) | ✅ | ✅ | `tests/incremental_save.rs`, `tests/edit_model.rs` |
| the same input, edits and reads of the `Document` before the write give the same bytes ³ | ✅ | ✅ | ✅ (0.15.0) | ✅ — reads of reachable objects make no difference | `tests/rewrite_roundtrip.rs::rewrite_is_deterministic`, `tests/incremental_save.rs::the_same_edit_gives_the_same_bytes`, `tests/incremental_checked.rs::the_bytes_do_not_depend_on_what_the_caller_read`, `tests/edit_model.rs` |

`tests/edit_model.rs` generates documents with shared resources and
forms, pages in a random `/Kids` order, object numbers with gaps,
existing annotations (direct and indirect `/Annots`), reference chains
(through object streams too), references to undefined numbers, free
entries and other generations, with a classic or a cross-reference
stream; it adds squares to some pages and sets `/Info`, then checks the
rows above for the three edit writers (300 seeds in the suite;
`KASANE_EDIT_MODEL_SEEDS` for more). It accepts a refusal only for a
reason the input contains (below), and refuses to accept one the edit
could have avoided, and none at all for a late-read reference from the
checked save. Restoring the number allocation of 0.13.2, or dropping
the checked save's walk, makes it fail.

¹ **What an incremental save does not read it does not check.** The
appended revision holds only the changed and new objects; every other
object stays in the input bytes as it was. The save avoids the numbers
of undefined objects referred to by every object the `Document` has
read so far — when it opened, during the edit, and anything the caller
read before. An object never read is not checked: an undefined
reference there to a number at or above the input's `/Size` names the
new revision's object if the save writes that number, as it would after
any incremental update (§7.5.6). A file that refers to numbers it does
not define and that `/Size` says it does not have is unusual; use
`Edit::save_incremental_checked()` (or `Edit::rewrite()`) when that
must be excluded. `tests/edit_undefined_refs.rs` pins this behaviour;
the model test excludes it from unchecked incremental cases by
construction (only page dictionaries, which are read when the document
opens, refer to `/Size` ..= `/Size + 3`, the numbers the save gives
out).

`Edit::save_incremental_checked()` first reads every object reachable
from the trailer (`/Root`, `/Info`, `/ID`, …) or from what the session
changed — the values a caller passed to `set_info`,
`set_annotation_entries` or `set_field_value` can refer to an object
nothing else refers to — each once, following every reference including
each link of a chain (a cycle is read once), as much as a full rewrite
reads; and only then numbers the new objects, which pass by every
undefined object any of them, or the dictionary of an object stream
holding one of them, refers to. An object nothing refers to is not part
of the document and is not read. If the walk cannot complete it refuses
(below): the check either finishes or nothing is written. A reference a
caller supplies to a number the session itself gave out (no public API
returns one) names that object, in every writer.

² `fuzz/fuzz_targets/rewrite_graph.rs` asserts these rows for
`rewrite` on generated object graphs (strict reparse, no dangling
reference, the same catalog graph). It runs by hand
([`../../fuzz/README.md`](../../fuzz/README.md)), not in CI; the tests
named beside it run in CI.

³ The numbers an edit avoids, and whether a late-read reference refuses
the write, depend on what the `Document` has read: the same edit on a
`Document` the caller has read more of may give other object numbers
(never another meaning), or be written where it was refused. The
checked save reads everything reachable itself, so only a read of an
object nothing refers to, or an earlier checked save on the same
`Document` (what it read stays recorded), could still make a difference.

## Refused, before anything is written

A refusal writes nothing; there is no partial output.
`Error::refusal_reason()` classifies the refusals below that come from
the input's content.

| Condition | Writers | Error |
|---|---|---|
| encrypted input whose revision-4 key was zero-padded in recovery mode | all | `Unsupported` (`refusal_reason()` = `Encrypted`) — output encrypted with that key would not decrypt as its `/Encrypt` dictionary specifies. Any other encrypted input is written encrypted as it is ([`../encryption.md`](../encryption.md), *Writing*); `redact` refuses every encrypted input |
| any signature | `rewrite`, `Edit::rewrite` | `SignaturePolicy` (`/Perms` `/DocMDP`, `/UR`, `/UR3`; an XFA packet with an XML signature) or `Unsupported` (a signed `/Sig` field, an XFA packet that cannot be checked); `refusal_reason()` = `Signature` for each — [`rewriting.md`](rewriting.md) |
| a signature whose `/ByteRange` is not intact, a `/FieldMDP`, or a change the signatures' permissions do not allow | both incremental saves | `SignaturePolicy` — checked first, so an encrypted signed file gives this — [`editing-incremental.md`](editing-incremental.md) |
| a recovered document (`from_bytes_recovering`) | both incremental saves | `Unsupported` — `/Prev` would point at damage |
| no `startxref`, `/Size` missing or invalid, `/Root` not a reference | both incremental saves | `Structure` |
| a changed object refers to an object of another generation | both incremental saves | `Unsupported` — the serialiser writes generation 0 |
| an undefined reference read only after the edit gave out its number | `Edit::rewrite`, `save_incremental`; `save_incremental_checked` only for a number given out before the save (the `/Annots` copy `remove_annotation` or `set_annotation_entries` makes) | `Unsupported` |
| a defined object that cannot be read (damaged body, missing object-stream member, a limit) | `rewrite`, `Edit::rewrite`, `save_incremental_checked`: any reachable object; `save_incremental`: the objects the edit reads | the read error |
| a reference cycle (`7 0 obj 9 0 R`, `9 0 obj 7 0 R`) | `rewrite`, `Edit::rewrite` (a chain without an end cannot be written); not the incremental saves, which read each object once | `CycleDetected` |
| the checked save's walk meets more distinct references than the edit's `max_output_objects`, or exhausts the document's `max_reference_depth` (a budget for the document's lifetime) | `save_incremental_checked` | `LimitExceeded` |
| catalog `/RichMedia` or `/AA`, an `/OpenAction` JavaScript action, a `/Names` `/JavaScript` tree | `rewrite`, `Edit::rewrite` | `Unsupported` — JavaScript in page or annotation actions is carried, not refused ([`rewriting.md`](rewriting.md)) |
| malformed `/OCProperties`; a header or catalog `/Version` that is malformed or above 2.0 | `rewrite`, `Edit::rewrite` | `Unsupported` |
| a named-destination tree that is cyclic, too deep or too large, or malformed | `rewrite`, `Edit::rewrite` | `CycleDetected` / `LimitExceeded` / `Structure` |
| output or edit larger than the limits (`max_output_bytes`, `max_output_objects`, `max_edit_objects`); an offset too wide for the cross-reference format (10 digits in a table, 4 bytes in an incremental xref stream) | the writers that apply them | `LimitExceeded` |

## Not guaranteed

- **Rendering equivalence.** The writers keep the object graph; they do
  not interpret it. An edit that changes content (the content editors,
  `redact`) has its own checks, described on its page.
- **Unread objects in an incremental save** (`save_incremental`) —
  see ¹ above.
- **`Edit::set_info` with `Edit::rewrite()`.** The metadata is not
  carried and no error is raised. A full rewrite has no public way to
  set `/Info`; `remove_document_metadata` removes it.
- **Removal.** Neither writer is a sanitizer: everything reachable is
  kept ([`rewriting.md`](rewriting.md)); an incremental save keeps
  every earlier byte, including removed annotations.
- **Signatures.** Nothing verifies a signature; the policy only refuses
  changes that would break one
  ([`editing-incremental.md`](editing-incremental.md)).
