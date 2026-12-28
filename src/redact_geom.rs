//! Cutting painted paths at redaction rects (`redact`).
//!
//! A path that crosses a rect's edge is rewritten so that nothing it
//! paints reaches inside the rect, while what it paints outside stays:
//!
//! - **Fills** of axis-aligned rectangles (in page space) become the
//!   rectangles' difference with the rects — exact — when they do not
//!   overlap. Any other filled shape (curves, polygons, overlapping or
//!   rotated rectangles) is clipped to the plane outside the rects
//!   (`cut_fill`): curves stay exact where they do not cross a cut,
//!   and the fill rule is kept.
//! - **Strokes** of straight segments are cut in user space along
//!   their centreline, where the segment's cross-section (and cap)
//!   would reach the rect's parallelogram, so the remaining band, caps
//!   included, stays outside the rect. A corner kept next to a rect
//!   must clear it by its join's own reach (a miter's tip), or the path
//!   refuses. A dashed stroke's pieces are each stroked with the
//!   pattern's phase set to where the piece starts on the original
//!   subpath (in `q … Q`), so the dashes outside fall where they did.
//!
//! A path that keeps clear of every rect is left exactly as it was.

use crate::content::Operation;
use crate::error::Error;
use crate::matrix::Matrix;
use crate::page::Rect;

/// The stroke and transform in effect when a path was painted.
#[derive(Debug, Clone)]
pub(crate) struct PathPaintState {
    pub(crate) ctm: Matrix,
    pub(crate) width: f64,
    pub(crate) cap: i64,
    pub(crate) join: i64,
    pub(crate) miter_limit: f64,
    /// The dash array and phase; `None` for a solid line.
    pub(crate) dash: Option<(Vec<f64>, f64)>,
    /// Stroking is opaque in the Normal blend mode: stroking two
    /// overlapping pieces separately shows the same as one stroke.
    pub(crate) opaque: bool,
}

/// The outcome of [`cut_path`].
pub(crate) enum Cut {
    /// Nothing the path paints reaches inside a rect.
    Unchanged,
    /// Replace the path object (its construction ops and painting op)
    /// with these ops.
    Replace(Vec<Operation>),
}

/// Page-space polylines with their closed flag.
/// User-space polylines with their closed flag, the arc length along
/// their original subpath at which each starts (where its dash pattern
/// stands), and whether they are stroked with square caps instead of
/// the original round ones (a piece both of whose ends are cuts).
type Lines = Vec<(Vec<(f64, f64)>, bool, f64, bool)>;

struct Subpath {
    /// Page-space points.
    pts: Vec<(f64, f64)>,
    /// The same points in user space.
    upts: Vec<(f64, f64)>,
    /// The segments in user space (the closing one not included).
    segs: Vec<USeg>,
    closed: bool,
    curved: bool,
}

type P2 = (f64, f64);

/// User-space curved subpaths (or pieces of them) with their closed flag.
type Curves = Vec<(Vec<USeg>, bool)>;

/// A user-space segment of a subpath.
#[derive(Clone, Copy, Debug)]
enum USeg {
    Line(P2, P2),
    Cubic(P2, P2, P2, P2),
}

impl USeg {
    fn start(&self) -> P2 {
        match *self {
            USeg::Line(a, _) | USeg::Cubic(a, _, _, _) => a,
        }
    }
    fn end(&self) -> P2 {
        match *self {
            USeg::Line(_, b) | USeg::Cubic(_, _, _, b) => b,
        }
    }
    fn points(&self) -> Vec<P2> {
        match *self {
            USeg::Line(a, b) => vec![a, b],
            USeg::Cubic(a, b, c, d) => vec![a, b, c, d],
        }
    }
    /// The two halves at t = ½ (de Casteljau; exact sub-curves).
    fn split(&self) -> (USeg, USeg) {
        let mid = |p: P2, q: P2| ((p.0 + q.0) / 2.0, (p.1 + q.1) / 2.0);
        match *self {
            USeg::Line(a, b) => {
                let m = mid(a, b);
                (USeg::Line(a, m), USeg::Line(m, b))
            }
            USeg::Cubic(a, b, c, d) => {
                let (ab, bc, cd) = (mid(a, b), mid(b, c), mid(c, d));
                let (abc, bcd) = (mid(ab, bc), mid(bc, cd));
                let m = mid(abc, bcd);
                (USeg::Cubic(a, ab, abc, m), USeg::Cubic(m, bcd, cd, d))
            }
        }
    }
    /// The direction leaving the start and arriving at the end (the
    /// first and last distinct control points).
    fn tangents(&self) -> (Option<P2>, Option<P2>) {
        let p = self.points();
        let first = p
            .iter()
            .skip(1)
            .find(|q| **q != p[0])
            .map(|q| (q.0 - p[0].0, q.1 - p[0].1));
        let n = p.len() - 1;
        let last = p[..n]
            .iter()
            .rev()
            .find(|q| **q != p[n])
            .map(|q| (p[n].0 - q.0, p[n].1 - q.1));
        (first, last)
    }
}

fn unsupported(detail: impl Into<String>) -> Error {
    Error::Unsupported {
        feature: "redaction of a path crossing a rect's edge",
        detail: detail.into(),
    }
}

/// The subpath a segment extends: the last one, or — when that one is
/// closed (`h`, `re`) — a new one from its start, where §8.5.2.1 leaves
/// the current point. `None` before any subpath.
fn open_subpath<'s>(
    subs: &'s mut Vec<Subpath>,
    tp: &impl Fn(f64, f64) -> (f64, f64),
) -> Option<&'s mut Subpath> {
    let last = subs.last()?;
    if last.closed {
        let start = last.upts[0];
        subs.push(Subpath {
            pts: vec![tp(start.0, start.1)],
            upts: vec![start],
            segs: Vec::new(),
            closed: false,
            curved: false,
        });
    }
    subs.last_mut()
}

