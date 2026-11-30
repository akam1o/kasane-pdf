#!/usr/bin/env python3
"""Tests for the DeviceCMYK group policy `cmyk-group-v1`
(docs/decisions/cmyk-group-reference.md, docs/compat-evaluation.md § 3):
its scope (scripts/cmyk_group_scope.py), the spec expectations and
probes (scripts/cmyk_group_spec.py), the stage
(scripts/compat-cmyk-policy.py) with fake renderers, and the gate
(scripts/ci-regression.py). Run by scripts/test_compat_evaluation.py,
which imports these cases; `real(kasane)` is its --real part (the
installed MuPDF and qpdf). Synthetic files only.

The scope tests need qpdf (skipped without it unless
KASANE_REQUIRE_QPDF=1 or KASANE_REQUIRE_PILLOW=1); the stage tests need
Pillow.
"""
import contextlib
import copy
import importlib.util
import io
import json
import os
import shutil
import stat
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import cmyk_group_scope as scope  # noqa: E402
import cmyk_group_spec as spec  # noqa: E402


def _load(name):
    s = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, name + ".py"))
    m = importlib.util.module_from_spec(s)
    s.loader.exec_module(m)
    return m


cr = _load("ci-regression")
cp = _load("compat-cmyk-policy")

HAVE_QPDF = shutil.which("qpdf") is not None
# CI (KASANE_REQUIRE_PILLOW=1, where qpdf is installed too): a missing
# qpdf fails instead of skipping.
if not HAVE_QPDF and "1" in (os.environ.get("KASANE_REQUIRE_QPDF"), os.environ.get("KASANE_REQUIRE_PILLOW")):
    raise RuntimeError("qpdf required")
try:
    import PIL  # noqa: F401
    HAVE_PIL = True
except ImportError:
    HAVE_PIL = False


# ---- synthetic files --------------------------------------------------------

def pdf(objs, pages):
    """A PDF of `objs` (bodies for objects 3…, as bytes or str; "$n" is
    object n's reference) and the page dictionaries `pages` (bodies
    without /Type or /Parent)."""
    bodies = [b"<< /Type /Catalog /Pages 2 0 R >>", b""]
    page_ids = []
    for o in objs:
        bodies.append(o.encode() if isinstance(o, str) else o)
    for p in pages:
        bodies.append(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 40 20] {p} >>".encode())
        page_ids.append(len(bodies))
    bodies[1] = (f"<< /Type /Pages /Kids [{' '.join(f'{i} 0 R' for i in page_ids)}] "
                 f"/Count {len(page_ids)} >>").encode()
    out = bytearray(b"%PDF-1.7\n")
    offs = []
    for i, b in enumerate(bodies, 1):
        offs.append(len(out))
        out += f"{i} 0 obj\n".encode() + b + b"\nendobj\n"
    x = len(out)
    out += f"xref\n0 {len(bodies) + 1}\n0000000000 65535 f \n".encode()
    out += b"".join(f"{o:010d} 00000 n \n".encode() for o in offs)
    out += f"trailer\n<< /Size {len(bodies) + 1} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n".encode()
    return bytes(out)


def stream(body, extra=""):
    b = body.encode() if isinstance(body, str) else body
    return f"<< {extra} /Length {len(b)} >>\nstream\n".encode() + b + b"\nendstream"


SCREEN = "<< /Type /ExtGState /BM /Screen >>"
MESH_SH = stream(b"\x00" * 3, "/ShadingType 4 /ColorSpace /DeviceCMYK /BitsPerCoordinate 8 /BitsPerComponent 8 "
                 "/BitsPerFlag 8 /Decode [0 1 0 1 0 1 0 1 0 1 0 1]")
CMYK_PAGE = "/Group << /S /Transparency /CS /DeviceCMYK /I true >>"


def one_page(content, res="", group=CMYK_PAGE, objs=()):
    """Objects 3…: `objs`, then the content stream; one page."""
    objs = list(objs)
    objs.append(stream(content))
    cid = len(objs) + 2
    return pdf(objs, [f"{group} /Resources << {res} >> /Contents {cid} 0 R"])


def classify(data, name="x.pdf", **kw):
    with tempfile.TemporaryDirectory() as d:
        p = os.path.join(d, name)
        with open(p, "wb") as fh:
            fh.write(data)
        return scope.scope(p, **kw)


