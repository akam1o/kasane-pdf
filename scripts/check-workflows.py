#!/usr/bin/env python3
"""Consistency checks between the GitHub Actions workflows and the tools
they call — runs without credentials, so a wrong command line or a
credential variable the tool does not read is caught on every pull
request instead of in the nightly job.

Checks:
  * every workflow parses as YAML and has jobs/steps;
  * every `uses:` is pinned to a 40-hex commit SHA (with a version comment);
  * the nightly corpus fetch calls `fetch-corpus.py download --dir …`
    with the subcommands/options argparse actually defines;
  * the environment variables the nightly fetch step sets are ones
    fetch-corpus.py / boto3 read (store location + AWS credentials);
  * no step echoes a secret, and secrets are only referenced through
    `${{ secrets.NAME }}` in `env:`;
  * the nightly job is gated on the KASANE_CORPUS_ENABLED variable;
  * the cjk asset lock exists and lists every file the fetch script
    installs;
  * the gate (pr.yml, docs/testing.md "CI gates"): the required checks
    exist; the redaction security checks (verify-redact, the advisory
    regressions with --expect-safe) and the engine tests run on every
    pull request; every job has a timeout and none continues on error;
    `gate` waits for every job, always runs scripts/ci-gate.py, whose
    full-gate set is exactly the jobs that skip pull requests; the
    workflow runs on pull requests (unfiltered), pushes to main and
    release/**, and dispatch; in every workflow, caches are written from
    main only;
  * the gate's job list (scripts/ci-gate.py EXPECTED, read as data) is
    exactly pr.yml's jobs; `gate` and the required checks are names no
    other job of any workflow has; the workflow guard (pr-guard.yml)
    runs on pull_request_target with read-only permissions and runs
    nothing of the pull request's.

    scripts/check-workflows.py                 # the checkout itself
    scripts/check-workflows.py --data-only DIR # another tree, read as data
    scripts/check-workflows.py --fork-changes FILE true|false

--data-only reads DIR's workflows and scripts without running any of
them (pr-guard.yml checks a pull request's tree this way); it skips the
checks that run a tool. --fork-changes lists the CI paths (CI_PATHS)
among the NUL-separated changed paths in FILE, and fails when there is
one and the pull request is from a fork.
"""
import ast
import re
import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
# The tree whose workflows and scripts are checked (read, never run).
DATA = ROOT
problems = []


def problem(msg):
    problems.append(msg)
    print("PROBLEM:", msg)


def steps_of(wf):
    for jname, job in (wf.get("jobs") or {}).items():
        for st in job.get("steps") or []:
            yield jname, st


def check_pins(path, wf):
    for jname, st in steps_of(wf):
        uses = st.get("uses")
        if not uses:
            continue
        ref = uses.split("@", 1)[1] if "@" in uses else ""
        if not re.fullmatch(r"[0-9a-f]{40}", ref):
            problem(f"{path.name}:{jname}: `{uses}` is not pinned to a commit SHA")


def argparse_surface():
    src = (DATA / "compat/fetch-corpus.py").read_text()
    subs = set(re.findall(r'add_parser\("([a-z-]+)"', src))
    opts = set(re.findall(r'add_argument\("(--[a-z-]+)"', src))
    envs = set(re.findall(r'os\.environ\.get\("([A-Z0-9_]+)"', src))
    return subs, opts, envs


def logical_lines(run):
    """The lines of a step's script with backslash continuations joined."""
    return re.sub(r"\\\n\s*", " ", run or "").splitlines()


# nightly.yml full-corpus: the commands of M1 (docs/compat-evaluation.md)
# and what each must carry. Each runs in a step nothing switches off.
NIGHTLY_CORPUS_COMMANDS = {
    # The reference fonts (docs/courier-reference.md): set up and checked,
    # and put first on PATH for the reference steps.
    "scripts/courier-reference/setup-e1.sh /tmp/ref": [],
    "scripts/courier-reference/probe.py /tmp/ref": ["--json"],
    # E2, the default: built from the lock, and checked to be isolated.
    "scripts/courier-reference/setup-e2.py /tmp/ref": [],
    "scripts/courier-reference/isolation-probe.py /tmp/ref": ["--json"],
    "kasane-compat run": ['PATH="${REFERENCE_BIN:+$REFERENCE_BIN:}$PATH"'],
    "scripts/ci-regression.py env": [],
    # The redaction corpus (V1): evaluated, projected and compared, the
    # comparison's verdict deciding the step.
    "scripts/eval-redact-corpus.py": ["--json"],
    "scripts/redact-results-projection.py": [],
    "scripts/check-redact-corpus.py": ["--baseline"],
    "scripts/compat-attribute.py": ["--out /tmp/full/attribution.json"],
    # The DeviceCMYK group policy (docs/decisions/cmyk-group-reference.md):
    # measured, and given to the check with this platform's baselines.
    "scripts/compat-cmyk-policy.py": ["--out /tmp/full/cmyk-policy.json"],
    "scripts/ci-regression.py check": ["--env /tmp/full/env.json", "--attribution /tmp/full/attribution.json",
                                       "--require-same-env", "compat/baselines/corpus-full.json",
                                       "--cmyk-policy /tmp/full/cmyk-policy.json",
                                       "--cmyk-policy-baselines compat/baselines"],
}