/// Cut the path built by `construction` and painted by `paint` at
/// `rects` (page space).
pub(crate) fn cut_path(
    construction: &[Operation],
    paint: &Operation,
    st: &PathPaintState,
    rects: &[Rect],
) -> Result<Cut, Error> {
    use Operation as O;
    let m = st.ctm;
    let inv = invert(&m).ok_or_else(|| unsupported("the CTM is not invertible"))?;
    let tp = |x: f64, y: f64| m.transform(x, y);

    // ---- parse the construction into page-space subpaths -----------
    let mut subs: Vec<Subpath> = Vec::new();
    for op in construction {
        match op {
            O::MoveTo(x, y) => subs.push(Subpath {
                pts: vec![tp(*x, *y)],
                upts: vec![(*x, *y)],
                segs: Vec::new(),
                closed: false,
                curved: false,
            }),
            O::LineTo(x, y) => {
                let s = open_subpath(&mut subs, &tp)
                    .ok_or_else(|| unsupported("a segment without a current point"))?;
                let cur = s.segs.last().map(|g| g.end()).unwrap_or(s.upts[0]);
                s.segs.push(USeg::Line(cur, (*x, *y)));
                s.pts.push(tp(*x, *y));
                s.upts.push((*x, *y));
            }
            O::CurveTo(..) | O::CurveToV(..) | O::CurveToY(..) => {
                let s = open_subpath(&mut subs, &tp)
                    .ok_or_else(|| unsupported("a curve without a current point"))?;
                let cur = s.segs.last().map(|g| g.end()).unwrap_or(s.upts[0]);
                let seg = match *op {
                    O::CurveTo(x1, y1, x2, y2, x3, y3) => {
                        USeg::Cubic(cur, (x1, y1), (x2, y2), (x3, y3))
                    }
                    O::CurveToV(x2, y2, x3, y3) => USeg::Cubic(cur, cur, (x2, y2), (x3, y3)),
                    O::CurveToY(x1, y1, x3, y3) => USeg::Cubic(cur, (x1, y1), (x3, y3), (x3, y3)),
                    _ => unreachable!("matched above"),
                };
                s.curved = true;
                for q in seg.points().into_iter().skip(1) {
                    s.pts.push(tp(q.0, q.1));
                    s.upts.push(q);
                }
                s.segs.push(seg);
            }
            O::ClosePath => {
                if let Some(s) = subs.last_mut() {
                    s.closed = true;
                }
            }
            O::Rectangle(x, y, w, h) => subs.push(Subpath {
                pts: vec![
                    tp(*x, *y),
                    tp(*x + *w, *y),
                    tp(*x + *w, *y + *h),
                    tp(*x, *y + *h),
                ],
                upts: vec![(*x, *y), (*x + *w, *y), (*x + *w, *y + *h), (*x, *y + *h)],
                segs: vec![
                    USeg::Line((*x, *y), (*x + *w, *y)),
                    USeg::Line((*x + *w, *y), (*x + *w, *y + *h)),
                    USeg::Line((*x + *w, *y + *h), (*x, *y + *h)),
                ],
                closed: true,
                curved: false,
            }),
            _ => return Err(unsupported(format!("{} in a path", op.name()))),
        }
    }
    let closes = matches!(
        paint,
        O::CloseAndStroke | O::CloseFillAndStroke | O::CloseFillAndStrokeEvenOdd
    );
    let (fill, even_odd, stroke) = match paint {
        O::Stroke => (false, false, true),
        O::CloseAndStroke => {
            if let Some(s) = subs.last_mut() {
                s.closed = true;
            }
            (false, false, true)
        }
        O::Fill => (true, false, false),
        O::FillEvenOdd => (true, true, false),
        O::FillAndStroke => (true, false, true),
        O::FillAndStrokeEvenOdd => (true, true, true),
        O::CloseFillAndStroke | O::CloseFillAndStrokeEvenOdd => {
            if let Some(s) = subs.last_mut() {
                s.closed = true;
            }
            (true, matches!(paint, O::CloseFillAndStrokeEvenOdd), true)
        }
        _ => return Err(unsupported(format!("painting op {}", paint.name()))),
    };
    if !m.is_finite() || rects.is_empty() {
        return Err(unsupported("non-finite geometry"));
    }

    // A path is touched when it comes within SLACK of a rect (or of its
    // reach), and then cut at twice that: the cut pieces, mapped to
    // user space and back, stay clear of the touch test, so running
    // the cut again on the output changes nothing.
    let tested: Vec<Rect> = rects.iter().map(|r| grow(r, SLACK)).collect();

    // ---- fill --------------------------------------------------------
    let mut fill_rects: Option<Vec<[f64; 4]>> = None; // page-space pieces
    let mut fill_loops: Option<Vec<Vec<USeg>>> = None; // user-space pieces
    if fill {
        let hull = |s: &Subpath| bbox(&s.pts);
        let near: Vec<bool> = subs
            .iter()
            .map(|s| tested.iter().any(|r| overlaps_open(&hull(s), r)))
            .collect();
        let boxes: Option<Vec<[f64; 4]>> = subs.iter().map(axis_rect).collect();
        let disjoint = boxes.as_ref().is_some_and(|boxes| {
            boxes.iter().enumerate().all(|(i, a)| {
                boxes[i + 1..]
                    .iter()
                    .all(|b| !(a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]))
            })
        });
        if near.iter().any(|&n| n) && !disjoint {
            // Any other shape: each subpath near a rect clipped to the
            // plane outside the rects, curves kept exact where they do
            // not cross a cut (`cut_fill`).
            fill_loops = Some(cut_fill(&subs, &near, &m, rects)?);
        } else if near.iter().any(|&n| n) {
            let boxes = boxes.expect("disjoint rectangles");
            let _ = even_odd; // disjoint pieces fill alike under either rule
            let mut pieces = Vec::new();
            for b in boxes {
                let mut parts = vec![b];
                for r in rects {
                    parts = parts
                        .into_iter()
                        .flat_map(|p| subtract(p, &grow(r, 2.0 * SLACK)))
                        .collect();
                }
                pieces.extend(parts);
            }
            fill_rects = Some(pieces);
        }
    }

    // ---- stroke --------------------------------------------------------
    // Worked in user space, where the stroke is defined (§8.5.3.2):
    // each rect maps to a parallelogram there, the band, caps and
    // joins are exact.
    let mut stroke_lines: Option<(Lines, Curves)> = None;
    if stroke {
        // A hairline (`0 w`) is cut as its centreline: readers draw it a
        // device pixel wide, ink at pixel scale like any kept edge's.
        let half = st.width.abs() / 2.0;
        if !half.is_finite() {
            return Err(unsupported("a non-finite line width"));
        }
        // How far a cap reaches past an end along the segment: none for
        // butt; a square's half side for square; a round cap is bounded
        // by that square.
        let ext = if st.cap == 0 { 0.0 } else { half };
        let limit = if st.miter_limit.is_finite() && st.miter_limit >= 1.0 {
            st.miter_limit
        } else {
            1.0
        };
        let quad = |r: &Rect| -> Vec<(f64, f64)> {
            [
                (r.llx, r.lly),
                (r.urx, r.lly),
                (r.urx, r.ury),
                (r.llx, r.ury),
            ]
            .iter()
            .map(|&(x, y)| inv.transform(x, y))
            .collect()
        };
        let quads_test: Vec<Vec<(f64, f64)>> = tested.iter().map(quad).collect();
        let quads_cut: Vec<Vec<(f64, f64)>> =
            rects.iter().map(|r| quad(&grow(r, 2.0 * SLACK))).collect();
        let quads_exact: Vec<Vec<(f64, f64)>> = rects.iter().map(quad).collect();
        // The reach of the join at `pts[i]` between its neighbours, as a
        // distance from the vertex: the miter tip when within the limit,
        // else the bevel / round extent (half the width).
        let join_reach = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| -> f64 {
            if st.join != 0 {
                return half;
            }
            match (norm((b.0 - a.0, b.1 - a.1)), norm((c.0 - b.0, c.1 - b.1))) {
                (Some(u), Some(v)) => {
                    let cos = -(u.0 * v.0 + u.1 * v.1);
                    let sin_half = ((1.0 - cos) / 2.0).max(0.0).sqrt();
                    if sin_half > 0.0 && 1.0 / sin_half <= limit {
                        half / sin_half
                    } else {
                        half
                    }
                }
                _ => half,
            }
        };
        let clear_of = |p: (f64, f64), r: f64| quads_exact.iter().all(|q| poly_dist(p, q) >= r);
        let mut out: Lines = Vec::new();
        let mut curves_out: Vec<(Vec<USeg>, bool)> = Vec::new();
        let mut changed = false;
        for s in &subs {
            if s.curved {
                // Curves are cut by subdivision: a sub-curve is kept, as
                // an exact de Casteljau piece of the original, when its
                // control points' page bounds grown by the stroke's
                // reach clear every rect (the curve lies inside its
                // control hull, its band and caps within the reach);
                // pieces still near a rect after MAX_SPLIT halvings are
                // removed.
                let reach = half * std::f64::consts::SQRT_2 * max_stretch(&m);
                let cut_boxes: Vec<Rect> = rects.iter().map(|r| grow(r, 2.0 * SLACK)).collect();
                // A segment of zero length draws nothing and readers
                // skip it: the joins are between the segments around it.
                let mut segs: Vec<USeg> = s
                    .segs
                    .iter()
                    .copied()
                    .filter(|g| g.points().iter().any(|q| *q != g.start()))
                    .collect();
                let start = s.upts[0];
                let last = segs.last().map(|g| g.end()).unwrap_or(start);
                if s.closed && last != start {
                    segs.push(USeg::Line(last, start));
                }
                let mut kept: Vec<Option<USeg>> = Vec::new();
                let mut budget = MAX_CURVE_PIECES;
                for g in &segs {
                    keep_clear(*g, &m, reach, &cut_boxes, 0, &mut kept, &mut budget)?;
                }
                let cut = kept.iter().any(|k| k.is_none());
                let mut pieces: Vec<Vec<USeg>> = Vec::new();
                let mut cur: Vec<USeg> = Vec::new();
                for k in kept {
                    match k {
                        Some(g) => cur.push(g),
                        None if !cur.is_empty() => pieces.push(std::mem::take(&mut cur)),
                        None => {}
                    }
                }
                if !cur.is_empty() {
                    pieces.push(cur);
                }
                // A closed subpath cut somewhere: the last piece runs on
                // into the first through the start point.
                let closed_whole = s.closed && !cut;
                if s.closed && cut && pieces.len() >= 2 {
                    let first_starts = pieces[0][0].start() == start;
                    let last_ends =
                        pieces.last().and_then(|p| p.last()).map(|g| g.end()) == Some(start);
                    if first_starts && last_ends {
                        let mut merged = pieces.pop().expect("two or more");
                        merged.extend(pieces[0].iter().copied());
                        pieces[0] = merged;
                    }
                }
                // Every join kept (between consecutive pieces of the
                // original, and at a closed subpath's start) must clear
                // the rects by its own reach.
                for p in &pieces {
                    let mut joins: Vec<(USeg, USeg)> = p.windows(2).map(|w| (w[0], w[1])).collect();
                    if closed_whole {
                        joins.push((*p.last().expect("non-empty"), p[0]));
                    }
                    for (a, b) in joins {
                        let v = a.end();
                        let (Some(tin), Some(tout)) = (a.tangents().1, b.tangents().0) else {
                            if !clear_of(v, half) {
                                return Err(unsupported("a corner whose join reaches a rect"));
                            }
                            continue;
                        };
                        let r =
                            join_reach((v.0 - tin.0, v.1 - tin.1), v, (v.0 + tout.0, v.1 + tout.1));
                        if !clear_of(v, r) {
                            return Err(unsupported("a corner whose join reaches a rect"));
                        }
                    }
                }
                if closed_whole && s.segs.last().map(|g| g.end()) != Some(start) {
                    // Drop the closing line added above: `h` draws it.
                    pieces[0].pop();
                }
                if cut {
                    changed = true;
                    if st.dash.is_some() {
                        return Err(unsupported("a dashed curve cut at a rect"));
                    }
                    curves_out.extend(pieces.into_iter().map(|p| (p, false)));
                } else {
                    curves_out.extend(pieces.into_iter().map(|p| (p, s.closed)));
                }
                continue;
            }
            // Repeated points draw nothing and hide the real joins:
            // drop them, and a closing point equal to the start.
            let mut pts: Vec<(f64, f64)> = Vec::with_capacity(s.upts.len());
            for &p in &s.upts {
                if pts.last() != Some(&p) {
                    pts.push(p);
                }
            }
            if s.closed && pts.len() > 1 && pts.first() == pts.last() {
                pts.pop();
            }
            let n = pts.len();
            if n < 2 {
                // A dot (round or square caps): within the cap reach.
                if !clear_of(pts[0], half * std::f64::consts::SQRT_2) {
                    return Err(unsupported("a degenerate subpath near a rect"));
                }
                out.push((s.upts.clone(), s.closed, 0.0, false));
                continue;
            }
            let seg_count = if s.closed { n } else { n - 1 };
            let seg = |k: usize| (pts[k], pts[(k + 1) % n]);
            // The centreline positions whose stroke cross-section (and
            // cap) would reach into a rect: the rect's parallelogram
            // grown by the cross-section, a convex polygon.
            let forbidden = |a: (f64, f64), b: (f64, f64), quads: &[Vec<(f64, f64)>]| {
                let u = norm((b.0 - a.0, b.1 - a.1)).expect("no repeated points");
                let nrm = (-u.1, u.0);
                let k: Vec<(f64, f64)> = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                    .iter()
                    .map(|&(sa, sb)| {
                        (
                            sa * ext * u.0 + sb * half * nrm.0,
                            sa * ext * u.1 + sb * half * nrm.1,
                        )
                    })
                    .collect();
                quads
                    .iter()
                    .map(|q| {
                        let sum: Vec<(f64, f64)> = q
                            .iter()
                            .flat_map(|p| k.iter().map(move |d| (p.0 + d.0, p.1 + d.1)))
                            .collect();
                        convex_hull(sum)
                    })
                    .collect::<Vec<_>>()
            };
            let cut_here = (0..seg_count).any(|k| {
                let (a, b) = seg(k);
                kept_intervals_poly(a, b, &forbidden(a, b, &quads_test)).as_slice() != [(0.0, 1.0)]
            });
            if !cut_here {
                // Untouched, but every join must clear the rects.
                for i in 0..n {
                    let prev = if i == 0 {
                        if s.closed {
                            n - 1
                        } else {
                            continue;
                        }
                    } else {
                        i - 1
                    };
                    let next = if i + 1 == n {
                        if s.closed {
                            0
                        } else {
                            continue;
                        }
                    } else {
                        i + 1
                    };
                    if !clear_of(pts[i], join_reach(pts[prev], pts[i], pts[next])) {
                        return Err(unsupported("a corner whose join reaches a rect"));
                    }
                }
                out.push((s.upts.clone(), s.closed, 0.0, false));
                continue;
            }
            changed = true;
            let mut pieces: Vec<(Vec<(f64, f64)>, f64)> = Vec::new();
            let mut cur: Vec<(f64, f64)> = Vec::new();
            let mut cur_at = 0.0f64;
            let mut along = 0.0f64;
            for k in 0..seg_count {
                let (a, b) = seg(k);
                let len = dist(a, b);
                for (t0, t1) in kept_intervals_poly(a, b, &forbidden(a, b, &quads_cut)) {
                    let p1 = lerp(a, b, t1);
                    if t0 == 0.0 && cur.last() == Some(&a) {
                        cur.push(p1);
                    } else {
                        if cur.len() >= 2 {
                            pieces.push((std::mem::take(&mut cur), cur_at));
                        }
                        cur = vec![lerp(a, b, t0), p1];
                        cur_at = along + t0 * len;
                    }
                }
                along += len;
            }
            if cur.len() >= 2 {
                pieces.push((cur, cur_at));
            }
            // A closed subpath: a last piece ending at the start vertex
            // runs on into a first piece starting there — unless dashed,
            // where the pattern restarts at the start vertex.
            if s.closed && pieces.len() >= 2 && st.dash.is_none() {
                let start = pts[0];
                if pieces[0].0[0] == start && pieces.last().and_then(|p| p.0.last()) == Some(&start)
                {
                    let (mut merged, at) = pieces.pop().expect("two or more");
                    merged.extend_from_slice(&pieces[0].0[1..]);
                    pieces[0] = (merged, at);
                }
            }
            for (p, at) in pieces {
                for i in 1..p.len() - 1 {
                    if !clear_of(p[i], join_reach(p[i - 1], p[i], p[i + 1])) {
                        return Err(unsupported("a corner whose join reaches a rect"));
                    }
                }
                if p.windows(2).map(|w| dist(w[0], w[1])).sum::<f64>() > 0.0 {
                    // A round-capped piece both of whose ends are cuts:
                    // the cuts were pulled back by the cap's square, so a
                    // square cap ends the band exactly where the rect
                    // begins (a round one would leave its corners out).
                    // Only when both ends are cuts strictly inside a
                    // segment: an original end keeps its round cap, and a
                    // piece starting or ending at an original vertex (the
                    // segment beyond it cut away) would put a square cap
                    // where the original had a join.
                    let at_vertex = pts.contains(&p[0]) || pts.contains(&p[p.len() - 1]);
                    let square = st.cap == 1 && st.dash.is_none() && !at_vertex;
                    out.push((p, false, at, square));
                }
            }
        }
        if changed {
            if let Some((d, phase)) = &st.dash {
                // Each piece restarts the pattern at its own phase:
                // only a well-formed pattern is followed exactly.
                let ok = phase.is_finite()
                    && *phase >= 0.0
                    && d.iter().all(|x| x.is_finite() && *x >= 0.0)
                    && d.iter().sum::<f64>() > 0.0;
                if !ok {
                    return Err(unsupported("a dashed stroke with a degenerate pattern"));
                }
                // Each piece is its own stroke: where two overlap,
                // translucent or blended paint would show twice.
                if out.len() > 1 && !st.opaque {
                    return Err(unsupported(
                        "a dashed stroke that is not opaque (/CA, /BM) cut into pieces",
                    ));
                }
            }
            stroke_lines = Some((out, curves_out));
        }
    }

    if fill_rects.is_none() && fill_loops.is_none() && stroke_lines.is_none() {
        return Ok(Cut::Unchanged);
    }

    // ---- emit, in user space -----------------------------------------
    let back = |p: (f64, f64)| inv.transform(p.0, p.1);
    let mut ops = Vec::new();
    if fill {
        match (&fill_rects, &fill_loops) {
            (_, Some(loops)) => {
                // One path, one fill: the pieces' windings add up to the
                // original's outside the rects (see `cut_fill`).
                for l in loops {
                    push_segments(&mut ops, l, true);
                }
                if !loops.is_empty() {
                    ops.push(if even_odd { O::FillEvenOdd } else { O::Fill });
                }
            }
            (Some(rs), None) => {
                let axis = (m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0);
                for r in rs {
                    // Under an axis-aligned CTM a piece is a rectangle in
                    // user space too: written as one (`re`).
                    if axis {
                        let (p, q) = (back((r[0], r[1])), back((r[2], r[3])));
                        let (x0, y0) = (p.0.min(q.0), p.1.min(q.1));
                        ops.push(O::Rectangle(x0, y0, p.0.max(q.0) - x0, p.1.max(q.1) - y0));
                        continue;
                    }
                    let a = back((r[0], r[1]));
                    let b = back((r[2], r[1]));
                    let c = back((r[2], r[3]));
                    let d = back((r[0], r[3]));
                    ops.push(O::MoveTo(a.0, a.1));
                    ops.push(O::LineTo(b.0, b.1));
                    ops.push(O::LineTo(c.0, c.1));
                    ops.push(O::LineTo(d.0, d.1));
                    ops.push(O::ClosePath);
                }
                if rs.is_empty() {
                    // Nothing left to fill.
                } else {
                    ops.push(O::Fill);
                }
            }
            (None, None) => {
                // The fill is untouched: paint it as before (rule kept).
                ops.extend(construction.iter().cloned());
                ops.push(if even_odd { O::FillEvenOdd } else { O::Fill });
            }
        }
    }
    if stroke {
        match &stroke_lines {
            Some((lines, curves)) => match &st.dash {
                None => {
                    let before = ops.len();
                    for (pts, closed, _, _) in lines.iter().filter(|l| !l.3) {
                        push_polyline(&mut ops, pts, *closed);
                    }
                    for (segs, closed) in curves {
                        push_segments(&mut ops, segs, *closed);
                    }
                    if ops.len() > before {
                        ops.push(O::Stroke);
                    }
                    if lines.iter().any(|l| l.3) {
                        ops.push(O::SaveState);
                        ops.push(O::SetLineCap(2));
                        for (pts, closed, _, _) in lines.iter().filter(|l| l.3) {
                            push_polyline(&mut ops, pts, *closed);
                        }
                        ops.push(O::Stroke);
                        ops.push(O::RestoreState);
                    }
                }
                // Dashed: each piece is stroked with the pattern set to
                // where its start stood on the original subpath, inside
                // q … Q so the dash state after it is the original's.
                Some((d, phase)) => {
                    // An odd-length array runs through twice per period
                    // (on and off swap); written out in full, with the
                    // phase reduced into one period, so every reader
                    // places the dashes alike.
                    let mut full = d.clone();
                    if full.len() % 2 == 1 {
                        full.extend_from_slice(d);
                    }
                    let period: f64 = full.iter().sum();
                    for (pts, closed, at, _) in lines {
                        ops.push(O::SaveState);
                        ops.push(O::SetDash {
                            dashes: full.clone(),
                            phase: (phase + at) % period,
                        });
                        push_polyline(&mut ops, pts, *closed);
                        ops.push(O::Stroke);
                        ops.push(O::RestoreState);
                    }
                    // Curves reach here only uncut: their own subpaths,
                    // the pattern from its phase as before.
                    if !curves.is_empty() {
                        for (segs, closed) in curves {
                            push_segments(&mut ops, segs, *closed);
                        }
                        ops.push(O::Stroke);
                    }
                }
            },
            None => {
                // The stroke is untouched: paint it as before.
                ops.extend(construction.iter().cloned());
                ops.push(if closes { O::CloseAndStroke } else { O::Stroke });
            }
        }
    }
    Ok(Cut::Replace(ops))
}

