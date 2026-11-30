#!/usr/bin/env python3
"""The DeviceCMYK group policy `cmyk-group-v1` exercised end to end on
public synthetic pages, with the pinned reference (pr.yml job
`cmyk-policy`; docs/decisions/cmyk-group-reference.md).

    ci-cmyk-policy.py KASANE --out DIR --expect-mupdf VERSION [--timeout 120]

1. The reference must be the pinned one (`mutool -v` gives VERSION) and
   pass the policy's probe check (compat-cmyk-policy.py). Neither is
   ever replaced by another reference here.
2. The synthetic set (`cases()`): pages the policy must judge (built to
   be in its scope) and pages it must leave to the old rule (near misses
   and excluded conditions). How many of each is planned comes from how
   they are built, and is checked against the scope the policy finds.
3. The stage (compat-cmyk-policy.py) runs on them with the KASANE CLI;
   the near misses are measured against the reference too. Each measured
   page is held to the baseline (`--baseline`, the summary of a run on
   the product before the change, same reference and environment) with
   the gate's open-page growth thresholds per channel — the policy's own
   rule. Excluded pages are only classified: the reference was not
   checked on their conditions.

DIR/summary.json (machine-readable): the probe check; pages planned in
scope, found in scope, measured; left to the old rule; excluded by
reason; not comparable by reason; failures. Exit 0 only when there is no
failure; 1 otherwise. Synthetic files only: no corpus.
"""
import argparse
import collections
import hashlib
import importlib.util
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import cmyk_group_spec as spec  # noqa: E402
import compat_env  # noqa: E402


def _load(name):
    s = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, name + ".py"))
    m = importlib.util.module_from_spec(s)
    s.loader.exec_module(m)
    return m


cp = _load("compat-cmyk-policy")
cr = _load("ci-regression")


def _pick(container, kinds_modes):
    """One probe per (kind, mode, alpha) asked for, from the first colour
    pair whose two models differ most (so a /CS-ignoring render cannot
    pass for a CMYK one)."""
    out = []
    for kind, mode, alpha in kinds_modes:
        cands = [p for p in spec.probes() if p["kind"] == kind and p["mode"] == mode and p["alpha"] == alpha]
        cands.sort(key=lambda p: -max(abs(a - b) for a, b in zip(spec.cmyk_blended(p), spec.rgb_blended(p))))
        out.append(cands[0])
    return out


# What the set covers. In scope: the validated painting kinds under a
# blend mode or an alpha below 1, in a DeviceCMYK page group and in an
# isolated DeviceCMYK form group.
IN_SCOPE = [("fill", "Difference", 1.0), ("fill", "Screen", 0.6), ("fill", "Multiply", 1.0), ("fill", "Normal", 0.6),
            ("axial", "Screen", 1.0), ("devicen", "Difference", 0.6), ("sep-magenta", "Multiply", 1.0),
            ("gray", "Screen", 1.0), ("image", "Difference", 1.0), ("tiling", "Multiply", 0.6),
            ("smask", "Normal", 1.0), ("smask-cmyk", "Screen", 1.0)]
# Left to the old rule: the near misses (no DeviceCMYK blending space)
# and the conditions the scope excludes.
NEAR_MISS = [("fill", "Difference", 1.0), ("fill", "Screen", 0.6), ("axial", "Multiply", 1.0)]
EXCLUDED = [("devicen-spot", "Screen", 1.0), ("image-smask", "Multiply", 0.6), ("mesh4", "Multiply", 1.0)]


