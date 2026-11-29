"""Independent expectations for DeviceCMYK group blending, and the
synthetic probe pages they are checked on (docs/compat-evaluation.md
§ 3, "DeviceCMYK group colour space").

The colours are computed here from the specification's formulas, not by
kasane or by any renderer:
- separable blend functions B(cb, cs): ISO 32000-2 §11.3.5.2 (ISO 32000-1
  §11.3.5, Table 136), on additive values;
- subtractive spaces: components complemented before B and the result
  complemented back (ISO 32000-2 §11.3.4);
- basic compositing formula over an opaque backdrop (§11.3.3):
  Cr = (1 − αs)·Cb + αs·B(Cb, Cs);
- the group's colours interpreted in its colour space (§11.6.6, an
  isolated group or the page group, Table 147 /CS) and only then
  converted for display, DeviceCMYK → DeviceRGB by
  R = 1 − min(1, C + K) (ISO 32000-2 §10.4.2.5, ISO 32000-1 §10.3.5).

`rgb_blended` is the same picture blended after conversion (in RGB): what
a renderer that ignores the group's /CS draws. A probe's two models give
different colours on purpose, so a reference that ignores /CS is told
from one that honours it.

    python3 scripts/cmyk_group_spec.py PDF_DIR    # writes the probe PDFs (synthetic)
"""
import math
import os
import sys

MODES = ("Normal", "Multiply", "Screen", "Overlay", "Darken", "Lighten", "ColorDodge", "ColorBurn",
         "HardLight", "SoftLight", "Difference", "Exclusion")


def blend(mode, cb, cs):
    """§11.3.5.2, additive components in 0..1."""
    if mode == "Normal":
        return cs
    if mode == "Multiply":
        return cb * cs
    if mode == "Screen":
        return cb + cs - cb * cs
    if mode == "Overlay":
        return blend("HardLight", cs, cb)
    if mode == "Darken":
        return min(cb, cs)
    if mode == "Lighten":
        return max(cb, cs)
    if mode == "ColorDodge":
        if cb == 0:
            return 0.0
        return 1.0 if cs >= 1 else min(1.0, cb / (1 - cs))
    if mode == "ColorBurn":
        if cb >= 1:
            return 1.0
        return 0.0 if cs <= 0 else 1 - min(1.0, (1 - cb) / cs)
    if mode == "HardLight":
        return blend("Multiply", cb, 2 * cs) if cs <= 0.5 else blend("Screen", cb, 2 * cs - 1)
    if mode == "SoftLight":
        if cs <= 0.5:
            return cb - (1 - 2 * cs) * cb * (1 - cb)
        d = ((16 * cb - 12) * cb + 4) * cb if cb <= 0.25 else math.sqrt(cb)
        return cb + (2 * cs - 1) * (d - cb)
    if mode == "Difference":
        return abs(cb - cs)
    if mode == "Exclusion":
        return cb + cs - 2 * cb * cs
    raise ValueError(mode)


def composite(mode, alpha, cb, cs, subtractive):
    """§11.3.3 over an opaque backdrop; §11.3.4 complements for a
    subtractive space."""
    out = []
    for b, s in zip(cb, cs):
        if subtractive:
            b, s = 1 - b, 1 - s
        r = (1 - alpha) * b + alpha * blend(mode, b, s)
        out.append(1 - r if subtractive else r)
    return out


def cmyk_to_rgb(c):
    """§10.4.2.5 (ISO 32000-1 §10.3.5)."""
    k = c[3]
    return [1 - min(1.0, x + k) for x in c[:3]]


def to8(rgb):
    return tuple(int(round(min(1.0, max(0.0, v)) * 255)) for v in rgb)


def q8(c):
    """8-bit samples (an image, a mesh's vertex colours): §8.9.5."""
    return [round(x * 255) / 255 for x in c]


def grey_of(c):
    """A grey derived from a CMYK colour, for the DeviceGray probe."""
    return round(1 - min(1.0, 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2] + c[3]), 4)