# Options a nightly command may not carry: a per-file cap brings back the
# rank-dependent selection M2 removed (docs/compat-evaluation.md § 2).
NIGHTLY_FORBIDDEN_OPTIONS = {"scripts/compat-attribute.py": ["--max-pages-per-file"]}


def check_nightly_measurement(path, wf):
    job = (wf.get("jobs") or {}).get("full-corpus") or {}
    for cmd, bad in NIGHTLY_FORBIDDEN_OPTIONS.items():
        for st in job.get("steps") or []:
            for line in logical_lines(st.get("run")):
                if cmd in line and not NOT_RUN.match(line):
                    for opt in bad:
                        if opt in line:
                            problem(f"{path.name}:full-corpus: `{cmd}` runs with `{opt}`")
    for cmd, need in NIGHTLY_CORPUS_COMMANDS.items():
        found = False
        for st in job.get("steps") or []:
            for line in logical_lines(st.get("run")):
                if cmd not in line or NOT_RUN.match(line) or "|| true" in line or "|| :" in line:
                    continue
                found = True
                if "if" in st or st.get("continue-on-error"):
                    problem(f"{path.name}:full-corpus: the step running `{cmd}` can be switched off")
                for opt in need:
                    if opt not in line:
                        problem(f"{path.name}:full-corpus: `{cmd}` runs without `{opt}`")
        if not found:
            problem(f"{path.name}:full-corpus: does not run `{cmd}`")


# nightly.yml's reference diff: the shards and units the verdict expects.
REFERENCE_DIFF_SHARDS, REFERENCE_DIFF_CHUNKS = 4, 3


def check_reference_diff(path, wf):
    """Every unit runs, is saved whatever happened, and the verdict joins
    exactly the units the jobs make; the recovery test is never the
    default."""
    jobs = wf.get("jobs") or {}
    job, verdict = jobs.get("reference-diff") or {}, jobs.get("reference-diff-verdict") or {}
    shards = ((job.get("strategy") or {}).get("matrix") or {}).get("shard")
    if shards != list(range(1, REFERENCE_DIFF_SHARDS + 1)):
        problem(f"{path.name}:reference-diff: matrix shard is {shards}, not 1..{REFERENCE_DIFF_SHARDS}")
    if (job.get("strategy") or {}).get("fail-fast") is not False:
        problem(f"{path.name}:reference-diff: fail-fast must be false (one lost shard must not cancel the others)")
    steps = job.get("steps") or []
    for c in range(1, REFERENCE_DIFF_CHUNKS + 1):
        run = [st for st in steps if f"--chunk {c}/{REFERENCE_DIFF_CHUNKS}" in (st.get("run") or "")]
        if len(run) != 1:
            problem(f"{path.name}:reference-diff: no single step runs unit chunk {c}/{REFERENCE_DIFF_CHUNKS}")
            continue
        st = run[0]
        line = " ".join(logical_lines(st["run"]))
        for opt in ("scripts/courier-reference/reference-diff.py", '--shard "$SHARD/4"', "--progress", "--json"):
            if opt not in line:
                problem(f"{path.name}:reference-diff: unit {c} runs without `{opt}`")
        cond = str(st.get("if", "")).replace("${{", "").replace("}}", "").strip()
        if cond != "always() && steps.fetch.outcome == 'success' && steps.ref.outcome == 'success'" \
                or st.get("continue-on-error"):
            problem(f"{path.name}:reference-diff: unit {c} must run always once the corpus and E1 are ready, "
                    "never continue-on-error")
        i = steps.index(st)
        up = steps[i + 1] if i + 1 < len(steps) else {}
        if not str(up.get("uses", "")).startswith("actions/upload-artifact@") or up.get("if") != "always()" \
                or f"-c{c}-a${{{{ github.run_attempt }}}}" not in str((up.get("with") or {}).get("name")):
            problem(f"{path.name}:reference-diff: unit {c} is not saved right after it, always, per attempt")
    merge = [l for st in verdict.get("steps") or [] for l in logical_lines(st.get("run"))
             if "reference-diff-merge.py" in l]
    want = f"--shards {REFERENCE_DIFF_SHARDS} --chunks {REFERENCE_DIFF_CHUNKS}"
    if len(merge) != 1 or want not in merge[0] or "|| true" in merge[0]:
        problem(f"{path.name}:reference-diff-verdict: does not run reference-diff-merge.py {want}")
    for st in verdict.get("steps") or []:
        if "reference-diff-merge.py" in (st.get("run") or "") and ("if" in st or st.get("continue-on-error")):
            problem(f"{path.name}:reference-diff-verdict: the merge step can be switched off")
    if "reference-diff" not in str(verdict.get("needs")) or "always()" not in str(verdict.get("if", "")):
        problem(f"{path.name}:reference-diff-verdict: must need reference-diff and run always")
    fault = ((((wf.get("on") or wf.get(True) or {}).get("workflow_dispatch") or {}).get("inputs") or {})
             .get("reference_diff_fault") or {})
    if fault and fault.get("default") != "none":
        problem(f"{path.name}: reference_diff_fault must default to none")