/// The most pieces one filled path is cut into.
const MAX_FILL_PIECES: usize = 10_000;

/// The filled subpaths cut at `rects` (page space): each subpath that
/// comes near a rect is clipped, rect by rect, to the four strips that
/// make up the plane outside it (grown by twice the slack) — `x ≤ x0`,
/// `x ≥ x1`, and between them `y ≤ y0`, `y ≥ y1` — the others are kept
/// as they are. A clip to a convex region keeps the winding number of
/// every point inside it and gives 0 outside (Sutherland–Hodgman: what
/// it drops is closed loops of the outer half-plane), and the strips do
/// not overlap, so the pieces filled as one path, under the original
/// rule, paint what the original painted outside the rects and nothing
/// inside. Closed loops in user space.
fn cut_fill(
    subs: &[Subpath],
    near: &[bool],
    m: &Matrix,
    rects: &[Rect],
) -> Result<Vec<Vec<USeg>>, Error> {
    let mut budget = MAX_CURVE_PIECES;
    // A page-space half-plane `α x + β y ≤ γ` in user space.
    let user = |(al, be, ga): (f64, f64, f64)| {
        (
            al * m.a + be * m.b,
            al * m.c + be * m.d,
            ga - al * m.e - be * m.f,
        )
    };
    let page_box = |l: &[USeg]| {
        let pts: Vec<P2> = l
            .iter()
            .flat_map(|g| g.points())
            .map(|p| m.transform(p.0, p.1))
            .collect();
        bbox(&pts)
    };
    let mut out = Vec::new();
    for (s, &is_near) in subs.iter().zip(near) {
        // The subpath as a closed loop (a fill closes it), without the
        // segments that draw nothing.
        let mut lp: Vec<USeg> = s
            .segs
            .iter()
            .copied()
            .filter(|g| g.points().iter().any(|q| *q != g.start()))
            .collect();
        let start = s.upts[0];
        let last = lp.last().map(|g| g.end()).unwrap_or(start);
        if last != start {
            lp.push(USeg::Line(last, start));
        }
        // Fills nothing: no segment, or one straight one (a single
        // closed curve encloses an area).
        if lp.is_empty() || (lp.len() == 1 && matches!(lp[0], USeg::Line(..))) {
            continue;
        }
        if !is_near {
            out.push(lp);
            continue;
        }
        let mut pieces = vec![lp];
        for r in rects {
            let g = grow(r, 2.0 * SLACK);
            let strips: [Vec<(f64, f64, f64)>; 4] = [
                vec![(1.0, 0.0, g.llx)],
                vec![(-1.0, 0.0, -g.urx)],
                vec![(-1.0, 0.0, -g.llx), (1.0, 0.0, g.urx), (0.0, 1.0, g.lly)],
                vec![(-1.0, 0.0, -g.llx), (1.0, 0.0, g.urx), (0.0, -1.0, -g.ury)],
            ];
            let mut next = Vec::new();
            for p in pieces {
                if !overlaps_open(&page_box(&p), &g) {
                    next.push(p);
                    continue;
                }
                for strip in &strips {
                    let mut q = p.clone();
                    for h in strip {
                        q = clip_half(&q, user(*h), &mut budget)?;
                        if q.is_empty() {
                            break;
                        }
                    }
                    if q.len() >= 2 || matches!(q.first(), Some(USeg::Cubic(..))) {
                        next.push(q);
                    }
                }
            }
            if next.len() > MAX_FILL_PIECES {
                return Err(unsupported(
                    "a filled shape that would cut into too many pieces",
                ));
            }
            pieces = next;
        }
        out.extend(pieces);
    }
    Ok(out)
}

