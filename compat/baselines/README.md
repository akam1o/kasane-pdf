# Committed compatibility baselines

Aggregates only — never PDFs, images or logs. Produced by
`scripts/ci-regression.py summarize` from a runner report and checked
by `scripts/ci-regression.py check` (pull requests: the fixtures
smoke run; nightly: the full corpus).

| file | source run | population |
|---|---|---|
| `fixtures-smoke.json` | `kasane-compat run --corpus tests/fixtures --mode smoke --with-poppler` | the 66 deterministic fixtures under `tests/fixtures/` |
| `corpus-full.json` | the nightly job: runner built with `--features cjk-fallback` on ubuntu-latest, `kasane-compat run --corpus compat/corpus --mode full --with-poppler --dpi 96 --timeout-secs 20`, Poppler's reference E2 | the 636-file real-world corpus (`compat/manifest.yaml`) |
| `cmyk-policy-macos-27-arm64.json` | `scripts/compat-cmyk-policy.py` on release-verify's macOS 27 arm64 run of `199d5dc` (its runner report `rv-J1`, the CLI built from `199d5dc` with `cjk-fallback`, MuPDF 1.28.6, qpdf 12.4.2), then `ci-regression.py cmyk-policy-baseline`: the DeviceCMYK group policy `cmyk-group-v1` (docs/decisions/cmyk-group-reference.md) — the pages in its scope and their measures against MuPDF without ICC | the corpus pages in the policy's scope (1) |
| `cmyk-policy-synthetic.json` | pr.yml job `cmyk-policy` (`scripts/ci-cmyk-policy.py --write-baseline`), run 46325633255 on branch `ci/cmyk-policy-reference-job` at `fddc35a` — the product of main `af6a629` — in the pinned image with MuPDF 1.27.0 (compat/cmyk-policy-reference.json) | the public synthetic pages of `ci-cmyk-policy.py` (34 measured: 24 in the policy's scope, 10 near misses) |
| `cmyk-policy-linux-ubuntu-26.04-x86_64.json` | the same on Linux: the nightly's `compat-cmyk-policy.py` output (artifact `compat-full-report`, run 46268734609, dispatched on `570db99` — the product of `199d5dc` with this policy's evaluator; MuPDF 1.27.0, qpdf 12.3.2, Pillow 12.1.1), then `ci-regression.py cmyk-policy-baseline` | the same pages (1) |
| `corpus-full-darwin-arm64-macos27.json` | the same run on macOS 27 arm64 (Homebrew Poppler and MuPDF) with E2, and the second witness: release-verify's strict comparison on a macOS 27 machine. macOS 27 is the reference macOS; on another macOS release, which has no baseline, release-verify makes no strict comparison (`strict: incomparable`) | the same corpus |

