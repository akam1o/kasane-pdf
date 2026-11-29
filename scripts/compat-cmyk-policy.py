#!/usr/bin/env python3
"""The DeviceCMYK group policy's measurements for a compatibility run
(policy `cmyk-group-v1`, docs/compat-evaluation.md § 3, "DeviceCMYK
group colour space").

    compat-cmyk-policy.py RUN.json KASANE --out POLICY.json [--summary SUMMARY.json]
        [--timeout 120] [--jobs 4] [--features FEATURES] [--commit SHA]

1. The reference is checked first: MuPDF with ICC colour management off
   (`mutool draw -N`) draws the synthetic probes of
   scripts/cmyk_group_spec.py, and every sample must be within
   PROBE_TOLERANCE of the colour computed there from the specification —
   DeviceCMYK blending on the in-scope probes, RGB blending on the near
   misses. A reference that fails it measures nothing: every page in
   scope is recorded not comparable (`reference_check_failed`).
2. Every page of every file of the run is classified from the file's
   structure (scripts/cmyk_group_scope.py): `in`, `out` or
   `undetermined`. Neither the file's name nor any render is read.
3. Each page in scope is drawn by kasane (the KASANE binary, built as
   the runner was) and by the reference at 300 dpi, in RGB, cropped to
   their common size (1 px of slack per axis, as compat-attribute.py),
   box-downsampled to the 72 dpi grid, and compared on four channels —
   grey (ITU-R 601, Pillow) and R, G, B — with the measures of
   compat-attribute.py: `dpx` (share of pixels differing by more than
   48) and `mad` (mean absolute difference, 0–255).

POLICY.json (ids, pages, scope, measures) belongs in the gitignored
compat/reports/ or a CI artifact; --summary writes counts only. The
mutool can be replaced through KASANE_ATTR_MUTOOL, qpdf through
KASANE_ATTR_QPDF (tests). Requires Pillow.

Exit status: 0; 3 when the reference failed its probe check (POLICY.json
is written, every page in scope not comparable); 2 when a PDF of the run
is missing; anything else is an error.
"""
import argparse
import collections
import concurrent.futures
import json
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compat_env  # noqa: E402
import cmyk_group_scope as scope_mod  # noqa: E402
import cmyk_group_spec as spec  # noqa: E402
from compat_verdict import finite  # noqa: E402

SCHEMA = 1
POLICY = scope_mod.POLICY
SETTINGS = scope_mod.SETTINGS
# The exit status when the reference fails its probe check (1 is
# Python's for an uncaught error).
REFERENCE_FAILED = 3
PROBE_TOLERANCE = SETTINGS["probe_tolerance"]
CHANNELS = tuple(SETTINGS["channels"])


def tool(name, default):
    return os.environ.get(f"KASANE_ATTR_{name}") or default


def corpus_path(fid):
    base = os.environ.get("KASANE_CORPUS_DIR") or os.path.join(os.path.dirname(os.path.dirname(
        os.path.abspath(__file__))), "compat", "corpus")
    for name in (fid + ".pdf", fid):
        p = os.path.join(base, name)
        if os.path.isfile(p):
            return p
    return None


class NotComparable(Exception):
    pass


