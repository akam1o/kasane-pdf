# Courier reference environments (evaluation, not a gate)

The Courier substitute (Kasane Courier, #58, released in 0.12.0)
changes what kasane draws for non-embedded Courier and Courier New.
Whether that is "better" depends on what the reference draws for the
same fonts. When this evaluation was made, the nightly's Poppler drew
them with the runner's own fonts, Liberation Mono — the face #58
replaces (E0 below). This page separates the reference environment from
the implementation; the 2×2 and its results are that evaluation, made
before the nightly moved.

Today the nightly's quality comparison (the 511-file corpus, the second
witness and the strict check against `compat/baselines/corpus-full.json`)
uses E2, E1 isolated from the runner (*E2*, below; before it, E1:
*The nightly on E1*). The redaction corpus in the same
job, and the external-renderer and Courier redaction checks of the full
gate (`scripts/verify-renderers.py`, `scripts/verify-courier-redaction.py`),
keep the system's fonts. An output that embeds its fonts is read with
the embedded program, whatever the system's fonts; but where these
checks render an input, or an output that still has a non-embedded
font, with Poppler (the redaction corpus compares the input's and the
output's renders), those measurements depend on the system's fonts, and
their baselines (`compat/redaction/`, `compat/renderers/`) were made
with them.

## Environments

- **E0** — the nightly runner (`ubuntu-latest`, Ubuntu 26.04 x86_64)
  with the nightly's verifiers (`qpdf poppler-utils poppler-data
  python3-pip mupdf-tools python3-pil`): Poppler 26.01.0, MuPDF 1.27.0,
  fontconfig 2.17.1, FreeType 2.14.2, 53 font files (DejaVu, Lato,
  Liberation, Noto Color Emoji, Ubuntu console). fontconfig resolves
  Courier to Liberation Mono (its metric aliases), and the Courier New
  PostScript names Poppler asks for to DejaVu Sans Mono.
- **E1** — E0 with Poppler, and nothing else, resolving Courier and
  Courier New to **Nimbus Mono PS** (Regular, Bold, Italic, BoldItalic;
  URW base35, from the pinned `fonts-urw-base35 20200910-8build1`
  package — downloaded, checked by SHA-256 and unpacked into a directory,
  never installed): `scripts/courier-reference/setup-e1.sh` writes a
  `fonts.conf` (a private cache, that directory, a strong preference for
  Nimbus Mono PS for the family names Poppler asks for Courier and
  Courier New, tested before the system rules, then the system
  configuration) and wrappers running the Poppler tools with it. MuPDF
  (built-in Nimbus Mono PS) and pdf.js (its Foxit Fixed) are unchanged;
  kasane reads no fontconfig.

`probe.py` and `reference-diff.py` refuse to run when E0 would not be
the system's Poppler (E1's wrappers first on PATH, or FONTCONFIG_FILE
set); `run-2x2.sh` refuses a source tree with changes and records, per
cell, the implementation's and the harness's commits and E1's
configuration hashes. `courier-reference.yml` records both on the runner (`env.py`: packages,
every font file's SHA-256, E1's configuration and fonts) and runs
`probe.py`: for probe fonts — the four Courier styles, Courier New
names, Helvetica, Times, Arial, Times New Roman, Symbol, ZapfDingbats,
other fixed-pitch and proportional names — the file fontconfig gave
Poppler, read from its trace (not `fc-match`), and the pixels, in E0 and
E1. It fails unless Courier and Courier New, and only they, change, each
to its style's Nimbus Mono PS file, and E0's font list is untouched.

## The 2×2

| | E0 | E1 |
|---|---|---|
| **A** — main with #57, Liberation Mono for Courier | today's reference | the reference changed alone |
| **C** — #58, Kasane Courier | today's comparison | the implementation in the new reference |

Each cell is `scripts/courier-reference/run-2x2.sh`: the nightly's corpus
run (`--with-poppler --dpi 96 --timeout-secs 20 --mode full
--rewrite-options carry`) and second-witness step
(`compat-attribute.py`), with E1's Poppler first on PATH for those
processes only. `compare-2x2.py` gives the three deltas;
`reference-diff.py` renders every page with Poppler in E0 and E1 and
compares the pixels; `compare-synth.py` runs the synthetic cases
(`synth.py`) against the three references.

The cells were run in an Ubuntu 26.04 container with the runner's
packages and font files (identical SHA-256 to the runner's `env.py`
record, the same E1 configuration hash) on aarch64. That container
reproduces the nightly: A in E0 against the CI nightly of main — every
file's stage classes and text F1 identical, 1,033 of 1,148 strict-render
pages with identical SSIM and the rest within 0.0005, the second
witness's summary identical; C in E0 against #58's CI nightly — the
same; and against a baseline built from A/E0 in the same container,
C/E0 gives exactly the 21 regressions that nightly reported.

## Results (implementations `19a2d00` A, `2e3a518` C; harness `8c342cd`)

**Reference pixels, E0 → E1** (`reference-diff.py`, all 511 files):
Poppler draws every page of 487 files in both environments (1,777 pages,
their pdfinfo page counts reached, status 0) and no page of the other 24
in either, with the same status in both (14 exit 1, 8 exit 99, one
killed by a signal 9, one crashing with signal 11) — files the nightly
has no Poppler reference for either (none has an SSIM in the runner's
report); they are not compared, and not counted as such. Of the 1,777
pages, 11 of 6 files change: the 9 pages of the 5 files kasane draws
with its Courier substitute, and 2 pages of a file kasane rejects (no
render to compare). Every changed file lost a Liberation Mono or DejaVu
Sans Mono face for Nimbus Mono PS and gained no other font (fontconfig's
trace per file, not per page); the other 1,766 pages are pixel-identical.

| delta | pages SSIM better / worse / same | content SSIM better / worse | classes, text F1, crashes, timeouts, missing |
|---|---|---|---|
| A/E0 → A/E1 (reference) | 0 / 8 / 1140 (worse by 0.006–0.070, median 0.050) | 0 / 9 | none changed |
| A/E1 → C/E1 (implementation, new reference) | **8** / 0 / 1140 (better by 0.004–0.052, median 0.024) | **8** / 0 | none changed |
| A/E0 → C/E0 (implementation, today's reference) | 0 / 8 / 1140 (worse by 0.005–0.059, median 0.041) | 0 / 8 | none changed |

Second witness (pages below SSIM 0.95, re-checked at 72 and 300 dpi
against Poppler and MuPDF): E0 → E1 turns four pages of A from
`reference_three_way` to `kasane` (the references now agree; Liberation
Mono is the outlier); in E1, C turns two of them back to
`reference_three_way` and one page from `kasane` to
`reference_kasane_mupdf`. Against an E1 baseline built from A/E1, C/E1
has no regression and 8 improvements; against an E0 baseline built from
A/E0, C/E0 has today's 21.

Synthetic (25 cases, 96 and 150 dpi: 23 in Courier or Courier New and
two controls — another fixed-pitch font and Helvetica — that A and C
draw identically), C against A, SSIM of the text area, differences
within 0.001 counted as the same: MuPDF and pdf.js
better on 22–23 cases, worse on none, in both environments (their
references do not depend on E0/E1); Poppler worse on 23 in E0 and better
on 22 in E1, worse on one — an invalid-name case where the references
disagree with each other (−0.006 / −0.003; MuPDF better there).

## What it does not settle

- Nimbus Mono PS is one Courier clone, not Adobe's Courier; E1 measures
  agreement with it, as E0 measures agreement with Liberation Mono.
- The evaluation ran on aarch64 against an x86_64 runner; the
  reproduction above bounds the difference.

## The nightly on E1

The nightly's reference is E1. The environment fingerprint
(`scripts/compat_env.py`, docs/compat-evaluation.md § Environments)
includes the reference — profile, effective fontconfig configuration,
font files, fontconfig and FreeType versions — so an E0 run is never
compared with the E1 baseline as the same environment.

`compat/baselines/corpus-full.json` was measured again from the
nightly's x86_64 run of the implementation without Kasane Courier in E1
(run 44675455806, commit `f6ddcdd`). It differs from the E0 baseline in
what E1 changes, and nothing else:
- the environment (commit, reference);
- the 9 pages of the 5 Courier files: SSIM and content SSIM, all lower
  (kasane's current Courier substitute is closer to Liberation Mono
  than to Nimbus Mono PS);
- the second witness's Kasane–Poppler measures of the 4 such pages it
  had (MuPDF's unchanged), and one more page below 0.95 attributed
  (agreement *neither*).

The rejected file's 2 Poppler pages are in no baseline (kasane renders
none of it). The 24 files Poppler draws no page of in either environment
are compared in neither.

What bounds E1 and what does not:
- The wrappers clear `FONTCONFIG_PATH` and `FONTCONFIG_SYSROOT` and set
  `FONTCONFIG_FILE`; everything else (the system configuration E1
  includes, a user configuration it includes in turn, fontconfig's
  caches) is inherited. The fingerprint is taken with the same
  environment, so it covers what fontconfig then loads and lists, not
  what a different environment would.
- `reference-diff.py` attributes changes per file, by the faces Poppler
  reports: a changed file must lose a Courier substitute and only such
  faces, and gain Nimbus Mono PS and nothing else. That is evidence the
  change is Courier's, not a proof for every pixel of the file.

## E2: E1 isolated from the machine

E1 included the runner's `/etc/fonts/fonts.conf` — and through it the
per-user and local configuration (`50-user.conf`, `51-local.conf`) — and
shared fontconfig's caches, so a change on the machine could change the
reference. E2 has E1's fonts and rules and nothing of the machine's
fontconfig:
- `scripts/courier-reference/setup-e2.py` builds it from the packages
  `e2-inputs.json` pins (snapshot.ubuntu.com 2026-11-20:
  fontconfig-config, the six font packages of the runner, and
  fonts-urw-base35 for Nimbus Mono PS), each `.deb` and each file taken
  from it checked by SHA-256, read in Python (no dpkg: the same on
  macOS): the runner's 53 fonts and the four Nimbus Mono PS faces,
  fontconfig-config's configuration files but `50-user.conf` and
  `51-local.conf`, a `fonts.conf` naming only its own font directories,
  include and cache, E1's Courier rules first. The wrappers clear
  `FONTCONFIG_PATH`, `FONTCONFIG_SYSROOT` and the `XDG_*` variables and
  give the process an empty `HOME`. `e2-make-lock.py` writes the lock
  from an inventory of a reference machine. The nightly keeps the
  packages in actions/cache (`--debs`, saved from main only, one set
  per lock); a cached package that is not the lock's is discarded and
  downloaded again, and the downloads of one setup stop after 20 minutes
  (5 tries a file for a transient failure of the snapshot service).
- `isolation-probe.py` checks what Poppler does, not what the wrapper
  sets: every font it matches (FC_DEBUG) is E2's, Courier is E2's Nimbus
  Mono PS, nothing outside E2 is opened (strace, Linux), and
  fontconfig's enabled configuration and font list are E2's and exactly
  the lock's. fontconfig reads, whatever its configuration, its
  compiled-in template directory and what those templates include to
  describe them as not enabled (`fc-conflist`'s `-`): such reads are
  counted, not failures. The trace shows they are read, not that they are
  not applied: that is shown by behaviour — `isolation-test.py` puts
  rules there and E2 does not change — and by fontconfig's own list of
  what it applies (`+`), which must be E2's.
- `isolation-test.py` (`courier-reference.yml`, on a runner):
  another directory, cold and warm caches, a polluted user (`HOME`,
  `XDG_CONFIG_HOME`, `FONTCONFIG_PATH`, a font in `~/.fonts`), a
  polluted machine (`/etc/fonts/local.conf`, the template directory, a
  font in `/usr/share/fonts`, the shared caches rebuilt) change nothing
  of E2, while E0 and E1 change on the same machine (the positive
  controls); a font missing or of other content and a configuration
  file changed are detected (probe and fingerprint), a cached package
  that is not its lock's is not used (downloaded again; E2 the same) and
  a download that is not the lock's is refused (`setup-e2.py`'s tests).

Measured on the runner (x86_64), one harness (`dc0869e`), A = the
baseline's product (`f6ddcdd`, branch `eval/e2-a`, evaluation only), C =
`main`'s (Kasane Courier): A/E1 → A/E2 and C/E1 → C/E2 identical on all
1,148 strict-render pages, every file's classes, verdicts and text F1,
and the second witness's 153 pages; A/E2 → C/E2 the same 8 SSIM
improvements, none worse, as in E1. A/E1 on this harness equals the run
the E1 baseline came from (44675455806) on all 1,148 pages.
`corpus-full.json` was then measured again from A/E2 (run 44943629308,
`ff21992`; its measures identical to the first A/E2 run 44938439276):
only its environment changed (the reference, schema 2).

On macOS 26 arm64 (Homebrew Poppler 26.10.0, MuPDF 1.28.6) E2 is built
from the same lock; `corpus-full-darwin-arm64.json` is A measured there.
Against it: A again, with E2 in another directory, no regression; C
the same 8 SSIM improvements, none worse; C with the machine's fonts,
the Linux runs, an E2 with one font changed, an environment lacking a
fingerprint field — environment differs, a regression; a page made worse
— a regression. A macOS fingerprint is never a Linux one (OS, versions,
libraries by content). Only macOS 26 arm64 was measured: another macOS,
architecture or Homebrew build is another environment, without a
baseline. (Since then the reference macOS is 27:
`corpus-full-darwin-arm64-macos27.json`, the same measures with the OS
changed; the macOS 26 baseline is removed — compat/baselines/README.md.) E1 and E0 remain
for evaluation runs (`reference_profile`); their fingerprints differ from
the baseline's.

What E2 does not isolate: Poppler itself (its binary and libpoppler),
its FreeType and fontconfig libraries and their compiled-in defaults —
recorded by content in the fingerprint (schema 2), not pinned: another
build is another reference, never repaired — and anything a font
program needs that is not a font.

## A lost runner

Twice the nightly's runner was lost during the reference diff (run
44675455806 and 44837826657, attempt 1 each: "The hosted runner lost
communication with the server", 4–5 minutes into a step that takes
about 4.5 minutes; both re-runs passed). The cause is not known: nothing
the runner kept says what happened. What was measured since (511 files,
Poppler at 96 dpi, the container of the 2×2): Poppler writes at most
124 MB of pages for one file and 1.4 GB for the corpus, its processes
peak at about 1 GB; the script held both references' pages of a file in
memory (164 MB at its peak) — not enough, on its own, to take a 16 GB
runner, so no cause is claimed.

What changed is what a loss leaves behind and what it costs:
- the diff has its own jobs (`reference-diff`, `reference-diff-verdict`),
  beside the corpus job, whose reports no longer wait on it;
- 4 shards on 4 runners, each in 3 units run one after another; every
  unit is uploaded as soon as it ends (`reference-diff-s<I>-c<J>-a<attempt>`:
  `unit.json` — the unit's result, written whole when it ends —
  `progress.jsonl`, one line per file as it is done, fsynced, with its
  time, each Poppler process's peak RSS and the bytes it wrote, and
  `monitor.jsonl`, the runner's memory, swap, load, free disk and three
  largest processes every 10 s, `scripts/courier-reference/monitor.py`);
- pages are compared by the SHA-256 of their pixels, never held in
  memory (164 → 61 MB at the script's peak, the time unchanged);
- the verdict (`reference-diff-merge.py`) takes, for each of the 12
  units, the newest attempt that completed — never parts of two — and
  checks that they cover the corpus once and agree (corpus digest,
  harness digest, DPI, commit and run, E0 and E1 fingerprints). A unit
  missing or incomplete fails it (exit 2), with what the lost attempt
  saved: files done, the last file, the last resource sample.

What is kept is what was uploaded before the loss: the last unit saved
and its samples, not the minutes after it. A run whose verdict failed on
a lost unit is re-run once, `gh run rerun <id> --failed` (only the failed
shard and the verdict run again; attempt 1's artifacts stay). If the
same unit is lost again, read both attempts' progress and monitor files
before anything else; a third attempt is not a fix. A unit that fails
on its own (an unexplained change, an error) is a result, not a loss:
never re-run to make it pass.

`nightly.yml`'s dispatch input `reference_diff_fault` kills unit 2.2's
process on attempt 1 (a process, not a runner): the test that the verdict
fails, keeps what was saved, and passes after `rerun --failed`.