**Tranche 1 (574 files).** `corpus-full.json` and
`corpus-full-darwin-arm64-macos27.json` were extended with the records
of the 63 files added in tranche 1, from the nightly run 49126136050 on
branch `corpus/tranche-1` (Linux) and release-verify's run of `1ccb4f4`
with the E2 reference (macOS 27): `update-baseline --accept-regressions`
(the new files' pages below the threshold are new, not regressions),
then the 511 existing records restored from the previous baseline, so
only records were added. The `aggregate` (stage counts, `by_config`,
attribution) and `meta` are the new run's, of all 574 files: they are
not recomputed from the kept records, which differ from that run on 16
files (`ci-regression.py check` reads `files` and `meta`, release-verify
only `aggregate.files`). Each was then checked with `ci-regression.py check
--require-same-env` against its run, as the nightly and release-verify
check it: no regressions.

**macOS 26 baseline removed.** `corpus-full-darwin-arm64.json`, the
macOS 26 baseline of the 511 files (from `ff21992`), was not re-measured
for tranche 1 and is removed, with its two entries in
`compat/reviewed-differences.json`: macOS 27 is the reference macOS.
`release-verify.py` takes only the running release's baseline on macOS
(`corpus-full-darwin-arm64-macos<major>.json`), never the platform's
generic name.

**After the tranche-1 fixes (`5678fdf`).** Both were then replaced
whole (`update-baseline --write`) from the runs of main at `5678fdf`:
the nightly 49185845483 (Linux) and release-verify's run with E2 on
macOS 27. Changes: 21 files' rewrite, 8 render and 3 text from
unsupported to pass, 5 more stages from error to pass, and
`pdfium-bad_page_type`'s 3 skipped stages passing; 10 pages' SSIM higher; first attributions
of pages the earlier runs did not sample. Accepted with
`--accept-unverified --accept-regressions`: the pages first measured
below the threshold, all three files' first renders (they were
`render unsupported`), drawn identically on both platforms:
`en-b-ntrs-20230012568` p. 30, a three-way disagreement (kasane-pdf is
closer to Poppler than the references to each other); `en-c-opm-sf2823`
pp. 1–2 and `en-b-eia-steo-full` p. 28 (CMYK JPEG images), where
Poppler and MuPDF 1.28 agree against kasane-pdf (MuPDF 1.27 sides with
kasane-pdf) — the documented naive DeviceCMYK → RGB conversion, kept by
decision (a known difference, `docs/limitations.md`); and `issue13520`'s SSIM under the old CMYK rule, which
`cmyk-group-v1` supersedes (it improved under that rule). Each passes
`ci-regression.py check --require-same-env` against its run.