@unittest.skipUnless(HAVE_QPDF, "qpdf not installed")
class Scope(unittest.TestCase):
    """In scope by structure and drawing conditions only; near misses out."""

    def scope1(self, data):
        r = classify(data)
        self.assertIsNone(r["error"])
        return r["pages"][1]["scope"], r["pages"][1]["why"]

    def test_probes_in_scope_exactly_when_validated_and_transparent(self):
        for container, model in spec.CONTAINERS.items():
            plist = spec.probes()
            r = classify(spec.probe_pdf(container, plist))
            self.assertIsNone(r["error"])
            for i, p in enumerate(plist, 1):
                transparent = p["mode"] != "Normal" or p["alpha"] < 1 or p["kind"].startswith("smask") or p["kind"] == "image-smask"
                want = model == "cmyk" and p["validated"] and transparent
                got = r["pages"][i]
                self.assertEqual(got["scope"] == "in", want, (container, p, got))
                if model == "rgb":
                    self.assertEqual(got["why"], "no_cmyk_group", (container, p))
                elif not p["validated"]:
                    self.assertTrue(got["why"].startswith("unvalidated:"), (p, got))

    def test_the_name_does_not_change_the_choice(self):
        data = spec.probe_pdf("page-cmyk", spec.probes()[:30])
        a = classify(data, "issue13520.pdf")
        b = classify(data, "renamed-anything.pdf")
        self.assertEqual(a, b)

    def test_near_misses(self):
        cases = {
            # The blending space itself.
            "knockout page group": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>",
                                             "/Group << /S /Transparency /CS /DeviceCMYK /K true >>", [SCREEN]),
                                    "out", "no_cmyk_group"),
            "ICCBased CMYK page group": (pdf([SCREEN, stream("", "/N 4"), stream("/G0 gs 0 1 0 0 k 0 0 40 20 re f")],
                                             ["/Group << /S /Transparency /CS [/ICCBased 4 0 R] >> "
                                              "/Resources << /ExtGState << /G0 3 0 R >> >> /Contents 5 0 R"]),
                                         "out", "no_cmyk_group"),
            "no group": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>", "", [SCREEN]),
                         "out", "no_cmyk_group"),
            "opaque CMYK page group": (one_page("0 1 0 0 k 0 0 40 20 re f"), "out", "cmyk_group_opaque"),
            "transparency declared, not painted": (one_page("0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>",
                                                            objs=[SCREEN]), "out", "cmyk_group_opaque"),
            "positive": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>", objs=[SCREEN]),
                         "in", "page_group_transparency"),
            "ca below 1": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>",
                                    objs=["<< /ca 0.5 >>"]), "in", "page_group_transparency"),
            # Colours the reference was not checked on.
            "DeviceRGB fill": (one_page("/G0 gs 1 0 0 rg 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>", objs=[SCREEN]),
                               "out", "unvalidated:device_rgb"),
            "DeviceRGB through cs": (one_page("/G0 gs /DeviceRGB cs 1 0 0 sc 0 0 40 20 re f",
                                              "/ExtGState << /G0 3 0 R >>", objs=[SCREEN]),
                                     "out", "unvalidated:device_rgb"),
            "DefaultCMYK": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f",
                                     "/ExtGState << /G0 3 0 R >> /ColorSpace << /DefaultCMYK [/ICCBased 4 0 R] >>",
                                     objs=[SCREEN, stream("", "/N 4")]), "out", "unvalidated:default_space"),
            "spot colourant": (one_page("/G0 gs /CS0 cs 1 scn 0 0 40 20 re f",
                                        "/ExtGState << /G0 3 0 R >> /ColorSpace << /CS0 4 0 R >>",
                                        objs=[SCREEN, "[/Separation /Spot1 /DeviceCMYK << /FunctionType 2 "
                                                      "/Domain [0 1] /C0 [0 0 0 0] /C1 [0 1 0 0] /N 1 >>]"]),
                               "out", "unvalidated:spot_colourant"),
            "process name, crossed tint transform": (
                one_page("/G0 gs /CS0 cs 1 scn 0 0 40 20 re f",
                         "/ExtGState << /G0 3 0 R >> /ColorSpace << /CS0 4 0 R >>",
                         objs=[SCREEN, "[/Separation /Magenta /DeviceCMYK << /FunctionType 2 /Domain [0 1] "
                                       "/C0 [0 0 0 0] /C1 [1 0 0 0] /N 1 >>]"]),
                "out", "unvalidated:process_tint_transform"),
            "process names, Type 4 identity": (
                one_page("/G0 gs /CS0 cs 0 1 scn 0 0 40 20 re f",
                         "/ExtGState << /G0 3 0 R >> /ColorSpace << /CS0 4 0 R >>",
                         objs=[SCREEN, "[/DeviceN [/Magenta /Black] /DeviceCMYK 5 0 R]",
                               stream("{ 0 3 1 roll 0 exch }", "/FunctionType 4 /Domain [0 1 0 1] "
                                      "/Range [0 1 0 1 0 1 0 1]")]),
                "in", "page_group_transparency"),
            "Indexed": (one_page("/G0 gs /CS0 cs 0 sc 0 0 40 20 re f",
                                 "/ExtGState << /G0 3 0 R >> /ColorSpace << /CS0 [/Indexed /DeviceCMYK 0 <00ff0000>] >>",
                                 objs=[SCREEN]), "out", "unvalidated:indexed"),
            "inline RGB image": (one_page(b"/G0 gs q 20 0 0 20 0 0 cm BI /W 1 /H 1 /CS /RGB /BPC 8 ID \xff\x00\x00 EI Q",
                                          "/ExtGState << /G0 3 0 R >>", objs=[SCREEN]), "out", "unvalidated:device_rgb"),
            "inline CMYK image": (one_page("/G0 gs q 20 0 0 20 0 0 cm BI /W 1 /H 1 /CS /CMYK /BPC 8 ID rgRG EI Q",
                                           "/ExtGState << /G0 3 0 R >>", objs=[SCREEN]), "in",
                                  "page_group_transparency"),
            "rg inside a string is not an operator": (one_page("/G0 gs BT (1 0 0 rg) Tj ET 0 1 0 0 k 0 0 40 20 re f",
                                                               "/ExtGState << /G0 3 0 R >>", objs=[SCREEN]),
                                                      "in", "page_group_transparency"),
            "transfer function": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>",
                                           objs=["<< /BM /Screen /TR 4 0 R >>",
                                                 "<< /FunctionType 2 /Domain [0 1] /N 2 >>"]),
                                  "out", "unvalidated:transfer"),
            "mesh under Screen": (one_page("/G0 gs /Sh0 sh", "/ExtGState << /G0 3 0 R >> /Shading << /Sh0 4 0 R >>",
                                           objs=[SCREEN, stream(b"\x00" * 3, "/ShadingType 4 /ColorSpace /DeviceCMYK "
                                                                "/BitsPerCoordinate 8 /BitsPerComponent 8 "
                                                                "/BitsPerFlag 8 /Decode [0 1 0 1 0 1 0 1 0 1 0 1]")]),
                                  "out", "unvalidated:mesh_shading_blend"),
            "mesh in Normal after a Screen that was restored": (
                one_page("q /G0 gs 0 1 0 0 k 0 0 40 20 re f Q /Sh0 sh",
                         "/ExtGState << /G0 3 0 R >> /Shading << /Sh0 4 0 R >>",
                         objs=[SCREEN, stream(b"\x00" * 3, "/ShadingType 4 /ColorSpace /DeviceCMYK "
                                              "/BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 "
                                              "/Decode [0 1 0 1 0 1 0 1 0 1 0 1]")]),
                "in", "page_group_transparency"),
            "image soft mask": (one_page("/G0 gs /Im0 Do", "/ExtGState << /G0 3 0 R >> /XObject << /Im0 4 0 R >>",
                                         objs=[SCREEN, stream(b"\x00\xff\x00\x00", "/Type /XObject /Subtype /Image "
                                                              "/Width 1 /Height 1 /ColorSpace /DeviceCMYK "
                                                              "/BitsPerComponent 8 /SMask 5 0 R"),
                                               stream(b"\x80", "/Type /XObject /Subtype /Image /Width 1 /Height 1 "
                                                      "/ColorSpace /DeviceGray /BitsPerComponent 8")]),
                                "out", "unvalidated:image_smask"),
            # Groups inside groups.
            "nested DeviceRGB isolated group": (
                one_page("/G0 gs /Fm0 Do", "/ExtGState << /G0 3 0 R >> /XObject << /Fm0 4 0 R >>",
                         objs=[SCREEN, stream("1 0 1 0 k 0 0 40 20 re f", "/Type /XObject /Subtype /Form "
                                              "/BBox [0 0 40 20] /Group << /S /Transparency /CS /DeviceRGB /I true >>")]),
                "out", "unvalidated:nested_group_space"),
            "CMYK form group declared, not painted": (
                one_page("0 0 1 rg 0 0 40 20 re f", "/XObject << /Fm0 3 0 R >>", "",
                         [stream("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                 "/Group << /S /Transparency /CS /DeviceCMYK /I true >> "
                                 "/Resources << /ExtGState << /G0 4 0 R >> >>"), SCREEN]),
                "out", "no_cmyk_group_painted"),
            "CMYK form group painted on a page without a group": (
                one_page("0 0 1 0 k 0 0 40 20 re f /Fm0 Do", "/XObject << /Fm0 3 0 R >>", "",
                         [stream("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                 "/Group << /S /Transparency /CS /DeviceCMYK /I true >> "
                                 "/Resources << /ExtGState << /G0 4 0 R >> >>"), SCREEN]),
                "in", "form_group_transparency"),
            "CMYK group blending inside a soft mask": (
                one_page("/M0 gs 0 1 0 0 k 0 0 40 20 re f",
                         "/ExtGState << /M0 << /SMask << /S /Luminosity /G 3 0 R >> >> >>", "",
                         [stream("/Fm0 Do", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                 "/Group << /S /Transparency /CS /DeviceGray /I true >> "
                                 "/Resources << /XObject << /Fm0 4 0 R >> >>"),
                          stream("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                 "/Group << /S /Transparency /CS /DeviceCMYK /I true >> "
                                 "/Resources << /ExtGState << /G0 5 0 R >> >>"), SCREEN]),
                "out", "no_cmyk_group"),
            # Review of #101: each was `in` before.
            "operands split across /Contents streams": (
                pdf([SCREEN, stream("/G0 gs /DeviceRGB"), stream("cs 1 0 0 sc 0 0 40 20 re f")],
                    [f"{CMYK_PAGE} /Resources << /ExtGState << /G0 3 0 R >> >> /Contents [4 0 R 5 0 R]"]),
                "out", "unvalidated:device_rgb"),
            "blend mode set in an earlier /Contents stream": (
                pdf([SCREEN, stream("/G0 gs"), MESH_SH, stream("/Sh0 sh")],
                    [f"{CMYK_PAGE} /Resources << /ExtGState << /G0 3 0 R >> /Shading << /Sh0 5 0 R >> >> "
                     "/Contents [4 0 R 6 0 R]"]),
                "out", "unvalidated:mesh_shading_blend"),
            "#xx-escaped XObject name": (
                one_page("/G0 gs /F#6d0 Do", "/ExtGState << /G0 3 0 R >> /XObject << /Fm0 4 0 R >>",
                         objs=[SCREEN, stream("1 0 0 rg 0 0 40 20 re f", "/Type /XObject /Subtype /Form "
                                              "/BBox [0 0 40 20]")]),
                "out", "unvalidated:device_rgb"),
            "an unresolved name": (one_page("/G0 gs /Nope Do 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>",
                                            objs=[SCREEN]), "out", "unvalidated:unresolved_name"),
            "one resource-less form under two resources": (
                one_page("/G0 gs /A Do /B Do", "/ExtGState << /G0 3 0 R >> /XObject << /A 4 0 R /B 5 0 R >>",
                         objs=[SCREEN,
                               stream("/F Do", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] /Resources << "
                                      "/XObject << /F 6 0 R >> /ColorSpace << /CS0 /DeviceCMYK >> >>"),
                               stream("/F Do", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] /Resources << "
                                      "/XObject << /F 6 0 R >> /ColorSpace << /CS0 /DeviceRGB >> >>"),
                               stream("/CS0 cs 1 0 0 sc 0 0 40 20 re f", "/Type /XObject /Subtype /Form "
                                      "/BBox [0 0 40 20]")]),
                "out", "unvalidated:device_rgb"),
            "/None colourant": (one_page("/G0 gs /CS0 cs 1 scn 0 0 40 20 re f",
                                         "/ExtGState << /G0 3 0 R >> /ColorSpace << /CS0 4 0 R >>",
                                         objs=[SCREEN, "[/Separation /None /DeviceCMYK << /FunctionType 2 "
                                                       "/Domain [0 1] /C0 [0 0 0 0] /C1 [0 0 0 0] /N 1 >>]"]),
                                "out", "unvalidated:none_colourant"),
            "overprint": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>",
                                   objs=["<< /ca 0.99 /OP true /op true /OPM 1 >>"]), "out", "unvalidated:overprint"),
            "Lab painted outside a CMYK form group": (
                one_page("/Lab0 cs 50 0 0 sc 0 0 40 20 re f /Fm0 Do",
                         "/ColorSpace << /Lab0 [/Lab << /WhitePoint [0.95 1 1.09] >>] >> /XObject << /Fm0 3 0 R >>",
                         "", [stream("/G0 gs 0 1 0 0 k 0 0 10 10 re f", "/Type /XObject /Subtype /Form "
                                     "/BBox [0 0 40 20] /Group << /S /Transparency /CS /DeviceCMYK /I true >> "
                                     "/Resources << /ExtGState << /G0 4 0 R >> >>"), SCREEN]),
                "out", "unvalidated:cie_based"),
            "a Type 3 glyph shared by Normal and Multiply": (
                one_page("/A Do /B Do", "/XObject << /A 3 0 R /B 4 0 R >>",
                         objs=[stream("BT /T3 1 Tf (a) Tj ET", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                      "/Resources << /Font << /T3 5 0 R >> >>"),
                               stream("/G0 gs BT /T3 1 Tf (a) Tj ET", "/Type /XObject /Subtype /Form "
                                      "/BBox [0 0 40 20] /Resources << /Font << /T3 5 0 R >> "
                                      "/ExtGState << /G0 7 0 R >> >>"),
                               "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] /FontMatrix [1 0 0 1 0 0] "
                               "/CharProcs << /a 6 0 R >> /Encoding << /Differences [97 /a] >> /FirstChar 97 "
                               "/LastChar 97 /Widths [1] /Resources << /Shading << /Sh0 8 0 R >> >> >>",
                               stream("1 0 d0 /Sh0 sh"), SCREEN, MESH_SH]),
                "out", "unvalidated:mesh_shading_blend"),
            "an alpha soft mask": (
                one_page("/M0 gs 0 1 0 0 k 0 0 40 20 re f",
                         "/ExtGState << /M0 << /SMask << /S /Alpha /G 3 0 R >> >> >>", objs=[
                             stream("0 0 0 1 k 0 0 40 20 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                    "/Group << /S /Transparency /CS /DeviceGray /I true >>")]),
                "out", "unvalidated:soft_mask_params"),
            "a luminosity soft mask painted in CMYK": (
                one_page("/M0 gs 0 1 0 0 k 0 0 40 20 re f",
                         "/ExtGState << /M0 << /SMask << /S /Luminosity /G 3 0 R >> >> >>", objs=[
                             stream("0.2 0.3 0.1 0.1 k 0 0 40 20 re f", "/Type /XObject /Subtype /Form "
                                    "/BBox [0 0 40 20] /Group << /S /Transparency /CS /DeviceGray /I true >>")]),
                "in", "page_group_transparency"),
            "a soft mask with a backdrop colour other than black": (
                one_page("/M0 gs 0 1 0 0 k 0 0 40 20 re f",
                         "/ExtGState << /M0 << /SMask << /S /Luminosity /G 3 0 R /BC [0.5] >> >> >>", objs=[
                             stream("0 g 0 0 10 10 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                    "/Group << /S /Transparency /CS /DeviceGray /I true >>")]),
                "out", "unvalidated:soft_mask_params"),
            "blending inside a soft mask's group": (
                one_page("/M0 gs 0 1 0 0 k 0 0 40 20 re f",
                         "/ExtGState << /M0 << /SMask << /S /Luminosity /G 3 0 R >> >> >>", objs=[
                             stream("0.8 g 0 0 40 20 re f /G0 gs 0.5 g 0 0 40 20 re f", "/Type /XObject /Subtype /Form "
                                    "/BBox [0 0 40 20] /Group << /S /Transparency /CS /DeviceGray /I true >> "
                                    "/Resources << /ExtGState << /G0 4 0 R >> >>"), "<< /BM /Multiply >>"]),
                "out", "unvalidated:soft_mask_blending"),
            "a shading pattern's soft mask": (
                one_page("/Pattern cs /P0 scn 0 0 40 20 re f /G0 gs 0 1 0 0 k 0 0 40 20 re f",
                         "/ExtGState << /G0 3 0 R >> /Pattern << /P0 4 0 R >>", objs=[
                             SCREEN, "<< /PatternType 2 /Shading << /ShadingType 2 /ColorSpace /DeviceCMYK "
                             "/Coords [0 0 40 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] "
                             "/C1 [0 1 0 0] /N 1 >> >> /ExtGState << /SMask << /S /Alpha /G 5 0 R >> >> >>",
                             stream("1 0 0 rg 0 0 40 20 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                                    "/Group << /S /Transparency /CS /DeviceGray /I true >>")]),
                "out", "unvalidated:device_rgb,soft_mask_params"),
            "a knockout group beside a CMYK form group": (
                one_page("/K0 Do /Fm0 Do", "/XObject << /K0 3 0 R /Fm0 4 0 R >>", "", [
                    stream("0 0 1 0 k 0 0 40 20 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                           "/Group << /S /Transparency /K true >>"),
                    stream("/G0 gs 0 1 0 0 k 0 0 10 10 re f", "/Type /XObject /Subtype /Form /BBox [0 0 40 20] "
                           "/Group << /S /Transparency /CS /DeviceCMYK /I true >> "
                           "/Resources << /ExtGState << /G0 5 0 R >> >>"), SCREEN]),
                "out", "unvalidated:knockout_group"),
            "a DeviceGray page group": (one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f /Fm0 Do",
                                                 "/ExtGState << /G0 3 0 R >> /XObject << /Fm0 4 0 R >>",
                                                 "/Group << /S /Transparency /CS /DeviceGray /I true >>", [SCREEN,
                                                 stream("/G0 gs 0 1 0 0 k 0 0 10 10 re f", "/Type /XObject /Subtype "
                                                        "/Form /BBox [0 0 40 20] /Group << /S /Transparency "
                                                        "/CS /DeviceCMYK /I true >> /Resources << /ExtGState "
                                                        "<< /G0 3 0 R >> >>")]),
                                        "out", "unvalidated:page_group_space"),
            "a soft mask painted in RGB": (
                one_page("/M0 gs 0 1 0 0 k 0 0 40 20 re f",
                         "/ExtGState << /M0 << /SMask << /S /Luminosity /G 3 0 R >> >> >>", objs=[
                             stream("0.5 0.5 0.5 rg 0 0 40 20 re f", "/Type /XObject /Subtype /Form "
                                    "/BBox [0 0 40 20] /Group << /S /Transparency /CS /DeviceGray /I true >>")]),
                "out", "unvalidated:device_rgb"),
            "a Type 4 tint transform direct at 0, 1/2 and 1 only": (
                one_page("/G0 gs /CS0 cs 0.3 scn 0 0 40 20 re f",
                         "/ExtGState << /G0 3 0 R >> /ColorSpace << /CS0 4 0 R >>",
                         objs=[SCREEN, "[/DeviceN [/Magenta] /DeviceCMYK 5 0 R]",
                               stream("{ dup 0.2 gt { dup 0.4 lt { pop 0.9 } if } if 0 exch 0 0 }",
                                      "/FunctionType 4 /Domain [0 1] /Range [0 1 0 1 0 1 0 1]")]),
                "out", "unvalidated:process_tint_transform"),
        }
        for name, (data, want, why) in cases.items():
            with self.subTest(name):
                self.assertEqual(self.scope1(data), (want, why))

    def test_undetermined(self):
        self.assertEqual(classify(b"%PDF-1.7\nnot a pdf at all")["error"], "qpdf_failed")
        good = one_page("/G0 gs 0 1 0 0 k 0 0 40 20 re f", "/ExtGState << /G0 3 0 R >>", objs=[SCREEN])
        self.assertEqual(classify(good, page_count=2)["error"], "page_count")
        # A content stream qpdf cannot decode.
        bad = pdf([SCREEN, stream("garbage", "/Filter /NoSuchFilter")],
                  [f"{CMYK_PAGE} /Resources << /ExtGState << /G0 3 0 R >> >> /Contents 4 0 R"])
        r = classify(bad)
        self.assertEqual(r["pages"][1]["scope"], "undetermined", r)
        # A budget reached.
        old = scope.MAX_OPERATORS
        scope.MAX_OPERATORS = 1
        try:
            r = classify(good)
        finally:
            scope.MAX_OPERATORS = old
        self.assertEqual(r["pages"][1], {"scope": "undetermined", "why": "operator_budget"})


class Tokens(unittest.TestCase):
    def ops(self, data):
        return [v for k, v in scope.tokens(data, self.length) if k == "op"]

    def test_strings_comments_and_inline_images(self):
        self.assertEqual(self.ops(b"(a (b) \\) rg) Tj % rg\n0 g"), [b"Tj", b"g"])
        self.assertEqual(self.ops(b"<72670a> Tj <</A 1>> BDC EMC"), [b"Tj", b"BDC", b"EMC"])
        # The data is skipped by its length, whatever it holds (" EI (").
        toks = list(scope.tokens(b"BI /W 2 /H 1 /CS /RGB /BPC 8 ID \x00 EI ( EI 0 k", self.length))
        self.assertEqual(toks[0], ("inline", {"/W": "2", "/H": "1", "/CS": "/RGB", "/BPC": "8"}))
        self.assertEqual([v for k, v in toks if k == "op"], [b"k"])
        # Names are decoded (§7.3.5), as qpdf writes the keys.
        self.assertIn(("name", "/Fm0"), list(scope.tokens(b"/F#6d0 Do", self.length)))
        # Data that does not end where its length says, or filtered data
        # (no length to skip by): undetermined, never guessed.
        for bad in (b"BI /W 1 /H 1 /CS /G /BPC 8 ID \x00\x01 EI", b"BI /W 1 /H 1 /CS /G /BPC 8 /F /AHx ID 00> EI"):
            with self.assertRaises(scope.Undetermined):
                list(scope.tokens(bad, self.length))

    @staticmethod
    def length(d):
        return scope.Scan(scope.Walk({})).inline_length({})(d)

    def test_postscript_functions(self):
        st = [0.25, 0.5]
        scope.ps_run(scope.ps_parse(b"{ 0 3 1 roll 0 exch }"), st, [1000])
        self.assertEqual(st, [0, 0.25, 0, 0.5])
        st = [0.3]
        scope.ps_run(scope.ps_parse(b"{ dup 0.5 gt { 1 sub } { 2 mul } ifelse }"), st, [1000])
        self.assertEqual(st, [0.6])


class Expectations(unittest.TestCase):
    """The spec model: the §11.3.4 example and the models' difference."""

    def test_magenta_under_black(self):
        p = {"kind": "fill", "mode": "Difference", "alpha": 1.0, "cb": (0, 0, 0, 1), "cs": (0, 1, 0, 0)}
        self.assertEqual(spec.cmyk_blended(p), (0, 255, 0))
        self.assertEqual(spec.rgb_blended(p), (255, 0, 255))
        p["mode"] = "Screen"
        self.assertEqual(spec.cmyk_blended(p), (255, 255, 255))

    def test_blend_functions_at_their_edges(self):
        self.assertEqual(spec.blend("ColorDodge", 0, 1), 0.0)
        self.assertEqual(spec.blend("ColorDodge", 0.5, 1), 1.0)
        self.assertEqual(spec.blend("ColorBurn", 1, 0), 1.0)
        self.assertEqual(spec.blend("ColorBurn", 0.5, 0), 0.0)
        self.assertAlmostEqual(spec.blend("SoftLight", 0.25, 1), 0.5)
        self.assertAlmostEqual(spec.blend("Overlay", 0.25, 0.5), 0.25)

    def test_probes_tell_the_models_apart(self):
        # Most validated probes in the CMYK containers expect another
        # colour than an RGB blend: a reference that ignores /CS fails.
        far = [p for p in spec.probes() if p["validated"]
               and max(abs(a - b) for a, b in zip(spec.cmyk_blended(p), spec.rgb_blended(p))) > 3 * cp.PROBE_TOLERANCE]
        self.assertGreater(len(far), 100)


# ---- the gate ---------------------------------------------------------------

E0 = {"schema": 2, "profile": "system", "version": 1, "isolation": "system", "inputs_sha256": None,
      "config_sha256": "0" * 64, "fonts_sha256": "1" * 64, "font_files": 53, "fontconfig": "2.17.1",
      "fontconfig_lib": "libfontconfig.so.1.16.1", "fontconfig_lib_sha256": "5" * 64,
      "freetype": "libfreetype.so.6.20.5", "freetype_sha256": "4" * 64, "poppler_build_sha256": "7" * 64}
ENV = {"commit": "c" * 40, "os": "linux-ubuntu-26.04", "arch": "x86_64", "features": "cjk-fallback",
       "poppler": "26.01.0", "mupdf": "1.27.0", "qpdf": "12.3.2", "pillow": "12.0.0", "reference": E0}
SHA = "a" * 64


def rpage(n, ssim, cssim):
    return {"page": n, "ssim": ssim, "mae": 0.01, "diff_px_ratio": 0.01,
            "quality": {"content_ssim": cssim, "ink_ours": 0.1, "ink_ref": 0.1, "sizes": [100, 100, 100, 100],
                        "diff_px_at_best_shift": 0.0}}


def rfile(fid, pages, sha=SHA):
    return {"id": fid, "sha256": sha, "expect": "pass", "verdict": "pass", "parse": {"class": "pass"},
            "render": {"class": "pass"}, "text": {"class": "pass"}, "rewrite": {"class": "pass"},
            "recovered": False, "render_approximate": True,
            "metrics": {"render_pages": pages, "text_char_f1": 1.0}}


def measures(mad=2.0, dpx=0.001, **over):
    m = {f"{k}_{c}": (dpx if k == "dpx" else mad) for c in cr.CMYK_CHANNELS for k in ("dpx", "mad")}
    m.update(over)
    return m


def poldoc(rows, env=ENV, passed=True):
    return {"schema": 1, "policy": scope.POLICY, "settings": copy.deepcopy(scope.SETTINGS), "env": dict(env),
            "reference_check": {"passed": passed, "probes": 10, "failed": 0 if passed else 3, "max_error": 1,
                                "reason": None},
            "pages": rows}


def prow(fid, pg, sc="in", m=None, reason=None, sha=SHA, why="page_group_transparency"):
    r = {"id": fid, "sha256": sha, "page": pg, "scope": sc, "why": why}
    if sc == "in":
        r.update({"measures": m, "reason": reason})
    return r


def gate(run_files, base_files, pol=None, polbase=None, require=True, env=None):
    env = ENV if env is None else env
    base = cr.summarize({"files": base_files}, None, ENV)
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        rc = cr.check({"files": run_files}, base, env=env, require_same_env=require,
                      cmyk_policy=pol, cmyk_policy_base=polbase)
    return rc, buf.getvalue()


class Gate(unittest.TestCase):
    """cmyk-group-v1 in ci-regression.py check."""

    B = [rfile("a", [rpage(1, 0.97, 0.93)]), rfile("b", [rpage(1, 0.99, 0.95)])]
    # The same pages, both SSIMs lower against Poppler.
    R = [rfile("a", [rpage(1, 0.955, 0.89)]), rfile("b", [rpage(1, 0.97, 0.90)])]

    def docs(self, now, was=None, a_scope="in", b_scope="out"):
        was = measures(1.7, 0.002) if was is None else was
        rb = [prow("a", 1, a_scope, was if a_scope == "in" else None), prow("b", 1, b_scope)]
        rr = [prow("a", 1, a_scope, now if a_scope == "in" else None), prow("b", 1, b_scope)]
        return poldoc(rr), poldoc(rb)

    def test_without_the_policy_both_drops_are_regressions(self):
        rc, out = gate(self.R, self.B)
        self.assertEqual(rc, 1)
        self.assertIn("REGRESSION: a: page 1 SSIM 0.97 -> 0.955", out)
        self.assertIn("REGRESSION: b: page 1 SSIM 0.99 -> 0.97", out)

    def test_in_scope_the_policy_judges_and_the_old_rule_is_reported(self):
        pol, base = self.docs(measures(1.1, 0.0005))
        rc, out = gate(self.R, self.B, pol, base)
        self.assertIn("old rule, superseded by cmyk-group-v1 (reported, not enforced): a: page 1 SSIM 0.97 -> 0.955",
                      out)
        self.assertIn("superseded by cmyk-group-v1 (reported, not enforced): a: page 1 content SSIM 0.93 -> 0.89", out)
        self.assertIn("improved: a: page 1 under cmyk-group-v1: mad_grey 1.7 -> 1.1", out)
        self.assertNotIn("REGRESSION: a:", out)
        # Out of scope: the old rule, enforced.
        self.assertIn("REGRESSION: b: page 1 SSIM 0.99 -> 0.97", out)
        self.assertEqual(rc, 1)

    def test_a_worse_page_under_the_policy_is_a_regression(self):
        for name, now in (("grey", measures(2.3, 0.002)), ("colour only", measures(1.7, 0.002, mad_r=2.3)),
                          ("dpx only", measures(1.7, 0.002, dpx_b=0.0041))):
            with self.subTest(name):
                pol, base = self.docs(now)
                rc, out = gate(self.R[:1], self.B[:1], pol, base)
                self.assertEqual(rc, 1, out)
                self.assertIn("REGRESSION: a: page 1 under cmyk-group-v1:", out)

    def test_within_the_thresholds_is_no_change(self):
        pol, base = self.docs(measures(2.2, 0.004))
        rc, out = gate(self.R[:1], self.B[:1], pol, base)
        self.assertEqual(rc, 0, out)

    def test_not_measured_is_never_a_pass(self):
        pol, base = self.docs(None)
        pol["pages"][0]["reason"] = "failed:reference"
        rc, out = gate(self.R[:1], self.B[:1], pol, base)
        self.assertEqual(rc, 1)
        self.assertIn("in scope of cmyk-group-v1, not measured (failed:reference)", out)
        # And the old rule is not superseded then.
        self.assertIn("REGRESSION: a: page 1 SSIM 0.97 -> 0.955", out)

    def test_a_failed_reference_check_judges_nothing(self):
        pol, base = self.docs(measures(1.1, 0.0005))
        pol["reference_check"] = {"passed": False, "probes": 10, "failed": 4, "max_error": 90, "reason": None}
        rc, out = gate(self.R[:1], self.B[:1], pol, base)
        self.assertEqual(rc, 1)
        self.assertIn("the reference failed its check on the probes", out)
        self.assertIn("REGRESSION: a: page 1 SSIM 0.97 -> 0.955", out)

    def test_undetermined_keeps_the_old_rule(self):
        pol, base = self.docs(None, a_scope="undetermined")
        rc, out = gate(self.R[:1], self.B[:1], pol, base)
        self.assertEqual(rc, 1)
        self.assertIn("REGRESSION: a: page 1 SSIM 0.97 -> 0.955", out)
        self.assertIn("scope undetermined on 1 page(s)", out)

    def test_scope_moving_for_the_same_input_is_a_regression(self):
        pol, base = self.docs(measures(1.1, 0.0005))
        pol["pages"][0] = prow("a", 1, "out", why="cmyk_group_opaque")
        rc, out = gate(self.R[:1], self.B[:1], pol, base)
        self.assertEqual(rc, 1)
        self.assertIn("in scope of cmyk-group-v1 in the baseline, out in the run", out)

    def test_another_input_keeps_the_old_rule(self):
        pol, base = self.docs(measures(1.1, 0.0005))
        run = [rfile("a", [rpage(1, 0.955, 0.89)], sha="b" * 64)]
        for r in pol["pages"]:
            r["sha256"] = "b" * 64
        rc, out = gate(run, self.B[:1], pol, base)
        self.assertEqual(rc, 1)
        self.assertIn("another input than the policy baseline's", out)
        self.assertIn("REGRESSION: a: page 1 SSIM 0.97 -> 0.955", out)

    def test_missing_measurement_or_other_environment(self):
        pol, base = self.docs(measures(1.1, 0.0005))
        rc, out = gate(self.R[:1], self.B[:1], None, base)
        self.assertEqual(rc, 1)
        self.assertIn("the baseline has policy measures, the run none", out)
        other = dict(ENV, mupdf="1.28.6")
        pol2 = poldoc(pol["pages"], env=other)
        rc, out = gate(self.R[:1], self.B[:1], pol2, base)
        self.assertEqual(rc, 1)
        self.assertIn("the environment differs from the policy baseline's in mupdf", out)
        # Without --require-same-env: a note, and the old rule.
        rc, out = gate(self.R[:1], self.B[:1], pol2, base, require=False)
        self.assertIn("note: cmyk-group-v1: not applied", out)

    def test_no_policy_baseline_keeps_the_old_rule(self):
        pol, _ = self.docs(measures(1.1, 0.0005))
        rc, out = gate(self.R[:1], self.B[:1], pol, None)
        self.assertEqual(rc, 1)
        self.assertIn("no policy baseline given", out)

    def test_in_scope_baseline_page_missing_from_the_measurement(self):
        pol, base = self.docs(measures(1.1, 0.0005))
        pol["pages"] = pol["pages"][1:]
        rc, out = gate(self.R[:1], self.B[:1], pol, base)
        self.assertEqual(rc, 1)
        self.assertIn("not classified in the run", out)

    def test_invalid_documents(self):
        pol, base = self.docs(measures(1.1, 0.0005))
        bad = []
        d = copy.deepcopy(pol); d["policy"] = "cmyk-group-v0"; bad.append(("policy id", d, None))  # noqa: E702
        d = copy.deepcopy(pol); d["settings"]["probe_tolerance"] = 12; bad.append(("looser probes", d, None))  # noqa: E702
        d = copy.deepcopy(pol); d["settings"]["reference_args"] = ["draw", "-c", "rgb"]; bad.append(("ICC on", d, None))  # noqa: E702,E501
        d = copy.deepcopy(pol); d["pages"][0]["measures"]["mad_r"] = 300; bad.append(("out of range", d, None))  # noqa: E702
        d = copy.deepcopy(pol); d["pages"][0]["measures"].pop("dpx_g"); bad.append(("a channel missing", d, None))  # noqa: E702,E501
        d = copy.deepcopy(pol); d["pages"].append(dict(d["pages"][0])); bad.append(("page twice", d, None))  # noqa: E702
        d = copy.deepcopy(pol); d["env"].pop("qpdf"); bad.append(("env", d, None))  # noqa: E702
        d = copy.deepcopy(base); d["reference_check"]["passed"] = False; bad.append(("baseline check", None, d))  # noqa: E702,E501
        d = copy.deepcopy(base); d["pages"][0].update(measures=None, reason="timeout:kasane")  # noqa: E702
        bad.append(("baseline unmeasured", None, d))
        for name, p, b in bad:
            with self.subTest(name):
                with self.assertRaises(cr.Invalid):
                    gate(self.R[:1], self.B[:1], p or pol, b or base)

    def test_policy_baseline_command(self):
        pol, _ = self.docs(measures(1.1, 0.0005))
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "m.json"), os.path.join(d, "b.json")
            with open(src, "w") as fh:
                json.dump(pol, fh)
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(cr.main(["ci-regression.py", "cmyk-policy-baseline", src, out]), 0)
            with open(out) as fh:
                b = json.load(fh)
            self.assertEqual([(r["id"], r["page"]) for r in b["pages"]], [("a", 1)])
            self.assertEqual(b["scope_counts"], {"in": 1, "out": 1, "undetermined": 0})
            pol["reference_check"]["passed"] = False
            with open(src, "w") as fh:
                json.dump(pol, fh)
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(cr.main(["ci-regression.py", "cmyk-policy-baseline", src, out]), 2)


# ---- the stage, with fake renderers -----------------------------------------

FAKE = r'''#!{python}
"""A fake kasane / mutool: draws a probe page from the spec model, as
KASANE_FAKE_<WHO> says (cmyk, rgb, colour, alpha, fail, hang,
fail-pages: fails on a single page only, cmyk-everywhere: blends every
container in DeviceCMYK); KASANE_FAKE_VERSION is the version it reports."""
import json, os, sys
sys.path.insert(0, {scripts!r})
import cmyk_group_spec as S
from PIL import Image
who = "KASANE" if os.path.basename(sys.argv[0]) == "kasane" else "MUTOOL"
mode = os.environ.get("KASANE_FAKE_" + who, "cmyk")
a = sys.argv[1:]
if a == ["-v"]:
    print("mutool version " + os.environ.get("KASANE_FAKE_VERSION", "9.9.9"))
    sys.exit(0)
if who == "KASANE":
    pdf, pages, dpi, out = a[1], [int(a[2])], int(a[a.index("--dpi") + 1]), a[a.index("--output") + 1]
else:
    if "-N" not in a:
        sys.exit(3)
    dpi, out = int(a[a.index("-r") + 1]), a[a.index("-o") + 1]
    pdf, pages = (a[-2], [int(a[-1])]) if a[-1].isdigit() else (a[-1], None)
if mode == "fail" or (mode == "fail-pages" and pages is not None):
    sys.exit(1)
if mode == "hang":
    import time
    time.sleep(60)
name = os.path.splitext(os.path.basename(pdf))[0]
if name in S.CONTAINERS:
    container = name
    plist = [p for pairs in (S.PAIRS, S.OVER_PAIRS) for p in S.probes(pairs) if p["validated"]]
else:
    with open(os.environ["KASANE_FAKE_PROBES"]) as fh:
        fp = json.load(fh)
    container, plist = fp[name] if isinstance(fp, dict) else fp
for page in pages or range(1, len(plist) + 1):
    p = dict(plist[page - 1])
    for k in ("cb", "cs", "cs0"):
        if k in p:
            p[k] = tuple(p[k])
    if mode == "alpha":
        p["alpha"] = 1.0 if p["alpha"] < 1 else 0.6
    exp = S.expected(container, p)
    over = S.rgb_blended(p) if mode == "rgb" else S.cmyk_blended(p) if mode == "cmyk-everywhere" else exp["overlap"]
    if mode == "colour":
        over = (min(255, over[0] + 60),) + tuple(over[1:])
    w, h = round(S.W * dpi / 72), round(S.H * dpi / 72)
    im = Image.new("RGB", (w, h), exp["backdrop"])
    im.paste(over, (w // 2, 0, w, h))
    im.save(out.replace("%d", str(page)) if pages is None else out)
'''


@unittest.skipUnless(HAVE_PIL and HAVE_QPDF, "Pillow and qpdf needed")
class Stage(unittest.TestCase):
    """compat-cmyk-policy.py end to end with fake renderers."""

    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.bin = os.path.join(self.d, "bin")
        self.corpus = os.path.join(self.d, "corpus")
        os.makedirs(self.bin)
        os.makedirs(self.corpus)
        for name in ("kasane", "mutool"):
            p = os.path.join(self.bin, name)
            with open(p, "w") as fh:
                fh.write(FAKE.format(python=sys.executable, scripts=HERE))
            os.chmod(p, os.stat(p).st_mode | stat.S_IEXEC)
        # The "corpus" file: in-scope probes of a DeviceCMYK page group
        # whose two models differ, and one RGB-group page (out).
        plist = [p for p in spec.probes() if p["validated"] and p["kind"] == "fill" and p["alpha"] < 1
                 and max(abs(a - b) for a, b in zip(spec.cmyk_blended(p), spec.rgb_blended(p))) > 30][:3]
        self.plist = plist
        with open(os.path.join(self.corpus, "probe.pdf"), "wb") as fh:
            fh.write(spec.probe_pdf("page-cmyk", plist))
        with open(os.path.join(self.corpus, "rgbpage.pdf"), "wb") as fh:
            fh.write(spec.probe_pdf("page-rgb", plist[:1]))
        self.probes = os.path.join(self.d, "probes.json")
        with open(self.probes, "w") as fh:
            json.dump(["page-cmyk", plist], fh)
        self.report = os.path.join(self.d, "run.json")
        with open(self.report, "w") as fh:
            json.dump({"files": [rfile("probe", [rpage(i, 0.9, 0.9) for i in range(1, len(plist) + 1)]),
                                 rfile("rgbpage", [rpage(1, 0.9, 0.9)], sha="b" * 64)]}, fh)

    def tearDown(self):
        shutil.rmtree(self.d)

    def stage(self, kasane="cmyk", mutool="cmyk"):
        env = {"KASANE_ATTR_MUTOOL": os.path.join(self.bin, "mutool"), "KASANE_CORPUS_DIR": self.corpus,
               "KASANE_FAKE_KASANE": kasane, "KASANE_FAKE_MUTOOL": mutool, "KASANE_FAKE_PROBES": self.probes}
        old = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        out = os.path.join(self.d, f"pol-{kasane}-{mutool}.json")
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                rc = cp.main([self.report, os.path.join(self.bin, "kasane"), "--out", out, "--timeout", "20",
                              "--jobs", "2", "--commit", "c" * 40])
        finally:
            for k, v in old.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v
        with open(out) as fh:
            return rc, json.load(fh)

    def test_scope_and_measures(self):
        rc, doc = self.stage()
        self.assertEqual(rc, 0)
        self.assertTrue(doc["reference_check"]["passed"], doc["reference_check"])
        rows = {(r["id"], r["page"]): r for r in doc["pages"]}
        self.assertEqual(rows[("rgbpage", 1)]["scope"], "out")
        for i in range(1, len(self.plist) + 1):
            r = rows[("probe", i)]
            self.assertEqual(r["scope"], "in")
            self.assertEqual(set(r["measures"].values()), {0.0}, r)
        cr.validate_cmyk_policy(doc, "run", baseline=True)

    def test_a_reference_that_ignores_cs_fails_its_check(self):
        rc, doc = self.stage(mutool="rgb")
        self.assertEqual(rc, cp.REFERENCE_FAILED)
        self.assertFalse(doc["reference_check"]["passed"])
        self.assertTrue(all(r.get("reason") == "reference_check_failed" for r in doc["pages"] if r["scope"] == "in"))
        with self.assertRaises(cr.Invalid):
            cr.validate_cmyk_policy(doc, "baseline", baseline=True)

    def test_a_failing_reference_is_not_comparable(self):
        rc, doc = self.stage(mutool="fail")
        self.assertFalse(doc["reference_check"]["passed"])
        self.assertTrue(doc["reference_check"]["reason"].startswith("failed:"))

    def test_kasane_mutations_are_detected_by_the_gate(self):
        _, good = self.stage()
        base = json.loads(json.dumps(good))
        runf = [rfile("probe", [rpage(i, 0.9, 0.9) for i in range(1, len(self.plist) + 1)]),
                rfile("rgbpage", [rpage(1, 0.9, 0.9)], sha="b" * 64)]
        for mode in ("rgb", "colour", "alpha"):
            with self.subTest(mode):
                rc, now = self.stage(kasane=mode)
                self.assertEqual(rc, 0)
                rc, out = gate(runf, runf, now, base)
                self.assertEqual(rc, 1, out)
                self.assertIn("under cmyk-group-v1:", out)
        rc, now = self.stage(kasane="fail")
        rows = [r for r in now["pages"] if r["scope"] == "in"]
        self.assertTrue(rows and all(r["measures"] is None and r["reason"] == "failed:kasane" for r in rows))
        rc, out = gate(runf, runf, now, base)
        self.assertEqual(rc, 1)
        self.assertIn("not measured (failed:kasane)", out)


# ---- the CI job's driver (scripts/ci-cmyk-policy.py), with fakes --------------

ci = _load("ci-cmyk-policy")


@unittest.skipUnless(HAVE_PIL and HAVE_QPDF, "Pillow and qpdf needed")
class CiJob(unittest.TestCase):
    """The pinned-reference job's decisions: what must fail does."""

    @classmethod
    def setUpClass(cls):
        cls.d = tempfile.mkdtemp()
        cls.bin = os.path.join(cls.d, "bin")
        os.makedirs(cls.bin)
        for name in ("kasane", "mutool"):
            p = os.path.join(cls.bin, name)
            with open(p, "w") as fh:
                fh.write(FAKE.format(python=sys.executable, scripts=HERE))
            os.chmod(p, os.stat(p).st_mode | stat.S_IEXEC)
        cls.probes = os.path.join(cls.d, "probes.json")
        with open(cls.probes, "w") as fh:
            json.dump({fid: [c, plist] for fid, c, plist, _ in ci.cases()}, fh)
        cls.base = os.path.join(cls.d, "base.json")
        rc, s = cls.job(cls, "base", write=True)
        assert s["failures"] == ["no baseline: nothing judged"], s["failures"]

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.d)

    def job(self, name, kasane="cmyk", mutool="cmyk", version="9.9.9", expect="9.9.9", base=True, write=False,
            timeout=20):
        env = {"KASANE_ATTR_MUTOOL": os.path.join(self.bin, "mutool"), "KASANE_FAKE_KASANE": kasane,
               "KASANE_FAKE_MUTOOL": mutool, "KASANE_FAKE_PROBES": self.probes, "KASANE_FAKE_VERSION": version}
        old = {k: os.environ.get(k) for k in list(env) + ["KASANE_CORPUS_DIR"]}
        os.environ.update(env)
        out = os.path.join(self.d, name)
        argv = [os.path.join(self.bin, "kasane"), "--out", out, "--expect-mupdf", expect, "--timeout", str(timeout)]
        if base and not write:
            argv += ["--baseline", self.base]
        if write:
            argv += ["--write-baseline", self.base]
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                rc = ci.main(argv)
        finally:
            for k, v in old.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v
        with open(os.path.join(out, "summary.json")) as fh:
            return rc, json.load(fh)

    def test_a_good_run_judges_every_planned_page(self):
        rc, s = self.job("good")
        self.assertEqual((rc, s["failures"]), (0, []))
        self.assertEqual(s["planned"], {"in": 24, "near_miss": 10, "excluded": 3})
        self.assertEqual((s["found_in_scope"], s["judged_by_policy"], s["near_misses_judged"]), (24, 24, 10))
        self.assertEqual(s["old_rule"], 13)
        self.assertEqual(s["not_comparable"], {})

    def failing(self, name, want, **kw):
        rc, s = self.job(name, **kw)
        self.assertEqual(rc, 1, s)
        self.assertTrue(any(want in f for f in s["failures"]), s["failures"])
        return s

    def test_another_reference_version(self):
        self.failing("version", "not the pinned", version="1.23.10", expect="9.9.9")

    def test_a_reference_failing_the_probes_is_not_replaced(self):
        s = self.failing("probes", "failed its probe check", mutool="rgb")
        self.assertFalse(s["probe_check"]["passed"])
        self.assertEqual(s["judged_by_policy"], 0)

    def test_a_reference_that_cannot_run_or_hangs(self):
        self.failing("refail", "failed its probe check", mutool="fail")
        s = self.failing("hang", "failed its probe check", mutool="hang", timeout=2)
        self.assertIn("timeout", s["probe_check"]["reason"])

    def test_planned_pages_not_judged(self):
        s = self.failing("pages", "not measured", mutool="fail-pages")
        self.assertTrue(any("judged by the policy, 24 planned" in f for f in s["failures"]))
        self.assertEqual(s["not_comparable"].get("failed"), 34)

    def test_wrong_colour_or_alpha(self):
        for mode in ("colour", "alpha", "rgb"):
            with self.subTest(mode):
                self.failing(f"k-{mode}", "(in): ", kasane=mode)

    def test_an_out_of_scope_regression(self):
        self.failing("everywhere", "(near_miss): ", kasane="cmyk-everywhere")

    def test_no_baseline(self):
        self.failing("nobase", "no baseline", base=False)

    def edited_baseline(self, name, edit, source):
        with open(source) as fh:
            b = json.load(fh)
        edit(b)
        path = os.path.join(self.d, name + "-base.json")
        with open(path, "w") as fh:
            json.dump(b, fh)
        return path

    def test_an_empty_or_another_baseline(self):
        saved = self.base
        try:
            for name, edit, want in (
                ("empty", lambda b: b.update(pages=[]), "the baseline has no pages"),
                ("nopages", lambda b: b.pop("pages"), "the baseline has no pages"),
                ("env", lambda b: b["env"].update(mupdf="1.0"), "environment differs in mupdf"),
                ("settings", lambda b: b["settings"].update(dpi=150), "another policy or settings"),
                ("sha", lambda b: [p.update(sha256="0" * 64) for p in b["pages"]], "not in the baseline"),
            ):
                with self.subTest(name):
                    type(self).base = self.edited_baseline(name, edit, saved)
                    s = self.failing(f"b-{name}", want)
                    self.assertTrue(any("judged by the policy, 24 planned" in f for f in s["failures"]), s["failures"])
        finally:
            type(self).base = saved

    def test_an_out_of_scope_page_for_another_reason(self):
        _, s = self.job("reason")
        with open(os.path.join(self.d, "reason", "cmyk-policy.json")) as fh:
            doc = json.load(fh)
        for r in doc["pages"]:
            if r["id"] == "synthetic-excluded":
                r["why"] = "unvalidated:overprint"
        report, planned = ci.build(os.path.join(self.d, "reason2", "corpus"))
        with open(self.base) as fh:
            base = json.load(fh)
        out = ci.judge(doc, planned, {}, "9.9.9", "9.9.9", base)
        self.assertTrue(any("built out of scope for unvalidated:spot_colourant" in f for f in out["failures"]),
                        out["failures"])

    def test_a_failing_run_writes_no_baseline(self):
        path = os.path.join(self.d, "never.json")
        env_saved = self.base
        try:
            type(self).base = path
            # (A wrong kasane cannot be told without a baseline: a baseline
            # comes from the product before a change, reviewed. A run whose
            # reference fails writes none.)
            rc, s = self.job("wfail", mutool="rgb", write=True)
        finally:
            type(self).base = env_saved
        self.assertFalse(os.path.exists(path))


# ---- the real renderers (--real) ---------------------------------------------

# The probe check's outcome by MuPDF version, as observed: 1.28.6 (macOS
# Homebrew) and 1.27.0 (Ubuntu 26.04, the nightly's) pass; 1.23.10
# (Ubuntu 24.04, the Full Gate's) fails it.
REFERENCE_OUTCOMES = {"1.28.6": True, "1.27.0": True, "1.23.10": False}

# The real mutool on a mutated copy of the file it is given.
WRAPPER = r'''#!{python}
import os, subprocess, sys
a = sys.argv[1:]
if a == ["-v"]:
    sys.exit(subprocess.run([{mutool!r}] + a).returncode)
paged = a[-1].isdigit()
src = a[-2] if paged else a[-1]
data = open(src, "rb").read()
mode = os.environ["KASANE_REAL_MUTATION"]
if mode == "ignore_cs":
    data = data.replace(b"/CS /DeviceCMYK /I true", b"/CS /DeviceRGB  /I true")
elif mode == "alpha":
    data = data.replace(b"/ca 0.6 /CA 0.6", b"/ca 0.8 /CA 0.8")
elif mode == "colour":
    data = data.replace(b"0.5 0.2 0.4 0.1 k", b"0.5 0.2 0.4 0.3 k")
dst = src + ".m.pdf"
open(dst, "wb").write(data)
rest = [dst, a[-1]] if paged else [dst]
sys.exit(subprocess.run([{mutool!r}] + a[:-2 if paged else -1] + rest).returncode)
'''

def real(kasane):
    """The installed MuPDF passes the probe check; the same MuPDF on probes
    whose /CS was rewritten (a reference ignoring it), or with a colour or
    an alpha changed, does not; and the stage measures a kasane-like
    renderer that ignores /CS far from the reference."""
    bad = []
    ref = cp.check_reference(120)
    version = cp.compat_env.tool_versions().get("mupdf")
    print(f"cmyk-group-v1 reference check (mutool {version}): {ref}")
    # The check's outcome on the MuPDF versions it was run on: one that
    # fails is not a reference of the policy (nothing in scope is then
    # judged), so a failure is an error only where it passed before.
    want = REFERENCE_OUTCOMES.get(version)
    if want is None:
        print(f"  MuPDF {version}: no recorded outcome (reported, not asserted)")
    elif ref["passed"] != want:
        bad.append(f"the reference check {'failed' if want else 'passed'} on MuPDF {version}: {ref}")
    with tempfile.TemporaryDirectory() as d:
        wrapper = os.path.join(d, "mutool")
        real_mutool = shutil.which("mutool")
        with open(wrapper, "w") as fh:
            fh.write(WRAPPER.format(python=sys.executable, mutool=real_mutool))
        os.chmod(wrapper, 0o755)
        old = os.environ.get("KASANE_ATTR_MUTOOL")
        os.environ["KASANE_ATTR_MUTOOL"] = wrapper
        try:
            for mode in ("ignore_cs", "alpha", "colour"):
                os.environ["KASANE_REAL_MUTATION"] = mode
                got = cp.check_reference(120)
                print(f"  probes drawn with a {mode} mutation: {got['failed']} of {got['probes']} fail")
                if got["passed"]:
                    bad.append(f"a reference with the {mode} mutation passed the check")
            # The page measure: the mutated drawing as "kasane", the real
            # MuPDF as the reference.
            os.environ["KASANE_REAL_MUTATION"] = "ignore_cs"
            kas = os.path.join(d, "kasane")
            with open(kas, "w") as fh:
                fh.write(f"#!{sys.executable}\n" + r'''import subprocess, sys
a = sys.argv[1:]
dpi, out = a[a.index("--dpi") + 1], a[a.index("--output") + 1]
sys.exit(subprocess.run([''' + repr(wrapper) + r''', "draw", "-q", "-N", "-r", dpi, "-c", "rgb", "-o", out, a[1], a[2]]).returncode)
''')
            os.chmod(kas, 0o755)
            os.environ["KASANE_ATTR_MUTOOL"] = real_mutool
            plist = [p for p in spec.probes() if p["validated"] and p["kind"] == "fill" and p["mode"] == "Difference"]
            pp = os.path.join(d, "probe.pdf")
            with open(pp, "wb") as fh:
                fh.write(spec.probe_pdf("page-cmyk", plist[:1]))
            m = cp.measure_page(kas, pp, 1, 120)
            print(f"  a renderer ignoring /CS against the reference: mad_grey {m['mad_grey']:.2f}, "
                  f"mad_g {m['mad_g']:.2f}")
            if m["mad_g"] <= cr.OPEN_MAD_GROWTH * 10:
                bad.append(f"ignoring /CS measured close to the reference: {m}")
        finally:
            if old is None:
                os.environ.pop("KASANE_ATTR_MUTOOL", None)
            else:
                os.environ["KASANE_ATTR_MUTOOL"] = old
    for b in bad:
        print("FAIL:", b)
    return 1 if bad else 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["--real"]:
        sys.exit(real(sys.argv[2] if len(sys.argv) > 2 else None))
    unittest.main()