/// The closed loop `lp` clipped to the half-plane `a x + b y ≤ c`: its
/// segments inside kept (a curve crossing the boundary halved until its
/// parts are on one side, or at `MAX_SPLIT` replaced by its chord), the
/// gaps closed along the boundary.
fn clip_half(lp: &[USeg], h: (f64, f64, f64), budget: &mut u64) -> Result<Vec<USeg>, Error> {
    let side = |p: P2| h.0 * p.0 + h.1 * p.1 - h.2;
    fn split_line(a: P2, b: P2, sa: f64, sb: f64) -> Option<USeg> {
        match (sa <= 0.0, sb <= 0.0) {
            (true, true) => Some(USeg::Line(a, b)),
            (false, false) => None,
            _ => {
                let t = sa / (sa - sb);
                let m = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                Some(if sa <= 0.0 {
                    USeg::Line(a, m)
                } else {
                    USeg::Line(m, b)
                })
            }
        }
    }
    fn classify(
        g: USeg,
        side: &dyn Fn(P2) -> f64,
        depth: u32,
        out: &mut Vec<USeg>,
        budget: &mut u64,
    ) -> Result<(), Error> {
        if *budget == 0 {
            return Err(unsupported(
                "a filled shape that would split into too many pieces",
            ));
        }
        *budget -= 1;
        let v: Vec<f64> = g.points().into_iter().map(side).collect();
        if !v.iter().all(|x| x.is_finite()) {
            return Err(unsupported("non-finite geometry"));
        }
        if v.iter().all(|x| *x <= 0.0) {
            out.push(g);
            return Ok(());
        }
        if v.iter().all(|x| *x >= 0.0) {
            return Ok(());
        }
        match g {
            USeg::Line(a, b) => out.extend(split_line(a, b, v[0], v[1])),
            USeg::Cubic(a, _, _, d) if depth >= MAX_SPLIT => {
                out.extend(split_line(a, d, v[0], v[3]))
            }
            USeg::Cubic(..) => {
                let (l, r) = g.split();
                classify(l, side, depth + 1, out, budget)?;
                classify(r, side, depth + 1, out, budget)?;
            }
        }
        Ok(())
    }
    let mut kept = Vec::new();
    for g in lp {
        classify(*g, &side, 0, &mut kept, budget)?;
    }
    let mut res: Vec<USeg> = Vec::with_capacity(kept.len() + 2);
    for g in kept {
        if let Some(e) = res.last().map(|l: &USeg| l.end()) {
            if e != g.start() {
                res.push(USeg::Line(e, g.start()));
            }
        }
        res.push(g);
    }
    if let (Some(f), Some(l)) = (res.first().map(|g| g.start()), res.last().map(|g| g.end())) {
        if f != l {
            res.push(USeg::Line(l, f));
        }
    }
    Ok(res)
}