def source(p):
    """The source colour at the overlap sample and its alpha (DeviceCMYK
    components):
    - a fill, a process DeviceN fill (tint through its function to the
      alternate, §7.10, §8.6.6.5, converted to the alternate inside a
      group with its own space, §11.7.3), a coloured tiling pattern's
      cell (§8.7.3.2): the colour;
    - a Separation fill of each process colourant, of the colour's own
      component as tint: that component alone (§8.6.6.4); a DeviceN
      /Cyan /Black fill: (c, 0, 0, k);
    - a DeviceGray fill: (0, 0, 0, 1 − g) (§10.4.2.3);
    - an image or a mesh shading with that colour in 8-bit samples;
    - an axial or radial shading (§8.7.4.5.3–4): interpolated linearly at
      the sample's pixel centre;
    - a luminosity soft mask of constant grey (§11.6.5.1; its group
      isolated or not, alike without blending inside); outside a mask
      group's painted area its backdrop /BC: [0], the default (Table
      142), gives alpha 0 (/BC [1], alpha 1, is not held to the check);
      or an image's
      /SMask of that grey (§11.6.5.3), multiplying the alpha; a mask
      group (DeviceGray) painted with a DeviceCMYK colour: its grey by
      §10.4.2.3."""
    kind = p.get("kind")
    cs, a = list(p["cs"]), p["alpha"]
    if kind in ("axial", "radial"):
        x, y = SAMPLES["overlap"][0] + 0.5, H - SAMPLES["overlap"][1] - 0.5
        if kind == "axial":
            t = (x - W // 2) / (W - W // 2)
        else:
            t = math.hypot(x - RADIAL[0], y - RADIAL[1]) / RADIAL[2]
        cs = [u + t * (v - u) for u, v in zip(p["cs0"], cs)]
    if kind == "gray":
        cs = [0, 0, 0, 1 - grey_of(p["cs"])]
    if kind in SEPARATIONS:
        i = SEPARATIONS[kind]
        cs = [p["cs"][i] if j == i else 0 for j in range(4)]
    if kind == "devicen-ck":
        cs = [p["cs"][0], 0, 0, p["cs"][3]]
    if kind in ("image", "image-smask", "mesh4", "mesh7"):
        cs = q8(cs)
    if kind == "smask":
        a *= MASK_GREY
    if kind in ("smask-bc0", "smask-noniso"):
        # The mask group covers x < MASK_COVER only; the sample is
        # outside it, where the mask is the backdrop /BC (default black):
        # alpha 0, the group isolated or not.
        a *= 0
    if kind == "smask-bc1":
        a *= 1
    if kind == "smask-cmyk":
        a *= grey_of(mask_colour(p))
    if kind == "image-smask":
        a *= round(MASK_GREY * 255) / 255
    return cs, a


def cmyk_blended(p):
    """The colour of the overlap when the group blends in DeviceCMYK."""
    cs, a = source(p)
    return to8(cmyk_to_rgb(composite(p["mode"], a, p["cb"], cs, True)))


def rgb_blended(p):
    """The same overlap blended in RGB after conversion (/CS ignored)."""
    cs, a = source(p)
    return to8(composite(p["mode"], a, cmyk_to_rgb(p["cb"]), cmyk_to_rgb(cs), False))


# Colour pairs (backdrop, source). In `PAIRS` every colour has
# C + K, M + K, Y + K <= 1; `OVER_PAIRS` exceed it (recorded apart: a
# reference may convert such colours on its own terms, see the doc).
PAIRS = (((0, 0, 0, 1), (0, 1, 0, 0)),
         ((0.2, 0.6, 0.1, 0.3), (0.5, 0.2, 0.4, 0.1)),
         ((0.7, 0.1, 0.3, 0), (0.1, 0.5, 0.6, 0.2)))
OVER_PAIRS = (((0.8, 0.3, 0.2, 0.5), (0.6, 0.7, 0.1, 0.6)),)
ALPHAS = (1.0, 0.6)

# Where the group is and what it says. `model`: which expectation
# applies — "cmyk" (blended in the group's DeviceCMYK, §11.3.4 / Table
# 147) or "rgb" (the near misses: no DeviceCMYK blending space applies).
CONTAINERS = {
    "page-cmyk": "cmyk",        # page group /CS /DeviceCMYK
    "form-cmyk": "cmyk",        # isolated, non-knockout form group /CS /DeviceCMYK
    "page-rgb": "rgb",          # page group /CS /DeviceRGB
    "form-rgb": "rgb",          # isolated form group /CS /DeviceRGB
    "form-nonisolated": "rgb",  # /CS /DeviceCMYK on a non-isolated group: inherited, not used (§11.6.6)
}

# Page geometry (points; 72 dpi pixels): the backdrop covers the page,
# the source its right half. Samples: backdrop only, and the overlap.
W, H = 40, 20
SAMPLES = {"backdrop": (10, 10), "overlap": (30, 10)}


MASK_GREY = 0.5
# Where the partial mask groups of the /BC probes end (points).
MASK_COVER = 25
# A radial shading's circles: both centred here (x, y in points), radius
# 0 to RADIAL[2].
RADIAL = (W // 2, H / 2, 20)
# Painting other than a plain fill, on a few modes.
SEPARATIONS = {"sep-cyan": 0, "sep-magenta": 1, "sep-yellow": 2, "sep-black": 3}
KINDS = ("axial", "radial", "mesh4", "mesh7", "devicen", "devicen-ck", *SEPARATIONS, "gray", "image", "tiling",
         "smask", "smask-bc0", "smask-noniso", "smask-cmyk")


def mask_colour(p):
    """The DeviceCMYK colour the smask-cmyk probe's mask group paints."""
    return tuple(round(0.5 * x, 4) for x in p["cb"])
# Probes the reference is not held to (`validated` False), each excluded
# from the policy's scope (scripts/cmyk_group_scope.py):
# - a DeviceN fill with a spot colourant: §11.7.3 lets a device keep the
#   spot as its own component or convert it to the alternate space, so
#   no single expectation exists (`spot_colourant`);
# - an image with a soft mask: MuPDF 1.28 combines it with a constant
#   alpha below 1 otherwise than the product of §11.3.7 (`image_smask`);
# - a mesh shading (types 4–7) painted by `sh` under a blend mode other
#   than Normal: MuPDF 1.28 blends outside the mesh too
#   (`mesh_shading_blend`).
SPOT_KINDS = ("devicen-spot", "image-smask", "smask-bc1")
KIND_MODES = ("Normal", "Multiply", "Screen", "Difference")


def probes(pairs=PAIRS):
    out = []
    for cb, cs in pairs:
        for alpha in ALPHAS:
            for mode in MODES:
                out.append({"kind": "fill", "mode": mode, "alpha": alpha, "cb": cb, "cs": cs, "validated": True})
            for kind in KINDS + SPOT_KINDS:
                for mode in KIND_MODES:
                    p = {"kind": kind, "mode": mode, "alpha": alpha, "cb": cb, "cs": cs}
                    if kind in ("axial", "radial"):
                        p["cs0"] = tuple(round(0.6 * x, 4) for x in cs)
                    p["validated"] = kind not in SPOT_KINDS and not (kind.startswith("mesh") and mode != "Normal")
                    out.append(p)
    return out


def _num(v):
    s = f"{v:.4f}".rstrip("0").rstrip(".")
    return s or "0"


def _k(c):
    return " ".join(_num(v) for v in c) + " k"


def probe_pdf(container, plist):
    """One page per probe. Synthetic: no input is read."""
    objs = []

    def add(body):
        objs.append(body)
        return len(objs)

    page_ids = []
    pages_id = 2  # reserved below
    add(b"")  # 1 catalog
    add(b"")  # 2 pages
    for p in plist:
        x0, x1 = W // 2, W
        extra, res_extra = "", ""
        kind = p.get("kind", "fill")
        if kind.startswith("smask"):
            cover = MASK_COVER if kind in ("smask-bc0", "smask-bc1", "smask-noniso") else W
            mb = (_k(mask_colour(p)) if kind == "smask-cmyk" else f"{_num(MASK_GREY)} g").encode() + \
                f" 0 0 {cover} {H} re f".encode()
            iso = "false" if kind == "smask-noniso" else "true"
            mform = add(f"<< /Type /XObject /Subtype /Form /BBox [0 0 {W} {H}] "
                        f"/Group << /S /Transparency /CS /DeviceGray /I {iso} >> /Length {len(mb)} >>\nstream\n"
                        .encode() + mb + b"\nendstream")
            bc = {"smask-bc0": " /BC [0]", "smask-bc1": " /BC [1]"}.get(kind, "")
            extra = f" /SMask << /Type /Mask /S /Luminosity /G {mform} 0 R{bc} >>"
        gs = add(f"<< /Type /ExtGState /BM /{p['mode']} /ca {_num(p['alpha'])} /CA {_num(p['alpha'])}{extra} >>"
                 .encode())
        if kind == "axial":
            fn = (f"<< /FunctionType 2 /Domain [0 1] /C0 [{' '.join(_num(v) for v in p['cs0'])}] "
                  f"/C1 [{' '.join(_num(v) for v in p['cs'])}] /N 1 >>")
            sh = add(f"<< /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [{x0} 0 {x1} 0] /Function {fn} "
                     f"/Extend [true true] >>".encode())
            paint = f"{x0} 0 {x1 - x0} {H} re W n /Sh0 sh"
            res_extra = f" /Shading << /Sh0 {sh} 0 R >>"
        elif kind == "devicen":
            # The process colourants by name (§11.7.3: inside a group with
            # its own colour space, converted to the alternate), an
            # identity tint transform (Type 4, §7.10.5).
            fb = b"{ }"
            fn = add(f"<< /FunctionType 4 /Domain [0 1 0 1 0 1 0 1] /Range [0 1 0 1 0 1 0 1] "
                     f"/Length {len(fb)} >>\nstream\n".encode() + fb + b"\nendstream")
            dn = add(f"[/DeviceN [/Cyan /Magenta /Yellow /Black] /DeviceCMYK {fn} 0 R]".encode())
            paint = f"/CS0 cs {' '.join(_num(v) for v in p['cs'])} scn {x0} 0 {x1 - x0} {H} re f"
            res_extra = f" /ColorSpace << /CS0 {dn} 0 R >>"
        elif kind == "radial":
            fn = (f"<< /FunctionType 2 /Domain [0 1] /C0 [{' '.join(_num(v) for v in p['cs0'])}] "
                  f"/C1 [{' '.join(_num(v) for v in p['cs'])}] /N 1 >>")
            cx, cy, r = RADIAL
            sh = add(f"<< /ShadingType 3 /ColorSpace /DeviceCMYK /Coords [{_num(cx)} {_num(cy)} 0 {_num(cx)} "
                     f"{_num(cy)} {_num(r)}] /Function {fn} /Extend [true true] >>".encode())
            paint = f"{x0} 0 {x1 - x0} {H} re W n /Sh0 sh"
            res_extra = f" /Shading << /Sh0 {sh} 0 R >>"
        elif kind in ("mesh4", "mesh7"):
            col = bytes(round(v * 255) for v in p["cs"])

            def pt(x, y):
                return (round(x / W * 65535)).to_bytes(2, "big") + (round(y / H * 65535)).to_bytes(2, "big")
            if kind == "mesh4":
                tri = [(x0, 0), (x1, 0), (x1, H), (x0, 0), (x1, H), (x0, H)]
                data = b"".join(b"\x00" + pt(x, y) + col for x, y in tri)
                head = "/ShadingType 4 /BitsPerFlag 8"
            else:
                # Tensor-product patch (§8.7.4.5.8): p_ij at u = i/3 across,
                # v = j/3 up, in the stream's order; four corner colours.
                order = [(0, 0), (0, 1), (0, 2), (0, 3), (1, 3), (2, 3), (3, 3), (3, 2), (3, 1), (3, 0), (2, 0),
                         (1, 0), (1, 1), (1, 2), (2, 2), (2, 1)]
                data = b"\x00" + b"".join(pt(x0 + i * (x1 - x0) / 3, j * H / 3) for i, j in order) + col * 4
                head = "/ShadingType 7 /BitsPerFlag 8"
            sh = add(f"<< {head} /ColorSpace /DeviceCMYK /BitsPerCoordinate 16 /BitsPerComponent 8 "
                     f"/Decode [0 {W} 0 {H} 0 1 0 1 0 1 0 1] /Length {len(data)} >>\nstream\n".encode()
                     + data + b"\nendstream")
            paint = f"/Sh0 sh"
            res_extra = f" /Shading << /Sh0 {sh} 0 R >>"
        elif kind in SEPARATIONS:
            # The process colourant by name, its tint transform sending
            # it to its own component (§11.7.3: then painting it directly
            # and through the alternate agree).
            i = SEPARATIONS[kind]
            c1 = " ".join("1" if j == i else "0" for j in range(4))
            fn = f"<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [{c1}] /N 1 >>"
            name = ("/Cyan", "/Magenta", "/Yellow", "/Black")[i]
            sp = add(f"[/Separation {name} /DeviceCMYK {fn}]".encode())
            paint = f"/CS0 cs {_num(p['cs'][i])} scn {x0} 0 {x1 - x0} {H} re f"
            res_extra = f" /ColorSpace << /CS0 {sp} 0 R >>"
        elif kind == "devicen-ck":
            fb = b"{ 0 0 3 -1 roll }"
            fn = add(f"<< /FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1 0 1] "
                     f"/Length {len(fb)} >>\nstream\n".encode() + fb + b"\nendstream")
            dn = add(f"[/DeviceN [/Cyan /Black] /DeviceCMYK {fn} 0 R]".encode())
            paint = f"/CS0 cs {_num(p['cs'][0])} {_num(p['cs'][3])} scn {x0} 0 {x1 - x0} {H} re f"
            res_extra = f" /ColorSpace << /CS0 {dn} 0 R >>"
        elif kind == "gray":
            paint = f"{_num(grey_of(p['cs']))} g {x0} 0 {x1 - x0} {H} re f"
        elif kind in ("image", "image-smask"):
            col = bytes(round(v * 255) for v in p["cs"])
            sm = ""
            if kind == "image-smask":
                g = bytes([round(MASK_GREY * 255)])
                smid = add(f"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray "
                           f"/BitsPerComponent 8 /Length 1 >>\nstream\n".encode() + g + b"\nendstream")
                sm = f" /SMask {smid} 0 R"
            im = add(f"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceCMYK "
                     f"/BitsPerComponent 8{sm} /Length 4 >>\nstream\n".encode() + col + b"\nendstream")
            paint = f"{x1 - x0} 0 0 {H} {x0} 0 cm /Im0 Do"
            res_extra = f" /XObject << /Im0 {im} 0 R >>"
        elif kind == "tiling":
            cell = f"{_k(p['cs'])} 0 0 4 4 re f".encode()
            pat = add(f"<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 4 4] /XStep 4 "
                      f"/YStep 4 /Resources << >> /Length {len(cell)} >>\nstream\n".encode() + cell
                      + b"\nendstream")
            paint = f"/Pattern cs /P0 scn {x0} 0 {x1 - x0} {H} re f"
            res_extra = f" /Pattern << /P0 {pat} 0 R >>"
        elif kind == "devicen-spot":
            fn = (f"<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] "
                  f"/C1 [{' '.join(_num(v) for v in p['cs'])}] /N 1 >>")
            dn = add(f"[/DeviceN [/ProbeSpot] /DeviceCMYK {fn}]".encode())
            paint = f"/CS0 cs 1 scn {x0} 0 {x1 - x0} {H} re f"
            res_extra = f" /ColorSpace << /CS0 {dn} 0 R >>"
        else:
            paint = f"{_k(p['cs'])} {x0} 0 {x1 - x0} {H} re f"
        draw = f"q {_k(p['cb'])} 0 0 {W} {H} re f Q q /GS0 gs {paint} Q"
        res = f"/ExtGState << /GS0 {gs} 0 R >>{res_extra}"
        group = ""
        if container.startswith("page-"):
            content = draw
            cs = "/DeviceCMYK" if container == "page-cmyk" else "/DeviceRGB"
            group = f"/Group << /S /Transparency /CS {cs} /I true >>"
            page_res = res
        else:
            cs = "/DeviceRGB" if container == "form-rgb" else "/DeviceCMYK"
            iso = "false" if container == "form-nonisolated" else "true"
            fbody = draw.encode()
            form = add(f"<< /Type /XObject /Subtype /Form /BBox [0 0 {W} {H}] /Resources << {res} >> "
                       f"/Group << /S /Transparency /CS {cs} /I {iso} /K false >> /Length {len(fbody)} >>\n"
                       f"stream\n".encode() + fbody + b"\nendstream")
            content = "/Fm0 Do"
            page_res = f"/XObject << /Fm0 {form} 0 R >>"
        cbody = content.encode()
        cid = add(f"<< /Length {len(cbody)} >>\nstream\n".encode() + cbody + b"\nendstream")
        page_ids.append(add(f"<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {W} {H}] "
                            f"/Resources << {page_res} >> {group} /Contents {cid} 0 R >>".encode()))
    objs[0] = b"<< /Type /Catalog /Pages 2 0 R >>"
    kids = " ".join(f"{i} 0 R" for i in page_ids)
    objs[1] = f"<< /Type /Pages /Kids [{kids}] /Count {len(page_ids)} >>".encode()
    out = bytearray(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")
    offs = []
    for i, body in enumerate(objs, 1):
        offs.append(len(out))
        out += f"{i} 0 obj\n".encode() + body + b"\nendobj\n"
    xref = len(out)
    out += f"xref\n0 {len(objs) + 1}\n0000000000 65535 f \n".encode()
    for o in offs:
        out += f"{o:010d} 00000 n \n".encode()
    out += f"trailer\n<< /Size {len(objs) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    return bytes(out)


def expected(container, p):
    model = CONTAINERS[container]
    return {"backdrop": to8(cmyk_to_rgb(p["cb"])),
            "overlap": cmyk_blended(p) if model == "cmyk" else rgb_blended(p)}


def main(argv):
    d = argv[1]
    os.makedirs(d, exist_ok=True)
    for c in CONTAINERS:
        for name, pairs in (("", PAIRS), ("-over", OVER_PAIRS)):
            with open(os.path.join(d, f"{c}{name}.pdf"), "wb") as fh:
                fh.write(probe_pdf(c, probes(pairs)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
