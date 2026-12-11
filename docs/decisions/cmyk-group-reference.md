# Decision — the reference for DeviceCMYK group blending (`cmyk-group-v1`)

Status: accepted (frozen 2026-11-29, before any candidate's corpus
results were measured under it; scope rules revised the same day after
independent review — `scope_rules` 3, see "Revisions" below). The
procedure is in
[`../compat-evaluation.md`](../compat-evaluation.md) § 3, "DeviceCMYK
group colour space".

## Why

The corpus gate compares every page with Poppler (`pdftoppm`, Splash).
On pages that blend inside a DeviceCMYK transparency group it cannot
tell right from wrong:

- Poppler 26.10 composites every group in RGB, whatever its `/CS`;
- its DeviceCMYK → RGB conversion is not the one of ISO 32000-2
  §10.4.2.5 (`R = 1 − min(1, C + K)`).

Measured on the synthetic probes below, Poppler matches neither the
DeviceCMYK-blended nor the RGB-blended expectation on any of them. A
renderer that starts honouring `/CS` (ISO 32000-2 §11.3.4, §11.4.7,
§11.6.6) therefore *loses* similarity to Poppler there, and one that
ignores `/CS` keeps it.

## The reference

MuPDF (`mutool draw`) with ICC colour management off (`-N`), RGB
output. It blends in the group's colour space and converts by
§10.4.2.5. That is not taken on trust: before each use the policy
stage renders the synthetic probes and requires every sample within
6 levels of the colour computed from the specification
(`scripts/cmyk_group_spec.py`, independent of kasane):

- containers: the page group and an isolated form group with `/CS
  /DeviceCMYK` (DeviceCMYK blending expected), and the near misses — a
  page group and a form group with `/CS /DeviceRGB`, a non-isolated
  group with `/CS /DeviceCMYK` (RGB blending expected);
- sources: DeviceCMYK fills in the 12 separable blend modes; axial,
  radial and mesh (types 4 and 7) shadings, process-colourant DeviceN
  (all four, and Cyan + Black) and Separation fills (each colourant),
  DeviceGray fills, images, coloured tiling patterns and luminosity soft
  masks (constant grey, isolated or not, with `/BC [0]` outside a partial mask, and painted in DeviceCMYK) in
  Normal, Multiply, Screen and Difference; opacity 1 and 0.6; colours
  with C + K ≤ 1 and > 1 — 2,960 probes.

MuPDF 1.28.6 meets it (largest error 6, ColorDodge on 8-bit inputs).
MuPDF 1.23.10 (Ubuntu 24.04) does not (69 of the first 1,840 probes,
up to 42 levels): there the policy judges nothing, which is what the
check is for.
With ICC on, it matches neither expectation on any probe, so the
policy pins `-N`. MuPDF without ICC is *not* a general truth: it is the
reference only where it was checked, and only inside the scope.

Where the probes showed MuPDF departing from the specification, the
condition is out of scope (not "close enough"):

| condition | MuPDF 1.28 | scope |
|---|---|---|
| spot colourants (Separation / DeviceN naming another colourant) | kept apart | out: §11.7.3 allows either behaviour |
| a process colourant named in Separation / DeviceN with a tint transform that does not send it to its own component | painted directly | out |
| an image with `/SMask` under a constant alpha below 1 | alpha 0.4 for 0.6 × 0.5 | out (any image soft mask) |
| a mesh shading painted by `sh` under a blend mode other than Normal | blends outside the mesh too | out |

## Scope

By the file's structure and its content operators only — never its
name, its hash, a page list, or any render (`scripts/cmyk_group_scope.py`).
A page is in scope when:

1. it paints into a DeviceCMYK blending space: the page group, or an
   isolated, non-knockout form group, `/S /Transparency`, `/CS
   /DeviceCMYK` (Table 145 of ISO 32000-2, Table 147 of ISO 32000-1);
2. transparency is painted inside it (a blend mode other than Normal or
   Compatible, an alpha constant below 1, a soft mask, an image soft
   mask);
3. every colour painted *on the page* — inside the group or not,
   soft-mask content included, since the policy judges the whole page
   against the reference — is one the reference was checked on:
   DeviceCMYK, DeviceGray, process Separation / DeviceN (Cyan, Magenta,
   Yellow, Black) with a DeviceCMYK alternate and a tint transform
   sending each colourant to its own component (Type 2 and 4 functions
   evaluated on a grid; others are not checked, so out);
4. soft masks are luminosity masks with a DeviceGray, non-knockout
   group that does not blend, no /TR, and /BC absent or its default [0];
