"""Which pages the DeviceCMYK group policy applies to (policy
`cmyk-group-v1`, docs/compat-evaluation.md § 3, "DeviceCMYK group
colour space"), decided from the file's structure and the operators of
its content streams alone — the file's name, its hash and any render
are not read.

A page is `in` scope when everything below holds:
1. It paints into a DeviceCMYK blending space: the page group, or an
   isolated (/I true) form group it invokes, that is a transparency
   group (/S /Transparency), not knockout (/K not true), with /CS
   /DeviceCMYK (ISO 32000-2 §11.3.4, §11.4.7, §11.6.6, Table 145 —
   ISO 32000-1 Table 147: /CS applies to isolated groups and the page
   group; a non-isolated group inherits its parent's).
2. Transparency is painted inside it: a `gs` with a blend mode other
   than /Normal or /Compatible, a /ca or /CA below 1, or a soft mask; or
   an image with /SMask or /SMaskInData.
3. Every colour painted inside it is one the reference was validated
   on (scripts/cmyk_group_spec.py, compat-cmyk-policy.py's check):
   DeviceCMYK and DeviceGray (operators k K g G, `cs` names, images,
   inline images, shadings), and Separation / DeviceN spaces whose
   colourants are all process ones (/Cyan /Magenta /Yellow /Black
   /None) with a DeviceCMYK alternate — §11.7.3: inside a group with
   its own colour space they are converted to the alternate. Image
   masks and the soft masks' own content (blended in the mask group's
   space, §11.6.5) are not colours of the group.
   Anything else is `out` (`unvalidated:<what>`): DeviceRGB (rg RG,
   `cs`, images) — RGB reaches CMYK through the device's black
   generation and undercolour removal (§10.4.2.4, installation-
   dependent), so there is no single expected colour; spot colourants
   (§11.7.3 lets a device keep them apart or convert them); CIE-based,
   Indexed and Default* spaces; transfer functions; a nested group of
   another colour space, or a knockout one; JPX images without a
   /ColorSpace.

`out` also when no DeviceCMYK blending space is painted (no group,
DeviceRGB, DeviceGray, ICCBased, a non-isolated or knockout one, a soft
mask's group) or nothing transparent is painted in it.

`undetermined` when the file cannot be read in full: qpdf fails or
times out (a password, a broken file), a stream it cannot decode, a
page count other than the run's, or more than the object, operator or
nesting budget for one page. An undetermined page is never judged by the
policy: the old rule applies, and the run records it.
"""
import base64
import itertools
import json
import math
import re
import subprocess

POLICY = "cmyk-group-v1"
# How the policy measures (scripts/compat-cmyk-policy.py). A run or a
# baseline measured with other settings is another policy, never
# compared with this one.
SETTINGS = {"reference": "mupdf", "reference_args": ["draw", "-N", "-c", "rgb"], "icc": False,
            "output": "rgb", "dpi": 300, "grid_dpi": 72, "channels": ["grey", "r", "g", "b"],
            "delta": 48, "size_slack_px": 1, "probe_tolerance": 6,
            # The scope's rules: raised with any change to what this
            # module classifies, so that measurements of other rules are
            # never compared.
            "scope_rules": 3}
MAX_OBJECTS = 200_000
MAX_OPERATORS = 5_000_000
MAX_DEPTH = 32
OPAQUE_MODES = ("/Normal", "/Compatible")
PROCESS = ("/Cyan", "/Magenta", "/Yellow", "/Black")
DEVICE_OK = ("/DeviceCMYK", "/DeviceGray")


class Undetermined(Exception):
    pass


