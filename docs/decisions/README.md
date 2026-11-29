# Design decisions

One record per editing/diagnosis subsystem, kept so the *reason* for
each shape stays traceable to the change that introduced it. The
feature/contract lives in [`../features/`](../features/) — these files
are the *why*, not the *what*.

| File | Decision | Scope |
|---|---|---|
| [`diagnosis.md`](diagnosis.md) | `diagnose_redaction` / `preflight-redaction` | read-only preflight walker — why it is a separate `DiagWalker` and why it never returns a "safe" verdict |
| [`editing.md`](editing.md) | experimental scoped editing | text removal, image-region removal, region removal, JPEG decode, grid-aligned CTM, budgets, per-invocation cloning |
| [`audit.md`](audit.md) | `audit_residuals` | residual-information inventory — read-only, reports presence/location only |
| [`rewrite-policy.md`](rewrite-policy.md) | `rewrite_with` (planned, v0.5.0 phase C) | explicit policies for executable content (D2) and usage-rights removal (D1); why the default never changes, why removal is checked on the output |
| [`multi-page.md`](multi-page.md) | `remove_regions` | multi-page walk, inherited-`/Resources` materialisation, post-order strip decision |
| [`metadata.md`](metadata.md) | `remove_document_metadata` | `/Info`/`/Metadata`/`/PieceInfo`/`/MarkInfo`/`/Perms` removal |
| [`combined.md`](combined.md) | `remove_regions_and_document_metadata` | region removal + metadata strip in one atomic pass |
| [`cmyk-group-reference.md`](cmyk-group-reference.md) | corpus gate policy `cmyk-group-v1` | the reference for pages blending in a DeviceCMYK group — why Poppler cannot judge them, why MuPDF without ICC only where the probes checked it |
| [`history.md`](history.md) | development history | the step-by-step record of how the engine was built, kept for traceability; not a statement of current support |

New subsystem-scale design choices should be added as a new file here
and indexed — not folded back into a single monolithic design doc.