def check_semver_baseline(path, wf):
    """The gate's semver baseline is downloaded from crates.io: an offline
    package (whose provenance is the caller's word) is for tests only."""
    for _, st in steps_of(wf):
        for line in logical_lines(st.get("run")):
            if "semver-check.py" in line and ("--baseline-crate" in line or "--baseline-sha256" in line):
                problem(f"{path.name}: semver-check.py runs with a caller-supplied baseline package")


def check_no_baseline_writes(path, wf):
    """Baselines change only by a reviewed commit (update-baseline
    --write, run by a person): no workflow writes one."""
    for _, st in steps_of(wf):
        for line in logical_lines(st.get("run")):
            if "update-baseline" in line and "--write" in line:
                problem(f"{path.name}: a workflow writes a baseline (`update-baseline --write`)")
            for d in ("compat/baselines/", "compat/redaction/"):
                if re.search(r">\s*\S*" + d, line) or re.search(r"(cp|mv|tee)\s.*" + d, line):
                    problem(f"{path.name}: a workflow writes into {d}")


def check_nightly(path, wf):
    subs, opts, envs = argparse_surface()
    boto_env = {"AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN", "AWS_REGION", "AWS_PROFILE"}
    fetch_steps = [st for _, st in steps_of(wf) if "fetch-corpus.py" in (st.get("run") or "")]
    if not fetch_steps:
        problem(f"{path.name}: no step runs fetch-corpus.py")
    for st in fetch_steps:
        for line in st["run"].splitlines():
            if "fetch-corpus.py" not in line:
                continue
            toks = line.split()
            i = next(k for k, t in enumerate(toks) if t.endswith("fetch-corpus.py"))
            sub = toks[i + 1] if i + 1 < len(toks) else ""
            if sub not in subs:
                problem(f"{path.name}: `{line.strip()}` — `{sub}` is not a fetch-corpus.py subcommand {sorted(subs)}")
            for t in toks[i + 2:]:
                if t.startswith("--") and t not in opts:
                    problem(f"{path.name}: `{line.strip()}` — option `{t}` unknown to fetch-corpus.py {sorted(opts)}")
        env = st.get("env") or {}
        for name, val in env.items():
            if name not in envs and name not in boto_env:
                problem(f"{path.name}: env `{name}` on the fetch step is read by neither fetch-corpus.py nor boto3")
            if "secrets." in str(val) and not re.fullmatch(r"\$\{\{\s*secrets\.[A-Z0-9_]+\s*\}\}", str(val).strip()):
                problem(f"{path.name}: env `{name}` embeds a secret in a larger expression")
        needed = {"AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"}
        if not needed <= set(env):
            problem(f"{path.name}: the fetch step must set {sorted(needed)} for boto3 (has {sorted(env)})")
        if not ({"KASANE_CORPUS_ENDPOINT", "R2_ENDPOINT"} & set(env) and {"KASANE_CORPUS_BUCKET", "R2_BUCKET"} & set(env)):
            problem(f"{path.name}: the fetch step must set the store endpoint and bucket variables")
    for jname, job in (wf.get("jobs") or {}).items():
        if any("fetch-corpus.py" in (st.get("run") or "") for st in job.get("steps") or []):
            if "KASANE_CORPUS_ENABLED" not in str(job.get("if", "")):
                problem(f"{path.name}:{jname}: corpus job is not gated on vars.KASANE_CORPUS_ENABLED")


def check_no_secret_echo(path, text):
    for m in re.finditer(r"echo[^\n]*secrets\.", text):
        problem(f"{path.name}: a step echoes a secret: {m.group(0)[:60]}")
    for m in re.finditer(r"\$\{\{\s*secrets\.[A-Z0-9_]+\s*\}\}", text):
        line = text[: m.start()].rsplit("\n", 1)[-1]
        # Allowed: a mapping value under `env:` or an action's `with:`
        # (e.g. `token: ${{ secrets.GITHUB_TOKEN }}`); never inside a
        # `run:` script or an expression that embeds it.
        if "env:" in line or re.match(r"\s+[A-Za-z0-9_-]+:\s", line):
            continue
        problem(f"{path.name}: secret referenced outside an env: mapping: `{line.strip()}`")