fn push_segments(ops: &mut Vec<Operation>, segs: &[USeg], closed: bool) {
    let Some(first) = segs.first() else { return };
    let s = first.start();
    ops.push(Operation::MoveTo(s.0, s.1));
    for g in segs {
        match *g {
            USeg::Line(_, b) => ops.push(Operation::LineTo(b.0, b.1)),
            USeg::Cubic(_, b, c, d) => ops.push(Operation::CurveTo(b.0, b.1, c.0, c.1, d.0, d.1)),
        }
    }
    if closed {
        ops.push(Operation::ClosePath);
    }
}

/// The halvings after which a sub-curve still near a rect is removed
/// (a 2^-14 part of the segment).
const MAX_SPLIT: u32 = 14;

/// The most sub-curves one path is split into.
const MAX_CURVE_PIECES: u64 = 100_000;

/// Push `g` when its control points' page bounds, grown by `reach`,
/// clear every box; else halve it (up to `MAX_SPLIT` times) or, at the
/// limit, push `None` (the part is removed).
fn keep_clear(
    g: USeg,
    m: &Matrix,
    reach: f64,
    boxes: &[Rect],
    depth: u32,
    out: &mut Vec<Option<USeg>>,
    budget: &mut u64,
) -> Result<(), Error> {
    if *budget == 0 {
        return Err(unsupported("a curve that would split into too many pieces"));
    }
    *budget -= 1;
    let pts: Vec<P2> = g.points().iter().map(|p| m.transform(p.0, p.1)).collect();
    let b = bbox(&pts);
    let grown = [b[0] - reach, b[1] - reach, b[2] + reach, b[3] + reach];
    if !grown.iter().all(|v| v.is_finite()) {
        return Err(unsupported("non-finite curve"));
    }
    if boxes.iter().all(|r| !overlaps_open(&grown, r)) {
        out.push(Some(g));
        return Ok(());
    }
    // Within `reach` of a rect everywhere: no part of it would ever
    // clear the rect (a part's bounds lie in its own), so it is removed
    // now rather than halved to the limit.
    if boxes.iter().any(|r| {
        r.llx - reach < b[0] && b[2] < r.urx + reach && r.lly - reach < b[1] && b[3] < r.ury + reach
    }) {
        out.push(None);
        return Ok(());
    }
    if depth >= MAX_SPLIT {
        out.push(None);
        return Ok(());
    }
    let (a, c) = g.split();
    let at = out.len();
    keep_clear(a, m, reach, boxes, depth + 1, out, budget)?;
    keep_clear(c, m, reach, boxes, depth + 1, out, budget)?;
    // Both halves kept whole: keep `g` itself instead (the same curve,
    // without a split a rasteriser would flatten differently).
    if out[at..].iter().all(|k| k.is_some()) {
        out.truncate(at);
        out.push(Some(g));
    }
    Ok(())
}