def cases():
    """[(file id, container, probes, planned)]: `planned` is "in" for
    pages built to be in the policy's scope, "near_miss" for pages out of
    it whose colours the reference was checked on (measured and judged
    too: an out-of-scope regression is caught), "excluded" for pages out
    of it by a condition the reference was not checked on
    (classification only)."""
    out = []
    for c in ("page-cmyk", "form-cmyk"):
        out.append((f"synthetic-{c}", c, _pick(c, IN_SCOPE), "in"))
    for c in ("page-rgb", "form-rgb", "form-nonisolated"):
        out.append((f"synthetic-{c}", c, _pick(c, NEAR_MISS), "near_miss"))
    out.append(("synthetic-excluded", "page-cmyk", _pick("page-cmyk", EXCLUDED), "excluded"))
    # Opaque Normal painting in a DeviceCMYK group: no transparency, out
    # of scope, and a colour the reference was checked on.
    out.append(("synthetic-opaque", "page-cmyk", _pick("page-cmyk", [("fill", "Normal", 1.0)]), "near_miss"))
    return out


# Why each page out of scope is out (cmyk_group_scope.py's reasons): the
# near misses have no DeviceCMYK blending space, or nothing transparent
# in it; the excluded pages one condition each.
EXCLUDED_WHY = {"devicen-spot": "unvalidated:spot_colourant", "image-smask": "unvalidated:image_smask",
                "mesh4": "unvalidated:mesh_shading_blend"}


def expected_why(container, p):
    if spec.CONTAINERS[container] == "rgb":
        return "no_cmyk_group"
    if p["kind"] in EXCLUDED_WHY:
        return EXCLUDED_WHY[p["kind"]]
    if p["mode"] == "Normal" and p["alpha"] == 1.0 and not p["kind"].startswith("smask"):
        return "cmyk_group_opaque"
    return None  # in scope


def page_record(n):
    return {"page": n, "ssim": 1.0, "mae": 0.0, "diff_px_ratio": 0.0,
            "quality": {"content_ssim": 1.0, "ink_ours": 0.1, "ink_ref": 0.1, "sizes": [1, 1, 1, 1],
                        "diff_px_at_best_shift": 0.0}}


def build(corpus):
    """Write the synthetic files and a run report naming them; returns
    (report path, {(id, page): planned})."""
    os.makedirs(corpus, exist_ok=True)
    files, planned = [], {}
    for fid, container, plist, plan in cases():
        data = spec.probe_pdf(container, plist)
        with open(os.path.join(corpus, fid + ".pdf"), "wb") as fh:
            fh.write(data)
        files.append({"id": fid, "sha256": hashlib.sha256(data).hexdigest(), "expect": "pass", "verdict": "pass",
                      "render": {"class": "pass"}, "total_pages": len(plist),
                      "metrics": {"render_pages": [page_record(i) for i in range(1, len(plist) + 1)]}})
        for i, p in enumerate(plist, 1):
            planned[(fid, i)] = (plan, f"{container}/{p['kind']}/{p['mode']}/{p['alpha']}", expected_why(container, p))
    report = os.path.join(os.path.dirname(corpus), "run.json")
    with open(report, "w") as fh:
        json.dump({"files": files}, fh)
    return report, planned


COMPARED_ENV = ("os", "arch", "mupdf", "qpdf", "pillow", "features")