REQUIRED_CHECKS = {"test / fmt / clippy", "compat + round-trip smoke (fixtures)"}
# Commands that must run on every pull request: job -> commands. The step
# running each must have no `if:` (a fuzz step may select its matrix
# target, and the matrix must then include that target).
PR_MUST_RUN = {
    "engine": ["cargo fmt --check", "cargo clippy --all-targets", "cargo nextest run --profile ci",
               "cargo test --doc"],
    "features-test": ["cargo nextest run --profile ci --features cjk-fallback", "cargo test --doc --features cjk-fallback",
                      "cargo test --no-default-features --lib", "cargo test --no-default-features --doc"],
    "compat-smoke": ["scripts/check-workflows.py", "scripts/verify-redact.py",
                     "KASANE_ADVISORY_DUMP=/tmp/advisories cargo test --release --test redact_advisories",
                     "check-advisory-regressions.py target/release/kasane-pdf /tmp/advisories --expect-safe",
                     "--expected compat/advisories/history.json",
                     "check-renderer-baselines.py --dump /tmp/advisories --platforms linux-x86_64,darwin-arm64",
                     "scripts/build-courier-fallback.py --check",
                     "scripts/test_ci_scripts.py", "scripts/test_release_verify.py",
                     "scripts/test_advisory_history.py", "scripts/test_compat_analysis.py",
                     "KASANE_REQUIRE_PILLOW=1 python3 scripts/test_compat_evaluation.py",
                     "python3 scripts/test_redact_text_measure.py", "python3 scripts/test_reference_diff.py",
                     "python3 scripts/test_semver_check.py"],
    "render-fuzz-smoke": ["ci-run-sharded.sh redact_model", "fuzz/ci-run.sh \"$T\" \"fuzz/seeds/$T\"",
                          "-seed=1 -runs=3000"],
    # The DeviceCMYK group policy with its pinned reference: installed by
    # pin, checked, and the synthetic pages judged against their baseline.
    "cmyk-policy": ["scripts/ci-reference-pins.py install compat/cmyk-policy-reference.json",
                    "scripts/ci-reference-pins.py check compat/cmyk-policy-reference.json",
                    "scripts/ci-cmyk-policy.py target/release/kasane-pdf",
                    "--baseline compat/baselines/cmyk-policy-synthetic.json"],
}
FULL_ONLY_IF = "github.event_name != 'pull_request'"
# Full-gate jobs whose decisive command must run (unconditionally within
# the job).
FULL_MUST_RUN = {
    "semver": ["KASANE_REQUIRE_SEMVER_CHECKS=1 python3 scripts/test_semver_check.py",
               "python3 scripts/semver-check.py --json /tmp/semver.json"],
    "renderers-linux": ["python3 scripts/verify-renderers.py target/release/kasane-pdf /tmp/advisories --json /tmp/renderers.json",
                        "python3 scripts/test_compat_evaluation.py --real target/release/kasane-pdf",
                        "python3 scripts/test_redact_text_measure.py --real",
                        "python3 scripts/verify-courier-redaction.py target/release/kasane-pdf --negative"],
}
# nightly.yml: the advisory history of every published version.
NIGHTLY_MUST_RUN = {
    # (the command as it was before the modes, which the base branch's
    # guard requires, then the mode)
    "advisory-history": ["python3 scripts/advisory-history.py run --dump /tmp/advisories --candidate "
                         "target/release/kasane-pdf $mode",
                         'refs/heads/*) mode="--mode main"', "*) echo \"::error::cannot tell"],
}
# advisory-history-tag.yml: a release tag's own history, judged with this
# branch's scripts (a tag's workflow cannot be changed after the fact).
TAG_HISTORY_MUST_RUN = {
    "advisory-history-tag": ["scripts/advisory-history.py run --mode release-tag --tag-version \"$V\"",
                             "--expected /tmp/tag/compat/advisories/history.json",
                             "--candidate /tmp/tag/target/release/kasane-pdf"],
}
MAIN_ONLY = "${{ github.ref == 'refs/heads/main' }}"
MAIN_ONLY_SAVE = "success() && github.ref == 'refs/heads/main'"
FUZZ_TARGETS = {"render_content", "render_graph", "redact_model"}


