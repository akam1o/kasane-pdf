# What the writers guarantee

kasane-pdf writes a PDF in three ways. This page states, for each, what
the output is guaranteed to keep, what the writer checks before it
writes, what it does not check, and when it refuses. A guarantee is
listed only when a test asserts it; the test is named.

| Writer | Output | Used by |
|---|---|---|
| `rewrite(&Document)` | one new revision: the objects reachable from `/Root` and `/Info`, renumbered 1..N, classic xref | — |
| `Edit::rewrite()` | the same, with the session's changes in place of the objects they replace | annotation and form edits, the content editors (text, image, region), `redact` |
| `Edit::save_incremental()` | the input bytes unchanged, followed by a new revision with the changed and new objects (§7.5.6) | annotation, form and metadata edits |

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

| Guarantee | `rewrite` | `Edit::rewrite` | `save_incremental` | Tests |
|---|---|---|---|---|
| the output parses in strict mode | ✅ | ✅ | ✅ | `fuzz/fuzz_targets/rewrite_graph.rs`, `tests/edit_model.rs` |
| no reference in the output is dangling | ✅ | ✅ | — ¹ | `rewrite_graph`, `tests/edit_model.rs` |
| everything the edit did not change has the same meaning | ✅ (nothing changes) | ✅ | ✅ ¹ | `rewrite_graph`, `tests/edit_model.rs` |
| a reference to an undefined object stays null; it never comes to name an object the edit made | ✅ | ✅ | ✅ for every object the session read ¹ | `tests/edit_undefined_refs.rs`, `tests/edit_model.rs` |
| each page keeps its annotations, unchanged and in order; added annotations follow them | ✅ | ✅ | ✅ | `tests/edit_model.rs` |
| the input bytes are a prefix of the output | — | — | ✅ | `tests/incremental_save.rs`, `tests/edit_model.rs` |
| the same input and edits give the same bytes | ✅ | ✅ | ✅ (after 0.14.0) | `tests/rewrite_roundtrip.rs::rewrite_is_deterministic`, `tests/incremental_save.rs::the_same_edit_gives_the_same_bytes`, `tests/edit_model.rs` |
| `/Info` set with `Edit::set_info` is the output's `/Info` | — | — | ✅ | `tests/incremental_save.rs`, `tests/edit_model.rs` |

`tests/edit_model.rs` generates documents with shared resources and
forms, pages in a random `/Kids` order, object numbers with gaps,
existing annotations (direct and indirect `/Annots`), reference chains
(through object streams too), references to undefined numbers, free
entries and other generations, with a classic or a cross-reference
stream; it adds squares to some pages and sets `/Info`, then checks the
rows above for both edit writers (300 seeds in the suite;
`KASANE_EDIT_MODEL_SEEDS` for more). Restoring the number allocation of
0.13.2 makes it fail.

¹ **What an incremental save does not read it does not check.** The
appended revision holds only the changed and new objects; every other
object stays in the input bytes as it was, and is not read. An
undefined reference in such an object to a number at or above the
input's `/Size` names the new revision's object of that number, as it
would after any incremental update (§7.5.6). A file that refers to
numbers it has not yet defined is unusual (the input does not define
them, and `/Size` says it has none); use `Edit::rewrite()` when that
must be excluded. `tests/edit_undefined_refs.rs` pins this behaviour;
the model test excludes it by construction.

## Refused, before anything is written

| Condition | Writers | Error |
|---|---|---|
| encrypted input (opened with its password) | all | `Unsupported` — the writers do not encrypt, and saving would drop or break the encryption |
| a signature the change would break (§12.8) | `rewrite`, `Edit::rewrite`: any signature; `save_incremental`: a change the signature's permissions do not allow | `Error::SignaturePolicy` |
| a recovered document (`from_bytes_recovering`) | `save_incremental` | `Unsupported` — `/Prev` would point at damage |
| a changed object refers to an object of another generation | `save_incremental` | `Unsupported` — the serialiser writes generation 0 |
| an undefined reference read only after the edit gave out its number | `Edit::rewrite`, `save_incremental` | `Unsupported` |
| a defined object that cannot be read (damaged body, missing object-stream member, reference cycle, a limit) | `rewrite`, `Edit::rewrite` | the read error |
| structures outside the profile (`/RichMedia`, `/AA`, JavaScript, malformed `/OCProperties`, an XFA packet that cannot be checked, an unknown PDF version) | `rewrite`, `Edit::rewrite` | `Unsupported` |

A refusal writes nothing; there is no partial output.

## Not guaranteed

- **Rendering equivalence.** The writers keep the object graph; they do
  not interpret it. An edit that changes content (the content editors,
  `redact`) has its own checks, described on its page.
- **Unread objects in an incremental save** — see ¹ above.
- **Removal.** Neither writer is a sanitizer: everything reachable is
  kept ([`rewriting.md`](rewriting.md)); an incremental save keeps
  every earlier byte, including removed annotations.
- **Signatures.** Nothing verifies a signature; the policy only refuses
  changes that would break one
  ([`editing-incremental.md`](editing-incremental.md)).