5. no knockout group, no isolated group of another colour space, and no
   page group of a space other than DeviceCMYK or DeviceRGB, anywhere on
   the page.

Out: DeviceRGB (inside a group it reaches CMYK through
installation-dependent black generation and undercolour removal,
§10.4.2.4 — no single expected colour; outside, it was not probed),
CIE-based, Indexed and Default spaces, the `/None` colourant, transfer
functions, overprint (device-dependent, §11.7.4), other soft-mask
parameters, nested groups of another space, knockout groups, CMYK
groups blending inside a soft mask, names that resolve to nothing, and
the conditions of the table above. Undetermined: qpdf cannot read the
file, a stream it cannot decode, an inline image whose data length
cannot be known (filtered) or that does not end where its length says,
a page count other than the run's, a budget exceeded. A page's
`/Contents` streams are read as one (§7.8.2); names are read decoded
(§7.3.5); a form without resources is read once per resources it
inherits.

On the corpus (511 files) one page is in scope: `issue13520` page 1.

## What the policy changes, and what it does not

On a page in scope, and only when the policy measurement of the run
and the policy baseline are both valid (same policy id and settings,
same OS, architecture, MuPDF, qpdf, Pillow and features, reference check
passed, same input SHA-256), the page SSIM and content SSIM rules
against Poppler are replaced by:

- kasane and the reference at 300 dpi, RGB, box-downsampled to the
  72 dpi grid, compared in grey and in R, G and B separately (`dpx`:
  share of pixels differing by more than 48; `mad`: mean absolute
  difference);
- a regression when any channel's `dpx` grows by more than 0.002 or its
  `mad` by more than 0.5 — the thresholds the gate already uses for an
  open page's difference from a witness. No threshold is new or
  changed; four channels instead of one only adds checks.

The old rule's result is still computed and printed (`old rule,
superseded by cmyk-group-v1`). Everything else is unchanged on every
page: stage, round-trip and crash rules, the quality gate, text F1, the
witnesses and the 0.95 attribution threshold (an in-scope page below it
is judged by the witness rules as before), reviewed differences,
`update-baseline` (it still decides on the original rule), the
redaction corpus, security and budgets.

## Failure handling

Never a pass:

- an in-scope page the run did not measure (kasane or the reference
  failed, timed out, drew nothing, sizes differ): a regression;
- a reference that fails its probe check: a regression, and nothing in
  scope is judged;
- a page in the policy baseline's scope that the run classifies
  otherwise for the same input: a regression;
- with `--require-same-env` (the nightly, `release-verify`'s strict
  check): a policy baseline without a run measurement, or an
  environment other than the baseline's: a regression.

An undetermined page, a page in scope without a policy baseline entry,
another input, or a check without a policy baseline: the old rule
applies, with a note.

## Baselines

Per platform (`compat/baselines/cmyk-policy-<os>-<arch>.json`),
measured on product code before the first change it judges (that of
`199d5dc`), by `compat-cmyk-policy.py` and `ci-regression.py
cmyk-policy-baseline` — never from a candidate's output. The Poppler
baselines are not changed by the policy.

## Limits

- One reference: a defect MuPDF shares with kasane inside the scope is
  invisible here, as with every witness.
- The probes check colour handling at sample points; shading geometry,
  anti-aliasing and soft-mask content are not compared with an
  expectation. Their differences show in the page measures of both the
  baseline and the run alike.
- Pages that blend in DeviceCMYK with any excluded condition keep the
  Poppler rule, which cannot judge them.
- `mad` and `dpx` are page averages: a small wrong region can stay
  within the thresholds (as for the witnesses).

## Revisions

### 2026-11-29, `scope_rules` 2

The independent review of the first version found pages that blend
unchecked colours inside a DeviceCMYK group and were still classified in
scope (operands split across `/Contents` streams, `#xx`-escaped names,
a scan cache keyed without the inherited resources, an inline image
whose data contains ` EI`, the `/None` colourant, overprint), content
outside a form group that the page-wide judgement relied on unchecked,
soft-mask parameters that were not probed, a Type 4 tint transform
checked on too few points, and two smaller gaps (the Type 3 scan
ignoring the blend state; exit status 1 for a failed reference check).
All are fixed as above; probes were added for each process Separation,
a two-colourant DeviceN, a soft mask painted in DeviceCMYK and one with
`/BC [0]`. Every change narrows the scope except one: `/BC [0]` is
accepted as equal to an absent `/BC`, its default (Table 144) — this
was decided after seeing that the corpus page in scope has that mask
and would otherwise leave the scope; the equivalence is the
specification's, and a probe checks the reference on it. The corpus
pages in scope are the same (`issue13520` page 1) under both versions.