GATE = "gate"
GUARD = "workflow guard"
# Each required check is the name of exactly this job.
REQUIRED_JOBS = {
    "test / fmt / clippy": ("pr.yml", "engine"),
    "compat + round-trip smoke (fixtures)": ("pr.yml", "compat-smoke"),
    GATE: ("pr.yml", "gate"),
    GUARD: ("pr-guard.yml", "guard"),
}
GATE_RUN = "python3 scripts/ci-gate.py"
GATE_ENV = {"NEEDS": "${{ toJSON(needs) }}", "EVENT": "${{ github.event_name }}"}
GUARD_FORK = "${{ github.event.pull_request.head.repo.full_name != github.repository }}"
GUARD_CHECKOUT = {"path": "base", "persist-credentials": False, "fetch-depth": 0}
GUARD_RUNS = (
    "git -C base fetch --no-tags",
    "python3 base/scripts/check-workflows.py --data-only data",
    'python3 base/scripts/check-workflows.py --fork-changes changed.z "$FORK"',
)
# Paths a pull request from a fork may not change: the CI's definition,
# and the baselines and security regressions it judges against.
CI_PATHS = re.compile(
    rb"^(\.github/|scripts/|tools/|\.config/|\.cargo/|fuzz/ci-run(-sharded)?\.sh$|compat/baselines/|compat/redaction/|compat/renderers/|compat/advisories/"
    rb"|compat/quality-gate\.json$|tests/redact_advisories\.rs$)")
NOT_RUN = re.compile(r"^\s*(echo|printf|#|:|true\b)")


def runs_command(run, cmd):
    """Some line of `run` executes `cmd`: not printed, commented out or
    made to always succeed. Lines continued with a backslash are one
    command (`logical_lines`), so a `|| true` on a continuation line is
    seen."""
    for line in logical_lines(run):
        if cmd in line and not NOT_RUN.match(line) and "|| true" not in line and "|| :" not in line:
            return True
    return False


def ci_changes(changed):
    """The CI paths among NUL-separated changed paths (bytes, as git
    writes them with -z: no quoting, renames listed as both paths with
    --no-renames)."""
    return [p for p in changed.split(b"\0") if p and CI_PATHS.match(p)]


def ci_gate_sets():
    """EXPECTED and FULL of scripts/ci-gate.py, read as data (the file is
    parsed, never run: it may be a pull request's)."""
    out = {}
    tree = ast.parse((DATA / "scripts/ci-gate.py").read_text())
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            name = node.targets[0].id
            if name in ("EXPECTED", "FULL") and isinstance(node.value, ast.Call) and node.value.args:
                try:
                    out[name] = set(ast.literal_eval(node.value.args[0]))
                except ValueError:
                    pass
    return out.get("EXPECTED"), out.get("FULL")


def ci_gate_full():
    return ci_gate_sets()[1]


def check_caches(path, wf):
    """Rust caches and actions/cache are written from main only."""
    for jid, st in steps_of(wf):
        uses = st.get("uses") or ""
        if "Swatinem/rust-cache" in uses:
            if str((st.get("with") or {}).get("save-if", "")).strip() != MAIN_ONLY:
                problem(f"{path.name}:{jid}: rust-cache save-if must be `{MAIN_ONLY}`")
        elif uses.startswith("actions/cache@"):
            problem(f"{path.name}:{jid}: actions/cache saves from any ref; use actions/cache/restore + a main-only save")
        elif uses.startswith("actions/cache/save@"):
            cond = str(st.get("if", "")).strip()
            # Further conditions may only narrow it.
            if cond != MAIN_ONLY_SAVE and not (cond.startswith(MAIN_ONLY_SAVE + " && ") and "||" not in cond):
                problem(f"{path.name}:{jid}: actions/cache/save must be guarded by `{MAIN_ONLY_SAVE}`")


def check_fuzz_matrix(path, job):
    """Every fuzz target is in the matrix, and redact_model's jobs cover
    every shard its command deals the seeds into."""
    include = ((job.get("strategy") or {}).get("matrix") or {}).get("include") or []
    targets = {e.get("target") for e in include}
    if targets != FUZZ_TARGETS:
        problem(f"{path.name}:render-fuzz-smoke: matrix targets {sorted(t for t in targets if t)} instead of {sorted(FUZZ_TARGETS)}")
    cmd = " ".join(st.get("run") or "" for st in job.get("steps") or [])
    m = re.search(r"ci-run-sharded\.sh redact_model \S+ (\d+) \d+ \d+", cmd)
    covered = []
    for e in include:
        if e.get("target") == "redact_model":
            a, b = map(int, str(e.get("shards", "0 0")).split())
            covered += list(range(a, b + 1))
    if not m or sorted(covered) != list(range(1, int(m.group(1)) + 1)):
        problem(f"{path.name}:render-fuzz-smoke: redact_model's jobs cover shards {sorted(covered)}, not each of 1..N once")


# The only commands a step with KASANE_FUZZ_COVERAGE_ONLY may run: the
# bounded corpus minimisation and a count of what it kept.
# Quoted arguments are literal paths or `${{ matrix.target }}`: no
# command substitution, no shell variable.
_ARG = r'"(?:[\w./-]|\$\{\{ matrix\.target \}\})+"'
COVERAGE_ONLY_LINES = (
    re.compile(r"^timeout [1-9]\d* cargo \+[\w.-]+ fuzz cmin -O " + _ARG + " " + _ARG + r"( -- -set_cover_merge=1)?$"),
    re.compile(r'^echo "[\w ]*: \$\(find ' + _ARG + r' -type f \| wc -l\)"$'),
)