def judge(doc, planned, extra, version, expect, baseline=None):
    """The summary and its failures. `extra`: {(id, page): measures or
    reason} of the near-miss pages, measured here. `baseline`: an
    earlier run's summary on the product before the change, whose
    measures each page is held to with the gate's open-page growth
    thresholds (ci-regression.py OPEN_DPX_GROWTH / OPEN_MAD_GROWTH),
    per channel; without one nothing is judged and the run fails."""
    fails = []
    ref = doc["reference_check"]
    if version != expect:
        fails.append(f"the reference is MuPDF {version}, not the pinned {expect}")
    if not ref["passed"]:
        fails.append(f"the reference failed its probe check ({ref['failed']} of {ref['probes']}, "
                     f"max error {ref['max_error']}, {ref.get('reason')})")
    rows = {(r["id"], r["page"]): r for r in doc["pages"]}
    shas = {r["id"]: r.get("sha256") for r in doc["pages"]}
    for key in planned:
        if key not in rows:
            fails.append(f"{key[0]} page {key[1]}: not classified")
    for k, r in sorted(rows.items()):
        want = planned.get(k, (None, None, None))[0]
        if want == "in" and r["scope"] != "in":
            fails.append(f"{k[0]} page {k[1]}: built in scope, classified {r['scope']} ({r.get('why')})")
        if want in ("near_miss", "excluded") and r.get("why") != planned[k][2]:
            fails.append(f"{k[0]} page {k[1]}: built out of scope for {planned[k][2]}, classified "
                         f"{r['scope']} ({r.get('why')})")
    measures, not_comparable = {}, collections.Counter()
    for k, (plan, _, _) in sorted(planned.items()):
        if plan == "excluded":
            continue  # the reference was not checked there: classification only
        r = rows.get(k)
        if r is None:
            continue
        if plan == "in" and r["scope"] == "in":
            m, why = r.get("measures"), r.get("reason")
        else:
            m = extra.get(k) if isinstance(extra.get(k), dict) else None
            why = extra.get(k) if isinstance(extra.get(k), str) else None
        if m is None:
            not_comparable[(why or "not_run").split(":")[0]] += 1
            fails.append(f"{k[0]} page {k[1]}: not measured ({why or 'not run'})")
            continue
        measures[k] = m
    judged = {"in": 0, "near_miss": 0}
    base_pages = {}
    if baseline is None:
        fails.append("no baseline: nothing judged")
    else:
        diff = [x for x in COMPARED_ENV if baseline.get("env", {}).get(x) != doc["env"].get(x)]
        if baseline.get("policy") != cp.POLICY or baseline.get("settings") != cp.SETTINGS:
            fails.append("the baseline is of another policy or settings")
        elif diff:
            fails.append("the baseline's environment differs in " + ", ".join(
                f"{x} ({baseline['env'].get(x)} -> {doc['env'].get(x)})" for x in diff))
        else:
            base_pages = {(p["id"], p["page"]): p for p in baseline.get("pages") or []}
            if not base_pages:
                fails.append("the baseline has no pages")
    for k, m in sorted(measures.items()):
        b = base_pages.get(k)
        if not base_pages:
            break
        if b is None or b.get("sha256") != shas.get(k[0]):
            fails.append(f"{k[0]} page {k[1]}: not in the baseline (or another input)")
            continue
        grew = []
        for c in cp.CHANNELS:
            for mname, lim in (("dpx", cr.OPEN_DPX_GROWTH), ("mad", cr.OPEN_MAD_GROWTH)):
                key = f"{mname}_{c}"
                if m[key] > b["measures"][key] + lim:
                    grew.append(f"{key} {b['measures'][key]} -> {m[key]}")
        if grew:
            fails.append(f"{k[0]} page {k[1]} ({planned[k][0]}): " + ", ".join(grew))
        judged[planned[k][0]] += 1
    plan_in = sum(1 for v in planned.values() if v[0] == "in")
    plan_near = sum(1 for v in planned.values() if v[0] == "near_miss")
    # Without a baseline nothing is judged, which is its own failure;
    # with one, every planned page must have been.
    if baseline is not None and judged["in"] != plan_in:
        fails.append(f"{judged['in']} page(s) judged by the policy, {plan_in} planned")
    if baseline is not None and judged["near_miss"] != plan_near:
        fails.append(f"{judged['near_miss']} near miss(es) judged, {plan_near} planned")
    summary = {
        "policy": cp.POLICY, "settings": cp.SETTINGS, "env": {x: doc["env"].get(x) for x in COMPARED_ENV},
        "mupdf": version, "expected_mupdf": expect, "probe_check": ref,
        "pages": len(planned),
        "planned": dict(collections.Counter(v[0] for v in planned.values())),
        "found_in_scope": sum(1 for r in rows.values() if r["scope"] == "in"),
        "judged_by_policy": judged["in"], "near_misses_judged": judged["near_miss"],
        "old_rule": sum(1 for r in rows.values() if r["scope"] == "out"),
        "out_reasons": dict(collections.Counter(r["why"] for r in rows.values() if r["scope"] == "out")),
        "undetermined": sum(1 for r in rows.values() if r["scope"] == "undetermined"),
        "not_comparable": dict(not_comparable),
        "pages_measured": [{"id": k[0], "page": k[1], "sha256": shas.get(k[0]), "plan": planned[k][0],
                            "kind": planned[k][1], "measures": m} for k, m in sorted(measures.items())],
        "failures": fails,
    }
    return summary


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("kasane")
    ap.add_argument("--out", required=True)
    ap.add_argument("--expect-mupdf", required=True)
    ap.add_argument("--timeout", type=int, default=120)
    ap.add_argument("--baseline", help="the summary.json of a run on the product before the change")
    ap.add_argument("--write-baseline", help="write this run's summary as a baseline (refused on any failure "
                    "but the missing baseline)")
    a = ap.parse_args(argv)
    os.makedirs(a.out, exist_ok=True)
    corpus = os.path.join(a.out, "corpus")
    report, planned = build(corpus)
    os.environ["KASANE_CORPUS_DIR"] = corpus
    pol = os.path.join(a.out, "cmyk-policy.json")
    rc = cp.main([report, a.kasane, "--out", pol, "--timeout", str(a.timeout), "--jobs", "2"])
    if rc not in (0, cp.REFERENCE_FAILED) or not os.path.isfile(pol):
        print(f"ci-cmyk-policy: the policy stage failed (status {rc})")
        return 1
    with open(pol) as fh:
        doc = json.load(fh)
    extra = {}
    if doc["reference_check"]["passed"]:
        for r in doc["pages"]:
            if r["scope"] != "in" and planned.get((r["id"], r["page"]), ("",))[0] == "near_miss":
                try:
                    extra[(r["id"], r["page"])] = {k: round(v, 5) for k, v in cp.measure_page(
                        a.kasane, os.path.join(corpus, r["id"] + ".pdf"), r["page"], a.timeout).items()}
                except cp.NotComparable as e:
                    extra[(r["id"], r["page"])] = str(e)
    version = compat_env.tool_versions(mutool=cp.tool("MUTOOL", "mutool")).get("mupdf")
    base = None
    if a.baseline and os.path.isfile(a.baseline):
        with open(a.baseline) as fh:
            base = json.load(fh)
    s = judge(doc, planned, extra, version, a.expect_mupdf, base)
    with open(os.path.join(a.out, "summary.json"), "w") as fh:
        json.dump(s, fh, indent=1, sort_keys=True)
        fh.write("\n")
    if a.write_baseline:
        others = [f for f in s["failures"] if f != "no baseline: nothing judged"]
        if others:
            print("ci-cmyk-policy: baseline not written: the run has failures")
        else:
            with open(a.write_baseline, "w") as fh:
                json.dump({k: s[k] for k in ("policy", "settings", "env", "probe_check")}
                          | {"pages": s["pages_measured"]}, fh, indent=1, sort_keys=True)
                fh.write("\n")
            print(f"ci-cmyk-policy: baseline written: {a.write_baseline}")
    print(f"ci-cmyk-policy: MuPDF {version} (pinned {a.expect_mupdf}); probes "
          f"{'passed' if s['probe_check']['passed'] else 'FAILED'} ({s['probe_check']['probes']}); "
          f"{s['pages']} pages: planned {s['planned']}, {s['found_in_scope']} found in scope, "
          f"{s['judged_by_policy']} judged by the policy, {s['near_misses_judged']} near misses judged, "
          f"{s['old_rule']} left to the old rule, not comparable {s['not_comparable'] or 0}")
    for f in s["failures"]:
        print("FAIL:", f)
    return 1 if s["failures"] else 0


if __name__ == "__main__":
    sys.exit(main())