def run(argv, what, timeout):
    try:
        r = subprocess.run(argv, capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        raise NotComparable(f"timeout:{what}")
    except OSError:
        raise NotComparable(f"not_runnable:{what}")
    if r.returncode != 0:
        raise NotComparable(f"failed:{what}")


def reference_argv(pdf, page, dpi, out):
    """The reference's command line; every page (`out` with %d) when
    `page` is None."""
    argv = [tool("MUTOOL", "mutool"), "draw", "-q", "-N", "-r", str(dpi), "-c", "rgb", "-o", out, pdf]
    return argv if page is None else argv + [str(page)]


def render(who, kasane, pdf, page, dpi, tmp, timeout):
    from PIL import Image
    out = os.path.join(tmp, f"{who}-{dpi}-{page}.png")
    if who == "kasane":
        run([kasane, "render", pdf, str(page), "--dpi", str(dpi), "--output", out], who, timeout)
    else:
        run(reference_argv(pdf, page, dpi, out), who, timeout)
    if not os.path.exists(out) or os.path.getsize(out) == 0:
        raise NotComparable(f"no_output:{who}")
    try:
        img = Image.open(out)
        img.load()
        # kasane's PNG is RGBA on white already composited (opaque); any
        # alpha left is put on white, as the runner does.
        if img.mode in ("RGBA", "LA"):
            bg = Image.new("RGBA", img.size, (255, 255, 255, 255))
            img = Image.alpha_composite(bg, img.convert("RGBA"))
        return img.convert("RGB")
    except Exception:
        raise NotComparable(f"unreadable:{who}")


def channel_measures(a, b):
    """dpx and mad per channel of two equal-size RGB images."""
    from PIL import ImageChops
    out = {}
    planes = {"grey": (a.convert("L"), b.convert("L"))}
    for i, c in enumerate(("r", "g", "b")):
        planes[c] = (a.getchannel(i), b.getchannel(i))
    n = max(1, a.width * a.height)
    for c in CHANNELS:
        h = ImageChops.difference(*planes[c]).histogram()
        out[f"dpx_{c}"] = sum(h[SETTINGS["delta"] + 1:]) / n
        out[f"mad_{c}"] = sum(i * k for i, k in enumerate(h)) / n
    return out


def measure_page(kasane, pdf, page, timeout):
    from PIL import Image
    with tempfile.TemporaryDirectory() as tmp:
        k = render("kasane", kasane, pdf, page, SETTINGS["dpi"], tmp, timeout)
        m = render("reference", kasane, pdf, page, SETTINGS["dpi"], tmp, timeout)
        w, h = min(k.width, m.width), min(k.height, m.height)
        slack = SETTINGS["size_slack_px"]
        if max(k.width, m.width) - w > slack or max(k.height, m.height) - h > slack:
            raise NotComparable("size_mismatch")
        k, m = (i if i.size == (w, h) else i.crop((0, 0, w, h)) for i in (k, m))
        gw = max(1, round(w * SETTINGS["grid_dpi"] / SETTINGS["dpi"]))
        gh = max(1, round(h * SETTINGS["grid_dpi"] / SETTINGS["dpi"]))
        return channel_measures(k.resize((gw, gh), Image.BOX), m.resize((gw, gh), Image.BOX))


# ---- the reference check -------------------------------------------------

def probe_sets():
    """(container, probes): the probes the reference is held to (the
    others are conditions the scope excludes, cmyk_group_spec.SPOT_KINDS),
    one file per container."""
    return [(c, [p for pairs in (spec.PAIRS, spec.OVER_PAIRS) for p in spec.probes(pairs) if p["validated"]])
            for c in spec.CONTAINERS]


def check_reference(timeout):
    """{"passed": bool, "probes": n, "failed": n, "max_error": e, "reason": …}"""
    from PIL import Image
    n = failed = worst = 0
    reason = None
    with tempfile.TemporaryDirectory() as tmp:
        for container, plist in probe_sets():
            pdf = os.path.join(tmp, f"{container}.pdf")
            with open(pdf, "wb") as fh:
                fh.write(spec.probe_pdf(container, plist))
            try:
                run(reference_argv(pdf, None, 72, os.path.join(tmp, f"{container}-%d.png")), "reference",
                    timeout)
            except NotComparable as e:
                n += len(plist)
                failed += len(plist)
                reason = reason or str(e)
                continue
            for i, p in enumerate(plist, 1):
                out = os.path.join(tmp, f"{container}-{i}.png")
                n += 1
                try:
                    img = Image.open(out).convert("RGB")
                    exp = spec.expected(container, p)
                    err = max(abs(a - b) for k, xy in spec.SAMPLES.items()
                              for a, b in zip(img.getpixel(xy), exp[k]))
                except (NotComparable, OSError, ValueError, IndexError) as e:
                    reason = reason or str(e)
                    failed += 1
                    continue
                worst = max(worst, err)
                if err > PROBE_TOLERANCE:
                    failed += 1
    return {"passed": n > 0 and failed == 0, "probes": n, "failed": failed, "max_error": worst,
            "reason": reason if failed else None}


# ---- the run -------------------------------------------------------------

def run_pages(f):
    """The pages of a file the runner compared (render_pages)."""
    pages = ((f.get("metrics") or {}).get("render_pages") or [])
    return sorted({p["page"] for p in pages if isinstance(p, dict) and isinstance(p.get("page"), int)})


def classify(f, timeout):
    pdf = corpus_path(f["id"])
    if pdf is None:
        return None, {"error": "not_fetched", "pages": {}}
    count = f.get("total_pages") if isinstance(f.get("total_pages"), int) and f.get("total_pages") > 0 else None
    return pdf, scope_mod.scope(pdf, count, qpdf=tool("QPDF", "qpdf"), timeout=timeout)


def assess_file(f, kasane, timeout, reference_ok):
    pdf, sc = classify(f, timeout)
    rows = []
    for pg in run_pages(f):
        s = sc["pages"].get(pg)
        if sc["error"] or s is None:
            rows.append({"id": f["id"], "sha256": f.get("sha256"), "page": pg, "scope": "undetermined",
                         "why": sc["error"] or "page_not_read"})
            continue
        row = {"id": f["id"], "sha256": f.get("sha256"), "page": pg, "scope": s["scope"], "why": s["why"]}
        if s["scope"] == "in":
            reason, m = None, None
            if not reference_ok:
                reason = "reference_check_failed"
            else:
                try:
                    m = {k: round(v, 5) for k, v in measure_page(kasane, pdf, pg, timeout).items()}
                    if not all(finite(v) for v in m.values()):
                        reason, m = "invalid_measure", None
                except NotComparable as e:
                    reason = str(e)
            row.update({"measures": m, "reason": reason})
        rows.append(row)
    return rows


def summary(doc):
    rows = doc["pages"]
    sc = collections.Counter(r["scope"] for r in rows)
    return {"schema": SCHEMA, "policy": POLICY, "settings": SETTINGS, "env": doc["env"],
            "reference_check": doc["reference_check"], "pages": len(rows),
            "scope": {k: sc.get(k, 0) for k in ("in", "out", "undetermined")},
            "undetermined_reasons": dict(collections.Counter(r["why"] for r in rows if r["scope"] == "undetermined")),
            "in_scope_not_comparable": sum(1 for r in rows if r["scope"] == "in" and r.get("reason"))}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("report")
    ap.add_argument("kasane")
    ap.add_argument("--out", required=True)
    ap.add_argument("--summary")
    ap.add_argument("--timeout", type=int, default=120)
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--features", default="")
    ap.add_argument("--commit")
    a = ap.parse_args(argv)
    with open(a.report) as fh:
        report = json.load(fh)
    env = compat_env.environment(commit=a.commit, features=a.features, mutool=tool("MUTOOL", "mutool"),
                                 qpdf=tool("QPDF", "qpdf"))
    # The measures are Pillow's (L conversion, BOX resampling).
    import PIL
    env["pillow"] = PIL.__version__
    ref = check_reference(a.timeout)
    files = [f for f in report["files"] if f.get("expect") == "pass"]
    with concurrent.futures.ThreadPoolExecutor(max(1, a.jobs)) as ex:
        rows = [r for rs in ex.map(lambda f: assess_file(f, a.kasane, a.timeout, ref["passed"]), files) for r in rs]
    doc = {"schema": SCHEMA, "policy": POLICY, "settings": SETTINGS, "env": env, "reference_check": ref,
           "source": os.path.basename(a.report), "pages": rows}
    with open(a.out, "w") as fh:
        json.dump(doc, fh, indent=1, sort_keys=True)
    s = summary(doc)
    if a.summary:
        with open(a.summary, "w") as fh:
            json.dump(s, fh, indent=1, sort_keys=True)
            fh.write("\n")
    print(f"compat-cmyk-policy: reference check {'passed' if ref['passed'] else 'FAILED'} "
          f"({ref['probes']} probes, {ref['failed']} failed, max error {ref['max_error']}); "
          f"{s['pages']} pages: " + ", ".join(f"{k} {v}" for k, v in s["scope"].items())
          + f"; {s['in_scope_not_comparable']} in scope not comparable")
    missing = sum(1 for r in rows if r["why"] == "not_fetched")
    if missing:
        print(f"compat-cmyk-policy: {missing} page(s) not classified: their PDF is not in the corpus directory")
        return 2
    return 0 if ref["passed"] else REFERENCE_FAILED


if __name__ == "__main__":
    sys.exit(main())