def check_coverage_only(path, wf):
    """KASANE_FUZZ_COVERAGE_ONLY switches the fuzz targets' oracles off
    (fuzz/src/lib.rs coverage_only): it is set in the env of a step that
    only minimises a corpus — never on a workflow or a job, never written
    by a command (an `export`, `$GITHUB_ENV`), never on a step that runs
    anything but `cargo fuzz cmin`."""
    key = "KASANE_FUZZ_COVERAGE_ONLY"
    if key in (wf.get("env") or {}):
        problem(f"{path.name}: {key} set for the whole workflow")
    for jid, job in (wf.get("jobs") or {}).items():
        if key in (job.get("env") or {}):
            problem(f"{path.name}:{jid}: {key} set for the whole job")
    for jid, st in steps_of(wf):
        run = st.get("run") or ""
        if key in run:
            problem(f"{path.name}:{jid}: {key} named in a command; it is set in the step's env only")
        if key in (st.get("env") or {}):
            lines = [ln.strip() for ln in logical_lines(run)]
            lines = [ln for ln in lines if ln and not ln.startswith("#")]
            if not lines or not any(COVERAGE_ONLY_LINES[0].match(ln) for ln in lines) or any(
                    not any(r.match(ln) for r in COVERAGE_ONLY_LINES) for ln in lines):
                problem(f"{path.name}:{jid}: {key} on a step that does not only minimise a corpus")


def check_gate(path, wf):
    jobs = wf.get("jobs") or {}
    # The checked commands must run in the repository root: no default
    # working directory for the workflow or for a checked job.
    if "defaults" in wf:
        problem(f"{path.name}: workflow-level defaults are not allowed")
    for jid in list(PR_MUST_RUN) + ["gate"]:
        if "defaults" in (jobs.get(jid) or {}):
            problem(f"{path.name}:{jid}: job-level defaults are not allowed (the checked commands run in the repository root)")
    names = {j.get("name") for j in jobs.values()}
    for n in REQUIRED_CHECKS:
        if n not in names:
            problem(f"{path.name}: required check `{n}` is not a job name")
    on = wf.get("on") or wf.get(True) or {}
    if "pull_request" not in on:
        problem(f"{path.name}: does not run on pull_request")
    elif on.get("pull_request"):
        # A filter (paths, branches, types) leaves some pull requests
        # without the gate.
        problem(f"{path.name}: pull_request is filtered ({sorted(on['pull_request'])}): some pull requests get no gate")
    if "workflow_dispatch" not in on:
        problem(f"{path.name}: cannot be dispatched (the release gate)")
    branches = set(((on.get("push") or {}) if isinstance(on, dict) else {}).get("branches") or [])
    if not {"main", "release/**"} <= branches:
        problem(f"{path.name}: pushes to main and release/** must run it (has {sorted(branches)})")
    for jid, cmds in list(PR_MUST_RUN.items()) + list(FULL_MUST_RUN.items()):
        job = jobs.get(jid)
        if not job:
            problem(f"{path.name}: job `{jid}` is missing")
            continue
        if jid in FULL_MUST_RUN:
            if str(job.get("if", "")).strip() != FULL_ONLY_IF:
                problem(f"{path.name}:{jid}: must be a full-gate job (`if: {FULL_ONLY_IF}`)")
        elif "if" in job:
            problem(f"{path.name}:{jid}: must run on every pull request (has `if: {job['if']}`)")
        targets = {e.get("target") for e in ((job.get("strategy") or {}).get("matrix") or {}).get("include") or []}
        for cmd in cmds:
            # In the repository root: compat/runner's step runs the same
            # commands on another package.
            steps = [st for st in job.get("steps") or []
                     if runs_command(st.get("run"), cmd) and "working-directory" not in st]
            if not steps:
                problem(f"{path.name}:{jid}: does not run `{cmd}`")
            for st in steps:
                cond = str(st.get("if", "")).strip()
                m = re.fullmatch(r"matrix\.target (==|!=) '([a-z_]+)'", cond)
                if cond and not (m and (m.group(1) == "!=" or m.group(2) in targets)):
                    problem(f"{path.name}:{jid}: the step running `{cmd}` has `if: {cond}`")
    check_fuzz_matrix(path, jobs.get("render-fuzz-smoke") or {})
    full = set()
    for jid, job in jobs.items():
        if jid != "gate" and "timeout-minutes" not in job:
            problem(f"{path.name}:{jid}: no timeout-minutes")
        if job.get("continue-on-error") or any(st.get("continue-on-error") for st in job.get("steps") or []):
            problem(f"{path.name}:{jid}: continue-on-error")
        cond = str(job.get("if", "")).strip()
        if cond and jid != "gate":
            if cond != FULL_ONLY_IF:
                problem(f"{path.name}:{jid}: unexpected condition `{cond}`")
            else:
                full.add(jid)
    gate = jobs.get("gate")
    if not gate:
        problem(f"{path.name}: no `gate` job")
        return
    if str(gate.get("if", "")).strip() != "always()":
        problem(f"{path.name}:gate: must run always()")
    if set(gate.get("needs") or []) != set(jobs) - {"gate"}:
        problem(f"{path.name}:gate: needs {sorted(gate.get('needs') or [])} instead of every job")
    runs = [st for st in gate.get("steps") or [] if str(st.get("run") or "").strip() == GATE_RUN]
    if len(runs) != 1 or "if" in runs[0] or runs[0].get("env") != GATE_ENV or "continue-on-error" in runs[0]:
        problem(f"{path.name}:gate: must run exactly `{GATE_RUN}` unconditionally, with env {GATE_ENV}")
    expected, _ = ci_gate_sets()
    if expected != set(jobs) - {"gate"}:
        problem(f"{path.name}:gate: scripts/ci-gate.py EXPECTED {sorted(expected or [])} differs from pr.yml's jobs {sorted(set(jobs) - {'gate'})}")
    if gate.get("name") != GATE:
        problem(f"{path.name}:gate: its name must be `{GATE}` (the required check)")
    if ci_gate_full() != full:
        problem(f"{path.name}:gate: scripts/ci-gate.py FULL {sorted(ci_gate_full())} differs from the jobs skipped on pull requests {sorted(full)}")