**After the annotation and JPEG fixes (`ed6795e`).** Both were
replaced whole (`update-baseline --write`) from the runs of main at
`ed6795e`: the nightly 50571251215 (Linux) and release-verify's run
with E2 on macOS 27. Changes, the same on both: 2 files' render from
unsupported to pass (#153, #156), 3 files' render and one's text from
error to pass (the recovery rules), one more file rendering in recovery
mode only (not counted; its recovery notes and warnings recorded),
first attributions of 3 pages of a file that renders for the first time
(below the threshold, the references disagreeing), and one report-only
`colour_tile` finding on it (a three-way disagreement). On Linux only,
the carry full round trip is 504 (503): one file's round-trip render
finished inside the 120 s budget this time (timing). No regressions, so
no acceptance flags. Each passes `ci-regression.py check
--require-same-env` against its run.

**After R12 and the runner's recovery retry (`53a65dc`).** Both were
replaced whole from the runs of `53a65dc` (main `d937f82` with the
runner change): the nightly 50644514975 (Linux) and release-verify's
run with E2 on macOS 27. The runner now retries a render refused as
unsupported on a recovery-mode document too. Changes, the same on both:
the 9 unsupported files get a recovered-render record — `issue15557`
passes (R12; its recovery note and warning recorded, not counted), the
other 8 are unsupported there too. On Linux only, the full round trip
is 495 and the carry one 503 (496, 504): one file's round-trip render
took just over the 120 s budget (timing; main's nightly at `d937f82`
measured the same). No regressions, so no acceptance flags. Each passes
`ci-regression.py check --require-same-env` against its run.

**Tranche 2 (636 files).** Both were extended with the records of the
62 files added in tranche 2, from the nightly 50711255790 on branch
`corpus/tranche-2` at `2b413d0` (Linux) and release-verify's run of
`e11f79d` (main `c9130b2` with the manifest change) with the E2
reference (macOS 27). That run stopped at the file count
(`incomparable`: 636 files against a 574-file baseline), so its
environment, attribution and CMYK policy steps were run by hand on the
same checkout as `release-verify.py` runs them, the attribution with
`--max-pages-total 2000` (1 346 pages; the default was 1000).
`update-baseline --write --accept-regressions`: the pages it reports
(85 on macOS, 82 on Linux) are all on the new files, pages below the
threshold measured for the first time. No record of the 574 files
changed on macOS; on Linux one did, `en-a-ia-canadiantwilight00trotuoft`,
whose round-trip render finished inside the 120 s budget this time
(timing), and its previous record was restored, so only records were
added. The `aggregate` and `meta` are the new runs', of all 636 files
(on Linux the full round trip is 546, counting that file). Each passes
`ci-regression.py check --require-same-env` against its run.

**After the JPX `/Indexed` and optional content `/Type` fixes.** Both
were replaced whole (`update-baseline --write`) from release-verify's
run of `e983f10` with E2 on macOS 27 and the nightly 50737648991 at
`8095b3a` (the same code with its review changes; Linux). Changes, the
same on both: 3 files' render and 3 files' rewrite from error to pass,
and first attributions of the pages of the files that render for the
first time. Accepted with `--accept-regressions`: those pages below the
threshold, measured for the first time (6 reported on macOS, 5 on Linux;
one is `not_comparable`, its 300 dpi render over
`max_render_buffer_bytes`). On macOS the full round trip is 548 (547).
The redaction corpus projection of `8095b3a` equals `e983f10`'s but for
timings. No other record changed. Each passes `ci-regression.py check
--require-same-env` against its run.

**After the path segment fix.** A segment after `h` or `re` is drawn
from the closed subpath's start. Both were replaced whole
(`update-baseline --write`) from release-verify's run of `d6669d3` with
E2 on macOS 27 and the nightly 52232291059 at the same commit (Linux).
One record changed, the same on both: `transparency-usgs-fs3020`,
render and text from error to pass. Accepted with
`--accept-regressions`: its page 2, below the threshold, measured for
the first time (the file's page 4, measured before, has the same
missing ink). No other record changed. Each passes `ci-regression.py
check --require-same-env` against its run.

## Updating a baseline

Only by a person, with a commit: `scripts/ci-regression.py
update-baseline RUN.json BASELINE --env ENV.json [--attribution
PAGES.json]` shows the diff (counts; `--ids` for a local review), and
`--write` writes it. Removals and accepted regressions need their own
flags. No workflow writes a baseline (`scripts/check-workflows.py`).
See [`docs/compat-evaluation.md`](../../docs/compat-evaluation.md) § 4.
A baseline that records numeric measures (per-page SSIM, the second
witness) also records its environment, and is compared numerically
only with runs of that environment.

Both corpus baselines now come from A — the product of `f6ddcdd`
(before Kasane Courier) — measured with the reference E2
(docs/courier-reference.md § E2): `corpus-full.json` from the nightly's
x86_64 run 44943629308 (branch `eval/e2-a`, commit `ff21992`: that
product with the E2 harness), identical to its E1 predecessor but the
environment; `corpus-full-darwin-arm64.json` (removed since, see above) from the same commit run
on macOS 26 arm64 (Poppler 26.10.0, MuPDF 1.28.6, E2 built there from the
same lock), which a second run with E2 in another directory matches
strictly. `corpus-full-darwin-arm64-macos27.json` is that commit
measured on macOS 27 arm64 (same Poppler, MuPDF, qpdf and E2 lock; E2's
fingerprint identical): its records of all 511 files and its aggregate
are the macOS 26 baseline's, its environment differs in `os` only
(`update-baseline`: "environment change: os, no file changes"). The OS
is part of a baseline's environment, so `--require-same-env` compares a
macOS 27 run with the macOS 26 baseline skips the numeric comparison and
fails under `--require-same-env`; `release-verify.py`
takes the baseline of the running macOS release
(`corpus-full-<platform>-macos<major>.json`).
Re-measure: dispatch the nightly on such a branch,
then `update-baseline` from its artifacts; on macOS, the steps of
`release-verify.py`'s strict check run by hand with that commit.

Earlier: `corpus-full.json` (v0.11.0 Phase 1) was armed from the
nightly run on the Phase 1 branch (commit `ae88f27`, Linux, Poppler
26.01.0, MuPDF 1.27.0, `cjk-fallback`). Stage classes are those of the
`e7d52aa` nightly; it adds the environment, per-page SSIM and the
second-witness agreement (docs/compatibility-report.md § 11).

## How to read the fixtures smoke result

The fixtures are not a compatibility population: most are built to
exercise one refusal path. A verdict other than `pass` is therefore
usually the *expected* outcome, and the regression check only fails
when a file gets **worse** than the baseline (a stage that was `pass`
and no longer is, a round-trip check that was PASS and is now FAIL,
any crash or timeout). Classification of the current baseline:

| class | files | meaning |
|---|---|---|
| PASS | 47 | well-formed fixture; every stage passes (`hybrid` since the cross-reference fix: its table and its own `/XRefStm` disagree about the page, and the table — searched first, ISO 32000-2 §7.5.8.4 — names it) |
| Expected rejection | 14 | the fixture is deliberately malformed or uses a feature outside the contract, and the engine refuses it with the typed error its test asserts: `bad_offset`, `cyclic_pages`, `missing_ref`, `truncated`, `xref_stream_bad_type`, `encrypted`, `content_ops`, `contents_array`, `flate_bad_data`, `flate_contents`, `flate_predictor`, `text_missing_font_ref`, `text_no_font_tj`, `xobject_form_self_recursive`, `xobject_missing` (render) |
| Unsupported by design | 5 | a valid construct the renderer refuses rather than approximates: `flate_predictor_bad` (`/Predictor 16`), `render_annot` (annotation without appearance, subtype outside the synthesised set), `unsupported_filter` (`/JPXDecode` on a content stream), `xobject_unknown_subtype` (`/PS`) — plus `encrypted` counted above |
| Known limitation | 1 | `xref_stream_bad_type`: the strict parser refuses the file (expected), the recovery parser reads it, and the *rewrite of the recovered document* draws one qpdf warning (`Resources is missing or invalid; repairing`) that the original does not draw because qpdf cannot read the original's page tree at all. Round-trip `external_no_new` is FAIL for this file in the baseline; it is a property of repairing a broken input, not of the rewriter, and it is tracked here so the regression check keeps flagging any *new* file that behaves this way |
| Unexpected failure | 0 | — |

## Notes on the full-corpus baseline

The baseline is taken from the nightly configuration itself
(`cjk-fallback` enabled, Linux), so it must be regenerated from a
nightly artifact — not from a default-feature local run — whenever
support changes: download `compat-full-report`, then
`python3 scripts/ci-regression.py summarize latest.json > compat/baselines/corpus-full.json`.
Linux and macOS results are identical for every file except the
effect of the feature flag (the first nightly run confirmed this) and
the witness — and, measured again for 0.5.0, our renders' ink on 47
pages of 19 files, by at most 0.064 % (anti-aliasing; the same pages in
0.4.0 and after the cross-reference fix).

The current `corpus-full.json` (2026-10-31) is the summary of the
first nightly on the quality-gate code (run 41193210017, commit
`cb6447f`: ubuntu-26.04, poppler-utils 26.01.0, qpdf 12.3.2, runner
with `cjk-fallback`). It replaced a provisional baseline from a local
run in the same configuration (macOS, Poppler 26.10.0). Before the
replacement every difference was traced: stage, round-trip check,
robustness and incremental classes are identical; our renders are
identical (ink of ours Linux / macOS = 1.00 on every page); all
differences are in the witness —

| difference | files | cause |
|---|---:|---|
| quality `ok` → `exempt:reference-blank` | 3 (9 pages) | Poppler 26.01 draws an empty page where 26.10 draws the content (embedded CID / CFF fonts); not reproduced locally (no container), so the defect inside Poppler is not identified |
| quality `ok` → `n/a` | 1 | Poppler 26.01 produced no reference for a JPX page |
| quality `ok` → `report:ink_ratio_band` | 1 | Poppler 26.01 draws thinner strokes on a vector-only form (ratio inside the enforced band) |
| `roundtrip_full` true → false | 1 | Poppler 26.01 renders a malformed original at another page size |

No enforced flag changed: the one flagged file (reviewed) is the same
with the same page.

Updated 2026-11-01 from nightly run 41230437264 (commit `41215fe`,
same environment) to add the semantic round trip per category and the
report-only rule set per file. Nothing else changed per file except two
quality classes `ok` → `report:…`, both witness defects reviewed side by
side: a CJK glyph of an embedded OpenType CFF font that Poppler does
not draw (Quartz and kasane-pdf do) — `displaced_ink`; and vertical CJK
text that Poppler 26.01 draws only partly (26.10 locally draws it like
kasane-pdf, whose render is identical on both platforms) —
`displaced_ink` and `content_ssim_shift`. Report-only findings never
fail; recording them lets `check` list *new* ones. Semantic round trip:
413 compared, 189 pass, 224 not applicable, 0 fail / unsupported /
error — identical to the macOS run. The exemptions cost the gate 9 of 848 pages on
Linux; they cannot hide a misrender on another page. Quality-gate
flags the baseline may hold are capped by `reviewed_known_flags` in
`compat/quality-gate.json`.
With the feature, `90ms_rksj_h_sample` (`expect: any`) is classified
`error` instead of `unsupported`: its predefined CMap now loads and
the strict parser then refuses the CIDFont for lacking the required
`/FontDescriptor` — the correct outcome for that sample, recorded
here so it does not read as a regression.

Regenerated for 0.2.1 from the nightly run on the release candidate.
The previous baseline predated the recovery work; against it the
nightly reported 16 stage changes as regressions, none of which lost a
pass: five files whose strict parse fails are now also taken through
render, text and rewrite on the recovered document, so those stages
moved from `skip` to `error` (with the reason recorded); an appearance
state that is not a stream is now a structural error rather than an
unsupported feature (the file renders in recovery mode); a form
nesting deeper than `max_xobject_depth` is now reported as the limit
error. In the same run 29 stages improved (parse 444 → 446, render
423 → 440, text 446 → 458; rewrite 413 and round trip 410 unchanged,
no crash or timeout).

Regenerated for 0.3.0 from the nightly run on the release candidate
(894a2eb). Four encrypted files now parse; the writers refuse
encrypted documents, so their rewrite stage moved from `skip` to
`unsupported` — reported by the check as a change, not a lost pass.
Aggregates: parse 446 → 449, render 440 → 444, text 458 → 462;
rewrite 413 and round trip 410 unchanged; no crash or timeout.

Numbers above refer to the baseline committed alongside this file;
update both when the fixtures or the engine change
(`python3 scripts/ci-regression.py summarize /tmp/smoke/latest.json > compat/baselines/fixtures-smoke.json`).

Updated 2026-11-01 from nightly run 41241175195 (commit `eb1a4a9`,
`/OCProperties` carried by the rewriter). Per file, exactly the 14
documents that were refused for `/OCProperties` changed: rewrite
`unsupported` → `pass`, round trip full, semantic round trip `pass`
(optional content included); 13 of them change verdict to `pass`
(full PASS 325 → 338), one keeps its verdict for an unrelated render
error. No page's pixels, text, quality class or report-only finding
changed; robustness 44/44, 0 crash / timeout.

Updated 2026-11-01 from nightly run 41254250037 (commit `b6f8aef`:
blend-mode page group, HardLight, Type 3 text state, stroked text,
exact tiling cell range, the CIEDE2000 colour rules). Per file:

- one `expect: any` document is now refused with `max_pattern_tiles`
  (render `pass` → `error`) — an intended refusal: it was drawn wrongly
  before (a Type 3 glyph's nested text moved the outer text; the
  stroke width was wrong); drawn correctly its glyph-space tiling
  pattern needs 4 866 cell executions (counted exactly) against the
  default 4 096. Verified independently (pattern space §8.7.2, cell
  range, the limit's unit = cell executions);
- six documents carry new report-only colour findings (a new
  measurement, not a change of output): DeviceCMYK conversion 1,
  Poppler differences 4 (zero-width function domain, out-of-range
  Indexed values, pattern phase on text, `/Interpolate`),
  rasterisation of 0.12-pt dotted strokes 1 — classified in
  `docs/plans/quality-gate.md` § Colour rules.

No other stage, verdict, text, round-trip or warning change; pixels
changed on 26 pages of 20 documents, all intended (blend-mode pages,
stroked text, the transparency group).

Updated 2026-11-01 from nightly run 41267856113 (commit `589dc83`:
text without ToUnicode, annotation text, the security fixes, and the
witness now installed with `poppler-data`). Per file, only quality
fields changed, all on the witness side (no page of ours changed):
three Japanese documents that Poppler 26.01 left blank without the CJK
data (exempt `reference-blank`) are now drawn and pass the gate
(content SSIM 0.95-0.99); on the vertical-writing document the
`displaced_ink` report (Poppler drawing only part of the text)
disappears, `content_ssim_shift` stays. With the same witness data the
text agreement is now identical on Linux and macOS (page-1 F1 >= 0.9
on 213 of 250 `expect: pass` documents with text; CJK 17 / 17).

Updated 2026-11-01 from nightly run 41315396310 (commit `984548b`:
the cross-reference precedence fix X1 and the v0.5.0 phase A runner;
same environment as the 0.4.0 nightly — ubuntu, Poppler 26.01.0 with
`poppler-data` 0.4.12, qpdf 12.3.2). Every per-file difference against
the previous baseline was classified before the update:

| difference | files | cause |
|---|---:|---|
| semantic round trip: five document-level categories recorded | 428 | new measurement (phase A); no earlier category changed on any file |
| `text_f1` / `text_f1_annots` recorded | 455 / 450 | new fields: page-1 F1 and the annotation F1, report only (`check` lists a drop ≥ 0.05, never fails on it) |
| rewrite `error` → `pass`, verdict → `pass`, round trip full, warning gone | 1 | X1: the objects its xref stream declares at generation 2 now resolve (it was refused as a dangling reference) — verified against qpdf |
| round trip `annotations` not applicable → pass | 1 | X1: the page and catalog of the newest revision are read (an older hybrid section's `/XRefStm` overrode them); the page's annotations are now visible — verified against qpdf |
| render approximate, quality `ok` → `n/a` (3 pages leave the exact-render gate), warning gone | 1 | X1: an appearance stream declared at generation 1 resolves; it uses a non-embedded font, drawn with its declared substitute, so the render is a reported approximation and the gate no longer judges it |

Aggregates: rewrite 427 → 428, round trip full 424 → 425, quality
pages 847 → 844; every other count unchanged; no enforced flag,
report-only finding, stage, verdict or round-trip check changed
otherwise. Robustness 44 / 44, crash / timeout 0. The fixtures smoke
baseline is regenerated from the pull-request run on the same commit
(41315385267): `hybrid` now passes every stage (parse, incremental
`error` / `skip` → `pass`; its page enters the exact-render gate,
`ok`), and the fields added since the smoke baseline was last written
(report-only rules, semantic categories, text F1) are recorded.


Updated 2026-11-02 from nightly run 41377950881 (commit `f921627`, the
merge of v0.5.0 phase B: W1 references to undefined objects, W3 XFA
carried; same environment as the previous update). Population unchanged
(511 files, 425 `expect: pass`). Compared file by file with the previous
nightly (41315396310): exactly 7 files changed, all in the rewrite
stage and its round trip; text, pixels, quality classes, report-only
findings, warnings, recovery, incremental and robustness are identical
on every file.

| difference | files | cause |
|---|---:|---|
| rewrite `error` → `pass`, verdict → `pass`, round trip full, semantic round trip pass | 4 | W1: the dangling reference is written as a reference to an indirect null |
| rewrite `error` → `pass`, round trip full, semantic not applicable; verdict stays `error` | 1 | W1; render and text still fail on a font resource that is not a dictionary |
| rewrite `error` → `pass` on the recovered document, semantic pass, `external_no_new` fails; verdict stays `error` (`expect: reject`) | 1 | W1 on a damaged file: qpdf warnings 9 → 0; Poppler, now able to read past the broken cross-reference table, reports the fonts that point at the 4 undefined objects |
| rewrite `error` → `unsupported` | 1 | W1 lifts the dangling reference; the next refusal is a `/Names /JavaScript` tree (D2) |

No change comes from W3 (the 30 XFA and usage-rights forms stay
refused for `/Perms /UR3` or a JavaScript tree) or from the XFA
signature check, and none is specific to Linux. The Linux / macOS
differences (109 render pages, text on 1 file, 1 full round trip) are
the same as before the merge. Aggregates: rewrite 365 → 370, Full PASS
339 → 343, graph round trip 428 → 434, full round trip 425 → 430;
semantic round trip 434 compared, 300 pass, 134 not applicable, 0 fail
/ unsupported / error; robustness 44 / 44, crash / timeout 0. The
fixtures smoke baseline is unchanged: the pull-request run on the same
commit (41377935675) summarises to it exactly.

Updated 2026-11-03 from nightly run 41480198364 (commit `9962fd0`, the
merge of v0.5.0 W2: PDF 2.0 documents are rewritten as 2.0, and the
runner reports four report-only PDF 2.0 semantic categories; same
environment: ubuntu x86_64, Poppler 26.01.0 with `poppler-data`
0.4.12, qpdf 12.3.2). Population unchanged (511 files, 425
`expect: pass`). Compared file by file with the previous nightly
(41400411935, commit `617444a`; the scheduled nightly 41433320638 on
the same commit is identical to it):

| difference | files | cause |
|---|---:|---|
| rewrite `unsupported` → `pass`, verdict → `pass`, round trip full, semantic pass in every category the document has | 2 | W2: the two documents that declare PDF 2.0, refused before for their version; qpdf exit 0, Poppler SSIM 1.0 |
| `semantic_report` recorded | 436 | new field: the report-only categories of every compared rewrite |

Every other field of every file is identical: stages, verdicts,
round-trip checks, the existing `semantic` map, text and annotation F1,
render values, quality classes, enforced flags and report-only
findings, warnings, recovery and incremental classes. Aggregates:
rewrite 370 → 372, Full PASS 343 → 345, `rewrite_pass` (graph round
trip) 434 → 436, full round trip 430 → 432; robustness 44 / 44, crash /
timeout 0.

Report-only semantic categories (not enforced; `check` lists a lost
pass for review):

| category | pass | fail | unsupported | error | not applicable |
|---|---:|---:|---:|---:|---:|
| version | 434 | 2 | 0 | 0 | 0 |
| page_metadata | 1 | 0 | 0 | 0 | 435 |
| associated_files | 2 | 0 | 0 | 0 | 434 |
| dparts | 0 | 0 | 0 | 0 | 436 |

The two `version` fails are recorded as fails, deliberately. Both
inputs declare 1.4 but carry `/OCProperties`, a 1.5 feature, and the
rewriter raises the output to 1.5 so that it declares what it contains.
The effective version changes, and the category reports that
(`plans/v0.5.0.md` §16 proposes classifying such a permitted
transformation separately before any of these categories is
enforced). The fixtures smoke baseline is regenerated from the
pull-request run on the same commit (41480171819; the previous one
came from 41377935675): it
differs only by the new `semantic_report` field (61 fixtures: version
pass, the other three not applicable).

Updated 2026-11-03 from nightly run 41571647011 (commit `67c01d9`, the
merge of v0.5.0 V4: the runner's strict action comparison, the
report-only `multimedia` and `signatures` categories, the
`transformed` class with the version rule T1, figures by rewrite
configuration; the library is unchanged; same environment). Population
unchanged. Compared field by field, every file, with the previous
nightly 41497592731 (commit `ad76fda`), which summarises exactly to the
previous baseline. Process ids in temporary file names and the output
directory were normalised.

| difference | files | cause |
|---|---:|---|
| `semantic_report.multimedia` recorded (not applicable) | 436 | new report-only category |
| `semantic_report.signatures` recorded (435 not applicable, 1 pass) | 436 | new report-only category |
| `semantic_report.version` `fail` → `transformed`, `semantic_rules` = T1 | 2 | the two inputs that declare 1.4 and carry `/OCProperties`; the rewriter raises them to 1.5, and T1 now accepts exactly that change |
| `rewrite_refusal` recorded (run report only) | 40 | new field: 27 signature, 8 script, 5 other unsupported |

Every other field of every file is identical:
- stages, verdicts and round-trip checks;
- the existing `semantic` map, with every category's class, items and
  notes (`outlines` lines change form, `{#n …}`, but no class or count
  changes);
- text and annotation F1;
- per-page render values, quality classes and findings;
- warnings, recovery and incremental classes.

Aggregates are unchanged:
- Parse 408, Render 380, Text 392, Rewrite 372;
- Full PASS 345 / 425;
- graph round trip 436, full round trip 432;
- semantic 302 pass, 134 not applicable;
- robustness 44 / 44, crash / timeout 0.

The summary adds `by_config` (only `default`, which reproduces these
figures; `transformed` 0 in the enforced map, never counted as pass) and
per-file `semantic_rules`.

The fixtures smoke baseline is regenerated from the pull-request run on
the same commit (41571589747). It differs only by the two new
report-only categories (61 fixtures, not applicable) and `by_config`.

With this update `check` lists a semantic move into `fail`, `error`
or `unsupported` from any recorded class, and a lost `transformed`.
Before, only a lost pass was listed, so once a baseline records
`not_applicable` a structure *added* by the rewrite would have gone
unlisted. It is still not enforced.

Updated 2026-11-03 from nightly run 41594088429 (commit `9ab94c1`: the
merge of v0.5.0 C1, `rewrite_with` and the executable-content policies;
the nightly now also runs `--rewrite-options carry`; same environment).
Compared field by field, every file:
- with nightly 41591924259 on the merge commit itself (`7eeb9ea`,
  default only): the default part is identical in every field, so adding
  `carry` changes nothing in the default;
- with nightly 41574125427 (`8ca5e00`, the previous baseline's source):

| difference | files | cause |
|---|---:|---|
| `policy_check` recorded (run report; summary `policy`) | 487 | new: on every strictly parsed file, `rewrite_with(default)` gives `rewrite`'s bytes or error (487 / 487); its report agrees with the runner's inventory (436 / 436 rewritten); its version change agrees with T1 (441 / 441) |
| `rewrite_options.carry` recorded (summary `options`, `by_config.carry`) | 487 | new configuration, its own namespace |
| `rewrite_refusal` `unsupported` → `encrypted` (run report only) | 4 | the four encrypted documents, now classified by `Error::refusal_reason`; their rewrite stage (`unsupported`, "writing an encrypted document") and verdict are unchanged |

Every other field of every file is identical:
- stages, verdicts and round-trip checks;
- every semantic class, items and notes;
- text and annotation F1, render values, quality, warnings, recovery and
  incremental classes.

Aggregates are unchanged:
- Parse 408, Render 380, Text 392, Rewrite 372;
- Full PASS 345 / 425;
- graph round trip 436, full round trip 432;
- semantic 302 pass, 134 not applicable, 0 fail;
- robustness 44 / 44, crash / timeout 0.

`by_config.carry`, measured on Linux (not enforced): rewrite 444 (+8),
Full PASS 351 (+6, all verified), graph round trip 444, full round trip
440, semantic pass 310, semantic fail 0, crash / timeout 0; the report
agrees with the runner's inventory on 444 / 444. The six gains:
- are the same documents as on macOS;
- each has full round trip, render and text equal, qpdf without errors
  or new warnings, and semantic `pass` (`doc_actions`, `javascript`,
  `outlines` each `pass` or n/a);
- have reports equal to the runner's inventory, item by item, with every
  output object resolved.

The two further rewrites (render unsupported; a recovered parse) are not
counted.

`check` now:
- enforces, per file and absolutely, the default's `policy` (identity,
  inventory agreement, version);
- lists a semantic category the run lacks;
- lists a configuration's lost Full PASS, rewrite or semantic pass,
  never enforced.

The fixtures smoke baseline is regenerated from the pull-request run on
the same commit (41594083810). It differs only by `policy` (61 fixtures,
all identical and in agreement) and the new `by_config` keys.