def _qpdf(pdf, qpdf, timeout, data):
    argv = [qpdf, "--json=2", "--json-key=pages", "--json-key=qpdf"]
    argv += ["--json-stream-data=inline", "--decode-level=all"] if data else ["--json-stream-data=none"]
    try:
        r = subprocess.run(argv + [pdf], capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        raise Undetermined("qpdf_timeout")
    except OSError:
        raise Undetermined("qpdf_not_runnable")
    # 3: warnings (a repaired file): its structure is the one read.
    if r.returncode not in (0, 3):
        raise Undetermined("qpdf_failed")
    try:
        doc = json.loads(r.stdout)
        objects, streams = {}, {}
        for k, v in doc["qpdf"][1].items():
            if k.startswith("obj:"):
                ref = k[4:]
                if "stream" in v:
                    objects[ref] = v["stream"]["dict"]
                    if data:
                        streams[ref] = v["stream"].get("data")
                else:
                    objects[ref] = v.get("value")
        pages = [p["object"] for p in doc["pages"]]
    except (ValueError, KeyError, IndexError, TypeError, AttributeError):
        raise Undetermined("qpdf_output")
    return pages, objects, streams


def load(pdf, qpdf="qpdf", timeout=120):
    """(pages: [page dict ref], objects: {ref: value or stream dict})."""
    pages, objects, _ = _qpdf(pdf, qpdf, timeout, False)
    return pages, objects


def is_ref(v):
    return isinstance(v, str) and v.endswith(" R") and v[:1].isdigit()


class Walk:
    def __init__(self, objects, streams=None):
        self.objects, self.streams = objects, streams or {}
        self.visited = 0
        self.operators = 0

    def get(self, v):
        """A direct value; a missing object is null (ISO 32000-2 §7.3.10)."""
        hops = 0
        while is_ref(v):
            self.visited += 1
            hops += 1
            if self.visited > MAX_OBJECTS or hops > 64:
                raise Undetermined("object_budget")
            v = self.objects.get(v)
        return v

    def dict_(self, v):
        v = self.get(v)
        return v if isinstance(v, dict) else {}

    def num(self, v):
        v = self.get(v)
        return v if isinstance(v, (int, float)) and not isinstance(v, bool) else None

    def data(self, ref):
        """The decoded bytes of a stream object; Undetermined when qpdf
        could not decode it (a filter left in its dictionary)."""
        if not is_ref(ref):
            raise Undetermined("direct_stream")
        d = self.objects.get(ref)
        raw = self.streams.get(ref)
        if not isinstance(d, dict) or raw is None:
            raise Undetermined("stream_unreadable")
        f = self.get(d.get("/Filter"))
        if f not in (None, []):
            raise Undetermined("stream_undecodable")
        try:
            return base64.b64decode(raw)
        except ValueError:
            raise Undetermined("stream_unreadable")


def cmyk_group(w, d, page_group):
    """d's /Group is a DeviceCMYK blending space (point 1)."""
    g = w.dict_(d.get("/Group"))
    if w.get(g.get("/S")) != "/Transparency" or w.get(g.get("/CS")) != "/DeviceCMYK":
        return False
    if w.get(g.get("/K")) is True:
        return False
    return page_group or w.get(g.get("/I")) is True


def blend_mode(w, gs):
    """The ExtGState's blend mode (the first of an array, §11.6.3), or
    None when it sets none."""
    bm = w.get(gs.get("/BM"))
    if isinstance(bm, list):
        bm = next((m for m in (w.get(x) for x in bm) if isinstance(m, str)), None)
    return bm if isinstance(bm, str) else None


def transparent_gs(w, gs):
    bm = blend_mode(w, gs)
    if bm is not None and bm not in OPAQUE_MODES:
        return True
    for k in ("/ca", "/CA"):
        n = w.num(gs.get(k))
        if n is not None and n < 1:
            return True
    sm = w.get(gs.get("/SMask"))
    return sm is not None and sm != "/None"


# ---- the first pass: dictionaries only ------------------------------------

def reaches_cmyk_group(w, pd, res):
    """The page has a DeviceCMYK page group, or its resources (forms,
    patterns, Type 3 fonts, annotation appearances, recursively) hold an
    isolated DeviceCMYK form group. Cheap; decides whether the content
    is read at all."""
    if cmyk_group(w, pd, True):
        return True
    seen = set()
    todo = [res]
    annots = w.get(pd.get("/Annots"))
    for a in annots if isinstance(annots, list) else []:
        n = w.dict_(w.dict_(w.dict_(a).get("/AP")).get("/N"))
        todo += [{"/XObject": {"a": w.dict_(w.dict_(a).get("/AP")).get("/N")}}] if "/BBox" in n else \
            [{"/XObject": dict(n)}]
    while todo:
        r = w.dict_(todo.pop())
        for name in ("/XObject", "/Pattern", "/Font"):
            for v in w.dict_(r.get(name)).values():
                if is_ref(v):
                    if v in seen:
                        continue
                    seen.add(v)
                d = w.dict_(v)
                if w.get(d.get("/Subtype")) == "/Form" and cmyk_group(w, d, False):
                    return True
                if "/Resources" in d:
                    todo.append(d.get("/Resources"))
    return False


# ---- the second pass: content operators -----------------------------------

WS = b"\x00\t\n\x0c\r "
DELIM = b"()<>[]{}/%"
_NUM = re.compile(rb"[+-]?(\d+\.?\d*|\.\d+)$")
_HEX = re.compile(rb"#([0-9A-Fa-f]{2})")


def name_of(raw):
    """A name token as qpdf writes the key (§7.3.5: #xx decoded)."""
    return _HEX.sub(lambda m: bytes([int(m.group(1), 16)]), raw).decode("latin-1")


def _word(data, i):
    n = len(data)
    j = i
    while j < n and data[j] not in WS and data[j] not in DELIM:
        j += 1
    return data[i:j], j


def tokens(data, inline_length):
    """(kind, value): ("op", b"cs"), ("name", "/CS0") (decoded),
    ("num", 1.0), ("other", None) for strings, arrays' and dictionaries'
    brackets and booleans, and ("inline", {key: value}) for an inline
    image. The image's data is skipped by its length,
    `inline_length(dict)`, which raises Undetermined when it cannot be
    known; EI must follow it."""
    i, n = 0, len(data)
    while i < n:
        c = data[i]
        if c in WS:
            i += 1
        elif c == 0x25:  # %
            while i < n and data[i] not in b"\r\n":
                i += 1
        elif c == 0x28:  # (
            depth, i = 1, i + 1
            while i < n and depth:
                if data[i] == 0x5C:
                    i += 2
                    continue
                depth += {0x28: 1, 0x29: -1}.get(data[i], 0)
                i += 1
            yield "other", None
        elif c == 0x3C:  # <
            if data[i + 1:i + 2] == b"<":
                i += 2
            else:
                j = data.find(b">", i)
                i = n if j < 0 else j + 1
            yield "other", None
        elif c == 0x3E:  # >
            i += 2 if data[i + 1:i + 2] == b">" else 1
            yield "other", None
        elif c in b"[]{})":
            i += 1
            yield "other", None
        elif c == 0x2F:  # /
            word, j = _word(data, i + 1)
            yield "name", name_of(b"/" + word)
            i = j
        else:
            word, j = _word(data, i)
            i = max(j, i + 1)
            if _NUM.match(word):
                yield "num", float(word)
            elif word in (b"true", b"false", b"null"):
                yield "other", None
            elif word == b"BI":
                d, i = inline_dict(data, i)
                start = i
                i = start + inline_length(d)
                k = i
                while k < n and data[k] in WS:
                    k += 1
                if data[k:k + 2] != b"EI" or (k + 2 < n and data[k + 2] not in WS and data[k + 2] not in DELIM):
                    raise Undetermined("inline_image_end")
                i = k + 2
                yield "inline", d
            else:
                yield "op", word


def inline_dict(data, i):
    """The inline image dictionary up to ID, and the offset of its data
    (after ID and one white-space byte). Values: names (decoded),
    numbers, booleans as "true"/"false", arrays as ("array", [names])."""
    n = len(data)
    d, key, arr = {}, None, None
    while i < n:
        c = data[i]
        if c in WS:
            i += 1
            continue
        if c == 0x5B:
            arr, i = [], i + 1
            continue
        if c == 0x5D:
            val, arr, i = ("array", arr or []), None, i + 1
        elif c == 0x2F:
            word, i = _word(data, i + 1)
            val = name_of(b"/" + word)
            if arr is not None:
                arr.append(val)
                continue
        elif c in b"(<":
            if c == 0x3C and data[i + 1:i + 2] == b"<":
                raise Undetermined("inline_image_dict")
            j = data.find(b")" if c == 0x28 else b">", i)
            i = n if j < 0 else j + 1
            if arr is not None:
                continue
            val = None
        else:
            word, j = _word(data, i)
            i = max(j, i + 1)
            if word == b"ID":
                if key is not None:
                    raise Undetermined("inline_image_dict")
                return d, i + 1
            if arr is not None:
                continue
            val = word.decode("latin-1")
        if key is None:
            if not (isinstance(val, str) and val.startswith("/")):
                raise Undetermined("inline_image_dict")
            key = val
        else:
            d[key] = val
            key = None
    raise Undetermined("inline_image_dict")


INLINE_CS = {"/G": "/DeviceGray", "/DeviceGray": "/DeviceGray", "/CMYK": "/DeviceCMYK",
             "/DeviceCMYK": "/DeviceCMYK", "/RGB": "/DeviceRGB", "/DeviceRGB": "/DeviceRGB",
             "/I": "/Indexed", "/Indexed": "/Indexed"}
INLINE_KEYS = {"/W": "/Width", "/H": "/Height", "/BPC": "/BitsPerComponent", "/IM": "/ImageMask",
               "/CS": "/ColorSpace", "/F": "/Filter", "/D": "/Decode", "/DP": "/DecodeParms"}


def inline_full(d):
    return {INLINE_KEYS.get(k, k): v for k, v in d.items()}


# ---- functions (the tint transforms of process colourants) ----------------

PS_OPS_1 = {"abs": abs, "neg": lambda a: -a, "ceiling": math.ceil, "floor": math.floor,
            "round": lambda a: math.floor(a + 0.5), "truncate": math.trunc, "sqrt": math.sqrt,
            "sin": lambda a: math.sin(math.radians(a)), "cos": lambda a: math.cos(math.radians(a)),
            "ln": math.log, "log": math.log10, "cvi": lambda a: int(a), "cvr": float}
PS_OPS_2 = {"add": lambda a, b: a + b, "sub": lambda a, b: a - b, "mul": lambda a, b: a * b,
            "div": lambda a, b: a / b, "idiv": lambda a, b: int(a / b), "mod": lambda a, b: int(math.fmod(a, b)),
            "exp": lambda a, b: a ** b, "atan": lambda a, b: math.degrees(math.atan2(a, b)) % 360,
            "eq": lambda a, b: a == b, "ne": lambda a, b: a != b, "gt": lambda a, b: a > b,
            "ge": lambda a, b: a >= b, "lt": lambda a, b: a < b, "le": lambda a, b: a <= b,
            "and": lambda a, b: a & b if not isinstance(a, bool) else a and b,
            "or": lambda a, b: a | b if not isinstance(a, bool) else a or b,
            "xor": lambda a, b: a ^ b, "bitshift": lambda a, b: a << b if b >= 0 else a >> -b}


def ps_parse(data):
    """A Type 4 function's program (§7.10.5) as nested lists."""
    toks = re.findall(rb"[{}]|[^\s{}]+", data)
    stack = [[]]
    for t in toks:
        if t == b"{":
            stack.append([])
        elif t == b"}":
            if len(stack) < 2:
                raise ValueError("brace")
            inner = stack.pop()
            stack[-1].append(inner)
        else:
            stack[-1].append(t.decode("latin-1"))
    if len(stack) != 1 or len(stack[0]) != 1 or not isinstance(stack[0][0], list):
        raise ValueError("program")
    return stack[0][0]


def ps_run(prog, st, budget):
    for t in prog:
        budget[0] -= 1
        if budget[0] < 0:
            raise ValueError("budget")
        if isinstance(t, list):
            st.append(t)
        elif t in PS_OPS_1:
            st.append(PS_OPS_1[t](st.pop()))
        elif t in PS_OPS_2:
            b, a = st.pop(), st.pop()
            st.append(PS_OPS_2[t](a, b))
        elif t == "not":
            a = st.pop()
            st.append(not a if isinstance(a, bool) else ~a)
        elif t in ("true", "false"):
            st.append(t == "true")
        elif t == "dup":
            st.append(st[-1])
        elif t == "pop":
            st.pop()
        elif t == "exch":
            st[-1], st[-2] = st[-2], st[-1]
        elif t == "copy":
            n = int(st.pop())
            if n:
                st.extend(st[-n:])
        elif t == "index":
            st.append(st[-1 - int(st.pop())])
        elif t == "roll":
            j, n = int(st.pop()), int(st.pop())
            if n:
                seg = st[-n:]
                j %= n
                st[-n:] = seg[-j:] + seg[:-j] if j else seg
        elif t == "if":
            proc, c = st.pop(), st.pop()
            if c:
                ps_run(proc, st, budget)
        elif t == "ifelse":
            p2, p1, c = st.pop(), st.pop(), st.pop()
            ps_run(p1 if c else p2, st, budget)
        else:
            st.append(float(t))


def function(w, fn, xs):
    """Evaluate a Type 2 or Type 4 function (§7.10.3, §7.10.5); None
    for any other or on an error."""
    d = w.dict_(fn)
    ft = w.num(d.get("/FunctionType"))
    try:
        dom = [w.num(x) for x in w.get(d.get("/Domain"))]
        xs = [min(max(x, dom[2 * i]), dom[2 * i + 1]) for i, x in enumerate(xs)]
        if ft == 2 and len(xs) == 1:
            c0 = [w.num(x) for x in (w.get(d.get("/C0")) or [0.0])]
            c1 = [w.num(x) for x in (w.get(d.get("/C1")) or [1.0])]
            n = w.num(d.get("/N"))
            out = [a + xs[0] ** n * (b - a) for a, b in zip(c0, c1)]
        elif ft == 4 and is_ref(fn):
            st = list(xs)
            ps_run(ps_parse(w.data(fn)), st, [100_000])
            out = [float(v) for v in st]
        else:
            return None
        rng = w.get(d.get("/Range"))
        if isinstance(rng, list):
            r = [w.num(x) for x in rng]
            out = [min(max(v, r[2 * i]), r[2 * i + 1]) for i, v in enumerate(out)]
        return out
    except (TypeError, ValueError, IndexError, ZeroDivisionError, OverflowError, AttributeError):
        return None


def direct_tint(w, names, fn):
    """The tint transform sends each named process colourant to its own
    CMYK component and nothing else (checked on a grid of each input —
    steps of 1/16 for one or two inputs, 1/8 for three, 1/4 for four —
    within 1/255; a Type 2 function is determined by fewer points, a
    Type 4 program is not, so the grid is what is checked)."""
    if fn is None or not 1 <= len(names) <= 4:
        return False
    comp = {"/Cyan": 0, "/Magenta": 1, "/Yellow": 2, "/Black": 3}
    steps = {1: 16, 2: 16, 3: 8, 4: 4}[len(names)]
    grid = [k / steps for k in range(steps + 1)]
    for xs in itertools.product(grid, repeat=len(names)):
        out = function(w, fn, list(xs))
        if out is None or len(out) != 4:
            return False
        want = [0.0] * 4
        for n, x in zip(names, xs):
            if n in comp:
                want[comp[n]] = min(1.0, want[comp[n]] + x)
        if any(abs(a - b) > 1 / 255 for a, b in zip(out, want)):
            return False
    return True


COMPONENTS = {"/DeviceGray": 1, "/DeviceRGB": 3, "/DeviceCMYK": 4, "/CalGray": 1, "/CalRGB": 3, "/Lab": 3,
              "/Indexed": 1, "/Separation": 1}


class Scan:
    """One page's content, interpreted far enough to know what it paints:
    `groups` ([where, transparent] per DeviceCMYK group) and
    `unvalidated` (what was painted that the reference was not checked
    on — anywhere on the page, inside a group or not: the policy judges
    the whole page against the reference)."""

    def __init__(self, w):
        self.w = w
        self.groups = []
        self.unvalidated = set()
        self.scanned = set()  # (content, resources, context, blend) already read
        self.fonts = set()
        self.mask_contexts = []

    def bad(self, what):
        self.unvalidated.add(what)

    def components(self, cs, res):
        w = self.w
        cs = w.get(cs)
        if isinstance(cs, str):
            cs = INLINE_CS.get(cs, cs)
            if cs in COMPONENTS:
                return COMPONENTS[cs]
            named = w.dict_(w.dict_(res).get("/ColorSpace")).get(cs)
            return None if named is None else self.components(named, {})
        if isinstance(cs, tuple) and cs[0] == "array":
            cs = cs[1]
        if isinstance(cs, list) and cs:
            fam = w.get(cs[0])
            fam = INLINE_CS.get(fam, fam)
            if fam == "/ICCBased" and len(cs) > 1:
                return w.num(w.dict_(cs[1]).get("/N"))
            if fam == "/DeviceN" and len(cs) > 1 and isinstance(w.get(cs[1]), list):
                return len(w.get(cs[1]))
            return COMPONENTS.get(fam)
        return None

    def inline_length(self, res):
        def length(d):
            d = inline_full(d)
            # Filtered data has no length of its own to skip by: any
            # filtered inline image leaves the page undetermined (broad,
            # but never a guess).
            if d.get("/Filter") is not None:
                raise Undetermined("inline_image_filtered")
            try:
                wdt, hgt = int(float(d["/Width"])), int(float(d["/Height"]))
            except (KeyError, ValueError, TypeError):
                raise Undetermined("inline_image_dict")
            if d.get("/ImageMask") == "true":
                bpc, nc = 1, 1
            else:
                try:
                    bpc = int(float(d.get("/BitsPerComponent")))
                except (TypeError, ValueError):
                    raise Undetermined("inline_image_dict")
                nc = self.components(d.get("/ColorSpace"), res)
            if not nc or bpc not in (1, 2, 4, 8, 16) or wdt < 0 or hgt < 0:
                raise Undetermined("inline_image_dict")
            return hgt * ((wdt * nc * bpc + 7) // 8)
        return length

    def space(self, cs, res):
        """Check one colour space a painting operator uses."""
        w = self.w
        cs = w.get(cs)
        if isinstance(cs, str):
            if cs in DEVICE_OK or cs == "/Pattern":
                return
            if cs == "/DeviceRGB":
                return self.bad("device_rgb")
            named = w.dict_(w.dict_(res).get("/ColorSpace")).get(cs)
            if named is None:
                return self.bad("unresolved_name")
            return self.space(named, {})
        if not isinstance(cs, list) or not cs:
            return self.bad("unknown_space")
        fam = w.get(cs[0])
        if fam == "/Pattern":
            if len(cs) > 1:
                self.space(cs[1], res)
            return
        if fam in ("/Separation", "/DeviceN") and len(cs) > 2:
            names = w.get(cs[1])
            names = names if isinstance(names, list) else [names]
            names = [w.get(x) for x in names]
            if "/None" in names:
                # §8.6.6.4: paints nothing; not among the probes.
                return self.bad("none_colourant")
            if any(x not in PROCESS for x in names):
                return self.bad("spot_colourant")
            if w.get(cs[2]) != "/DeviceCMYK":
                return self.bad("process_alternate")
            # A device may paint process colourants named here directly
            # or through the alternate (§11.7.3); the two agree only when
            # the tint transform maps each to its own component.
            if not direct_tint(w, names, cs[3] if len(cs) > 3 else None):
                return self.bad("process_tint_transform")
            return
        self.bad({"/ICCBased": "cie_based", "/CalRGB": "cie_based", "/CalGray": "cie_based", "/Lab": "cie_based",
                  "/Indexed": "indexed"}.get(fam, "unknown_space"))

    def check_res(self, res):
        cs = self.w.dict_(self.w.dict_(res).get("/ColorSpace"))
        if any(k in cs for k in ("/DefaultCMYK", "/DefaultGray", "/DefaultRGB")):
            self.bad("default_space")

    def gs(self, gsd, inside):
        w = self.w
        if inside and transparent_gs(w, gsd):
            inside[1] = True
        if any(w.get(gsd.get(k)) not in (None, "/Identity", "/Default") for k in ("/TR", "/TR2")):
            self.bad("transfer")
        # Overprint is device-dependent (§11.7.4); not among the probes.
        if any(w.get(gsd.get(k)) is True for k in ("/OP", "/op")):
            self.bad("overprint")

    def soft_mask(self, gsd, res, depth):
        """A soft mask (§11.6.5.2): the probes checked a luminosity mask
        whose group is DeviceGray, without /TR, with /BC absent or its
        default [0] (Table 144); its content's colours are checked like
        the page's, and the DeviceCMYK groups it holds are recorded
        apart."""
        w = self.w
        sm = w.dict_(gsd.get("/SMask"))
        if not sm:
            return
        ref = sm.get("/G")
        g = w.dict_(ref)
        bc = w.get(sm.get("/BC"))
        default_bc = bc is None or (isinstance(bc, list) and len(bc) == 1 and w.num(bc[0]) == 0)
        if w.get(sm.get("/S")) != "/Luminosity" or not default_bc or \
                w.get(sm.get("/TR")) not in (None, "/Identity") or \
                w.get(w.dict_(g.get("/Group")).get("/CS")) != "/DeviceGray":
            self.bad("soft_mask_params")
        if w.get(w.dict_(g.get("/Group")).get("/K")) is True:
            self.bad("soft_mask_params")
        if g and is_ref(ref):
            # The mask group's own content: its colours are checked; it
            # may not blend (not among the probes) — then an isolated and
            # a non-isolated mask group composite alike over the opaque
            # backdrop (§11.6.5.1, §11.4.8 for Normal).
            before = len(self.groups)
            mctx = ["mask", False]
            # Kept alive: its id is part of the scan's cache keys.
            self.mask_contexts.append(mctx)
            self.content(ref, w.data(ref), g.get("/Resources") if "/Resources" in g else res, mctx, depth + 1)
            if mctx[1]:
                self.bad("soft_mask_blending")
            for ctx in self.groups[before:]:
                ctx[0] = "mask_" + ctx[0]

    def image(self, d, res, inside):
        w = self.w
        if w.get(d.get("/SMask")) not in (None, "/None") or (w.num(d.get("/SMaskInData")) or 0) > 0:
            if inside:
                inside[1] = True
            # Not among the probes: the reference combines an image's
            # soft mask with a constant alpha below 1 otherwise.
            self.bad("image_smask")
        if w.get(d.get("/ImageMask")) is True:
            return
        if "/ColorSpace" not in d:
            return self.bad("image_without_space")
        self.space(d.get("/ColorSpace"), res)

    def shading(self, sh, res, blend):
        d = self.w.dict_(sh)
        self.space(d.get("/ColorSpace"), res)
        # Not among the probes: the reference paints a mesh under a
        # blend mode other than Normal outside the mesh as well.
        if blend and (self.w.num(d.get("/ShadingType")) or 0) >= 4:
            self.bad("mesh_shading_blend")

    def form(self, ref, res, inside, depth, blend=False):
        """A form XObject: a group of its own (its content starts in
        Normal, §11.6.6), or painted in place."""
        w = self.w
        d = w.dict_(ref)
        fres = d.get("/Resources") if "/Resources" in d else res
        g = w.dict_(d.get("/Group"))
        if w.get(g.get("/S")) == "/Transparency":
            if cmyk_group(w, d, False):
                ctx = ["form", False]
                self.groups.append(ctx)
                self.content(ref, w.data(ref), fres, ctx, depth + 1)
                return
            # Not among the probes, anywhere on the page: knockout
            # groups, isolated groups of another colour space.
            if w.get(g.get("/K")) is True:
                self.bad("knockout_group")
            elif w.get(g.get("/I")) is True and "/CS" in g:
                self.bad("nested_group_space")
            self.content(ref, w.data(ref), fres, inside, depth + 1)
            return
        self.content(ref, w.data(ref), fres, inside, depth + 1, blend)

    def content(self, key, data, res, inside, depth, blend=False):
        """Read one content stream (or the page's streams joined, §7.8.2).
        `blend`: a blend mode other than Normal is in effect when it
        starts (the graphics state it inherits)."""
        w = self.w
        if depth > MAX_DEPTH:
            raise Undetermined("nesting_budget")
        r = w.dict_(res)
        seen = (key, id(r), id(inside) if inside else None, blend)
        if seen in self.scanned:
            return
        self.scanned.add(seen)
        stack, ever = [], blend
        self.check_res(r)

        def lookup(cat, name):
            v = w.dict_(r.get(cat)).get(name)
            if v is None or w.get(v) is None:
                self.bad("unresolved_name")
                return None
            return v

        operands = []
        for kind, val in tokens(data, self.inline_length(r)):
            if kind != "op" and kind != "inline":
                operands.append(val if kind != "other" else None)
                continue
            w.operators += 1
            if w.operators > MAX_OPERATORS:
                raise Undetermined("operator_budget")
            last = operands[-1] if operands else None
            operands = []
            if kind == "inline":
                self.inline(val, r)
                continue
            name = last if isinstance(last, str) else None
            if val == b"q":
                stack.append(blend)
            elif val == b"Q":
                blend = stack.pop() if stack else blend
            elif val in (b"rg", b"RG"):
                self.bad("device_rgb")
            elif val in (b"cs", b"CS"):
                if name:
                    self.space(name, r)
            elif val in (b"scn", b"SCN"):
                if name:
                    ref_ = lookup("/Pattern", name)
                    if ref_ is not None:
                        self.pattern(ref_, w.dict_(ref_), r, inside, depth, blend)
            elif val == b"sh":
                if name:
                    sh = lookup("/Shading", name)
                    if sh is not None:
                        self.shading(sh, r, blend)
            elif val == b"gs":
                if name:
                    gsd = w.dict_(lookup("/ExtGState", name))
                    self.gs(gsd, inside)
                    self.soft_mask(gsd, r, depth)
                    bm = blend_mode(w, gsd)
                    if bm is not None:
                        blend = bm not in OPAQUE_MODES
                        ever = ever or blend
            elif val == b"Do":
                if name:
                    x = lookup("/XObject", name)
                    xd = w.dict_(x)
                    st = w.get(xd.get("/Subtype"))
                    if st == "/Image":
                        self.image(xd, r, inside)
                    elif st == "/Form" and is_ref(x):
                        self.form(x, r, inside, depth, blend)
                    elif x is not None and st != "/PS":
                        self.bad("unresolved_name")
        # Type 3 fonts: every glyph procedure, with the font's resources.
        # Glyphs paint in the state of the text that shows them: any
        # blend mode this stream set.
        for f in w.dict_(r.get("/Font")).values():
            fd = w.dict_(f)
            mark = (f if is_ref(f) else id(fd), id(inside) if inside else None, ever)
            if w.get(fd.get("/Subtype")) != "/Type3" or mark in self.fonts:
                continue
            self.fonts.add(mark)
            fres = fd.get("/Resources") if "/Resources" in fd else res
            for proc in w.dict_(fd.get("/CharProcs")).values():
                if is_ref(proc):
                    self.content(proc, w.data(proc), fres, inside, depth + 1, ever)

    def pattern(self, ref, pat, res, inside, depth, blend):
        w = self.w
        pt = w.num(pat.get("/PatternType"))
        if pt == 1 and is_ref(ref):
            # A tiling pattern's cell paints in the current group.
            self.content(ref, w.data(ref), pat.get("/Resources") if "/Resources" in pat else res, inside,
                         depth + 1, blend)
        elif pt == 2:
            gsd = w.dict_(pat.get("/ExtGState"))
            bm = blend_mode(w, gsd)
            self.shading(pat.get("/Shading"), res, blend if bm is None else bm not in OPAQUE_MODES)
            self.gs(gsd, inside)
            self.soft_mask(gsd, res, depth)
        else:
            self.bad("unresolved_name")

    def inline(self, d, res):
        d = inline_full(d)
        if d.get("/ImageMask") == "true":
            return
        cs = d.get("/ColorSpace")
        if isinstance(cs, tuple):
            return self.bad("indexed" if cs[1][:1] in (["/I"], ["/Indexed"]) else "unknown_space")
        if not isinstance(cs, str):
            return self.bad("unknown_space")
        dev = INLINE_CS.get(cs)
        if dev == "/Indexed":
            return self.bad("indexed")
        self.space(dev or cs, res)

    def page(self, ref, pd, res):
        w = self.w
        ctx = ["page", False] if cmyk_group(w, pd, True) else None
        if ctx:
            self.groups.append(ctx)
        g = w.dict_(pd.get("/Group"))
        if w.get(g.get("/S")) == "/Transparency":
            if w.get(g.get("/K")) is True:
                self.bad("knockout_group")
            elif w.get(g.get("/CS")) not in (None, "/DeviceCMYK", "/DeviceRGB"):
                self.bad("page_group_space")
        contents = w.get(pd.get("/Contents"))
        refs = contents if isinstance(contents, list) else [pd.get("/Contents")] if contents is not None else []
        # §7.8.2: the streams of an array are one content stream; a split
        # may fall between any two tokens.
        data = b"\n".join(w.data(c) for c in refs)
        self.content(("contents", ref), data, res, ctx, 0)
        annots = w.get(pd.get("/Annots"))
        for a in annots if isinstance(annots, list) else []:
            ap = w.dict_(w.dict_(a).get("/AP"))
            n = w.dict_(ap.get("/N"))
            # /N is a form, or a dictionary of appearance states (Table 170).
            for s in [ap.get("/N")] if "/BBox" in n else list(n.values()):
                if is_ref(s) and w.get(w.dict_(s).get("/Subtype")) == "/Form":
                    self.form(s, res, ctx, 0)


def inherited(w, page_ref):
    """The page's /Resources, inherited through /Parent (Table 31)."""
    d = w.dict_(page_ref)
    hops = 0
    while True:
        if "/Resources" in d:
            return d.get("/Resources")
        p = d.get("/Parent")
        hops += 1
        if p is None or hops > 64:
            return None
        d = w.dict_(p)


def scope(pdf, page_count=None, qpdf="qpdf", timeout=120):
    """{"error": None or why, "pages": {page (1-based): {"scope": in|out|undetermined, "why": str}}}."""
    try:
        pages, objects, _ = _qpdf(pdf, qpdf, timeout, False)
    except Undetermined as e:
        return {"error": str(e), "pages": {}}
    if page_count is not None and len(pages) != page_count:
        return {"error": "page_count", "pages": {}}
    out, candidates = {}, []
    for i, ref in enumerate(pages, 1):
        w = Walk(objects)
        try:
            hit = reaches_cmyk_group(w, w.dict_(ref), inherited(w, ref))
        except Undetermined as e:
            out[i] = {"scope": "undetermined", "why": str(e)}
            continue
        if hit:
            candidates.append((i, ref))
        else:
            out[i] = {"scope": "out", "why": "no_cmyk_group"}
    if candidates:
        try:
            _, objects, streams = _qpdf(pdf, qpdf, timeout, True)
        except Undetermined as e:
            for i, _ in candidates:
                out[i] = {"scope": "undetermined", "why": str(e)}
            return {"error": None, "pages": out}
        for i, ref in candidates:
            w = Walk(objects, streams)
            s = Scan(w)
            try:
                s.page(ref, w.dict_(ref), inherited(w, ref))
            except Undetermined as e:
                out[i] = {"scope": "undetermined", "why": str(e)}
                continue
            if any(t for g, t in s.groups if g.startswith("mask_")):
                # Not among the probes: a DeviceCMYK group blending
                # inside a soft mask.
                s.bad("cmyk_group_in_soft_mask")
            if not s.groups:
                out[i] = {"scope": "out", "why": "no_cmyk_group_painted"}
            elif s.unvalidated:
                out[i] = {"scope": "out", "why": "unvalidated:" + ",".join(sorted(s.unvalidated))}
            elif not any(t for _, t in s.groups):
                out[i] = {"scope": "out", "why": "cmyk_group_opaque"}
            else:
                out[i] = {"scope": "in", "why": "+".join(sorted({g for g, t in s.groups if t})) + "_group_transparency"}
    return {"error": None, "pages": dict(sorted(out.items()))}