def check_must_run(path, wf, required):
    """Jobs of `required` exist, run unconditionally, and run each of
    their commands in a step nothing switches off."""
    jobs = wf.get("jobs") or {}
    for jid, cmds in required.items():
        job = jobs.get(jid)
        if not job:
            problem(f"{path.name}: job `{jid}` is missing")
            continue
        if "if" in job or job.get("continue-on-error"):
            problem(f"{path.name}:{jid}: must run unconditionally")
        for cmd in cmds:
            steps = [st for st in job.get("steps") or [] if runs_command(st.get("run"), cmd)]
            if not steps:
                problem(f"{path.name}:{jid}: does not run `{cmd}`")
            for st in steps:
                if "if" in st or st.get("continue-on-error"):
                    problem(f"{path.name}:{jid}: the step running `{cmd}` can be switched off")
                if "--private-inputs" in (st.get("run") or ""):
                    problem(f"{path.name}:{jid}: private inputs in a workflow")


def check_names(wfs):
    """Each required check is the name of exactly its job (REQUIRED_JOBS)
    and of no other job of any workflow: another job of the same name —
    skipped, or always green — would answer for it. A name built from an
    expression must not be able to produce a required name."""
    files = {p.name for p, _ in wfs}
    for name, (wf_name, jid) in REQUIRED_JOBS.items():
        if wf_name not in files:
            problem(f"{wf_name} (job `{jid}`, the required check `{name}`) is missing")
    for path, wf in wfs:
        for jid, job in (wf.get("jobs") or {}).items():
            name = str(job.get("name") or jid)
            pattern = re.compile(".*".join(re.escape(part) for part in re.split(r"\$\{\{.*?\}\}", name)), re.S)
            for req, (wf_name, req_jid) in REQUIRED_JOBS.items():
                mine = (path.name, jid) == (wf_name, req_jid)
                if mine and name != req:
                    problem(f"{path.name}:{jid}: must be named `{req}` (a required check), not `{name}`")
                elif not mine and pattern.fullmatch(req):
                    problem(f"{path.name}:{jid}: its name `{name}` can be the required check `{req}`")