fn push_polyline(ops: &mut Vec<Operation>, pts: &[(f64, f64)], closed: bool) {
    ops.push(Operation::MoveTo(pts[0].0, pts[0].1));
    for p in &pts[1..] {
        ops.push(Operation::LineTo(p.0, p.1));
    }
    if closed {
        ops.push(Operation::ClosePath);
    }
}

/// Page-space margin, far above rounding error and far below anything
/// visible (a millionth of a point).
pub(crate) const SLACK: f64 = 1e-6;

fn grow(r: &Rect, d: f64) -> Rect {
    Rect {
        llx: r.llx - d,
        lly: r.lly - d,
        urx: r.urx + d,
        ury: r.ury + d,
    }
}

pub(crate) fn invert(m: &Matrix) -> Option<Matrix> {
    let det = m.a * m.d - m.b * m.c;
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let a = m.d / det;
    let b = -m.b / det;
    let c = -m.c / det;
    let d = m.a / det;
    let e = -(m.e * a + m.f * c);
    let f = -(m.e * b + m.f * d);
    Some(Matrix::new(a, b, c, d, e, f))
}

/// The largest stretch of `m`'s linear part (its largest singular
/// value).
fn max_stretch(m: &Matrix) -> f64 {
    let (a, b, c, d) = (m.a, m.b, m.c, m.d);
    let s = a * a + b * b + c * c + d * d;
    let det = a * d - b * c;
    ((s + (s * s - 4.0 * det * det).max(0.0).sqrt()) / 2.0).sqrt()
}

