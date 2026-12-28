//! Render a page to a pixel buffer and encode it as PNG; the same
//! interpreter runs headless for text extraction.
//!
//! This is the execution layer on top of the `Operation` stream: the
//! graphics state (`q`/`Q`/`cm`, line state, colour spaces of §8.6,
//! ExtGState parameters including soft masks and blend modes), path
//! construction, painting and clipping, shadings and tiling/shading
//! patterns, Form and Image XObjects (with transparency groups), inline
//! images, text in every font type the crate loads (rendering modes
//! 0–7), optional content, and annotation appearances. The feature
//! matrix with every refusal is `docs/features/rendering.md`; a
//! construct the renderer cannot draw exactly is a typed
//! `Error::Unsupported`/`Error::Structure`, never a silent skip.
//!
//! Ignored per spec (no effect on output): `BMC`/`BDC`/`EMC` without
//! optional-content meaning, `MP`/`DP`, `BX`/`EX` and
//! `Operation::Unknown` inside them.
//!
//! Path model: path elements are stored in *user space*
//! (untransformed) and the paint-time `CTM × page→pixmap` is applied
//! when the path is consumed. Keeping the path in user space is an
//! implementation choice; the observable result must match the CTM
//! in effect at paint time.
//!
//! Placement rules (§8.2 Figure 9): inside a *path object* only
//! path-construction ops, `W`/`W*`, and the terminating painting op
//! are allowed — `cm`/`q`/`Q`, colour ops, marked content, text ops
//! etc. are out of order there and are rejected with
//! `Error::Structure`. `W`/`W*` additionally must come after the
//! *last* path-construction op (§8.5.4), so a construction op after
//! `W`/`W*` and a second `W`/`W*` in the same path are also rejected.
//! The parse-only API (`page_operations`) still accepts these
//! sequences — placement is a *render-time* restriction.
//!
//! Clipping (§8.5.4): `W`/`W*` mark the path as a clip operand; the
//! clip is installed when the path is consumed — at a painting op
//! (where the path is painted *under the pre-W clip* first, then the
//! clip updates) or at `n`. The clip is a pixmap-sized `tiny_skia::Mask`;
//! `q`/`Q` save/restore it; nested clips intersect via
//! `Mask::intersect_path`.

use std::collections::HashMap;
use std::rc::Rc;

use crate::colorspace::{ColorSpace, PaintTarget};
use crate::content::Operation;
use crate::document::Document;
use crate::error::Error;
use crate::limits::Limits;
use crate::matrix::Matrix;
use crate::object::{Dict, IndirectRef, Name, Object};
use crate::page::Page;
use crate::shading::{parse_shading, Shading};
use tiny_skia::{FillRule, Mask, Paint, PathBuilder, Pixmap, Stroke, StrokeDash, Transform};

/// Graphics-state parameters saved/restored by `q`/`Q` (§8.4.1).
/// The path under construction is *not* part of the state.
#[derive(Clone)]
struct GraphicsState {
    ctm: Matrix,
    line_width: f64,
    line_cap: u8,
    line_join: u8,
    miter_limit: f64,
    dash: Option<(Vec<f64>, f64)>,
    flatness: f64,
    /// Current colour spaces (`CS`/`cs`, or the device space the
    /// `G`/`RG`/`K` family selects). Shared `Rc` so `q`/`Q` cloning
    /// never re-parses an ICC profile or tint transform.
    stroke_space: Rc<ColorSpace>,
    fill_space: Rc<ColorSpace>,
    stroke_color: Color,
    fill_color: Color,
    /// The components `stroke_color` / `fill_color` were made from, in
    /// their space, so a colour set outside a DeviceCMYK group can be
    /// repainted in the group's passes (`Renderer::repaint_colors`).
    stroke_comps: Vec<f64>,
    fill_comps: Vec<f64>,
    /// The shading pattern selected by `scn`/`SCN` while the colour
    /// space is `/Pattern` (§8.7.3.3); `None` = no pattern selected
    /// (paints nothing) or a non-pattern space.
    fill_pattern: Option<Rc<PatternPaint>>,
    stroke_pattern: Option<Rc<PatternPaint>>,
    /// Non-stroking alpha `ca` (§11.3.7.2) — multiplies the fill
    /// colour's alpha at paint time. 1.0 = opaque.
    fill_alpha: f64,
    /// Stroking alpha `CA` — multiplies the stroke colour's alpha.
    stroke_alpha: f64,
    /// Current blend mode `BM` (§11.3.5) — mapped to tiny-skia's
    /// `BlendMode` at paint time. `SourceOver` = PDF `/Normal`.
    blend_mode: tiny_skia::BlendMode,
    /// Current clip as a pixmap-space alpha mask; `None` = page bounds
    /// only. Stacked clips intersect via `Mask::intersect_path`. While
    /// a soft mask is set this is the *effective* mask — hard clip ×
    /// soft mask (§11.6.4.3: the mask multiplies the source shape).
    clip: Option<Rc<GsMask>>,
    /// The ExtGState `/SMask` in force (§11.6.5), already in device
    /// space; `None` = `/SMask /None`.
    soft_mask: Option<Rc<GsMask>>,
    /// The clip without the soft mask, kept while `soft_mask` is set
    /// so a later `/SMask /None` can drop the mask and nothing else.
    hard_clip: Option<Rc<GsMask>>,
    /// `AIS` (§11.6.4.4): `ca`/`CA` and the soft mask are *shape*
    /// rather than opacity. The two multiply identically in ordinary
    /// compositing; they differ inside knockout groups (§11.4.8), where
    /// only shape decides how much of earlier objects is replaced.
    alpha_is_shape: bool,
    /// `SA` (§10.7.5): automatic stroke adjustment, initially false.
    stroke_adjust: bool,
    /// Text state (§9.3) — per-object, not part of `q`/`Q` save.
    text: TextState,
}

/// Text-state parameters (Table 104) — the parts that live in the
/// graphics state and are saved/restored by `q`/`Q`.
///
/// `Tm` and `Tlm` are **not** here: they belong to the *text object*
/// (§9.4.1), are reinitialized by `BT`, and are not part of the
/// graphics state — `q`/`Q` inside a text object does not save them.
#[derive(Clone)]
struct TextState {
    /// Character spacing `Tc` (unscaled text-space units).
    char_spacing: f64,
    /// Word spacing `Tw` — applied only to the space character (0x20)
    /// for the single-byte fonts we support.
    word_spacing: f64,
    /// Horizontal scaling `Th` as a *factor* (`Tz / 100`).
    h_scale: f64,
    /// Leading `Tl` (unscaled text-space units).
    leading: f64,
    /// Current font — `None` until `Tf` selects one.
    font: Option<crate::font::Font>,
    /// Font resource name of `font`, kept for error messages.
    font_name: Vec<u8>,
    /// Font size `Tfs` (unscaled text-space units).
    font_size: f64,
    /// Rendering mode `Tmode` — 0 fill, 1 stroke, 2 fill+stroke, 3
    /// invisible, 4–7 clip variants.
    render_mode: i64,
    /// Text rise `Trise` (unscaled text-space units).
    rise: f64,
}

impl Default for TextState {
    fn default() -> Self {
        TextState {
            char_spacing: 0.0,
            word_spacing: 0.0,
            h_scale: 1.0,
            leading: 0.0,
            font: None,
            font_name: Vec::new(),
            font_size: 0.0,
            render_mode: 0,
            rise: 0.0,
        }
    }
}

/// An RGBA8 colour produced from a device colour space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    /// Red channel 0–255.
    pub r: u8,
    /// Green channel 0–255.
    pub g: u8,
    /// Blue channel 0–255.
    pub b: u8,
    /// Alpha 0–255 (255 = opaque).
    pub a: u8,
}

impl Color {
    /// Opaque black (the PDF initial colour).
    pub const BLACK: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    /// Opaque white (the page background).
    pub const WHITE: Color = Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };
    /// This colour with its alpha multiplied by `a` (0..=1) — applies
    /// the `ca`/`CA` ExtGState parameters at paint time (§11.3.7.2:
    /// the constant alpha is *multiplied* with any intrinsic alpha).
    pub fn with_alpha(self, a: f64) -> Color {
        let na = (self.a as f64 / 255.0) * clamp01(a);
        Color {
            a: to_u8(na),
            ..self
        }
    }
}

impl GraphicsState {
    fn new() -> Self {
        GraphicsState {
            ctm: Matrix::IDENTITY,
            line_width: 1.0,
            line_cap: 0,
            line_join: 0,
            miter_limit: 10.0,
            dash: None,
            flatness: 1.0,
            stroke_space: Rc::new(ColorSpace::DeviceGray),
            fill_space: Rc::new(ColorSpace::DeviceGray),
            stroke_color: Color::BLACK,
            fill_color: Color::BLACK,
            stroke_comps: vec![0.0],
            fill_comps: vec![0.0],
            fill_pattern: None,
            stroke_pattern: None,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            blend_mode: tiny_skia::BlendMode::SourceOver,
            clip: None,
            soft_mask: None,
            hard_clip: None,
            alpha_is_shape: false,
            stroke_adjust: false,
            text: TextState::default(),
        }
    }
}

/// A pending path being built by path-construction operators.
///
/// Stored in *user space* (untransformed): the path is transformed
/// once by `CTM_paint × page→pixmap` when it is consumed (an
/// implementation choice — the spec does not mandate an internal
/// representation, only that the painted result match the CTM in
/// effect at painting time).
///
/// Placement rules (§8.2 Figure 9, §8.5.4): inside a *path object*
/// only path-construction operators and `W`/`W*` are allowed; `W`/`W*`
/// may appear only after the last path-construction operator.
/// `in_progress` tracks whether we're inside a path object so the
/// renderer can reject out-of-place operators with a typed error
/// rather than guessing at unspecified behaviour.
#[derive(Default, Clone)]
struct CurrentPath {
    builder: PathBuilder,
    has_open_subpath: bool,
    elements: usize,
    /// `W`/`W*` mark the path as a clip operand; the clip is installed
    /// when the path is consumed per §8.5.4.
    pending_clip: Option<FillRule>,
    /// True while a path object is open (first construction op seen,
    /// not yet painted/`n`-ed).
    in_progress: bool,
    /// Where the last subpath began (`m`, or a `re`'s first corner): the
    /// current point once it is closed.
    subpath_start: (f32, f32),
}

impl CurrentPath {
    fn bump_elements(&mut self, limits: &Limits) -> Result<(), Error> {
        self.elements += 1;
        if self.elements > limits.max_path_elements {
            return Err(Error::LimitExceeded {
                limit: "max_path_elements",
                max: limits.max_path_elements as u64,
            });
        }
        Ok(())
    }

    /// Whether there is a current point (§8.5.2.1): after `m` or `re`
    /// until the path is painted. Closing a subpath (`h`, or the close
    /// `re` ends with) leaves it at the subpath's start, where a segment
    /// that follows begins a new subpath — tiny-skia's builder starts it
    /// at the last move-to.
    fn has_current_point(&self) -> bool {
        self.in_progress
    }

    /// The current point, when [`Self::has_current_point`].
    fn current_point(&self) -> (f32, f32) {
        match self.builder.last_point() {
            Some(p) if self.has_open_subpath => (p.x, p.y),
            _ => self.subpath_start,
        }
    }

    /// Whether the path is empty (no elements).
    fn is_empty(&self) -> bool {
        self.elements == 0
    }

    /// Reset after a painting op or `n`. A pending `W`/`W*` clip is
    /// installed by the caller before this runs (§8.5.4), so resetting
    /// here just drops the path elements.
    fn reset(&mut self) {
        self.builder = PathBuilder::new();
        self.has_open_subpath = false;
        self.elements = 0;
        self.in_progress = false;
        self.pending_clip = None;
    }
}

/// Reject an operator that §8.2 Figure 9 does not allow inside a path
/// object. Only path-construction operators, `W`/`W*`, and the
/// painting/`n` ops that end the path are permitted there.
fn placement_err(what: &str) -> Error {
    Error::Structure(format!(
        "{what} is not allowed inside a path object (§8.2 Figure 9)"
    ))
}

/// Options for [`render_page`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RenderOptions {
    /// Output resolution in dots per inch. 72 = 1 px per PDF point.
    /// Must be finite and > 0 ([`RenderOptions::validate`]).
    pub dpi: f64,
    /// Limits for the render.
    pub limits: Limits,
}

impl RenderOptions {
    /// The defaults: 72 dpi, default limits.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the output resolution in dots per inch.
    #[must_use]
    pub fn with_dpi(mut self, dpi: f64) -> Self {
        self.dpi = dpi;
        self
    }

    /// Replace the resource bounds.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Check the options: `dpi` finite and positive, limits usable.
    /// [`render_page`] calls this first and returns
    /// [`Error::InvalidArgument`] on failure.
    pub fn validate(&self) -> Result<(), Error> {
        if !(self.dpi.is_finite() && self.dpi > 0.0) {
            return Err(Error::invalid_argument(
                "dpi",
                format!("{} (must be positive and finite)", self.dpi),
            ));
        }
        self.limits.validate()
    }
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            dpi: 72.0,
            limits: Limits::default(),
        }
    }
}

/// The rendered page plus the geometry that produced it.
#[derive(Debug)]
#[non_exhaustive]
pub struct RenderedPage {
    pixmap: Pixmap,
    width: u32,
    height: u32,
    dpi: f64,
    page_size_pts: (f64, f64),
    font_substitutions: Vec<crate::fontsubst::FontSubstitution>,
    color_approximations: Vec<String>,
    image_approximations: Vec<String>,
}

/// Layout of the pixel buffer a [`RenderedPage`] holds.
///
/// New formats may be added in minor releases; match with a wildcard
/// arm.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8 bits per channel, R G B A byte order, alpha-premultiplied
    /// colour, rows top to bottom, no padding between rows.
    Rgba8Premultiplied,
}

impl PixelFormat {
    /// Bytes per pixel.
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Rgba8Premultiplied => 4,
        }
    }
}

impl RenderedPage {
    /// Physical pixel width.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Physical pixel height.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Bytes per row of [`RenderedPage::pixels`] (no padding:
    /// `width × bytes_per_pixel`).
    pub fn stride(&self) -> usize {
        self.width as usize * self.pixel_format().bytes_per_pixel()
    }

    /// Layout of the pixel buffer.
    pub fn pixel_format(&self) -> PixelFormat {
        PixelFormat::Rgba8Premultiplied
    }

    /// The pixel buffer, `height × stride` bytes, borrowed — no copy.
    pub fn pixels(&self) -> &[u8] {
        self.pixmap.data()
    }

    /// Take the pixel buffer (`height × stride` bytes in
    /// [`PixelFormat::Rgba8Premultiplied`]) without copying.
    pub fn into_rgba8(self) -> Vec<u8> {
        self.pixmap.take()
    }

    /// Encode the page as PNG (RGBA8, alpha un-premultiplied by the
    /// encoder's convention — identical to `pixmap_to_png`).
    pub fn to_png(&self) -> Result<Vec<u8>, Error> {
        pixmap_to_png(&self.pixmap)
    }

    /// DPI used for the conversion.
    pub fn dpi(&self) -> f64 {
        self.dpi
    }

    /// Rendered rectangle size in PDF points (CropBox, Rotate applied).
    pub fn page_size_pts(&self) -> (f64, f64) {
        self.page_size_pts
    }

    /// Non-embedded fonts that were drawn with a bundled substitute
    /// (see `src/fontsubst.rs`). Empty means every glyph on the page
    /// came from an embedded program; non-empty means shapes are
    /// approximations of the named fonts and the image must not be
    /// treated as a faithful render of them.
    pub fn font_substitutions(&self) -> &[crate::fontsubst::FontSubstitution] {
        &self.font_substitutions
    }

    /// Colour spaces that were converted through an *approximation*
    /// (an `/ICCBased` profile we cannot evaluate, so its `/Alternate`
    /// was used — §8.6.5.5). Empty means every colour on the page went
    /// through an exact conversion; non-empty means hues may differ
    /// from a CMS-backed viewer and the image must not be treated as
    /// a faithful render of those colours.
    pub fn color_approximations(&self) -> &[String] {
        &self.color_approximations
    }

    /// Images decoded at less than their full resolution because their
    /// stored size exceeds `max_image_dimension` / the sample limits
    /// while the size they are drawn at does not: a JPEG decoded with a
    /// reduced inverse DCT (1/2, 1/4 or 1/8), a soft mask sampled
    /// directly at the size of its image. Both keep at least the
    /// resolution the page raster needs, but the samples differ from a
    /// full decode followed by resampling, so a non-empty list marks the
    /// render as an approximation of those images.
    pub fn image_approximations(&self) -> &[String] {
        &self.image_approximations
    }

    /// The underlying `tiny-skia` pixmap, for interoperation with that
    /// crate. Behind the `tiny-skia-interop` feature so a future
    /// rasteriser change does not have to break the rest of this API.
    #[cfg(feature = "tiny-skia-interop")]
    pub fn pixmap(&self) -> &Pixmap {
        &self.pixmap
    }

    /// Take the underlying `tiny-skia` pixmap without copying.
    #[cfg(feature = "tiny-skia-interop")]
    pub fn into_pixmap(self) -> Pixmap {
        self.pixmap
    }
}

/// Render `page` of `doc` to a pixel buffer. On failure no
/// `RenderedPage` is produced; callers must not write output on `Err`.
pub fn render_page(
    doc: &Document,
    page: &Page,
    opts: &RenderOptions,
) -> Result<RenderedPage, Error> {
    opts.validate()?;
    let _fonts = doc.font_cache_scope();
    let limits = &opts.limits;
    let _budget = doc.decoded_budget_scope();

    // ---- Reject pages we cannot faithfully draw ---------------------
    // (`/Annots` are drawn after the content — see `draw_annotations`.)
    // §14.11.5 /UserUnit: the size of a default user-space unit in
    // multiples of 1/72 inch (1 by default, 1 ≤ value ≤ 75 000). At a
    // given dpi the page is drawn that many times larger; the pixel
    // limits below bound the result.
    let user_unit = match page_dict_entry(doc, page, b"UserUnit")? {
        None => 1.0,
        Some(uu) => {
            let v = uu
                .as_number()
                .ok_or_else(|| Error::Structure("/UserUnit is not a number".into()))?;
            if !(v.is_finite() && (1.0..=75_000.0).contains(&v)) {
                return Err(Error::Structure(format!(
                    "/UserUnit {v} is outside the 1..=75000 range"
                )));
            }
            v
        }
    };

    // ---- Page geometry ----------------------------------------------
    let crop = page.crop_box();
    if !rect_is_finite(&crop) {
        return Err(Error::Structure("CropBox has non-finite values".into()));
    }
    let rotate = page.rotate().rem_euclid(360);

    let scale = opts.dpi / 72.0 * user_unit;
    if !(scale.is_finite() && scale > 0.0) {
        return Err(Error::invalid_argument(
            "dpi",
            format!("{} × /UserUnit {user_unit} is not a usable scale", opts.dpi),
        ));
    }
    let (w_pts, h_pts) = crop_size_after_rotate(&crop, rotate);
    if !(w_pts.is_finite() && h_pts.is_finite() && w_pts >= 0.0 && h_pts >= 0.0) {
        return Err(Error::Structure("CropBox dimensions are invalid".into()));
    }
    let width = checked_px(w_pts, opts.dpi * user_unit, limits)?;
    let height = checked_px(h_pts, opts.dpi * user_unit, limits)?;
    if width as u64 * height as u64 > limits.max_render_total_pixels {
        return Err(Error::LimitExceeded {
            limit: "max_render_total_pixels",
            max: limits.max_render_total_pixels,
        });
    }
    let buf_bytes = (width as u64)
        .checked_mul(height as u64)
        .and_then(|p| p.checked_mul(4))
        .ok_or(Error::LimitExceeded {
            limit: "max_render_buffer_bytes",
            max: limits.max_render_buffer_bytes,
        })?;
    if buf_bytes > limits.max_render_buffer_bytes {
        return Err(Error::LimitExceeded {
            limit: "max_render_buffer_bytes",
            max: limits.max_render_buffer_bytes,
        });
    }

    let (user_to_pix, user_to_pix_exact) = build_page_transform(&crop, rotate, scale)?;

    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| Error::Structure(format!("cannot allocate {width}x{height} pixmap")))?;
    // §11.4.7: the page group is isolated — its objects composite
    // against a *transparent* backdrop and the result is composited on
    // white paper at the end. With only the Normal blend mode that is
    // the same as painting on white (Porter–Duff over is associative),
    // so pages that cannot blend otherwise keep the direct white
    // backdrop (no rounding change); a page whose resources name another
    // blend mode starts transparent.
    // A scan ahead of the painting: what it reads is not the painting's
    // first read of it.
    let transparent_page = doc.reads_untracked(|| page_may_blend(doc, page, limits));
    if !transparent_page {
        pixmap.fill(ts_color(Color::WHITE));
    }

    let ops = doc.page_operations(page)?;
    let resources = page
        .resources()
        .cloned()
        .unwrap_or(Object::Dict(Default::default()));
    let oc = crate::optcontent::OcConfig::from_catalog(doc)?;
    // The work budgets one render may spend, carried from one painting of
    // the page to the next (the DeviceCMYK passes, the RGB painting after
    // abandoned ones): every painting counts.
    let work = std::cell::RefCell::new(PageWork::default());
    // One painting of the page — content, then annotation appearance
    // streams *over* it in /Annots order (§12.5.5), each under a fresh
    // graphics state — for `target`, with `live_bytes` of other buffers
    // alive. Returns what it reports and, inside a DeviceCMYK page
    // group, why its passes were abandoned.
    let paint = |pixmap: &mut Pixmap,
                 target: PaintTarget,
                 live_bytes: u64,
                 suppressed: bool|
     -> Result<(PageReports, Option<String>), Error> {
        let mut renderer = Renderer {
            limits,
            doc,
            pixmap,
            user_to_pix,
            user_to_pix_exact,
            gs: GraphicsState::new(),
            gs_stack: Vec::new(),
            path: CurrentPath::default(),
            in_text: false,
            text_clip: None,
            resources: resources.clone(),
            xobject_depth: 0,
            xobject_invocations: 0,
            xobjects: ObjectCache::default(),
            xobject_stack: Vec::new(),
            text_tm: Matrix::IDENTITY,
            text_tlm: Matrix::IDENTITY,
            text_codes: work.borrow().text_codes,
            extract: None,
            annot_spans: Vec::new(),
            annot_hidden: Vec::new(),
            annot_recovered: Vec::new(),
            extract_unicode_bytes: work.borrow().extract_unicode_bytes,
            extraction_only: false,
            glyph_bounds: true,
            substitutions: Vec::new(),
            color_approximations: Vec::new(),
            image_approximations: Default::default(),
            knockout_shape: 0,
            dct_target: std::cell::Cell::new(None),
            default_spaces: None,
            named_spaces: HashMap::new(),
            layer_bytes: live_bytes,
            paint_target: target,
            cmyk_regions: u32::from(target != PaintTarget::Rgb),
            cmyk_fallback: None,
            cmyk_suppressed: 0,
            mask_bytes: Rc::default(),
            dash_work: work.borrow().dash_work.clone(),
            pattern_base: Matrix::IDENTITY,
            pattern_depth: 0,
            type3_depth: 0,
            pattern_stack: Vec::new(),
            pattern_tiles: work.borrow().pattern_tiles,
            uncolored_depth: 0,
            texel_scale: 1.0,
            device_to_target: Transform::identity(),
            oc: oc.clone(),
            oc_include_hidden: false,
            mc_stack: Vec::new(),
            hidden: 0,
        };
        renderer.xobject_invocations = work.borrow().xobject_invocations;
        renderer.cmyk_suppressed = u32::from(suppressed);
        let r = renderer.repaint_colors().and_then(|()| {
            renderer.run(&ops)?;
            let page_resources = renderer.resources.clone();
            renderer.draw_annotations(page, &page_resources)
        });
        *work.borrow_mut() = PageWork {
            xobject_invocations: renderer.xobject_invocations,
            text_codes: renderer.text_codes,
            pattern_tiles: renderer.pattern_tiles,
            extract_unicode_bytes: renderer.extract_unicode_bytes,
            dash_work: renderer.dash_work.clone(),
        };
        let mut fallback = renderer.cmyk_fallback.take();
        if fallback.is_none() && target != PaintTarget::Rgb && is_buffer_budget(&r) {
            // The other pass's page buffer is alive: what fits in RGB may
            // not fit beside it. RGB then, not an error.
            fallback = Some("buffers over max_render_buffer_bytes".to_string());
        }
        if fallback.is_none() {
            r?;
        }
        let reports = PageReports {
            font_substitutions: std::mem::take(&mut renderer.substitutions),
            color_approximations: std::mem::take(&mut renderer.color_approximations),
            image_approximations: renderer.image_approximations.take(),
        };
        Ok((reports, fallback))
    };
    // §11.4.7: the page group's /CS is the blending space of the page
    // (honoured whatever /I says: a page imposed directly is isolated).
    // DeviceCMYK: painted in two passes (`PaintTarget`) onto two
    // transparent page buffers, each with both buffers' headroom and the
    // document's reports and caches as before the first (so both take
    // the same decisions; the work budgets count both), combined,
    // converted, and only then composited on white paper. Anything the
    // passes cannot paint, or the buffer budget reached in them → the
    // whole page in RGB, as before, reported; another limit fails it.
    let mut reports = None;
    if let Some(cmyk) = page_group_cmyk(doc, page, &resources, limits)? {
        let start = doc.work_mark();
        let refusals = doc.budget_refusals();
        let why = if let Err(why) = &cmyk {
            Some(why.to_string())
        } else if !buf_bytes
            .checked_mul(2)
            .is_some_and(|b| b <= limits.max_render_buffer_bytes)
        {
            Some("buffers over max_render_buffer_bytes".to_string())
        } else {
            // `paint` turns the buffer budget into a reason to paint in
            // RGB; any other limit fails the render (its work was done).
            let pass = |pixmap: &mut Pixmap, target| match paint(pixmap, target, buf_bytes, false) {
                Ok((r, None)) => Ok(Ok(r)),
                Ok((_, Some(why))) => Ok(Err(why)),
                Err(e) => Err(e),
            };
            pixmap.fill(tiny_skia::Color::TRANSPARENT);
            match pass(&mut pixmap, PaintTarget::CmykCmy)? {
                Err(why) => Some(why),
                Ok(r1) => {
                    let after_first = doc.work_mark();
                    doc.reset_work(&start);
                    let mut k = Pixmap::new(width, height).ok_or_else(|| {
                        Error::Structure(format!("cannot allocate {width}x{height} pixmap"))
                    })?;
                    match pass(&mut k, PaintTarget::CmykK)? {
                        Err(why) => Some(why),
                        Ok(_) if !combine_cmyk(&mut pixmap, &k) => {
                            Some("its passes disagree on coverage".to_string())
                        }
                        Ok(_) => {
                            doc.reset_work(&after_first);
                            composite_on_white(&mut pixmap);
                            let mut r1 = r1;
                            if let Ok(Some(a)) = &cmyk {
                                if !r1.color_approximations.contains(a) {
                                    r1.color_approximations.push(a.clone());
                                }
                            }
                            reports = Some(r1);
                            None
                        }
                    }
                }
            }
        };
        if doc.budget_refusals() != refusals {
            // A document budget refused a read in the passes and a
            // reader went on with a default: the limit was reached.
            return Err(doc.last_refusal().expect("a refusal was counted"));
        }
        if let Some(why) = why {
            doc.reset_work(&start);
            pixmap.fill(tiny_skia::Color::TRANSPARENT);
            if !transparent_page {
                pixmap.fill(ts_color(Color::WHITE));
            }
            // No group of the page attempts passes of its own.
            let (mut r, _) = paint(&mut pixmap, PaintTarget::Rgb, 0, true)?;
            let a = format!("DeviceCMYK blending colour space: blended in RGB ({why})");
            if !r.color_approximations.contains(&a) {
                r.color_approximations.push(a);
            }
            if transparent_page {
                composite_on_white(&mut pixmap);
            }
            reports = Some(r);
        }
    }
    let reports = match reports {
        Some(r) => r,
        None => {
            let (r, _) = paint(&mut pixmap, PaintTarget::Rgb, 0, false)?;
            if transparent_page {
                composite_on_white(&mut pixmap);
            }
            r
        }
    };
    let PageReports {
        font_substitutions,
        color_approximations,
        image_approximations,
    } = reports;

    Ok(RenderedPage {
        pixmap,
        width,
        height,
        dpi: opts.dpi,
        page_size_pts: (w_pts, h_pts),
        font_substitutions,
        color_approximations,
        image_approximations,
    })
}

/// The work budgets spent by the paintings of one page so far.
#[derive(Default)]
struct PageWork {
    xobject_invocations: u64,
    text_codes: u64,
    pattern_tiles: u64,
    extract_unicode_bytes: u64,
    dash_work: DashBudget,
}

/// What one painting of a page reports (`render_page`).
struct PageReports {
    font_substitutions: Vec<crate::fontsubst::FontSubstitution>,
    color_approximations: Vec<String>,
    image_approximations: Vec<String>,
}

/// §11.4.7: the page group composited on white paper — on
/// premultiplied pixels C = c + (1 − α). (In a DeviceCMYK pass the
/// channels are complements, white is 1 there too.)
fn composite_on_white(pixmap: &mut Pixmap) {
    for px in pixmap.data_mut().as_chunks_mut::<4>().0 {
        let white = 255 - px[3];
        px[0] = px[0].saturating_add(white);
        px[1] = px[1].saturating_add(white);
        px[2] = px[2].saturating_add(white);
        px[3] = 255;
    }
}

/// The page's /Group, when it is a transparency group whose /CS is a
/// DeviceCMYK blending space (`is_cmyk_blend_space`) under the page's
/// resources: `Ok(approximation)` to blend in it (an ICCBased space's
/// note, if any), `Err(why)` when the page must be
/// blended in RGB and reported (a knockout page group: its objects are
/// not composited against the group's initial backdrop here). `None`
/// otherwise — also when the /Group or /CS cannot be read, which keeps
/// the page in RGB, as the page group's /CS was before it was read. A
/// work limit reached while reading them is an error (`Err` outside).
#[allow(clippy::type_complexity)]
fn page_group_cmyk(
    doc: &Document,
    page: &Page,
    resources: &Object,
    limits: &Limits,
) -> Result<Option<Result<Option<String>, &'static str>>, Error> {
    // An error that is a work limit propagates; any other reads as
    // "not readable": `None`.
    fn read<T>(r: Result<T, Error>) -> Result<Option<T>, Error> {
        match r {
            Ok(v) => Ok(Some(v)),
            Err(e @ Error::LimitExceeded { .. }) => Err(e),
            Err(_) => Ok(None),
        }
    }
    let Some(Some(g)) = read(page_dict_entry(doc, page, b"Group"))? else {
        return Ok(None);
    };
    let Some(g) = read(doc.deref(&g))? else {
        return Ok(None);
    };
    let Some(gd) = g.as_dict() else {
        return Ok(None);
    };
    if gd.get(b"S".as_slice()).and_then(|o| o.as_name()) != Some(b"Transparency".as_slice()) {
        return Ok(None);
    }
    let Some(cs) = gd.get(b"CS".as_slice()) else {
        return Ok(None);
    };
    let Some(cs) = read(ColorSpace::parse(doc, cs, resources, limits))? else {
        return Ok(None);
    };
    if !is_cmyk_blend_space(&cs) {
        return Ok(None);
    }
    let knockout = match gd.get(b"K".as_slice()) {
        Some(o) => read(doc.deref(o))?.and_then(|o| o.as_bool()),
        None => None,
    };
    Ok(Some(if knockout == Some(true) {
        Err("a knockout page group")
    } else {
        // An ICCBased space blended through its alternate.
        Ok(cs.approximation())
    }))
}

/// Encode a rendered pixmap as PNG bytes (RGBA8).
#[cfg_attr(not(feature = "tiny-skia-interop"), allow(dead_code))]
pub fn pixmap_to_png(pixmap: &Pixmap) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, pixmap.width(), pixmap.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| Error::Structure(format!("PNG encode header: {e}")))?;
        writer
            .write_image_data(pixmap.data())
            .map_err(|e| Error::Structure(format!("PNG encode data: {e}")))?;
    }
    Ok(out)
}

// --------------------------------------------------------------------
// Page geometry helpers
// --------------------------------------------------------------------

/// Objects `page_may_blend` may resolve before it gives up and answers
/// `true` (every dereference is charged, so this bounds the whole scan).
/// The resolutions also count against the document's
/// `max_reference_depth` budget, like every other read of the page.
const BLEND_SCAN_BUDGET: usize = 16_384;

/// The role an object is read in by [`BlendScan`]: what is scanned in it
/// depends on the role, so "seen before" is per role — an object read as
/// an annotation is not thereby scanned as an `/AP`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ScanRole {
    Resources,
    /// A resources category dictionary (`/ExtGState`, `/XObject`, …).
    Category(&'static [u8]),
    /// An entry of that category.
    Entry(&'static [u8]),
    Annotation,
    Appearance,
    Normal,
    State,
}

/// The bounded walk of `page_may_blend` and `resources_may_blend`.
struct BlendScan<'a> {
    doc: &'a Document,
    seen: std::collections::HashSet<(ScanRole, IndirectRef)>,
    budget: usize,
    exhausted: bool,
    /// A document work limit reached while resolving (decoded bytes,
    /// references): the scan stops as exhausted and keeps the error for
    /// a caller that must not treat it as an unreadable entry.
    limit: Option<Error>,
    /// The last [`BlendScan::value`] answered `None` because its object
    /// (the end of its reference chain) was scanned before in that role.
    repeat: bool,
    /// Nesting of [`BlendScan::resources`] (0 for the page's or a cell's,
    /// d for those of a form at depth d): deeper than `max_depth`
    /// (`max_xobject_depth`, which the renderer does not draw either) the
    /// scan stops as exhausted, so the scan is bounded.
    depth: u32,
    max_depth: u32,
}
impl BlendScan<'_> {
    /// Resolve `o`, charging the budget; `None` for an object seen
    /// before ([`BlendScan::repeat`] set), an unreadable one, or an
    /// exhausted budget. A reference chain is followed one link at a
    /// time, each link charged and marked seen, so references aliasing
    /// one object read it once.
    fn value(&mut self, role: ScanRole, o: &Object) -> Option<Object> {
        self.repeat = false;
        let Some(mut r) = o.as_ref() else {
            return Some(o.clone());
        };
        let mut chain = std::collections::HashSet::new();
        loop {
            if !chain.insert(r) {
                // A cycle within this chain: unreadable.
                return None;
            }
            if !self.seen.insert((role, r)) {
                self.repeat = true;
                return None;
            }
            if self.budget == 0 {
                self.exhausted = true;
                return None;
            }
            self.budget -= 1;
            // A pre-scan records no warning: an undefined object (null
            // by §7.3.10) is read quietly; the renderer warns if it
            // reaches it.
            match self.doc.resolve_defined_one_hop(r) {
                Ok(Object::Ref(next)) => r = next,
                Ok(v) => return Some(v),
                Err(Error::MissingReference(_)) => return Some(Object::Null),
                Err(e @ Error::LimitExceeded { .. }) => {
                    self.exhausted = true;
                    self.limit.get_or_insert(e);
                    return None;
                }
                Err(_) => return None,
            }
        }
    }
    /// An indirect object already scanned (shared resources and
    /// appearances are scanned once).
    fn seen_before(&self, role: ScanRole, o: &Object) -> bool {
        o.as_ref().is_some_and(|r| self.seen.contains(&(role, r)))
    }
    /// The values of the dictionary `key` of `rd`.
    fn entries(&mut self, rd: &Dict, key: &'static [u8]) -> Vec<Object> {
        rd.get(key)
            .and_then(|o| self.value(ScanRole::Category(key), o))
            .and_then(|o| o.as_dict().map(|d| d.values().cloned().collect()))
            .unwrap_or_default()
    }
    /// `true` if a non-Normal blend mode is reachable from `res`.
    fn resources(&mut self, res: &Object) -> bool {
        if self.depth > self.max_depth {
            self.exhausted = true;
            return true;
        }
        self.depth += 1;
        let r = self.resources_inner(res);
        self.depth -= 1;
        r
    }
    fn resources_inner(&mut self, res: &Object) -> bool {
        let Some(res) = self.value(ScanRole::Resources, res) else {
            return self.exhausted;
        };
        let Some(rd) = res.as_dict() else {
            return false;
        };
        for gs in self.entries(rd, b"ExtGState") {
            let Some(gs) = self.value(ScanRole::Entry(b"ExtGState"), &gs) else {
                if self.exhausted {
                    return true;
                }
                continue;
            };
            if let Some(bm) = gs.as_dict().and_then(|d| d.get(b"BM".as_slice())) {
                match parse_blend_mode(bm) {
                    Ok(tiny_skia::BlendMode::SourceOver) => {}
                    _ => return true,
                }
            }
        }
        for key in [&b"XObject"[..], b"Pattern", b"Font"] {
            for x in self.entries(rd, key) {
                let Some(x) = self.value(ScanRole::Entry(key), &x) else {
                    if self.exhausted {
                        return true;
                    }
                    continue;
                };
                let d = match &x {
                    Object::Stream { dict, .. } => dict,
                    Object::Dict(d) => d,
                    _ => continue,
                };
                if let Some(r) = d.get(b"Resources".as_slice()) {
                    if self.resources(r) {
                        return true;
                    }
                }
            }
        }
        self.exhausted
    }
}

/// Whether a non-Normal blend mode is reachable from resources `res`
/// (a tiling cell's): as `page_may_blend`, within the same budget. A
/// document work limit reached on the way is an error, not an answer:
/// the scan decides how cells are painted, which must not depend on
/// what an earlier painting left in the document's budgets.
fn resources_may_blend(doc: &Document, res: &Object, limits: &Limits) -> Result<bool, Error> {
    let mut scan = BlendScan {
        doc,
        seen: std::collections::HashSet::new(),
        budget: BLEND_SCAN_BUDGET,
        exhausted: false,
        limit: None,
        repeat: false,
        depth: 0,
        max_depth: limits.max_xobject_depth,
    };
    let r = scan.resources(res);
    match scan.limit {
        Some(e) => Err(e),
        None => Ok(r),
    }
}

/// Whether anything on `page` can be painted with a blend mode other
/// than Normal: an `/ExtGState` with such a `/BM` in the page resources
/// or in the resources of a form XObject, pattern, Type 3 font or
/// annotation appearance reachable from them. An exhausted budget,
/// resources nested deeper than `max_xobject_depth`, an unparseable
/// `/BM` or an unreadable appearance answers `true` (the
/// transparent backdrop is correct for every page; white is only the
/// shortcut). An unreadable resource entry is skipped: drawing it would
/// fail the render anyway.
fn page_may_blend(doc: &Document, page: &Page, limits: &Limits) -> bool {
    let mut scan = BlendScan {
        doc,
        seen: std::collections::HashSet::new(),
        budget: BLEND_SCAN_BUDGET,
        exhausted: false,
        limit: None,
        repeat: false,
        depth: 0,
        max_depth: limits.max_xobject_depth,
    };
    if let Some(res) = page.resources() {
        if scan.resources(res) {
            return true;
        }
    }
    // Annotation appearances paint on the same page group.
    let Ok(Some(Object::Array(annots))) = page_dict_entry(doc, page, b"Annots") else {
        return false;
    };
    for a in annots.iter() {
        let Some(ad) = scan.value(ScanRole::Annotation, a) else {
            if scan.exhausted {
                return true;
            }
            continue;
        };
        let Some(ap) = ad.as_dict().and_then(|d| d.get(b"AP".as_slice())).cloned() else {
            continue;
        };
        if scan.seen_before(ScanRole::Appearance, &ap) {
            continue;
        }
        let Some(ap) = scan.value(ScanRole::Appearance, &ap) else {
            if scan.repeat {
                continue;
            }
            return true;
        };
        let Some(n) = ap.as_dict().and_then(|d| d.get(b"N".as_slice()).cloned()) else {
            continue;
        };
        if scan.seen_before(ScanRole::Normal, &n) {
            continue;
        }
        // Resolved appearance streams: `/N` itself, or its states.
        let n = scan.value(ScanRole::Normal, &n);
        if n.is_none() && scan.repeat {
            continue;
        }
        let streams: Vec<Option<Object>> = match n {
            Some(Object::Dict(states)) => states
                .values()
                .cloned()
                .collect::<Vec<_>>()
                .iter()
                .map(|st| scan.value(ScanRole::State, st))
                .collect(),
            Some(st) => vec![Some(st)],
            None => return true,
        };
        for st in streams {
            match st {
                Some(Object::Stream { dict, .. }) => {
                    if let Some(r) = dict.get(b"Resources".as_slice()) {
                        if scan.resources(r) {
                            return true;
                        }
                    }
                }
                Some(_) => {}
                None if scan.exhausted => return true,
                None => {}
            }
        }
    }
    false
}

/// The stroke parameters of the graphics state (§8.4.3), in user units.
fn gs_stroke(gs: &GraphicsState) -> Stroke {
    Stroke {
        width: if gs.line_width == 0.0 {
            hairline_width()
        } else {
            gs.line_width as f32
        },
        miter_limit: gs.miter_limit as f32,
        line_cap: match gs.line_cap {
            1 => tiny_skia::LineCap::Round,
            2 => tiny_skia::LineCap::Square,
            _ => tiny_skia::LineCap::Butt,
        },
        line_join: match gs.line_join {
            1 => tiny_skia::LineJoin::Round,
            2 => tiny_skia::LineJoin::Bevel,
            _ => tiny_skia::LineJoin::Miter,
        },
        dash: gs.dash.as_ref().and_then(|(arr, phase)| {
            StrokeDash::new(arr.iter().map(|v| *v as f32).collect(), *phase as f32)
        }),
    }
}

/// The widest stroke, and the farthest device coordinate, handed to the
/// rasteriser: far beyond any page, well below the magnitudes
/// (≈ 5 × 10⁸ px) at which its fixed-point edge arithmetic fails.
const MAX_STROKE_DEVICE_WIDTH: f64 = (1u64 << 24) as f64;
const MAX_DEVICE_COORD: f64 = (1u64 << 24) as f64;

/// Where `path` lands under `ts` on a `w`×`h` pixmap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extent {
    /// Within ±`MAX_DEVICE_COORD`: the rasteriser takes it.
    InRange,
    /// Entirely off the pixmap: it paints nothing (and, as a clip,
    /// leaves nothing).
    Outside,
}

/// The device extent of `path` (its bounds' corners under `ts`). Off
/// the pixmap entirely: [`Extent::Outside`] — unless `stroked`, where
/// the width can still reach the pixmap and only the range counts.
/// Beyond ±`MAX_DEVICE_COORD` (and not outside), or not finite:
/// refused (`Unsupported`) — the rasteriser cannot take it and nothing
/// exact replaces it.
fn device_extent(
    path: &tiny_skia::Path,
    ts: Transform,
    w: u32,
    h: u32,
    stroked: bool,
) -> Result<Extent, Error> {
    let r = path.bounds();
    let (a, b, c, d) = (ts.sx as f64, ts.ky as f64, ts.kx as f64, ts.sy as f64);
    let (mut x0, mut y0, mut x1, mut y1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for (x, y) in [
        (r.left(), r.top()),
        (r.right(), r.top()),
        (r.left(), r.bottom()),
        (r.right(), r.bottom()),
    ] {
        let (x, y) = (x as f64, y as f64);
        let (dx, dy) = (a * x + c * y + ts.tx as f64, b * x + d * y + ts.ty as f64);
        x0 = x0.min(dx);
        y0 = y0.min(dy);
        x1 = x1.max(dx);
        y1 = y1.max(dy);
    }
    let finite = x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite();
    if !stroked && finite && (x1 < -1.0 || y1 < -1.0 || x0 > w as f64 + 1.0 || y0 > h as f64 + 1.0)
    {
        return Ok(Extent::Outside);
    }
    if finite && [x0, y0, x1, y1].iter().all(|v| v.abs() <= MAX_DEVICE_COORD) {
        return Ok(Extent::InRange);
    }
    Err(Error::Unsupported {
        feature: "geometry extent",
        detail: format!(
            "a path reaching beyond {MAX_DEVICE_COORD:.0} device pixels over the page is not drawn"
        ),
    })
}

/// `stroke` for `path` drawn under `ts` on a `w`×`h` pixmap, with a
/// width the rasteriser can take. A stroke that covers the whole pixmap
/// from every point of the path — its half-width, in the transform's
/// narrowest direction, beyond the farthest device distance between the
/// path and the pixmap (with `COVER_SLACK`) — paints the same pixels at
/// any larger width when its corners fill at every width
/// (`narrowing_is_exact`), so it is narrowed to that width. A stroke
/// wider than `MAX_STROKE_DEVICE_WIDTH` that cannot be narrowed that way
/// is refused (`Unsupported`), never approximated.
fn bounded_stroke(
    stroke: &Stroke,
    ts: Transform,
    path: &tiny_skia::Path,
    w: u32,
    h: u32,
) -> Result<Stroke, Error> {
    let (a, b, c, d) = (ts.sx as f64, ts.ky as f64, ts.kx as f64, ts.sy as f64);
    // Singular values of the linear part.
    let p = a * a + b * b + c * c + d * d;
    let q = (a * d - b * c).abs();
    let s_max = ((p + (p * p - 4.0 * q * q).max(0.0).sqrt()) / 2.0).sqrt();
    let s_min = if s_max > 0.0 { q / s_max } else { 0.0 };
    let width = stroke.width as f64;
    if width * s_max <= MAX_STROKE_DEVICE_WIDTH {
        return Ok(stroke.clone());
    }
    // The device box of the path and the pixmap together: no device
    // point of interest is farther from the path than its diagonal.
    let r = path.bounds();
    let (mut x0, mut y0, mut x1, mut y1) = (0.0f64, 0.0f64, w as f64, h as f64);
    for (x, y) in [
        (r.left(), r.top()),
        (r.right(), r.top()),
        (r.left(), r.bottom()),
        (r.right(), r.bottom()),
    ] {
        let (x, y) = (x as f64, y as f64);
        let (dx, dy) = (a * x + c * y + ts.tx as f64, b * x + d * y + ts.ty as f64);
        x0 = x0.min(dx);
        y0 = y0.min(dy);
        x1 = x1.max(dx);
        y1 = y1.max(dy);
    }
    let reach = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
    // Covering with a margin: round caps and joins are drawn with curves
    // that fall slightly inside the true radius.
    let covering = |half: f64| half * s_min >= COVER_SLACK * reach + 2.0;
    if s_min > 0.0 && reach.is_finite() && covering(width / 2.0) && narrowing_is_exact(path, stroke)
    {
        let narrowed = 2.0 * (COVER_SLACK * reach + 2.0) / s_min + 1.0;
        if narrowed * s_max <= MAX_STROKE_DEVICE_WIDTH {
            let mut s = stroke.clone();
            s.width = narrowed as f32;
            return Ok(s);
        }
    }
    Err(Error::Unsupported {
        feature: "stroke width",
        detail: format!(
            "a stroke {:.0} device pixels wide (above {MAX_STROKE_DEVICE_WIDTH:.0}) is not drawn",
            width * s_max
        ),
    })
}

/// How much farther than the farthest pixmap point a stroke must reach
/// to count as covering it (the round caps and joins of a narrower
/// stroke are drawn with curves slightly inside their radius).
const COVER_SLACK: f64 = 1.05;

/// Whether a stroke along `path` that covers the pixmap from every
/// point keeps covering exactly the same pixels at any other covering
/// width. Not for curves (their offsets are approximated, closer to the
/// path at a smaller width), nor where a join bevels — a bevel join, or
/// a miter past its limit, leaves an uncovered wedge at the corner whose
/// depth grows with the width. Round joins and miters within their
/// limit fill the corner at any width.
fn narrowing_is_exact(path: &tiny_skia::Path, stroke: &Stroke) -> bool {
    use tiny_skia::PathSegment as S;
    let mut contour: Vec<(f64, f64)> = Vec::new();
    let mut closed = false;
    let corners_fill = |pts: &[(f64, f64)], closed: bool| -> bool {
        if stroke.line_join == tiny_skia::LineJoin::Round {
            return true;
        }
        // Directions of the non-degenerate pieces, in order.
        let mut dirs: Vec<(f64, f64)> = Vec::new();
        let n = pts.len();
        let last = if closed { n } else { n.saturating_sub(1) };
        for i in 0..last {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = (dx * dx + dy * dy).sqrt();
            if len > 0.0 {
                dirs.push((dx / len, dy / len));
            }
        }
        let pairs = if closed {
            dirs.len()
        } else {
            dirs.len().saturating_sub(1)
        };
        for i in 0..pairs {
            let (u, v) = (dirs[i], dirs[(i + 1) % dirs.len()]);
            // φ, the angle between the incoming piece reversed and the
            // outgoing one; the miter is 1 / sin(φ/2) half-widths long.
            let cos_phi = -(u.0 * v.0 + u.1 * v.1);
            if cos_phi <= -1.0 + 1e-9 {
                continue; // straight on: no corner
            }
            if stroke.line_join == tiny_skia::LineJoin::Bevel {
                return false;
            }
            let sin_half = ((1.0 - cos_phi) / 2.0).max(0.0).sqrt();
            if sin_half <= 0.0 || 1.0 / sin_half > stroke.miter_limit as f64 {
                return false;
            }
        }
        true
    };
    for seg in path.segments() {
        match seg {
            S::MoveTo(p) => {
                if !corners_fill(&contour, closed) {
                    return false;
                }
                contour.clear();
                closed = false;
                contour.push((p.x as f64, p.y as f64));
            }
            S::LineTo(p) => contour.push((p.x as f64, p.y as f64)),
            S::QuadTo(..) | S::CubicTo(..) => return false,
            S::Close => closed = true,
        }
    }
    corners_fill(&contour, closed)
}

/// The rasteriser work a dashed stroke may take. Its time grows with
/// the outline edges crossing each pixmap row and with their number
/// (every row sorts and walks them): the measure is Σ over rows of
/// (edges of the segments that can reach the row)². Measured (release):
/// ≈ 0.1 s per 10¹² — a page of 90 000 round-capped dots at 600 dpi is
/// 5 × 10¹² (0.4 s, as in 0.5.0). An estimate, not a time bound:
/// strokes inside it have been measured at up to a few seconds.
const MAX_DASHED_ROW_WORK: f64 = 1e13;

/// The same measure summed over the dashed strokes of one render: a
/// page repeating strokes each under the bound is refused after ten
/// bounds' worth of estimated work (an estimate, not a time bound).
const MAX_DASHED_PAGE_WORK: f64 = 1e14;

/// And on the outline edges of all the segments, reached or not: each
/// is built and clipped away.
const MAX_DASHED_EDGES: u64 = 4_000_000;

/// The same edges summed over the dashed strokes of one render — the
/// page and everything it draws: forms, patterns, soft masks, Type 3
/// glyphs, annotation appearances. Segments off the pixmap take no row
/// work, yet each is built, stroked and clipped away: without this a page
/// could repeat strokes within `MAX_DASHED_EDGES` without end (512
/// million-unit dashed rectangles took 54 s to render, D1). Measured
/// (release): the heaviest synthetic pages still within the budget —
/// dashed lines on the pixmap — took ≈ 0.43 s, as long as before D1;
/// strokes off it, curves and dashes in gaps less — measurements, not a
/// time bound;
/// the corpus's busiest page uses 74 916 (D1, 2026-11-17).
const MAX_DASHED_RENDER_EDGES: u64 = 4_000_000;

/// The least a dash that is built but not drawn (a covering stroke's,
/// past the one segment it draws) costs against
/// `MAX_DASHED_RENDER_EDGES`: a butt-capped straight dash's outline edges.
/// More pieces cost more (`dashed_stroke`).
const BUILT_DASH_EDGES: u64 = 4;

/// tiny-skia's dasher gives up on a path (and returns no path; the
/// rasteriser then draws nothing) once its `f32` count — Σ over contours
/// of length × pairs / interval — passes a million. A contour shorter
/// than one dash period counts fewer than `pairs` dashes exactly; with at
/// most this many pairs the dasher's `f32` length would have to be a
/// thousand times the contour's for its count to reach a million.
const GAP_MAX_PAIRS: usize = 1_000;

/// The deepest the dasher's measure splits a curve: it halves the
/// parameter span, 2³⁰, while it is at least 2¹⁰.
const MEASURE_MAX_PIECES: u64 = 1 << 20;

/// An upper bound of the straight pieces tiny-skia's dasher measures a
/// curve from `from` through `ctrl` in (one for a line). It halves a
/// curve while a control point lies farther than 0.5 / `res_scale` (per
/// axis) from where a straight one would have it. For the exact
/// halves, that distance is at most `b` · 4⁻ᵈ at depth `d`: `b` a
/// quadratic's second difference / 4, a cubic's larger one × 5/3. The
/// `f32` halving and the comparison add rounding of a few units in the
/// last place of the largest coordinate — allowed for as 16 of them (no
/// curve split deeper than this bound in 600 000 random ones compared
/// with the dasher's own splitting, a third chosen with the tolerance
/// near that rounding, D1); a tolerance not above it is taken to split to
/// the deepest level. Ordinary curves (to 10⁴ units, scales 0.1–10) are
/// bounded at most 4 times over, mostly exactly.
fn measured_pieces(from: tiny_skia::Point, ctrl: &[tiny_skia::Point], res_scale: f32) -> u64 {
    if ctrl.len() < 2 {
        return 1;
    }
    let pts: Vec<(f64, f64)> = std::iter::once(from)
        .chain(ctrl.iter().copied())
        .map(|p| (p.x as f64, p.y as f64))
        .collect();
    let second = |i: usize| {
        let (a, b, c) = (pts[i], pts[i + 1], pts[i + 2]);
        (a.0 - 2.0 * b.0 + c.0)
            .abs()
            .max((a.1 - 2.0 * b.1 + c.1).abs())
    };
    let b = if pts.len() == 3 {
        second(0) / 4.0
    } else {
        second(0).max(second(1)) * 5.0 / 3.0
    };
    let largest = pts
        .iter()
        .fold(0.0f64, |m, p| m.max(p.0.abs()).max(p.1.abs()));
    let noise = 16.0 * largest * f64::powi(2.0, -23) + 1e-37;
    let tolerance = (0.5f32 * (1.0f32 / res_scale)) as f64 - noise;
    if !(tolerance > 0.0 && b.is_finite()) {
        return MEASURE_MAX_PIECES;
    }
    let mut pieces = 1u64;
    let mut deviation = b;
    while deviation > tolerance && pieces < MEASURE_MAX_PIECES {
        deviation /= 4.0;
        pieces *= 2;
    }
    pieces
}

/// What dashing `path` costs before any dash, whatever the dashes:
/// each piece's edges (`piece_edges`), a curve at least the pieces it is
/// measured in (`measured_pieces`), which grow with the resolution scale.
fn input_edges(path: &tiny_skia::Path, res_scale: f32) -> u64 {
    use tiny_skia::PathSegment as S;
    let mut input = 0u64;
    let (mut start, mut last) = (None, None);
    for seg in path.segments() {
        let measured = match (last, seg) {
            (Some(a), S::QuadTo(c, p)) => measured_pieces(a, &[c, p], res_scale),
            (Some(a), S::CubicTo(c1, c2, p)) => measured_pieces(a, &[c1, c2, p], res_scale),
            _ => 0,
        };
        input = input.saturating_add(piece_edges(&seg).max(measured));
        last = match seg {
            S::MoveTo(p) => {
                start = Some(p);
                Some(p)
            }
            S::LineTo(p) | S::QuadTo(_, p) | S::CubicTo(_, _, p) => Some(p),
            S::Close => start,
        };
    }
    input
}

/// The outline edges a path's piece stands for, as `dashed_stroke`
/// counts its dashes' (4 a line, 8 a quadratic, 16 a cubic, 4 a close).
fn piece_edges(seg: &tiny_skia::PathSegment) -> u64 {
    match seg {
        tiny_skia::PathSegment::MoveTo(_) => 0,
        tiny_skia::PathSegment::LineTo(_) | tiny_skia::PathSegment::Close => 4,
        tiny_skia::PathSegment::QuadTo(..) => 8,
        tiny_skia::PathSegment::CubicTo(..) => 16,
    }
}

/// `path` dashed by `dash` (built from `dash_array`) one contour at a
/// time, as the rasteriser's dasher would dash it — it restarts the
/// pattern at every contour, so the dashes are the same — but never
/// dropped whole: a contour the dasher returns nothing for either lies
/// in the first gap, or made the dasher give up on its count. The two
/// are told apart by the contour's length against the dash period, never
/// by predicting the dasher's `f32` count: a contour shorter than one
/// period (its length bounded from above, a curve by its control
/// polygon) with a product length × pairs far from `f32` overflow and at
/// most `GAP_MAX_PAIRS` pairs counts far fewer than a million dashes, so
/// it lies in the gap; any other is refused (D1) — some of them would
/// dash to nothing, a refusal, not a guess. `None`: no dashes at all.
/// A contour with a piece of positive length whose control polygon,
/// divided by `measured_pieces`, is under 10⁻¹⁵ is never taken to lie in
/// the gap either: a conservative threshold, far above where the
/// dasher's `f32` length of it underflows to nothing. The dashes are
/// capped after each contour is dashed, `BUILT_DASH_EDGES` each against
/// `room` — a cap, not a charge: `dashed_stroke` then charges their
/// outline edges, at least as many. One contour builds at most the
/// dasher's million before the check.
fn dash_by_contour(
    path: &tiny_skia::Path,
    dash: &StrokeDash,
    dash_array: &[f64],
    res_scale: f32,
    room: u64,
) -> Result<Option<tiny_skia::Path>, Error> {
    use tiny_skia::PathSegment as S;
    let refused = || Error::Unsupported {
        feature: "dashed stroke",
        detail: "a dashed stroke the dasher gives up on (a million dashes or more) is not drawn"
            .into(),
    };
    let interval: f64 = dash_array.iter().map(|v| *v as f32 as f64).sum();
    let pairs = dash_array.len() / 2;
    let dist = |a: tiny_skia::Point, b: tiny_skia::Point| {
        ((b.x as f64 - a.x as f64).powi(2) + (b.y as f64 - a.y as f64).powi(2)).sqrt()
    };
    // Each contour's dashes, joined at the end (one contour's, the
    // common case, as they are).
    let mut dashed: Vec<tiny_skia::Path> = Vec::new();
    let mut built = 0u64;
    let mut contour = tiny_skia::PathBuilder::new();
    // Its length bounded from above, its first and last points.
    let (mut length, mut start, mut last) = (0.0f64, None::<tiny_skia::Point>, None);
    // A piece of positive length whose measured pieces may underflow.
    let tiny = |len: f64, pieces: u64| len > 0.0 && len / (pieces as f64) < 1e-15;
    let mut underflow = false;
    let mut flush =
        |contour: &mut tiny_skia::PathBuilder, length: f64, underflow: bool| -> Result<(), Error> {
            let Some(c) = std::mem::take(contour).finish() else {
                return Ok(()); // a lone move: no contour
            };
            match c.dash(dash, res_scale) {
                Some(d) => {
                    let dashes = d.segments().filter(|s| matches!(s, S::MoveTo(_))).count();
                    built = built.saturating_add((dashes as u64).saturating_mul(BUILT_DASH_EDGES));
                    if built > room {
                        return Err(Error::Unsupported {
                            feature: "dashed stroke",
                            detail: "a dashed stroke whose segments would take too long to \
                                 rasterise (the render's dashed strokes together, outline \
                                 edges) is not drawn"
                                .into(),
                        });
                    }
                    dashed.push(d);
                    Ok(())
                }
                None => {
                    let in_the_gap = interval > 0.0
                        && interval.is_finite()
                        && length.is_finite()
                        && length < interval
                        && length * (pairs.max(1) as f64) < 1e30
                        && pairs <= GAP_MAX_PAIRS
                        && !underflow;
                    if in_the_gap {
                        Ok(())
                    } else {
                        Err(refused())
                    }
                }
            }
        };
    for seg in path.segments() {
        match seg {
            S::MoveTo(p) => {
                flush(&mut contour, length, underflow)?;
                contour.move_to(p.x, p.y);
                length = 0.0;
                underflow = false;
                start = Some(p);
                last = Some(p);
            }
            S::LineTo(p) => {
                contour.line_to(p.x, p.y);
                let l = last.map_or(0.0, |a| dist(a, p));
                underflow |= tiny(l, 1);
                length += l;
                last = Some(p);
            }
            S::QuadTo(c, p) => {
                contour.quad_to(c.x, c.y, p.x, p.y);
                if let Some(a) = last {
                    let l = dist(a, c) + dist(c, p);
                    underflow |= tiny(l, measured_pieces(a, &[c, p], res_scale));
                    length += l;
                }
                last = Some(p);
            }
            S::CubicTo(c1, c2, p) => {
                contour.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y);
                if let Some(a) = last {
                    let l = dist(a, c1) + dist(c1, c2) + dist(c2, p);
                    underflow |= tiny(l, measured_pieces(a, &[c1, c2, p], res_scale));
                    length += l;
                }
                last = Some(p);
            }
            S::Close => {
                contour.close();
                if let (Some(a), Some(b)) = (last, start) {
                    let l = dist(a, b);
                    underflow |= tiny(l, 1);
                    length += l;
                }
                last = start;
            }
        }
    }
    flush(&mut contour, length, underflow)?;
    if dashed.len() <= 1 {
        return Ok(dashed.pop());
    }
    let mut out = tiny_skia::PathBuilder::new();
    for seg in dashed.iter().flat_map(|d| d.segments()) {
        match seg {
            S::MoveTo(p) => out.move_to(p.x, p.y),
            S::LineTo(p) => out.line_to(p.x, p.y),
            S::QuadTo(p1, p) => out.quad_to(p1.x, p1.y, p.x, p.y),
            S::CubicTo(p1, p2, p) => out.cubic_to(p1.x, p1.y, p2.x, p2.y, p.x, p.y),
            S::Close => out.close(),
        }
    }
    Ok(out.finish())
}

/// What one render's dashed strokes have used of their budgets
/// (`MAX_DASHED_PAGE_WORK`, `MAX_DASHED_RENDER_EDGES`). One per render,
/// never reset during it.
#[derive(Debug, Default, Clone)]
struct DashBudget {
    /// Σ of the strokes' row work.
    row_work: f64,
    /// Σ of the strokes' outline edges.
    edges: u64,
}

/// How to draw `stroke` along `path` under `ts` on a `w`×`h` pixmap.
enum DashedStroke {
    /// No dash: draw as given.
    Undashed,
    /// Nothing to draw (the rasteriser draws nothing either).
    Nothing,
    /// The dashed geometry to stroke without a dash, and that stroke.
    Segments(tiny_skia::Path, Stroke),
}

/// A dashed stroke, dashed here exactly as the rasteriser dashes it
/// (the same resolution scale), so its work can be bounded first
/// (`MAX_DASHED_ROW_WORK`, `MAX_DASHED_EDGES`, and with `spent`, the
/// work of the render's earlier dashed strokes, `MAX_DASHED_PAGE_WORK`
/// and `MAX_DASHED_RENDER_EDGES`), else `Unsupported` ("dashed stroke")
/// — never approximated. A refusal records nothing in `spent`. Every
/// segment is drawn (dropping even an invisible one changes the
/// rasteriser's rounding), except when the stroke covers the whole
/// pixmap from every point of the path through its round or square
/// caps: then any one segment that reaches it paints every pixel fully,
/// as all of them do, and only that one is drawn.
fn dashed_stroke(
    path: &tiny_skia::Path,
    stroke: &Stroke,
    dash_array: &[f64],
    ts: Transform,
    w: u32,
    h: u32,
    spent: &mut DashBudget,
) -> Result<DashedStroke, Error> {
    dashed_stroke_charged(path, stroke, dash_array, ts, w, h, spent, true)
}

/// [`dashed_stroke`], with `stroke` only charged for (its outline bounds
/// the work) when `cover` is false: every segment is returned, whatever
/// that width would cover — the stroke drawn is another.
#[allow(clippy::too_many_arguments)]
fn dashed_stroke_charged(
    path: &tiny_skia::Path,
    stroke: &Stroke,
    dash_array: &[f64],
    ts: Transform,
    w: u32,
    h: u32,
    spent: &mut DashBudget,
    cover: bool,
) -> Result<DashedStroke, Error> {
    let Some(dash) = &stroke.dash else {
        return Ok(DashedStroke::Undashed);
    };
    let res_scale = tiny_skia::PathStroker::compute_resolution_scale(&ts);
    // The path's own pieces are measured and walked whatever the dashes:
    // charged first, before any dashing (D1), so that a path that dashes
    // to nothing still costs. Edges the render may still give dashed
    // strokes, after them.
    let input = input_edges(path, res_scale);
    let left = MAX_DASHED_RENDER_EDGES.saturating_sub(spent.edges);
    if input > left {
        return Err(Error::Unsupported {
            feature: "dashed stroke",
            detail: "a dashed stroke whose segments would take too long to rasterise \
                     (the render's dashed strokes together, outline edges) is not drawn"
                .into(),
        });
    }
    let left = left - input;
    let room = left.min(MAX_DASHED_EDGES);
    let Some(dashed) = dash_by_contour(path, dash, dash_array, res_scale, room)? else {
        spent.edges += input; // within `left` above
        return Ok(DashedStroke::Nothing);
    };
    let (a, b, c, d) = (ts.sx as f64, ts.ky as f64, ts.kx as f64, ts.sy as f64);
    let p = a * a + b * b + c * c + d * d;
    let q = (a * d - b * c).abs();
    let s_max = ((p + (p * p - 4.0 * q * q).max(0.0).sqrt()) / 2.0).sqrt();
    let s_min = if s_max > 0.0 { q / s_max } else { 0.0 };
    let half = stroke.width as f64 / 2.0;
    // How far an outline reaches from its segment, in device pixels: a
    // miter join up to its limit, a square cap √2 half-widths.
    let factor = if stroke.line_join == tiny_skia::LineJoin::Miter {
        (stroke.miter_limit as f64).max(std::f64::consts::SQRT_2)
    } else {
        std::f64::consts::SQRT_2
    };
    let device = |x: f32, y: f32| {
        let (x, y) = (x as f64, y as f64);
        (a * x + c * y + ts.tx as f64, b * x + d * y + ts.ty as f64)
    };
    // Covering from every point, as in `bounded_stroke`, against the box
    // of the whole path and the pixmap; through the caps (a butt cap
    // covers nothing past its segment's end).
    let r = path.bounds();
    let (mut x0, mut y0, mut x1, mut y1) = (0.0f64, 0.0f64, w as f64, h as f64);
    for (x, y) in [
        (r.left(), r.top()),
        (r.right(), r.top()),
        (r.left(), r.bottom()),
        (r.right(), r.bottom()),
    ] {
        let (dx, dy) = device(x, y);
        x0 = x0.min(dx);
        y0 = y0.min(dy);
        x1 = x1.max(dx);
        y1 = y1.max(dy);
    }
    let diag = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
    let covers = cover
        && stroke.line_cap != tiny_skia::LineCap::Butt
        && s_min > 0.0
        && diag.is_finite()
        && half * s_min >= COVER_SLACK * diag + 2.0;

    use tiny_skia::PathSegment as S;
    let mut undashed = stroke.clone();
    undashed.dash = None;
    let mut work = 0u64;
    let mut contour: Vec<S> = Vec::new();
    // The device box a segment's outline can occupy: each straight piece
    // sweeps its two ends ± the normal × the half-width (what a butt cap
    // and a bevel cover); round and square caps, joins (a miter up to its
    // limit) and curves add the half-width × `factor` around their points.
    let round_reach = half * s_max * factor + 2.0;
    let outline_box = |contour: &[S]| -> ([f64; 4], u64) {
        let mut bbox = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        let mut grow = |x: f64, y: f64, r: f64| {
            bbox = [
                bbox[0].min(x - r),
                bbox[1].min(y - r),
                bbox[2].max(x + r),
                bbox[3].max(y + r),
            ];
        };
        // Edges: the two caps (curves for round), then each piece's sides.
        let mut edges: u64 = match stroke.line_cap {
            tiny_skia::LineCap::Butt => 0,
            tiny_skia::LineCap::Square => 8,
            tiny_skia::LineCap::Round => 16,
        };
        let mut last: Option<tiny_skia::Point> = None;
        let (mut first, mut corners) = (None, 0usize);
        for seg in contour {
            match *seg {
                S::MoveTo(p) => {
                    first = Some(p);
                    last = Some(p);
                }
                S::LineTo(p) => {
                    edges = edges.saturating_add(4);
                    if let Some(a) = last {
                        let (dx, dy) = (p.x as f64 - a.x as f64, p.y as f64 - a.y as f64);
                        let len = (dx * dx + dy * dy).sqrt();
                        let (nx, ny) = if len > 0.0 {
                            (-dy / len * half, dx / len * half)
                        } else {
                            (0.0, 0.0)
                        };
                        for (x, y) in [(a.x as f64, a.y as f64), (p.x as f64, p.y as f64)] {
                            for sgn in [-1.0, 1.0] {
                                let (u, v) = device((x + sgn * nx) as f32, (y + sgn * ny) as f32);
                                grow(u, v, 2.0);
                            }
                        }
                        if corners > 0 {
                            let (u, v) = device(a.x, a.y);
                            grow(u, v, round_reach); // the join at `a`
                        }
                        corners += 1;
                    }
                    last = Some(p);
                }
                S::QuadTo(p1, p2) | S::CubicTo(p1, _, p2) => {
                    edges = edges.saturating_add(if matches!(seg, S::QuadTo(..)) { 8 } else { 16 });
                    let pts: &[tiny_skia::Point] = match seg {
                        S::CubicTo(c1, c2, e) => &[*c1, *c2, *e],
                        _ => &[p1, p2],
                    };
                    for pt in last.iter().chain(pts) {
                        let (u, v) = device(pt.x, pt.y);
                        grow(u, v, round_reach);
                    }
                    last = pts.last().copied();
                    corners += 1;
                }
                // `Path::dash` emits open segments only; counted for safety.
                S::Close => edges = edges.saturating_add(4),
            }
        }
        // Caps at the two ends (a butt cap adds nothing).
        if stroke.line_cap != tiny_skia::LineCap::Butt {
            for pt in first.iter().chain(last.iter()) {
                let (u, v) = device(pt.x, pt.y);
                grow(u, v, round_reach);
            }
        }
        (bbox, edges)
    };
    // A segment's outline edges and, when it can reach the pixmap, the
    // pixmap rows it can reach.
    let measure = |contour: &[S]| -> (Option<(usize, usize)>, u64) {
        let ([bx0, by0, bx1, by1], edges) = outline_box(contour);
        let reaches = bx1 >= 0.0 && by1 >= 0.0 && bx0 <= w as f64 && by0 <= h as f64;
        let rows = reaches.then(|| {
            let top = (by0.max(0.0).floor() as usize).min(h as usize);
            let bottom = (by1.min(h as f64).ceil() as usize).clamp(top + 1, h as usize + 1);
            (top, bottom)
        });
        (rows, edges)
    };
    let replay = |contour: &[S]| {
        let mut pb = tiny_skia::PathBuilder::new();
        for seg in contour {
            match *seg {
                S::MoveTo(p) => pb.move_to(p.x, p.y),
                S::LineTo(p) => pb.line_to(p.x, p.y),
                S::QuadTo(p1, p2) => pb.quad_to(p1.x, p1.y, p2.x, p2.y),
                S::CubicTo(p1, p2, p3) => pb.cubic_to(p1.x, p1.y, p2.x, p2.y, p3.x, p3.y),
                S::Close => pb.close(),
            }
        }
        pb.finish()
    };
    let too_much = |what: &str| Error::Unsupported {
        feature: "dashed stroke",
        detail: format!(
            "a dashed stroke whose segments would take too long to rasterise ({what}) is not drawn"
        ),
    };
    // Edges entering (+) and leaving (−) each row, summed below.
    let mut rows_delta = vec![0.0f64; h as usize + 2];
    let mut segments = dashed.segments().peekable();
    // A covering stroke draws its first segment that reaches the pixmap
    // only — but every segment was dashed and is walked here, so all are
    // counted (D1): by their pieces' edges without the caps (none of them
    // but the one drawn has its outline built), at least
    // `BUILT_DASH_EDGES`; the one drawn with its caps.
    let cap_edges: u64 = match stroke.line_cap {
        tiny_skia::LineCap::Butt => 0,
        tiny_skia::LineCap::Square => 8,
        tiny_skia::LineCap::Round => 16,
    };
    let mut covering: Option<Vec<S>> = None;
    while let Some(seg) = segments.next() {
        contour.push(seg);
        if !matches!(segments.peek(), None | Some(S::MoveTo(_))) {
            continue;
        }
        let (rows, edges) = measure(&contour);
        if covering.is_some() || (rows.is_some() && covers) {
            let units = if covering.is_none() {
                covering = Some(contour.clone());
                edges
            } else {
                edges.saturating_sub(cap_edges).max(BUILT_DASH_EDGES)
            };
            work = work.saturating_add(units);
            if work > left {
                return Err(too_much(
                    "the render's dashed strokes together, outline edges",
                ));
            }
            contour.clear();
            continue;
        }
        work = work.saturating_add(edges);
        if work > MAX_DASHED_EDGES {
            return Err(too_much("outline edges"));
        }
        if work > left {
            return Err(too_much(
                "the render's dashed strokes together, outline edges",
            ));
        }
        if let Some((top, bottom)) = rows {
            rows_delta[top] += edges as f64;
            rows_delta[bottom] -= edges as f64;
        }
        contour.clear();
    }
    if let Some(one) = covering {
        // Within `left`, checked above (`left` net of `input`): no overflow.
        spent.edges += input + work;
        return Ok(match replay(&one) {
            Some(one) => DashedStroke::Segments(one, undashed),
            None => DashedStroke::Nothing,
        });
    }
    let (mut active, mut row_work) = (0.0f64, 0.0f64);
    for d in &rows_delta[..h as usize] {
        active += d;
        row_work += active * active;
    }
    if row_work > MAX_DASHED_ROW_WORK {
        return Err(too_much("edges per row"));
    }
    if spent.row_work + row_work > MAX_DASHED_PAGE_WORK {
        return Err(too_much(
            "the render's dashed strokes together, edges per row",
        ));
    }
    spent.row_work += row_work;
    // Within `left`, checked above (`left` net of `input`): no overflow.
    spent.edges += input + work;
    Ok(DashedStroke::Segments(dashed, undashed))
}

/// Stroke `path` on `pixmap` through [`dashed_stroke`].
#[allow(clippy::too_many_arguments)]
fn stroke_bounded(
    pixmap: &mut Pixmap,
    spent: &mut DashBudget,
    path: &tiny_skia::Path,
    paint: &Paint,
    stroke: &Stroke,
    dash_array: &[f64],
    ts: Transform,
    clip: Option<&Mask>,
) -> Result<(), Error> {
    match dashed_stroke(
        path,
        stroke,
        dash_array,
        ts,
        pixmap.width(),
        pixmap.height(),
        spent,
    )? {
        DashedStroke::Undashed => pixmap.stroke_path(path, paint, stroke, ts, clip),
        DashedStroke::Nothing => {}
        DashedStroke::Segments(p, s) => pixmap.stroke_path(&p, paint, &s, ts, clip),
    }
    Ok(())
}

/// An object read through [`deref_cached`]: an indirect one shared from
/// the cache (with the reference that ends its chain), a direct one
/// borrowed where it stands.
pub(crate) enum Held<'a> {
    Shared(IndirectRef, Rc<Object>),
    Borrowed(&'a Object),
}

impl Held<'_> {
    /// The object at the end of the reference chain, if indirect.
    fn end(&self) -> Option<IndirectRef> {
        match self {
            Held::Shared(r, _) => Some(*r),
            Held::Borrowed(_) => None,
        }
    }
}

impl std::ops::Deref for Held<'_> {
    type Target = Object;
    fn deref(&self) -> &Object {
        match self {
            Held::Shared(_, o) => o,
            Held::Borrowed(o) => o,
        }
    }
}

/// What [`ObjectCache`] may hold, estimated, before it is emptied: it is
/// a memo (resolving again gives the same object), so emptying it costs
/// only a later read, charged to `max_total_decoded_bytes`.
const OBJECT_CACHE_BYTES: usize = 64 << 20;

/// Colour spaces [`Renderer::select_colorspace`] keeps per resources
/// dictionary before starting again (a parse again re-reads, charged).
const MAX_NAMED_SPACES: usize = 256;

/// Indirect objects read once each — one page's annotations and the live
/// states of each appearance state dictionary, or the XObjects one
/// painting or redaction walk draws. Keyed by the object
/// a chain ends at, so references aliasing one object share one copy: the
/// cache holds at most each distinct object once, and about
/// [`OBJECT_CACHE_BYTES`] in all.
#[derive(Clone, Default)]
pub(crate) struct ObjectCache {
    objects: HashMap<IndirectRef, Rc<Object>>,
    /// A reference whose chain ends at a cached object.
    ends: HashMap<IndirectRef, IndirectRef>,
    /// The live states of a state dictionary, by the role and the end of
    /// the nearest indirect object holding it (0 `/N`, 1 `/AP`, 2 the
    /// annotation).
    live: HashMap<(u8, IndirectRef), Rc<Vec<Vec<u8>>>>,
    /// Estimated bytes held.
    held: usize,
    /// The last object too large to keep within the bound, kept apart
    /// (not counted in `held`, replaced by the next such one): one large
    /// object used again and again is read once; large objects used in
    /// turn are read again, charged.
    big: Option<(IndirectRef, Rc<Object>)>,
    /// Whether a reference's chain ends at null, for every link of every
    /// chain tested by [`null_cached`]; kept when the cache is emptied (it
    /// holds no objects), so each object is read once to tell.
    null_ends: HashMap<IndirectRef, bool>,
}

impl ObjectCache {
    /// The object cached for the chain end `end`, if any.
    fn lookup(&self, end: IndirectRef) -> Option<Rc<Object>> {
        self.objects.get(&end).cloned().or_else(|| {
            self.big
                .as_ref()
                .filter(|(r, _)| *r == end)
                .map(|(_, v)| v.clone())
        })
    }
    /// Keep `v`, the object the chain end `end` holds. A read again
    /// (after the cache was emptied, or of an object too large to keep)
    /// is charged by the document.
    fn keep(&mut self, end: IndirectRef, v: Rc<Object>) {
        if self.admit(crate::object::approx_bytes(&v)) {
            self.objects.insert(end, v);
        } else {
            self.big = Some((end, v));
        }
    }
    /// Account for `bytes` more; `false` (and nothing kept) when that
    /// alone exceeds the bound. Past the bound the cache is emptied first.
    fn admit(&mut self, bytes: usize) -> bool {
        if bytes > OBJECT_CACHE_BYTES {
            return false;
        }
        if self.held + bytes > OBJECT_CACHE_BYTES {
            self.objects.clear();
            self.ends.clear();
            self.live.clear();
            self.held = 0;
        }
        self.held += bytes;
        true
    }
}

/// `doc.deref(o)` through `cache`: a direct object borrowed, an indirect
/// one resolved once (one hop at a time, as `resolve` follows a chain,
/// with its cycle check) and shared.
pub(crate) fn deref_cached<'a>(
    doc: &Document,
    cache: &mut ObjectCache,
    o: &'a Object,
) -> Result<Held<'a>, Error> {
    let Object::Ref(r) = o else {
        return Ok(Held::Borrowed(o));
    };
    let mut cur = *r;
    let mut chain = Vec::new();
    let mut seen = std::collections::HashSet::new();
    loop {
        if let Some(&end) = cache.ends.get(&cur) {
            cur = end;
        }
        if let Some(v) = cache.lookup(cur) {
            for c in chain {
                cache.ends.insert(c, cur);
            }
            return Ok(Held::Shared(cur, v));
        }
        if !seen.insert(cur) {
            return Err(Error::CycleDetected {
                context: "indirect reference chain",
            });
        }
        match doc.resolve_one_hop(cur)? {
            Object::Ref(next) => {
                chain.push(cur);
                cur = next;
            }
            v => {
                let v = Rc::new(v);
                cache.keep(cur, v.clone());
                for c in chain {
                    cache.ends.insert(c, cur);
                }
                return Ok(Held::Shared(cur, v));
            }
        }
    }
}

/// Whether `o` is null (§7.3.10: a reference to an undefined object is),
/// as `doc.deref(o)` tells, reading each chain end once for the page: the
/// answer is recorded for every link and never forgotten, and the object
/// read is kept for [`deref_cached`].
fn null_cached(doc: &Document, cache: &mut ObjectCache, o: &Object) -> Result<bool, Error> {
    let Object::Ref(r) = o else {
        return Ok(matches!(o, Object::Null));
    };
    let mut cur = *r;
    let mut chain = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let null = loop {
        if let Some(&b) = cache.null_ends.get(&cur) {
            break b;
        }
        let end = cache.ends.get(&cur).copied().unwrap_or(cur);
        if let Some(v) = cache.lookup(end) {
            break matches!(*v, Object::Null);
        }
        if !seen.insert(cur) {
            return Err(Error::CycleDetected {
                context: "indirect reference chain",
            });
        }
        match doc.resolve_one_hop(cur)? {
            Object::Ref(next) => {
                chain.push(cur);
                cur = next;
            }
            v => {
                // Kept, so the caller that goes on to use it does not
                // read it again.
                let null = matches!(v, Object::Null);
                cache.keep(cur, Rc::new(v));
                for c in &chain {
                    cache.ends.insert(*c, cur);
                }
                chain.push(cur);
                break null;
            }
        }
    };
    for c in chain {
        cache.null_ends.insert(c, null);
    }
    Ok(null)
}

/// Re-read a single key from the (indirect) page object. `/Annots` and
/// `/UserUnit` are not part of the inherited attributes stored on
/// `Page`, so they are fetched lazily here.
fn page_dict_entry(doc: &Document, page: &Page, key: &[u8]) -> Result<Option<Object>, Error> {
    let pref = match page.object_ref() {
        Some(r) => r,
        None => return Ok(None),
    };
    let obj = doc.resolve(pref)?;
    let dict = obj
        .as_dict()
        .ok_or_else(|| Error::Structure("page object is not a dictionary".into()))?;
    match dict.get(key) {
        None => Ok(None),
        Some(v) => Ok(Some(doc.deref(v)?)),
    }
}

/// What `draw_annotations` recorded per `/Annots` index for extraction
/// (`Renderer::take_annotation_spans`).
pub(crate) struct AnnotationSpans {
    /// The extracted characters each drawn appearance produced.
    pub(crate) spans: Vec<(usize, std::ops::Range<usize>)>,
    /// Not drawn: Hidden, NoView, or optional content that is OFF.
    pub(crate) hidden: Vec<usize>,
    /// Read under a recovery rule.
    pub(crate) recovered: Vec<usize>,
}

/// The page's `/Annots` entries (`None` when absent or null).
pub(crate) fn page_annots(doc: &Document, page: &Page) -> Result<Option<Vec<Object>>, Error> {
    match page_dict_entry(doc, page, b"Annots")? {
        None | Some(Object::Null) => Ok(None),
        Some(Object::Array(a)) => Ok(Some(a)),
        Some(_) => Err(Error::Structure("/Annots is not an array".into())),
    }
}

fn rect_is_finite(r: &crate::page::Rect) -> bool {
    [r.llx, r.lly, r.urx, r.ury].iter().all(|v| v.is_finite())
}

/// CropBox width/height after `/Rotate` (90/270 swap them).
fn crop_size_after_rotate(crop: &crate::page::Rect, rotate: i64) -> (f64, f64) {
    let w = (crop.urx - crop.llx).abs();
    let h = (crop.ury - crop.lly).abs();
    match rotate {
        90 | 270 => (h, w),
        _ => (w, h),
    }
}

/// Pixels for `pts` points at `dpi`: rounded up, so the whole page box
/// is drawn (a 595.28 pt A4 width at 96 dpi is 793.7 px → 794; rounding
/// to nearest dropped the last 0.3 px column). Computed as
/// `pts × dpi / 72`, as pdftoppm does, so an exact size stays exact.
fn checked_px(pts: f64, dpi: f64, limits: &Limits) -> Result<u32, Error> {
    let px = pts * dpi / 72.0;
    if !(px.is_finite() && px >= 0.0) {
        return Err(Error::Structure(format!(
            "non-finite or negative pixel dimension ({px})"
        )));
    }
    let rounded = px.ceil();
    if rounded > limits.max_render_pixels as f64 {
        return Err(Error::LimitExceeded {
            limit: "max_render_pixels",
            max: limits.max_render_pixels as u64,
        });
    }
    Ok(rounded as u32)
}

/// Map PDF user space to pixmap space, as tiny-skia's f32 transform and
/// in f64.
///
/// `/Rotate` rotates the displayed page counterclockwise in user space
/// (§7.7.3.3). The CropBox is moved to the origin, rotated about it,
/// shifted so the rotated bounds start at (0,0), then scaled and
/// y-flipped into pixmap coordinates.
fn build_page_transform(
    crop: &crate::page::Rect,
    rotate: i64,
    scale: f64,
) -> Result<(Transform, Matrix), Error> {
    let (_w_pts, h_pts) = crop_size_after_rotate(crop, rotate);

    // Step 1: CropBox.ll -> origin.
    let t1 = Matrix::translate(-crop.llx, -crop.lly);
    // Step 2: rotate about the origin; the rotated CropBox bounds can
    // extend negative, so shift them back to start at (0,0).
    // /Rotate is *clockwise* when the page is displayed (§7.7.3.3),
    // which is a negative angle in y-up user space.
    let (cw, ch) = (crop.urx - crop.llx, crop.ury - crop.lly);
    let rot = Matrix::rotate(-rotate as f64);
    let mut minx = f64::INFINITY;
    let mut miny = f64::INFINITY;
    for (x, y) in [(0.0, 0.0), (cw, 0.0), (0.0, ch), (cw, ch)] {
        let (rx, ry) = rot.transform(x, y);
        minx = minx.min(rx);
        miny = miny.min(ry);
    }
    let t2 = Matrix::translate(-minx, -miny);
    // Step 3: scale and flip y; after the flip the top of the box is
    // at pixmap height.
    let flip = Matrix::scale(scale, -scale).concat(Matrix::translate(0.0, h_pts * scale));

    let m = t1.concat(rot).concat(t2).concat(flip);
    if !m.is_finite() {
        return Err(Error::Structure("page transform is not finite".into()));
    }
    Ok((
        Transform::from_row(
            m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32,
        ),
        m,
    ))
}

// --------------------------------------------------------------------
// The interpreter
// --------------------------------------------------------------------

pub(crate) struct Renderer<'a> {
    limits: &'a Limits,
    doc: &'a Document,
    pixmap: &'a mut Pixmap,
    /// page→pixmap transform (crop offset, rotate, dpi scale, y flip).
    user_to_pix: Transform,
    /// `user_to_pix` in f64, for decisions that depend on where a
    /// coordinate falls between pixels (glyph placement).
    user_to_pix_exact: Matrix,
    gs: GraphicsState,
    gs_stack: Vec<GraphicsState>,
    path: CurrentPath,
    in_text: bool,
    /// Glyph outlines (device space) accumulated by the text clipping
    /// modes `Tr 4`–`7` inside the current text object; intersected
    /// with the clip at `ET` (§9.3.6). `None` = no clipping mode used.
    text_clip: Option<PathBuilder>,
    /// Current effective `/Resources` dictionary — the page's at top
    /// level, the form's own while executing a Form XObject.
    /// §7.8.3: a form without `/Resources` inherits the caller's
    /// (obsolete but encountered in ≤1.1 files).
    resources: Object,
    /// Current `Do` nesting depth (forms containing forms).
    xobject_depth: u32,
    /// Cumulative `Do` invocations this page (bounds sibling fan-out).
    xobject_invocations: u64,
    /// XObjects read once each for the painting; one read again (the
    /// cache emptied, or too large to keep) is charged ([`ObjectCache`]).
    xobjects: ObjectCache,
    /// References currently being painted — for direct/indirect form
    /// recursion. Same form used at different spots is fine; a form
    /// that (transitively) invokes itself is not.
    xobject_stack: Vec<IndirectRef>,
    /// Text-object matrices (§9.4.1) — *not* part of `q`/`Q`; reset by
    /// `BT` and discarded by `ET`. Kept on the renderer, not in
    /// `GraphicsState`.
    text_tm: Matrix,
    text_tlm: Matrix,
    /// Cumulative count of character codes processed this page —
    /// bounds total glyph work regardless of how strings are split
    /// across `Tj`/`TJ`/forms.
    text_codes: u64,
    /// If `Some`, text-showing ops also record an [`ExtractedChar`]
    /// per character code — used by [`crate::text_extract`].
    extract: Option<Vec<crate::text_extract::CharInfo>>,
    /// Extraction with annotations: per `/Annots` index, the range of
    /// `extract` its normal appearance produced, and the indices not
    /// drawn because they are hidden (flags or optional content).
    annot_spans: Vec<(usize, std::ops::Range<usize>)>,
    annot_hidden: Vec<usize>,
    /// `/Annots` indices read under a recovery rule (an appearance
    /// skipped, or drawn with one): see `draw_annotations`.
    annot_recovered: Vec<usize>,
    /// Cumulative UTF-8 bytes of resolved Unicode stored in `extract`.
    extract_unicode_bytes: u64,
    /// `true` while serving `extract_text`: painting work (path
    /// rasterisation, clip masks, image decoding) is skipped — the
    /// interpreter still walks every operator so text state, resources
    /// and limits behave exactly as during a render.
    extraction_only: bool,
    /// Extraction: compute each glyph's outline for its `bounds`. Off
    /// where only the characters are wanted: what is extracted is the
    /// same either way.
    glyph_bounds: bool,
    /// Non-embedded fonts drawn with a bundled substitute this page
    /// (deduplicated) — surfaced on [`RenderedPage`].
    substitutions: Vec<crate::fontsubst::FontSubstitution>,
    /// Colour-space approximations recorded this page (deduplicated)
    /// — surfaced on [`RenderedPage::color_approximations`].
    color_approximations: Vec<String>,
    /// Images decoded below full resolution (see
    /// `RenderedPage::image_approximations`).
    /// Depth of knockout *shape* passes in progress (see
    /// `knockout_pass`): opacity is not applied while > 0.
    knockout_shape: u32,
    image_approximations: std::cell::RefCell<Vec<String>>,
    /// Requested JPEG output size for the next DCT decode (scaled
    /// decode of an oversized image), consumed by `dct_decode`.
    dct_target: std::cell::Cell<Option<(u16, u16)>>,
    /// `/DefaultGray`, `/DefaultRGB`, `/DefaultCMYK` of the current
    /// resources (§8.6.5.6), resolved lazily and dropped whenever
    /// `resources` changes — see [`Self::device_space`].
    default_spaces: Option<[Rc<ColorSpace>; 3]>,
    /// The colour spaces `cs`/`CS` selected by name from the current
    /// resources, parsed once each and dropped with `default_spaces`.
    named_spaces: HashMap<Vec<u8>, Rc<ColorSpace>>,
    /// Bytes of offscreen group layers currently alive — bounded by
    /// `max_render_buffer_bytes` together with the page pixmap.
    layer_bytes: u64,
    /// How colours are painted: `Rgb`, or one of the two passes of a
    /// DeviceCMYK blending space (`run_cmyk_group`, `render_page`).
    paint_target: PaintTarget,
    /// Nesting of DeviceCMYK two-pass regions (a page or group, and one
    /// inside a soft mask computed within it): at most
    /// `MAX_CMYK_REGIONS`.
    cmyk_regions: u32,
    /// Set when something inside a DeviceCMYK region cannot be painted
    /// in its passes (`cmyk_unsupported`): the outermost region is then
    /// painted again in RGB, as a whole.
    cmyk_fallback: Option<String>,
    /// Depth of DeviceCMYK regions being painted again in RGB after
    /// their passes were abandoned: no group inside them starts passes of
    /// its own (each region is attempted once, whatever its nesting).
    cmyk_suppressed: u32,
    /// `dashed_stroke`'s work so far in this render, bounded by
    /// `MAX_DASHED_PAGE_WORK` and `MAX_DASHED_RENDER_EDGES`.
    dash_work: DashBudget,
    /// Bytes of the graphics-state masks currently alive (`GsMask`),
    /// bounded by `max_render_buffer_bytes` apart from the layers.
    mask_bytes: Rc<std::cell::Cell<u64>>,
    /// Pattern space → page space for the content stream being run
    /// (§8.7.3.1): identity for the page, the form's CTM (after its
    /// `/Matrix`) inside a Form XObject or Type 3 glyph.
    pattern_base: Matrix,
    /// Nesting depth of tiling-pattern cells being painted.
    pattern_depth: u32,
    /// Nesting depth of Type 3 glyphs being run.
    type3_depth: u32,
    /// Tiling patterns (by indirect reference) whose cells are being
    /// painted — a cell that paints with its own pattern is a cycle.
    pattern_stack: Vec<IndirectRef>,
    /// Tiling cells executed individually on this page
    /// (`max_pattern_tiles`).
    pattern_tiles: u64,
    /// Depth of `/PaintType 2` (uncoloured) cells being painted: colour
    /// operators inside are ignored (§8.7.3.3).
    uncolored_depth: u32,
    /// Pixels of the target per device pixel: 1 on the page, more in a
    /// supersampled tiling texture (`paint_tiles_texture`). A line of
    /// width 0 is one device pixel wide, and stroke adjustment is off,
    /// there.
    texel_scale: f64,
    /// Device pixels → the current target's pixels: identity on the
    /// page, the exact (possibly anisotropic) map into a supersampled
    /// tiling texture. A line of width 0 is stroked one device pixel wide
    /// through it.
    device_to_target: Transform,
    /// Optional-content configuration of the document (§8.11).
    oc: crate::optcontent::OcConfig,
    /// Extraction only: report text inside hidden optional content too
    /// (`extract_text_all`). Never set while painting.
    oc_include_hidden: bool,
    /// One frame per open `BMC`/`BDC` (§14.6): whether it hides its
    /// content and whether it carries `/ActualText`.
    mc_stack: Vec<McFrame>,
    /// Open frames that hide their content. While non-zero nothing is
    /// painted or extracted; the graphics state keeps evolving.
    hidden: u32,
}

/// A marked-content frame (see `Renderer::mc_stack`).
#[derive(Clone)]
struct McFrame {
    hidden: bool,
    /// `/ActualText` replacement for the span; `emitted` once the
    /// first shown character carried it.
    actual: Option<(String, bool)>,
}

/// A `/PatternType 2` pattern: a shading plus its `/Matrix`.
struct ShadingPattern {
    shading: Rc<Shading>,
    matrix: Matrix,
    /// The paint target the shading's colours were converted for.
    target: PaintTarget,
}

/// A `/PatternType 1` tiling pattern (§8.7.3): the cell content stream
/// and the parameters that place its copies.
struct TilingPattern {
    dict: Dict,
    raw: Vec<u8>,
    matrix: Matrix,
    /// Normalised `/BBox` (cell clip).
    bbox: crate::page::Rect,
    xstep: f64,
    ystep: f64,
    /// `/PaintType 2`: the cell paints in this colour (the `scn`
    /// components through the base space), ignoring its own colour
    /// operators.
    under: Option<Color>,
    /// `under`'s base space and components (the cell's fill colour).
    under_src: Option<(Rc<ColorSpace>, Vec<f64>)>,
    /// The paint target `under` was converted for.
    target: PaintTarget,
    resources: Object,
    entry_ref: Option<IndirectRef>,
}

/// What a `/Pattern` colour currently selects.
enum PatternPaint {
    Shading(Rc<ShadingPattern>),
    Tiling(Rc<TilingPattern>),
}

/// Deepest nesting of tiling-pattern cells (a cell filling with a
/// pattern whose cell fills with a pattern …).
const MAX_PATTERN_DEPTH: u32 = 8;
/// Up to this many cells a fill is executed cell by cell (crisp,
/// exact); denser tilings go through the periodic texture.
const DIRECT_TILES: u64 = 64;
/// A tiling's periodic texture (`paint_tiles_texture`): up to this many
/// texture pixels per device pixel along each axis, fewer for a large
/// cell so that the texture stays near TEXTURE_TEXELS pixels, at least
/// TEXTURE_MIN pixels each way, and never more than TEXTURE_MAX_TEXELS
/// (a larger cell is executed tile by tile).
const TEXTURE_SCALE: f64 = 8.0;
const TEXTURE_TEXELS: u64 = 1 << 18;
const TEXTURE_MIN: u32 = 32;
const TEXTURE_MAX_TEXELS: u64 = 1 << 21;
/// A rotated or skewed device pixel is integrated in this many parts
/// per axis, each over its bounding box in the texture.
const TEXTURE_SKEW_SPLIT: u32 = 2;
/// Rows of the device layer the texture is integrated into at a time.
const TEXTURE_STRIP_ROWS: u32 = 64;

/// The size of a tiling's periodic texture (`texture_plan`).
#[derive(Clone, Copy, Debug)]
struct TexturePlan {
    width: u32,
    height: u32,
}
/// How many steps a /BBox of `extent` reaches across: the tiles that
/// paint into one step of the tiling along that axis (1: no overlap).
fn tiling_reach(extent: f64, step: f64) -> f64 {
    ((extent / step) * (1.0 - 1e-9)).ceil().max(1.0)
}

/// The smallest and largest stretch (singular values) of the linear
/// part of `ts`.
fn stretch(ts: Transform) -> (f64, f64) {
    let (a, b, c, d) = (ts.sx as f64, ts.ky as f64, ts.kx as f64, ts.sy as f64);
    let p = a * a + b * b + c * c + d * d;
    let q = (a * d - b * c).abs();
    let s_max = ((p + (p * p - 4.0 * q * q).max(0.0).sqrt()) / 2.0).sqrt();
    let s_min = if s_max > 0.0 { q / s_max } else { 0.0 };
    (s_min, s_max)
}

/// The bytes of a `width` × `height` periodic texture and its
/// summed-area table.
fn texture_bytes(width: u32, height: u32) -> u64 {
    let (w, h) = (width as u64, height as u64);
    w * h * 4 + (w + 1) * (h + 1) * std::mem::size_of::<[f64; 4]>() as u64
}

/// The summed-area table of one period of a periodic texture
/// (premultiplied RGBA): the exact integral of the texture — constant
/// over each texture pixel, repeated in both directions — over any
/// axis-aligned rectangle, in texture pixels, wherever it lies.
struct PeriodicSat {
    width: usize,
    height: usize,
    /// (width + 1) × (height + 1): the integral over [0, i] × [0, j].
    sums: Vec<[f64; 4]>,
}

impl PeriodicSat {
    fn new(tex: &Pixmap) -> PeriodicSat {
        let (w, h) = (tex.width() as usize, tex.height() as usize);
        let mut sums = vec![[0f64; 4]; (w + 1) * (h + 1)];
        let px = tex.pixels();
        for j in 0..h {
            let mut row = [0f64; 4];
            for i in 0..w {
                let p = px[j * w + i];
                let c = [p.red(), p.green(), p.blue(), p.alpha()];
                for k in 0..4 {
                    row[k] += c[k] as f64;
                    sums[(j + 1) * (w + 1) + i + 1][k] = sums[j * (w + 1) + i + 1][k] + row[k];
                }
            }
        }
        PeriodicSat {
            width: w,
            height: h,
            sums,
        }
    }

    fn at(&self, i: usize, j: usize) -> [f64; 4] {
        self.sums[j * (self.width + 1) + i]
    }

    /// The integral over [0, x] × [0, y] of the periodic texture, for
    /// x, y ≥ 0: whole periods and the bilinear remainder (the texture
    /// is constant per pixel, so its integral is bilinear between grid
    /// points).
    fn integral(&self, x: f64, y: f64) -> [f64; 4] {
        let (w, h) = (self.width as f64, self.height as f64);
        let (qx, qy) = ((x / w).floor(), (y / h).floor());
        let (rx, ry) = (x - qx * w, y - qy * h);
        let (ix, iy) = (
            (rx as usize).min(self.width - 1),
            (ry as usize).min(self.height - 1),
        );
        let (fx, fy) = (rx - ix as f64, ry - iy as f64);
        let lerp = |a: [f64; 4], b: [f64; 4], t: f64| -> [f64; 4] {
            [0, 1, 2, 3].map(|k| a[k] + (b[k] - a[k]) * t)
        };
        let s = lerp(
            lerp(self.at(ix, iy), self.at(ix + 1, iy), fx),
            lerp(self.at(ix, iy + 1), self.at(ix + 1, iy + 1), fx),
            fy,
        );
        let total = self.at(self.width, self.height);
        // Full-height columns up to rx, full-width rows up to ry.
        let cols = lerp(self.at(ix, self.height), self.at(ix + 1, self.height), fx);
        let rows = lerp(self.at(self.width, iy), self.at(self.width, iy + 1), fy);
        [0, 1, 2, 3].map(|k| qx * qy * total[k] + qx * rows[k] + qy * cols[k] + s[k])
    }

    /// The average over [u, u + du] × [v, v + dv] (du, dv > 0).
    fn average(&self, u: f64, v: f64, du: f64, dv: f64) -> [f64; 4] {
        // Shift by whole periods so the corners are small and positive.
        let (w, h) = (self.width as f64, self.height as f64);
        let (u, v) = (u - (u / w).floor() * w, v - (v / h).floor() * h);
        let (a, b) = (self.integral(u + du, v + dv), self.integral(u, v + dv));
        let (c, d) = (self.integral(u + du, v), self.integral(u, v));
        let area = du * dv;
        [0, 1, 2, 3].map(|k| (a[k] - b[k] - c[k] + d[k]) / area)
    }
}

/// A device-space mask of the graphics state (clip, hard clip, soft
/// mask). Held through `Rc`: saving the state (`q`, a form, a group)
/// shares it, and a clip that changes a shared mask makes a new one
/// (`clip_intersect`). Its bytes count in `live` from creation to
/// drop, so the masks alive at once are bounded ([`MaskBudget`]).
#[derive(Debug)]
struct GsMask {
    mask: Mask,
    live: Rc<std::cell::Cell<u64>>,
    /// `mask_bounds(&mask)`, once asked; reset by every change.
    bounds: std::cell::OnceCell<Option<(i32, i32, i32, i32)>>,
}

impl GsMask {
    fn bytes(&self) -> u64 {
        self.mask.data().len() as u64
    }

    fn bounds(&self) -> Option<(i32, i32, i32, i32)> {
        *self.bounds.get_or_init(|| mask_bounds(&self.mask))
    }
}

impl Drop for GsMask {
    fn drop(&mut self) {
        self.live.set(self.live.get().saturating_sub(self.bytes()));
    }
}

impl std::ops::Deref for GsMask {
    type Target = Mask;
    fn deref(&self) -> &Mask {
        &self.mask
    }
}

/// The bound on the graphics state's masks: every live [`GsMask`]
/// together within `max` — `max_render_buffer_bytes`, an allowance of
/// its own beside the page and its layers (a page at a high resolution
/// legitimately holds a page-sized clip per nesting level).
struct MaskBudget {
    live: Rc<std::cell::Cell<u64>>,
    max: u64,
}

impl MaskBudget {
    fn check(&self) -> Result<(), Error> {
        if self.live.get() > self.max {
            return Err(Error::LimitExceeded {
                limit: "max_render_buffer_bytes",
                max: self.max,
            });
        }
        Ok(())
    }

    /// `mask` as a counted graphics-state mask, or `LimitExceeded`.
    fn wrap(&self, mask: Mask) -> Result<Rc<GsMask>, Error> {
        let m = GsMask {
            live: self.live.clone(),
            mask,
            bounds: Default::default(),
        };
        self.live.set(self.live.get().saturating_add(m.bytes()));
        self.check()?;
        Ok(Rc::new(m))
    }
}

impl GraphicsState {
    /// The clip as the rasteriser takes it.
    fn clip_mask(&self) -> Option<&Mask> {
        self.clip.as_deref().map(|m| &m.mask)
    }
}

/// Whether the convex device quadrilateral `q` (corners in order)
/// contains every pixel of the inclusive pixel box `b` whole (edges may
/// touch): the rasteriser covers each of those pixels fully
/// (`tests::a_holding_rect_leaves_the_mask_unchanged`).
fn quad_holds_box(q: &[(f64, f64); 4], b: (i32, i32, i32, i32)) -> bool {
    let (x0, y0, x1, y1) = (b.0 as f64, b.1 as f64, b.2 as f64 + 1.0, b.3 as f64 + 1.0);
    let side = |i: usize, (x, y): (f64, f64)| {
        let (ax, ay) = q[i];
        let (bx, by) = q[(i + 1) % 4];
        (bx - ax) * (y - ay) - (by - ay) * (x - ax)
    };
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    let all = |positive: bool| {
        (0..4).all(|i| {
            corners.iter().all(|&c| {
                if positive {
                    side(i, c) >= 0.0
                } else {
                    side(i, c) <= 0.0
                }
            })
        })
    };
    // A zero-area quad (a point or line BBox) holds nothing: its clip
    // empties the page.
    let area2: f64 = (0..4)
        .map(|i| q[i].0 * q[(i + 1) % 4].1 - q[(i + 1) % 4].0 * q[i].1)
        .sum();
    q.iter().all(|(x, y)| x.is_finite() && y.is_finite())
        && area2 != 0.0
        && (all(true) || all(false))
}

/// Device bounding box (inclusive pixels) of the non-zero coverage in
/// `mask`, or `None` when it is empty.
fn mask_bounds(mask: &Mask) -> Option<(i32, i32, i32, i32)> {
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    let data = mask.data();
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    let mut any = false;
    for y in 0..h {
        let row = &data[y * w..(y + 1) * w];
        let Some(first) = row.iter().position(|&v| v != 0) else {
            continue;
        };
        let last = row.iter().rposition(|&v| v != 0).unwrap_or(first);
        any = true;
        x0 = x0.min(first);
        x1 = x1.max(last);
        y0 = y0.min(y);
        y1 = y;
    }
    any.then_some((x0 as i32, y0 as i32, x1 as i32, y1 as i32))
}

/// Interpreter state a pattern cell replaces while it runs.
struct CellSaved {
    gs: GraphicsState,
    gs_stack: Vec<GraphicsState>,
    resources: Object,
    pattern_base: Matrix,
    path: CurrentPath,
    in_text: bool,
    text_clip: Option<PathBuilder>,
    text_tm: Matrix,
    text_tlm: Matrix,
    pushed_ref: bool,
    uncolored: bool,
}

impl<'a> Renderer<'a> {
    /// Build a renderer that records extracted characters instead of
    /// painting them. The pixmap is still allocated (to satisfy the
    /// struct's invariants) but `extract` captures the text stream.
    pub(crate) fn for_extraction(
        doc: &'a Document,
        page: &Page,
        opts: &'a RenderOptions,
        pixmap: &'a mut Pixmap,
    ) -> Result<Renderer<'a>, Error> {
        let limits = &opts.limits;
        // Annotation appearances are not part of the page content's
        // text; extraction runs them only on request
        // (`TextOptions::with_annotations`, through `draw_annotations`)
        // and reports them apart.
        // Extraction reports PDF user-space (CropBox) coordinates, so
        // no page→pixmap transform and no page-sized pixel buffer are
        // needed. The struct still requires a live pixmap: the
        // caller's 1×1 placeholder — nothing is painted in extraction
        // mode.
        let resources = page
            .resources()
            .cloned()
            .unwrap_or(Object::Dict(Default::default()));
        Ok(Renderer {
            limits,
            doc,
            pixmap,
            user_to_pix: Transform::default(),
            user_to_pix_exact: Matrix::IDENTITY,
            gs: GraphicsState::new(),
            gs_stack: Vec::new(),
            path: CurrentPath::default(),
            in_text: false,
            text_clip: None,
            resources,
            xobject_depth: 0,
            xobject_invocations: 0,
            xobjects: ObjectCache::default(),
            xobject_stack: Vec::new(),
            text_tm: Matrix::IDENTITY,
            text_tlm: Matrix::IDENTITY,
            text_codes: 0,
            extract: Some(Vec::new()),
            annot_spans: Vec::new(),
            annot_hidden: Vec::new(),
            annot_recovered: Vec::new(),
            extract_unicode_bytes: 0,
            extraction_only: true,
            glyph_bounds: true,
            substitutions: Vec::new(),
            color_approximations: Vec::new(),
            image_approximations: Default::default(),
            knockout_shape: 0,
            dct_target: std::cell::Cell::new(None),
            default_spaces: None,
            named_spaces: HashMap::new(),
            layer_bytes: 0,
            paint_target: PaintTarget::Rgb,
            cmyk_regions: 0,
            cmyk_fallback: None,
            cmyk_suppressed: 0,
            mask_bytes: Rc::default(),
            dash_work: DashBudget::default(),
            pattern_base: Matrix::IDENTITY,
            pattern_depth: 0,
            type3_depth: 0,
            pattern_stack: Vec::new(),
            pattern_tiles: 0,
            uncolored_depth: 0,
            texel_scale: 1.0,
            device_to_target: Transform::identity(),
            oc: crate::optcontent::OcConfig::from_catalog(doc)?,
            oc_include_hidden: false,
            mc_stack: Vec::new(),
            hidden: 0,
        })
    }

    /// The entry `name` of the resource category `category` as stored
    /// (a reference, or a direct object), the resources and category
    /// dictionaries read through the painting's [`ObjectCache`]; `None`
    /// when absent. The errors of [`Document::resolve_resource`].
    fn resource_entry(&mut self, category: &str, name: &[u8]) -> Result<Option<Object>, Error> {
        let doc = self.doc;
        let res = deref_cached(doc, &mut self.xobjects, &self.resources)?;
        let res = res
            .as_dict()
            .ok_or_else(|| Error::Structure("/Resources is not a dictionary".into()))?;
        let Some(cat) = res.get(category.as_bytes()) else {
            return Ok(None);
        };
        let cat = deref_cached(doc, &mut self.xobjects, cat)?;
        let cat = cat.as_dict().ok_or_else(|| {
            Error::Structure(format!("/Resources /{category} is not a dictionary"))
        })?;
        Ok(cat.get(name).cloned())
    }

    /// [`Document::resolve_resource`] through the painting's
    /// [`ObjectCache`]: a resource used at every operator is read once.
    fn resource(&mut self, category: &str, name: &[u8]) -> Result<Option<Rc<Object>>, Error> {
        let Some(entry) = self.resource_entry(category, name)? else {
            return Ok(None);
        };
        Ok(Some(
            match deref_cached(self.doc, &mut self.xobjects, &entry)? {
                Held::Shared(_, o) => o,
                Held::Borrowed(o) => Rc::new(o.clone()),
            },
        ))
    }

    /// Replace the effective `/Resources`, returning the previous one.
    /// Every switch goes through here so the `/Default*` colour-space
    /// cache never outlives the dictionary it was read from.
    fn swap_resources(&mut self, resources: Object) -> Object {
        self.default_spaces = None;
        self.named_spaces.clear();
        std::mem::replace(&mut self.resources, resources)
    }

    /// Take the extracted character buffer (extraction mode only).
    /// Characters extracted so far.
    pub(crate) fn extracted_len(&self) -> usize {
        self.extract.as_ref().map_or(0, Vec::len)
    }

    /// UTF-8 bytes of Unicode text extracted so far (the budget used).
    pub(crate) fn extracted_unicode_bytes(&self) -> u64 {
        self.extract_unicode_bytes
    }

    pub(crate) fn take_extracted(&mut self) -> Option<Vec<crate::text_extract::CharInfo>> {
        self.extract.take()
    }

    /// Extraction mode: report text in hidden optional content too.
    pub(crate) fn include_hidden_content(&mut self) {
        debug_assert!(self.extraction_only);
        self.oc_include_hidden = true;
    }

    /// Extraction without per-glyph bounds (no outlines evaluated).
    pub(crate) fn skip_glyph_bounds(&mut self) {
        debug_assert!(self.extraction_only);
        self.glyph_bounds = false;
    }

    pub(crate) fn run(&mut self, ops: &[Operation]) -> Result<(), Error> {
        for op in ops {
            self.execute(op)?;
        }
        Ok(())
    }

    fn execute(&mut self, op: &Operation) -> Result<(), Error> {
        // §8.2 Figure 9 placement: inside a path object (after a path
        // construction op, before the painting/`n` that ends it) only
        // path-construction ops, W/W*, and the terminating painting
        // op are allowed. Everything else — graphics-state ops,
        // colour ops, marked content, text, XObjects — is out of
        // order and rejected rather than interpreted under undefined
        // semantics.
        if self.path.in_progress && !op.is_path_level() {
            if self.doc.recovery_mode() {
                // Recovery rule: applied where it stands, before the
                // path is painted — the reading every major reader
                // gives a colour or state change inside a path object.
                self.doc.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::OperatorInsidePathObject,
                    detail: op.name().to_string(),
                });
            } else {
                return Err(placement_err(op.name()));
            }
        }
        // §8.7.3.3: an uncoloured pattern cell "shall not" set colour;
        // the colour comes from the `scn` that selected the pattern,
        // so colour operators inside are ignored, as every viewer does.
        if self.uncolored_depth > 0
            && matches!(
                op,
                Operation::SetGrayStroke(_)
                    | Operation::SetGrayFill(_)
                    | Operation::SetRgbStroke(..)
                    | Operation::SetRgbFill(..)
                    | Operation::SetCmykStroke(..)
                    | Operation::SetCmykFill(..)
                    | Operation::SetColorSpaceStroke(_)
                    | Operation::SetColorSpaceFill(_)
                    | Operation::SetColorStroke(_)
                    | Operation::SetColorFill(_)
            )
        {
            return Ok(());
        }
        // The operators that can re-enter `run` — `Do` (forms, groups,
        // annotation appearances), `gs` (a soft mask's group), text
        // showing (Type 3 CharProcs), path painting and inline stencil
        // images (tiling pattern cells) — are dispatched from this small
        // frame, so the operator match's large frame is not on the stack
        // once per nesting level (R2: stack per level measured,
        // `docs/plans/v0.5.1.md`).
        if let Some(r) = self.execute_reentrant(op) {
            return r;
        }
        self.execute_op(op)
    }

    /// The re-entrant operators of [`Renderer::execute`]; `None` for
    /// every other operator. `execute_op` keeps an arm for each of
    /// these too (same calls); they are not reached through `execute`.
    #[inline(never)]
    fn execute_reentrant(&mut self, op: &Operation) -> Option<Result<(), Error>> {
        Some(match op {
            Operation::Do(n) => self.do_xobject(n),
            Operation::SetExtGState(n) => self.apply_extgstate(n),
            // A stencil image painted with a pattern runs the pattern's
            // cell.
            Operation::InlineImage { dict, data } => {
                if !self.extraction_only && self.hidden == 0 {
                    self.paint_inline_image(dict, data)
                } else {
                    Ok(())
                }
            }
            Operation::ShowText(_) | Operation::ShowTextAdjusted(_)
                if self.skips_show_without_font(op.name()) =>
            {
                Ok(())
            }
            Operation::ShowText(s) => self.show_text(s),
            Operation::ShowTextAdjusted(items) => self.show_text_adjusted(items),
            Operation::NextLineShowText(s) => {
                // ' ≡ T* string Tj
                self.next_line();
                self.show_text(s)
            }
            Operation::SetSpacingNextLineShowText {
                word_spacing,
                char_spacing,
                text,
            } => {
                // " ≡ aw Tw ac Tc string '
                self.gs.text.word_spacing = *word_spacing;
                self.gs.text.char_spacing = *char_spacing;
                self.next_line();
                self.show_text(text)
            }
            Operation::Stroke => self.paint_path(PaintKind::Stroke),
            Operation::CloseAndStroke => {
                self.close_open_subpath();
                self.paint_path(PaintKind::Stroke)
            }
            Operation::Fill => self.paint_path(PaintKind::Fill(FillRule::Winding)),
            Operation::FillEvenOdd => self.paint_path(PaintKind::Fill(FillRule::EvenOdd)),
            Operation::FillAndStroke => self.paint_path(PaintKind::FillStroke(FillRule::Winding)),
            Operation::FillAndStrokeEvenOdd => {
                self.paint_path(PaintKind::FillStroke(FillRule::EvenOdd))
            }
            Operation::CloseFillAndStroke => {
                self.close_open_subpath();
                self.paint_path(PaintKind::FillStroke(FillRule::Winding))
            }
            Operation::CloseFillAndStrokeEvenOdd => {
                self.close_open_subpath();
                self.paint_path(PaintKind::FillStroke(FillRule::EvenOdd))
            }
            _ => return None,
        })
    }

    /// `T*`'s move: to the start of the next line, `leading` below.
    fn next_line(&mut self) {
        let t = Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -self.gs.text.leading);
        self.text_tlm = t.concat(self.text_tlm);
        self.text_tm = self.text_tlm;
    }

    /// The operator dispatch of [`Renderer::execute`], after its
    /// placement checks.
    #[inline(never)]
    fn execute_op(&mut self, op: &Operation) -> Result<(), Error> {
        match op {
            // ---- graphics state stack ---------------------------
            Operation::SaveState => {
                if self.gs_stack.len() >= self.limits.max_gsave_depth {
                    return Err(Error::LimitExceeded {
                        limit: "max_gsave_depth",
                        max: self.limits.max_gsave_depth as u64,
                    });
                }
                self.gs_stack.push(self.gs.clone());
            }
            Operation::RestoreState => {
                self.gs = self
                    .gs_stack
                    .pop()
                    .ok_or_else(|| Error::Structure("Q without matching q".into()))?;
                // NB: the current path is NOT part of graphics state.
            }
            Operation::ConcatMatrix(m) => {
                if !m.is_finite() {
                    return Err(Error::Structure(
                        "cm operands must be finite numbers".into(),
                    ));
                }
                // PDF: CTM' = cm × CTM — the operand maps the *new*
                // user space into the old one, so it applies first.
                // `concat` runs `self` before its argument ⇒ `cm.concat(ctm)`.
                self.gs.ctm = m.concat(self.gs.ctm);
            }
            Operation::SetLineWidth(w) => self.gs.line_width = *w,
            Operation::SetLineCap(c) => self.gs.line_cap = (*c).clamp(0, 2) as u8,
            Operation::SetLineJoin(j) => self.gs.line_join = (*j).clamp(0, 2) as u8,
            Operation::SetMiterLimit(m) => self.gs.miter_limit = *m,
            Operation::SetDash { dashes, phase } => self.gs.dash = Some((dashes.clone(), *phase)),
            Operation::SetFlatness(f) => self.gs.flatness = *f,
            Operation::SetRenderingIntent(name) => {
                // No effect on device-space output (no colour
                // management). §8.6.5.8: an unrecognised name falls back
                // to RelativeColorimetric — recorded.
                if !matches!(
                    name.as_slice(),
                    b"AbsoluteColorimetric"
                        | b"RelativeColorimetric"
                        | b"Saturation"
                        | b"Perceptual"
                ) {
                    self.doc
                        .push_warning(crate::Warning::UnknownRenderingIntent {
                            name: String::from_utf8_lossy(name).into_owned(),
                        });
                }
            }

            // ---- path construction ------------------------------
            // Path elements are stored in user space and transformed by
            // `CTM_paint × page→pixmap` when consumed (§8.4.3.1).
            Operation::MoveTo(x, y) => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("m after W/W*"));
                }
                self.path.bump_elements(self.limits)?;
                self.path.builder.move_to(*x as f32, *y as f32);
                self.path.subpath_start = (*x as f32, *y as f32);
                self.path.has_open_subpath = true;
                self.path.in_progress = true;
            }
            Operation::LineTo(x, y) => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("l after W/W*"));
                }
                if !self.path.has_current_point() {
                    return Err(Error::Structure(
                        "l without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path.bump_elements(self.limits)?;
                self.path.builder.line_to(*x as f32, *y as f32);
                self.path.has_open_subpath = true;
            }
            Operation::CurveTo(x1, y1, x2, y2, x3, y3) => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("c after W/W*"));
                }
                if !self.path.has_current_point() {
                    return Err(Error::Structure(
                        "c without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path.bump_elements(self.limits)?;
                self.path.builder.cubic_to(
                    *x1 as f32, *y1 as f32, *x2 as f32, *y2 as f32, *x3 as f32, *y3 as f32,
                );
                self.path.has_open_subpath = true;
            }
            Operation::CurveToV(x2, y2, x3, y3) => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("v after W/W*"));
                }
                if !self.path.has_current_point() {
                    return Err(Error::Structure(
                        "v without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path.bump_elements(self.limits)?;
                // §8.5.2.2: the current point and (x2, y2) are the
                // control points.
                let (x0, y0) = self.path.current_point();
                self.path
                    .builder
                    .cubic_to(x0, y0, *x2 as f32, *y2 as f32, *x3 as f32, *y3 as f32);
                self.path.has_open_subpath = true;
            }
            Operation::CurveToY(x1, y1, x3, y3) => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("y after W/W*"));
                }
                if !self.path.has_current_point() {
                    return Err(Error::Structure(
                        "y without a preceding m/re (no current point)".into(),
                    ));
                }
                self.path.bump_elements(self.limits)?;
                self.path.builder.cubic_to(
                    *x1 as f32, *y1 as f32, *x3 as f32, *y3 as f32, *x3 as f32, *y3 as f32,
                );
                self.path.has_open_subpath = true;
            }
            Operation::ClosePath => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("h after W/W*"));
                }
                // `h` with no open subpath is a no-op (nothing to
                // close); most readers accept it.
                if !self.path.has_open_subpath {
                    return Ok(());
                }
                self.path.bump_elements(self.limits)?;
                self.path.builder.close();
                self.path.has_open_subpath = false;
            }
            Operation::Rectangle(x, y, w, h) => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("re after W/W*"));
                }
                self.path.bump_elements(self.limits)?;
                self.path.builder.move_to(*x as f32, *y as f32);
                self.path.subpath_start = (*x as f32, *y as f32);
                self.path.builder.line_to((*x + *w) as f32, *y as f32);
                self.path
                    .builder
                    .line_to((*x + *w) as f32, (*y + *h) as f32);
                self.path.builder.line_to(*x as f32, (*y + *h) as f32);
                self.path.builder.close();
                self.path.has_open_subpath = false;
                self.path.in_progress = true;
            }

            // ---- painting ---------------------------------------
            Operation::Stroke => self.paint_path(PaintKind::Stroke)?,
            Operation::CloseAndStroke => {
                self.close_open_subpath();
                self.paint_path(PaintKind::Stroke)?
            }
            Operation::Fill => self.paint_path(PaintKind::Fill(FillRule::Winding))?,
            Operation::FillEvenOdd => self.paint_path(PaintKind::Fill(FillRule::EvenOdd))?,
            Operation::FillAndStroke => {
                self.paint_path(PaintKind::FillStroke(FillRule::Winding))?
            }
            Operation::FillAndStrokeEvenOdd => {
                self.paint_path(PaintKind::FillStroke(FillRule::EvenOdd))?
            }
            Operation::CloseFillAndStroke => {
                self.close_open_subpath();
                self.paint_path(PaintKind::FillStroke(FillRule::Winding))?
            }
            Operation::CloseFillAndStrokeEvenOdd => {
                self.close_open_subpath();
                self.paint_path(PaintKind::FillStroke(FillRule::EvenOdd))?
            }
            Operation::EndPath => {
                // `n` ends the path without painting; a pending W/W*
                // clip is still installed (the path was the clip
                // operand).
                if self.path.pending_clip.is_some() {
                    self.install_clip()?;
                }
                self.path.reset();
            }

            // ---- clipping -----------------------------------------
            // §8.5.4: W/W* mark the current path as a clip operand;
            // the clip is *installed* when the path is consumed —
            // at a painting op or at `n`. The path itself is not
            // consumed by W, so a following paint op paints it under
            // the *pre-W* clip and then the new clip takes effect for
            // subsequent painting. A `W`+`n` sequence installs the clip
            // without painting.
            Operation::Clip => {
                if self.path.pending_clip.is_some() {
                    // §8.5.4: one clipping op per path object — a
                    // second W in the same path is out of order.
                    return Err(placement_err("second W/W* in the same path object"));
                }
                self.path.pending_clip = Some(FillRule::Winding);
            }
            Operation::ClipEvenOdd => {
                if self.path.pending_clip.is_some() {
                    return Err(placement_err("second W/W* in the same path object"));
                }
                self.path.pending_clip = Some(FillRule::EvenOdd);
            }

            // ---- colour --------------------------------------------
            // §8.6.8: G/RG/K select the device space (or its /Default*
            // replacement) *and* set the colour, like `cs` + `sc`.
            Operation::SetGrayStroke(g) => self.select_device_color(0, &[*g], true)?,
            Operation::SetGrayFill(g) => self.select_device_color(0, &[*g], false)?,
            Operation::SetRgbStroke(r, g, b) => self.select_device_color(1, &[*r, *g, *b], true)?,
            Operation::SetRgbFill(r, g, b) => self.select_device_color(1, &[*r, *g, *b], false)?,
            Operation::SetCmykStroke(c, m, y, k) => {
                self.select_device_color(2, &[*c, *m, *y, *k], true)?
            }
            Operation::SetCmykFill(c, m, y, k) => {
                self.select_device_color(2, &[*c, *m, *y, *k], false)?
            }
            Operation::SetColorSpaceStroke(n) => self.select_colorspace(n, true)?,
            Operation::SetColorSpaceFill(n) => self.select_colorspace(n, false)?,
            Operation::SetColorStroke(ops) => self.set_color(ops, true)?,
            Operation::SetColorFill(ops) => self.set_color(ops, false)?,

            // ---- text ---------------------------------------------
            Operation::BeginText => {
                if self.in_text {
                    return Err(Error::Structure("BT inside a text object".into()));
                }
                self.in_text = true;
                // §9.4.1: BT resets Tm and Tlm to identity.
                self.text_tm = Matrix::IDENTITY;
                self.text_tlm = Matrix::IDENTITY;
            }
            Operation::EndText => {
                if !self.in_text {
                    return Err(Error::Structure("ET without a matching BT".into()));
                }
                self.in_text = false;
                // §9.3.6: the glyphs shown in a clipping mode become
                // the clip once the text object ends — an empty set
                // (a clipping mode with no glyph outline) clips
                // everything away.
                if let Some(b) = self.text_clip.take() {
                    if !self.extraction_only {
                        match b.finish() {
                            Some(p) => {
                                self.clip_intersect(&p, FillRule::Winding, Transform::identity())?
                            }
                            None => self.clip_empty()?,
                        }
                    }
                }
            }
            // Text-state operators — usable both inside and outside
            // BT/ET (their values persist across text objects).
            Operation::SetCharSpacing(v) => self.gs.text.char_spacing = *v,
            Operation::SetWordSpacing(v) => self.gs.text.word_spacing = *v,
            Operation::SetHorizontalScaling(v) => self.gs.text.h_scale = *v / 100.0,
            Operation::SetTextLeading(v) => self.gs.text.leading = *v,
            Operation::SetTextRenderingMode(m) => {
                if *m < 0 || *m > 7 {
                    return Err(Error::Structure(format!("Tr {m} out of range 0..=7")));
                }
                self.gs.text.render_mode = *m;
            }
            Operation::SetTextRise(v) => self.gs.text.rise = *v,
            Operation::SetTextFont { font, size } => {
                // §9.3.1: the size is a scale factor; a negative one
                // mirrors the glyphs (both axes), as the readers draw it.
                // Zero would make every glyph and advance degenerate.
                if !(size.is_finite() && *size != 0.0) {
                    return Err(Error::Structure(format!(
                        "Tf size {size} is not a finite non-zero number"
                    )));
                }
                let f = crate::font::load_font(self.doc, &self.resources, font, self.limits)?;
                // Record a substituted (non-embedded) font once per page
                // so the caller can tell this render from a faithful one.
                if let Some(s) = f.substitution() {
                    if !self.substitutions.contains(&s) {
                        self.substitutions.push(s);
                    }
                }
                self.gs.text.font = Some(f);
                self.gs.text.font_name = font.clone();
                self.gs.text.font_size = *size;
            }
            // Positioning — Tm/Tlm updates per §9.4.2.
            Operation::MoveTextPosition(tx, ty) => {
                // Tm = Tlm = [1 0 0 1 tx ty] × Tlm
                let t = Matrix::new(1.0, 0.0, 0.0, 1.0, *tx, *ty);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
            }
            Operation::MoveTextPositionAndSetLeading(tx, ty) => {
                // −ty TL ; tx ty Td
                self.gs.text.leading = -*ty;
                let t = Matrix::new(1.0, 0.0, 0.0, 1.0, *tx, *ty);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
            }
            Operation::SetTextMatrix(m) => {
                self.text_tm = *m;
                self.text_tlm = *m;
            }
            // T* ≡ 0 -Tl Td
            Operation::NextLine => self.next_line(),
            // Showing.
            Operation::ShowText(_) | Operation::ShowTextAdjusted(_)
                if self.skips_show_without_font(op.name()) => {}
            Operation::ShowText(s) => self.show_text(s)?,
            Operation::ShowTextAdjusted(items) => self.show_text_adjusted(items)?,
            Operation::NextLineShowText(s) => {
                // ' ≡ T* string Tj
                let t = Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -self.gs.text.leading);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
                self.show_text(s)?;
            }
            Operation::SetSpacingNextLineShowText {
                word_spacing,
                char_spacing,
                text,
            } => {
                // " ≡ aw Tw ac Tc string '
                self.gs.text.word_spacing = *word_spacing;
                self.gs.text.char_spacing = *char_spacing;
                let t = Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -self.gs.text.leading);
                self.text_tlm = t.concat(self.text_tlm);
                self.text_tm = self.text_tlm;
                self.show_text(text)?;
            }

            // ---- XObject / shading / ExtGState --------------------
            Operation::Do(n) => self.do_xobject(n)?,
            Operation::Shading(n) => self.paint_shading_op(n)?,
            Operation::InlineImage { dict, data } => {
                if !self.extraction_only && self.hidden == 0 {
                    self.paint_inline_image(dict, data)?;
                }
            }
            Operation::SetExtGState(n) => self.apply_extgstate(n)?,

            // ---- marked content / compatibility -----------------
            Operation::MarkedContentPoint(_) => {
                // §10.5.2: MP takes a tag only; it is metadata with no
                // rendering effect.
            }
            Operation::DesignatedMarkedContentPoint { .. } => {
                // §10.5.2: DP is a point — properties (even /OC) have
                // no span to hide.
            }
            Operation::BeginMarkedContentWithProps { tag, properties } => {
                self.begin_marked(tag, properties)?;
            }
            Operation::BeginMarkedContent(_) => self.push_marked(McFrame {
                hidden: false,
                actual: None,
            })?,
            Operation::EndMarkedContent => self.end_marked()?,
            Operation::BeginCompatibility | Operation::EndCompatibility => {}
            Operation::Type3SetWidth { .. } | Operation::Type3SetWidthAndBox { .. } => {
                // d0/d1 only have meaning inside a Type3 /CharProcs
                // stream (handled by the glyph executor). At page level
                // they are a malformed-file quirk — ignore.
            }
            Operation::Unknown { .. } => {
                // §7.8.2: inside BX/EX unknown ops may be ignored.
            }
        }
        Ok(())
    }

    /// `BDC tag props`: open a marked-content frame. Two property
    /// kinds matter (§8.11.3.2, §14.9.4):
    ///
    /// * `/OC` — the properties name an OCG or OCMD; the frame hides
    ///   its content when the document's default configuration says
    ///   so (`OcConfig::visible`). Painting, image/form invocation and
    ///   text extraction stop until the matching `EMC`; the graphics
    ///   state (including clipping) keeps evolving, exactly as for
    ///   visible content.
    /// * `/ActualText` on any tag — the replacement text for the
    ///   span; extraction reports it instead of the glyphs' Unicode.
    ///
    /// The `properties` operand may be a name (resolved against the
    /// current `/Properties` resource subdictionary — kept as the raw
    /// reference so an OCG can be identified) or a direct dictionary.
    /// An unresolvable name is a structure error, never ignored.
    fn begin_marked(&mut self, tag: &[u8], properties: &Object) -> Result<(), Error> {
        let raw = match properties {
            Object::Name(n) => {
                match self.resource_entry("Properties", n)? {
                    Some(o) => o,
                    None if self.doc.recovery_mode() => {
                        // Recovery rule: no properties, hence no
                        // optional-content membership — the sequence
                        // is plain marked content and stays visible.
                        self.doc.push_warning(crate::Warning::RecoveryApplied {
                            rule: crate::RecoveryRule::IgnoredUndefinedProperty,
                            detail: format!("/{}", show_name(n)),
                        });
                        Object::Dict(Dict::new())
                    }
                    None => {
                        return Err(Error::Structure(format!(
                            "marked-content /Properties entry /{} is undefined",
                            show_name(n)
                        )))
                    }
                }
            }
            obj @ Object::Dict(_) => obj.clone(),
            _ => {
                return self.push_marked(McFrame {
                    hidden: false,
                    actual: None,
                })
            }
        };
        let dict_obj = match deref_cached(self.doc, &mut self.xobjects, &raw)? {
            Held::Shared(_, o) => o,
            Held::Borrowed(o) => Rc::new(o.clone()),
        };
        let dict = dict_obj.as_dict().ok_or_else(|| {
            Error::Structure("marked-content properties is not a dictionary".into())
        })?;
        let mut frame = McFrame {
            hidden: false,
            actual: None,
        };
        if tag == b"OC" {
            let reference = match raw {
                Object::Ref(r) => Some(r),
                _ => None,
            };
            let visible = self.oc.visible_dict(self.doc, reference, dict)?;
            frame.hidden = !visible && !self.oc_include_hidden;
        }
        if let Some(at) = dict.get(b"ActualText".as_slice()) {
            let at = self.doc.deref(at)?;
            let text = match at {
                Object::String(bytes) => pdf_text_string(&bytes),
                _ => return Err(Error::Structure("/ActualText is not a string".into())),
            };
            // An enclosing span is superseded for this range: it must
            // not emit its own text again when it closes.
            for f in self.mc_stack.iter_mut().rev() {
                if let Some((_, emitted)) = &mut f.actual {
                    *emitted = true;
                    break;
                }
            }
            frame.actual = Some((text, false));
        }
        self.push_marked(frame)
    }

    fn push_marked(&mut self, frame: McFrame) -> Result<(), Error> {
        if self.mc_stack.len() >= self.limits.max_nesting_depth as usize {
            return Err(Error::LimitExceeded {
                limit: "max_nesting_depth (marked content)",
                max: self.limits.max_nesting_depth as u64,
            });
        }
        if frame.hidden {
            self.hidden += 1;
        }
        self.mc_stack.push(frame);
        Ok(())
    }

    /// `EMC`: close the innermost frame. A span whose `/ActualText`
    /// never reached a shown character still contributes its text to
    /// extraction as one synthetic, advance-less entry at the current
    /// text position.
    fn end_marked(&mut self) -> Result<(), Error> {
        // The content parser guarantees balance; a stray EMC here
        // would be its bug, so tolerate rather than fail.
        let Some(frame) = self.mc_stack.pop() else {
            return Ok(());
        };
        if frame.hidden {
            self.hidden -= 1;
        }
        if let Some((text, false)) = frame.actual {
            if self.hidden == 0 && self.extract.is_some() && !text.is_empty() {
                let t = &self.gs.text;
                let origin = if self.in_text {
                    Matrix::new(t.font_size * t.h_scale, 0.0, 0.0, t.font_size, 0.0, t.rise)
                        .concat(self.text_tm)
                        .concat(self.gs.ctm)
                        .transform(0.0, 0.0)
                } else {
                    (self.gs.ctm.e, self.gs.ctm.f)
                };
                self.extract_unicode_bytes =
                    self.extract_unicode_bytes.saturating_add(text.len() as u64);
                if self.extract_unicode_bytes > self.limits.max_extracted_unicode_bytes {
                    return Err(Error::LimitExceeded {
                        limit: "max_extracted_unicode_bytes",
                        max: self.limits.max_extracted_unicode_bytes,
                    });
                }
                let (font_size, rise, render_mode) = (t.font_size, t.rise, t.render_mode as u8);
                let in_text = self.in_text;
                if let Some(buf) = self.extract.as_mut() {
                    buf.push(crate::text_extract::CharInfo {
                        code: 0,
                        unicode: Some(text),
                        resolved_via: crate::text_extract::ResolveKind::ActualText,
                        origin,
                        advance: (0.0, 0.0),
                        bounds: None,
                        render_mode,
                        font_size,
                        rise,
                        tj_adjust: 0.0,
                        in_text,
                    });
                }
            }
        }
        Ok(())
    }

    /// The `/ActualText` that replaces the character about to be
    /// shown: the whole string for the span's first character, `""`
    /// for the rest, `None` outside any such span.
    fn take_actual_text(&mut self) -> Option<String> {
        for f in self.mc_stack.iter_mut().rev() {
            if let Some((text, emitted)) = &mut f.actual {
                if *emitted {
                    return Some(String::new());
                }
                *emitted = true;
                return Some(text.clone());
            }
        }
        None
    }

    /// The combined user→pixmap transform used at paint time:
    /// `CTM × page→pixmap`. Path elements were built in user space and
    /// are transformed once by this when the path is consumed
    /// (§8.4.3.1).
    ///
    /// A CTM that is finite but *singular* (determinant 0 — e.g.
    /// `0 0 0 0 e f cm`) collapses every point onto a line or a point;
    /// ISO 32000-1 does not define the behaviour of a non-invertible
    /// CTM and tiny-skia would silently rasterize a degenerate path.
    /// Rather than emit nothing for a page that asked to be drawn, we
    /// refuse it: painting under a singular CTM is a transform we
    /// cannot honour.
    fn paint_ts(&self) -> Result<Transform, Error> {
        let ctm = &self.gs.ctm;
        if !ctm.is_finite() {
            return Err(Error::Structure("non-finite CTM".into()));
        }
        // det = a·d − b·c. Exact zero means non-invertible; we do not
        // epsilon-reject near-singular matrices (anisotropic and
        // tiny-scale transforms are still renderable).
        let det = ctm.a * ctm.d - ctm.b * ctm.c;
        if det == 0.0 {
            return Err(Error::Unsupported {
                feature: "singular CTM (determinant 0)",
                detail: format!(
                    "CTM {ctm} is not invertible — painting under a degenerate \
                     transform is not supported"
                ),
            });
        }
        let ctm_ts = Transform::from_row(
            ctm.a as f32,
            ctm.b as f32,
            ctm.c as f32,
            ctm.d as f32,
            ctm.e as f32,
            ctm.f as f32,
        );
        Ok(ctm_ts.post_concat(self.user_to_pix))
    }

    fn close_open_subpath(&mut self) {
        if self.path.has_open_subpath {
            self.path.builder.close();
            self.path.has_open_subpath = false;
        }
    }

    /// The device space the `G`/`RG`/`K` family selects (`idx` 0 =
    /// Gray, 1 = RGB, 2 = CMYK), honouring a `/DefaultGray`-style
    /// override in the current resources (§8.6.5.6). Resolved once per
    /// resources dictionary and cached in `default_spaces`.
    fn device_space(&mut self, idx: usize) -> Result<Rc<ColorSpace>, Error> {
        if self.default_spaces.is_none() {
            let mut parsed: Vec<Rc<ColorSpace>> = Vec::with_capacity(3);
            for name in [&b"DeviceGray"[..], b"DeviceRGB", b"DeviceCMYK"] {
                let cs = ColorSpace::parse(
                    self.doc,
                    &Object::Name(name.to_vec()),
                    &self.resources,
                    self.limits,
                )?;
                parsed.push(Rc::new(cs));
            }
            let cmyk = parsed.pop().expect("three parsed");
            let rgb = parsed.pop().expect("three parsed");
            let gray = parsed.pop().expect("three parsed");
            self.default_spaces = Some([gray, rgb, cmyk]);
        }
        let cs = self.default_spaces.as_ref().expect("filled above")[idx].clone();
        self.note_approximation(&cs);
        Ok(cs)
    }

    /// The RGBA colour `comps` in `cs` is painted with under the current
    /// paint target.
    fn paint_color(&self, cs: &ColorSpace, comps: &[f64]) -> Result<Color, Error> {
        color_in(cs, comps, self.paint_target)
    }

    /// Repaint the current fill and stroke colours for the current
    /// paint target from their spaces and components — on entering a
    /// pass of a DeviceCMYK region, whose colours were set outside it.
    fn repaint_colors(&mut self) -> Result<(), Error> {
        let (fs, fc) = (self.gs.fill_space.clone(), self.gs.fill_comps.clone());
        let (ss, sc) = (self.gs.stroke_space.clone(), self.gs.stroke_comps.clone());
        if !fs.is_pattern() {
            self.gs.fill_color = self.paint_color(&fs, &fc)?;
        }
        if !ss.is_pattern() {
            self.gs.stroke_color = self.paint_color(&ss, &sc)?;
        }
        Ok(())
    }

    /// Something inside a DeviceCMYK region that its passes cannot
    /// paint exactly: outside a region nothing happens; inside, the
    /// region is abandoned (`cmyk_fallback`) and an error unwinds to it,
    /// where it is painted again as a whole in RGB.
    fn cmyk_unsupported(&mut self, what: &str) -> Result<(), Error> {
        if self.paint_target == PaintTarget::Rgb {
            return Ok(());
        }
        if self.cmyk_fallback.is_none() {
            self.cmyk_fallback = Some(what.to_string());
        }
        Err(Error::Unsupported {
            feature: "DeviceCMYK blending colour space",
            detail: what.to_string(),
        })
    }

    /// A pattern carries colours converted for the paint target it was
    /// selected under; painting it under another one is unsupported.
    fn check_pattern_target(&mut self, pat: &PatternPaint) -> Result<(), Error> {
        let t = match pat {
            PatternPaint::Shading(sp) => sp.target,
            PatternPaint::Tiling(tp) => tp.target,
        };
        if t != self.paint_target {
            if self.paint_target == PaintTarget::Rgb {
                // A pattern selected inside a region, painted after it.
                return Err(Error::Structure(
                    "pattern selected inside a DeviceCMYK group painted outside it".into(),
                ));
            }
            return self.cmyk_unsupported("a pattern selected outside the group");
        }
        Ok(())
    }

    /// `G`/`RG`/`K` and their lowercase forms: select the device
    /// space and set the colour in one step.
    fn select_device_color(
        &mut self,
        idx: usize,
        comps: &[f64],
        stroke: bool,
    ) -> Result<(), Error> {
        let cs = self.device_space(idx)?;
        let color = self.paint_color(&cs, comps)?;
        if stroke {
            self.gs.stroke_space = cs;
            self.gs.stroke_color = color;
            self.gs.stroke_comps = comps.to_vec();
        } else {
            self.gs.fill_space = cs;
            self.gs.fill_color = color;
            self.gs.fill_comps = comps.to_vec();
        }
        Ok(())
    }

    /// `CS`/`cs`: select a colour space by name and reset the colour
    /// to the space's initial value (§8.6.8).
    fn select_colorspace(&mut self, name: &Name, stroke: bool) -> Result<(), Error> {
        let cs = match self.named_spaces.get(name.as_slice()) {
            Some(cs) => cs.clone(),
            None => {
                let cs = Rc::new(ColorSpace::parse(
                    self.doc,
                    &Object::Name(name.clone()),
                    &self.resources,
                    self.limits,
                )?);
                if self.named_spaces.len() >= MAX_NAMED_SPACES {
                    self.named_spaces.clear();
                }
                self.named_spaces.insert(name.to_vec(), cs.clone());
                cs
            }
        };
        self.note_approximation(&cs);
        let comps = cs.initial_components();
        let color = self.paint_color(&cs, &comps)?;
        if stroke {
            self.gs.stroke_space = cs;
            self.gs.stroke_color = color;
            self.gs.stroke_comps = comps;
            self.gs.stroke_pattern = None;
        } else {
            self.gs.fill_space = cs;
            self.gs.fill_color = color;
            self.gs.fill_comps = comps;
            self.gs.fill_pattern = None;
        }
        Ok(())
    }

    /// Record that colours through `cs` are approximated (ICC profile
    /// not evaluated), once per distinct reason.
    fn note_approximation(&mut self, cs: &ColorSpace) {
        if let Some(a) = cs.approximation() {
            if !self.color_approximations.contains(&a) {
                self.color_approximations.push(a);
            }
        }
    }

    /// `SC`/`SCN`/`sc`/`scn` operands → colour in the active colour
    /// space. A trailing pattern name (the `N` forms) needs pattern
    /// support → `Error::Unsupported`.
    fn set_color(&mut self, ops: &[Object], stroke: bool) -> Result<(), Error> {
        let space = if stroke {
            self.gs.stroke_space.clone()
        } else {
            self.gs.fill_space.clone()
        };
        let (comps, name) = match ops.split_last() {
            Some((last @ Object::Name(_), rest)) => (rest, Some(last)),
            _ => (ops, None),
        };
        if let Some(Object::Name(n)) = name {
            if !space.is_pattern() {
                return Err(Error::Parse(format!(
                    "/{} — a pattern name operand needs the /Pattern colour space",
                    show_name(n)
                )));
            }
            // Components before the name colour an uncoloured tiling
            // pattern (through the `[/Pattern base]` space).
            let nums: Vec<f64> = comps
                .iter()
                .map(|o| o.as_number())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    Error::Parse("scn operands before the pattern name must be numbers".into())
                })?;
            let pat = self.load_pattern(n, &space, &nums)?;
            if stroke {
                self.gs.stroke_pattern = Some(pat);
            } else {
                self.gs.fill_pattern = Some(pat);
            }
            return Ok(());
        }
        if space.is_pattern() {
            return Err(Error::Parse(
                "scn in the /Pattern colour space needs a pattern name".into(),
            ));
        }
        let nums: Vec<f64> = comps
            .iter()
            .map(|o| o.as_number())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Error::Parse("SC/sc operands must be numbers".into()))?;
        if nums.len() != space.ncomps() {
            return Err(Error::Parse(format!(
                "colour space expects {} component(s), got {}",
                space.ncomps(),
                nums.len()
            )));
        }
        let color = self.paint_color(&space, &nums)?;
        if stroke {
            self.gs.stroke_color = color;
            self.gs.stroke_comps = nums;
        } else {
            self.gs.fill_color = color;
            self.gs.fill_comps = nums;
        }
        Ok(())
    }

    /// Apply an `/ExtGState` resource to the current graphics state
    /// (`gs` operator, §8.4.5 / Table 58).
    ///
    /// Every key in the dictionary is dispatched: parameters we model
    /// are written into [`GraphicsState`]; parameters that have no
    /// effect on our raster output (overprint flags, stroke-adjust
    /// hint, `/None` soft masks, `/Default` transfer functions, text
    /// knockout) are accepted and dropped; parameters that *would*
    /// visibly change output but are out of scope return
    /// `Error::Unsupported` rather than being silently mis-rendered.
    ///
    /// The `/Type` entry (`/ExtGState`) is metadata, not a parameter.
    fn apply_extgstate(&mut self, name: &Name) -> Result<(), Error> {
        let obj = self.resource("ExtGState", name)?.ok_or_else(|| {
            Error::Structure(format!(
                "/ExtGState /{} not in the resource dictionary",
                show_name(name)
            ))
        })?;
        let dict = obj.as_dict().ok_or_else(|| {
            Error::Structure(format!(
                "/ExtGState /{} is not a dictionary",
                show_name(name)
            ))
        })?;

        for (k, v) in dict {
            let key: &[u8] = k;
            match key {
                b"Type" => {
                    // `/Type /ExtGState` — declarative, no effect.
                }

                // ---- line parameters (already-modelled gs) ---------
                b"LW" => {
                    self.gs.line_width = num_param(v, "LW")?;
                }
                b"LC" => {
                    let c = int_param(v, "LC")?;
                    if !(0..=2).contains(&c) {
                        return Err(Error::Structure(format!("LC {c} out of range 0..=2")));
                    }
                    self.gs.line_cap = c as u8;
                }
                b"LJ" => {
                    let j = int_param(v, "LJ")?;
                    if !(0..=2).contains(&j) {
                        return Err(Error::Structure(format!("LJ {j} out of range 0..=2")));
                    }
                    self.gs.line_join = j as u8;
                }
                b"ML" => {
                    let m = num_param(v, "ML")?;
                    if m < 1.0 {
                        return Err(Error::Structure(format!("ML {m} must be >= 1")));
                    }
                    self.gs.miter_limit = m;
                }
                b"D" => {
                    // `/D [dash array] phase` — same shape as the `d`
                    // operator's operands.
                    let arr = v
                        .as_array()
                        .ok_or_else(|| Error::Structure("/D must be an array".into()))?;
                    let dash = arr
                        .first()
                        .and_then(|o| o.as_array())
                        .ok_or_else(|| Error::Structure("/D[0] must be the dash array".into()))?;
                    let phase = arr
                        .get(1)
                        .and_then(|o| o.as_number())
                        .ok_or_else(|| Error::Structure("/D[1] must be the phase".into()))?;
                    let dashes: Vec<f64> = dash
                        .iter()
                        .map(|x| x.as_number())
                        .collect::<Option<_>>()
                        .ok_or_else(|| Error::Structure("/D dash array must be numeric".into()))?;
                    if dashes.iter().all(|d| *d == 0.0) {
                        // §8.4.3.6: an all-zero dash array is a solid line.
                        self.gs.dash = None;
                    } else {
                        self.gs.dash = Some((dashes, phase));
                    }
                }
                b"RI" => {
                    // Rendering intent selects the ICC conversion
                    // intent; with no ICC support it has no visible
                    // effect on device-space output — accepted.
                    match v.as_name() {
                        Some(
                            b"AbsoluteColorimetric"
                            | b"RelativeColorimetric"
                            | b"Saturation"
                            | b"Perceptual",
                        ) => {}
                        Some(other) => {
                            // §8.6.5.8: an unrecognised intent falls
                            // back to RelativeColorimetric; no colour
                            // management here depends on it.
                            self.doc
                                .push_warning(crate::Warning::UnknownRenderingIntent {
                                    name: String::from_utf8_lossy(other).into_owned(),
                                });
                        }
                        None => {
                            return Err(Error::Structure(
                                "/RI must be a rendering-intent name".into(),
                            ))
                        }
                    }
                }

                // ---- transparency (implemented) --------------------
                // In a knockout shape pass (`knockout_shape > 0`) opacity
                // must not reduce an object's shape: `ca`/`CA`/`SMask`
                // are applied only when `AIS` makes them shape.
                b"ca" => {
                    let a = alpha_param(v, "ca")?;
                    if self.knockout_shape == 0 || self.gs.alpha_is_shape {
                        self.gs.fill_alpha = a;
                    }
                }
                b"CA" => {
                    let a = alpha_param(v, "CA")?;
                    if self.knockout_shape == 0 || self.gs.alpha_is_shape {
                        self.gs.stroke_alpha = a;
                    }
                }
                b"BM" => {
                    self.gs.blend_mode = parse_blend_mode(v)?;
                    if !is_separable_blend(self.gs.blend_mode) {
                        // §11.3.5.3 takes K from one operand in CMYK:
                        // not a per-channel operation on the passes.
                        self.cmyk_unsupported("a non-separable blend mode")?;
                    }
                }

                // ---- accepted no-ops (spec-tolerable) ---------------
                // Overprint (OP/op/OPM) only affects CMYK-separation
                // output; in device-RGB compositing it has no effect.
                // All corpus values are OP/op=false, OPM=1.
                b"OP" | b"op" | b"OPM" => {}
                // SA = automatic stroke adjustment (§10.7.5); a value
                // that is not a boolean is ignored, as before.
                b"SA" => {
                    if let Some(b) = v.as_bool() {
                        self.gs.stroke_adjust = b;
                    }
                }
                // AIS = alpha-is-shape flag (§11.6.4.4): decides whether
                // ca/CA/SMask are shape or opacity — which matters only
                // in knockout groups (see `knockout_shape`).
                b"AIS" => {
                    self.gs.alpha_is_shape = v
                        .as_bool()
                        .ok_or_else(|| Error::Structure("/AIS must be a boolean".into()))?;
                }
                // TK = text knockout; only relevant with multiple
                // glyphs in one showing op under advanced blending.
                // `true` is the default and the common corpus value.
                b"TK" => {}
                // SMask `/None` is an explicit "no soft mask" — a no-op.
                // A real mask (dict / `/Luminosity`/`/Alpha` name) is a
                // genuine soft mask → Unsupported.
                b"SMask" => {
                    let v = self.doc.deref(v)?;
                    match &v {
                        Object::Name(n) if n == b"None" => self.clear_soft_mask(),
                        Object::Null => self.clear_soft_mask(),
                        Object::Dict(_) if self.knockout_shape > 0 && !self.gs.alpha_is_shape => {
                            // Opacity in a knockout shape pass: no effect.
                        }
                        Object::Dict(sm) => {
                            let mask = self.render_soft_mask(sm)?;
                            if !self.extraction_only {
                                self.set_soft_mask(mask)?;
                            }
                        }
                        _ => {
                            return Err(Error::Structure(
                                "/SMask must be a dictionary or /None".into(),
                            ))
                        }
                    }
                }
                // Black generation and undercolour removal (§10.3.4)
                // apply only where DeviceRGB is converted to DeviceCMYK
                // for the device: an RGB rasteriser never does. Poppler,
                // MuPDF and pdf.js ignore them, a DeviceCMYK group's
                // blending included, and so does kasane-pdf (its
                // conversion there keeps them the identity).
                b"BG" | b"BG2" | b"UCR" | b"UCR2" => {}
                // Transfer functions TR/TR2 — accepted as the names
                // `/Default` (TR2: the device default) and `/Identity`
                // (Table 58: the identity function), both no
                // adjustment. A real function (dict / array of
                // functions) changes tone → refuse.
                b"TR" | b"TR2" => {
                    if !matches!(v.as_name(), Some(b"Default") | Some(b"Identity")) {
                        return Err(Error::Unsupported {
                            feature: "transfer/black-generation function",
                            detail: format!(
                                "/{} requires a tint transform not implemented",
                                show_name(key)
                            ),
                        });
                    }
                }
                // FL = flatness tolerance — the same curve-flattening
                // knob the `i` operator sets (§8.4.3.8); apply it like
                // the op does rather than dropping it.
                b"FL" => {
                    self.gs.flatness = num_param(v, "FL")?;
                }
                // HT halftone & SM smoothness are device-rendering
                // knobs with no PDF-semantics change on our rasteriser
                // → accepted.
                b"HT" | b"HTP" | b"SM" => {}
                // `/Font [ref size]` (§8.4.5, Table 58) sets the text
                // font and size like `Tf`, except that the font is an
                // object reference, not a resource name.
                b"Font" => {
                    let arr = self.doc.deref(v)?;
                    let arr = arr.as_array().ok_or_else(|| {
                        Error::Structure("ExtGState /Font must be [font size]".into())
                    })?;
                    if arr.len() != 2 {
                        return Err(Error::Structure(
                            "ExtGState /Font must be [font size]".into(),
                        ));
                    }
                    let size = self.doc.deref(&arr[1])?.as_number().ok_or_else(|| {
                        Error::Structure("ExtGState /Font size must be a number".into())
                    })?;
                    if !(size.is_finite() && size != 0.0) {
                        return Err(Error::Structure(format!(
                            "ExtGState /Font size {size} is not a finite non-zero number"
                        )));
                    }
                    let fobj = self.doc.deref(&arr[0])?;
                    let fdict = fobj.as_dict().ok_or_else(|| {
                        Error::Structure("ExtGState /Font entry is not a font dictionary".into())
                    })?;
                    let label = format!("gs:{}", show_name(name)).into_bytes();
                    let f = crate::font::load_font_dict(self.doc, fdict, &label, self.limits)?;
                    if let Some(s) = f.substitution() {
                        if !self.substitutions.contains(&s) {
                            self.substitutions.push(s);
                        }
                    }
                    self.gs.text.font = Some(f);
                    self.gs.text.font_name = label;
                    self.gs.text.font_size = size;
                }

                // Apple Quartz private keys (`/AAPL:AA` anti-aliasing,
                // `/AAPL:ST` …): second-class names of a registered
                // producer that carry viewer hints, not graphics-state
                // semantics — a conforming reader ignores them (§7.3.5,
                // Annex E).
                k if k.starts_with(b"AAPL:") => {}
                // Anything else is an unknown parameter — be strict so
                // a silent mis-render can't masquerade as support.
                other => {
                    return Err(Error::Unsupported {
                        feature: "ExtGState parameter",
                        detail: format!(
                            "/{} — unhandled ExtGState key",
                            String::from_utf8_lossy(other)
                        ),
                    })
                }
            }
        }
        Ok(())
    }

    /// Install the pending `W`/`W*` clip (§8.5.4). The clip is
    /// rasterized under the paint-time CTM into a pixmap-sized mask and
    /// intersected with the existing clip. `W` on an empty path makes
    /// the clip empty. The path is *not* consumed here — the caller
    /// (`n` or a painting op) resets it separately.
    fn install_clip(&mut self) -> Result<(), Error> {
        let rule = self.path.pending_clip.take().unwrap();
        if self.extraction_only {
            // No pixels — a pending clip is just consumed.
            return Ok(());
        }
        let ts = self.paint_ts()?;
        let Some(new_path) = self.path.builder.clone().finish() else {
            // W on an empty path empties the clip.
            return self.clip_empty();
        };
        self.clip_intersect(&new_path, rule, ts)
    }

    /// Intersect the clip with `path` — the effective clip and, while a
    /// soft mask is set, the hard clip underneath it.
    fn clip_intersect(
        &mut self,
        path: &tiny_skia::Path,
        rule: FillRule,
        ts: Transform,
    ) -> Result<(), Error> {
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        if device_extent(path, ts, w, h, false)? == Extent::Outside {
            // Nothing of the pixmap is inside the clip path.
            return self.clip_empty();
        }
        let budget = self.mask_budget();
        // Every new mask is made (and counted) before either slot
        // changes, so a refusal leaves the state as it was. `None`: no
        // new mask — an unshared one is intersected in place below, a
        // shared one the clip cut nothing from stays shared.
        let replacement = |slot: &Option<Rc<GsMask>>| -> Result<Option<Rc<GsMask>>, Error> {
            match slot {
                None => {
                    let mut mask = Mask::new(w, h)
                        .ok_or_else(|| Error::Structure("clip mask allocation failed".into()))?;
                    mask.fill_path(path, rule, true, ts);
                    Ok(Some(budget.wrap(mask)?))
                }
                Some(existing) if Rc::strong_count(existing) == 1 => Ok(None),
                Some(existing) => {
                    let mut m = existing.mask.clone();
                    m.intersect_path(path, rule, true, ts);
                    if m.data() == existing.mask.data() {
                        Ok(None)
                    } else {
                        Ok(Some(budget.wrap(m)?))
                    }
                }
            }
        };
        let with_hard = self.gs.soft_mask.is_some();
        let clip = replacement(&self.gs.clip)?;
        let hard = if with_hard {
            replacement(&self.gs.hard_clip)?
        } else {
            None
        };
        let apply = |slot: &mut Option<Rc<GsMask>>, new: Option<Rc<GsMask>>| match new {
            Some(m) => *slot = Some(m),
            None => {
                if let Some(own) = slot.as_mut().and_then(Rc::get_mut) {
                    own.mask.intersect_path(path, rule, true, ts);
                    own.bounds = Default::default();
                }
            }
        };
        apply(&mut self.gs.clip, clip);
        if with_hard {
            apply(&mut self.gs.hard_clip, hard);
        }
        Ok(())
    }

    /// Clip everything away (`W n` on an empty path, a degenerate BBox).
    fn clip_empty(&mut self) -> Result<(), Error> {
        let budget = self.mask_budget();
        let empty = Mask::new(self.pixmap.width(), self.pixmap.height())
            .ok_or_else(|| Error::Structure("clip mask allocation failed".into()))?;
        let empty = budget.wrap(empty)?;
        // Nothing paints through either: they can share the one mask.
        if self.gs.soft_mask.is_some() {
            self.gs.hard_clip = Some(empty.clone());
        }
        self.gs.clip = Some(empty);
        Ok(())
    }

    /// Install `mask` as the soft mask: the effective clip becomes the
    /// hard clip multiplied by it.
    fn set_soft_mask(&mut self, mask: Mask) -> Result<(), Error> {
        // Every mask is made (and counted) before the state changes, so
        // a refusal leaves it as it was. The hard clip is the clip
        // without the soft mask in force now, if any.
        let budget = self.mask_budget();
        let current = if self.gs.soft_mask.is_some() {
            self.gs.hard_clip.clone()
        } else {
            self.gs.clip.clone()
        };
        let hard = match current {
            Some(c) => c,
            None => {
                let mut m = Mask::new(self.pixmap.width(), self.pixmap.height())
                    .ok_or_else(|| Error::Structure("soft mask allocation failed".into()))?;
                m.data_mut().fill(255);
                budget.wrap(m)?
            }
        };
        let mut eff = hard.mask.clone();
        for (e, m) in eff.data_mut().iter_mut().zip(mask.data()) {
            *e = mul255(*e, *m);
        }
        let eff = budget.wrap(eff)?;
        let mask = budget.wrap(mask)?;
        self.gs.hard_clip = Some(hard);
        self.gs.clip = Some(eff);
        self.gs.soft_mask = Some(mask);
        Ok(())
    }

    /// The budget the graphics state's masks are counted in.
    fn mask_budget(&self) -> MaskBudget {
        MaskBudget {
            live: self.mask_bytes.clone(),
            max: self.limits.max_render_buffer_bytes,
        }
    }

    /// `/SMask /None`: back to the hard clip.
    fn clear_soft_mask(&mut self) {
        if self.gs.soft_mask.take().is_some() {
            self.gs.clip = self.gs.hard_clip.take();
        }
    }

    // ----------------------------------------------------------------
    // XObject invocation (§8.8 / §8.9 / §8.10)
    // ----------------------------------------------------------------

    /// `Do name`: resolve `name` in the current `/XObject` resource
    /// dictionary and paint the XObject it refers to. Names that do
    /// not resolve to a stream are `Error::Structure`; a stream with an
    /// unsupported `/Subtype` is `Error::Unsupported`.
    fn do_xobject(&mut self, name: &[u8]) -> Result<(), Error> {
        if self.xobject_invocations >= self.limits.max_xobject_invocations {
            return Err(Error::LimitExceeded {
                limit: "max_xobject_invocations",
                max: self.limits.max_xobject_invocations,
            });
        }
        self.xobject_invocations += 1;

        // Fetch the (still-indirect) XObject entry so the form's own
        // reference can be tracked for cycle detection — resolve it
        // only after recording which object the name points at.
        let entry = self.resource_entry("XObject", name)?.ok_or_else(|| {
            Error::Structure(format!(
                "/XObject /{} is not defined in the current resources",
                String::from_utf8_lossy(name)
            ))
        })?;
        let entry_ref = entry.as_ref();
        let obj = deref_cached(self.doc, &mut self.xobjects, &entry)?;
        let (dict, raw) = obj.as_stream().ok_or_else(|| {
            Error::Structure(format!(
                "/XObject /{} is not a stream",
                String::from_utf8_lossy(name)
            ))
        })?;
        // Hidden by an enclosing /OC span, or by the XObject's own /OC
        // membership (§8.11.3.3): not painted, text not extracted —
        // unless extraction was asked to include hidden content.
        if self.hidden > 0 {
            return Ok(());
        }
        if let Some(oc) = dict.get(b"OC".as_slice()) {
            if !self.oc.visible(self.doc, oc)? && !self.oc_include_hidden {
                return Ok(());
            }
        }
        match dict.get(b"Subtype".as_slice()).and_then(|o| o.as_name()) {
            Some(b"Form") => self.do_form(dict, raw, name, entry_ref),
            // Images carry no text — in extraction mode the dict is
            // still validated/refused above but nothing is decoded.
            Some(b"Image") => {
                if self.extraction_only {
                    Ok(())
                } else {
                    self.do_image(dict, raw, name)
                }
            }
            Some(other) => Err(Error::Unsupported {
                feature: "XObject subtype",
                detail: format!(
                    "/{} — only /Form and /Image XObjects are supported",
                    String::from_utf8_lossy(other)
                ),
            }),
            None => Err(Error::Structure(format!(
                "/XObject /{} has no /Subtype",
                String::from_utf8_lossy(name)
            ))),
        }
    }

    /// Paint a Form XObject (§8.10): save gs, concat `/Matrix`, clip
    /// to `/BBox`, run the form's operations under its own
    /// `/Resources`, restore gs. A form that (transitively) invokes
    /// itself is `Error::CycleDetected`; nesting is bounded by
    /// `max_xobject_depth`.
    fn do_form(
        &mut self,
        dict: &Dict,
        raw: &[u8],
        _name: &[u8],
        entry_ref: Option<IndirectRef>,
    ) -> Result<(), Error> {
        if self.xobject_depth >= self.limits.max_xobject_depth {
            return Err(Error::LimitExceeded {
                limit: "max_xobject_depth",
                max: self.limits.max_xobject_depth as u64,
            });
        }

        // Required geometry: BBox in form space. Absent (or null) only
        // in recovery mode: drawn unclipped (R2).
        let bbox = match dict.get(b"BBox".as_slice()) {
            None | Some(Object::Null) if self.doc.recovery_mode() => {
                self.doc.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::UnclippedFormWithoutBBox,
                    detail: match entry_ref {
                        Some(r) => format!("form {} {} R", r.number, r.generation),
                        None => "inline form".into(),
                    },
                });
                None
            }
            None => return Err(Error::Structure("form XObject has no /BBox".into())),
            Some(o) => {
                let b = crate::page::Rect::from_object(o)
                    .ok_or_else(|| Error::Structure("/BBox is not a 4-number rectangle".into()))?;
                if !rect_is_finite(&b) {
                    return Err(Error::Structure("/BBox has non-finite values".into()));
                }
                Some(b)
            }
        };

        // Optional matrix: default identity.
        let form_matrix = match dict.get(b"Matrix".as_slice()) {
            None | Some(Object::Null) => Matrix::IDENTITY,
            Some(o) => matrix_from_array(o)
                .ok_or_else(|| Error::Structure("/Matrix is not a 6-number array".into()))?,
        };
        if !form_matrix.is_finite() {
            return Err(Error::Structure("/Matrix has non-finite values".into()));
        }

        // Group XObjects (§8.10.3, §11.4.7, §11.6.6): a transparency
        // group is composited as a whole.
        //  * isolated → an offscreen layer that starts transparent (the
        //    backdrop the spec prescribes), composited once with the
        //    group's `ca`, `BM` and soft mask;
        //  * non-isolated, opaque (CA = ca = 1), Normal, no soft mask
        //    → painted inline on the page (identical result);
        //  * non-isolated otherwise → painted over a copy of the page
        //    (so blend modes inside see the real backdrop), the
        //    backdrop's contribution removed afterwards per §11.4.7,
        //    then composited once like an isolated group;
        //  * knockout groups need per-object backdrop replacement →
        //    refused.
        let mut group = GroupMode::None;
        // The group's /CS (§11.4.7, Table 147), parsed below under the
        // form's own resources (Default spaces remap device names).
        let mut group_cs: Option<Object> = None;
        if let Some(g) = dict.get(b"Group".as_slice()) {
            let g = self.doc.deref(g)?;
            let gd = g
                .as_dict()
                .ok_or_else(|| Error::Structure("/Group is not a dictionary".into()))?;
            let s = gd.get(b"S".as_slice()).and_then(|o| o.as_name());
            if s != Some(b"Transparency") {
                return Err(Error::Unsupported {
                    feature: "group XObject (/Group in a form dictionary)",
                    detail: format!(
                        "/Group /S /{} is not a transparency group",
                        String::from_utf8_lossy(s.unwrap_or(b"?"))
                    ),
                });
            }
            // Extraction reads no group attribute it did not read before:
            // only rendering resolves an indirect /K or /I.
            let extraction_only = self.extraction_only;
            let flag = |key: &[u8]| -> Result<bool, Error> {
                Ok(match gd.get(key) {
                    Some(o) if extraction_only => o.as_bool() == Some(true),
                    Some(o) => self.doc.deref(o)?.as_bool() == Some(true),
                    None => false,
                })
            };
            let knockout = flag(b"K")?;
            let isolated = flag(b"I")?;
            // Table 147: /CS is for isolated groups; a non-isolated
            // group's is not read (its parent's space is its own).
            group_cs = match gd.get(b"CS".as_slice()) {
                None | Some(Object::Null) => None,
                Some(_) if !isolated => None,
                Some(o) => Some(o.clone()),
            };
            let opaque_normal = self.gs.fill_alpha >= 1.0
                && self.gs.stroke_alpha >= 1.0
                && self.gs.blend_mode == tiny_skia::BlendMode::SourceOver
                && self.gs.soft_mask.is_none();
            // An isolated group composites against a transparent
            // backdrop, which an offscreen layer *is* — exact whatever
            // its contents blend with. A non-isolated group sees the
            // page: exact inline when opaque-Normal; through a layer
            // otherwise, provided its contents blend Normal.
            group = if knockout {
                // Each object replaces, within its shape, what earlier
                // objects of the group painted: always offscreen.
                GroupMode::Layer {
                    isolated,
                    knockout: true,
                }
            } else if isolated {
                GroupMode::Layer {
                    isolated: true,
                    knockout: false,
                }
            } else if opaque_normal {
                GroupMode::Inline
            } else {
                GroupMode::Layer {
                    isolated: false,
                    knockout: false,
                }
            };
        }
        // /OC was evaluated by `do_xobject`. A /Ref (reference
        // XObject) imports an external page — refuse rather than guess.
        if dict.contains_key(b"Ref".as_slice()) {
            return Err(Error::Unsupported {
                feature: "reference XObject (/Ref in a form dictionary)",
                detail: "importing external pages is not implemented".into(),
            });
        }

        // Self-reference guard: a form that invokes itself (directly
        // or transitively) is rejected. Track by the indirect ref the
        // resource name resolves to — same form used at different
        // spots is fine, recursion is not.
        // The save below must fit before anything is pushed or swapped,
        // so a refusal leaves no state behind.
        if self.gs_stack.len() >= self.limits.max_gsave_depth {
            return Err(Error::LimitExceeded {
                limit: "max_gsave_depth",
                max: self.limits.max_gsave_depth as u64,
            });
        }
        if let Some(r) = entry_ref {
            if self.xobject_stack.contains(&r) {
                return Err(Error::CycleDetected {
                    context: "form XObject recursion",
                });
            }
            self.xobject_stack.push(r);
        }
        let pop_ref = entry_ref.is_some();

        // The form's own resource dictionary; §7.8.3 says a form
        // *without* /Resources inherits the caller's (obsolete but
        // encountered). A present /Resources replaces it entirely —
        // never merge per-key.
        let form_resources = match dict.get(b"Resources".as_slice()) {
            None | Some(Object::Null) => self.resources.clone(),
            Some(r) => r.clone(),
        };
        let saved_resources = self.swap_resources(form_resources);

        // §8.10.1 Do(): (a) save gs, (b) concat Matrix into CTM,
        // (c) clip to BBox, (d) run form ops, (e) restore gs.
        self.gs_stack.push(self.gs.clone());
        // CTM' = Matrix × CTM: form-space points go through /Matrix
        // *first*, then the existing CTM. `concat` applies `self` before
        // its argument, so `form_matrix` is the receiver here.
        self.gs.ctm = form_matrix.concat(self.gs.ctm);
        // §8.7.3.1: patterns used inside the form map to the form's
        // coordinate space, not the page's.
        let saved_pattern_base = std::mem::replace(&mut self.pattern_base, self.gs.ctm);

        // Clip to BBox in *form space* — build the BBox path in user
        // space and intersect via the same mechanism as W.
        // Clip to BBox — skipped in extraction mode (no raster clip).
        let clip_result = match &bbox {
            Some(bbox) if !self.extraction_only => self.intersect_clip_rect(bbox),
            _ => Ok(()),
        };

        // Decode and run the form's content stream.
        let run_result = (|| {
            clip_result?;
            let decoded = self.doc.decode_stream(dict, raw)?;
            let ops = {
                let mut warnings = Vec::new();
                let ops = crate::content::parse_content_stream(
                    self.doc,
                    &[decoded],
                    self.limits,
                    self.doc.recovery_mode(),
                    &mut warnings,
                )?;
                for w in warnings {
                    self.doc.push_warning(w);
                }
                ops
            };
            // The blending space is rendering's alone: extraction does
            // not parse it (nor pay for it).
            let space = match &group_cs {
                Some(o) if group != GroupMode::None && !self.extraction_only => {
                    self.blend_space(o)?
                }
                _ => BlendSpace::Inherited,
            };
            let cmyk = self.enter_group_space(group, space)?;
            self.xobject_depth += 1;
            let r = match group {
                GroupMode::None | GroupMode::Inline => self.run(&ops),
                GroupMode::Layer { isolated, knockout } if cmyk => {
                    debug_assert!(isolated && !knockout);
                    self.run_cmyk_group(&ops)
                }
                GroupMode::Layer { isolated, knockout } => {
                    self.run_in_layer(&ops, isolated, knockout)
                }
            };
            self.xobject_depth -= 1;
            r
        })();

        self.swap_resources(saved_resources);
        self.pattern_base = saved_pattern_base;
        if pop_ref {
            self.xobject_stack.pop();
        }
        self.gs = self.gs_stack.pop().expect("pushed above");
        run_result
    }

    /// A group's `/CS` as a blending space: DeviceCMYK (also through
    /// `/DefaultCMYK`, or an ICCBased N = 4 space rendered through its
    /// alternate, as every colour in it is) or another space.
    /// A /CS that cannot be read is another space: the group blends in
    /// RGB, as when /CS was not read at all.
    fn blend_space(&mut self, cs: &Object) -> Result<BlendSpace, Error> {
        let cs = match ColorSpace::parse(self.doc, cs, &self.resources, self.limits) {
            Ok(cs) => cs,
            // A work limit (decoded bytes, references) is not an
            // unreadable /CS: it ends the render, as anywhere else.
            Err(e @ Error::LimitExceeded { .. }) => return Err(e),
            Err(_) => return Ok(BlendSpace::Other),
        };
        Ok(if is_cmyk_blend_space(&cs) {
            // An ICCBased space blended through its alternate.
            self.note_approximation(&cs);
            BlendSpace::Cmyk
        } else {
            BlendSpace::Other
        })
    }

    /// What a group with blending space `space` does to the paint
    /// target; `true` when it is a DeviceCMYK region of its own, to be
    /// painted by `run_cmyk_group`. Outside a region only an isolated,
    /// non-knockout group's /CS is honoured (Table 147: /CS is for
    /// isolated groups; a knockout DeviceCMYK group is blended in RGB
    /// and reported). Inside one, a group in another space cannot be
    /// painted in the passes.
    fn enter_group_space(&mut self, group: GroupMode, space: BlendSpace) -> Result<bool, Error> {
        let (isolated, knockout) = match group {
            GroupMode::None => return Ok(false),
            GroupMode::Inline => (false, false),
            GroupMode::Layer { isolated, knockout } => (isolated, knockout),
        };
        if self.extraction_only {
            return Ok(false);
        }
        if self.paint_target == PaintTarget::Rgb {
            if space != BlendSpace::Cmyk {
                return Ok(false);
            }
            if knockout && isolated {
                self.note_cmyk_approximation("a knockout group");
                return Ok(false);
            }
            if isolated && self.cmyk_suppressed > 0 {
                // Inside a region painted in RGB after its passes were
                // abandoned: one attempt per region.
                self.note_cmyk_approximation("inside a group blended in RGB");
                return Ok(false);
            }
            return Ok(isolated);
        }
        if knockout {
            self.cmyk_unsupported("a knockout group")?;
        }
        if isolated && space == BlendSpace::Other {
            self.cmyk_unsupported("an isolated group in another colour space")?;
        }
        Ok(false)
    }

    /// Report that a DeviceCMYK blending space was blended in RGB.
    fn note_cmyk_approximation(&mut self, why: &str) {
        let a = format!("DeviceCMYK blending colour space: blended in RGB ({why})");
        if !self.color_approximations.contains(&a) {
            self.color_approximations.push(a);
        }
    }

    /// An isolated transparency group whose blending space is
    /// DeviceCMYK, entered from RGB (§11.3.4, §11.4.7): painted twice
    /// onto transparent layers, the colours as the complements of their
    /// CMYK components (`PaintTarget`), combined by `combine_cmyk` and
    /// composited once like any isolated group. Whatever the passes
    /// cannot paint (`cmyk_unsupported`) makes the whole group be
    /// painted again in RGB, as before, and reported.
    fn run_cmyk_group(&mut self, ops: &[Operation]) -> Result<(), Error> {
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        let bytes = w as u64 * h as u64 * 4;
        // The page pixmap, the two pass layers (pass 1's alive while
        // pass 2 paints) within the budget; otherwise RGB, reported.
        if self.cmyk_regions >= MAX_CMYK_REGIONS
            || self
                .layer_bytes
                .saturating_add(bytes)
                .saturating_add(bytes * 2)
                > self.limits.max_render_buffer_bytes
        {
            let why = if self.cmyk_regions >= MAX_CMYK_REGIONS {
                "nested too deep"
            } else {
                "buffers over max_render_buffer_bytes"
            };
            self.note_cmyk_approximation(why);
            return self.run_in_layer(ops, true, false);
        }
        let alpha = self.gs.fill_alpha;
        let bm = self.gs.blend_mode;
        let mask = self.gs.soft_mask.clone();
        let saved = (self.gs.clone(), self.gs_stack.len());
        match self.cmyk_passes(ops, w, h, bytes)? {
            Some(layer) => {
                self.gs = saved.0;
                self.gs_stack.truncate(saved.1);
                self.composite_layer(&layer, alpha, bm, mask.as_deref().map(|m| &m.mask));
                Ok(())
            }
            None => {
                self.gs = saved.0;
                self.gs_stack.truncate(saved.1);
                self.cmyk_suppressed += 1;
                let r = self.run_in_layer(ops, true, false);
                self.cmyk_suppressed -= 1;
                r
            }
        }
    }

    /// What a painting has added so far that a repeat of it would add
    /// again — its reports, the document's warnings and the caches it
    /// filled — to repeat it from the same point (`reset_work`).
    fn work_mark(&self) -> RendererMark {
        RendererMark {
            substitutions: self.substitutions.len(),
            color_approximations: self.color_approximations.len(),
            image_approximations: self.image_approximations.borrow().len(),
            xobjects: self.xobjects.clone(),
            doc: self.doc.work_mark(),
        }
    }

    fn interp_mark(&self) -> InterpMark {
        InterpMark {
            path: self.path.clone(),
            in_text: self.in_text,
            text_clip: self.text_clip.clone(),
            text_tm: self.text_tm,
            text_tlm: self.text_tlm,
            resources: self.resources.clone(),
            xobject_depth: self.xobject_depth,
            xobject_stack: self.xobject_stack.len(),
            pattern_base: self.pattern_base,
            pattern_depth: self.pattern_depth,
            type3_depth: self.type3_depth,
            pattern_stack: self.pattern_stack.len(),
            uncolored_depth: self.uncolored_depth,
            knockout_shape: self.knockout_shape,
            texel_scale: self.texel_scale,
            device_to_target: self.device_to_target,
            user_to_pix: self.user_to_pix,
            user_to_pix_exact: self.user_to_pix_exact,
            oc_include_hidden: self.oc_include_hidden,
            mc_stack: self.mc_stack.clone(),
            hidden: self.hidden,
            layer_bytes: self.layer_bytes,
        }
    }

    fn reset_interp(&mut self, m: &InterpMark) {
        self.path = m.path.clone();
        self.in_text = m.in_text;
        self.text_clip = m.text_clip.clone();
        self.text_tm = m.text_tm;
        self.text_tlm = m.text_tlm;
        self.swap_resources(m.resources.clone());
        self.xobject_depth = m.xobject_depth;
        self.xobject_stack.truncate(m.xobject_stack);
        self.pattern_base = m.pattern_base;
        self.pattern_depth = m.pattern_depth;
        self.type3_depth = m.type3_depth;
        self.pattern_stack.truncate(m.pattern_stack);
        self.uncolored_depth = m.uncolored_depth;
        self.knockout_shape = m.knockout_shape;
        self.texel_scale = m.texel_scale;
        self.device_to_target = m.device_to_target;
        self.user_to_pix = m.user_to_pix;
        self.user_to_pix_exact = m.user_to_pix_exact;
        self.oc_include_hidden = m.oc_include_hidden;
        self.mc_stack = m.mc_stack.clone();
        self.hidden = m.hidden;
        self.layer_bytes = m.layer_bytes;
    }

    fn reset_work(&mut self, m: &RendererMark) {
        self.substitutions.truncate(m.substitutions);
        self.color_approximations.truncate(m.color_approximations);
        self.image_approximations
            .borrow_mut()
            .truncate(m.image_approximations);
        self.xobjects = m.xobjects.clone();
        self.doc.reset_work(&m.doc);
    }

    /// Run `ops` once per pass onto transparent `w × h` layers and
    /// combine them; `None` when the passes were abandoned (reported).
    /// Both passes start from the same state and buffer headroom (both
    /// layers counted in each), so they take the same decisions — no
    /// decision depends on the work budgets, which count both passes and
    /// any abandoned attempt and only ever fail a render. The buffer
    /// budget, which counts live memory, abandons the passes when it is
    /// reached (RGB needs one layer fewer); any other limit fails the
    /// render, as the work it bounds was done.
    fn cmyk_passes(
        &mut self,
        ops: &[Operation],
        w: u32,
        h: u32,
        bytes: u64,
    ) -> Result<Option<Pixmap>, Error> {
        let saved = (self.gs.clone(), self.gs_stack.len());
        let interp = self.interp_mark();
        let start = self.work_mark();
        let refusals = self.doc.budget_refusals();
        let mut after_first = None;
        let outer = self.cmyk_fallback.take();
        self.cmyk_regions += 1;
        let mut layers = Vec::with_capacity(2);
        let mut failure = None;
        let mut error = None;
        for target in [PaintTarget::CmykCmy, PaintTarget::CmykK] {
            let Some(mut layer) = Pixmap::new(w, h) else {
                error = Some(Error::Structure(
                    "cannot allocate transparency-group layer".into(),
                ));
                break;
            };
            self.gs = saved.0.clone();
            self.gs_stack.truncate(saved.1);
            self.reset_interp(&interp);
            self.reset_work(&start);
            // Inside the group: alpha constants 1, Normal, no soft
            // mask (§11.6.6), as `run_in_layer` sets them.
            self.clear_soft_mask();
            self.gs.fill_alpha = 1.0;
            self.gs.stroke_alpha = 1.0;
            self.gs.blend_mode = tiny_skia::BlendMode::SourceOver;
            let prev = std::mem::replace(&mut self.paint_target, target);
            let r = self.repaint_colors().and_then(|()| {
                std::mem::swap(&mut *self.pixmap, &mut layer);
                self.layer_bytes += bytes * 2;
                let r = self.run(ops);
                self.layer_bytes -= bytes * 2;
                std::mem::swap(&mut *self.pixmap, &mut layer);
                r
            });
            self.paint_target = prev;
            if let Some(why) = self.cmyk_fallback.take() {
                failure = Some(why);
                break;
            }
            match r {
                Ok(()) => {}
                Err(Error::LimitExceeded {
                    limit: "max_render_buffer_bytes",
                    ..
                }) => {
                    failure = Some("buffers over max_render_buffer_bytes".to_string());
                    break;
                }
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
            if after_first.is_none() {
                after_first = Some(self.work_mark());
            }
            layers.push(layer);
        }
        self.cmyk_regions -= 1;
        self.cmyk_fallback = outer;
        self.gs = saved.0;
        self.gs_stack.truncate(saved.1);
        self.reset_interp(&interp);
        if error.is_none() && self.doc.budget_refusals() != refusals {
            // A document budget refused a read in the passes and a reader
            // went on with a default: the passes may not have painted the
            // same thing. The limit was reached: the render fails.
            error = self.doc.last_refusal();
        }
        if let Some(e) = error {
            // Not a reason to paint in RGB: the render fails, from the
            // state the passes started from.
            self.reset_work(&start);
            return Err(e);
        }
        if failure.is_none() {
            let k = layers.pop().expect("two passes");
            let mut cmy = layers.pop().expect("two passes");
            if combine_cmyk(&mut cmy, &k) {
                self.reset_work(after_first.as_ref().expect("first pass done"));
                return Ok(Some(cmy));
            }
            failure = Some("its passes disagree on coverage".to_string());
        }
        self.reset_work(&start);
        if let Some(why) = failure {
            self.note_cmyk_approximation(&why);
        }
        Ok(None)
    }

    /// Paint a transparency group's `ops` offscreen and composite the
    /// result once with the group's constant alpha (`ca`), blend mode
    /// and soft mask. Inside the group the alpha constants are 1, the
    /// blend mode Normal and the soft mask None (§11.6.6); the
    /// caller's `gs` pop restores them afterwards.
    ///
    /// An isolated group is painted onto a transparent layer. A
    /// non-isolated group is painted onto a *copy of the current page*
    /// so blend modes inside see the real backdrop, and onto a
    /// transparent layer to obtain the group's own alpha αgn; the
    /// backdrop's contribution is then removed per §11.4.7,
    /// C = Cn + (Cn − C0)·(α0/αgn − α0), leaving the group's colour and
    /// αgn to composite exactly like an isolated group.
    fn run_in_layer(
        &mut self,
        ops: &[Operation],
        isolated: bool,
        knockout: bool,
    ) -> Result<(), Error> {
        if self.extraction_only {
            return self.run(ops);
        }
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        let bytes = w as u64 * h as u64 * 4;
        // Knockout: the accumulated group, a shape layer and an object
        // layer (plus the non-isolated second pass).
        let layers = match (knockout, isolated) {
            (false, true) => 1,
            (false, false) => 2,
            (true, true) => 3,
            (true, false) => 4,
        };
        // The page pixmap plus every live layer must fit the budget.
        if self
            .layer_bytes
            .saturating_add(bytes)
            .saturating_add(bytes * layers)
            > self.limits.max_render_buffer_bytes
        {
            return Err(Error::LimitExceeded {
                limit: "max_render_buffer_bytes",
                max: self.limits.max_render_buffer_bytes,
            });
        }
        let alpha = self.gs.fill_alpha;
        let bm = self.gs.blend_mode;
        let mask = self.gs.soft_mask.clone();
        self.clear_soft_mask();
        self.gs.fill_alpha = 1.0;
        self.gs.stroke_alpha = 1.0;
        self.gs.blend_mode = tiny_skia::BlendMode::SourceOver;

        if knockout {
            return self.run_knockout(ops, isolated, alpha, bm, mask, bytes);
        }

        // Pass 1: onto transparency → the group's own colour (isolated
        // semantics) and alpha αgn.
        let mut layer = Pixmap::new(w, h)
            .ok_or_else(|| Error::Structure("cannot allocate transparency-group layer".into()))?;
        let saved = (self.gs.clone(), self.gs_stack.len());
        std::mem::swap(&mut *self.pixmap, &mut layer);
        self.layer_bytes += bytes;
        let r = self.run(ops);
        self.layer_bytes -= bytes;
        std::mem::swap(&mut *self.pixmap, &mut layer);
        r?;

        if !isolated {
            // Pass 2: onto a copy of the backdrop, then remove the
            // backdrop's contribution.
            self.gs = saved.0;
            self.gs_stack.truncate(saved.1);
            let mut over = self.pixmap.clone();
            std::mem::swap(&mut *self.pixmap, &mut over);
            self.layer_bytes += bytes;
            let r = self.run(ops);
            self.layer_bytes -= bytes;
            std::mem::swap(&mut *self.pixmap, &mut over);
            r?;
            remove_backdrop(&mut layer, &over, self.pixmap.data());
        }
        self.composite_layer(&layer, alpha, bm, mask.as_deref().map(|m| &m.mask));
        Ok(())
    }

    /// A knockout group (§11.4.8): every object is composited against
    /// the group's *initial* backdrop rather than against what earlier
    /// objects of the group painted, and replaces them within its
    /// shape: `G_j = (1 − f_j)·G_{j−1} + f_j·R_j`, where `R_j` is the
    /// object painted over the initial backdrop with its own alpha,
    /// blend mode and soft mask, and `f_j` its shape (coverage with
    /// opacity 1). An object is one painting operator — a path paint,
    /// a text-showing operator, an image, a shading, a form XObject
    /// (a nested group is a single object). Isolated groups start from
    /// transparency; non-isolated groups start from the page and have
    /// the backdrop's contribution removed afterwards exactly as in
    /// `run_in_layer` (§11.4.7). Graphics-state changes inside an
    /// object's own form that alter its opacity are applied in both
    /// passes, so such a nested object's shape is taken with those
    /// changes — the one place this implementation is not exact.
    #[allow(clippy::too_many_arguments)]
    fn run_knockout(
        &mut self,
        ops: &[Operation],
        isolated: bool,
        alpha: f64,
        bm: tiny_skia::BlendMode,
        mask: Option<Rc<GsMask>>,
        bytes: u64,
    ) -> Result<(), Error> {
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        let saved = (self.gs.clone(), self.gs_stack.len());
        // Pass 1: against transparency — the group's own colour and
        // alpha (exact for an isolated group).
        let mut layer = Pixmap::new(w, h)
            .ok_or_else(|| Error::Structure("cannot allocate transparency-group layer".into()))?;
        self.knockout_pass(ops, &mut layer, None, bytes)?;
        if !isolated {
            // Pass 2: against a copy of the page, then remove the
            // backdrop's contribution (§11.4.7).
            self.gs = saved.0;
            self.gs_stack.truncate(saved.1);
            let backdrop = self.pixmap.clone();
            let mut over = backdrop.clone();
            self.knockout_pass(ops, &mut over, Some(&backdrop), bytes)?;
            remove_backdrop(&mut layer, &over, backdrop.data());
        }
        self.composite_layer(&layer, alpha, bm, mask.as_deref().map(|m| &m.mask));
        Ok(())
    }

    /// One knockout pass: `acc` starts as the initial backdrop
    /// (`initial`, or transparent) and receives each object through the
    /// knockout formula. Non-painting operators run once, directly;
    /// each painting operator runs twice — once with opacity 1 onto a
    /// transparent layer for its shape, once with its real state onto a
    /// copy of the initial backdrop — from the same saved state.
    fn knockout_pass(
        &mut self,
        ops: &[Operation],
        acc: &mut Pixmap,
        initial: Option<&Pixmap>,
        bytes: u64,
    ) -> Result<(), Error> {
        let (w, h) = (acc.width(), acc.height());
        if let Some(i) = initial {
            acc.data_mut().copy_from_slice(i.data());
        }
        let mut shape = Pixmap::new(w, h)
            .ok_or_else(|| Error::Structure("cannot allocate knockout shape layer".into()))?;
        let mut object = Pixmap::new(w, h)
            .ok_or_else(|| Error::Structure("cannot allocate knockout object layer".into()))?;
        let mut objects: u64 = 0;
        for op in ops {
            if !is_knockout_object(op) {
                self.execute(op)?;
                continue;
            }
            objects += 1;
            if objects > self.limits.max_knockout_objects {
                return Err(Error::LimitExceeded {
                    limit: "max_knockout_objects",
                    max: self.limits.max_knockout_objects,
                });
            }
            let snap_gs = self.gs.clone();
            let snap_path = self.path.clone();
            let (snap_tm, snap_tlm) = (self.text_tm, self.text_tlm);

            // Shape: the object without its opacity (constant alpha,
            // soft mask — unless AIS makes them shape), Normal blend.
            // `knockout_shape` keeps opacity out of nested forms too.
            shape.fill(tiny_skia::Color::TRANSPARENT);
            if !self.gs.alpha_is_shape {
                self.clear_soft_mask();
                self.gs.fill_alpha = 1.0;
                self.gs.stroke_alpha = 1.0;
            }
            self.gs.blend_mode = tiny_skia::BlendMode::SourceOver;
            std::mem::swap(&mut *self.pixmap, &mut shape);
            self.layer_bytes += bytes;
            self.knockout_shape += 1;
            let r = self.execute(op);
            self.knockout_shape -= 1;
            self.layer_bytes -= bytes;
            std::mem::swap(&mut *self.pixmap, &mut shape);
            r?;

            // The object itself, over the initial backdrop, from the
            // same state.
            self.gs = snap_gs;
            self.path = snap_path;
            self.text_tm = snap_tm;
            self.text_tlm = snap_tlm;
            match initial {
                Some(i) => object.data_mut().copy_from_slice(i.data()),
                None => object.fill(tiny_skia::Color::TRANSPARENT),
            }
            std::mem::swap(&mut *self.pixmap, &mut object);
            self.layer_bytes += bytes;
            let r = self.execute(op);
            self.layer_bytes -= bytes;
            std::mem::swap(&mut *self.pixmap, &mut object);
            r?;

            // G = (1 − f)·G + f·R, premultiplied channels.
            for ((g, o), f) in acc
                .data_mut()
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(object.data().as_chunks::<4>().0)
                .zip(shape.data().as_chunks::<4>().0)
            {
                let f = f[3] as f64 / 255.0;
                if f <= 0.0 {
                    continue;
                }
                for ch in 0..4 {
                    let v = g[ch] as f64 * (1.0 - f) + o[ch] as f64 * f;
                    g[ch] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Ok(())
    }

    /// Draw the page's annotation appearance streams (§12.5.5).
    ///
    /// For each entry of `/Annots`, in array order (the painting
    /// order): skip annotations flagged *Hidden* or *NoView*, skip
    /// `/Popup` (a viewer-side pop-up window, never part of the page
    /// image); a `/Link` without `/AP` draws its border (`/C`, `/BS` or
    /// `/Border`), as viewers do. Every other annotation draws its
    /// `/AP` normal appearance `/N` — a stream, or a sub-dictionary of
    /// states selected by `/AS`. Without `/AP`, form widgets and the
    /// markup subtypes get a synthesised appearance, `/Redact` marks and
    /// `/Text` notes draw nothing (`crate::annot_appearance`), and any
    /// other subtype is refused with `Unsupported`, never silently
    /// dropped.
    ///
    /// Placement: the form's `/BBox` transformed by its `/Matrix` is
    /// fitted to `/Rect` (scale + translate — Algorithm 8.1), then the
    /// stream is painted exactly like a Form XObject (`do_form`: gs
    /// saved, `/Matrix` applied, clipped to `/BBox`, own `/Resources`,
    /// gs restored) under a *fresh* graphics state — annotation
    /// appearances never inherit the page content's state.
    ///
    /// Flags (§12.5.3, Table 167): NoRotate on a page with `/Rotate`
    /// turns the placed appearance back by the page rotation about the
    /// upper-left corner of `/Rect`, so it is drawn upright with that
    /// corner where the rotated page puts it. NoZoom concerns the
    /// viewer's magnification; a render is the page at magnification 1
    /// at the requested resolution, so it changes nothing here.
    pub(crate) fn draw_annotations(
        &mut self,
        page: &Page,
        page_resources: &Object,
    ) -> Result<(), Error> {
        let Some(annots) = page_dict_entry(self.doc, page, b"Annots")? else {
            return Ok(());
        };
        let form = crate::acroform::FormDefaults::from_catalog(self.doc)?;
        let entries = match annots {
            Object::Array(a) => a,
            Object::Null => return Ok(()),
            _ => return Err(Error::Structure("/Annots is not an array".into())),
        };
        // Whether a recovery rule was applied while an annotation was
        // read: the count before it, checked when the next one starts
        // (every `continue` below ends an annotation) and after the last.
        let mut pending: Option<(usize, u64)> = None;
        // Indirect annotations, /AP and /N read once for the page, and the
        // live states of each state dictionary listed once — keyed by the
        // nearest indirect object holding it (its /N, else its /AP, else
        // the annotation), the role kept in the key as one object may
        // play several: shared objects cost what one use costs.
        let mut objs = ObjectCache::default();
        for (index, entry) in entries.iter().enumerate() {
            if let Some((i, before)) = pending.take() {
                if self.doc.recoveries_recorded() > before {
                    self.annot_recovered.push(i);
                }
            }
            pending = Some((index, self.doc.recoveries_recorded()));
            let entry_ref = entry.as_ref();
            let annot = deref_cached(self.doc, &mut objs, entry)?;
            let annot_end = annot.end();
            if matches!(*annot, Object::Null) {
                // §7.3.9: null in an array is the absence of a value.
                continue;
            }
            let Some(ad) = annot.as_dict() else {
                if self.doc.recovery_mode() {
                    self.doc.push_warning(crate::Warning::RecoveryApplied {
                        rule: crate::RecoveryRule::IgnoredInvalidAnnotation,
                        detail: "/Annots entry is not a dictionary".into(),
                    });
                    continue;
                }
                return Err(Error::Structure(
                    "/Annots entry is not an annotation dictionary".into(),
                ));
            };
            let subtype: Vec<u8> = ad
                .get(b"Subtype".as_slice())
                .and_then(|o| o.as_name())
                .map(|n| n.to_vec())
                .unwrap_or_default();
            // /F flags (Table 165): bit 2 Hidden, bit 6 NoView.
            let flags = ad
                .get(b"F".as_slice())
                .and_then(|o| o.as_i64())
                .unwrap_or(0);
            if flags & 0x02 != 0 || flags & 0x20 != 0 {
                self.annot_hidden.push(index);
                continue;
            }
            if subtype == b"Popup" {
                continue;
            }
            // §12.5.2 /OC: an annotation in a hidden group is not drawn.
            if let Some(oc) = ad.get(b"OC".as_slice()) {
                if !self.oc.visible(self.doc, oc)? {
                    self.annot_hidden.push(index);
                    continue;
                }
            }
            // /Rect, normalised (§12.5.2: corners may be in any order).
            let rect_obj = ad
                .get(b"Rect".as_slice())
                .ok_or_else(|| Error::Structure("annotation has no /Rect".into()))?;
            let rect_obj = self.doc.deref(rect_obj)?;
            let r = crate::page::Rect::from_object(&rect_obj)
                .ok_or_else(|| Error::Structure("/Rect is not a 4-number rectangle".into()))?;
            if !rect_is_finite(&r) {
                return Err(Error::Structure("/Rect has non-finite values".into()));
            }
            let (rx0, rx1) = (r.llx.min(r.urx), r.llx.max(r.urx));
            let (ry0, ry1) = (r.lly.min(r.ury), r.lly.max(r.ury));
            // The annotation rectangle's upper-left corner — the pivot
            // of NoRotate (taken from /Rect even when a synthesised
            // appearance is fitted to a larger box).
            let upper_left = (rx0, ry1);

            // The normal appearance: the file's /AP /N stream, or —
            // for a form widget without one (or under
            // /NeedAppearances) — one synthesised from the field
            // (§12.7.3.3, `crate::acroform`).
            // An /AP whose normal appearance /N is null (absent, or a
            // reference to an undefined object — §7.3.10) is no
            // appearance at all: the same path as a missing /AP.
            // /AP is read once here and used below; /N is only tested.
            let mut ap_held = match ad.get(b"AP".as_slice()) {
                None => None,
                Some(o) => Some(deref_cached(self.doc, &mut objs, o)?),
            };
            let has_ap = match ap_held.as_deref() {
                None => false,
                Some(Object::Dict(d)) => match d.get(b"N".as_slice()) {
                    None => false,
                    Some(n) => !null_cached(self.doc, &mut objs, n)?,
                },
                Some(Object::Null) => false,
                Some(_) => return Err(Error::Structure("/AP is not a dictionary".into())),
            };
            let mut fit_rect = [rx0, ry0, rx1, ry1];
            let mut group_alpha: Option<f64> = None;
            let mut multiply = false;
            let synth = if subtype == b"Widget"
                && crate::acroform::needs_synthesis(self.doc, ad, &form, has_ap)?
            {
                match crate::acroform::synthesize(
                    self.doc,
                    ad,
                    [rx0, ry0, rx1, ry1],
                    &form,
                    self.limits,
                )? {
                    Some(a) => Some(a),
                    // Nothing to draw for this field (signature, no
                    // value, no /MK): the widget is simply blank.
                    None => continue,
                }
            } else if !has_ap
                && subtype != b"Widget"
                && self.extraction_only
                && (subtype == b"Link" || !crate::annot_appearance::synthesizes(&subtype))
            {
                // Extraction: an annotation with no appearance of its
                // own and none we draw has no appearance text — its
                // dictionary text is reported on its own.
                continue;
            } else if !has_ap && subtype != b"Widget" {
                // Markup annotations and links without /AP (§12.5.6,
                // `crate::annot_appearance`); unhandled subtypes are
                // refused there.
                match crate::annot_appearance::synthesize(
                    self.doc,
                    ad,
                    &subtype,
                    [rx0, ry0, rx1, ry1],
                    &form,
                    self.limits,
                )? {
                    Some(m) => {
                        fit_rect = m.rect;
                        group_alpha = m.alpha;
                        multiply = m.multiply;
                        Some(m.appearance)
                    }
                    None => continue,
                }
            } else {
                None
            };
            let [rx0, ry0, rx1, ry1] = fit_rect;
            let (sdict, sraw, stream_ref): (Dict, Vec<u8>, Option<IndirectRef>) = match synth {
                Some(a) => (a.dict, a.content, None),
                None => {
                    let ap = match ap_held.take().filter(|_| has_ap) {
                        Some(ap) => ap,
                        None => {
                            if subtype == b"Link" {
                                continue;
                            }
                            return Err(Error::Unsupported {
                                feature: "annotation without appearance stream",
                                detail: format!(
                                    "/Subtype /{} has no /AP — synthesising an appearance is \
                                     implemented for form widgets only",
                                    String::from_utf8_lossy(&subtype)
                                ),
                            });
                        }
                    };
                    let ap_end = ap.end();
                    let ap = ap
                        .as_dict()
                        .ok_or_else(|| Error::Structure("/AP is not a dictionary".into()))?;
                    let Some(n_obj) = ap.get(b"N".as_slice()) else {
                        return Err(Error::Structure("/AP has no normal appearance (/N)".into()));
                    };
                    let mut stream_ref = n_obj.as_ref();
                    let n = deref_cached(self.doc, &mut objs, n_obj)?;
                    let n_end = n.end();
                    // The selected state, read through the cache; `None`
                    // for /N itself.
                    let state: Option<Held> = match &*n {
                        Object::Stream { .. } => None,
                        Object::Dict(states) => {
                            // Appearance sub-dictionary: one stream per
                            // state, selected by /AS. Without /AS: a
                            // single state is unambiguous; a widget's
                            // field value (/V) names its state; with
                            // no /Off state and no /V, nothing is drawn
                            // (as Poppler, MuPDF and pdf.js draw it);
                            // else refuse.
                            // /AS may be given by reference, resolved as
                            // Poppler, MuPDF and pdf.js resolve it.
                            let named = crate::acroform::appearance_state(self.doc, ad)?;
                            // A null entry is an absent one (§7.3.7; a
                            // reference to an undefined object is null,
                            // §7.3.10): only the other states count.
                            let mut live: Rc<Vec<Vec<u8>>> = Rc::new(Vec::new());
                            if named.is_none() {
                                let key = n_end
                                    .map(|r| (0u8, r))
                                    .or(ap_end.map(|r| (1, r)))
                                    .or(annot_end.map(|r| (2, r)));
                                live = match key.and_then(|k| objs.live.get(&k)) {
                                    Some(l) => l.clone(),
                                    None => {
                                        let mut l = Vec::new();
                                        for (k, v) in states.iter() {
                                            if !null_cached(self.doc, &mut objs, v)? {
                                                l.push(k.clone());
                                            }
                                        }
                                        let l = Rc::new(l);
                                        let bytes = l.iter().map(|k| k.len() + 32).sum::<usize>();
                                        if let Some(k) = key {
                                            if objs.admit(bytes) {
                                                objs.live.insert(k, l.clone());
                                            }
                                        }
                                        l
                                    }
                                };
                                if live.is_empty() {
                                    // No appearance at all: nothing to draw.
                                    continue;
                                }
                            }
                            let key: Vec<u8> = match named {
                                Some(k) => k,
                                None if live.len() == 1 => live[0].clone(),
                                None => {
                                    let v = if subtype == b"Widget" {
                                        crate::acroform::field_value_name(self.doc, ad)?
                                    } else {
                                        None
                                    };
                                    match v {
                                        Some(v) if states.contains_key(v.as_slice()) => v,
                                        Some(_) => b"Off".to_vec(),
                                        // Extraction: no state is
                                        // selected, nothing is drawn.
                                        None if self.extraction_only => continue,
                                        // No state is selected and none
                                        // is the off state: Poppler,
                                        // MuPDF and pdf.js draw nothing.
                                        // With an /Off state they
                                        // differ; a field value that is
                                        // not a name or string stays
                                        // refused.
                                        None if !live.iter().any(|k| k == b"Off")
                                            && (subtype != b"Widget"
                                                || !crate::acroform::has_field_value(
                                                    self.doc, ad,
                                                )?) =>
                                        {
                                            continue
                                        }
                                        None => {
                                            // Recovery: with an /Off state the
                                            // readers differ; the reading two
                                            // of them share.
                                            // (Two or more live states, one
                                            // /Off: what off_among_states
                                            // reads from the states, here
                                            // from the list made once.)
                                            let r = if self.doc.recovery_mode()
                                                && live.len() >= 2
                                                && live.iter().any(|k| k == b"Off")
                                            {
                                                crate::acroform::unselected_for_annotation(
                                                    self.doc,
                                                    ad,
                                                    form.need_appearances,
                                                )?
                                            } else {
                                                None
                                            };
                                            let Some(r) = r else {
                                                return Err(Error::Unsupported {
                                                        feature: "annotation appearance states without /AS",
                                                        detail: format!(
                                                            "/AP /N has {} states and the annotation names none",
                                                            live.len()
                                                        ),
                                                    });
                                            };
                                            let off = r == crate::acroform::UnselectedState::Off;
                                            self.doc
                                                .push_warning(crate::Warning::RecoveryApplied {
                                                rule:
                                                    crate::RecoveryRule::UnselectedAppearanceState,
                                                detail: if off {
                                                    "check box or radio button without /V: /Off drawn".into()
                                                } else {
                                                    "nothing drawn".into()
                                                },
                                            });
                                            if !off {
                                                continue;
                                            }
                                            b"Off".to_vec()
                                        }
                                    }
                                }
                            };
                            match states.get(key.as_slice()) {
                                // A state with no stream (e.g. /Off absent)
                                // draws nothing — that is the file's choice.
                                None => continue,
                                Some(o) => {
                                    stream_ref = o.as_ref();
                                    let s = deref_cached(self.doc, &mut objs, o)?;
                                    if matches!(*s, Object::Null) {
                                        // The state names an undefined
                                        // object (§7.3.10): nothing to draw.
                                        continue;
                                    }
                                    Some(s)
                                }
                            }
                        }
                        _ => {
                            return Err(Error::Structure(
                                "/AP /N is neither a stream nor a dictionary".into(),
                            ))
                        }
                    };
                    let stream: &Object = state.as_deref().unwrap_or(&n);
                    let Some((sdict, sraw)) = stream.as_stream() else {
                        if self.doc.recovery_mode() {
                            self.doc.push_warning(crate::Warning::RecoveryApplied {
                                rule: crate::RecoveryRule::IgnoredInvalidAnnotation,
                                detail: "appearance state is not a stream".into(),
                            });
                            continue;
                        }
                        return Err(Error::Structure("appearance state is not a stream".into()));
                    };
                    // Skipped before anything is copied (as below).
                    if !sdict.contains_key(b"BBox".as_slice()) && self.doc.recovery_mode() {
                        self.doc.push_warning(crate::Warning::RecoveryApplied {
                            rule: crate::RecoveryRule::IgnoredInvalidAnnotation,
                            detail: "appearance stream has no /BBox".into(),
                        });
                        continue;
                    }
                    (sdict.clone(), sraw.to_vec(), stream_ref)
                }
            };

            // Algorithm 8.1: transform /BBox by /Matrix, fit the result's
            // bounds to /Rect. A degenerate transformed box (zero width
            // or height) gets scale 1 on that axis.
            if !sdict.contains_key(b"BBox".as_slice()) && self.doc.recovery_mode() {
                // Recovery rule: a form without the required /BBox has
                // no defined placement; the annotation is skipped.
                self.doc.push_warning(crate::Warning::RecoveryApplied {
                    rule: crate::RecoveryRule::IgnoredInvalidAnnotation,
                    detail: "appearance stream has no /BBox".into(),
                });
                continue;
            }
            let bbox = sdict
                .get(b"BBox".as_slice())
                .ok_or_else(|| Error::Structure("appearance stream has no /BBox".into()))
                .and_then(|o| {
                    crate::page::Rect::from_object(o)
                        .ok_or_else(|| Error::Structure("/BBox is not a 4-number rectangle".into()))
                })?;
            if !rect_is_finite(&bbox) {
                return Err(Error::Structure("/BBox has non-finite values".into()));
            }
            let matrix = match sdict.get(b"Matrix".as_slice()) {
                None | Some(Object::Null) => Matrix::IDENTITY,
                Some(o) => matrix_from_array(o)
                    .ok_or_else(|| Error::Structure("/Matrix is not a 6-number array".into()))?,
            };
            if !matrix.is_finite() {
                return Err(Error::Structure("/Matrix has non-finite values".into()));
            }
            let corners = [
                matrix.transform(bbox.llx, bbox.lly),
                matrix.transform(bbox.urx, bbox.lly),
                matrix.transform(bbox.urx, bbox.ury),
                matrix.transform(bbox.llx, bbox.ury),
            ];
            let tx0 = corners.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
            let tx1 = corners
                .iter()
                .map(|c| c.0)
                .fold(f64::NEG_INFINITY, f64::max);
            let ty0 = corners.iter().map(|c| c.1).fold(f64::INFINITY, f64::min);
            let ty1 = corners
                .iter()
                .map(|c| c.1)
                .fold(f64::NEG_INFINITY, f64::max);
            let sx = if tx1 - tx0 > 1e-9 {
                (rx1 - rx0) / (tx1 - tx0)
            } else {
                1.0
            };
            let sy = if ty1 - ty0 > 1e-9 {
                (ry1 - ry0) / (ty1 - ty0)
            } else {
                1.0
            };
            let mut a = Matrix::new(sx, 0.0, 0.0, sy, rx0 - tx0 * sx, ry0 - ty0 * sy);
            // NoRotate (bit 5): undo the page's clockwise display
            // rotation — a counter-clockwise turn by /Rotate in user
            // space about the upper-left corner, applied after the fit.
            let rotate = page.rotate().rem_euclid(360);
            if flags & 0x10 != 0 && rotate != 0 {
                let (px, py) = upper_left;
                a = a
                    .concat(Matrix::translate(-px, -py))
                    .concat(Matrix::rotate(rotate as f64))
                    .concat(Matrix::translate(px, py));
            }
            if !a.is_finite() {
                return Err(Error::Structure(
                    "annotation placement matrix is not finite".into(),
                ));
            }

            // Fresh state per annotation: page content state, text
            // matrices and any leftover gsave stack do not leak in.
            self.gs = GraphicsState::new();
            self.repaint_colors()?;
            self.gs.ctm = a;
            // A synthesised markup appearance is a transparency group
            // composited once with the annotation's /CA (and /Multiply
            // for highlights).
            if let Some(ca) = group_alpha {
                self.gs.fill_alpha = ca;
                self.gs.stroke_alpha = ca;
            }
            if multiply {
                self.gs.blend_mode = tiny_skia::BlendMode::Multiply;
            }
            self.gs_stack.clear();
            self.in_text = false;
            self.text_tm = Matrix::IDENTITY;
            self.text_tlm = Matrix::IDENTITY;
            self.path.reset();
            self.swap_resources(page_resources.clone());
            if self.xobject_invocations >= self.limits.max_xobject_invocations {
                return Err(Error::LimitExceeded {
                    limit: "max_xobject_invocations",
                    max: self.limits.max_xobject_invocations,
                });
            }
            self.xobject_invocations += 1;
            let start = self.extract.as_ref().map(Vec::len);
            self.do_form(
                &sdict,
                &sraw,
                b"annotation appearance",
                stream_ref.or(entry_ref),
            )?;
            if let (Some(start), Some(buf)) = (start, self.extract.as_ref()) {
                self.annot_spans.push((index, start..buf.len()));
            }
        }
        if let Some((i, before)) = pending {
            if self.doc.recoveries_recorded() > before {
                self.annot_recovered.push(i);
            }
        }
        Ok(())
    }

    /// Extraction with annotations: the appearance spans, the hidden
    /// indices and those read under a recovery rule, recorded by
    /// `draw_annotations`.
    pub(crate) fn take_annotation_spans(&mut self) -> AnnotationSpans {
        AnnotationSpans {
            spans: std::mem::take(&mut self.annot_spans),
            hidden: std::mem::take(&mut self.annot_hidden),
            recovered: std::mem::take(&mut self.annot_recovered),
        }
    }

    /// Intersect the current clip with `rect` (in user space under the
    /// current CTM) — the BBox clip of a Form XObject.
    fn intersect_clip_rect(&mut self, rect: &crate::page::Rect) -> Result<(), Error> {
        let ts = self.paint_ts()?;
        let mut pb = PathBuilder::new();
        pb.move_to(rect.llx as f32, rect.lly as f32);
        pb.line_to(rect.urx as f32, rect.lly as f32);
        pb.line_to(rect.urx as f32, rect.ury as f32);
        pb.line_to(rect.llx as f32, rect.ury as f32);
        pb.close();
        let Some(path) = pb.finish() else {
            // Degenerate BBox → empty clip.
            return self.clip_empty();
        };
        // A rectangle that holds every pixel the clip lets through, with
        // a pixel to spare, has full coverage on each of them: the
        // intersection changes nothing, and the (shared) mask is kept
        // instead of copied — nested forms with enclosing BBoxes cost no
        // mask per level.
        let quad = [
            (rect.llx, rect.lly),
            (rect.urx, rect.lly),
            (rect.urx, rect.ury),
            (rect.llx, rect.ury),
        ]
        .map(|(x, y)| {
            let mut p = tiny_skia::Point {
                x: x as f32,
                y: y as f32,
            };
            ts.map_point(&mut p);
            (p.x as f64, p.y as f64)
        });
        let (w, h) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let holds = |slot: &Option<Rc<GsMask>>| match slot {
            None => quad_holds_box(&quad, (0, 0, w - 1, h - 1)),
            Some(m) => m.bounds().is_none_or(|b| quad_holds_box(&quad, b)),
        };
        if holds(&self.gs.clip) && (self.gs.soft_mask.is_none() || holds(&self.gs.hard_clip)) {
            return Ok(());
        }
        self.clip_intersect(&path, FillRule::Winding, ts)
    }

    /// Render an ExtGState `/SMask` dictionary (§11.6.5) into a device
    /// mask. The group `/G` is painted with the CTM in force now, under
    /// a fresh graphics state and no clip, into an offscreen layer:
    /// for `/S /Luminosity` the layer starts as the opaque backdrop
    /// `/BC` (in the group's colour space, black by default) and the
    /// mask is the luminosity of the result — so outside the group's
    /// `/BBox` it is the backdrop's luminosity; for `/S /Alpha` the
    /// layer starts transparent and the mask is its alpha. `/TR` maps
    /// the values through a function (`/Identity` = none).
    fn render_soft_mask(&mut self, sm: &Dict) -> Result<Mask, Error> {
        let luminosity = match sm.get(b"S".as_slice()).and_then(|o| o.as_name()) {
            Some(b"Luminosity") => true,
            Some(b"Alpha") => false,
            other => {
                return Err(Error::Structure(format!(
                    "/SMask /S must be /Alpha or /Luminosity (is {:?})",
                    other.map(String::from_utf8_lossy)
                )))
            }
        };
        let g = sm
            .get(b"G".as_slice())
            .ok_or_else(|| Error::Structure("/SMask has no /G group".into()))?;
        let g_ref = g.as_ref();
        let g = self.doc.deref(g)?;
        let (gdict, graw) = g
            .as_stream()
            .ok_or_else(|| Error::Structure("/SMask /G is not a form XObject stream".into()))?;
        let group = gdict
            .get(b"Group".as_slice())
            .map(|o| self.doc.deref(o))
            .transpose()?;
        let group = group.as_ref().and_then(|o| o.as_dict());
        if group
            .and_then(|d| d.get(b"S".as_slice()))
            .and_then(|o| o.as_name())
            != Some(b"Transparency")
        {
            return Err(Error::Structure(
                "/SMask /G must be a transparency group XObject".into(),
            ));
        }
        // Backdrop colour in the group's colour space (default black).
        let mut backdrop = [0u8, 0, 0];
        if luminosity {
            if let Some(bc) = sm.get(b"BC".as_slice()) {
                let comps: Vec<f64> = self
                    .doc
                    .deref(bc)?
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_number()).collect())
                    .unwrap_or_default();
                let cs = match group.and_then(|d| d.get(b"CS".as_slice())) {
                    Some(cs) => ColorSpace::parse(self.doc, cs, &self.resources, self.limits)?,
                    None => match comps.len() {
                        1 => ColorSpace::DeviceGray,
                        4 => ColorSpace::DeviceCMYK,
                        _ => ColorSpace::DeviceRGB,
                    },
                };
                if comps.len() != cs.ncomps() {
                    return Err(Error::Structure(format!(
                        "/SMask /BC has {} components, the group colour space {}",
                        comps.len(),
                        cs.ncomps()
                    )));
                }
                let rgb = cs.to_rgb(&comps)?;
                backdrop = [to_u8(rgb[0]), to_u8(rgb[1]), to_u8(rgb[2])];
            }
        }
        // Transfer function: 256-entry table.
        let tr: Option<Vec<u8>> = match sm.get(b"TR".as_slice()) {
            None => None,
            Some(o) => {
                let o = self.doc.deref(o)?;
                match o.as_name() {
                    Some(b"Identity") => None,
                    Some(other) => {
                        return Err(Error::Structure(format!(
                            "/SMask /TR /{} is not a function",
                            String::from_utf8_lossy(other)
                        )))
                    }
                    None => {
                        let f = crate::function::parse_function(self.doc, &o, self.limits)?;
                        if f.n_inputs() != 1 {
                            return Err(Error::Structure("/SMask /TR must take one input".into()));
                        }
                        let mut t = Vec::with_capacity(256);
                        for i in 0..256 {
                            let out = f.eval(&[i as f64 / 255.0])?;
                            let v = out.first().copied().unwrap_or(0.0);
                            t.push(to_u8(clamp01(v)));
                        }
                        Some(t)
                    }
                }
            }
        };
        if self.extraction_only {
            return Mask::new(1, 1).ok_or_else(|| Error::Structure("mask allocation".into()));
        }

        // ---- paint the group into a layer ------------------------
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        let bytes = w as u64 * h as u64 * 4;
        if self.layer_bytes.saturating_add(bytes).saturating_add(bytes)
            > self.limits.max_render_buffer_bytes
        {
            return Err(Error::LimitExceeded {
                limit: "max_render_buffer_bytes",
                max: self.limits.max_render_buffer_bytes,
            });
        }
        let mut layer = Pixmap::new(w, h)
            .ok_or_else(|| Error::Structure("cannot allocate soft-mask layer".into()))?;
        if luminosity {
            layer.fill(tiny_skia::Color::from_rgba8(
                backdrop[0],
                backdrop[1],
                backdrop[2],
                255,
            ));
        }
        // Fresh state: the CTM of the moment the ExtGState is applied
        // (§11.6.5.1), no clip, full alpha, Normal blend, no mask.
        let mut fresh = GraphicsState::new();
        fresh.ctm = self.gs.ctm;
        let saved_gs = std::mem::replace(&mut self.gs, fresh);
        let saved_stack = std::mem::take(&mut self.gs_stack);
        let saved_path = std::mem::take(&mut self.path);
        let saved_text_clip = self.text_clip.take();
        let saved_text = (
            std::mem::replace(&mut self.in_text, false),
            std::mem::replace(&mut self.text_tm, Matrix::IDENTITY),
            std::mem::replace(&mut self.text_tlm, Matrix::IDENTITY),
        );
        std::mem::swap(&mut *self.pixmap, &mut layer);
        self.layer_bytes += bytes;
        // A mask is alpha, the same in every pass of a DeviceCMYK region
        // it is used in: its group is painted in RGB, as outside one (a
        // DeviceCMYK group inside it is a region of its own).
        let prev_target = std::mem::replace(&mut self.paint_target, PaintTarget::Rgb);
        let r = self.do_form(gdict, graw, b"soft mask group", g_ref);
        self.paint_target = prev_target;
        self.layer_bytes -= bytes;
        std::mem::swap(&mut *self.pixmap, &mut layer);
        self.gs = saved_gs;
        self.gs_stack = saved_stack;
        self.path = saved_path;
        self.in_text = saved_text.0;
        self.text_clip = saved_text_clip;
        self.text_tm = saved_text.1;
        self.text_tlm = saved_text.2;
        r?;

        // ---- layer → mask ---------------------------------------
        let mut mask = Mask::new(w, h)
            .ok_or_else(|| Error::Structure("soft mask allocation failed".into()))?;
        let src = layer.data();
        for (m, px) in mask.data_mut().iter_mut().zip(src.as_chunks::<4>().0) {
            let v = if luminosity {
                // The layer is opaque everywhere (backdrop fill), so the
                // premultiplied bytes are the colour itself.
                let lum = 0.3 * px[0] as f64 + 0.59 * px[1] as f64 + 0.11 * px[2] as f64;
                lum.round().clamp(0.0, 255.0) as u8
            } else {
                px[3]
            };
            *m = match &tr {
                Some(t) => t[v as usize],
                None => v,
            };
        }
        Ok(mask)
    }

    /// Paint an Image XObject (§8.9): `/BitsPerComponent` 1/2/4/8/16,
    /// every colour space [`ColorSpace`] resolves, `/Decode`,
    /// `/ImageMask` stencils in the fill colour, `/SMask` soft masks
    /// (straight alpha; nearest-resampled when the mask size differs)
    /// and stencil / colour-key `/Mask`. Refused: `/OC`,
    /// `/SMaskInData ≠ 0` on a non-JPX image and non-separable blend
    /// modes.
    fn do_image(&mut self, dict: &Dict, raw: &[u8], name: &[u8]) -> Result<(), Error> {
        self.paint_image(dict, raw, name)
    }

    /// Decode and paint an image. The image is drawn into the unit
    /// square of the *current* user space (§8.9.4 — the CTM maps the
    /// unit square to the destination parallelogram).
    fn paint_image(&mut self, dict: &Dict, raw: &[u8], name: &[u8]) -> Result<(), Error> {
        // A non-separable blend mode (Hue/Saturation/Color/Luminosity)
        // on an image is composited per pixel like the separable ones.
        let src = self.decode_image_source(dict, raw, name, false)?;
        let is_mask = dict.get(b"ImageMask".as_slice()).and_then(|o| o.as_bool()) == Some(true);
        if is_mask && self.gs.fill_space.is_pattern() {
            // §8.9.6.2: a stencil mask paints the *current fill colour*,
            // and in /Pattern space that colour is the pattern — the
            // stencil becomes a coverage mask for the pattern paint.
            return self.composite_stencil_with_pattern(&src);
        }
        self.composite_image(&src)
    }

    /// Paint the fill pattern through a stencil image: the stencil is
    /// resampled into a device-space coverage mask exactly as
    /// `composite_image` resamples colours, then the pattern is
    /// painted under that mask (× the clip). No pattern selected in
    /// /Pattern space paints nothing (§8.7.3.3).
    fn composite_stencil_with_pattern(&mut self, src: &ImageSource) -> Result<(), Error> {
        let Some(pat) = self.gs.fill_pattern.clone() else {
            return Ok(());
        };
        let ts = self.paint_ts()?;
        let Some(inv) = ts.invert() else {
            return Err(Error::Unsupported {
                feature: "image transform",
                detail: "CTM is not invertible".into(),
            });
        };
        let (w, h) = (src.w as usize, src.h as usize);
        let corners = [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
        let (mut minx, mut miny, mut maxx, mut maxy) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for (x, y) in corners {
            let mut p = tiny_skia::Point { x, y };
            ts.map_point(&mut p);
            minx = minx.min(p.x);
            miny = miny.min(p.y);
            maxx = maxx.max(p.x);
            maxy = maxy.max(p.y);
        }
        let (pw, ph) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let x0 = minx.floor().max(0.0) as i32;
        let y0 = miny.floor().max(0.0) as i32;
        let x1 = maxx.ceil().min(pw as f32) as i32;
        let y1 = maxy.ceil().min(ph as f32) as i32;
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        let ex = (ts.sx * ts.sx + ts.ky * ts.ky).sqrt().max(1e-6);
        let ey = (ts.kx * ts.kx + ts.sy * ts.sy).sqrt().max(1e-6);
        let density = (w as f32 / ex).max(h as f32 / ey);
        let k = if density.is_finite() {
            (density.ceil() as usize).clamp(1, 4)
        } else {
            1
        };
        let mut mask = Mask::new(self.pixmap.width(), self.pixmap.height())
            .ok_or_else(|| Error::Structure("stencil mask allocation failed".into()))?;
        let data = mask.data_mut();
        // Area-averaged when minified without rotation or skew, as in
        // `composite_image`.
        let area = ts.kx == 0.0 && ts.ky == 0.0 && density > 1.0 && density <= MAX_AREA_DENSITY;
        let (cols, rows) = if area {
            (
                footprints(x0, x1, inv.sx, inv.tx, w, false),
                footprints(y0, y1, inv.sy, inv.ty, h, true),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        for (yi, py) in (y0..y1).enumerate().filter(|_| area) {
            let (sy0, wys) = &rows[yi];
            for (xi, px) in (x0..x1).enumerate() {
                let (sx0, wxs) = &cols[xi];
                let mut c = 0.0f64;
                for (j, wy) in wys.iter().enumerate() {
                    let row = (sy0 + j) * w;
                    for (i, wx) in wxs.iter().enumerate() {
                        c += src.rgba[(row + sx0 + i) * 4 + 3] as f64 / 255.0 * wx * wy;
                    }
                }
                if c > 0.0 {
                    data[(py as u64 * pw as u64 + px as u64) as usize] =
                        (c.min(1.0) * 255.0).round() as u8;
                }
            }
        }
        for py in (y0..y1).filter(|_| !area) {
            for px in x0..x1 {
                let mut covered = 0u32;
                for j in 0..k {
                    for i in 0..k {
                        let mut up = tiny_skia::Point {
                            x: px as f32 + (i as f32 + 0.5) / k as f32,
                            y: py as f32 + (j as f32 + 0.5) / k as f32,
                        };
                        inv.map_point(&mut up);
                        let sx = (up.x * w as f32).floor();
                        let sy = ((1.0 - up.y) * h as f32).floor();
                        if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
                            continue;
                        }
                        if src.rgba[(sy as usize * w + sx as usize) * 4 + 3] != 0 {
                            covered += 1;
                        }
                    }
                }
                if covered > 0 {
                    data[(py as u64 * pw as u64 + px as u64) as usize] =
                        (covered * 255 / (k * k) as u32) as u8;
                }
            }
        }
        if let Some(clip) = &self.gs.clip {
            for (m, c) in mask.data_mut().iter_mut().zip(clip.data()) {
                *m = mul255(*m, *c);
            }
        }
        self.paint_pattern_under_mask(&pat, mask)
    }

    /// Paint an inline image (§8.9.7) through the image XObject path:
    /// abbreviated keys and filter names are expanded (Tables 93/94)
    /// and the result is treated exactly like an image dictionary.
    /// `/L` (length) is dropped — the parser already delimited the
    /// data — and anything an image XObject refuses is refused here.
    fn paint_inline_image(&mut self, dict: &Dict, data: &[u8]) -> Result<(), Error> {
        let mut full = Dict::new();
        for (k, v) in dict {
            let key = crate::content::inline_key(k);
            if key == b"Length" {
                continue;
            }
            let value = match (key, v) {
                (b"Filter", Object::Name(n)) => {
                    Object::Name(crate::content::inline_filter(n).to_vec())
                }
                (b"Filter", Object::Array(a)) => Object::Array(
                    a.iter()
                        .map(|o| match o {
                            Object::Name(n) => {
                                Object::Name(crate::content::inline_filter(n).to_vec())
                            }
                            other => other.clone(),
                        })
                        .collect(),
                ),
                _ => v.clone(),
            };
            full.insert(key.to_vec(), value);
        }
        let brotli = match full.get(b"Filter".as_slice()) {
            Some(Object::Name(n)) => n == b"BrotliDecode",
            Some(Object::Array(a)) => a.iter().any(|o| o.as_name() == Some(b"BrotliDecode")),
            _ => false,
        };
        if brotli {
            // EXTN-BROTLI-1 §5.2: "SHALL NOT be used with inline images".
            return Err(Error::Structure(
                "/BrotliDecode is not allowed on an inline image".into(),
            ));
        }
        self.paint_image(&full, data, b"inline image")
    }

    /// Whether a (DCT) image's `/Mask` is a colour key that applies, as
    /// [`decode_image_source`](Self::decode_image_source) reads it: a
    /// `/SMask` stream overrides it (§8.9.6.4) and it is then not read;
    /// a null `/SMask` is none, and so, recovering, is one that is not a
    /// stream (strictly that is refused when decoding). The key may be
    /// an indirect array.
    fn colour_key_in_force(&self, dict: &Dict) -> Result<bool, Error> {
        if let Some(o) = dict.get(b"SMask".as_slice()) {
            if self.doc.deref(o)?.as_stream().is_some() {
                return Ok(false);
            }
        }
        Ok(match dict.get(b"Mask".as_slice()) {
            Some(o) => matches!(self.doc.deref(o)?, Object::Array(_)),
            None => false,
        })
    }

    /// The reduced size to decode an oversized JPEG image at: the
    /// image's stored `/Width` × `/Height` exceed the image limits. Of
    /// the inverse-DCT scales 1/2, 1/4, 1/8 the coarsest that still gives
    /// at least one sample per device pixel along *both* axes is chosen
    /// when it fits every image limit; otherwise the finest scale that
    /// fits. `None` when the image is not a plain DCT colour image
    /// (masks, other filters), when no scale fits, or outside a raster
    /// (extraction).
    fn dct_reduced_dims(
        &self,
        dict: &Dict,
        as_stencil: bool,
    ) -> Result<Option<ReducedDims>, Error> {
        if self.extraction_only || as_stencil {
            return Ok(None);
        }
        let filters = crate::filter::normalize_filters(dict.get(b"Filter".as_slice()))?;
        let is_dct = filters
            .last()
            .map(|f| f == b"DCTDecode" || f == b"DCT")
            .unwrap_or(false);
        if !is_dct || dict.get(b"ImageMask".as_slice()).and_then(|o| o.as_bool()) == Some(true) {
            return Ok(None);
        }
        let (Some(fw), Some(fh)) = (
            dict.get(b"Width".as_slice()).and_then(|o| o.as_i64()),
            dict.get(b"Height".as_slice()).and_then(|o| o.as_i64()),
        ) else {
            return Ok(None);
        };
        if !(1..=u16::MAX as i64).contains(&fw) || !(1..=u16::MAX as i64).contains(&fh) {
            return Ok(None); // a JPEG frame is at most 65535 × 65535
        }
        let (fw, fh) = (fw as u32, fh as u32);
        // Device extent of the image's unit square along each axis.
        let ts = self.paint_ts()?;
        let dev_w = (ts.sx as f64).hypot(ts.ky as f64).ceil().max(1.0) as u32;
        let dev_h = (ts.kx as f64).hypot(ts.sy as f64).ceil().max(1.0) as u32;
        let scaled = |len: u32, k: u32| (len * k - 1) / 8 + 1;
        let fits = |w: u32, h: u32| {
            w <= self.limits.max_image_dimension
                && h <= self.limits.max_image_dimension
                && (w as u64 * h as u64) <= self.limits.max_image_total_samples
        };
        // The coarsest scale that still gives one sample per device pixel
        // on both axes; if even that exceeds the limits, the finest scale
        // that fits (the image is then drawn below its device resolution
        // along one axis — reported by the caller).
        let chosen = [1u32, 2, 4]
            .into_iter()
            .map(|k| (scaled(fw, k), scaled(fh, k)))
            .find(|&(w, h)| w >= dev_w.min(fw) && h >= dev_h.min(fh) && fits(w, h))
            .or_else(|| {
                [4u32, 2, 1]
                    .into_iter()
                    .map(|k| (scaled(fw, k), scaled(fh, k)))
                    .find(|&(w, h)| fits(w, h))
            });
        let Some((w, h)) = chosen else {
            return Ok(None);
        };
        // A colour-key /Mask compares exact sample values; a reduced
        // inverse DCT changes them, so the key would no longer select
        // the same pixels. (Read only for a scale that fits: an image
        // refused anyway reads no mask.)
        if self.colour_key_in_force(dict)? {
            return Ok(None);
        }
        Ok(Some((w, h, (fw, fh))))
    }

    /// `/Width` × `/Height` with the image limits applied.
    fn image_dims(&self, dict: &Dict, name: &[u8]) -> Result<(u32, u32), Error> {
        let width = dict
            .get(b"Width".as_slice())
            .and_then(|o| o.as_i64())
            .ok_or_else(|| Error::Structure(format!("image /{} has no /Width", show_name(name))))?;
        let height = dict
            .get(b"Height".as_slice())
            .and_then(|o| o.as_i64())
            .ok_or_else(|| {
                Error::Structure(format!("image /{} has no /Height", show_name(name)))
            })?;
        if width <= 0 || height <= 0 {
            return Err(Error::Structure(format!(
                "image dimensions {width}x{height} are not positive"
            )));
        }
        if width as u64 > self.limits.max_image_dimension as u64
            || height as u64 > self.limits.max_image_dimension as u64
        {
            return Err(Error::LimitExceeded {
                limit: "max_image_dimension",
                max: self.limits.max_image_dimension as u64,
            });
        }
        let samples = (width as u64)
            .checked_mul(height as u64)
            .ok_or(Error::LimitExceeded {
                limit: "max_image_total_samples",
                max: self.limits.max_image_total_samples,
            })?;
        if samples > self.limits.max_image_total_samples {
            return Err(Error::LimitExceeded {
                limit: "max_image_total_samples",
                max: self.limits.max_image_total_samples,
            });
        }
        Ok((width as u32, height as u32))
    }

    /// Decode an image XObject into a straight-alpha RGBA8 buffer
    /// (`w × h × 4`): samples unpacked per `/BitsPerComponent`,
    /// `/Decode` applied, converted through the image colour space,
    /// then `/SMask` or `/Mask` folded into the alpha channel. Image
    /// masks (`/ImageMask true`) take their colour from the current
    /// fill colour and their alpha from the stencil bits.
    ///
    /// `as_stencil` is set when decoding a `/Mask` stream: the stream
    /// must be an image mask and its own `/Mask`/`/SMask` entries are
    /// never consulted (so the recursion is one level deep at most).
    fn decode_image_source(
        &mut self,
        dict: &Dict,
        raw: &[u8],
        name: &[u8],
        as_stencil: bool,
    ) -> Result<ImageSource, Error> {
        let (width, height, reduced) = match self.image_dims(dict, name) {
            Ok((w, h)) => (w, h, None),
            Err(e @ Error::LimitExceeded { .. }) => {
                match self.dct_reduced_dims(dict, as_stencil)? {
                    Some((w, h, full)) => (w, h, Some(full)),
                    None => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        let (w, h) = (width as usize, height as usize);
        let is_mask = dict.get(b"ImageMask".as_slice()).and_then(|o| o.as_bool()) == Some(true);
        if as_stencil && !is_mask {
            return Err(Error::Structure(format!(
                "/Mask stream /{} is not an image mask (/ImageMask true)",
                show_name(name)
            )));
        }

        // ---- JPX: the codestream decides depth and channels ---------
        let filters = crate::filter::normalize_filters(dict.get(b"Filter".as_slice()))?;
        let is_jpx = filters.last().map(|f| f == b"JPXDecode").unwrap_or(false);
        let smask_in_data = match dict.get(b"SMaskInData".as_slice()) {
            None | Some(Object::Null) => 0,
            Some(o) => match o.as_i64() {
                Some(v @ 0..=2) => v,
                _ => {
                    return Err(Error::Structure(format!(
                        "image /{} has /SMaskInData outside 0..=2",
                        show_name(name)
                    )))
                }
            },
        };
        if smask_in_data != 0 && !is_jpx {
            return Err(Error::Structure(format!(
                "image /{} has /SMaskInData but is not JPX-encoded",
                show_name(name)
            )));
        }
        // Parsed before a JPX decode: an /Indexed space makes the
        // codestream's values its indices (crate::jpx).
        let parsed_cs = match (is_mask, dict.get(b"ColorSpace".as_slice())) {
            (false, Some(o)) => Some(ColorSpace::parse(
                self.doc,
                o,
                &self.resources,
                self.limits,
            )?),
            _ => None,
        };
        let jpx = if is_jpx {
            if is_mask {
                return Err(Error::Structure(format!(
                    "image /{} is a JPX image mask (§7.4.9 forbids it)",
                    show_name(name)
                )));
            }
            let indexed = matches!(parsed_cs, Some(ColorSpace::Indexed { .. }));
            let img = self.decode_jpx_stream(dict, raw, &filters, indexed)?;
            if img.width != width || img.height != height {
                return Err(Error::Structure(format!(
                    "JPX codestream in /{} is {}x{} but the dictionary says {width}x{height}",
                    show_name(name),
                    img.width,
                    img.height
                )));
            }
            if smask_in_data != 0 && img.alpha.is_none() {
                return Err(Error::Structure(format!(
                    "image /{} has /SMaskInData {smask_in_data} but the codestream has no alpha channel",
                    show_name(name)
                )));
            }
            Some(img)
        } else {
            None
        };

        // ---- bit depth & colour space ------------------------------
        let bpc_entry = dict
            .get(b"BitsPerComponent".as_slice())
            .and_then(|o| o.as_i64());
        let bpc: u32 = if let Some(j) = &jpx {
            let _ = j;
            8
        } else if is_mask {
            match bpc_entry {
                None | Some(1) => 1,
                Some(other) => {
                    return Err(Error::Structure(format!(
                        "image mask /{} has /BitsPerComponent {other} (must be 1)",
                        show_name(name)
                    )))
                }
            }
        } else {
            match bpc_entry {
                Some(b @ (1 | 2 | 4 | 8 | 16)) => b as u32,
                Some(other) => {
                    return Err(Error::Unsupported {
                        feature: "image BitsPerComponent",
                        detail: format!("{other} on /{}", show_name(name)),
                    })
                }
                None => {
                    return Err(Error::Structure(format!(
                        "image /{} has no /BitsPerComponent",
                        show_name(name)
                    )))
                }
            }
        };
        let cs: Option<Rc<ColorSpace>> = if is_mask {
            None
        } else if let (Some(j), None) = (&jpx, &parsed_cs) {
            // §7.4.9: no /ColorSpace → the codestream's declaration.
            let cs = match j.space {
                crate::jpx::JpxSpace::Gray => ColorSpace::DeviceGray,
                crate::jpx::JpxSpace::Rgb => ColorSpace::DeviceRGB,
                crate::jpx::JpxSpace::Cmyk => ColorSpace::DeviceCMYK,
                crate::jpx::JpxSpace::Icc(n) | crate::jpx::JpxSpace::Unknown(n) => {
                    let note = format!(
                        "JPX image /{}: embedded colour declaration ({} channels) not evaluated, device space used",
                        show_name(name),
                        n
                    );
                    if !self.color_approximations.contains(&note) {
                        self.color_approximations.push(note);
                    }
                    match n {
                        1 => ColorSpace::DeviceGray,
                        3 => ColorSpace::DeviceRGB,
                        4 => ColorSpace::DeviceCMYK,
                        other => {
                            return Err(Error::Unsupported {
                                feature: "JPX colour space",
                                detail: format!("{other} channels without a /ColorSpace entry"),
                            })
                        }
                    }
                }
            };
            Some(Rc::new(cs))
        } else {
            let cs = parsed_cs.ok_or_else(|| {
                Error::Structure(format!("image /{} has no /ColorSpace", show_name(name)))
            })?;
            if cs.is_pattern() {
                return Err(Error::Structure(format!(
                    "image /{} has a /Pattern colour space (§8.9.5: not allowed)",
                    show_name(name)
                )));
            }
            self.note_approximation(&cs);
            Some(Rc::new(cs))
        };
        let ncomps = cs.as_ref().map(|c| c.ncomps()).unwrap_or(1);
        if let Some(j) = &jpx {
            if j.ncomps != ncomps {
                return Err(Error::Structure(format!(
                    "JPX codestream in /{} has {} channels, /ColorSpace has {ncomps}",
                    show_name(name),
                    j.ncomps
                )));
            }
        }
        let default_decode = cs
            .as_ref()
            .map(|c| c.default_decode(bpc))
            .unwrap_or_else(|| vec![(0.0, 1.0)]);
        // §7.4.9: /Decode is ignored for JPX images.
        let decode = if jpx.is_some() {
            default_decode.clone()
        } else {
            self.image_decode_array(dict, ncomps, &default_decode)?
        };

        // ---- sample data -------------------------------------------
        let is_dct = filters
            .last()
            .map(|f| f == b"DCTDecode" || f == b"DCT")
            .unwrap_or(false);
        let is_bilevel = filters
            .last()
            .map(|f| f == b"JBIG2Decode" || f == b"CCITTFaxDecode" || f == b"CCF")
            .unwrap_or(false);
        if is_bilevel && (bpc != 1 || ncomps != 1) {
            // §7.4.6/§7.4.7: these filters deliver 1-bit monochrome
            // samples; the dictionary has to describe exactly that.
            return Err(Error::Structure(format!(
                "/{} image /{} must be 1 bit per component with one colour component (has {bpc} bpc, {ncomps} components)",
                String::from_utf8_lossy(filters.last().unwrap()),
                show_name(name)
            )));
        }
        let data = match &jpx {
            Some(j) => j.samples.clone(),
            None => {
                if reduced.is_some() {
                    self.dct_target.set(Some((width as u16, height as u16)));
                }
                let expected = (w as u64)
                    .checked_mul(ncomps as u64)
                    .and_then(|n| n.checked_mul(bpc as u64))
                    .map(|bits| bits.div_ceil(8))
                    .and_then(|row| row.checked_mul(h as u64));
                let r = match expected {
                    Some(n) => self.decode_image_samples(dict, raw, Some(n)),
                    None => Err(Error::LimitExceeded {
                        limit: "max_image_bytes",
                        max: self.limits.max_image_bytes,
                    }),
                };
                self.dct_target.set(None);
                r?
            }
        };
        if let Some((fw, fh)) = reduced {
            let ts = self.paint_ts()?;
            let dev_w = (ts.sx as f64).hypot(ts.ky as f64).ceil() as u32;
            let dev_h = (ts.kx as f64).hypot(ts.sy as f64).ceil() as u32;
            let below = width < dev_w.min(fw) || height < dev_h.min(fh);
            let note = format!(
                "image /{} ({fw}x{fh}) exceeds the image limits; JPEG decoded at {width}x{height} \
                 (reduced inverse DCT), {} the drawn resolution ({dev_w}x{dev_h} px)",
                show_name(name),
                if below { "below" } else { "at least" }
            );
            self.image_approximation(note);
        }
        if is_dct {
            // JPEG always yields 8-bit interleaved samples; the dict's
            // declared depth and component count must agree.
            if bpc != 8 || is_mask {
                return Err(Error::Structure(format!(
                    "DCTDecode image /{} must be an 8-bit colour image",
                    show_name(name)
                )));
            }
            let got = data.len() / (w * h).max(1);
            if got != ncomps || data.len() != w * h * ncomps {
                return Err(Error::Structure(format!(
                    "JPEG in /{} decodes to {got} components, /ColorSpace has {ncomps}",
                    show_name(name)
                )));
            }
        }
        let row_bytes = (w as u64 * ncomps as u64 * bpc as u64).div_ceil(8);
        let need = row_bytes * h as u64;
        if (data.len() as u64) < need {
            return Err(Error::Structure(format!(
                "image /{} data length {} is shorter than {}x{}x{}@{}bpc = {}",
                show_name(name),
                data.len(),
                w,
                h,
                ncomps,
                bpc,
                need
            )));
        }
        let px_bytes = (w as u64 * h as u64)
            .checked_mul(4)
            .ok_or(Error::LimitExceeded {
                limit: "max_image_bytes",
                max: self.limits.max_image_bytes,
            })?;
        if px_bytes > self.limits.max_image_bytes {
            return Err(Error::LimitExceeded {
                limit: "max_image_bytes",
                max: self.limits.max_image_bytes,
            });
        }
        let mut rgba = vec![0u8; w * h * 4];

        if is_mask {
            // §8.9.6.2: with the default Decode [0 1] a sample of 0
            // paints; Decode [1 0] flips that. Stencil `/Mask` streams
            // share the rule (§8.9.6.4: 1 = masked out = not painted).
            let paint_sample: u32 = if decode[0].0 >= 0.5 { 1 } else { 0 };
            let fill = if as_stencil {
                Color::BLACK
            } else {
                self.gs.fill_color
            };
            for y in 0..h {
                let row_bit = y as u64 * row_bytes * 8;
                for x in 0..w {
                    let s = read_bits(&data, row_bit + x as u64, 1);
                    let i = (y * w + x) * 4;
                    rgba[i] = fill.r;
                    rgba[i + 1] = fill.g;
                    rgba[i + 2] = fill.b;
                    rgba[i + 3] = if s == paint_sample { fill.a } else { 0 };
                }
            }
            return Ok(ImageSource {
                w: width,
                h: height,
                rgba,
            });
        }

        let cs = cs.expect("colour image has a colour space");
        // Colour-key masking (§8.9.6.4, `/Mask` array): ranges are in
        // raw sample units, a pixel is masked when every component is
        // inside its range.
        // Table 87 / §11.6.4.3: a soft mask — /SMask, or one in the JPX
        // data (/SMaskInData ≠ 0) — overrides the image's /Mask entry,
        // stencil or colour key, which is then not read at all.
        // The image's /SMask, resolved once — not read at all when the
        // JPX data carries the soft mask (/SMask is then ignored, Table
        // 87). Only a stream is a soft mask: null (an undefined object
        // too, §7.3.10) is none — as if absent (§7.3.9); another value is
        // ignored the same way when recovering (warned once here, not in
        // a knockout shape pass, which paints the image again) and
        // refused strictly, by `decode_soft_mask`.
        let embedded_alpha = jpx.is_some() && smask_in_data != 0;
        let smask_obj = match dict.get(b"SMask".as_slice()) {
            Some(o) if !embedded_alpha => match self.doc.deref(o)? {
                Object::Null => None,
                // Recovering, a /SMask that is not a stream is ignored —
                // as if absent, so /Mask applies (strict: refused by
                // `decode_soft_mask`).
                v if v.as_stream().is_none() && self.doc.recovery_mode() => {
                    if self.knockout_shape == 0 {
                        self.doc.push_warning(crate::Warning::RecoveryApplied {
                            rule: crate::RecoveryRule::IgnoredInvalidSoftMask,
                            detail: format!("{v:?}").chars().take(40).collect(),
                        });
                    }
                    None
                }
                v => Some(v),
            },
            _ => None,
        };
        let soft_mask_overrides =
            embedded_alpha || smask_obj.as_ref().is_some_and(|o| o.as_stream().is_some());
        let mask_entry = match dict.get(b"Mask".as_slice()) {
            Some(o) if !soft_mask_overrides => Some(self.doc.deref(o)?),
            _ => None,
        };
        let color_key: Option<Vec<(u32, u32)>> = match &mask_entry {
            Some(Object::Array(a)) => {
                if a.len() != ncomps * 2 {
                    return Err(Error::Structure(format!(
                        "/Mask colour-key array has {} entries, expected {}",
                        a.len(),
                        ncomps * 2
                    )));
                }
                let mut ranges = Vec::with_capacity(ncomps);
                for p in a.as_chunks::<2>().0 {
                    let lo = p[0].as_i64().ok_or_else(|| {
                        Error::Structure("/Mask colour-key entries must be integers".into())
                    })?;
                    let hi = p[1].as_i64().ok_or_else(|| {
                        Error::Structure("/Mask colour-key entries must be integers".into())
                    })?;
                    ranges.push((
                        lo.clamp(0, u32::MAX as i64) as u32,
                        hi.clamp(0, u32::MAX as i64) as u32,
                    ));
                }
                Some(ranges)
            }
            _ => None,
        };
        let paints_nothing = cs.paints_nothing();
        let max_sample = (1u64 << bpc) - 1;
        // §11.6.5.3: a soft mask with /Matte says the colour samples were
        // preblended with the matte colour, c′ = m + α·(c − m). They are
        // un-blended here, c = m + (c′ − m)/α, on the decoded values in
        // the image's own colour space before any conversion, with the
        // mask's alpha on the image's grid, which is then also the alpha
        // applied below. The result goes to the converter as a 16-bit
        // sample over the same /Decode range, so a low bit depth is not
        // rounded back to its few levels (a 2-bit sample un-blended at
        // α 0.6 lies between them).
        let matte = match smask_obj.as_ref().and_then(|o| o.as_stream()) {
            Some((sd, _)) if sd.contains_key(b"Matte".as_slice()) => {
                let m = matte_samples(dict, sd, &cs, ncomps, &decode, self.doc)?;
                let alpha = self.decode_soft_mask(smask_obj.as_ref().expect("a stream"), w, h)?;
                Some((m, alpha))
            }
            _ => None,
        };
        // The sample depth the converter reads: 16 bits for un-blended
        // samples.
        let conv_max = if matte.is_some() { 65535 } else { max_sample };
        let mut conv = SampleConverter::new(
            cs.clone(),
            if matte.is_some() { 16 } else { bpc },
            &decode,
            self.paint_target,
        )?;
        let mut comps = vec![0u32; ncomps];
        // /SMaskInData 2 (Table 87, §7.4.9): the colour channels are
        // premultiplied with the opacity channel — preblended with a
        // zero background in the image's own colour space — so they are
        // divided by it there, before any conversion.
        let premultiplied = match &jpx {
            Some(j) if smask_in_data == 2 => j.alpha.as_deref(),
            _ => None,
        };
        for y in 0..h {
            let row_bit = y as u64 * row_bytes * 8;
            for x in 0..w {
                let base = row_bit + x as u64 * ncomps as u64 * bpc as u64;
                for (c, slot) in comps.iter_mut().enumerate() {
                    *slot = read_bits(&data, base + c as u64 * bpc as u64, bpc);
                }
                // Before un-blending: a colour key matches stored samples.
                let masked = color_key
                    .as_ref()
                    .map(|r| {
                        comps
                            .iter()
                            .zip(r)
                            .all(|(v, (lo, hi))| *v >= *lo && *v <= *hi)
                    })
                    .unwrap_or(false);
                if let Some((m, alpha)) = &matte {
                    let a = alpha[y * w + x];
                    for ((v, mc), (lo, hi)) in comps.iter_mut().zip(m).zip(&decode) {
                        let t = *v as f64 / max_sample as f64;
                        // A constant component (lo = hi) stays as it is.
                        if hi == lo || a == 0 {
                            *v = (t * 65535.0).round() as u32;
                            continue;
                        }
                        let c = lo + t * (hi - lo);
                        let u = mc + (c - mc) * 255.0 / a as f64;
                        *v = ((u - lo) / (hi - lo) * 65535.0).round().clamp(0.0, 65535.0) as u32;
                    }
                }
                if let Some(a) = premultiplied.and_then(|al| al.get(y * w + x)).copied() {
                    if a != 0 && a != 255 {
                        for v in comps.iter_mut() {
                            *v = (*v as u64 * 255 / a as u64).min(conv_max) as u32;
                        }
                    }
                }
                let rgb = conv.convert(&comps)?;
                let i = (y * w + x) * 4;
                rgba[i] = rgb[0];
                rgba[i + 1] = rgb[1];
                rgba[i + 2] = rgb[2];
                rgba[i + 3] = if masked || paints_nothing { 0 } else { 255 };
            }
        }

        // ---- soft mask / stencil mask → alpha ----------------------
        // §8.9.6.4: when both are present /SMask wins; a JPX alpha
        // channel counts only with /SMaskInData (§7.4.9), 2 meaning
        // the colour is premultiplied by it.
        if let (Some(j), true) = (&jpx, smask_in_data != 0) {
            let alpha = j.alpha.as_ref().expect("checked above");
            for (i, a) in alpha.iter().enumerate() {
                let p = &mut rgba[i * 4..i * 4 + 4];
                p[3] = mul255(p[3], *a);
            }
        } else if self.knockout_shape > 0 && !self.gs.alpha_is_shape && smask_obj.is_some() {
            // §11.6.5.3: without AIS an image's soft mask is opacity,
            // which a knockout shape pass leaves out.
        } else if let Some(sm) = smask_obj.as_ref() {
            // §11.6.5.3: the image and its soft mask are each mapped to
            // the unit square; their sample grids are independent. A
            // mask finer than the image is therefore composited at the
            // mask's resolution — capped at what the page raster shows
            // and at the image limits — with the image's colour samples
            // repeated (nearest) onto that grid.
            // A /Matte mask is applied on the image's grid, where the
            // colour was un-blended with it.
            let (tw, th) = if matte.is_some() {
                (w, h)
            } else {
                self.soft_mask_grid(sm, w, h)?
            };
            if (tw, th) != (w, h) {
                let mut up = vec![0u8; tw * th * 4];
                for y in 0..th {
                    let sy = y * h / th;
                    for x in 0..tw {
                        let sx = x * w / tw;
                        let src = (sy * w + sx) * 4;
                        up[(y * tw + x) * 4..(y * tw + x) * 4 + 4]
                            .copy_from_slice(&rgba[src..src + 4]);
                    }
                }
                let alpha = self.decode_soft_mask(sm, tw, th)?;
                for (i, a) in alpha.iter().enumerate() {
                    up[i * 4 + 3] = mul255(up[i * 4 + 3], *a);
                }
                return Ok(ImageSource {
                    w: tw as u32,
                    h: th as u32,
                    rgba: up,
                });
            }
            let alpha = match matte {
                Some((_, alpha)) => alpha,
                None => self.decode_soft_mask(sm, w, h)?,
            };
            for (i, a) in alpha.iter().enumerate() {
                rgba[i * 4 + 3] = mul255(rgba[i * 4 + 3], *a);
            }
        } else if let Some(Object::Stream {
            dict: md,
            data: mraw,
        }) = &mask_entry
        {
            let (md, mraw) = (md.clone(), mraw.clone());
            let stencil = self.decode_image_source(&md, &mraw, b"Mask", true)?;
            let (sw, sh) = (stencil.w as usize, stencil.h as usize);
            for y in 0..h {
                let sy = y * sh / h;
                for x in 0..w {
                    let sx = x * sw / w;
                    let a = stencil.rgba[(sy * sw + sx) * 4 + 3];
                    let i = (y * w + x) * 4 + 3;
                    rgba[i] = mul255(rgba[i], a);
                }
            }
        }
        Ok(ImageSource {
            w: width,
            h: height,
            rgba,
        })
    }

    /// Run the byte filters that precede `/JPXDecode` (the last entry
    /// of `filters`) and decode the codestream.
    fn decode_jpx_stream(
        &self,
        dict: &Dict,
        raw: &[u8],
        filters: &[Vec<u8>],
        indexed: bool,
    ) -> Result<crate::jpx::JpxImage, Error> {
        let mut pre = dict.clone();
        let n = filters.len() - 1;
        pre.insert(
            b"Filter".to_vec(),
            Object::Array(
                filters[..n]
                    .iter()
                    .map(|f| Object::Name(f.clone()))
                    .collect(),
            ),
        );
        // `/DecodeParms` may be indirect (§7.3.8.2).
        let decode_parms = dict
            .get(b"DecodeParms".as_slice())
            .map(|o| self.doc.deref(o))
            .transpose()?;
        let parms = crate::filter::normalize_decode_parms(decode_parms.as_ref(), filters.len())?;
        pre.insert(
            b"DecodeParms".to_vec(),
            Object::Array(
                parms[..n]
                    .iter()
                    .map(|p| p.clone().map(Object::Dict).unwrap_or(Object::Null))
                    .collect(),
            ),
        );
        let bytes = self.decode_image_data(&pre, raw)?;
        let img = crate::jpx::decode(&bytes, self.limits, indexed, &|n| self.doc.check_decoded(n))?;
        // The decode's output, as for any image (`decode_image_samples`).
        let out = img.samples.len() + img.alpha.as_ref().map_or(0, |a| a.len());
        self.doc.charge_decoded(out.max(raw.len()) as u64)?;
        Ok(img)
    }

    /// An image's (or a soft mask's) decoded samples count against the
    /// operation's `max_total_decoded_bytes`, like every decoded stream
    /// (`Document::decode_stream`): `expected` — the rows the
    /// dictionary describes — is checked before the decode, the bytes
    /// the decode delivered are charged after it. Every decode is paid,
    /// a repeated one again (there is no image cache; the passes of a
    /// DeviceCMYK group decode their images each time).
    fn decode_image_samples(
        &self,
        dict: &Dict,
        raw: &[u8],
        expected: Option<u64>,
    ) -> Result<Vec<u8>, Error> {
        if let Some(n) = expected {
            self.doc.check_decoded(n)?;
        }
        let data = self.decode_image_data(dict, raw)?;
        // The larger of what was read and what was delivered, as
        // `Document::decode_stream` charges.
        self.doc.charge_decoded(data.len().max(raw.len()) as u64)?;
        Ok(data)
    }

    /// The grid an image of `w × h` samples is composited on with its
    /// soft mask: `w × h` unless the mask is finer, in which case the
    /// mask's own size per axis, capped at the device extent of the
    /// image (no more samples than pixels drawn — never fewer than the
    /// image's own) and falling back to `w × h` when the larger grid
    /// would exceed the image limits.
    /// `sm`: the image's /SMask, resolved.
    fn soft_mask_grid(&self, sm: &Object, w: usize, h: usize) -> Result<(usize, usize), Error> {
        let Some((sd, _)) = sm.as_stream() else {
            return Ok((w, h));
        };
        let dim = |k: &[u8]| {
            sd.get(k)
                .and_then(|o| o.as_i64())
                .filter(|v| *v > 0)
                .map(|v| v as usize)
        };
        let (Some(sw), Some(sh)) = (dim(b"Width"), dim(b"Height")) else {
            return Ok((w, h));
        };
        if (sw <= w && sh <= h) || self.extraction_only {
            return Ok((w, h));
        }
        let ts = self.paint_ts()?;
        let dev_w = (ts.sx as f64).hypot(ts.ky as f64).ceil().max(1.0) as usize;
        let dev_h = (ts.kx as f64).hypot(ts.sy as f64).ceil().max(1.0) as usize;
        let tw = sw.min(dev_w).max(w);
        let th = sh.min(dev_h).max(h);
        let fits = tw <= self.limits.max_image_dimension as usize
            && th <= self.limits.max_image_dimension as usize
            && (tw as u64 * th as u64) <= self.limits.max_image_total_samples
            && (tw as u64 * th as u64 * 4) <= self.limits.max_image_bytes;
        Ok(if fits { (tw, th) } else { (w, h) })
    }

    /// Decode an image `/SMask` (§11.6.5.3) into a `w × h` alpha
    /// plane (0–255), nearest-resampled when the mask's own size
    /// differs. The mask must be a one-component image; its `/Matte`
    /// is read by the image (see `matte_samples`).
    /// `sm`: the image's /SMask, resolved.
    /// `decode_image_source` has already turned a null /SMask, and
    /// (recovering) any other non-stream value, into no soft mask.
    fn decode_soft_mask(&mut self, sm: &Object, w: usize, h: usize) -> Result<Vec<u8>, Error> {
        let Some((sd, sraw)) = sm.as_stream() else {
            return Err(Error::Structure("image /SMask is not a stream".into()));
        };
        if let Some(st) = sd.get(b"Subtype".as_slice()).and_then(|o| o.as_name()) {
            if st != b"Image" {
                return Err(Error::Structure(
                    "image /SMask is not an image XObject".into(),
                ));
            }
        }
        // A JPX-encoded soft mask: one 8-bit channel from the codestream.
        let sm_filters = crate::filter::normalize_filters(sd.get(b"Filter".as_slice()))?;
        // An oversized soft mask whose samples are plain bytes (no image
        // filter) is sampled directly at the image's size below — the
        // same nearest-neighbour samples a full decode followed by the
        // resampling would pick — so only the packed data (bounded by
        // `max_image_bytes`) and the `w × h` result are held. Any other
        // oversized mask is refused as before.
        let (sw, sh, direct) = match self.image_dims(sd, b"SMask") {
            Ok((a, b)) => (a as usize, b as usize, false),
            Err(e @ Error::LimitExceeded { .. }) => {
                let plain = sm_filters
                    .iter()
                    .all(|f| !crate::filter::is_image_filter(f));
                match (
                    plain,
                    sd.get(b"Width".as_slice()).and_then(|o| o.as_i64()),
                    sd.get(b"Height".as_slice()).and_then(|o| o.as_i64()),
                ) {
                    (true, Some(a), Some(b))
                        if a > 0
                            && b > 0
                            && w <= self.limits.max_image_dimension as usize
                            && h <= self.limits.max_image_dimension as usize =>
                    {
                        (a as usize, b as usize, true)
                    }
                    _ => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        let jpx = if sm_filters
            .last()
            .map(|f| f == b"JPXDecode")
            .unwrap_or(false)
        {
            let img = self.decode_jpx_stream(sd, sraw, &sm_filters, false)?;
            if img.width as usize != sw || img.height as usize != sh {
                return Err(Error::Structure(format!(
                    "JPX /SMask codestream is {}x{} but the dictionary says {sw}x{sh}",
                    img.width, img.height
                )));
            }
            if img.ncomps != 1 {
                return Err(Error::Structure(format!(
                    "JPX /SMask has {} channels (must be one)",
                    img.ncomps
                )));
            }
            Some(img)
        } else {
            None
        };
        let bpc = match sd
            .get(b"BitsPerComponent".as_slice())
            .and_then(|o| o.as_i64())
        {
            _ if jpx.is_some() => 8,
            Some(b @ (1 | 2 | 4 | 8 | 16)) => b as u32,
            Some(other) => {
                return Err(Error::Unsupported {
                    feature: "image BitsPerComponent",
                    detail: format!("{other} on /SMask"),
                })
            }
            None => {
                return Err(Error::Structure(
                    "image /SMask has no /BitsPerComponent".into(),
                ))
            }
        };
        let cs = match (sd.get(b"ColorSpace".as_slice()), &jpx) {
            (None, Some(_)) => ColorSpace::DeviceGray,
            (cs_obj, _) => {
                let cs_obj = cs_obj
                    .ok_or_else(|| Error::Structure("image /SMask has no /ColorSpace".into()))?;
                ColorSpace::parse(self.doc, cs_obj, &self.resources, self.limits)?
            }
        };
        if cs.ncomps() != 1 {
            return Err(Error::Structure(format!(
                "image /SMask colour space has {} components (must be DeviceGray)",
                cs.ncomps()
            )));
        }
        let decode = if jpx.is_some() {
            vec![(0.0, 1.0)]
        } else {
            self.image_decode_array(sd, 1, &[(0.0, 1.0)])?
        };
        let too_big = || Error::LimitExceeded {
            limit: "max_image_bytes",
            max: self.limits.max_image_bytes,
        };
        let row_bytes = (sw as u64)
            .checked_mul(bpc as u64)
            .map(|bits| bits.div_ceil(8))
            .ok_or_else(too_big)?;
        let need = row_bytes.checked_mul(sh as u64).ok_or_else(too_big)?;
        let data = match jpx {
            Some(img) => img.samples,
            None => self.decode_image_samples(sd, sraw, Some(need))?,
        };
        if (data.len() as u64) < need {
            return Err(Error::Structure(format!(
                "image /SMask data length {} is shorter than {sw}x{sh}@{bpc}bpc",
                data.len()
            )));
        }
        let maxv = ((1u64 << bpc) - 1) as f64;
        let (dmin, dmax) = decode[0];
        if direct {
            let mut out = vec![0u8; w * h];
            for y in 0..h {
                let sy = y as u64 * sh as u64 / h as u64;
                let row_bit = sy * row_bytes * 8;
                for x in 0..w {
                    let sx = x as u64 * sw as u64 / w as u64;
                    let s = read_bits(&data, row_bit + sx * bpc as u64, bpc) as f64;
                    out[y * w + x] = to_u8(dmin + s / maxv * (dmax - dmin));
                }
            }
            return Ok(out);
        }
        let mut plane = vec![0u8; sw * sh];
        for y in 0..sh {
            let row_bit = y as u64 * row_bytes * 8;
            for x in 0..sw {
                let s = read_bits(&data, row_bit + x as u64 * bpc as u64, bpc) as f64;
                let v = dmin + s / maxv * (dmax - dmin);
                plane[y * sw + x] = to_u8(v);
            }
        }
        if sw == w && sh == h {
            return Ok(plane);
        }
        let mut out = vec![0u8; w * h];
        for y in 0..h {
            let sy = y * sh / h;
            for x in 0..w {
                out[y * w + x] = plane[sy * sw + x * sw / w];
            }
        }
        Ok(out)
    }

    /// Decode the image's byte stream — applies `/Filter` chain in
    /// order. `DCTDecode` is handled here (not in the generic stream
    /// decoder) because it produces *pixels*, not bytes; the PDF
    /// dict's Width/Height/ColorSpace are authoritative for the
    /// result's shape, the JPEG's own headers must agree.
    /// Record an image approximation once.
    fn image_approximation(&self, note: String) {
        let mut v = self.image_approximations.borrow_mut();
        if !v.contains(&note) {
            v.push(note);
        }
    }

    /// Recovery rule R4: an image codestream of another size than the
    /// dictionary's, read as rows of the dictionary's size.
    fn recovered_image_size(&self, what: &str, page: (u32, u32), dict: (u32, u32)) {
        self.doc.push_warning(crate::Warning::RecoveryApplied {
            rule: crate::RecoveryRule::ImageSamplesReadAtDictionarySize,
            detail: format!(
                "{what} {}x{}, dictionary {}x{}",
                page.0, page.1, dict.0, dict.1
            ),
        });
        self.image_approximation(format!(
            "{what} is {}x{} but the image dictionary says {}x{}: its samples read as rows of the \
             dictionary's size (recovery)",
            page.0, page.1, dict.0, dict.1
        ));
    }

    fn decode_image_data(&self, dict: &Dict, raw: &[u8]) -> Result<Vec<u8>, Error> {
        let filters = crate::filter::normalize_filters(dict.get(b"Filter".as_slice()))?;
        if filters.is_empty() {
            return Ok(raw.to_vec());
        }
        if filters.len() > self.limits.max_filter_chain {
            return Err(Error::LimitExceeded {
                limit: "max_filter_chain",
                max: self.limits.max_filter_chain as u64,
            });
        }
        // `/DecodeParms` may be indirect (§7.3.8.2).
        let decode_parms = dict
            .get(b"DecodeParms".as_slice())
            .map(|o| self.doc.deref(o))
            .transpose()?;
        let parms = crate::filter::normalize_decode_parms(decode_parms.as_ref(), filters.len())?;
        let mut buf = raw.to_vec();
        let last = filters.len() - 1;
        for (i, fname) in filters.iter().enumerate() {
            let parm = parms.get(i).and_then(|o| o.as_ref());
            let name = fname.as_slice();
            // An image filter yields samples, so nothing can follow it
            // (§7.4: the byte filters come first in the chain).
            if crate::filter::is_image_filter(name) && i != last {
                return Err(Error::Structure(format!(
                    "/{} must be the last filter of an image (followed by /{})",
                    String::from_utf8_lossy(name),
                    String::from_utf8_lossy(&filters[i + 1])
                )));
            }
            buf = match name {
                b"DCTDecode" | b"DCT" => self.dct_decode(&buf, parm, dict)?,
                b"JBIG2Decode" => {
                    let (w, h) = image_dims_u32(dict)?;
                    let globals = match parm.and_then(|p| p.get(b"JBIG2Globals".as_slice())) {
                        None | Some(Object::Null) => None,
                        Some(g) => {
                            let g = self.doc.deref(g)?;
                            let (gd, graw) = g.as_stream().ok_or_else(|| {
                                Error::Structure("/JBIG2Globals is not a stream".into())
                            })?;
                            Some(self.doc.decode_stream(gd, graw)?)
                        }
                    };
                    if self.doc.recovery_mode() {
                        let (rows, page) = crate::bilevel::jbig2_decode_recovering(
                            &buf,
                            globals.as_deref(),
                            w,
                            h,
                            self.limits,
                        )?;
                        if let Some(page) = page {
                            self.recovered_image_size("JBIG2 page", page, (w, h));
                        }
                        rows
                    } else {
                        crate::bilevel::jbig2_decode(&buf, globals.as_deref(), w, h, self.limits)?
                    }
                }
                b"CCITTFaxDecode" | b"CCF" => {
                    let (w, h) = image_dims_u32(dict)?;
                    crate::bilevel::ccitt_decode(&buf, parm, w, h, self.limits)?
                }
                b"JPXDecode" => {
                    // Image colour data is decoded by `decode_image_source`
                    // (which needs the codestream's channel layout); a
                    // JPX-encoded /SMask or /Mask stream lands here.
                    return Err(Error::Unsupported {
                        feature: "image stream filter",
                        detail: "/JPXDecode on a soft-mask or stencil stream".into(),
                    });
                }
                // Byte filters (Flate, LZW, ASCII85, ASCIIHex, RunLength)
                // and their predictors share the stream decoder.
                _ => {
                    let mut warnings = Vec::new();
                    let out = crate::filter::apply_one_filter_with(
                        name,
                        parm,
                        &buf,
                        self.limits,
                        &mut warnings,
                        self.doc.recovery_mode(),
                    )?;
                    for w in warnings {
                        self.doc.push_warning(w);
                    }
                    out
                }
            };
            if buf.len() as u64 > self.limits.max_image_bytes {
                return Err(Error::LimitExceeded {
                    limit: "max_image_bytes",
                    max: self.limits.max_image_bytes,
                });
            }
        }
        Ok(buf)
    }

    /// JPEG via `jpeg-decoder`. Returns raw 8-bit samples in the
    /// decoder's component order (grayscale or RGB). Whether a
    /// three-component image is YCbCr-coded is decided by
    /// `remove_image::jpeg_three_component_ycbcr` (the Adobe APP14
    /// byte, then `/ColorTransform`, then 'R', 'G', 'B' identifiers),
    /// not by the decoder's own guess; other images are left to the
    /// decoder. The output format is verified against `/ColorSpace`
    /// afterwards.
    fn dct_decode(&self, data: &[u8], parms: Option<&Dict>, dict: &Dict) -> Result<Vec<u8>, Error> {
        let dict_dims = image_dims_u32(dict)?;
        // DecodeParms for DCTDecode: only /ColorTransform is defined.
        let mut pdf_ct = None;
        if let Some(p) = parms {
            match p.get(b"ColorTransform".as_slice()) {
                None | Some(Object::Null) => {}
                Some(o) => {
                    let v = o.as_i64().ok_or_else(|| {
                        Error::Structure("/ColorTransform is not an integer".into())
                    })?;
                    if v != 0 && v != 1 {
                        return Err(Error::Unsupported {
                            feature: "DCTDecode /ColorTransform",
                            detail: format!("{v} (only 0 or 1 defined)"),
                        });
                    }
                    pdf_ct = Some(v);
                }
            }
        }
        let mut dec = jpeg_decoder::Decoder::new(data);
        dec.set_max_decoding_buffer_size(self.limits.max_image_bytes as usize);
        // Read the header up front so a malformed JPEG fails before
        // the decoder allocates its frame buffers.
        dec.read_info()
            .map_err(|e| Error::Parse(format!("DCTDecode (JPEG) header: {e}")))?;
        // Before anything is allocated: the frame must be the image the
        // dictionary describes (its size was checked against the limits,
        // or chosen for a reduced decode), and what the decoder holds
        // while decoding must fit `max_image_bytes` — a progressive frame
        // keeps every DCT coefficient of the *full* image (2 bytes each)
        // until the end, whatever the output scale.
        let info = dec
            .info()
            .ok_or_else(|| Error::Parse("DCTDecode (JPEG) header: no frame".into()))?;
        let frame = (info.width as u32, info.height as u32);
        if info.pixel_format == jpeg_decoder::PixelFormat::RGB24 {
            // A marker walk that does not complete (bytes between
            // markers the decoder skips included) leaves the decoder to
            // decide, as before.
            let m = crate::remove_image::scan_jpeg_markers(data);
            if !m.truncated && !m.conflicting_app14 {
                match crate::remove_image::jpeg_three_component_ycbcr(&m, pdf_ct) {
                    Some(true) => dec.set_color_transform(jpeg_decoder::ColorTransform::YCbCr),
                    // `RGB`, not `None`: the components interleaved,
                    // upsampled when subsampled.
                    Some(false) => dec.set_color_transform(jpeg_decoder::ColorTransform::RGB),
                    None => {}
                }
            }
        }
        // Recovery rule R4: a frame of another size, decoded at its own
        // size (within the limits) and read as rows of the dictionary's
        // size. Not with a reduced decode, which is sized from the
        // dictionary.
        let recovering =
            frame != dict_dims && self.doc.recovery_mode() && self.dct_target.get().is_none();
        if frame != dict_dims && !recovering {
            return Err(Error::Structure(format!(
                "JPEG frame is {}x{} but the image dictionary says {}x{}",
                info.width, info.height, dict_dims.0, dict_dims.1
            )));
        }
        let comps: u64 = match info.pixel_format {
            jpeg_decoder::PixelFormat::L8 => 1,
            jpeg_decoder::PixelFormat::L16 => 2,
            jpeg_decoder::PixelFormat::RGB24 => 3,
            jpeg_decoder::PixelFormat::CMYK32 => 4,
        };
        // The bytes of the dictionary's image when the frame is read as
        // its rows (R4), once the frame was checked to fit the limits.
        let mut need = 0;
        if recovering {
            // Only an 8-bit DCT frame (baseline, extended or progressive)
            // is read in another size: lossless frames and other
            // precisions decode to other sample layouts and buffers.
            let geometry = jpeg_frame_geometry(data).filter(|g| {
                g.precision == 8
                    && info.coding_process != jpeg_decoder::CodingProcess::Lossless
                    && g.components as u64 == comps
            });
            let Some(g) = geometry else {
                return Err(Error::Structure(format!(
                    "JPEG frame is {}x{} but the image dictionary says {}x{} (and the frame is \
                     not an 8-bit DCT frame)",
                    frame.0, frame.1, dict_dims.0, dict_dims.1
                )));
            };
            // The frame is not the dictionary's image, so the limits the
            // dictionary was checked against do not bound it: check it
            // here, before the decoder allocates anything. Each
            // component's plane is at most the frame padded to whole MCUs
            // (8 × the largest sampling factor on each axis). Buffers of
            // a fixed size (metadata segments) are as in strict mode.
            if frame.0 > self.limits.max_image_dimension
                || frame.1 > self.limits.max_image_dimension
            {
                return Err(Error::LimitExceeded {
                    limit: "max_image_dimension",
                    max: self.limits.max_image_dimension as u64,
                });
            }
            if frame.0 as u64 * frame.1 as u64 > self.limits.max_image_total_samples {
                return Err(Error::LimitExceeded {
                    limit: "max_image_total_samples",
                    max: self.limits.max_image_total_samples,
                });
            }
            let padded = |v: u32, f: u8| {
                let mcu = 8 * u64::from(f.max(1));
                u64::from(v).div_ceil(mcu) * mcu
            };
            // Live together while decoding (jpeg-decoder 0.3): the planes,
            // a progressive frame's coefficients (2 bytes a sample), the
            // coefficient rows in flight between its decoder and worker
            // threads, a colour-conversion line per MCU row, and the
            // output. 5 × planes covers the first three for every
            // process and sampling (a frame thinner than one MCU row has
            // coefficient rows of twice its padded plane).
            let (pw, ph) = (padded(frame.0, g.max_h), padded(frame.1, g.max_v));
            let line = pw.checked_mul(8 * u64::from(g.max_v.max(1)));
            let frame_bytes = pw
                .checked_mul(ph)
                .and_then(|n| n.checked_mul(5 * comps))
                .and_then(|n| n.checked_add(frame.0 as u64 * frame.1 as u64 * comps))
                .and_then(|n| n.checked_add(line?.checked_mul(comps)?));
            if frame_bytes.is_none_or(|n| n > self.limits.max_image_bytes) {
                return Err(Error::LimitExceeded {
                    limit: "max_image_bytes",
                    max: self.limits.max_image_bytes,
                });
            }
            // The samples are read as the dictionary's image only when
            // they have its layout: 8 bits, and the components its colour
            // space (or a mask's one) has. Soft masks do not check this
            // after decoding, so it is checked here.
            let is_mask = dict
                .get(b"ImageMask".as_slice())
                .or_else(|| dict.get(b"IM".as_slice()))
                .and_then(|o| o.as_bool())
                == Some(true);
            let want = match dict.get(b"ColorSpace".as_slice()) {
                _ if is_mask => 1,
                None => 1,
                Some(cs) => {
                    ColorSpace::parse(self.doc, cs, &self.resources, self.limits)?.ncomps() as u64
                }
            };
            let bpc = dict
                .get(b"BitsPerComponent".as_slice())
                .and_then(|o| o.as_i64());
            if comps != want || bpc.is_some_and(|b| b != 8) {
                return Err(Error::Structure(format!(
                    "JPEG frame is {}x{} but the image dictionary says {}x{} (and its samples \
                     are not laid out as the dictionary's)",
                    frame.0, frame.1, dict_dims.0, dict_dims.1
                )));
            }
            let samples = u64::from(dict_dims.0) * u64::from(dict_dims.1);
            need = match samples.checked_mul(comps) {
                Some(n) if n <= u64::from(frame.0) * u64::from(frame.1) * comps => n,
                _ => {
                    return Err(Error::Structure(format!(
                        "JPEG frame is {}x{} but the image dictionary says {}x{} (too few samples \
                         for the dictionary's size)",
                        frame.0, frame.1, dict_dims.0, dict_dims.1
                    )))
                }
            };
        }
        let blocks = (info.width as u64).div_ceil(8) * (info.height as u64).div_ceil(8);
        let held = if info.coding_process == jpeg_decoder::CodingProcess::DctProgressive {
            blocks * 64 * 2 * comps
        } else {
            0
        };
        if held > self.limits.max_image_bytes {
            return Err(Error::LimitExceeded {
                limit: "max_image_bytes",
                max: self.limits.max_image_bytes,
            });
        }
        if let Some((tw, th)) = self.dct_target.get() {
            dec.scale(tw, th)
                .map_err(|e| Error::Parse(format!("DCTDecode (JPEG) scaling: {e}")))?;
        }
        let mut pixels = dec
            .decode()
            .map_err(|e| Error::Parse(format!("DCTDecode (JPEG) failed: {e}")))?;
        // `jpeg-decoder` hands back four-component data *inverted*
        // (255 − value), as a viewer of Adobe "Inverted CMYK" JPEGs
        // would want. PDF semantics are the stored sample values with
        // the dictionary's `/Decode` applied (Photoshop-produced files
        // carry `/Decode [1 0 1 0 1 0 1 0]` for exactly this reason),
        // so undo the decoder's inversion.
        if dec.info().map(|i| i.pixel_format) == Some(jpeg_decoder::PixelFormat::CMYK32) {
            for b in &mut pixels {
                *b = 255 - *b;
            }
        }
        if recovering {
            if (pixels.len() as u64) < need {
                return Err(Error::Parse(format!(
                    "DCTDecode (JPEG): {} bytes decoded, {need} expected",
                    pixels.len()
                )));
            }
            pixels.truncate(need as usize);
            self.recovered_image_size("JPEG frame", frame, dict_dims);
        }
        Ok(pixels)
    }

    /// The image's `/Decode` array; `default` is the colour space's
    /// per-component default (§8.9.5.2 Table 90).
    fn image_decode_array(
        &self,
        dict: &Dict,
        ncomps: usize,
        default: &[(f64, f64)],
    ) -> Result<Vec<(f64, f64)>, Error> {
        match dict.get(b"Decode".as_slice()) {
            None | Some(Object::Null) => Ok(default.to_vec()),
            Some(o) => {
                let o = self.doc.deref(o)?;
                let arr = o
                    .as_array()
                    .ok_or_else(|| Error::Structure("/Decode is not an array".into()))?;
                if arr.len() != ncomps * 2 {
                    return Err(Error::Structure(format!(
                        "/Decode has {} entries, expected {}",
                        arr.len(),
                        ncomps * 2
                    )));
                }
                let mut out = Vec::with_capacity(ncomps);
                for pair in arr.as_chunks::<2>().0 {
                    let lo = pair[0].as_number().ok_or_else(|| {
                        Error::Structure("/Decode entries must be numbers".into())
                    })?;
                    let hi = pair[1].as_number().ok_or_else(|| {
                        Error::Structure("/Decode entries must be numbers".into())
                    })?;
                    if !(lo.is_finite() && hi.is_finite()) {
                        return Err(Error::Structure("/Decode entries must be finite".into()));
                    }
                    out.push((lo, hi));
                }
                Ok(out)
            }
        }
    }

    /// Composite a decoded image (straight RGBA) into the current
    /// pixmap. The CTM maps the unit square of user space to the
    /// destination; each covered device pixel is inverse-mapped to the
    /// source. Magnified images sample nearest-neighbour (as before —
    /// `/Interpolate` is a hint the spec lets us ignore); minified ones
    /// average a `k × k` grid of sub-samples per device pixel so that
    /// down-scaled photos and the image's own edges are area-weighted
    /// rather than aliased. The clip mask's coverage, the image alpha
    /// and `ca` multiply into one source alpha, then the pixel is
    /// composited with the active blend mode via [`composite_px`].
    fn composite_image(&mut self, src: &ImageSource) -> Result<(), Error> {
        let ts = self.paint_ts()?;
        let Some(inv) = ts.invert() else {
            return Err(Error::Unsupported {
                feature: "image transform",
                detail: "CTM is not invertible".into(),
            });
        };
        let (w, h) = (src.w as usize, src.h as usize);
        // Bounding box of the unit square under `ts`.
        let corners = [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
        let mut minx = f32::INFINITY;
        let mut miny = f32::INFINITY;
        let mut maxx = f32::NEG_INFINITY;
        let mut maxy = f32::NEG_INFINITY;
        for (x, y) in corners {
            let mut p = tiny_skia::Point { x, y };
            ts.map_point(&mut p);
            minx = minx.min(p.x);
            miny = miny.min(p.y);
            maxx = maxx.max(p.x);
            maxy = maxy.max(p.y);
        }
        let (pw, ph) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let x0 = minx.floor().max(0.0) as i32;
        let y0 = miny.floor().max(0.0) as i32;
        let x1 = maxx.ceil().min(pw as f32) as i32;
        let y1 = maxy.ceil().min(ph as f32) as i32;
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        // Device-pixel length of the image's unit edges → source
        // samples per device pixel → sub-sample grid size.
        let ex = (ts.sx * ts.sx + ts.ky * ts.ky).sqrt().max(1e-6);
        let ey = (ts.kx * ts.kx + ts.sy * ts.sy).sqrt().max(1e-6);
        let density = (w as f32 / ex).max(h as f32 / ey);
        let k = if density.is_finite() {
            (density.ceil() as usize).clamp(1, 4)
        } else {
            1
        };
        let kk = (k * k) as f64;
        let fill_alpha = clamp01(self.gs.fill_alpha);
        let bm = self.gs.blend_mode;
        // A minified image without rotation or skew is area-averaged
        // exactly: each device pixel is the mean of the source samples
        // its footprint covers, weighted by the covered fraction, so
        // fine patterns (dithered scans, halftones) do not alias. Up to
        // MAX_AREA_DENSITY samples per pixel and axis, which bounds the
        // work per device pixel; denser images keep the k × k grid.
        if ts.kx == 0.0 && ts.ky == 0.0 && density > 1.0 && density <= MAX_AREA_DENSITY {
            let cols = footprints(x0, x1, inv.sx, inv.tx, w, false);
            let rows = footprints(y0, y1, inv.sy, inv.ty, h, true);
            let clip = self.gs.clip.take();
            for (py, (sy0, wys)) in (y0..y1).zip(&rows) {
                for (px, (sx0, wxs)) in (x0..x1).zip(&cols) {
                    let coverage = match &clip {
                        Some(mask) => {
                            let idx = (py as u64 * mask.width() as u64 + px as u64) as usize;
                            mask.data().get(idx).copied().unwrap_or(0) as f64 / 255.0
                        }
                        None => 1.0,
                    };
                    if coverage <= 0.0 {
                        continue;
                    }
                    let (mut sr, mut sg, mut sb, mut sa) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
                    for (j, wy) in wys.iter().enumerate() {
                        let row = (sy0 + j) * w;
                        for (i, wx) in wxs.iter().enumerate() {
                            let si = (row + sx0 + i) * 4;
                            let a = src.rgba[si + 3] as f64 / 255.0 * wx * wy;
                            if a == 0.0 {
                                continue;
                            }
                            sr += src.rgba[si] as f64 / 255.0 * a;
                            sg += src.rgba[si + 1] as f64 / 255.0 * a;
                            sb += src.rgba[si + 2] as f64 / 255.0 * a;
                            sa += a;
                        }
                    }
                    if sa <= 0.0 {
                        continue;
                    }
                    let rgb = [sr / sa, sg / sa, sb / sa];
                    let alpha = sa.min(1.0) * fill_alpha * coverage;
                    let i = (py as u64 * pw as u64 + px as u64) as usize * 4;
                    let buf = self.pixmap.data_mut();
                    composite_px(&mut buf[i..i + 4], rgb, alpha, bm);
                }
            }
            self.gs.clip = clip;
            return Ok(());
        }
        let clip = self.gs.clip.take();
        for py in y0..y1 {
            for px in x0..x1 {
                let coverage = match &clip {
                    Some(mask) => {
                        let idx = (py as u64 * mask.width() as u64 + px as u64) as usize;
                        mask.data().get(idx).copied().unwrap_or(0) as f64 / 255.0
                    }
                    None => 1.0,
                };
                if coverage <= 0.0 {
                    continue;
                }
                // Accumulate premultiplied sub-samples; sub-samples
                // that fall outside the image count as transparent.
                let (mut sr, mut sg, mut sb, mut sa) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
                for j in 0..k {
                    for i in 0..k {
                        let mut up = tiny_skia::Point {
                            x: px as f32 + (i as f32 + 0.5) / k as f32,
                            y: py as f32 + (j as f32 + 0.5) / k as f32,
                        };
                        inv.map_point(&mut up);
                        // Image space (§8.9.4): sample (0,0) is the
                        // top-left and sits at user-space (0,1).
                        let sx = (up.x * w as f32).floor();
                        let sy = ((1.0 - up.y) * h as f32).floor();
                        if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
                            continue;
                        }
                        let si = (sy as usize * w + sx as usize) * 4;
                        let a = src.rgba[si + 3] as f64 / 255.0;
                        if a == 0.0 {
                            continue;
                        }
                        sr += src.rgba[si] as f64 / 255.0 * a;
                        sg += src.rgba[si + 1] as f64 / 255.0 * a;
                        sb += src.rgba[si + 2] as f64 / 255.0 * a;
                        sa += a;
                    }
                }
                if sa <= 0.0 {
                    continue;
                }
                let rgb = [sr / sa, sg / sa, sb / sa];
                let alpha = (sa / kk) * fill_alpha * coverage;
                let i = (py as u64 * pw as u64 + px as u64) as usize * 4;
                let buf = self.pixmap.data_mut();
                composite_px(&mut buf[i..i + 4], rgb, alpha, bm);
            }
        }
        self.gs.clip = clip;
        Ok(())
    }

    /// `sh name` (§8.7.4.2): paint the shading over the current clip
    /// region, in current user space. `/Background` is ignored for
    /// `sh` (it applies to pattern use only); `/BBox` clips.
    fn paint_shading_op(&mut self, name: &Name) -> Result<(), Error> {
        if self.extraction_only || self.hidden > 0 {
            return Ok(());
        }
        let obj = self.resource("Shading", name)?.ok_or_else(|| {
            Error::Structure(format!(
                "/Shading /{} is not defined in the current resources",
                show_name(name)
            ))
        })?;
        let sh = parse_shading(
            self.doc,
            &obj,
            &self.resources,
            self.limits,
            self.paint_target,
        )?;
        if let Some(a) = &sh.approximation {
            if !self.color_approximations.contains(a) {
                self.color_approximations.push(a.clone());
            }
        }
        let ctm = self.gs.ctm;
        self.paint_shading(&sh, &ctm, None, false)
    }

    /// Resolve `/Pattern name` in the current resources as a shading
    /// pattern (`/PatternType 2`). Tiling patterns (`/PatternType 1`)
    /// need their cell content tiled across the fill — not
    /// implemented, refused.
    /// Resolve `/Pattern name` (§8.7.3): a shading pattern, or a tiling
    /// pattern whose uncoloured variant takes its colour from `comps`
    /// through the base space of `space`.
    fn load_pattern(
        &mut self,
        name: &[u8],
        space: &ColorSpace,
        comps: &[f64],
    ) -> Result<Rc<PatternPaint>, Error> {
        let entry = self.resource_entry("Pattern", name)?.ok_or_else(|| {
            Error::Structure(format!(
                "/Pattern /{} is not defined in the current resources",
                show_name(name)
            ))
        })?;
        let entry_ref = entry.as_ref();
        let obj = deref_cached(self.doc, &mut self.xobjects, &entry)?;
        let dict = obj
            .as_dict_like()
            .ok_or_else(|| Error::Structure("pattern is not a dictionary".into()))?;
        let matrix = match dict.get(b"Matrix".as_slice()) {
            None | Some(Object::Null) => Matrix::IDENTITY,
            Some(o) => {
                let o = self.doc.deref(o)?;
                matrix_from_array(&o).ok_or_else(|| {
                    Error::Structure("pattern /Matrix is not a 6-number array".into())
                })?
            }
        };
        if !matrix.is_finite() {
            return Err(Error::Structure(
                "pattern /Matrix has non-finite values".into(),
            ));
        }
        match dict.get(b"PatternType".as_slice()).and_then(|o| o.as_i64()) {
            Some(2) => {}
            Some(1) => {
                return Ok(Rc::new(PatternPaint::Tiling(Rc::new(
                    self.load_tiling_pattern(name, &obj, matrix, space, comps, entry_ref)?,
                ))))
            }
            other => {
                return Err(Error::Structure(format!(
                    "/Pattern /{} has /PatternType {other:?}",
                    show_name(name)
                )))
            }
        }
        if dict.contains_key(b"ExtGState".as_slice()) {
            return Err(Error::Unsupported {
                feature: "shading pattern /ExtGState",
                detail: "a graphics-state override on a shading pattern is not implemented".into(),
            });
        }
        let sh_obj = dict
            .get(b"Shading".as_slice())
            .ok_or_else(|| Error::Structure("shading pattern has no /Shading".into()))?;
        let shading = parse_shading(
            self.doc,
            sh_obj,
            &self.resources,
            self.limits,
            self.paint_target,
        )?;
        if !self.extraction_only {
            if let Some(a) = &shading.approximation {
                if !self.color_approximations.contains(a) {
                    self.color_approximations.push(a.clone());
                }
            }
        }
        Ok(Rc::new(PatternPaint::Shading(Rc::new(ShadingPattern {
            shading: Rc::new(shading),
            matrix,
            target: self.paint_target,
        }))))
    }

    /// `/PatternType 1` (Table 75): `/PaintType` 1 coloured / 2
    /// uncoloured, `/TilingType` 1–3 (spacing hints — the cells are
    /// placed exactly either way), `/BBox`, `/XStep`/`/YStep`
    /// (non-zero; the sign is irrelevant since tiles extend both ways),
    /// `/Resources`. The stream is kept and parsed when painted.
    fn load_tiling_pattern(
        &mut self,
        name: &[u8],
        obj: &Object,
        matrix: Matrix,
        space: &ColorSpace,
        comps: &[f64],
        entry_ref: Option<IndirectRef>,
    ) -> Result<TilingPattern, Error> {
        let (pdict, raw) = obj.as_stream().ok_or_else(|| {
            Error::Structure(format!(
                "tiling pattern /{} is not a stream",
                show_name(name)
            ))
        })?;
        let mut under_src = None;
        let under = match pdict.get(b"PaintType".as_slice()).and_then(|o| o.as_i64()) {
            Some(1) => None,
            Some(2) => {
                let base = match space {
                    ColorSpace::Pattern { base: Some(b) } => b.clone(),
                    _ => {
                        return Err(Error::Structure(format!(
                            "uncoloured tiling pattern /{} needs a [/Pattern base] colour space",
                            show_name(name)
                        )))
                    }
                };
                if comps.len() != base.ncomps() {
                    return Err(Error::Parse(format!(
                        "uncoloured pattern /{} expects {} colour component(s) before the name, got {}",
                        show_name(name),
                        base.ncomps(),
                        comps.len()
                    )));
                }
                let c = self.paint_color(&base, comps)?;
                under_src = Some((base, comps.to_vec()));
                Some(c)
            }
            other => {
                return Err(Error::Structure(format!(
                    "tiling pattern /{} has /PaintType {other:?} (must be 1 or 2)",
                    show_name(name)
                )))
            }
        };
        match pdict.get(b"TilingType".as_slice()).and_then(|o| o.as_i64()) {
            None | Some(1..=3) => {}
            Some(other) => {
                return Err(Error::Structure(format!(
                    "tiling pattern /{} has /TilingType {other} (must be 1, 2 or 3)",
                    show_name(name)
                )))
            }
        }
        let bbox_obj = pdict
            .get(b"BBox".as_slice())
            .ok_or_else(|| Error::Structure("tiling pattern has no /BBox".into()))?;
        let bbox_obj = self.doc.deref(bbox_obj)?;
        let b = crate::page::Rect::from_object(&bbox_obj).ok_or_else(|| {
            Error::Structure("tiling pattern /BBox is not a 4-number rectangle".into())
        })?;
        if !rect_is_finite(&b) {
            return Err(Error::Structure(
                "tiling pattern /BBox has non-finite values".into(),
            ));
        }
        let bbox = crate::page::Rect {
            llx: b.llx.min(b.urx),
            lly: b.lly.min(b.ury),
            urx: b.llx.max(b.urx),
            ury: b.lly.max(b.ury),
        };
        let step = |key: &[u8]| -> Result<f64, Error> {
            let v = pdict.get(key).and_then(|o| o.as_number()).ok_or_else(|| {
                Error::Structure(format!(
                    "tiling pattern /{} is missing or not a number",
                    String::from_utf8_lossy(key)
                ))
            })?;
            if !v.is_finite() || v == 0.0 {
                return Err(Error::Structure(format!(
                    "tiling pattern /{} must be a non-zero finite number",
                    String::from_utf8_lossy(key)
                )));
            }
            Ok(v.abs())
        };
        let xstep = step(b"XStep")?;
        let ystep = step(b"YStep")?;
        let resources = match pdict.get(b"Resources".as_slice()) {
            None | Some(Object::Null) => Object::Dict(Dict::new()),
            Some(r) => self.doc.deref(r)?,
        };
        Ok(TilingPattern {
            dict: pdict.clone(),
            raw: raw.to_vec(),
            matrix,
            bbox,
            xstep,
            ystep,
            under,
            under_src,
            target: self.paint_target,
            resources,
            entry_ref,
        })
    }

    /// Fill `path` with `pat`: the path (under the current clip)
    /// becomes the pattern's coverage mask; a shading is drawn in
    /// pattern space (`/Matrix` × the parent stream's base CTM —
    /// §8.7.3.1) with `/Background` where its geometry leaves the path
    /// unpainted (§8.7.4.3); a tiling pattern's cells are stamped
    /// across it.
    fn fill_path_with_pattern(
        &mut self,
        pat: Rc<PatternPaint>,
        path: &tiny_skia::Path,
        rule: FillRule,
        ts: Transform,
    ) -> Result<(), Error> {
        self.check_pattern_target(&pat)?;
        if device_extent(path, ts, self.pixmap.width(), self.pixmap.height(), false)?
            == Extent::Outside
        {
            return Ok(());
        }
        let mask = match &self.gs.clip {
            Some(m) => {
                let mut m = m.mask.clone();
                m.intersect_path(path, rule, true, ts);
                m
            }
            None => {
                let mut m = Mask::new(self.pixmap.width(), self.pixmap.height())
                    .ok_or_else(|| Error::Structure("clip mask allocation failed".into()))?;
                m.fill_path(path, rule, true, ts);
                m
            }
        };
        self.paint_pattern_under_mask(&pat, mask)
    }

    /// Stroke `path` with the stroke pattern: the stroke outline is
    /// computed in user space (so line width, joins and dashes are in
    /// user units, §8.4.3) and filled with the pattern.
    fn stroke_path_with_pattern(
        &mut self,
        path: &tiny_skia::Path,
        stroke: &Stroke,
        ts: Transform,
    ) -> Result<(), Error> {
        let Some(pat) = self.gs.stroke_pattern.clone() else {
            return Ok(());
        };
        let (outline, ts) = if stroke.width == 0.0 {
            // A line of width 0 is one device pixel wide (§8.4.3.2): its
            // one-pixel outline in device space, mapped to the target.
            let Some((device_path, one)) = self.device_hairline(path, stroke, ts)? else {
                return Ok(());
            };
            let Some(outline) = device_path.stroke(&one, 1.0) else {
                return Ok(());
            };
            (outline, self.device_to_target)
        } else {
            let stroke =
                &bounded_stroke(stroke, ts, path, self.pixmap.width(), self.pixmap.height())?;
            let scale = (ts.sx * ts.sy - ts.kx * ts.ky).abs().sqrt().max(0.01);
            let Some(outline) = path.stroke(stroke, scale) else {
                return Ok(());
            };
            (outline, ts)
        };
        // The outline is filled through the pattern at the stroking
        // alpha (/CA), not the nonstroking one the fill takes.
        let fill_alpha = std::mem::replace(&mut self.gs.fill_alpha, self.gs.stroke_alpha);
        let r = self.fill_path_with_pattern(pat, &outline, FillRule::Winding, ts);
        self.gs.fill_alpha = fill_alpha;
        r
    }

    /// Paint `pat` wherever `mask` has coverage (the mask already
    /// includes the clip).
    fn paint_pattern_under_mask(&mut self, pat: &PatternPaint, mask: Mask) -> Result<(), Error> {
        self.check_pattern_target(pat)?;
        match pat {
            PatternPaint::Shading(sp) => {
                let to_page = sp.matrix.concat(self.pattern_base);
                let shading = sp.shading.clone();
                let mask = self.mask_budget().wrap(mask)?;
                let saved = self.gs.clip.replace(mask);
                let r = self.paint_shading(&shading, &to_page, None, true);
                self.gs.clip = saved;
                r
            }
            PatternPaint::Tiling(tp) => self.paint_tiling(tp.clone(), mask),
        }
    }

    /// Paint tiling pattern `tp` under `mask`. Pattern space maps to
    /// the page through `/Matrix` × `pattern_base` (§8.7.3.1); tile
    /// (i, j) is the cell translated by (i·XStep, j·YStep) in pattern
    /// space, clipped to `/BBox`, and only the tiles that can touch the
    /// mask's device bounds are considered. Two strategies, one result:
    /// a fill with at most [`DIRECT_TILES`] cells executes the cell
    /// content once per tile; a denser one renders one step of the
    /// tiling into its periodic texture and integrates it into each
    /// device pixel (`paint_tiles_texture`) — unless that would execute
    /// more cells than tiles, or the texture would be too large. Every
    /// cell execution counts against `max_pattern_tiles`. The fill
    /// alpha and blend mode apply once to the textured result, as for a
    /// transparency group.
    fn paint_tiling(&mut self, tp: Rc<TilingPattern>, mask: Mask) -> Result<(), Error> {
        if self.pattern_depth >= MAX_PATTERN_DEPTH {
            return Err(Error::LimitExceeded {
                limit: "tiling pattern nesting depth",
                max: MAX_PATTERN_DEPTH as u64,
            });
        }
        if let Some(r) = tp.entry_ref {
            if self.pattern_stack.contains(&r) {
                return Err(Error::CycleDetected {
                    context: "tiling pattern cell painting with its own pattern",
                });
            }
        }
        let Some(dev) = mask_bounds(&mask) else {
            return Ok(());
        };
        let to_page = tp.matrix.concat(self.pattern_base);
        if !to_page.is_finite() {
            return Err(Error::Structure(
                "tiling pattern matrix is not finite".into(),
            ));
        }
        let pat_ts = Transform::from_row(
            to_page.a as f32,
            to_page.b as f32,
            to_page.c as f32,
            to_page.d as f32,
            to_page.e as f32,
            to_page.f as f32,
        )
        .post_concat(self.user_to_pix);
        let Some(inv) = pat_ts.invert() else {
            return Err(Error::Unsupported {
                feature: "singular CTM (determinant 0)",
                detail: "tiling pattern under a degenerate transform is not supported".into(),
            });
        };
        // Pattern-space bounds of the device box to cover.
        let (mut px0, mut py0, mut px1, mut py1) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for (x, y) in [
            (dev.0, dev.1),
            (dev.2 + 1, dev.1),
            (dev.0, dev.3 + 1),
            (dev.2 + 1, dev.3 + 1),
        ] {
            let mut p = tiny_skia::Point {
                x: x as f32,
                y: y as f32,
            };
            inv.map_point(&mut p);
            px0 = px0.min(p.x);
            py0 = py0.min(p.y);
            px1 = px1.max(p.x);
            py1 = py1.max(p.y);
        }
        if !(px0.is_finite() && py0.is_finite() && px1.is_finite() && py1.is_finite()) {
            return Err(Error::Structure(
                "tiling pattern transform overflows pattern space".into(),
            ));
        }
        // Cell (i, j) covers [i·xstep + llx, i·xstep + urx] × […]: it
        // reaches the box iff i·xstep + urx ≥ px0 and i·xstep + llx ≤ px1
        // (touching counts, so no sliver is dropped to rounding).
        let bb = tp.bbox;
        let i0 = ((px0 as f64 - bb.urx) / tp.xstep).ceil();
        let i1 = ((px1 as f64 - bb.llx) / tp.xstep).floor();
        let j0 = ((py0 as f64 - bb.ury) / tp.ystep).ceil();
        let j1 = ((py1 as f64 - bb.lly) / tp.ystep).floor();
        let tiles = (i1 - i0 + 1.0).max(0.0) * (j1 - j0 + 1.0).max(0.0);
        if !tiles.is_finite() || tiles > u64::MAX as f64 / 4.0 {
            return Err(Error::Structure(
                "tiling pattern tile count overflows".into(),
            ));
        }
        let cell_w = (pat_ts.sx * tp.xstep as f32).hypot(pat_ts.ky * tp.xstep as f32);
        let cell_h = (pat_ts.kx * tp.ystep as f32).hypot(pat_ts.sy * tp.ystep as f32);
        // The periodic texture holds one step of the tiling: the cell and
        // every earlier neighbour whose /BBox reaches into it (tiles that
        // overlap, §8.7.3.1). It costs that many cell executions, counted
        // as tiles; it is used when there are more tiles than DIRECT_TILES
        // and it executes fewer cells than the tiles it replaces.
        // Overlapping cells blended other than Normal — by the fill's
        // blend mode or by one the cell's own content can select
        // (`resources_may_blend`) — are painted tile by tile: blending
        // each onto what is below is not the blend of their composite
        // (source-over, which the texture uses, composes either way).
        let wrapped =
            tiling_reach(bb.urx - bb.llx, tp.xstep) * tiling_reach(bb.ury - bb.lly, tp.ystep);
        let eligible = cell_w.is_finite()
            && cell_h.is_finite()
            && cell_w >= 1e-3
            && cell_h >= 1e-3
            && tiles > DIRECT_TILES as f64
            && wrapped < tiles
            && (wrapped == 1.0
                || (self.gs.blend_mode == tiny_skia::BlendMode::SourceOver
                    && !resources_may_blend(self.doc, &tp.resources, self.limits)?));
        let texture = eligible.then(|| self.texture_plan(cell_w, cell_h));
        // Inside a DeviceCMYK region — in its passes, or in a soft mask
        // computed in one (painted in RGB, the passes' layers still live).
        if matches!(texture, Some(None))
            && self.cmyk_regions > 0
            && self.texture_plan_unbudgeted(cell_w, cell_h)
        {
            // The texture is refused only for the buffer budget, which
            // the passes' extra layer takes: painting the cells one by one
            // instead would be another rendering than the RGB one. The
            // region goes to RGB (`is_buffer_budget`).
            return Err(Error::LimitExceeded {
                limit: "max_render_buffer_bytes",
                max: self.limits.max_render_buffer_bytes,
            });
        }
        let texture = texture.flatten();
        let direct = texture.is_none();
        {
            let n = if direct { tiles as u64 } else { wrapped as u64 };
            if n > self.limits.max_pattern_tiles
                || self.pattern_tiles.saturating_add(n) > self.limits.max_pattern_tiles
            {
                return Err(Error::LimitExceeded {
                    limit: "max_pattern_tiles",
                    max: self.limits.max_pattern_tiles,
                });
            }
            self.pattern_tiles += n;
        }
        let decoded = self.doc.decode_stream(&tp.dict, &tp.raw)?;
        let ops = {
            let mut warnings = Vec::new();
            let ops = crate::content::parse_content_stream(
                self.doc,
                &[decoded],
                self.limits,
                self.doc.recovery_mode(),
                &mut warnings,
            )?;
            for w in warnings {
                self.doc.push_warning(w);
            }
            ops
        };
        let alpha = (self.gs.fill_alpha, self.gs.stroke_alpha, self.gs.blend_mode);
        let saved = self.enter_cell(&tp);
        let r = if direct {
            self.paint_tiles_direct(
                &tp,
                &ops,
                &to_page,
                &mask,
                [i0 as i64, i1 as i64, j0 as i64, j1 as i64],
                dev,
                alpha,
            )
        } else {
            let plan = texture.expect("a texture plan");
            self.paint_tiles_texture(&tp, &ops, &to_page, &mask, plan, dev, alpha)
        };
        self.leave_cell(saved);
        r
    }

    /// Swap in the interpreter state a pattern cell runs under
    /// (§8.7.3.1: the cell's own resources, pattern space as its base,
    /// no text object, no path in progress).
    fn enter_cell(&mut self, tp: &TilingPattern) -> CellSaved {
        let pushed_ref = match tp.entry_ref {
            Some(r) => {
                self.pattern_stack.push(r);
                true
            }
            None => false,
        };
        self.pattern_depth += 1;
        let uncolored = tp.under.is_some();
        if uncolored {
            self.uncolored_depth += 1;
        }
        CellSaved {
            gs: std::mem::replace(&mut self.gs, GraphicsState::new()),
            gs_stack: std::mem::take(&mut self.gs_stack),
            resources: self.swap_resources(tp.resources.clone()),
            pattern_base: self.pattern_base,
            path: std::mem::take(&mut self.path),
            in_text: std::mem::replace(&mut self.in_text, false),
            text_clip: self.text_clip.take(),
            text_tm: std::mem::replace(&mut self.text_tm, Matrix::IDENTITY),
            text_tlm: std::mem::replace(&mut self.text_tlm, Matrix::IDENTITY),
            pushed_ref,
            uncolored,
        }
    }

    fn leave_cell(&mut self, saved: CellSaved) {
        self.gs = saved.gs;
        self.gs_stack = saved.gs_stack;
        self.swap_resources(saved.resources);
        self.pattern_base = saved.pattern_base;
        self.path = saved.path;
        self.in_text = saved.in_text;
        self.text_clip = saved.text_clip;
        self.text_tm = saved.text_tm;
        self.text_tlm = saved.text_tlm;
        if saved.pushed_ref {
            self.pattern_stack.pop();
        }
        self.pattern_depth -= 1;
        if saved.uncolored {
            self.uncolored_depth -= 1;
        }
    }

    /// Stroke `path` (drawn through `ts`) as a line of width 0 inside a
    /// supersampled tiling texture: one device pixel wide in every
    /// direction (§8.4.3.2), whatever the texture's scale along each
    /// axis — the path is taken to device pixels (dashed there first,
    /// within the dash budget, in its own space), stroked 1 wide, and
    /// the outline mapped into the texture.
    fn stroke_device_hairline(
        &mut self,
        path: &tiny_skia::Path,
        paint: &Paint,
        stroke: &Stroke,
        ts: Transform,
    ) -> Result<(), Error> {
        if let Some((device_path, one)) = self.device_hairline(path, stroke, ts)? {
            self.pixmap.stroke_path(
                &device_path,
                paint,
                &one,
                self.device_to_target,
                self.gs.clip_mask(),
            );
        }
        Ok(())
    }

    /// The path of a line of width 0 in device pixels (dashed, within
    /// the dash budget) and the one-pixel stroke that draws it there,
    /// for `stroke_device_hairline` and pattern-coloured hairlines; `None`
    /// when nothing is drawn.
    fn device_hairline(
        &mut self,
        path: &tiny_skia::Path,
        stroke: &Stroke,
        ts: Transform,
    ) -> Result<Option<(tiny_skia::Path, Stroke)>, Error> {
        let dash = self.gs.dash.as_ref().map_or(&[][..], |d| &d.0);
        // Charged as the outline the rasteriser gets: one device pixel is
        // up to `stretch(device_to_target).1` pixels of the target, which
        // a user-space width reaches through `ts` at its shortest stretch.
        let (_, target_px) = stretch(self.device_to_target);
        let (ts_min, _) = stretch(ts);
        if !(ts_min > 0.0 && target_px.is_finite()) {
            return Ok(None);
        }
        let charged = Stroke {
            width: (target_px / ts_min) as f32,
            ..stroke.clone()
        };
        if !charged.width.is_finite() {
            return Err(Error::Unsupported {
                feature: "dashed stroke",
                detail: "a dashed stroke whose segments would take too long to rasterise \
                         (outline edges) is not drawn"
                    .into(),
            });
        }
        // Charged only: the covering shortcut holds for `charged`, not
        // for the hairline drawn, so every segment is kept.
        let path = match dashed_stroke_charged(
            path,
            &charged,
            dash,
            ts,
            self.pixmap.width(),
            self.pixmap.height(),
            &mut self.dash_work,
            false,
        )? {
            DashedStroke::Undashed => path.clone(),
            DashedStroke::Nothing => return Ok(None),
            DashedStroke::Segments(p, _) => p,
        };
        let Some(to_device) = self.device_to_target.invert() else {
            return Ok(None);
        };
        let Some(device_path) = path.transform(ts.post_concat(to_device)) else {
            return Ok(None);
        };
        // As thin as the device draws: no miter spikes at corners, which
        // a line of width 0 does not have (bevel joins add nothing past a
        // one-pixel width).
        let one = Stroke {
            width: 1.0,
            dash: None,
            line_join: tiny_skia::LineJoin::Bevel,
            ..stroke.clone()
        };
        Ok(Some((device_path, one)))
    }

    /// Fresh graphics state for one cell: `ctm` as the CTM, the outer
    /// fill colour for an uncoloured pattern, `clip` as the clip.
    fn reset_cell_state(
        &mut self,
        tp: &TilingPattern,
        ctm: Matrix,
        clip: Option<Rc<GsMask>>,
    ) -> Result<(), Error> {
        self.gs = GraphicsState::new();
        self.gs.ctm = ctm;
        if let Some(u) = tp.under {
            self.gs.fill_color = u;
            self.gs.stroke_color = u;
        }
        if let Some((space, comps)) = &tp.under_src {
            self.gs.fill_space = space.clone();
            self.gs.stroke_space = space.clone();
            self.gs.fill_comps = comps.clone();
            self.gs.stroke_comps = comps.clone();
        }
        // The fresh state's black (or `under`) for the paint target.
        self.repaint_colors()?;
        self.gs.clip = clip;
        self.gs_stack.clear();
        self.pattern_base = ctm;
        self.in_text = false;
        self.text_tm = Matrix::IDENTITY;
        self.text_tlm = Matrix::IDENTITY;
        self.path = CurrentPath::default();
        Ok(())
    }

    /// Execute the cell content once per tile, each under `mask` ∩
    /// its translated `/BBox`.
    #[allow(clippy::too_many_arguments)]
    fn paint_tiles_direct(
        &mut self,
        tp: &TilingPattern,
        ops: &[Operation],
        to_page: &Matrix,
        mask: &Mask,
        range: [i64; 4],
        dev: (i32, i32, i32, i32),
        alpha: (f64, f64, tiny_skia::BlendMode),
    ) -> Result<(), Error> {
        let bb = tp.bbox;
        // Shared by the cells; each cell's BBox clip copies it.
        let cell_clip = self.mask_budget().wrap(mask.clone())?;
        for j in range[2]..=range[3] {
            for i in range[0]..=range[1] {
                let cell =
                    Matrix::new(1.0, 0.0, 0.0, 1.0, i as f64 * tp.xstep, j as f64 * tp.ystep)
                        .concat(*to_page);
                // Cull cells whose /BBox misses the device box.
                let ts = Transform::from_row(
                    cell.a as f32,
                    cell.b as f32,
                    cell.c as f32,
                    cell.d as f32,
                    cell.e as f32,
                    cell.f as f32,
                )
                .post_concat(self.user_to_pix);
                let (mut cx0, mut cy0, mut cx1, mut cy1) = (
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                );
                for (x, y) in [
                    (bb.llx, bb.lly),
                    (bb.urx, bb.lly),
                    (bb.llx, bb.ury),
                    (bb.urx, bb.ury),
                ] {
                    let mut p = tiny_skia::Point {
                        x: x as f32,
                        y: y as f32,
                    };
                    ts.map_point(&mut p);
                    cx0 = cx0.min(p.x);
                    cy0 = cy0.min(p.y);
                    cx1 = cx1.max(p.x);
                    cy1 = cy1.max(p.y);
                }
                if cx1 < dev.0 as f32
                    || cx0 > (dev.2 + 1) as f32
                    || cy1 < dev.1 as f32
                    || cy0 > (dev.3 + 1) as f32
                {
                    continue;
                }
                self.reset_cell_state(tp, cell, Some(cell_clip.clone()))?;
                self.gs.fill_alpha = alpha.0;
                self.gs.stroke_alpha = alpha.1;
                self.gs.blend_mode = alpha.2;
                self.intersect_clip_rect(&bb)?;
                self.run(ops)?;
            }
        }
        Ok(())
    }

    /// The layout of a tiling's periodic texture: the cell's device size
    /// times a scale of up to [`TEXTURE_SCALE`] (smaller for large cells,
    /// so the texture stays near [`TEXTURE_TEXELS`]; 1 inside another
    /// texture, which is supersampled already), at least
    /// [`TEXTURE_MIN`] pixels each way; `None` when its texels exceed
    /// [`TEXTURE_MAX_TEXELS`] or the render's buffer budget (the tiles
    /// are then executed one by one).
    /// Whether `texture_plan` would give a texture with no buffer
    /// budget.
    fn texture_plan_unbudgeted(&self, cell_w: f32, cell_h: f32) -> bool {
        self.texture_plan_within(cell_w, cell_h, u64::MAX).is_some()
    }

    fn texture_plan(&self, cell_w: f32, cell_h: f32) -> Option<TexturePlan> {
        self.texture_plan_within(cell_w, cell_h, self.limits.max_render_buffer_bytes)
    }

    fn texture_plan_within(&self, cell_w: f32, cell_h: f32, budget: u64) -> Option<TexturePlan> {
        let area = cell_w as f64 * cell_h as f64;
        let scale = if self.texel_scale > 1.0 {
            1.0
        } else {
            (TEXTURE_TEXELS as f64 / area)
                .sqrt()
                .clamp(1.0, TEXTURE_SCALE)
        };
        let side = |cell: f32| -> Option<u32> {
            let n = (cell as f64 * scale).ceil().max(TEXTURE_MIN as f64);
            (n.is_finite() && n <= u32::MAX as f64).then_some(n as u32)
        };
        let (width, height) = (side(cell_w)?, side(cell_h)?);
        let texels = width as u64 * height as u64;
        if texels > TEXTURE_MAX_TEXELS {
            return None;
        }
        let bytes = texture_bytes(width, height);
        let page = self.pixmap.width() as u64 * self.pixmap.height() as u64 * 4;
        if self.layer_bytes.saturating_add(page).saturating_add(bytes) > budget {
            return None;
        }
        Some(TexturePlan { width, height })
    }

    /// Paint a tiling from its periodic texture: one step of the
    /// tiling in pattern space, rendered once at `plan`'s size — the
    /// cell, then every earlier neighbour whose /BBox reaches into the
    /// step (overlapping tiles, in the order the tiles are painted),
    /// each clipped to its /BBox — then integrated into the device from
    /// a summed-area table of one period (`PeriodicSat`): under scaling,
    /// flips and quarter turns each device pixel is the exact average of
    /// the periodic texture over its footprint; a rotated or skewed
    /// footprint is approximated by [`TEXTURE_SKEW_SPLIT`]² parts, each
    /// averaged over its bounding box (the mean coverage is kept, single
    /// pixels at an edge can differ from the exact footprint). Nothing is
    /// rounded to whole pixels and nothing is interpolated, so tiles
    /// neither drift nor leave seams, and a cell smaller than a pixel
    /// contributes its average. Cells that do not overlap are composited
    /// through `mask` with the fill alpha and blend mode as one group;
    /// overlapping cells carry the alpha each (see below). A strip of
    /// rows at a time.
    #[allow(clippy::too_many_arguments)]
    fn paint_tiles_texture(
        &mut self,
        tp: &TilingPattern,
        ops: &[Operation],
        to_page: &Matrix,
        mask: &Mask,
        plan: TexturePlan,
        dev: (i32, i32, i32, i32),
        alpha: (f64, f64, tiny_skia::BlendMode),
    ) -> Result<(), Error> {
        // Pattern space → the current target's pixels.
        let m = to_page.concat(self.user_to_pix_exact);
        let det = m.a * m.d - m.b * m.c;
        let (unit_x, unit_y) = (m.a.hypot(m.b), m.c.hypot(m.d));
        if !(det.is_normal() && unit_x.is_normal() && unit_y.is_normal()) {
            return Ok(());
        }
        let (tw, th) = (plan.width, plan.height);
        let strip_w = (dev.2 - dev.0 + 1) as u32;
        let strip_h = TEXTURE_STRIP_ROWS.min((dev.3 - dev.1 + 1) as u32);
        let bytes = texture_bytes(tw, th) + strip_w as u64 * strip_h as u64 * 4;
        let page_bytes = self.pixmap.width() as u64 * self.pixmap.height() as u64 * 4;
        if self
            .layer_bytes
            .saturating_add(page_bytes)
            .saturating_add(bytes)
            > self.limits.max_render_buffer_bytes
        {
            return Err(Error::LimitExceeded {
                limit: "max_render_buffer_bytes",
                max: self.limits.max_render_buffer_bytes,
            });
        }
        let mut tex = Pixmap::new(tw, th)
            .ok_or_else(|| Error::Structure("pattern cell allocation failed".into()))?;
        // Pattern space → texture pixels: one step fills the texture
        // along each axis; (llx, lly) is its origin.
        let sx = tw as f64 / tp.xstep;
        let sy = th as f64 / tp.ystep;
        let (ox, oy) = (-tp.bbox.llx * sx, -tp.bbox.lly * sy);
        let tex_ts = Transform::from_row(sx as f32, 0.0, 0.0, sy as f32, ox as f32, oy as f32);
        let nx = tiling_reach(tp.bbox.urx - tp.bbox.llx, tp.xstep) as i64;
        let ny = tiling_reach(tp.bbox.ury - tp.bbox.lly, tp.ystep) as i64;
        std::mem::swap(&mut *self.pixmap, &mut tex);
        let saved_u2p = std::mem::replace(&mut self.user_to_pix, tex_ts);
        let saved_u2p_exact = std::mem::replace(
            &mut self.user_to_pix_exact,
            Matrix::new(sx, 0.0, 0.0, sy, ox, oy),
        );
        // Texture pixels per device pixel (geometric mean of the axes),
        // and device pixels → texture: device → the current target →
        // pattern space (m inverted) → texture.
        let saved_scale = self.texel_scale;
        self.texel_scale = saved_scale * ((sx / unit_x) * (sy / unit_y)).sqrt();
        let target_to_pattern = Transform::from_row(
            (m.d / det) as f32,
            (-m.b / det) as f32,
            (-m.c / det) as f32,
            (m.a / det) as f32,
            ((m.c * m.f - m.d * m.e) / det) as f32,
            ((m.b * m.e - m.a * m.f) / det) as f32,
        );
        let saved_device = self.device_to_target;
        self.device_to_target = saved_device
            .post_concat(target_to_pattern)
            .post_concat(tex_ts);
        self.layer_bytes += bytes;
        // Cells that do not overlap: alpha and blend are reset in the
        // cell and applied once to the result, as to a group. Cells that
        // overlap: each runs with the fill and stroke alpha, as when the
        // tiles are painted one by one, and the texture is composited
        // opaque — source-over composes, so where cells overlap the
        // result is the tiles painted in order.
        let per_cell = nx * ny > 1;
        let r = (|| -> Result<(), Error> {
            for dj in (1 - ny)..=0 {
                for di in (1 - nx)..=0 {
                    let at = Matrix::translate(di as f64 * tp.xstep, dj as f64 * tp.ystep);
                    self.reset_cell_state(tp, at, None)?;
                    if per_cell {
                        self.gs.fill_alpha = alpha.0;
                        self.gs.stroke_alpha = alpha.1;
                    }
                    self.intersect_clip_rect(&tp.bbox)?;
                    self.run(ops)?;
                }
            }
            Ok(())
        })();
        self.texel_scale = saved_scale;
        self.device_to_target = saved_device;
        self.user_to_pix = saved_u2p;
        self.user_to_pix_exact = saved_u2p_exact;
        std::mem::swap(&mut *self.pixmap, &mut tex);
        if let Err(e) = r {
            self.layer_bytes -= bytes;
            return Err(e);
        }
        let sat = PeriodicSat::new(&tex);
        drop(tex);

        // Target point (x, y) → texture coordinates (texels, periodic).
        let (ua, ub) = (m.d / det * sx, -m.c / det * sx);
        let uc = ((m.c * m.f - m.d * m.e) / det - tp.bbox.llx) * sx;
        let (va, vb) = (-m.b / det * sy, m.a / det * sy);
        let vc = ((m.b * m.e - m.a * m.f) / det - tp.bbox.lly) * sy;
        // An axis-aligned map (scale, flip, quarter turn): a pixel's
        // footprint is a rectangle of the texture, integrated whole.
        let aligned = (ub == 0.0 && va == 0.0) || (ua == 0.0 && vb == 0.0);
        let n = if aligned { 1 } else { TEXTURE_SKEW_SPLIT };
        let part = 1.0 / n as f64;
        // Each part's footprint: its bounding box in the texture.
        let (du, dv) = ((ua.abs() + ub.abs()) * part, (va.abs() + vb.abs()) * part);
        let inv_parts = 1.0 / (n * n) as f64;
        let Some(mut layer) = Pixmap::new(strip_w, strip_h) else {
            self.layer_bytes -= bytes;
            return Err(Error::Structure("pattern layer allocation failed".into()));
        };
        let paint = tiny_skia::PixmapPaint {
            opacity: if per_cell {
                1.0
            } else {
                clamp01(alpha.0) as f32
            },
            blend_mode: alpha.2,
            quality: tiny_skia::FilterQuality::Nearest,
        };
        let (mw, mdata) = (mask.width() as usize, mask.data());
        let mut y0 = dev.1;
        {
            while y0 <= dev.3 {
                let rows = (TEXTURE_STRIP_ROWS as i32).min(dev.3 - y0 + 1) as u32;
                layer.fill(tiny_skia::Color::TRANSPARENT);
                let pixels = layer.pixels_mut();
                for row in 0..rows {
                    let y = y0 + row as i32;
                    for col in 0..strip_w {
                        let x = dev.0 + col as i32;
                        if mdata[y as usize * mw + x as usize] == 0 {
                            continue;
                        }
                        let mut acc = [0f64; 4];
                        for b in 0..n {
                            let fy = y as f64 + (b as f64 + 0.5) * part;
                            for a in 0..n {
                                let fx = x as f64 + (a as f64 + 0.5) * part;
                                let u = ua * fx + ub * fy + uc;
                                let v = va * fx + vb * fy + vc;
                                let c = sat.average(u - du / 2.0, v - dv / 2.0, du, dv);
                                for k in 0..4 {
                                    acc[k] += c[k];
                                }
                            }
                        }
                        let [r, g, b, a] =
                            acc.map(|c| (c * inv_parts).round().clamp(0.0, 255.0) as u8);
                        if a > 0 {
                            if let Some(c) = tiny_skia::PremultipliedColorU8::from_rgba(
                                r.min(a),
                                g.min(a),
                                b.min(a),
                                a,
                            ) {
                                pixels[(row * strip_w + col) as usize] = c;
                            }
                        }
                    }
                }
                // A last, shorter strip leaves the layer's other rows
                // transparent: drawn whole, they change nothing.
                self.pixmap.draw_pixmap(
                    dev.0,
                    y0,
                    layer.as_ref(),
                    &paint,
                    Transform::identity(),
                    Some(mask),
                );
                y0 += rows as i32;
            }
        }
        self.layer_bytes -= bytes;
        Ok(())
    }

    /// Rasterise `sh` whose space maps to *page* space through
    /// `to_page`, over the current clip (and `extra`, multiplied in),
    /// with the fill alpha and blend mode. Each device pixel's centre
    /// is inverse-mapped to shading space and coloured by the
    /// parametric position; `with_background` paints `/Background`
    /// where the geometry does not reach.
    fn paint_shading(
        &mut self,
        sh: &Shading,
        to_page: &Matrix,
        extra: Option<&Mask>,
        with_background: bool,
    ) -> Result<(), Error> {
        if !to_page.is_finite() {
            return Err(Error::Structure("shading matrix is not finite".into()));
        }
        let det = to_page.a * to_page.d - to_page.b * to_page.c;
        if det == 0.0 {
            return Err(Error::Unsupported {
                feature: "singular CTM (determinant 0)",
                detail: "shading under a degenerate transform is not supported".into(),
            });
        }
        let ts = Transform::from_row(
            to_page.a as f32,
            to_page.b as f32,
            to_page.c as f32,
            to_page.d as f32,
            to_page.e as f32,
            to_page.f as f32,
        )
        .post_concat(self.user_to_pix);
        let Some(inv) = ts.invert() else {
            return Err(Error::Unsupported {
                feature: "singular CTM (determinant 0)",
                detail: "shading transform is not invertible".into(),
            });
        };
        let (pw, ph) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        // Device bounds: the page, narrowed to /BBox when present.
        let (mut x0, mut y0, mut x1, mut y1) = (0i32, 0i32, pw, ph);
        if let Some(bb) = &sh.bbox {
            let corners = [
                (bb.llx as f32, bb.lly as f32),
                (bb.urx as f32, bb.lly as f32),
                (bb.llx as f32, bb.ury as f32),
                (bb.urx as f32, bb.ury as f32),
            ];
            let (mut minx, mut miny, mut maxx, mut maxy) = (
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            );
            for (x, y) in corners {
                let mut p = tiny_skia::Point { x, y };
                ts.map_point(&mut p);
                minx = minx.min(p.x);
                miny = miny.min(p.y);
                maxx = maxx.max(p.x);
                maxy = maxy.max(p.y);
            }
            x0 = x0.max(minx.floor() as i32);
            y0 = y0.max(miny.floor() as i32);
            x1 = x1.min(maxx.ceil() as i32);
            y1 = y1.min(maxy.ceil() as i32);
        }
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        let alpha = clamp01(self.gs.fill_alpha);
        let bm = self.gs.blend_mode;
        let bg = if with_background { sh.background } else { None };
        // Mesh shadings are rasterised as a whole in device space and
        // read back per pixel; the other kinds are evaluated per pixel.
        let raster = match sh.mesh() {
            Some(m) => {
                let map = |x: f64, y: f64| {
                    let mut p = tiny_skia::Point {
                        x: x as f32,
                        y: y as f32,
                    };
                    ts.map_point(&mut p);
                    (p.x as f64, p.y as f64)
                };
                let r = m.rasterize(&map, sh.lut(), (x0, y0, x1, y1), self.limits)?;
                if bg.is_none() {
                    x0 = x0.max(r.x0);
                    y0 = y0.max(r.y0);
                    x1 = x1.min(r.x0 + r.w as i32);
                    y1 = y1.min(r.y0 + r.h as i32);
                    if x0 >= x1 || y0 >= y1 {
                        return Ok(());
                    }
                }
                Some(r)
            }
            None => None,
        };
        let clip = self.gs.clip.take();
        for py in y0..y1 {
            for px in x0..x1 {
                let idx = (py as u64 * pw as u64 + px as u64) as usize;
                let mut coverage = match &clip {
                    Some(m) => m.data().get(idx).copied().unwrap_or(0) as f64 / 255.0,
                    None => 1.0,
                };
                if let Some(e) = extra {
                    coverage *= e.data().get(idx).copied().unwrap_or(0) as f64 / 255.0;
                }
                if coverage <= 0.0 {
                    continue;
                }
                let mut p = tiny_skia::Point {
                    x: px as f32 + 0.5,
                    y: py as f32 + 0.5,
                };
                inv.map_point(&mut p);
                let (x, y) = (p.x as f64, p.y as f64);
                if let Some(bb) = &sh.bbox {
                    if x < bb.llx.min(bb.urx)
                        || x > bb.llx.max(bb.urx)
                        || y < bb.lly.min(bb.ury)
                        || y > bb.lly.max(bb.ury)
                    {
                        continue;
                    }
                }
                let painted = match &raster {
                    Some(r) => r.get(px, py),
                    None => sh.rgb_at(x, y),
                };
                let rgb8 = match painted {
                    Some(c) => c,
                    None => match bg {
                        Some(b) => b,
                        None => continue,
                    },
                };
                let rgb = [
                    rgb8[0] as f64 / 255.0,
                    rgb8[1] as f64 / 255.0,
                    rgb8[2] as f64 / 255.0,
                ];
                let i = idx * 4;
                let buf = self.pixmap.data_mut();
                composite_px(&mut buf[i..i + 4], rgb, alpha * coverage, bm);
            }
        }
        self.gs.clip = clip;
        Ok(())
    }

    /// Composite a finished transparency-group layer (premultiplied,
    /// same size as the page pixmap) onto the current pixmap with the
    /// group's constant alpha and blend mode (§11.4.7, §11.6.6).
    fn composite_layer(
        &mut self,
        layer: &Pixmap,
        alpha: f64,
        bm: tiny_skia::BlendMode,
        mask: Option<&Mask>,
    ) {
        let alpha = clamp01(alpha);
        let src = layer.data();
        let dst = self.pixmap.data_mut();
        for (i, (d, s)) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
            .enumerate()
        {
            let mut la = s[3] as f64 / 255.0;
            if let Some(m) = mask {
                la *= m.data().get(i).copied().unwrap_or(0) as f64 / 255.0;
            }
            if la == 0.0 {
                continue;
            }
            let rgb = [
                s[0] as f64 / 255.0 / la,
                s[1] as f64 / 255.0 / la,
                s[2] as f64 / 255.0 / la,
            ];
            composite_px(d, rgb, la * alpha, bm);
        }
    }

    // ----------------------------------------------------------------
    // Text rendering (§9.4)
    // ----------------------------------------------------------------

    /// Recovery rule [`crate::RecoveryRule::IgnoredShowWithoutFont`]: a
    /// `Tj` or `TJ` in a text object with no font selected shows
    /// nothing and moves nothing, as Poppler, MuPDF and pdf.js read it.
    /// `'` and `"` stay errors (MuPDF still moves to the next line).
    fn skips_show_without_font(&self, name: &str) -> bool {
        let skip = self.doc.recovery_mode() && self.in_text && self.gs.text.font.is_none();
        if skip {
            self.doc.push_warning(crate::Warning::RecoveryApplied {
                rule: crate::RecoveryRule::IgnoredShowWithoutFont,
                detail: name.to_string(),
            });
        }
        skip
    }

    /// `Tj string`: paint each byte's glyph at the current text
    /// position, advancing `Tm` per §9.4.4.
    fn show_text(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if !self.in_text {
            return Err(Error::Structure("Tj outside a text object".into()));
        }
        let font = self
            .gs
            .text
            .font
            .clone()
            .ok_or_else(|| Error::Structure("Tj before Tf — no font selected".into()))?;
        if !(self.gs.text.font_size.is_finite() && self.gs.text.font_size != 0.0) {
            return Err(Error::Structure("Tj before Tf — no font size".into()));
        }
        let mut pos = 0;
        while pos < bytes.len() {
            let (code, len) = font.read_code(bytes, pos)?;
            pos += len;
            self.show_glyph(&font, code, 0.0)?;
        }
        Ok(())
    }

    /// `TJ [item …]`: strings and numeric adjustments interleaved.
    /// A number shifts the *next* glyph — the sign is such that a
    /// positive number moves left (§9.4.3). Codes never span array
    /// items — a 2-byte code cut by a `TJ` boundary is a structure
    /// error, never silently joined.
    fn show_text_adjusted(&mut self, items: &[crate::content::TJItem]) -> Result<(), Error> {
        if !self.in_text {
            return Err(Error::Structure("TJ outside a text object".into()));
        }
        let font = self
            .gs
            .text
            .font
            .clone()
            .ok_or_else(|| Error::Structure("TJ before Tf — no font selected".into()))?;
        if !(self.gs.text.font_size.is_finite() && self.gs.text.font_size != 0.0) {
            return Err(Error::Structure("TJ before Tf — no font size".into()));
        }
        for item in items {
            match item {
                crate::content::TJItem::Text(bytes) => {
                    let mut pos = 0;
                    while pos < bytes.len() {
                        let (code, len) = font.read_code(bytes, pos)?;
                        pos += len;
                        self.show_glyph(&font, code, 0.0)?;
                    }
                }
                crate::content::TJItem::Kern(n) => {
                    // A number shifts the *next* glyph: §9.4.4's tx
                    // term is −Tj/1000 in glyph-space (1/1000-em)
                    // units — mapped through Trm it scales by Tfs·Th
                    // before landing on Tm's page-space e. We keep
                    // Tm's e in the same units a Td operand uses
                    // (unscaled), so the shift added here must be
                    // pre-multiplied by Tfs·Th — matching the
                    // glyph-advance path in show_glyph.
                    let t = &self.gs.text;
                    let tx = -*n / 1000.0 * t.font_size * t.h_scale;
                    let t = Matrix::new(1.0, 0.0, 0.0, 1.0, tx, 0.0);
                    self.text_tm = t.concat(self.text_tm);
                }
            }
        }
        Ok(())
    }

    /// Paint a single char code's glyph at the current Tm origin,
    /// then advance Tm per §9.4.4:
    ///   tx = ((w0 − Tj/1000) × Tfs + Tc + Tw) × Th
    /// where w0 is the glyph's PDF width (from `/Widths`), `Tj` the
    /// TJ-array number for this glyph (0 for plain `Tj`), `Tw` applies
    /// only to the space character.
    fn show_glyph(
        &mut self,
        font: &crate::font::Font,
        code: u32,
        tj_adjust: f64,
    ) -> Result<(), Error> {
        // Cumulative per-page budget for character codes — a long
        // string, many strings, and Form-embedded text all count
        // here. Checked before any glyph work so even .notdef and
        // outline-less glyphs are accounted for.
        self.text_codes = self.text_codes.checked_add(1).ok_or(Error::LimitExceeded {
            limit: "max_text_codes",
            max: self.limits.max_text_codes,
        })?;
        if self.text_codes > self.limits.max_text_codes {
            return Err(Error::LimitExceeded {
                limit: "max_text_codes",
                max: self.limits.max_text_codes,
            });
        }

        // Type3 glyphs are CharProc *content streams*, not outline
        // programs — a completely different paint path. Hand them to a
        // dedicated executor and skip the outline machinery entirely.
        if font.as_type3().is_some() {
            return self.show_type3_glyph(font, code, tj_adjust);
        }

        let record = self.hidden == 0;
        let actual = self.take_actual_text();
        // A glyph filled with a /Pattern colour is deferred past the
        // `gs` borrow below.
        let mut pattern_fill: Option<(tiny_skia::Path, Transform)> = None;
        let mut pattern_stroke: Option<(tiny_skia::Path, Transform, Stroke)> = None;
        // A glyph outline stroked with width 0 in a supersampled tiling
        // texture: one device pixel wide (`stroke_device_hairline`),
        // past the `gs` borrow.
        let mut hairline_stroke: Option<(tiny_skia::Path, Transform, Paint, Stroke)> = None;
        let text_stroke =
            matches!(self.gs.text.render_mode, 1 | 2 | 5 | 6).then(|| gs_stroke(&self.gs));
        let gs = &mut self.gs;
        let t = &mut gs.text;

        // Resolve code → glyph.
        let gid = font.glyph_id(code)?;
        // Vertical writing (§9.7.4.3): the glyph is positioned by its
        // vertical origin `v` (vx, vy — 1/1000 em) relative to the
        // horizontal one, and the advance is `w1` along −y.
        let vertical = font.vertical();
        let (w1y, vx, vy) = if vertical {
            font.vertical_metrics(code)
        } else {
            (0.0, 0.0, 0.0)
        };
        let vshift = Matrix::new(1.0, 0.0, 0.0, 1.0, -vx / 1000.0, -vy / 1000.0);

        // Build the glyph path in glyph space, then transform to
        // device space via:
        //   glyph → text:   scale(1/1000 em)
        //   text → render:  Trm = [Tfs·Th 0 0 Tfs 0 Trise] × Tm
        //   render → page:  CTM
        //   page → pixmap:  user_to_pix
        // Glyph outlines serve two purposes: painting, and the
        // per-glyph `bounds` reported by text extraction. Extraction
        // still wants real bounds, so attempt the outline there too —
        // but a font that *cannot* produce one (non-embedded Type1,
        // metrics-only) must not fail extraction: it just reports
        // `bounds: None`. In render mode the same refusal propagates.
        let mut gp = crate::font::GlyphPath::new(font.glyph_matrix(gid)?);
        let has_outline = if self.extraction_only && !self.glyph_bounds {
            false
        } else {
            match font.outline(gid, &mut gp) {
                Ok(h) => h,
                Err(e) if self.extraction_only => {
                    // Tolerated only when not painting — a metrics-only
                    // font yields no ink shape, so bounds degrade to None.
                    if matches!(e, Error::Unsupported { .. }) {
                        false
                    } else {
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            }
        };
        // The finished path is consumed by painting or by the bounds
        // computation below — exactly one of the two per call.
        let glyph_path = if has_outline { gp.finish() } else { None };

        if t.render_mode >= 4 && !self.extraction_only && self.hidden == 0 {
            // A glyph shown in a clipping mode marks the mode as used
            // even when it has no outline (a space): the clip at ET is
            // then the union of whatever outlines were added — empty
            // when none were.
            self.text_clip.get_or_insert_with(PathBuilder::new);
        }
        if let Some(path) = &glyph_path {
            if !self.extraction_only && self.hidden == 0 {
                // Text→render matrix (§9.4.4 note 2).
                let trm = Matrix::new(t.font_size * t.h_scale, 0.0, 0.0, t.font_size, 0.0, t.rise)
                    .concat(self.text_tm)
                    .concat(gs.ctm);
                let trm = if vertical { vshift.concat(trm) } else { trm };
                let trm_ts = Transform::from_row(
                    trm.a as f32,
                    trm.b as f32,
                    trm.c as f32,
                    trm.d as f32,
                    trm.e as f32,
                    trm.f as f32,
                );
                // tiny-skia `post_concat` composes `other` *around*
                // self: `a.post_concat(b)` builds `b × a` — `b` runs
                // first for points. Pipeline order glyph → Trm → page
                // → pixmap therefore wants `trm.post_concat(upx)`.
                let full = trm_ts.post_concat(self.user_to_pix);
                // Unrotated, unskewed glyphs only filled with a colour
                // (Tr 0, and the fill of Tr 4) sit on a whole device row
                // (the origin's device y floored) and on a quarter-pixel
                // column (x floored to 1/4 px; to a whole pixel for a
                // glyph over 50 px high), as Splash places the glyphs it
                // caches: no change of shape or advance.
                // Splash draws stroked, clip and pattern-filled outlines
                // as exact paths, and so does this: they, and rotated or
                // skewed text, stay where they fall.
                // The origin is placed in f64, as Splash computes it: a
                // baseline a hair above a row boundary must not round to
                // it in f32.
                let origin = trm.concat(self.user_to_pix_exact);
                let (tx, ty) = (origin.e, origin.f);
                let (snap_x, snap) = if matches!(t.render_mode, 0 | 4)
                    && !gs.fill_space.is_pattern()
                    && full.kx == 0.0
                    && full.ky == 0.0
                    && tx.is_finite()
                    && ty.is_finite()
                {
                    let tall = path
                        .clone()
                        .transform(full)
                        .is_some_and(|p| p.bounds().height() > 50.0);
                    let step = if tall { 1.0 } else { 0.25 };
                    let x = tx.floor() + ((tx - tx.floor()) / step).floor() * step;
                    (x as f32 - full.tx, ty.floor() as f32 - full.ty)
                } else {
                    (0.0, 0.0)
                };
                let exact = full;
                let full = full.post_translate(snap_x, snap);
                match t.render_mode {
                    0 | 2 | 4 | 6 if gs.fill_space.is_pattern() => {
                        // Filled with the pattern once the gs borrow ends.
                        pattern_fill = Some((path.clone(), full));
                    }
                    0 | 2 | 4 | 6 => {
                        // fill (modes 2 and 6 also stroke below)
                        let mut p = Paint {
                            anti_alias: true,
                            blend_mode: gs.blend_mode,
                            ..Default::default()
                        };
                        let c = gs.fill_color.with_alpha(gs.fill_alpha);
                        p.set_color(tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a));
                        let (w, h) = (self.pixmap.width(), self.pixmap.height());
                        if device_extent(path, full, w, h, false)? == Extent::InRange {
                            self.pixmap.fill_path(
                                path,
                                &p,
                                FillRule::Winding,
                                full,
                                gs.clip.as_deref().map(|m| &m.mask),
                            );
                        }
                    }
                    _ => {}
                }
                // §9.3.6, §8.5.3.2: the glyph outline is stroked like a
                // path in *user space* — line width, caps, joins and
                // dashes from the graphics state, in user units — so
                // the outline is first taken through the text part of
                // Trm (glyph → user) and stroked under CTM × pixmap.
                let text_part =
                    Matrix::new(t.font_size * t.h_scale, 0.0, 0.0, t.font_size, 0.0, t.rise)
                        .concat(self.text_tm);
                let text_part = if vertical {
                    vshift.concat(text_part)
                } else {
                    text_part
                };
                let user_stroke = text_stroke.clone().and_then(|stroke| {
                    let tp = Transform::from_row(
                        text_part.a as f32,
                        text_part.b as f32,
                        text_part.c as f32,
                        text_part.d as f32,
                        text_part.e as f32,
                        text_part.f as f32,
                    );
                    let ctm = Transform::from_row(
                        gs.ctm.a as f32,
                        gs.ctm.b as f32,
                        gs.ctm.c as f32,
                        gs.ctm.d as f32,
                        gs.ctm.e as f32,
                        gs.ctm.f as f32,
                    )
                    .post_concat(self.user_to_pix)
                    .post_translate(0.0, snap);
                    path.clone().transform(tp).map(|p| (p, ctm, stroke))
                });
                if let Some((path, full, stroke)) = user_stroke {
                    let path = &path;
                    if gs.stroke_space.is_pattern() {
                        pattern_stroke = Some((path.clone(), full, stroke));
                    } else {
                        let mut p = Paint {
                            anti_alias: true,
                            blend_mode: gs.blend_mode,
                            ..Default::default()
                        };
                        let c = gs.stroke_color.with_alpha(gs.stroke_alpha);
                        p.set_color(tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a));
                        device_extent(path, full, self.pixmap.width(), self.pixmap.height(), true)?;
                        if gs.line_width == 0.0 && self.texel_scale > 1.0 {
                            hairline_stroke = Some((path.clone(), full, p, stroke));
                        } else {
                            let stroke = bounded_stroke(
                                &stroke,
                                full,
                                path,
                                self.pixmap.width(),
                                self.pixmap.height(),
                            )?;
                            stroke_bounded(
                                self.pixmap,
                                &mut self.dash_work,
                                path,
                                &p,
                                &stroke,
                                gs.dash.as_ref().map_or(&[][..], |d| &d.0),
                                full,
                                gs.clip.as_deref().map(|m| &m.mask),
                            )?;
                        }
                    }
                }
                // mode 3: invisible — paint nothing, still advance.
                if t.render_mode >= 4 {
                    // Clipping modes 4–7: the outline joins the text
                    // clip (device space) applied at ET.
                    if let Some(dev) = path.clone().transform(exact) {
                        self.text_clip
                            .get_or_insert_with(PathBuilder::new)
                            .push_path(&dev);
                    }
                }
            }
        }
        // Record the extraction event before advancing — the char's
        // origin is the *current* Tm translation, and its advance is
        // what we are about to add.
        if let Some(buf) = self.extract.as_mut().filter(|_| record) {
            let w0 = font.width(code);
            let tw = if font.is_space_code(code) {
                t.word_spacing
            } else {
                0.0
            };
            // §9.4.4's tx mapped into Trm's glyph-space units. The
            // advance matrix applies ×Tfs·Th, so unscaled spacing
            // (Tc, Tw — which join tx *after* the ×Tfs) must be
            // divided by Tfs here to land at the right page-space
            // distance:
            //   page_tx = (w0/1000 − Tj/1000)·Tfs·Th + (Tc + Tw)·Th
            //           = (w0/1000 − Tj/1000 + (Tc + Tw)/Tfs)·Tfs·Th
            let tx_text = w0 / 1000.0 - tj_adjust / 1000.0 + (t.char_spacing + tw) / t.font_size;
            let trm = Matrix::new(t.font_size * t.h_scale, 0.0, 0.0, t.font_size, 0.0, t.rise)
                .concat(self.text_tm)
                .concat(gs.ctm);
            let origin = trm.transform(0.0, 0.0);
            let (ax, ay) = if vertical {
                // ty = (w1 − Tj/1000)·Tfs + Tc + Tw, no horizontal scale.
                let ty_text =
                    w1y / 1000.0 - tj_adjust / 1000.0 + (t.char_spacing + tw) / t.font_size;
                let unscaled = Matrix::new(t.font_size, 0.0, 0.0, t.font_size, 0.0, t.rise)
                    .concat(self.text_tm)
                    .concat(gs.ctm);
                unscaled.transform(0.0, ty_text)
            } else {
                trm.transform(tx_text, 0.0)
            };
            let advance = (ax - origin.0, ay - origin.1);
            let trm = if vertical { vshift.concat(trm) } else { trm };
            // Glyph bounds: the outline's user-space axis-aligned bbox,
            // or None if the glyph has no outline (e.g. space). Reuses
            // the outline already built above — a second parse of the
            // glyph program would only duplicate work.
            let bounds = glyph_path.as_ref().map(|p| {
                let b = p.bounds();
                let (x0, y0) = trm.transform(b.left() as f64, b.top() as f64);
                let (x1, y1) = trm.transform(b.right() as f64, b.bottom() as f64);
                let (x2, y2) = trm.transform(b.left() as f64, b.bottom() as f64);
                let (x3, y3) = trm.transform(b.right() as f64, b.top() as f64);
                (
                    x0.min(x1).min(x2).min(x3),
                    y0.min(y1).min(y2).min(y3),
                    x0.max(x1).max(x2).max(x3),
                    y0.max(y1).max(y2).max(y3),
                )
            });
            let (unicode, resolved_via) = crate::text_extract::resolve_unicode(font, code);
            // §14.9.4: inside an /ActualText span the replacement text
            // stands for the shown characters.
            let (unicode, resolved_via) = match &actual {
                Some(t) => (
                    Some(t.clone()),
                    crate::text_extract::ResolveKind::ActualText,
                ),
                None => (unicode, resolved_via),
            };
            if let Some(s) = &unicode {
                self.extract_unicode_bytes = self
                    .extract_unicode_bytes
                    .checked_add(s.len() as u64)
                    .ok_or(Error::LimitExceeded {
                        limit: "max_extracted_unicode_bytes",
                        max: self.limits.max_extracted_unicode_bytes,
                    })?;
                if self.extract_unicode_bytes > self.limits.max_extracted_unicode_bytes {
                    return Err(Error::LimitExceeded {
                        limit: "max_extracted_unicode_bytes",
                        max: self.limits.max_extracted_unicode_bytes,
                    });
                }
            }
            buf.push(crate::text_extract::CharInfo {
                code: crate::font::unpack_code_for_font(font, code),
                unicode,
                resolved_via,
                origin,
                advance,
                bounds,
                render_mode: t.render_mode as u8,
                font_size: t.font_size,
                rise: t.rise,
                tj_adjust,
                in_text: true,
            });
        }

        // Advance the text matrix (§9.4.4). w0 is the char's width in
        // 1/1000-em units → glyph displacement in text space is
        // w0/1000 × Tfs (plus spacing) × Th.
        let w0 = font.width(code);
        let tw = if font.is_space_code(code) {
            t.word_spacing
        } else {
            0.0
        };
        let adv = if vertical {
            let ty = (w1y / 1000.0 - tj_adjust / 1000.0) * t.font_size + t.char_spacing + tw;
            Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, ty)
        } else {
            let tx = ((w0 / 1000.0 - tj_adjust / 1000.0) * t.font_size + t.char_spacing + tw)
                * t.h_scale;
            Matrix::new(1.0, 0.0, 0.0, 1.0, tx, 0.0)
        };
        self.text_tm = adv.concat(self.text_tm);
        // Paint a pattern-filled glyph now that the text-state borrow
        // is over (the path and its transform were captured above).
        if let Some((p, full)) = pattern_fill {
            if let Some(pat) = self.gs.fill_pattern.clone() {
                self.fill_path_with_pattern(pat, &p, FillRule::Winding, full)?;
            }
        }
        if let Some((p, full, stroke)) = pattern_stroke {
            self.stroke_path_with_pattern(&p, &stroke, full)?;
        }
        if let Some((p, full, paint, stroke)) = hairline_stroke {
            self.stroke_device_hairline(&p, &paint, &stroke, full)?;
        }
        Ok(())
    }

    /// The user-space shift that puts a Type 3 glyph's origin on whole
    /// device pixels, as Splash places the glyphs it caches: an
    /// uncoloured glyph (`d1`, no `q`/`Q` before it) whose `d1` box fits
    /// the cache cell Splash sizes from `/FontBBox` is rasterised once
    /// with its origin on a pixel and drawn at the floored device
    /// origin, x and y. Other glyphs are drawn where they fall, as are
    /// rotated or skewed, pattern-filled, nested and pattern-cell ones.
    /// `self.gs.ctm` is the glyph-space → user-space matrix.
    fn type3_snap(&self, t3: &crate::font::Type3Font, ops: &[Operation]) -> Option<(f64, f64)> {
        if self.type3_depth > 0 || self.pattern_depth > 0 || self.gs.fill_space.is_pattern() {
            return None;
        }
        let [llx, lly, urx, ury] = ops.iter().find_map(|op| match op {
            Operation::Type3SetWidthAndBox {
                llx, lly, urx, ury, ..
            } => Some(Some([*llx, *lly, *urx, *ury])),
            Operation::Type3SetWidth { .. } | Operation::SaveState | Operation::RestoreState => {
                Some(None)
            }
            _ => None,
        })??;
        let u = self.user_to_pix_exact;
        let d = self.gs.ctm.concat(u);
        if d.b != 0.0 || d.c != 0.0 || !d.is_finite() {
            return None;
        }
        let (xt, yt) = d.transform(0.0, 0.0);
        let bounds = |b: [f64; 4]| {
            let (x0, y0) = d.transform(b[0], b[1]);
            let (x1, y1) = d.transform(b[2], b[3]);
            (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
        };
        // The cache cell (SplashOutputDev::beginType3Char).
        let (x_min, y_min, x_max, y_max) = match t3.font_bbox() {
            Some(b) => bounds(b),
            None => (xt - 5.0, yt + 15.0 - 45.0, xt + 25.0, yt + 15.0),
        };
        let gx = (x_min - xt).floor() - 2.0;
        let gy = (y_min - yt).floor() - 2.0;
        let (mut gw, mut gh) = (
            x_max.ceil() - x_min.floor() + 4.0,
            y_max.ceil() - y_min.floor() + 4.0,
        );
        if gw <= 0.0 || gh <= 0.0 || gw * gh > 100_000.0 {
            (gw, gh) = (100.0, 100.0);
        }
        let (x_min, y_min, x_max, y_max) = bounds([llx, lly, urx, ury]);
        if x_min - xt < gx || y_min - yt < gy || x_max - xt > gx + gw || y_max - yt > gy + gh {
            return None;
        }
        // Device shift → user shift through the inverse of the linear
        // part of user → device.
        let (sx, sy) = (xt.floor() - xt, yt.floor() - yt);
        let det = u.a * u.d - u.b * u.c;
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        Some(((sx * u.d - sy * u.c) / det, (sy * u.a - sx * u.b) / det))
    }

    /// Show a `/Type3` glyph — execute its `/CharProcs` content stream
    /// like a miniature Form XObject (§9.6.4).
    ///
    /// The CharProc paints in *glyph space*, transformed into text
    /// space by `/FontMatrix` and then by the same text-rendering
    /// matrix the outline path uses:
    ///   glyph → text:    /FontMatrix
    ///   text → render:   Trm = [Tfs·Th 0 0 Tfs 0 Trise] × Tm
    ///   render → page:   CTM
    /// So the CharProc runs under `ctm × trm × font_matrix`.
    ///
    /// `d0`/`d1` inside the stream set the glyph's width/bbox — we take
    /// the authoritative advance from `/Widths` regardless (§9.6.4.1
    /// says they must agree; the font dict wins on conflict) and use
    /// `d1`'s bbox (or the font's `/FontBBox`) for extraction bounds.
    fn show_type3_glyph(
        &mut self,
        font: &crate::font::Font,
        code: u32,
        tj_adjust: f64,
    ) -> Result<(), Error> {
        let t3 = font.as_type3().expect("checked by caller");
        let font_matrix = t3.font_matrix();

        // Copy the text-state scalars we need up front — `self.gs` is
        // mutated below (pushed/run/restored), so a live &mut borrow of
        // `gs.text` can't be held across the CharProc execution.
        let font_size = self.gs.text.font_size;
        let h_scale = self.gs.text.h_scale;
        let rise = self.gs.text.rise;
        let render_mode = self.gs.text.render_mode;
        if render_mode >= 4 && !self.extraction_only {
            // A CharProc paints arbitrary content, not an outline;
            // there is no glyph shape to clip with (§9.3.6 leaves it
            // to the implementation, so refuse rather than guess).
            return Err(Error::Unsupported {
                feature: "text rendering mode",
                detail: format!("Tr {render_mode} (clipping) with a Type 3 font"),
            });
        }
        let char_spacing = self.gs.text.char_spacing;
        let word_spacing = self.gs.text.word_spacing;

        // Resolve the CharProc for this code (encoding → name → stream).
        let charproc = t3.charproc(self.doc, code as u8)?;

        // Text→render matrix, identical to the outline path's Trm.
        let trm = Matrix::new(font_size * h_scale, 0.0, 0.0, font_size, 0.0, rise)
            .concat(self.text_tm)
            .concat(self.gs.ctm);

        // The transform under which the CharProc's glyph-space
        // coordinates land on the page. `font_matrix` maps glyph →
        // text space and is applied *first*; `trm` then maps text →
        // page (§9.6.5: glyph → text → device). `concat` applies
        // `self` before its argument, so the order here is
        // `font_matrix` then `trm` — composing them the other way
        // round scales the Tm/CTM translation by the FontMatrix and
        // draws every glyph at the page origin.
        let glyph_ctm = font_matrix.concat(trm);

        // ---- paint the CharProc -----------------------------------
        if let Some((cdict, craw)) = charproc {
            if !self.extraction_only && self.hidden == 0 {
                // Bound nesting — a Type3 CharProc may itself contain a
                // `Tf` + `Tj` invoking another (or the same) Type3
                // font. Count it against the XObject depth budget so a
                // self-referential CharProc can't recurse forever.
                if self.xobject_depth >= self.limits.max_xobject_depth {
                    return Err(Error::LimitExceeded {
                        limit: "max_xobject_depth",
                        max: self.limits.max_xobject_depth as u64,
                    });
                }
                if self.gs_stack.len() >= self.limits.max_gsave_depth {
                    return Err(Error::LimitExceeded {
                        limit: "max_gsave_depth",
                        max: self.limits.max_gsave_depth as u64,
                    });
                }
                self.gs_stack.push(self.gs.clone());
                let saved_resources = match t3.resources() {
                    Some(r) => self.swap_resources(r.clone()),
                    None => self.resources.clone(), // inherit caller's
                };
                self.gs.ctm = glyph_ctm;
                let saved_pattern_base = std::mem::replace(&mut self.pattern_base, glyph_ctm);
                // A CharProc is its own scope: it may legitimately
                // contain `BT … ET` (nested Type3, Type3-in-Type3), so
                // the parent's text state must not leak in. Save and
                // clear `in_text` for the nested run, restore after —
                // with the text and line matrices, which a nested BT
                // resets and a nested Tj advances (they are not part of
                // the graphics state the gs stack restores).
                let saved_in_text = self.in_text;
                let saved_tm = (self.text_tm, self.text_tlm);
                let saved_text_clip = self.text_clip.take();
                self.in_text = false;
                let run_result = (|| {
                    let decoded = self.doc.decode_stream(&cdict, &craw)?;
                    let ops = {
                        let mut warnings = Vec::new();
                        let ops = crate::content::parse_content_stream(
                            self.doc,
                            &[decoded],
                            self.limits,
                            self.doc.recovery_mode(),
                            &mut warnings,
                        )?;
                        for w in warnings {
                            self.doc.push_warning(w);
                        }
                        ops
                    };
                    if let Some((dx, dy)) = self.type3_snap(t3, &ops) {
                        self.gs.ctm.e += dx;
                        self.gs.ctm.f += dy;
                        self.pattern_base = self.gs.ctm;
                    }
                    self.xobject_depth += 1;
                    self.type3_depth += 1;
                    let r = self.run(&ops);
                    self.type3_depth -= 1;
                    self.xobject_depth -= 1;
                    r
                })();
                self.in_text = saved_in_text;
                (self.text_tm, self.text_tlm) = saved_tm;
                self.text_clip = saved_text_clip;
                self.pattern_base = saved_pattern_base;
                self.swap_resources(saved_resources);
                self.gs = self.gs_stack.pop().expect("pushed above");
                run_result?;
            }
        }

        // ---- extraction record -------------------------------------
        let record = self.hidden == 0;
        let actual = self.take_actual_text();
        if let Some(buf) = self.extract.as_mut().filter(|_| record) {
            let w0 = font.width(code);
            let tw = if font.is_space_code(code) {
                word_spacing
            } else {
                0.0
            };
            let tx_text = w0 / 1000.0 - tj_adjust / 1000.0 + (char_spacing + tw) / font_size;
            let origin = trm.transform(0.0, 0.0);
            let (ax, ay) = trm.transform(tx_text, 0.0);
            let advance = (ax - origin.0, ay - origin.1);
            // Bounds: a CharProc's ink extent isn't cheaply known
            // without running it — the extraction record leaves it
            // None (callers treat it like a space/.notdef bound).
            let bounds = None;
            let (unicode, resolved_via) = crate::text_extract::resolve_unicode(font, code);
            // §14.9.4: inside an /ActualText span the replacement text
            // stands for the shown characters.
            let (unicode, resolved_via) = match &actual {
                Some(t) => (
                    Some(t.clone()),
                    crate::text_extract::ResolveKind::ActualText,
                ),
                None => (unicode, resolved_via),
            };
            if let Some(s) = &unicode {
                self.extract_unicode_bytes = self
                    .extract_unicode_bytes
                    .checked_add(s.len() as u64)
                    .ok_or(Error::LimitExceeded {
                        limit: "max_extracted_unicode_bytes",
                        max: self.limits.max_extracted_unicode_bytes,
                    })?;
                if self.extract_unicode_bytes > self.limits.max_extracted_unicode_bytes {
                    return Err(Error::LimitExceeded {
                        limit: "max_extracted_unicode_bytes",
                        max: self.limits.max_extracted_unicode_bytes,
                    });
                }
            }
            buf.push(crate::text_extract::CharInfo {
                code: crate::font::unpack_code_for_font(font, code),
                unicode,
                resolved_via,
                origin,
                advance,
                bounds,
                render_mode: render_mode as u8,
                font_size,
                rise,
                tj_adjust,
                in_text: true,
            });
        }

        // ---- advance -----------------------------------------------
        let w0 = font.width(code);
        let tw = if font.is_space_code(code) {
            word_spacing
        } else {
            0.0
        };
        let tx = ((w0 / 1000.0 - tj_adjust / 1000.0) * font_size + char_spacing + tw) * h_scale;
        let adv = Matrix::new(1.0, 0.0, 0.0, 1.0, tx, 0.0);
        self.text_tm = adv.concat(self.text_tm);
        Ok(())
    }

    fn paint_path(&mut self, kind: PaintKind) -> Result<(), Error> {
        if self.extraction_only {
            // Nothing is rasterised; only a pending W/W* needs to be
            // consumed so path-object bookkeeping stays consistent.
            self.path.pending_clip = None;
            self.path.reset();
            return Ok(());
        }
        if self.hidden > 0 {
            // Hidden optional content paints nothing; its clipping
            // path still takes effect (§8.11.3.1 — only painting is
            // suppressed).
            if self.path.pending_clip.is_some() {
                self.install_clip()?;
            }
            self.path.reset();
            return Ok(());
        }
        // §8.5.4: the clip is intersected *after* the path is painted.
        // So we paint first (under the pre-W clip), then install the
        // pending clip for subsequent painting.
        if self.path.is_empty() && self.path.pending_clip.is_none() {
            self.path.reset();
            return Ok(());
        }
        // The path is in user space; the combined `CTM × page→pixmap`
        // transform is passed to fill/stroke so the stroke outline and
        // the path are transformed together (§8.4.3.2/§8.4.4: line
        // width and dash lengths are in user units).
        let ts = self.paint_ts()?;
        let Some(path) = self.path.builder.clone().finish() else {
            // Empty path — still consume a pending clip if present.
            if self.path.pending_clip.is_some() {
                self.install_clip()?;
            }
            self.path.reset();
            return Ok(());
        };

        let mut paint = Paint {
            anti_alias: true,
            blend_mode: self.gs.blend_mode,
            ..Default::default()
        };

        let stroked = !matches!(kind, PaintKind::Fill(_));
        let extent = device_extent(
            &path,
            ts,
            self.pixmap.width(),
            self.pixmap.height(),
            stroked,
        )?;
        if extent == Extent::Outside {
            // A fill entirely off the pixmap paints nothing; a pending
            // clip still applies (it empties the clip).
            if self.path.pending_clip.is_some() {
                self.install_clip()?;
            }
            self.path.reset();
            return Ok(());
        }
        let stroke = match kind {
            PaintKind::Fill(_) => gs_stroke(&self.gs),
            _ => bounded_stroke(
                &gs_stroke(&self.gs),
                ts,
                &path,
                self.pixmap.width(),
                self.pixmap.height(),
            )?,
        };

        // Stroke adjustment (§10.7.5): axis-aligned rectangles and
        // straight strokes get edges on whole pixels. Pattern paint and
        // other shapes are drawn exactly.
        let adjust = self.gs.stroke_adjust && self.texel_scale == 1.0;
        let adjusted_fill = match kind {
            PaintKind::Fill(_) | PaintKind::FillStroke(_)
                if adjust && !self.gs.fill_space.is_pattern() =>
            {
                adjusted_rect_fill(&path, ts)
            }
            _ => None,
        };
        let adjusted_stroke = match kind {
            PaintKind::Stroke | PaintKind::FillStroke(_)
                if adjust && !self.gs.stroke_space.is_pattern() =>
            {
                adjusted_stroke(&path, ts, &self.gs)
            }
            _ => None,
        };
        if let Some(dev) = &adjusted_fill {
            paint.set_color(ts_color(self.gs.fill_color.with_alpha(self.gs.fill_alpha)));
            self.pixmap.fill_path(
                dev,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                self.gs.clip_mask(),
            );
        }
        if let Some(dev) = &adjusted_stroke {
            paint.set_color(ts_color(
                self.gs.stroke_color.with_alpha(self.gs.stroke_alpha),
            ));
            if adjusted_fill.is_none() {
                if let PaintKind::FillStroke(rule) = kind {
                    // The fill is not a rectangle: paint it exactly first.
                    let mut fp = paint.clone();
                    fp.set_color(ts_color(self.gs.fill_color.with_alpha(self.gs.fill_alpha)));
                    if self.gs.fill_space.is_pattern() {
                        if let Some(pat) = self.gs.fill_pattern.clone() {
                            self.fill_path_with_pattern(pat, &path, rule, ts)?;
                        }
                    } else {
                        self.pixmap
                            .fill_path(&path, &fp, rule, ts, self.gs.clip_mask());
                    }
                }
            }
            self.pixmap.fill_path(
                dev,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                self.gs.clip_mask(),
            );
        }
        let kind = match (kind, adjusted_fill.is_some(), adjusted_stroke.is_some()) {
            (_, _, true) => None,
            (PaintKind::Fill(_), true, _) => None,
            (PaintKind::FillStroke(_), true, false) => Some(PaintKind::Stroke),
            (k, _, _) => Some(k),
        };
        match kind {
            None => {}
            Some(PaintKind::Stroke) => {
                if self.gs.stroke_space.is_pattern() {
                    self.stroke_path_with_pattern(&path, &stroke, ts)?;
                } else {
                    paint.set_color(ts_color(
                        self.gs.stroke_color.with_alpha(self.gs.stroke_alpha),
                    ));
                    if self.gs.line_width == 0.0 && self.texel_scale > 1.0 {
                        self.stroke_device_hairline(&path, &paint, &stroke, ts)?;
                    } else {
                        stroke_bounded(
                            self.pixmap,
                            &mut self.dash_work,
                            &path,
                            &paint,
                            &stroke,
                            self.gs.dash.as_ref().map_or(&[][..], |d| &d.0),
                            ts,
                            self.gs.clip_mask(),
                        )?;
                    }
                }
            }
            Some(PaintKind::Fill(rule)) => {
                if self.gs.fill_space.is_pattern() {
                    if let Some(pat) = self.gs.fill_pattern.clone() {
                        self.fill_path_with_pattern(pat, &path, rule, ts)?;
                    }
                } else {
                    paint.set_color(ts_color(self.gs.fill_color.with_alpha(self.gs.fill_alpha)));
                    self.pixmap
                        .fill_path(&path, &paint, rule, ts, self.gs.clip_mask());
                }
            }
            Some(PaintKind::FillStroke(rule)) => {
                if self.gs.fill_space.is_pattern() {
                    if let Some(pat) = self.gs.fill_pattern.clone() {
                        self.fill_path_with_pattern(pat, &path, rule, ts)?;
                    }
                } else {
                    paint.set_color(ts_color(self.gs.fill_color.with_alpha(self.gs.fill_alpha)));
                    self.pixmap
                        .fill_path(&path, &paint, rule, ts, self.gs.clip_mask());
                }
                if self.gs.stroke_space.is_pattern() {
                    self.stroke_path_with_pattern(&path, &stroke, ts)?;
                } else {
                    paint.set_color(ts_color(
                        self.gs.stroke_color.with_alpha(self.gs.stroke_alpha),
                    ));
                    if self.gs.line_width == 0.0 && self.texel_scale > 1.0 {
                        self.stroke_device_hairline(&path, &paint, &stroke, ts)?;
                    } else {
                        stroke_bounded(
                            self.pixmap,
                            &mut self.dash_work,
                            &path,
                            &paint,
                            &stroke,
                            self.gs.dash.as_ref().map_or(&[][..], |d| &d.0),
                            ts,
                            self.gs.clip_mask(),
                        )?;
                    }
                }
            }
        }
        // §8.5.4: the clip is updated *after* the path is painted.
        // Install a pending W/W* clip now that the path has been
        // painted under the pre-W clip.
        if self.path.pending_clip.is_some() {
            self.install_clip()?;
        }
        self.path.reset();
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum PaintKind {
    Stroke,
    Fill(FillRule),
    FillStroke(FillRule),
}

/// The largest minification (source samples per device pixel and
/// axis) that images are area-averaged at: at most (8 + 1)² samples
/// per device pixel.
const MAX_AREA_DENSITY: f32 = 8.0;

/// For each device pixel `d` in `d0..d1` along one axis of an image
/// drawn without rotation or skew, the source samples its footprint
/// covers: the first index and each one's share of the pixel. The
/// footprint is `[scale·d + off, scale·(d+1) + off]` in the unit square
/// (flipped for y, §8.9.4), times `n` samples; shares outside the image
/// are left out, so they sum to the fraction of the pixel it covers.
fn footprints(
    d0: i32,
    d1: i32,
    scale: f32,
    off: f32,
    n: usize,
    flip: bool,
) -> Vec<(usize, Vec<f64>)> {
    (d0..d1)
        .map(|d| {
            let a = (scale as f64) * d as f64 + off as f64;
            let b = (scale as f64) * (d + 1) as f64 + off as f64;
            let (a, b) = if flip { (1.0 - a, 1.0 - b) } else { (a, b) };
            let (s0, s1) = (a.min(b) * n as f64, a.max(b) * n as f64);
            let span = (s1 - s0).max(1e-9);
            let first = (s0.floor().max(0.0) as usize).min(n);
            let last = (s1.ceil().max(0.0) as usize).min(n);
            let w = (first..last.max(first))
                .map(|i| (s1.min(i as f64 + 1.0) - s0.max(i as f64)).max(0.0) / span)
                .collect();
            (first, w)
        })
        .collect()
}

/// Stroke adjustment of two parallel device-space edges (§10.7.5): each
/// is moved to the nearest pixel boundary, keeping them at least one
/// pixel apart — the rule Splash applies to its stroke-adjust hints.
fn adjust_edges(a: f64, b: f64) -> (f64, f64) {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let x0 = (lo + 0.5).floor();
    let mut x1 = (hi + 0.5).floor();
    if x1 == x0 {
        x1 += 1.0;
    }
    (x0, x1)
}

/// A subpath's points and whether it is closed.
type Polyline = (Vec<(f64, f64)>, bool);

/// The path's subpaths as user-space polylines with their closed flag;
/// `None` when a subpath has a curve.
fn polylines(path: &tiny_skia::Path) -> Option<Vec<Polyline>> {
    use tiny_skia::PathSegment;
    let mut out: Vec<Polyline> = Vec::new();
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => out.push((vec![(p.x as f64, p.y as f64)], false)),
            PathSegment::LineTo(p) => out.last_mut()?.0.push((p.x as f64, p.y as f64)),
            PathSegment::Close => out.last_mut()?.1 = true,
            PathSegment::QuadTo(..) | PathSegment::CubicTo(..) => return None,
        }
    }
    for (pts, closed) in out.iter_mut() {
        if pts.len() > 2 && pts.first() == pts.last() {
            pts.pop();
            *closed = true;
        }
    }
    Some(out)
}

fn dev(ts: Transform, (x, y): (f64, f64)) -> (f64, f64) {
    (
        ts.sx as f64 * x + ts.kx as f64 * y + ts.tx as f64,
        ts.ky as f64 * x + ts.sy as f64 * y + ts.ty as f64,
    )
}

/// The device-space box of four points forming an axis-aligned
/// rectangle in device space, edges in path order.
fn device_box(d: &[(f64, f64)]) -> Option<[f64; 4]> {
    let [a, b, c, e] = <[(f64, f64); 4]>::try_from(d).ok()?;
    let ok = (a.0 == b.0 && c.0 == e.0 && b.1 == c.1 && e.1 == a.1)
        || (a.1 == b.1 && c.1 == e.1 && b.0 == c.0 && e.0 == a.0);
    ok.then(|| {
        let xs = [a.0, b.0, c.0, e.0];
        let ys = [a.1, b.1, c.1, e.1];
        let f = |v: &[f64; 4], m: fn(f64, f64) -> f64| v.iter().copied().reduce(m).unwrap();
        [
            f(&xs, f64::min),
            f(&ys, f64::min),
            f(&xs, f64::max),
            f(&ys, f64::max),
        ]
    })
}

fn rect_path(x0: f64, y0: f64, x1: f64, y1: f64) -> Option<tiny_skia::Path> {
    let r = tiny_skia::Rect::from_ltrb(x0 as f32, y0 as f32, x1 as f32, y1 as f32)?;
    Some(PathBuilder::from_rect(r))
}

/// A fill of one axis-aligned rectangle under stroke adjustment: the
/// device-space rectangle with adjusted edges (Splash adjusts a filled
/// path of one four-point subpath the same way).
fn adjusted_rect_fill(path: &tiny_skia::Path, ts: Transform) -> Option<tiny_skia::Path> {
    let subs = polylines(path)?;
    let [(pts, _)] = subs.as_slice() else {
        return None;
    };
    let d: Vec<(f64, f64)> = pts.iter().map(|&p| dev(ts, p)).collect();
    let [x0, y0, x1, y1] = device_box(&d)?;
    let (x0, x1) = adjust_edges(x0, x1);
    let (y0, y1) = adjust_edges(y0, y1);
    rect_path(x0, y0, x1, y1)
}

/// A stroke under stroke adjustment, as device-space rectangles: every
/// subpath must be one axis-aligned segment with butt or projecting
/// caps, or an axis-aligned closed rectangle with miter joins; no dash.
/// Each segment's two side edges (and a single segment's two cap
/// edges) are adjusted, as Splash's stroke-adjust hints do. `None`
/// leaves the stroke exact.
fn adjusted_stroke(
    path: &tiny_skia::Path,
    ts: Transform,
    gs: &GraphicsState,
) -> Option<tiny_skia::Path> {
    if gs.dash.is_some() {
        return None;
    }
    let hw = gs.line_width.abs() / 2.0;
    // Device-space half-width across, and half-extent along, a user
    // segment p→q.
    let halves = |p: (f64, f64), q: (f64, f64), horizontal: bool| -> Option<(f64, f64)> {
        let (ux, uy) = (q.0 - p.0, q.1 - p.1);
        let len = (ux * ux + uy * uy).sqrt();
        if len == 0.0 || !len.is_finite() {
            return None;
        }
        let (nx, ny) = (-uy / len * hw, ux / len * hw);
        let n = (
            ts.sx as f64 * nx + ts.kx as f64 * ny,
            ts.ky as f64 * nx + ts.sy as f64 * ny,
        );
        let (ax, ay) = (ux / len * hw, uy / len * hw);
        let a = (
            ts.sx as f64 * ax + ts.kx as f64 * ay,
            ts.ky as f64 * ax + ts.sy as f64 * ay,
        );
        Some(if horizontal {
            (n.1.abs(), a.0.abs())
        } else {
            (n.0.abs(), a.1.abs())
        })
    };
    let mut pb = PathBuilder::new();
    for (pts, closed) in polylines(path)? {
        let d: Vec<(f64, f64)> = pts.iter().map(|&p| dev(ts, p)).collect();
        match (d.len(), closed) {
            (2, false) => {
                let (a, b) = (d[0], d[1]);
                let horizontal = a.1 == b.1 && a.0 != b.0;
                if !horizontal && !(a.0 == b.0 && a.1 != b.1) {
                    return None;
                }
                let (across, along) = halves(pts[0], pts[1], horizontal)?;
                let ext = match gs.line_cap {
                    0 => 0.0,
                    2 => along,
                    _ => return None,
                };
                let r = if horizontal {
                    let (x0, x1) = adjust_edges(a.0.min(b.0) - ext, a.0.max(b.0) + ext);
                    let (y0, y1) = adjust_edges(a.1 - across, a.1 + across);
                    [x0, y0, x1, y1]
                } else {
                    let (x0, x1) = adjust_edges(a.0 - across, a.0 + across);
                    let (y0, y1) = adjust_edges(a.1.min(b.1) - ext, a.1.max(b.1) + ext);
                    [x0, y0, x1, y1]
                };
                pb.push_rect(tiny_skia::Rect::from_ltrb(
                    r[0] as f32,
                    r[1] as f32,
                    r[2] as f32,
                    r[3] as f32,
                )?);
            }
            (4, true) => {
                // Miter joins at right angles (a miter limit below √2
                // bevels them).
                if gs.line_join != 0 || gs.miter_limit < std::f64::consts::SQRT_2 {
                    return None;
                }
                let [bx0, by0, bx1, by1] = device_box(&d)?;
                // Side widths from the user-space sides.
                let mut wx = None;
                let mut wy = None;
                for i in 0..4 {
                    let (p, q) = (pts[i], pts[(i + 1) % 4]);
                    let horizontal = d[i].1 == d[(i + 1) % 4].1;
                    let (across, _) = halves(p, q, horizontal)?;
                    if horizontal {
                        wy = Some(across);
                    } else {
                        wx = Some(across);
                    }
                }
                let (wx, wy) = (wx?, wy?);
                let (l0, l1) = adjust_edges(bx0 - wx, bx0 + wx);
                let (r0, r1) = adjust_edges(bx1 - wx, bx1 + wx);
                let (t0, t1) = adjust_edges(by0 - wy, by0 + wy);
                let (b0, b1) = adjust_edges(by1 - wy, by1 + wy);
                for [x0, y0, x1, y1] in [
                    [l0, t0, r1, t1],
                    [l0, b0, r1, b1],
                    [l0, t0, l1, b1],
                    [r0, t0, r1, b1],
                ] {
                    pb.push_rect(tiny_skia::Rect::from_ltrb(
                        x0 as f32, y0 as f32, x1 as f32, y1 as f32,
                    )?);
                }
            }
            _ => return None,
        }
    }
    pb.finish()
}

/// How a form's transparency group is rendered (see `do_form`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupMode {
    /// Not a transparency group.
    None,
    /// Painted directly on the current pixmap.
    Inline,
    /// Painted offscreen, composited afterwards (see `run_in_layer`);
    /// `knockout` composites each object against the group's initial
    /// backdrop (§11.4.8, `run_knockout`).
    Layer { isolated: bool, knockout: bool },
}

/// A transparency group's blending colour space (/CS).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BlendSpace {
    /// No /CS: the parent's.
    Inherited,
    Cmyk,
    Other,
}

/// The interpreter's state outside the graphics state — what a content
/// stream changes and restores as it runs — read by
/// `Renderer::interp_mark`: a pass abandoned part-way (an error unwinds
/// it) is undone with it before the region is painted again.
struct InterpMark {
    path: CurrentPath,
    in_text: bool,
    text_clip: Option<PathBuilder>,
    text_tm: Matrix,
    text_tlm: Matrix,
    resources: Object,
    xobject_depth: u32,
    xobject_stack: usize,
    pattern_base: Matrix,
    pattern_depth: u32,
    type3_depth: u32,
    pattern_stack: usize,
    uncolored_depth: u32,
    knockout_shape: u32,
    texel_scale: f64,
    device_to_target: Transform,
    user_to_pix: Transform,
    user_to_pix_exact: Matrix,
    oc_include_hidden: bool,
    mc_stack: Vec<McFrame>,
    hidden: u32,
    layer_bytes: u64,
}

/// What `Renderer::work_mark` reads: the reports a painting adds and
/// the document's warnings and caches — not the work it did. The work
/// budgets (Do invocations, text codes, pattern tiles, dashed-stroke
/// work, the document's decoded bytes and reference resolutions) count
/// every pass and every abandoned attempt: they bound the work a render
/// really does, so nothing is refunded.
struct RendererMark {
    substitutions: usize,
    color_approximations: usize,
    image_approximations: usize,
    /// The painting's object cache as it was: a repeat reads again what
    /// was read since, recording its warnings again.
    xobjects: ObjectCache,
    doc: crate::document::WorkMark,
}

/// `r` failed on the render buffer budget.
fn is_buffer_budget<T>(r: &Result<T, Error>) -> bool {
    matches!(
        r,
        Err(Error::LimitExceeded {
            limit: "max_render_buffer_bytes",
            ..
        })
    )
}

/// Nesting of DeviceCMYK two-pass regions: a page or group, and one
/// inside a soft mask computed within it. Each level doubles the work
/// of what it contains.
const MAX_CMYK_REGIONS: u32 = 2;

/// DeviceCMYK as a blending space: itself, or an ICCBased N = 4 space
/// whose profile is not evaluated (its colours render through the
/// alternate, DeviceCMYK).
fn is_cmyk_blend_space(cs: &ColorSpace) -> bool {
    match cs {
        ColorSpace::DeviceCMYK => true,
        ColorSpace::IccBased {
            n: 4,
            profile,
            alternate,
            ..
        } => profile.is_none() && is_cmyk_blend_space(alternate),
        _ => false,
    }
}

/// §11.3.4 / §10.3.5: the two passes of a DeviceCMYK group → its RGB
/// result, in place in `cmy`; `false` (nothing changed) unless both
/// have the same alpha and the K pass's three channels are equal at
/// every pixel (same shapes, opacity and blend per channel). Per pixel
/// with α > 0:
/// C = 1 − r₁/α, M = 1 − g₁/α, Y = 1 − b₁/α, K = 1 − r₂/α, converted by
/// §10.3.5 and premultiplied again. α = 0 stays transparent.
fn combine_cmyk(cmy: &mut Pixmap, k: &Pixmap) -> bool {
    // The passes paint the same shapes with the same opacity: their
    // alpha agrees everywhere, or they cannot be combined.
    if cmy
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(k.data().as_chunks::<4>().0)
        .any(|(p, q)| p[3] != q[3] || q[0] != q[1] || q[0] != q[2])
    {
        return false;
    }
    for (p, q) in cmy
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(k.data().as_chunks::<4>().0)
    {
        let a = p[3];
        if a == 0 {
            *p = [0; 4];
            continue;
        }
        let af = a as f64;
        let un = |v: u8| (v as f64 / af).min(1.0);
        let cmyk = [
            1.0 - un(p[0]),
            1.0 - un(p[1]),
            1.0 - un(p[2]),
            1.0 - un(q[0]),
        ];
        // The conversion every DeviceCMYK colour gets (infallible for
        // DeviceCMYK).
        let rgb = ColorSpace::DeviceCMYK.to_rgb(&cmyk).unwrap_or([0.0; 3]);
        for (d, v) in p.iter_mut().zip(rgb) {
            *d = (v * af).round().clamp(0.0, af) as u8;
        }
    }
    true
}

/// Colour components → RGBA8 through `cs`, painted for `target`. A `/None` Separation
/// yields alpha 0 — painting with it marks nothing, exactly as
/// §8.6.6.4 requires.
fn color_in(cs: &ColorSpace, comps: &[f64], target: PaintTarget) -> Result<Color, Error> {
    let [r, g, b] = target.rgb(cs, comps)?;
    let mut c = rgb_to_rgba(r, g, b);
    if cs.paints_nothing() {
        c.a = 0;
    }
    Ok(c)
}

/// A decoded image: straight (non-premultiplied) RGBA8, `w × h`.
/// Reduced decode size `(w, h)` and the stored `(width, height)`.
type ReducedDims = (u32, u32, (u32, u32));

struct ImageSource {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

/// The matte colour of a soft mask's `/Matte` (§11.6.5.3): one value
/// per colour component of `image`, in its colour space (the range its
/// `/Decode` maps samples to, which the matte need not lie in). The mask
/// must have the image's size; an Indexed image has no colour
/// components to un-blend.
fn matte_samples(
    image: &Dict,
    mask: &Dict,
    cs: &ColorSpace,
    ncomps: usize,
    decode: &[(f64, f64)],
    doc: &Document,
) -> Result<Vec<f64>, Error> {
    if matches!(cs, ColorSpace::Indexed { .. }) {
        return Err(Error::Unsupported {
            feature: "pre-blended soft-mask image (/Matte)",
            detail: "on an Indexed image".into(),
        });
    }
    let dim = |d: &Dict, k: &[u8]| d.get(k).and_then(|o| o.as_i64());
    if dim(mask, b"Width") != dim(image, b"Width") || dim(mask, b"Height") != dim(image, b"Height")
    {
        return Err(Error::Structure(
            "a soft mask with /Matte must have its image's /Width and /Height".into(),
        ));
    }
    let values: Vec<f64> = match mask.get(b"Matte".as_slice()).map(|o| doc.deref(o)) {
        Some(Ok(Object::Array(a))) => a
            .iter()
            .filter_map(|o| doc.deref(o).ok().and_then(|o| o.as_number()))
            .collect(),
        _ => Vec::new(),
    };
    if values.len() != ncomps || decode.len() != ncomps {
        return Err(Error::Structure(format!(
            "soft mask /Matte has {} numbers, the image {ncomps} colour components",
            values.len()
        )));
    }
    Ok(values)
}

/// Read `bpc` bits (1/2/4/8/16) at bit offset `bit` (MSB first, as
/// PDF packs samples — §8.9.3). Out-of-range reads yield 0; callers
/// validate the data length up front.
fn read_bits(data: &[u8], bit: u64, bpc: u32) -> u32 {
    let byte = (bit / 8) as usize;
    match bpc {
        8 => data.get(byte).copied().unwrap_or(0) as u32,
        16 => {
            ((data.get(byte).copied().unwrap_or(0) as u32) << 8)
                | data.get(byte + 1).copied().unwrap_or(0) as u32
        }
        1 | 2 | 4 => {
            let b = data.get(byte).copied().unwrap_or(0) as u32;
            let shift = 8 - bpc - (bit % 8) as u32;
            (b >> shift) & ((1 << bpc) - 1)
        }
        _ => 0,
    }
}

/// `a × b / 255` for two 0–255 alphas.
fn mul255(a: u8, b: u8) -> u8 {
    ((a as u32 * b as u32 + 127) / 255) as u8
}

/// Only the separable blend modes (§11.3.5.2) can be applied per
/// channel by `composite_px`; the non-separable ones need a colour-
/// space conversion we do not perform.
fn is_separable_blend(bm: tiny_skia::BlendMode) -> bool {
    use tiny_skia::BlendMode as B;
    matches!(
        bm,
        B::SourceOver
            | B::Multiply
            | B::Screen
            | B::Overlay
            | B::Darken
            | B::Lighten
            | B::ColorDodge
            | B::ColorBurn
            | B::HardLight
            | B::SoftLight
            | B::Difference
            | B::Exclusion
    )
}

/// Composite one straight-colour source pixel (`rgb` 0..=1, alpha
/// `a_s`) onto a premultiplied RGBA8 destination pixel with a
/// separable blend mode — the basic compositing formula of §11.3.8
/// including a non-opaque backdrop (transparency-group layers):
///
/// ```text
/// αr = αb + αs − αb·αs
/// Cr·αr = (1 − αs)·αb·Cb + αs·[(1 − αb)·Cs + αb·B(Cb, Cs)]
/// ```
/// §11.4.7 backdrop removal: `layer` holds the group painted on
/// transparency (colour `Cn`, alpha `αgn`), `over` the group painted on
/// the backdrop (`C`, `αn`), `backdrop` the page (`C0`, `α0`);
/// `C = Cn + (Cn − C0)·(α0/αgn − α0)` leaves the group's own colour.
fn remove_backdrop(layer: &mut Pixmap, over: &Pixmap, backdrop: &[u8]) {
    for ((g, n), b) in layer
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(over.data().as_chunks::<4>().0)
        .zip(backdrop.as_chunks::<4>().0)
    {
        let agn = g[3] as f64 / 255.0;
        let a0 = b[3] as f64 / 255.0;
        let an = n[3] as f64 / 255.0;
        if agn <= 0.0 || a0 <= 0.0 || an <= 0.0 {
            continue; // nothing painted, or no backdrop: pass 1 is exact
        }
        let f = a0 / agn - a0;
        for ch in 0..3 {
            let cn = n[ch] as f64 / 255.0 / an;
            let c0 = b[ch] as f64 / 255.0 / a0;
            let c = clamp01(cn + (cn - c0) * f);
            g[ch] = to_u8(c * agn);
        }
    }
}

/// Operators that paint an object of a knockout group (§11.4.8): path
/// painting, text showing, images, shadings and form XObjects. `n`
/// (`EndPath`) paints nothing and only installs a pending clip.
fn is_knockout_object(op: &Operation) -> bool {
    matches!(
        op,
        Operation::Stroke
            | Operation::CloseAndStroke
            | Operation::Fill
            | Operation::FillEvenOdd
            | Operation::FillAndStroke
            | Operation::FillAndStrokeEvenOdd
            | Operation::CloseFillAndStroke
            | Operation::CloseFillAndStrokeEvenOdd
            | Operation::ShowText(_)
            | Operation::ShowTextAdjusted(_)
            | Operation::NextLineShowText(_)
            | Operation::SetSpacingNextLineShowText { .. }
            | Operation::Do(_)
            | Operation::Shading(_)
            | Operation::InlineImage { .. }
    )
}

fn composite_px(dst: &mut [u8], rgb: [f64; 3], a_s: f64, bm: tiny_skia::BlendMode) {
    let a_s = clamp01(a_s);
    if a_s == 0.0 {
        return;
    }
    let ab = dst[3] as f64 / 255.0;
    let ar = ab + a_s - ab * a_s;
    let cb: [f64; 3] = std::array::from_fn(|ch| {
        if ab > 0.0 {
            (dst[ch] as f64 / 255.0 / ab).min(1.0)
        } else {
            0.0
        }
    });
    let cs: [f64; 3] = std::array::from_fn(|ch| clamp01(rgb[ch]));
    let blended: [f64; 3] = if bm == tiny_skia::BlendMode::SourceOver {
        cs
    } else if is_separable_blend(bm) {
        std::array::from_fn(|ch| {
            blend_mode_channel(bm, to_u8(cs[ch]), to_u8(cb[ch])) as f64 / 255.0
        })
    } else {
        blend_non_separable(bm, cs, cb)
    };
    for ch in 0..3 {
        let pr = (1.0 - a_s) * ab * cb[ch] + a_s * ((1.0 - ab) * cs[ch] + ab * blended[ch]);
        dst[ch] = to_u8(pr);
    }
    dst[3] = to_u8(ar);
}

/// The non-separable blend functions of §11.3.5.3 (Hue, Saturation,
/// Color, Luminosity) on RGB triples in 0..=1.
fn blend_non_separable(bm: tiny_skia::BlendMode, cs: [f64; 3], cb: [f64; 3]) -> [f64; 3] {
    fn lum(c: [f64; 3]) -> f64 {
        0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
    }
    fn clip_color(c: [f64; 3]) -> [f64; 3] {
        let l = lum(c);
        let n = c[0].min(c[1]).min(c[2]);
        let x = c[0].max(c[1]).max(c[2]);
        let mut out = c;
        if n < 0.0 {
            for v in out.iter_mut() {
                *v = l + (*v - l) * l / (l - n);
            }
        }
        if x > 1.0 {
            for v in out.iter_mut() {
                *v = l + (*v - l) * (1.0 - l) / (x - l);
            }
        }
        out
    }
    fn set_lum(c: [f64; 3], l: f64) -> [f64; 3] {
        let d = l - lum(c);
        clip_color([c[0] + d, c[1] + d, c[2] + d])
    }
    fn sat(c: [f64; 3]) -> f64 {
        c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
    }
    fn set_sat(c: [f64; 3], s: f64) -> [f64; 3] {
        let mut idx = [0usize, 1, 2];
        idx.sort_by(|&a, &b| c[a].partial_cmp(&c[b]).unwrap_or(std::cmp::Ordering::Equal));
        let (imin, imid, imax) = (idx[0], idx[1], idx[2]);
        let mut out = [0.0; 3];
        if c[imax] > c[imin] {
            out[imid] = (c[imid] - c[imin]) * s / (c[imax] - c[imin]);
            out[imax] = s;
        }
        out
    }
    use tiny_skia::BlendMode as B;
    match bm {
        B::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        B::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        B::Color => set_lum(cs, lum(cb)),
        B::Luminosity => set_lum(cb, lum(cs)),
        _ => cs,
    }
}

/// Converts raw integer samples of one pixel to sRGB8 through a
/// colour space, with `/Decode` applied. One-component spaces at ≤ 8
/// bits use a full lookup table; everything else goes through a
/// bounded per-image cache keyed by the raw sample tuple (tint
/// transforms and ICC curves are far too slow to run per pixel).
struct SampleConverter {
    cs: Rc<ColorSpace>,
    target: PaintTarget,
    maxv: f64,
    decode: Vec<(f64, f64)>,
    lut: Option<Vec<[u8; 3]>>,
    direct_rgb8: bool,
    cache: HashMap<Vec<u32>, [u8; 3]>,
    vals: Vec<f64>,
}

impl SampleConverter {
    const CACHE_MAX: usize = 1 << 16;

    fn new(
        cs: Rc<ColorSpace>,
        bpc: u32,
        decode: &[(f64, f64)],
        target: PaintTarget,
    ) -> Result<Self, Error> {
        let maxv = ((1u64 << bpc) - 1) as f64;
        let ncomps = cs.ncomps();
        let mut conv = SampleConverter {
            cs,
            target,
            maxv,
            decode: decode.to_vec(),
            lut: None,
            direct_rgb8: false,
            cache: HashMap::new(),
            vals: vec![0.0; ncomps],
        };
        if ncomps == 1 && bpc <= 8 {
            let n = 1usize << bpc;
            let mut lut = Vec::with_capacity(n);
            for v in 0..n {
                lut.push(conv.compute(&[v as u32])?);
            }
            conv.lut = Some(lut);
        } else if matches!(&*conv.cs, ColorSpace::DeviceRGB)
            && target == PaintTarget::Rgb
            && bpc == 8
            && decode == [(0.0, 1.0); 3]
        {
            conv.direct_rgb8 = true;
        }
        Ok(conv)
    }

    fn compute(&mut self, comps: &[u32]) -> Result<[u8; 3], Error> {
        for (i, c) in comps.iter().enumerate() {
            let (lo, hi) = self.decode[i];
            self.vals[i] = lo + (*c as f64 / self.maxv) * (hi - lo);
        }
        let rgb = self.target.rgb(&self.cs, &self.vals)?;
        Ok([to_u8(rgb[0]), to_u8(rgb[1]), to_u8(rgb[2])])
    }

    fn convert(&mut self, comps: &[u32]) -> Result<[u8; 3], Error> {
        if let Some(l) = &self.lut {
            return Ok(l[(comps[0] as usize).min(l.len() - 1)]);
        }
        if self.direct_rgb8 {
            return Ok([comps[0] as u8, comps[1] as u8, comps[2] as u8]);
        }
        if let Some(v) = self.cache.get(comps) {
            return Ok(*v);
        }
        let v = self.compute(comps)?;
        if self.cache.len() < Self::CACHE_MAX {
            self.cache.insert(comps.to_vec(), v);
        }
        Ok(v)
    }
}

// --------------------------------------------------------------------
// Colour helpers (device spaces → RGBA8)
// --------------------------------------------------------------------

fn clamp01(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    v.clamp(0.0, 1.0)
}

fn to_u8(v: f64) -> u8 {
    (clamp01(v) * 255.0).round() as u8
}

fn rgb_to_rgba(r: f64, g: f64, b: f64) -> Color {
    Color {
        r: to_u8(r),
        g: to_u8(g),
        b: to_u8(b),
        a: 255,
    }
}

fn ts_color(c: Color) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a)
}

/// One separable blend-mode function `B(cb, cs)` (§11.3.5) evaluated
/// on a single 8-bit channel. `cb` = backdrop, `cs` = source, both in
/// [0,255]; returns the blended channel [0,255]. Only the separable
/// modes (each channel independent) are handled — non-separable modes
/// are refused at `paint_image` and never reach here.
fn blend_mode_channel(mode: tiny_skia::BlendMode, cs: u8, cb: u8) -> u8 {
    let s = cs as f64 / 255.0;
    let b = cb as f64 / 255.0;
    let v = match mode {
        tiny_skia::BlendMode::Multiply => b * s,
        tiny_skia::BlendMode::Screen => b + s - b * s,
        tiny_skia::BlendMode::Overlay => {
            // §11.3.5: Overlay = HardLight with source/backdrop swapped.
            if b <= 0.5 {
                2.0 * b * s
            } else {
                1.0 - 2.0 * (1.0 - b) * (1.0 - s)
            }
        }
        tiny_skia::BlendMode::Darken => b.min(s),
        tiny_skia::BlendMode::Lighten => b.max(s),
        tiny_skia::BlendMode::ColorDodge => {
            if b >= 1.0 || s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }
        tiny_skia::BlendMode::ColorBurn => {
            if b <= 0.0 || s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }
        tiny_skia::BlendMode::HardLight => {
            // §11.3.5: Multiply(b, 2s) below one half, else
            // Screen(b, 2s − 1).
            if s <= 0.5 {
                b * 2.0 * s
            } else {
                let t = 2.0 * s - 1.0;
                b + t - b * t
            }
        }
        tiny_skia::BlendMode::SoftLight => {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }
        tiny_skia::BlendMode::Difference => (b - s).abs(),
        tiny_skia::BlendMode::Exclusion => b + s - 2.0 * b * s,
        // SourceOver handled by the caller's composite; anything else
        // (non-separable) is refused upstream — treat as Normal.
        _ => s,
    };
    (clamp01(v) * 255.0).round() as u8
}

// --------------------------------------------------------------------
// ExtGState parameter helpers
// --------------------------------------------------------------------

/// A numeric ExtGState value; `Err` on the wrong type (§8.4.5 — gs
/// operands are typed, malformed types are structure errors).
fn num_param(v: &Object, key: &str) -> Result<f64, Error> {
    v.as_number()
        .ok_or_else(|| Error::Structure(format!("/{key} must be a number")))
}

/// An integer ExtGState value (line cap/join are enumerated ints).
fn int_param(v: &Object, key: &str) -> Result<i64, Error> {
    v.as_i64()
        .ok_or_else(|| Error::Structure(format!("/{key} must be an integer")))
}

/// An alpha value `ca`/`CA` clamped to [0,1] (§11.3.7.2 — out-of-range
/// alphas clamp, non-numeric is a structure error).
fn alpha_param(v: &Object, key: &str) -> Result<f64, Error> {
    Ok(clamp01(num_param(v, key)?))
}

/// Map a `/BM` value (a name, or an array whose first supported member
/// is used per §11.3.5) to a tiny-skia `BlendMode`. `/Normal` maps to
/// `SourceOver`; every PDF separable/non-separable mode has a direct
/// tiny-skia equivalent, so coverage is complete. `Compatible` is an
/// alias for `Normal` (§11.3.5 note).
fn parse_blend_mode(v: &Object) -> Result<tiny_skia::BlendMode, Error> {
    use tiny_skia::BlendMode as B;
    // An array of names: §11.3.5 says a conforming reader uses the
    // first name it recognises; we recognise all standard modes, so
    // the first element decides.
    let name = match v {
        Object::Name(n) => n.clone(),
        Object::Array(a) => match a.first() {
            Some(Object::Name(n)) => n.clone(),
            _ => return Err(Error::Structure("/BM array must start with a name".into())),
        },
        _ => return Err(Error::Structure("/BM must be a name or name array".into())),
    };
    Ok(match name.as_slice() {
        b"Normal" | b"Compatible" => B::SourceOver,
        b"Multiply" => B::Multiply,
        b"Screen" => B::Screen,
        b"Overlay" => B::Overlay,
        b"Darken" => B::Darken,
        b"Lighten" => B::Lighten,
        b"ColorDodge" => B::ColorDodge,
        b"ColorBurn" => B::ColorBurn,
        b"HardLight" => B::HardLight,
        b"SoftLight" => B::SoftLight,
        b"Difference" => B::Difference,
        b"Exclusion" => B::Exclusion,
        b"Hue" => B::Hue,
        b"Saturation" => B::Saturation,
        b"Color" => B::Color,
        b"Luminosity" => B::Luminosity,
        other => {
            return Err(Error::Unsupported {
                feature: "blend mode",
                detail: format!(
                    "/{} — not a standard PDF blend mode",
                    String::from_utf8_lossy(other)
                ),
            })
        }
    })
}

/// Decode a PDF *text string* (§7.9.2.2): UTF-16BE with BOM, UTF-8
/// with BOM (PDF 2.0), else PDFDocEncoding — whose printable range
/// coincides with Latin-1 for everything a form value or
/// `/ActualText` carries in practice.
pub(crate) fn pdf_text_string(b: &[u8]) -> String {
    if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
        let units: Vec<u16> = b[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if b.len() >= 3 && b[0] == 0xEF && b[1] == 0xBB && b[2] == 0xBF {
        return String::from_utf8_lossy(&b[3..]).into_owned();
    }
    b.iter().map(|&c| c as char).collect()
}

/// `/Width` × `/Height` as `u32` for the bilevel filters; the
/// dictionary has already passed `image_dims`, so this only re-reads.
/// What a JPEG's frame header (SOFn, ITU T.81 B.2.2) says of its
/// layout: sample precision, component count and the largest sampling
/// factors. `None` when no well-formed frame header precedes the scan.
struct JpegFrameGeometry {
    precision: u8,
    components: u8,
    max_h: u8,
    max_v: u8,
}

fn jpeg_frame_geometry(data: &[u8]) -> Option<JpegFrameGeometry> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    loop {
        while *data.get(i)? == 0xFF && *data.get(i + 1)? == 0xFF {
            i += 1;
        }
        if *data.get(i)? != 0xFF {
            return None;
        }
        let marker = *data.get(i + 1)?;
        let len = usize::from(u16::from_be_bytes([*data.get(i + 2)?, *data.get(i + 3)?]));
        let seg = data.get(i + 4..i + 2 + len)?;
        match marker {
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                let components = *seg.get(5)?;
                let specs = seg.get(6..6 + 3 * usize::from(components))?;
                let (mut max_h, mut max_v) = (0, 0);
                for c in specs.as_chunks::<3>().0 {
                    max_h = max_h.max(c[1] >> 4);
                    max_v = max_v.max(c[1] & 0x0F);
                }
                return Some(JpegFrameGeometry {
                    precision: *seg.first()?,
                    components,
                    max_h,
                    max_v,
                });
            }
            0xDA | 0xD9 => return None,
            _ => i += 2 + len,
        }
    }
}

fn image_dims_u32(dict: &Dict) -> Result<(u32, u32), Error> {
    let get = |key: &[u8]| -> Result<u32, Error> {
        dict.get(key)
            .and_then(|o| o.as_i64())
            .filter(|v| *v > 0)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| {
                Error::Structure(format!(
                    "image /{} is missing or not a positive integer",
                    String::from_utf8_lossy(key)
                ))
            })
    };
    Ok((get(b"Width")?, get(b"Height")?))
}

fn show_name(n: &[u8]) -> String {
    String::from_utf8_lossy(n).into_owned()
}

/// Parse a 6-number array into a `Matrix`; `None` for any other shape.
fn matrix_from_array(o: &Object) -> Option<Matrix> {
    let arr = o.as_array()?;
    if arr.len() != 6 {
        return None;
    }
    let v: Vec<f64> = arr.iter().map(|x| x.as_number()).collect::<Option<_>>()?;
    Some(Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5]))
}

/// PDF line width 0 is a hairline — "as thin as can be rendered"
/// (§8.4.3.2). tiny-skia treats `Stroke.width == 0` as a hairline
/// automatically, so the value here is a nominal width that will be
/// replaced by the hairline path anyway.
fn hairline_width() -> f32 {
    0.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn cmyk_passes_combine_only_with_equal_alpha() {
        let mut cmy = Pixmap::new(2, 1).unwrap();
        let mut k = Pixmap::new(2, 1).unwrap();
        // Pixel 0: C = M = Y = 0, K = 0.5 at alpha 1 → grey 0.5; pixel 1
        // transparent in both.
        cmy.data_mut()[..4].copy_from_slice(&[255, 255, 255, 255]);
        k.data_mut()[..4].copy_from_slice(&[128, 128, 128, 255]);
        let mut a = cmy.clone();
        assert!(combine_cmyk(&mut a, &k));
        assert_eq!(&a.data()[..4], &[128, 128, 128, 255]);
        assert_eq!(&a.data()[4..], &[0, 0, 0, 0]);
        // Alpha differing, or the K pass's channels differing: refused,
        // nothing changed.
        let mut k2 = k.clone();
        k2.data_mut()[7] = 10;
        k2.data_mut()[4..7].copy_from_slice(&[10, 10, 10]);
        let mut a = cmy.clone();
        assert!(!combine_cmyk(&mut a, &k2));
        assert_eq!(a.data(), cmy.data());
        let mut k3 = k.clone();
        k3.data_mut()[1] = 127;
        assert!(!combine_cmyk(&mut cmy.clone(), &k3));
    }

    use super::*;

    /// A `w` × `h` texture whose pixel (x, y) is opaque grey `f(x, y)`.
    fn texture(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> Pixmap {
        let mut p = Pixmap::new(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let v = f(x, y);
                p.pixels_mut()[(y * w + x) as usize] =
                    tiny_skia::PremultipliedColorU8::from_rgba(v, v, v, 255).unwrap();
            }
        }
        p
    }

    #[test]
    fn periodic_sat_integrates_exactly_anywhere() {
        let tex = texture(5, 3, |x, y| (x * 40 + y * 7) as u8);
        let sat = PeriodicSat::new(&tex);
        let px = |x: i64, y: i64| (x.rem_euclid(5) * 40 + y.rem_euclid(3) * 7) as f64;
        // One texel, anywhere — the periodic copy far away and negative.
        for (x, y) in [(0, 0), (4, 2), (5, 3), (-1, -1), (1003, -998)] {
            let c = sat.average(x as f64, y as f64, 1.0, 1.0);
            assert!((c[0] - px(x, y)).abs() < 1e-6, "({x}, {y}): {}", c[0]);
            assert!((c[3] - 255.0).abs() < 1e-6);
        }
        // Fractional boxes: the area-weighted mean of the texels cut.
        let c = sat.average(0.5, 0.0, 1.0, 1.0);
        assert!((c[0] - (px(0, 0) + px(1, 0)) / 2.0).abs() < 1e-6);
        let c = sat.average(4.75, 2.5, 0.5, 1.0);
        let want = (px(4, 2) + px(5, 2) + px(4, 3) + px(5, 3)) / 4.0;
        assert!((c[0] - want).abs() < 1e-6, "{} {want}", c[0]);
        // Whole periods: the texture's mean, wherever they start.
        let mean = (0..5)
            .flat_map(|x| (0..3).map(move |y| px(x, y)))
            .sum::<f64>()
            / 15.0;
        for (x, y) in [(0.0, 0.0), (2.3, -7.9), (-1e4 + 0.37, 5e3 + 0.11)] {
            let c = sat.average(x, y, 10.0, 6.0);
            assert!((c[0] - mean).abs() < 1e-6, "({x}, {y}): {}", c[0]);
        }
    }

    #[test]
    fn stretch_is_the_singular_values() {
        let (lo, hi) = stretch(Transform::from_row(4.0, 0.0, 0.0, 1.0, 9.0, 9.0));
        assert!((lo - 1.0).abs() < 1e-9 && (hi - 4.0).abs() < 1e-9);
        let r = Transform::from_row(0.6, 0.8, -0.8, 0.6, 0.0, 0.0).pre_scale(3.0, 0.5);
        let (lo, hi) = stretch(r);
        assert!(
            (lo - 0.5).abs() < 1e-5 && (hi - 3.0).abs() < 1e-5,
            "{lo} {hi}"
        );
        assert_eq!(
            stretch(Transform::from_row(1.0, 2.0, 2.0, 4.0, 0.0, 0.0)).0,
            0.0
        );
    }

    #[test]
    fn the_texture_plan_is_bounded() {
        // A plan never exceeds TEXTURE_MAX_TEXELS; a larger cell has none
        // (its tiles are executed one by one, against max_pattern_tiles).
        let scale = |cell: f64| {
            (TEXTURE_TEXELS as f64 / (cell * cell))
                .sqrt()
                .clamp(1.0, TEXTURE_SCALE)
        };
        for cell in [1e-3, 0.5, 1.0, 3.0, 100.0, 1000.0] {
            let side = (cell * scale(cell)).ceil().max(TEXTURE_MIN as f64);
            assert!(side * side <= TEXTURE_MAX_TEXELS as f64, "{cell}");
        }
        assert!(texture_bytes(1 << 11, 1 << 10) < 256 << 20);
        assert_eq!(tiling_reach(2.98884, 2.98883), 2.0);
        assert_eq!(tiling_reach(2.98883, 2.98883), 1.0);
        assert_eq!(tiling_reach(1.0, 3.0), 1.0);
        assert_eq!(tiling_reach(60.0, 55.0), 2.0);
    }

    fn rect_path(r: [f32; 4]) -> tiny_skia::Path {
        let mut pb = PathBuilder::new();
        pb.move_to(r[0], r[1]);
        pb.line_to(r[2], r[1]);
        pb.line_to(r[2], r[3]);
        pb.line_to(r[0], r[3]);
        pb.close();
        pb.finish().unwrap()
    }

    /// The premise of the BBox-clip skip (`intersect_clip_rect`): when
    /// `quad_holds_box` says a rectangle holds a mask's coverage,
    /// intersecting the mask with it changes no byte. Random
    /// fractional rectangles under random transforms (rotations and
    /// shears included), many of them touching the coverage's edge.
    #[test]
    fn a_holding_rect_leaves_the_mask_unchanged() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |lo: f32, hi: f32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            lo + (hi - lo) * ((seed >> 40) as f32 / (1u64 << 24) as f32)
        };
        let (mut held, mut checked) = (0, 0);
        for k in 0..4000 {
            let ts = match k % 3 {
                0 => Transform::from_row(
                    rnd(0.5, 3.0),
                    0.0,
                    0.0,
                    -rnd(0.5, 3.0),
                    rnd(0.0, 20.0),
                    64.0,
                ),
                1 => Transform::from_row(1.0, 0.0, 0.0, 1.0, rnd(-3.0, 3.0), rnd(-3.0, 3.0)),
                _ => Transform::from_row(
                    rnd(-2.0, 2.0),
                    rnd(-2.0, 2.0),
                    rnd(-2.0, 2.0),
                    rnd(-2.0, 2.0),
                    32.0,
                    32.0,
                ),
            };
            let a = [
                rnd(-10.0, 30.0),
                rnd(-10.0, 30.0),
                rnd(-10.0, 30.0),
                rnd(-10.0, 30.0),
            ];
            let mut mask = Mask::new(64, 64).unwrap();
            mask.fill_path(&rect_path(a), FillRule::Winding, true, ts);
            let Some(b) = mask_bounds(&mask) else {
                continue;
            };
            // The same rectangle, one grown or shrunk a little, or a
            // random one.
            let g = match k % 4 {
                0 => 0.0,
                1 => rnd(0.0, 1.0),
                2 => -rnd(0.0, 0.3),
                _ => rnd(-5.0, 5.0),
            };
            let r = [
                a[0].min(a[2]) - g,
                a[1].min(a[3]) - g,
                a[0].max(a[2]) + g,
                a[1].max(a[3]) + g,
            ];
            if r[0] >= r[2] || r[1] >= r[3] {
                continue;
            }
            let quad = [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])].map(|(x, y)| {
                let mut p = tiny_skia::Point { x, y };
                ts.map_point(&mut p);
                (p.x as f64, p.y as f64)
            });
            checked += 1;
            if !quad_holds_box(&quad, b) {
                continue;
            }
            held += 1;
            let mut after = mask.clone();
            after.intersect_path(&rect_path(r), FillRule::Winding, true, ts);
            assert!(
                after.data() == mask.data(),
                "case {k}: {a:?} then {r:?} under {ts:?}"
            );
        }
        assert!(held > 300, "held {held} of {checked}");
    }

    /// A random stroke scene on a 64×64 pixmap: a polyline (sometimes
    /// with a curve, sometimes closed) in and around the pixmap, a dash,
    /// cap, join, miter limit and width, and a transform.
    fn scene(
        rnd: &mut impl FnMut(f32, f32) -> f32,
        k: usize,
    ) -> (tiny_skia::Path, Stroke, Transform) {
        let mut pb = PathBuilder::new();
        pb.move_to(rnd(-40.0, 100.0), rnd(-40.0, 100.0));
        for i in 0..(1 + (k % 5)) {
            if k.is_multiple_of(7) && i == 0 {
                pb.quad_to(
                    rnd(-40.0, 100.0),
                    rnd(-40.0, 100.0),
                    rnd(-40.0, 100.0),
                    rnd(-40.0, 100.0),
                );
            } else {
                pb.line_to(rnd(-40.0, 100.0), rnd(-40.0, 100.0));
            }
        }
        if k.is_multiple_of(3) {
            pb.close();
        }
        let path = pb.finish().unwrap();
        let caps = [
            tiny_skia::LineCap::Butt,
            tiny_skia::LineCap::Round,
            tiny_skia::LineCap::Square,
        ];
        let joins = [
            tiny_skia::LineJoin::Miter,
            tiny_skia::LineJoin::Round,
            tiny_skia::LineJoin::Bevel,
        ];
        let width = match k % 4 {
            0 => rnd(0.5, 6.0),
            1 => rnd(6.0, 60.0),
            2 => rnd(60.0, 600.0),
            _ => rnd(600.0, 4000.0), // covering the pixmap
        };
        let stroke = Stroke {
            width,
            miter_limit: [1.0, 4.0, 10.0][k % 3],
            line_cap: caps[(k / 4) % 3],
            line_join: joins[(k / 12) % 3],
            dash: StrokeDash::new(vec![rnd(0.5, 12.0), rnd(0.5, 12.0)], rnd(0.0, 10.0)),
        };
        let ts = match k % 3 {
            0 => Transform::from_row(1.0, 0.0, 0.0, -1.0, 0.0, 64.0),
            1 => Transform::from_row(
                rnd(0.3, 2.0),
                0.0,
                0.0,
                rnd(0.3, 2.0),
                rnd(-10.0, 10.0),
                rnd(-10.0, 10.0),
            ),
            _ => Transform::from_row(
                rnd(-1.5, 1.5),
                rnd(-1.5, 1.5),
                rnd(-1.5, 1.5),
                rnd(-1.5, 1.5),
                32.0,
                32.0,
            ),
        };
        (path, stroke, ts)
    }

    fn rng(mut seed: u64) -> impl FnMut(f32, f32) -> f32 {
        move |lo: f32, hi: f32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            lo + (hi - lo) * ((seed >> 40) as f32 / (1u64 << 24) as f32)
        }
    }

    /// `dashed_stroke` draws exactly what the rasteriser's own dashing
    /// draws, whenever it does not refuse — the one-segment shortcut of a
    /// covering stroke included.
    #[test]
    fn a_bounded_dashed_stroke_draws_the_same_pixels() {
        let mut rnd = rng(0x9e37_79b9_7f4a_7c15);
        let paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        let (mut compared, mut one_segment, mut refused) = (0, 0, 0);
        for k in 0..3000 {
            let (path, stroke, ts) = scene(&mut rnd, k);
            let mut direct = Pixmap::new(64, 64).unwrap();
            direct.stroke_path(&path, &paint, &stroke, ts, None);
            let mut ours = Pixmap::new(64, 64).unwrap();
            // The scene's dash intervals are at least 1: `[1, 0]` bounds
            // the dash count of an empty dashing from above, as theirs would.
            match dashed_stroke(
                &path,
                &stroke,
                &[1.0, 0.0],
                ts,
                64,
                64,
                &mut DashBudget::default(),
            ) {
                Ok(DashedStroke::Undashed) => ours.stroke_path(&path, &paint, &stroke, ts, None),
                Ok(DashedStroke::Nothing) => {}
                Ok(DashedStroke::Segments(p, s)) => {
                    let all = path
                        .dash(
                            stroke.dash.as_ref().unwrap(),
                            tiny_skia::PathStroker::compute_resolution_scale(&ts),
                        )
                        .map_or(0, |d| d.len());
                    one_segment += usize::from(p.len() < all);
                    ours.stroke_path(&p, &paint, &s, ts, None)
                }
                Err(_) => {
                    refused += 1;
                    continue;
                }
            }
            compared += 1;
            assert!(
                ours.data() == direct.data(),
                "case {k}: {stroke:?} under {ts:?}"
            );
        }
        assert!(
            compared > 2500 && one_segment > 100,
            "compared {compared}, one segment {one_segment}, refused {refused}"
        );
    }

    /// The render's dashed work accumulates: a stroke well under the
    /// per-stroke bound is drawn on a fresh page and its work recorded,
    /// and refused once the page's earlier strokes used up the budget.
    #[test]
    fn dashed_work_accumulates_over_the_page() {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 10.0);
        pb.line_to(64.0, 10.0);
        let path = pb.finish().unwrap();
        let stroke = Stroke {
            width: 2.0,
            line_cap: tiny_skia::LineCap::Round,
            dash: StrokeDash::new(vec![2.0, 2.0], 0.0),
            ..Default::default()
        };
        let ts = Transform::identity();
        let mut spent = DashBudget::default();
        assert!(matches!(
            dashed_stroke(&path, &stroke, &[2.0, 2.0], ts, 64, 64, &mut spent),
            Ok(DashedStroke::Segments(..))
        ));
        assert!(spent.row_work > 0.0 && spent.row_work < MAX_DASHED_ROW_WORK);
        let mut spent = DashBudget {
            row_work: MAX_DASHED_PAGE_WORK - 1.0,
            edges: 0,
        };
        assert!(matches!(
            dashed_stroke(&path, &stroke, &[2.0, 2.0], ts, 64, 64, &mut spent),
            Err(Error::Unsupported {
                feature: "dashed stroke",
                ..
            })
        ));
        assert_eq!(
            spent.row_work,
            MAX_DASHED_PAGE_WORK - 1.0,
            "a refusal adds nothing"
        );
        assert_eq!(spent.edges, 0, "a refusal adds nothing");
    }

    /// The render's outline-edge budget (D1), exactly: a stroke of `e`
    /// edges is drawn with `MAX_DASHED_RENDER_EDGES - e` already spent
    /// (the budget reached exactly) and refused, recording nothing, one
    /// edge later; refused from any spent count beyond, up to `u64::MAX`
    /// (no overflow). Spent edges carry over from stroke to stroke.
    #[test]
    fn the_render_edge_budget_is_exact() {
        let mut pb = PathBuilder::new();
        pb.move_to(-1000.0, 10.0);
        pb.line_to(1000.0, 10.0);
        let path = pb.finish().unwrap();
        let stroke = Stroke {
            width: 2.0,
            dash: StrokeDash::new(vec![3.0, 1.0], 0.0),
            ..Default::default()
        };
        let ts = Transform::identity();
        let mut fresh = DashBudget::default();
        assert!(matches!(
            dashed_stroke(&path, &stroke, &[3.0, 1.0], ts, 64, 64, &mut fresh),
            Ok(DashedStroke::Segments(..))
        ));
        let e = fresh.edges;
        assert_eq!(e, 2004, "the line's 4, and 500 dashes of 4 edges");
        let with = |edges: u64| DashBudget {
            row_work: 0.0,
            edges,
        };
        let mut at = with(MAX_DASHED_RENDER_EDGES - e);
        assert!(matches!(
            dashed_stroke(&path, &stroke, &[3.0, 1.0], ts, 64, 64, &mut at),
            Ok(DashedStroke::Segments(..))
        ));
        assert_eq!(
            at.edges, MAX_DASHED_RENDER_EDGES,
            "the budget reached exactly"
        );
        for spent in [
            MAX_DASHED_RENDER_EDGES - e + 1,
            MAX_DASHED_RENDER_EDGES,
            MAX_DASHED_RENDER_EDGES + 1,
            u64::MAX - 1,
            u64::MAX,
        ] {
            let mut over = with(spent);
            match dashed_stroke(&path, &stroke, &[3.0, 1.0], ts, 64, 64, &mut over) {
                Err(
                    e @ Error::Unsupported {
                        feature: "dashed stroke",
                        ..
                    },
                ) => assert!(e.to_string().contains("dashed strokes together"), "{e}"),
                other => panic!("{spent}: {:?}", other.map(|_| ())),
            }
            assert_eq!(over.edges, spent, "{spent}: a refusal records nothing");
        }
        // Carried over: the budget's worth of strokes, one more refused.
        let mut b = DashBudget::default();
        let fits = MAX_DASHED_RENDER_EDGES / e;
        for i in 0..fits {
            assert!(
                dashed_stroke(&path, &stroke, &[3.0, 1.0], ts, 64, 64, &mut b).is_ok(),
                "stroke {i}"
            );
        }
        assert_eq!(b.edges, fits * e);
        assert!(dashed_stroke(&path, &stroke, &[3.0, 1.0], ts, 64, 64, &mut b).is_err());
        assert_eq!(b.edges, fits * e);
    }

    /// Dashing contour by contour against the dasher on the whole path:
    /// the same dashes where it dashes; where it returns nothing, nothing
    /// for a contour in the gap and a refusal where it gave up on its
    /// count — also where only its `f32` arithmetic got it there (an
    /// interval rounded down; a product that overflows `f32`). (Review.)
    #[test]
    fn dashing_by_contour_tells_a_gap_from_the_dashers_limit() {
        let line = |x0: f32, y: f32, x1: f32| {
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y);
            pb.line_to(x1, y);
            pb.finish().unwrap()
        };
        let mk = |a: &[f64]| StrokeDash::new(a.iter().map(|v| *v as f32).collect(), 0.0).unwrap();
        // Same dashes, several contours.
        let mut pb = PathBuilder::new();
        for i in 0..5 {
            pb.move_to(0.0, i as f32 * 3.0);
            pb.line_to(50.0, i as f32 * 3.0 + 7.0);
            pb.cubic_to(60.0, 0.0, 10.0, 40.0, 30.0, 30.0);
        }
        pb.move_to(5.0, 5.0);
        pb.line_to(40.0, 5.0);
        pb.close();
        let path = pb.finish().unwrap();
        for a in [&[3.0, 1.0][..], &[0.0, 2.0], &[1.0, 2.0, 0.5, 4.0]] {
            let whole = path.dash(&mk(a), 1.0).unwrap();
            let ours = dash_by_contour(&path, &mk(a), a, 1.0, u64::MAX)
                .unwrap()
                .unwrap();
            let segs = |p: &tiny_skia::Path| p.segments().collect::<Vec<_>>();
            assert_eq!(segs(&ours), segs(&whole), "{a:?}");
        }
        // In the gap: nothing either way.
        let a = [3.0, 100.0];
        let dash = StrokeDash::new(vec![3.0, 100.0], 4.0).unwrap();
        assert!(line(5.0, 30.0, 10.0).dash(&dash, 1.0).is_none());
        assert!(
            dash_by_contour(&line(5.0, 30.0, 10.0), &dash, &a, 1.0, u64::MAX)
                .unwrap()
                .is_none()
        );
        // The dasher's limit, reached through its rounding: refused.
        let a = [0.2972973135113716, 0.2972973135113716];
        let p = line(0.0, 30.0, 594_594.6);
        assert!(p.dash(&mk(&a), 1.0).is_none(), "the dasher gives up");
        assert!(dash_by_contour(&p, &mk(&a), &a, 1.0, u64::MAX).is_err());
        // An overflowing product: the dasher's count is infinite.
        let a = [1.0e38, 1.0e38, 0.0, 0.0];
        let p = line(0.0, 0.0, 2.0e38);
        assert!(p.dash(&mk(&a), 1.0).is_none(), "the dasher gives up");
        assert!(dash_by_contour(&p, &mk(&a), &a, 1.0, u64::MAX).is_err());
        let a = [1.0e38, 1.0e38, 0.0, 0.0, 0.0, 0.0];
        let p = line(0.0, 0.0, 1.5e38);
        assert!(p.dash(&mk(&a), 1.0).is_none(), "the dasher gives up");
        assert!(dash_by_contour(&p, &mk(&a), &a, 1.0, u64::MAX).is_err());
        // The dashes are bounded as they are built: 50 dashes of a
        // 200-unit line fit in 200 units, not in 199.
        let p = line(0.0, 30.0, 200.0);
        let d = mk(&[3.0, 1.0]);
        assert!(dash_by_contour(&p, &d, &[3.0, 1.0], 1.0, 200).is_ok());
        assert!(dash_by_contour(&p, &d, &[3.0, 1.0], 1.0, 199).is_err());
        // In the gap with more than `GAP_MAX_PAIRS` pairs: refused.
        let gap = |zeros: usize| {
            let mut a = vec![0.0; 2 * zeros];
            a.extend([1.0, 200.0]);
            a
        };
        let p = line(5.0, 30.0, 10.0);
        for (zeros, ok) in [(GAP_MAX_PAIRS - 1, true), (GAP_MAX_PAIRS, false)] {
            let a = gap(zeros);
            let d = StrokeDash::new(a.iter().map(|v| *v as f32).collect(), 2.0).unwrap();
            assert!(p.dash(&d, 1.0).is_none(), "{zeros}: in the gap");
            assert_eq!(
                dash_by_contour(&p, &d, &a, 1.0, u64::MAX).is_ok(),
                ok,
                "{zeros}"
            );
        }
        // A lone point dashes to nothing.
        let mut pb = PathBuilder::new();
        pb.move_to(5.0, 5.0);
        pb.line_to(5.0, 5.0);
        let p = pb.finish().unwrap();
        assert!(
            dash_by_contour(&p, &mk(&[1.0, 1.0]), &[1.0, 1.0], 1.0, u64::MAX)
                .unwrap()
                .is_none()
        );
    }

    /// A curve is charged at least the pieces the dasher measures it in:
    /// one piece flat or below the tolerance, more as the resolution
    /// scale grows, the deepest split (2²⁰) where the tolerance is below
    /// the coordinates' rounding. (Review.)
    #[test]
    fn a_curve_costs_the_pieces_it_is_measured_in() {
        let p = |x: f32, y: f32| tiny_skia::Point::from_xy(x, y);
        let straight = [p(1.0, 0.0), p(2.0, 0.0), p(3.0, 0.0)];
        assert_eq!(measured_pieces(p(0.0, 0.0), &straight, 1e3), 1);
        let bend = [p(60.0, 0.0), p(0.0, 60.0), p(0.0, 30.0)];
        let at = |s: f32| measured_pieces(p(0.0, 30.0), &bend, s);
        assert!(
            at(0.001) == 1 && at(1.0) > 1 && at(1.0) < at(100.0),
            "{} {}",
            at(1.0),
            at(100.0)
        );
        let tiny = [p(0.0, 0.5), p(0.0, 0.5), p(0.0, 0.6)];
        assert_eq!(
            measured_pieces(p(0.0, 0.0), &tiny, 1e20),
            MEASURE_MAX_PIECES
        );
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.cubic_to(0.0, 0.5, 0.0, 0.5, 0.0, 0.6);
        assert_eq!(input_edges(&pb.finish().unwrap(), 1e20), MEASURE_MAX_PIECES);
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.cubic_to(0.0, 0.5, 0.0, 0.5, 0.0, 0.6);
        assert_eq!(input_edges(&pb.finish().unwrap(), 1.0), 16);
    }

    /// A stroke that dashes to nothing still costs its pieces: 1 000
    /// contours in the gap are 4 000 units — drawn as nothing with that
    /// much left, refused with one unit less, recording nothing. (Review.)
    #[test]
    fn a_stroke_that_dashes_to_nothing_still_costs() {
        let mut pb = PathBuilder::new();
        for i in 0..1000 {
            pb.move_to(5.0, (i % 60) as f32);
            pb.line_to(10.0, (i % 60) as f32);
        }
        let path = pb.finish().unwrap();
        let a = [3.0, 100.0];
        let stroke = Stroke {
            width: 1.0,
            dash: StrokeDash::new(vec![3.0, 100.0], 4.0),
            ..Default::default()
        };
        let ts = Transform::identity();
        let mut fresh = DashBudget::default();
        assert!(matches!(
            dashed_stroke(&path, &stroke, &a, ts, 64, 64, &mut fresh),
            Ok(DashedStroke::Nothing)
        ));
        assert_eq!(fresh.edges, 4000);
        let with = |edges: u64| DashBudget {
            row_work: 0.0,
            edges,
        };
        let mut at = with(MAX_DASHED_RENDER_EDGES - 4000);
        assert!(matches!(
            dashed_stroke(&path, &stroke, &a, ts, 64, 64, &mut at),
            Ok(DashedStroke::Nothing)
        ));
        assert_eq!(at.edges, MAX_DASHED_RENDER_EDGES);
        let mut over = with(MAX_DASHED_RENDER_EDGES - 3999);
        assert!(dashed_stroke(&path, &stroke, &a, ts, 64, 64, &mut over).is_err());
        assert_eq!(
            over.edges,
            MAX_DASHED_RENDER_EDGES - 3999,
            "a refusal records nothing"
        );
    }

    /// A covering stroke draws one dash but counts every dash it built,
    /// by its pieces: a path of 100 curves dashed into a few dashes costs
    /// its own pieces and its dashes' (the 4 of a straight dash each would
    /// be far less) — drawn with exactly that much left, refused with one
    /// unit less, recording nothing. (Review.)
    #[test]
    fn a_covering_dash_costs_by_its_pieces() {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 30.0);
        for _ in 0..100 {
            pb.cubic_to(60.0, 0.0, 0.0, 60.0, 0.0, 30.0);
        }
        let path = pb.finish().unwrap();
        let array = [3000.0, 1.0];
        let stroke = Stroke {
            width: 300.0,
            line_cap: tiny_skia::LineCap::Round,
            dash: StrokeDash::new(array.iter().map(|v| *v as f32).collect(), 0.0),
            ..Default::default()
        };
        let ts = Transform::identity();
        let mut fresh = DashBudget::default();
        match dashed_stroke(&path, &stroke, &array, ts, 64, 64, &mut fresh) {
            Ok(DashedStroke::Segments(one, _)) => {
                assert!(
                    one.segments().count() < path.segments().count(),
                    "one dash drawn, not the whole path"
                );
            }
            other => panic!("{:?}", other.map(|_| ())),
        }
        let dashes = path.dash(stroke.dash.as_ref().unwrap(), 1.0).unwrap();
        let contours = dashes
            .segments()
            .filter(|s| matches!(s, tiny_skia::PathSegment::MoveTo(_)))
            .count();
        assert!(contours > 1, "dashed into {contours}");
        // The path's own cost, and each dash at least its pieces (caps
        // aside, at least 4), at most with its round caps (16).
        let mut per_dash: Vec<u64> = Vec::new();
        for seg in dashes.segments() {
            if matches!(seg, tiny_skia::PathSegment::MoveTo(_)) {
                per_dash.push(0);
            } else {
                *per_dash.last_mut().unwrap() += piece_edges(&seg);
            }
        }
        let input = input_edges(&path, 1.0);
        assert!(input >= 1600, "{input}");
        let least = input + per_dash.iter().map(|e| *e.max(&4)).sum::<u64>();
        let most = input + per_dash.iter().map(|e| e + 16).sum::<u64>();
        assert!(
            (least..=most).contains(&fresh.edges),
            "{} not in {least}..={most} ({per_dash:?})",
            fresh.edges
        );
        let e = fresh.edges;
        let with = |edges: u64| DashBudget {
            row_work: 0.0,
            edges,
        };
        assert!(dashed_stroke(
            &path,
            &stroke,
            &array,
            ts,
            64,
            64,
            &mut with(MAX_DASHED_RENDER_EDGES - e)
        )
        .is_ok());
        let mut over = with(MAX_DASHED_RENDER_EDGES - e + 1);
        assert!(dashed_stroke(&path, &stroke, &array, ts, 64, 64, &mut over).is_err());
        assert_eq!(
            over.edges,
            MAX_DASHED_RENDER_EDGES - e + 1,
            "a refusal records nothing"
        );
    }

    /// The per-stroke bound's edge: a dashed path grown one piece at a
    /// time is drawn while its estimate stays within
    /// `MAX_DASHED_ROW_WORK` and refused, typed, from the first piece that
    /// takes it over — never a different error.
    #[test]
    fn the_dashed_bound_refuses_exactly_past_its_limit() {
        let stroke = Stroke {
            width: 8.0,
            line_cap: tiny_skia::LineCap::Round,
            dash: StrokeDash::new(vec![1.0, 3.0], 0.0),
            ..Default::default()
        };
        let ts = Transform::identity();
        let path = |pieces: usize| {
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, 32.0);
            for i in 0..pieces {
                pb.line_to(if i % 2 == 0 { 64.0 } else { 0.0 }, 32.0);
            }
            pb.finish().unwrap()
        };
        let (mut last_drawn, mut refused_at) = (0.0, None);
        for pieces in (1..20_000).step_by(25) {
            let mut spent = DashBudget::default();
            match dashed_stroke(&path(pieces), &stroke, &[1.0, 3.0], ts, 64, 64, &mut spent) {
                Ok(DashedStroke::Segments(..)) => {
                    assert!(spent.row_work <= MAX_DASHED_ROW_WORK, "{pieces}: {spent:?}");
                    last_drawn = spent.row_work;
                }
                Err(Error::Unsupported {
                    feature: "dashed stroke",
                    ..
                }) => {
                    assert_eq!(spent.row_work, 0.0, "a refusal records nothing");
                    assert_eq!(spent.edges, 0, "a refusal records nothing");
                    refused_at = Some(pieces);
                    break;
                }
                other => panic!("{pieces}: {:?}", other.map(|_| ())),
            }
        }
        assert!(refused_at.is_some(), "never refused");
        assert!(
            last_drawn > MAX_DASHED_ROW_WORK / 2.0,
            "drawn up to {last_drawn}"
        );
    }

    /// A narrowed stroke (`bounded_stroke`) paints what the same stroke
    /// paints at another covering width — three times wider, which the
    /// rasteriser can still take — up to the rasteriser's rounding where
    /// an edge's far endpoints differ (measured: one byte in 3 000 cases,
    /// by 16).
    #[test]
    fn a_narrowed_stroke_draws_the_same_pixels() {
        let mut rnd = rng(0x2545_f491_4f6c_dd1d);
        let paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        let (mut narrowed, mut refused) = (0, 0);
        for k in 0..3000 {
            let (path, mut stroke, ts) = scene(&mut rnd, k);
            stroke.dash = None;
            stroke.width = 1e12;
            let Ok(n) = bounded_stroke(&stroke, ts, &path, 64, 64) else {
                refused += 1;
                continue;
            };
            narrowed += 1;
            let mut wider = n.clone();
            wider.width *= 3.0;
            let (mut a, mut b) = (Pixmap::new(64, 64).unwrap(), Pixmap::new(64, 64).unwrap());
            a.stroke_path(&path, &paint, &n, ts, None);
            b.stroke_path(&path, &paint, &wider, ts, None);
            let off: Vec<i32> = a
                .data()
                .iter()
                .zip(b.data())
                .map(|(x, y)| (*x as i32 - *y as i32).abs())
                .filter(|d| *d > 0)
                .collect();
            assert!(
                off.len() <= 4 && off.iter().all(|d| *d <= 32),
                "case {k}: {} bytes differ (max {:?}): {n:?} under {ts:?}",
                off.len(),
                off.iter().max()
            );
        }
        assert!(
            narrowed > 500 && refused > 500,
            "narrowed {narrowed}, refused {refused}"
        );
    }

    /// The common case exactly: a form BBox on whole device pixels,
    /// applied again (nested forms with one BBox), with a flipped page
    /// transform as `paint_ts` gives it.
    #[test]
    fn an_aligned_rect_holds_its_own_coverage() {
        for (x0, y0, x1, y1) in [
            (0, 0, 64, 64),
            (3, 5, 40, 22),
            (0, 10, 7, 64),
            (-5, -5, 70, 70),
        ] {
            let ts = Transform::from_row(1.0, 0.0, 0.0, -1.0, 0.0, 64.0);
            let r = [x0 as f32, y0 as f32, x1 as f32, y1 as f32];
            let mut mask = Mask::new(64, 64).unwrap();
            mask.fill_path(&rect_path(r), FillRule::Winding, true, ts);
            let b = mask_bounds(&mask).unwrap();
            let quad = [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])].map(|(x, y)| {
                let mut p = tiny_skia::Point { x, y };
                ts.map_point(&mut p);
                (p.x as f64, p.y as f64)
            });
            assert!(quad_holds_box(&quad, b), "{r:?}");
            let mut after = mask.clone();
            after.intersect_path(&rect_path(r), FillRule::Winding, true, ts);
            assert!(after.data() == mask.data(), "{r:?}");
        }
    }
}