def check_guard(path, wf):
    """pr-guard.yml: the base branch's definition checks a pull request's
    workflows as data and refuses a fork's change to the CI; it checks
    out and runs nothing of the pull request's, and nothing switches it
    off."""
    on = wf.get("on") or wf.get(True) or {}
    if set(on) != {"pull_request_target"} or on.get("pull_request_target"):
        problem(f"{path.name}: must run on pull_request_target only, unfiltered")
    if wf.get("permissions") != {"contents": "read"}:
        problem(f"{path.name}: permissions must be exactly contents: read")
    jobs = wf.get("jobs") or {}
    if list(jobs) != ["guard"] or jobs["guard"].get("name") != GUARD:
        problem(f"{path.name}: must have exactly one job, `guard`, named `{GUARD}`")
    for jid, job in jobs.items():
        for key in ("permissions", "if", "continue-on-error", "strategy", "container", "services", "uses"):
            if key in job:
                problem(f"{path.name}:{jid}: `{key}` is not allowed in the guard")
        if "secrets" in str(job):
            problem(f"{path.name}:{jid}: no secrets")
    steps = [st for _, st in steps_of(wf)]
    checkouts = [st for st in steps if st.get("uses")]
    if len(checkouts) != 1 or not re.fullmatch(r"actions/checkout@[0-9a-f]{40}", str(checkouts[0].get("uses"))) \
            or checkouts[0].get("with") != GUARD_CHECKOUT or steps.index(checkouts[0]) != 0:
        problem(f"{path.name}: the only action must be actions/checkout first, with exactly {GUARD_CHECKOUT}")
    for st in steps:
        if "if" in st or "continue-on-error" in st:
            problem(f"{path.name}: no step of the guard may have `if` or continue-on-error ({st.get('name') or st.get('uses')})")
    for cmd in GUARD_RUNS:
        if not any(runs_command(st.get("run"), cmd) for st in steps):
            problem(f"{path.name}: does not run `{cmd}`")
    for st in steps:
        if "--fork-changes" in (st.get("run") or "") and (st.get("env") or {}).get("FORK") != GUARD_FORK:
            problem(f"{path.name}: the fork decision's FORK must be exactly `{GUARD_FORK}`")
    if "defaults" in wf or any("defaults" in j for j in jobs.values()):
        problem(f"{path.name}: no defaults (the commands run where they are written)")


def check_cjk_lock():
    lock = DATA / "scripts/cjk-assets.sha256"
    script = (DATA / "scripts/fetch-cjk-assets.sh").read_text()
    if not lock.exists():
        problem("scripts/cjk-assets.sha256 is missing")
        return
    entries = {ln.split()[1] for ln in lock.read_text().splitlines() if ln.strip()}
    for rel in ("cmap/LICENSE", "cmap/Adobe-Japan1-UCS2", "cmap/Adobe-Japan1-UCS2-LICENSE", "NotoSansJP-Regular.otf", "NotoSansJP-LICENSE", "cmap/90ms-RKSJ-H"):
        if rel not in entries:
            problem(f"cjk lock does not list {rel}")
    for name in ("CMAP_REV", "MAP_REV", "NOTO_REV"):
        m = re.search(rf"^{name}=([0-9a-f]{{40}})\b", script, re.M)
        if not m:
            problem(f"fetch-cjk-assets.sh: {name} is not pinned to a 40-hex commit")


def main():
    global DATA
    data_only = False
    if sys.argv[1:2] == ["--fork-changes"]:
        # pr-guard.yml: <NUL-separated changed paths> <is the pull request from a fork?>
        ci = ci_changes(Path(sys.argv[2]).read_bytes())
        fork = sys.argv[3] == "true"
        for p in ci:
            print("  CI path changed:", p.decode("utf-8", "backslashreplace"))
        if fork and ci:
            print(f"::error::a pull request from a fork changes {len(ci)} CI path(s); a maintainer reviews it and lands it")
            return 1
        print(f"ok (fork: {fork}; CI paths changed: {len(ci)})")
        return 0
    if sys.argv[1:2] == ["--data-only"]:
        DATA = Path(sys.argv[2]).resolve()
        data_only = True
    wfs = []
    paths = sorted(list((DATA / ".github/workflows").glob("*.yml")) + list((DATA / ".github/workflows").glob("*.yaml")))
    for path in paths:
        text = path.read_text()
        try:
            wf = yaml.safe_load(text)
        except yaml.YAMLError as e:  # noqa: PERF203
            problem(f"{path.name}: YAML error: {e}")
            continue
        if not isinstance(wf, dict) or not wf.get("jobs"):
            problem(f"{path.name}: no jobs")
            continue
        check_pins(path, wf)
        check_no_secret_echo(path, text)
        check_no_baseline_writes(path, wf)
        check_semver_baseline(path, wf)
        if path.name == "nightly.yml":
            check_nightly(path, wf)
            check_nightly_measurement(path, wf)
            check_reference_diff(path, wf)
            check_must_run(path, wf, NIGHTLY_MUST_RUN)
        if path.name == "advisory-history-tag.yml":
            check_must_run(path, wf, TAG_HISTORY_MUST_RUN)
        check_caches(path, wf)
        check_coverage_only(path, wf)
        wfs.append((path, wf))
        if path.name == "pr.yml":
            check_gate(path, wf)
        if path.name == "pr-guard.yml":
            check_guard(path, wf)
    check_names(wfs)
    check_cjk_lock()
    if not data_only:
        # fetch-corpus.py must at least parse and answer --help offline.
        r = subprocess.run([sys.executable, str(ROOT / "compat/fetch-corpus.py"), "--help"], capture_output=True, text=True)
        if r.returncode != 0:
            problem("fetch-corpus.py --help failed: " + r.stderr[-200:])
    if problems:
        print(f"{len(problems)} problem(s)")
        return 1
    print("workflows consistent")
    return 0


if __name__ == "__main__":
    sys.exit(main())