fn bbox(p: &[(f64, f64)]) -> [f64; 4] {
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for &(x, y) in p {
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x);
        b[3] = b[3].max(y);
    }
    b
}

/// Whether box `b` and rect `r` share interior points.
fn overlaps_open(b: &[f64; 4], r: &Rect) -> bool {
    b[0] < r.urx && b[2] > r.llx && b[1] < r.ury && b[3] > r.lly
}

/// A closed four-point subpath (or `re`) that is an axis-aligned
/// rectangle in page space.
fn axis_rect(s: &Subpath) -> Option<[f64; 4]> {
    if s.curved {
        return None;
    }
    let mut p = s.pts.clone();
    if p.len() == 5 && p[0] == p[4] {
        p.pop();
    }
    if p.len() != 4 {
        return None;
    }
    let [a, b, c, d] = [p[0], p[1], p[2], p[3]];
    let ok = (a.0 == b.0 && c.0 == d.0 && b.1 == c.1 && d.1 == a.1)
        || (a.1 == b.1 && c.1 == d.1 && b.0 == c.0 && d.0 == a.0);
    ok.then(|| bbox(&p))
}

/// `b` minus `r`: up to four boxes (below, above, left, right).
fn subtract(b: [f64; 4], r: &Rect) -> Vec<[f64; 4]> {
    if !(b[0] < r.urx && b[2] > r.llx && b[1] < r.ury && b[3] > r.lly) {
        return vec![b];
    }
    let mut out = Vec::new();
    if b[1] < r.lly {
        out.push([b[0], b[1], b[2], r.lly]);
    }
    if b[3] > r.ury {
        out.push([b[0], r.ury, b[2], b[3]]);
    }
    let (y0, y1) = (b[1].max(r.lly), b[3].min(r.ury));
    if b[0] < r.llx {
        out.push([b[0], y0, r.llx, y1]);
    }
    if b[2] > r.urx {
        out.push([r.urx, y0, b[2], y1]);
    }
    out.retain(|q| q[2] > q[0] && q[3] > q[1]);
    out
}