### 2026-11-29, `scope_rules` 3

The second review round found that knockout groups, isolated groups of
another colour space and page groups of another space were only taken
out inside a DeviceCMYK group, although the page is judged whole;
blending inside a soft mask's group and a shading pattern's soft mask
were accepted unprobed; and the `/BC [0]` probe never reached a sample.
All now narrow the scope; the `/BC` probes use a mask group covering
part of the page (`/BC [1]` is drawn as a near miss, not held to the
check), and a probe with a non-isolated mask group checks that it
composites like an isolated one when nothing blends inside it. That
last acceptance (a mask group's `/I` does not take a page out) was
again decided knowing that the corpus page in scope has non-isolated
mask groups; it rests on compositing being the same for Normal over an
opaque backdrop, and on the probe. The corpus pages in scope are
unchanged.

## Where the policy is checked (2026-11-30)

- **Every pull request and push** (pr.yml job `cmyk-policy`, required
  by `gate`): a container of `ubuntu:26.04` pinned by digest; apt
  reads the Ubuntu archive as of a pinned snapshot (snapshot.ubuntu.com),
  so the base tools and every library are those of that moment; MuPDF
  1.27.0 and its library, qpdf and Pillow pinned by version and `.deb`
  SHA-256, and every other `.deb` their installation downloads (the
  closure) by SHA-256 (`compat/cmyk-policy-reference.json`,
  `scripts/ci-reference-pins.py` — a package, a closure `.deb` or a
  `mutool -v` that is not the pinned one fails). Not pinned:
  ca-certificates and its dependency openssl (installed first from the
  current archive, to reach the HTTPS snapshot service), the Rust toolchain (by action SHA) and
  the runner. When snapshot.ubuntu.com fails to answer, the job reads a
  copy of what an earlier run on main read from it
  (`scripts/ci-snapshot-mirror.py`, `scripts/ci-snapshot-apt.sh`;
  actions/cache, saved from main only, one per pins file and workflow):
  the snapshot's signed InRelease files, its package indexes and the
  `.deb`s, read through apt's `copy:` method with the image's own
  sources and keyring, so apt checks Ubuntu's signature, each index and
  each `.deb` as it does for the service; the snapshot service is not
  contacted, and ca-certificates comes from the snapshot then. The
  copy's InRelease files must be the snapshot's, by the SHA-256s
  recorded in `compat/cmyk-policy-snapshot-inrelease.sha256` (fetched
  twice from the service, Ubuntu's signature checked with the image's
  keyring), so a copy cannot carry another date's archive.
  `ci-reference-pins.py` accepts only that copy of the pinned snapshot
  (every index a trusted `copy:` of it) besides `APT::Snapshot`, and
  checks the pins and the closure the same way. A copy that fails any
  of this, or lacks a pinned package, is dropped and the service read
  once; the step's log says which was read. A run writes and saves a
  copy only when it holds those InRelease files and every pinned and
  closure `.deb`; otherwise it warns and goes on. A saved copy is never
  replaced (actions/cache): to drop one, delete it
  (`gh cache delete KEY`) or change a file of its key. To re-record the pins: change the versions or the
  snapshot, run the job, and copy the `pin:` and `closure:` lines it
  prints (a new snapshot also needs its InRelease SHA-256s, checked with
  `gpgv` against the image's keyring). `scripts/ci-cmyk-policy.py` runs the probe check,
  classifies public synthetic pages built to be in the scope (24), near
  misses (10) and excluded conditions (3), and checks that the scope
  found is the one planned; it measures the in-scope pages (the policy's
  measures) and the near misses against the reference and holds each to
  `compat/baselines/cmyk-policy-synthetic.json` with the gate's open-page
  growth thresholds. A probe failure, another MuPDF, a planned page not
  judged, a not-comparable page, a missing baseline or a regression
  fails the job; no other reference is ever substituted.
  `summary.json` (artifact `cmyk-policy`) records the probe check and
  the counts: planned, found in scope, judged, near misses judged, left
  to the old rule, excluded, not comparable.
- **The Full Gate's `renderers-linux`** (ubuntu-24.04, MuPDF 1.23.10)
  asserts that this MuPDF *fails* the probe check (the recorded
  outcome): there the policy judges nothing.
- **The nightly** (ubuntu-26.04, the archive's MuPDF) and
  **release-verify** (the workstation's MuPDF) run the policy on the
  corpus, each against its own platform baseline.