/// Convex hull (counter-clockwise, Andrew's monotone chain).
fn convex_hull(mut p: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    p.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    p.dedup();
    if p.len() < 3 {
        return p;
    }
    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut h: Vec<(f64, f64)> = Vec::new();
    for pass in 0..2 {
        let start = h.len();
        let iter: Box<dyn Iterator<Item = &(f64, f64)>> = if pass == 0 {
            Box::new(p.iter())
        } else {
            Box::new(p.iter().rev())
        };
        for &q in iter {
            while h.len() >= start + 2 && cross(h[h.len() - 2], h[h.len() - 1], q) <= 0.0 {
                h.pop();
            }
            h.push(q);
        }
        h.pop();
    }
    h
}

/// The parameter intervals of `a`→`b` outside the interior of every
/// convex polygon in `polys` (counter-clockwise), in order.
fn kept_intervals_poly(a: (f64, f64), b: (f64, f64), polys: &[Vec<(f64, f64)>]) -> Vec<(f64, f64)> {
    let mut kept = vec![(0.0f64, 1.0f64)];
    for poly in polys {
        let Some((t0, t1)) = clip_convex(a, b, poly) else {
            continue;
        };
        let mut next = Vec::new();
        for (s0, s1) in kept {
            if t1 <= s0 || t0 >= s1 {
                next.push((s0, s1));
                continue;
            }
            if s0 < t0 {
                next.push((s0, t0));
            }
            if t1 < s1 {
                next.push((t1, s1));
            }
        }
        kept = next;
    }
    kept.retain(|(s0, s1)| s1 > s0);
    kept
}

/// The parameter range of `a`→`b` inside a convex polygon's interior
/// (Cyrus–Beck), or `None`.
fn clip_convex(a: (f64, f64), b: (f64, f64), poly: &[(f64, f64)]) -> Option<(f64, f64)> {
    if poly.len() < 3 {
        return None;
    }
    let d = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for i in 0..poly.len() {
        let p = poly[i];
        let q = poly[(i + 1) % poly.len()];
        // Inward normal of a counter-clockwise edge.
        let nrm = (-(q.1 - p.1), q.0 - p.0);
        let num = nrm.0 * (a.0 - p.0) + nrm.1 * (a.1 - p.1);
        let den = nrm.0 * d.0 + nrm.1 * d.1;
        if den == 0.0 {
            if num <= 0.0 {
                return None;
            }
        } else {
            let t = -num / den;
            if den > 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    (t0 < t1).then_some((t0, t1))
}

/// Euclidean distance from `p` to a convex polygon (0 inside).
fn poly_dist(p: (f64, f64), poly: &[(f64, f64)]) -> f64 {
    let n = poly.len();
    let mut inside = n >= 3;
    let mut best = f64::INFINITY;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let e = (b.0 - a.0, b.1 - a.1);
        let w = (p.0 - a.0, p.1 - a.1);
        let cross = e.0 * w.1 - e.1 * w.0;
        let orient = {
            // The polygon may be clockwise (a mirroring CTM).
            let c = poly[(i + 2) % n];
            e.0 * (c.1 - a.1) - e.1 * (c.0 - a.0)
        };
        if cross * orient < 0.0 {
            inside = false;
        }
        let len2 = e.0 * e.0 + e.1 * e.1;
        let t = if len2 > 0.0 {
            ((w.0 * e.0 + w.1 * e.1) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        best = best.min(dist(p, (a.0 + e.0 * t, a.1 + e.1 * t)));
    }
    if inside {
        0.0
    } else {
        best
    }
}

fn lerp(a: (f64, f64), b: (f64, f64), t: f64) -> (f64, f64) {
    if t == 0.0 {
        a
    } else if t == 1.0 {
        b
    } else {
        (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
    }
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt()
}

fn norm(v: (f64, f64)) -> Option<(f64, f64)> {
    let l = (v.0 * v.0 + v.1 * v.1).sqrt();
    (l > 0.0 && l.is_finite()).then_some((v.0 / l, v.1 / l))
}
