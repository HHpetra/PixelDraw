//! Rasterize pixel-art primitives to center-line / interior points.
//! Coordinates are signed so thick brushes can expand past the origin;
//! the canvas clips when stamping.

use std::collections::BTreeMap;

use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Uniform-run symmetric pixel-art line (`algo_line_perfect` style).
///
/// Divides the inclusive bounding box `(W, H) = (|dx| + 1, |dy| + 1)` with
/// exact `i128` arithmetic so consecutive horizontal/vertical runs differ in
/// length by at most 1, runs are palindromic whenever `W` is even or `H` is
/// odd, reversing `(x0, y0) <-> (x1, y1)` yields the exact reversed trajectory,
/// and the unique center tie (when `W` is odd and `H` is even) breaks toward
/// the smaller-`y` end so left/right roof legs (`^` and `v`) stay strictly
/// mirror-symmetric on every slope.
pub fn line_points(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    let dx = (i64::from(x1) - i64::from(x0)).abs();
    let dy = (i64::from(y1) - i64::from(y0)).abs();
    if dx == 0 && dy == 0 {
        return vec![(x0, y0)];
    }
    if dx >= dy {
        let rev = x1 < x0;
        let (ax, ay, by) = if rev { (x1, y1, y0) } else { (x0, y0, y1) };
        let sy: i64 = if by >= ay { 1 } else { -1 };
        let w = i128::from(dx) + 1;
        let h = i128::from(dy) + 1;
        let den = 2 * w;
        let mut points = Vec::with_capacity((dx + 1) as usize);
        for i in 0..=dx {
            let k = 2 * i128::from(i) + 1;
            let num = k * h;
            let q = num / den;
            let r = num % den;
            let step = if r != 0 {
                q
            } else if k < w {
                q - 1
            } else if k > w {
                q
            } else if sy > 0 {
                q - 1
            } else {
                q
            };
            points.push((
                (i64::from(ax) + i) as i32,
                (i64::from(ay) + sy * (step as i64)) as i32,
            ));
        }
        if rev {
            points.reverse();
        }
        points
    } else {
        let rev = y1 < y0;
        let (ax, ay, bx) = if rev { (x1, y1, x0) } else { (x0, y0, x1) };
        let sx: i64 = if bx >= ax { 1 } else { -1 };
        let w = i128::from(dy) + 1;
        let h = i128::from(dx) + 1;
        let den = 2 * w;
        let mut points = Vec::with_capacity((dy + 1) as usize);
        for j in 0..=dy {
            let k = 2 * i128::from(j) + 1;
            let num = k * h;
            let q = num / den;
            let r = num % den;
            let step = if r != 0 {
                q
            } else if k <= w {
                q - 1
            } else {
                q
            };
            points.push((
                (i64::from(ax) + sx * (step as i64)) as i32,
                (i64::from(ay) + j) as i32,
            ));
        }
        if rev {
            points.reverse();
        }
        points
    }
}

/// Normalize two corners into inclusive min/max bounds.
pub fn rect_bounds(x0: i32, y0: i32, x1: i32, y1: i32) -> (i32, i32, i32, i32) {
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

pub fn rect_fill_points(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    let (left, top, right, bottom) = rect_bounds(x0, y0, x1, y1);
    let mut points = Vec::with_capacity(((right - left + 1) * (bottom - top + 1)) as usize);
    for y in top..=bottom {
        for x in left..=right {
            points.push((x, y));
        }
    }
    points
}

pub fn rect_stroke_points(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    let (left, top, right, bottom) = rect_bounds(x0, y0, x1, y1);
    if left == right && top == bottom {
        return vec![(left, top)];
    }
    if left == right {
        return line_points(left, top, left, bottom);
    }
    if top == bottom {
        return line_points(left, top, right, top);
    }
    let mut points = Vec::with_capacity((2 * (right - left + 1) + 2 * (bottom - top - 1)) as usize);
    for x in left..=right {
        points.push((x, top));
        points.push((x, bottom));
    }
    for y in (top + 1)..bottom {
        points.push((left, y));
        points.push((right, y));
    }
    points
}

/// Inclusive cell rectangle that keeps a rasterizer inside the drawable area.
///
/// Bounds are inclusive on both ends; a rectangle with `x0 > x1` or
/// `y0 > y1` contains no cells. Shapes test rows and column spans against it
/// before emitting points, so clipped-away cells are never allocated. The
/// clipped result is exactly the unclipped cells that fall inside the
/// rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clip {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Clip {
    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    /// True when `(x, y)` lies inside the inclusive rectangle.
    ///
    /// The row/span rasterizers clip per row and column span; the polygon
    /// stroke clips point by point, so this cell-level check is its clip.
    pub const fn contains(self, x: i32, y: i32) -> bool {
        self.x0 <= x && x <= self.x1 && self.y0 <= y && y <= self.y1
    }

    /// Inclusive rows shared with `top..=bottom`.
    fn rows(self, top: i64, bottom: i64) -> Option<(i64, i64)> {
        let top = top.max(i64::from(self.y0));
        let bottom = bottom.min(i64::from(self.y1));
        (top <= bottom).then_some((top, bottom))
    }

    /// Inclusive columns shared with `left..=right`.
    fn cols(self, left: i64, right: i64) -> Option<(i64, i64)> {
        let left = left.max(i64::from(self.x0));
        let right = right.min(i64::from(self.x1));
        (left <= right).then_some((left, right))
    }
}

/// Per-row `(min_x, max_x)` spans of a top-left anchored ellipse over absolute
/// rows `first_row..=last_row`, using Alois Zingl's bounding-box integer
/// midpoint algorithm (`plotEllipseRect`).
///
/// Canonicalized so `major >= minor` (`a = max(w, h) - 1`, `b = min(w, h) - 1`)
/// and transposed when `width < height`, guaranteeing exact transpose symmetry
/// (`ellipse(w, h) == transpose(ellipse(h, w))`), 8-fold symmetry for circles,
/// full bounding-box coverage, and zero L-corners. Uses `i128` arithmetic so
/// large clipped shapes never overflow, and allocates only `O(visible_rows)`.
fn ellipse_row_spans(
    x: i64,
    y: i64,
    width: i64,
    height: i64,
    first_row: i64,
    last_row: i64,
) -> Vec<Option<(i64, i64)>> {
    if first_row > last_row {
        return Vec::new();
    }
    let transposed = width < height;
    let a = i128::from(width.max(height) - 1);
    let b = i128::from(width.min(height) - 1);
    let mut spans = vec![(i64::MAX, i64::MIN); (last_row - first_row + 1) as usize];

    if b == 0 {
        if !transposed {
            if (first_row..=last_row).contains(&y) {
                spans[(y - first_row) as usize] = (x, x + width - 1);
            }
        } else {
            for py in first_row.max(y)..=last_row.min(y + height - 1) {
                spans[(py - first_row) as usize] = (x, x);
            }
        }
        return spans
            .into_iter()
            .map(|(lo, hi)| (lo <= hi).then_some((lo, hi)))
            .collect();
    }

    let mut record = |lx: i128, ly: i128| {
        let (rx, ry) = if transposed { (ly, lx) } else { (lx, ly) };
        let px = x + rx as i64;
        let py = y + ry as i64;
        if (first_row..=last_row).contains(&py) {
            let slot = &mut spans[(py - first_row) as usize];
            slot.0 = slot.0.min(px);
            slot.1 = slot.1.max(px);
        }
    };

    let (mut x0, mut x1) = (0i128, a);
    let b1 = b & 1;
    let mut dx = 4 * (1 - a) * b * b;
    let mut dy = 4 * (b1 + 1) * a * a;
    let mut err = dx + dy + b1 * a * a;
    let mut y0 = (b + 1) / 2;
    let mut y1 = y0 - b1;
    let aa = 8 * a * a;
    let bb = 8 * b * b;
    while x0 <= x1 {
        record(x1, y0);
        record(x0, y0);
        record(x0, y1);
        record(x1, y1);
        let e2 = 2 * err;
        if e2 <= dy {
            y0 += 1;
            y1 -= 1;
            dy += aa;
            err += dy;
        }
        if e2 >= dx || 2 * err > dy {
            x0 += 1;
            x1 -= 1;
            dx += bb;
            err += dx;
        }
    }
    while y0 - y1 <= b {
        record(x0 - 1, y0);
        record(x1 + 1, y0);
        record(x0 - 1, y1);
        record(x1 + 1, y1);
        y0 += 1;
        y1 -= 1;
    }

    spans
        .into_iter()
        .map(|(lo, hi)| (lo <= hi).then_some((lo, hi)))
        .collect()
}

/// Windowed per-row spans of a top-left anchored ellipse, in absolute coordinates.
struct EllipseRaster {
    first_row: i64,
    last_row: i64,
    spans: Vec<Option<(i64, i64)>>,
}

impl EllipseRaster {
    fn new(x: i64, y: i64, width: i64, height: i64, first_row: i64, last_row: i64) -> Self {
        Self {
            first_row,
            last_row,
            spans: ellipse_row_spans(x, y, width, height, first_row, last_row),
        }
    }

    /// Inclusive absolute column span of the fill on row `py`.
    fn span(&self, py: i64) -> Option<(i64, i64)> {
        if !(self.first_row..=self.last_row).contains(&py) {
            return None;
        }
        self.spans[(py - self.first_row) as usize]
    }
}

/// Per-row spans of a top-left anchored apex-anchored pixel diamond, in absolute coordinates.
struct DiamondRaster {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

impl DiamondRaster {
    fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x: i64::from(x),
            y: i64::from(y),
            width: i64::from(width),
            height: i64::from(height),
        }
    }

    /// Inclusive absolute rows the diamond occupies.
    fn rows(&self) -> (i64, i64) {
        (self.y, self.y + self.height - 1)
    }

    /// Inclusive absolute column span of the fill on row `py`.
    ///
    /// Anchors apexes directly on the bounding-box edges with half-spans
    /// `ax = (width - 1) / 2` and `ay = (height - 1) / 2`. Odd sides get sharp
    /// 1-cell tips and even sides get clean 2-cell tips; every diamond touches
    /// all four bounding-box edges, satisfies exact 4-fold and transpose
    /// symmetry, and produces L-corner-free outlines.
    fn span(&self, py: i64) -> Option<(i64, i64)> {
        let row = py - self.y;
        if row < 0 || row >= self.height {
            return None;
        }
        let ax = (self.width - 1) / 2;
        let ay = (self.height - 1) / 2;
        if ax == 0 || ay == 0 {
            return Some((self.x, self.x + self.width - 1));
        }
        let dy = if row <= ay {
            ay - row
        } else {
            row - (self.height - 1 - ay)
        }
        .max(0);
        let max_dx = (i128::from(ax) * i128::from(ay - dy) / i128::from(ay)) as i64;
        Some((
            self.x + ax - max_dx,
            self.x + (self.width - 1 - ax) + max_dx,
        ))
    }
}

/// Filled cells of a row-convex shape, row by row.
///
/// Only rows and column spans that `clip` keeps are emitted, so a clipped
/// rasterization allocates cells on the visible rows alone.
fn fill_spans(
    fill_rows: (i64, i64),
    clip: Option<Clip>,
    span: impl Fn(i64) -> Option<(i64, i64)>,
) -> Vec<(i32, i32)> {
    let (first, last) = match clip {
        Some(clip) => match clip.rows(fill_rows.0, fill_rows.1) {
            Some(rows) => rows,
            None => return Vec::new(),
        },
        None => fill_rows,
    };
    let mut points = Vec::new();
    for py in first..=last {
        let Some((lo, hi)) = span(py) else { continue };
        let (left, right) = match clip {
            Some(clip) => match clip.cols(lo, hi) {
                Some(cols) => cols,
                None => continue,
            },
            None => (lo, hi),
        };
        let py = i32::try_from(py).expect("row fits i32");
        for x in left..=right {
            points.push((i32::try_from(x).expect("column fits i32"), py));
        }
    }
    points
}

/// 1-cell outline of a row-convex fill, in `O(rows)`.
///
/// `span(py)` is the inclusive column span of the mathematical fill on
/// absolute row `py`, or `None` when that row is empty. A filled cell is on
/// the outline when it is the row's left or right end, or when its upper or
/// lower neighbor is missing from the adjacent row's span. Because each row
/// is one contiguous span, the misses are at most a prefix and a suffix per
/// neighbor, so a row emits at most six segments — the whole outline costs
/// `O(rows)` with no materialized fill and no hash set.
///
/// Neighbor spans always come from the mathematical fill, never from the
/// clipped one: a cell at the edge of the clip is still interior when its
/// neighbor is inside the shape but outside the clip. Only emitted points are
/// clipped, and each point is emitted once.
fn outline_spans(
    fill_rows: (i64, i64),
    clip: Option<Clip>,
    span: impl Fn(i64) -> Option<(i64, i64)>,
) -> Vec<(i32, i32)> {
    let (first, last) = match clip {
        Some(clip) => match clip.rows(fill_rows.0, fill_rows.1) {
            Some(rows) => rows,
            None => return Vec::new(),
        },
        None => fill_rows,
    };
    let mut points = Vec::new();
    let mut segments: Vec<(i64, i64)> = Vec::with_capacity(6);
    for py in first..=last {
        let Some(row_span) = span(py) else { continue };
        let (lo, hi) = row_span;
        segments.clear();
        segments.push((lo, lo));
        segments.push((hi, hi));
        push_missing_span(&mut segments, row_span, span(py - 1));
        push_missing_span(&mut segments, row_span, span(py + 1));
        segments.sort_unstable();
        // Overlapping and adjacent segments merge, so no cell repeats.
        let mut merged = 0;
        for read in 0..segments.len() {
            if merged > 0 && segments[read].0 <= segments[merged - 1].1.saturating_add(1) {
                let end = segments[merged - 1].1.max(segments[read].1);
                segments[merged - 1].1 = end;
            } else {
                segments[merged] = segments[read];
                merged += 1;
            }
        }
        segments.truncate(merged);
        let (left, right) = match clip {
            Some(clip) => match clip.cols(lo, hi) {
                Some(cols) => cols,
                None => continue,
            },
            None => (lo, hi),
        };
        let py = i32::try_from(py).expect("row fits i32");
        for &(start, end) in &segments {
            for x in start.max(left)..=end.min(right) {
                points.push((i32::try_from(x).expect("column fits i32"), py));
            }
        }
    }
    points
}

/// Add the parts of `span` that `neighbor` does not cover.
fn push_missing_span(
    segments: &mut Vec<(i64, i64)>,
    span: (i64, i64),
    neighbor: Option<(i64, i64)>,
) {
    let (lo, hi) = span;
    match neighbor {
        None => segments.push(span),
        Some((nlo, nhi)) => {
            let before = nlo.saturating_sub(1);
            if lo <= before {
                segments.push((lo, hi.min(before)));
            }
            let after = nhi.saturating_add(1);
            if after <= hi {
                segments.push((lo.max(after), hi));
            }
        }
    }
}

/// Filled pixel circle anchored at the top-left `(x, y)` of its bounding box.
/// `diameter` is the side length in cells and must be >= 1.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn circle_fill_points(x: i32, y: i32, diameter: i32) -> Vec<(i32, i32)> {
    ellipse_fill_points(x, y, diameter, diameter)
}

/// `circle_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn circle_fill_points_clipped(x: i32, y: i32, diameter: i32, clip: Clip) -> Vec<(i32, i32)> {
    ellipse_fill_points_clipped(x, y, diameter, diameter, clip)
}

/// 1-cell outline of `circle_fill_points`. Same row spans, so the stroke
/// stays inside the fill. The canvas always clips, so this unclipped form
/// stays for tests.
#[cfg(test)]
pub fn circle_stroke_points(x: i32, y: i32, diameter: i32) -> Vec<(i32, i32)> {
    ellipse_stroke_points(x, y, diameter, diameter)
}

/// `circle_stroke_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn circle_stroke_points_clipped(x: i32, y: i32, diameter: i32, clip: Clip) -> Vec<(i32, i32)> {
    ellipse_stroke_points_clipped(x, y, diameter, diameter, clip)
}

/// 1-cell outline of `ellipse_fill_points`.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn ellipse_stroke_points(x: i32, y: i32, width: i32, height: i32) -> Vec<(i32, i32)> {
    ellipse_stroke_points_inner(x, y, width, height, None)
}

/// `ellipse_stroke_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn ellipse_stroke_points_clipped(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    ellipse_stroke_points_inner(x, y, width, height, Some(clip))
}

fn ellipse_stroke_points_inner(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Option<Clip>,
) -> Vec<(i32, i32)> {
    if width < 1 || height < 1 {
        return Vec::new();
    }
    let (x, y, w, h) = (
        i64::from(x),
        i64::from(y),
        i64::from(width),
        i64::from(height),
    );
    let fill_rows = (y, y + h - 1);
    let Some((first, last)) = (match clip {
        Some(clip) => clip.rows(fill_rows.0, fill_rows.1),
        None => Some(fill_rows),
    }) else {
        return Vec::new();
    };
    let span_first = (first - 1).max(fill_rows.0);
    let span_last = (last + 1).min(fill_rows.1);
    let raster = EllipseRaster::new(x, y, w, h, span_first, span_last);
    outline_spans(fill_rows, clip, |py| raster.span(py))
}

/// Signed `2 × area` cross product `(b - a) × (p - a)` in `i128` (overflow-free
/// across the entire `i32` range).
fn edge(ax: i32, ay: i32, bx: i32, by: i32, px: i32, py: i32) -> i128 {
    (i128::from(bx) - i128::from(ax)) * (i128::from(py) - i128::from(ay))
        - (i128::from(by) - i128::from(ay)) * (i128::from(px) - i128::from(ax))
}

/// `ceil(value / divisor)` for a positive `i128` divisor.
fn ceil_div_i128(value: i128, divisor: i128) -> i128 {
    debug_assert!(divisor > 0);
    value.div_euclid(divisor) + i128::from(value.rem_euclid(divisor) != 0)
}

/// `floor(value / divisor)` for a positive `i128` divisor.
fn floor_div_i128(value: i128, divisor: i128) -> i128 {
    debug_assert!(divisor > 0);
    value.div_euclid(divisor)
}

/// Overflow-safe ordering of two exact rationals `a.0 / a.1` and `b.0 / b.1`
/// with strictly positive denominators (`div_euclid` / `rem_euclid` quotient first).
fn cmp_rational(a: (i128, i128), b: (i128, i128)) -> std::cmp::Ordering {
    debug_assert!(a.1 > 0 && b.1 > 0);
    let qa = a.0.div_euclid(a.1);
    let qb = b.0.div_euclid(b.1);
    qa.cmp(&qb).then_with(|| {
        let ra = a.0.rem_euclid(a.1);
        let rb = b.0.rem_euclid(b.1);
        (ra * b.1).cmp(&(rb * a.1))
    })
}

type Edge64 = ((i64, i64), (i64, i64));

/// Raw exact cell-center horizontal span of a non-collinear triangle on row `y`,
/// before diagonal-gap bridging.
fn triangle_raw_span(edges: &[Edge64; 3], y: i64) -> (i64, i64) {
    let y128 = i128::from(y);
    let mut min_r: Option<(i128, i128)> = None;
    let mut max_r: Option<(i128, i128)> = None;
    let mut record = |r: (i128, i128)| {
        min_r = Some(match min_r {
            Some(cur) if cmp_rational(cur, r).is_le() => cur,
            _ => r,
        });
        max_r = Some(match max_r {
            Some(cur) if cmp_rational(cur, r).is_ge() => cur,
            _ => r,
        });
    };
    for &((ax, ay), (bx, by)) in edges {
        if ay == by {
            if ay == y {
                record((i128::from(ax), 1));
                record((i128::from(bx), 1));
            }
        } else if ay.min(by) <= y && y <= ay.max(by) {
            let (ax, ay, bx, by) = (
                i128::from(ax),
                i128::from(ay),
                i128::from(bx),
                i128::from(by),
            );
            let mut num = ax * (by - ay) + (bx - ax) * (y128 - ay);
            let mut den = by - ay;
            if den < 0 {
                num = -num;
                den = -den;
            }
            record((num, den));
        }
    }
    let (lo_num, lo_den) = min_r.expect("row inside triangle hits at least one edge");
    let (hi_num, hi_den) = max_r.expect("row inside triangle hits at least one edge");
    let lo = ceil_div_i128(lo_num, lo_den);
    let hi = floor_div_i128(hi_num, hi_den);
    if lo <= hi {
        return (lo as i64, hi as i64);
    }
    // Ultra-thin row between adjacent integer x centers: round midpoint, with
    // exact half-integers emitting `(q, q + 1)` to preserve horizontal mirror
    // symmetry.
    let m_num = lo_num * hi_den + hi_num * lo_den;
    let m_den = 2 * lo_den * hi_den;
    let q = m_num.div_euclid(m_den);
    let r = m_num.rem_euclid(m_den);
    match (2 * r).cmp(&m_den) {
        std::cmp::Ordering::Less => (q as i64, q as i64),
        std::cmp::Ordering::Greater => ((q + 1) as i64, (q + 1) as i64),
        std::cmp::Ordering::Equal => (q as i64, (q + 1) as i64),
    }
}

/// Compute bridged per-row spans of a non-collinear triangle over rows
/// `buf_first..=buf_last` (subset of `top..=bottom`).
///
/// By triangle convexity, diagonal-gap bridging on consecutive pairs `(g, g+1)`
/// and `(g+1, g+2)` never conflicts on the shared row, so padding `clip.rows`
/// by 1 row (fill) or 2 rows (stroke) reproduces the unclipped spans verbatim
/// in `O(visible_rows)`.
fn triangle_bridged_spans(
    verts: [(i32, i32); 3],
    top: i64,
    bottom: i64,
    buf_first: i64,
    buf_last: i64,
) -> Vec<(i64, i64)> {
    let p0 = (i64::from(verts[0].0), i64::from(verts[0].1));
    let p1 = (i64::from(verts[1].0), i64::from(verts[1].1));
    let p2 = (i64::from(verts[2].0), i64::from(verts[2].1));
    let edges = [(p0, p1), (p1, p2), (p2, p0)];
    let mut spans: Vec<(i64, i64)> = (buf_first..=buf_last)
        .map(|y| triangle_raw_span(&edges, y))
        .collect();
    let total_rows = bottom - top + 1;
    for idx in 0..spans.len().saturating_sub(1) {
        let g = (buf_first - top) + idx as i64;
        let (l0, h0) = spans[idx];
        let (l1, h1) = spans[idx + 1];
        let first_half = 2 * i128::from(g) < i128::from(total_rows - 1);
        if h0 + 1 < l1 {
            let gap = l1 - h0 - 1;
            let (add0, add1) = if first_half {
                ((gap + 1) / 2, gap / 2)
            } else {
                (gap / 2, (gap + 1) / 2)
            };
            spans[idx].1 += add0;
            spans[idx + 1].0 -= add1;
        } else if h1 + 1 < l0 {
            let gap = l0 - h1 - 1;
            let (add0, add1) = if first_half {
                ((gap + 1) / 2, gap / 2)
            } else {
                (gap / 2, (gap + 1) / 2)
            };
            spans[idx].0 -= add0;
            spans[idx + 1].1 += add1;
        }
    }
    spans
}

fn collinear_triangle_edges(verts: [(i32, i32); 3], clip: Option<Clip>) -> Vec<(i32, i32)> {
    let [(x0, y0), (x1, y1), (x2, y2)] = verts;
    let iter = line_points(x0, y0, x1, y1)
        .into_iter()
        .chain(line_points(x1, y1, x2, y2))
        .chain(line_points(x2, y2, x0, y0));
    match clip {
        Some(clip) => iter.filter(|&(x, y)| clip.contains(x, y)).collect(),
        None => iter.collect(),
    }
}

/// 1-cell outline of `triangle_fill_points` (or the three symmetric edges when
/// collinear). The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn triangle_stroke_points(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
) -> Vec<(i32, i32)> {
    triangle_stroke_points_inner([(x0, y0), (x1, y1), (x2, y2)], None)
}

/// `triangle_stroke_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn triangle_stroke_points_clipped(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    triangle_stroke_points_inner([(x0, y0), (x1, y1), (x2, y2)], Some(clip))
}

fn triangle_stroke_points_inner(verts: [(i32, i32); 3], clip: Option<Clip>) -> Vec<(i32, i32)> {
    let [(x0, y0), (x1, y1), (x2, y2)] = verts;
    if edge(x0, y0, x1, y1, x2, y2) == 0 {
        return collinear_triangle_edges(verts, clip);
    }
    let top = i64::from(y0.min(y1).min(y2));
    let bottom = i64::from(y0.max(y1).max(y2));
    let Some((first, last)) = (match clip {
        Some(clip) => clip.rows(top, bottom),
        None => Some((top, bottom)),
    }) else {
        return Vec::new();
    };
    let buf_first = (first - 2).max(top);
    let buf_last = (last + 2).min(bottom);
    let spans = triangle_bridged_spans(verts, top, bottom, buf_first, buf_last);
    outline_spans((top, bottom), clip, |py| {
        (buf_first..=buf_last)
            .contains(&py)
            .then(|| spans[(py - buf_first) as usize])
    })
}

/// Filled triangle using exact integer cell-center rational edge intersections
/// with minimal symmetric diagonal-gap bridging (or the three symmetric edges
/// when collinear). Strictly vertex-permutation invariant and mirror-symmetric
/// on isosceles triangles.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn triangle_fill_points(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
) -> Vec<(i32, i32)> {
    triangle_fill_points_inner([(x0, y0), (x1, y1), (x2, y2)], None)
}

/// `triangle_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn triangle_fill_points_clipped(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    triangle_fill_points_inner([(x0, y0), (x1, y1), (x2, y2)], Some(clip))
}

fn triangle_fill_points_inner(verts: [(i32, i32); 3], clip: Option<Clip>) -> Vec<(i32, i32)> {
    let [(x0, y0), (x1, y1), (x2, y2)] = verts;
    if edge(x0, y0, x1, y1, x2, y2) == 0 {
        return collinear_triangle_edges(verts, clip);
    }
    let top = i64::from(y0.min(y1).min(y2));
    let bottom = i64::from(y0.max(y1).max(y2));
    let Some((first, last)) = (match clip {
        Some(clip) => clip.rows(top, bottom),
        None => Some((top, bottom)),
    }) else {
        return Vec::new();
    };
    let buf_first = (first - 1).max(top);
    let buf_last = (last + 1).min(bottom);
    let spans = triangle_bridged_spans(verts, top, bottom, buf_first, buf_last);
    fill_spans((top, bottom), clip, |py| {
        (buf_first..=buf_last)
            .contains(&py)
            .then(|| spans[(py - buf_first) as usize])
    })
}

/// Filled cells of an arbitrary polygon under the exact integer cell-center
/// even-odd rule, inclusive of boundary cells.
///
/// Vertices `(x, y)` sit directly at pixel cell centers (matching `rect`,
/// `triangle`, `line`, `curve`, and `polygon` stroke). A cell `(gx, gy)` is
/// emitted when it lies on any polygon edge (including horizontal edges and
/// exact integer crossings) or has an odd half-open scanline crossing count on
/// row `gy`. All intersections use exact `i128` rationals with overflow-safe
/// comparison, so the fill is invariant under the full `D_4` symmetry group
/// (flips and 90° rotations), cyclic vertex shifts, reversal, and duplicate
/// vertices.
///
/// Degenerate polygons (fewer than 3 vertices, or all vertices collinear)
/// return empty. Self-intersecting polygons such as bowties (whose signed area
/// is zero) are NOT treated as collinear and fill normally under even-odd parity.
///
/// The canvas always clips; the unclipped form is also used to tell a
/// degenerate collinear ring apart from a fill the canvas clipped away.
pub fn polygon_fill_points(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    polygon_fill_points_inner(points, None)
}

/// `polygon_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn polygon_fill_points_clipped(points: &[(i32, i32)], clip: Clip) -> Vec<(i32, i32)> {
    polygon_fill_points_inner(points, Some(clip))
}

fn polygon_fill_points_inner(points: &[(i32, i32)], clip: Option<Clip>) -> Vec<(i32, i32)> {
    if points.len() < 3 {
        return Vec::new();
    }
    let p0 = points[0];
    let Some(&p1) = points[1..].iter().find(|&&p| p != p0) else {
        return Vec::new();
    };
    if points
        .iter()
        .all(|&p| edge(p0.0, p0.1, p1.0, p1.1, p.0, p.1) == 0)
    {
        return Vec::new();
    }

    let mut top = i64::from(points[0].1);
    let mut bottom = top;
    for &(_, y) in &points[1..] {
        let y = i64::from(y);
        top = top.min(y);
        bottom = bottom.max(y);
    }
    let (first, last) = match clip {
        Some(clip) => match clip.rows(top, bottom) {
            Some(rows) => rows,
            None => return Vec::new(),
        },
        None => (top, bottom),
    };

    let mut crossings: Vec<(i128, i128)> = Vec::with_capacity(points.len());
    let mut spans: Vec<(i64, i64)> = Vec::new();
    let mut out = Vec::new();
    for gy in first..=last {
        let gy128 = i128::from(gy);
        crossings.clear();
        spans.clear();
        for index in 0..points.len() {
            let (x0, y0) = (i64::from(points[index].0), i64::from(points[index].1));
            let next = points[(index + 1) % points.len()];
            let (x1, y1) = (i64::from(next.0), i64::from(next.1));
            if y0 == y1 {
                if y0 == gy {
                    spans.push((x0.min(x1), x0.max(x1)));
                }
                continue;
            }
            let y_min = y0.min(y1);
            let y_max = y0.max(y1);
            if y_min <= gy && gy <= y_max {
                let (ax, ay, bx, by) = (
                    i128::from(x0),
                    i128::from(y0),
                    i128::from(x1),
                    i128::from(y1),
                );
                let mut num = ax * (by - ay) + (bx - ax) * (gy128 - ay);
                let mut den = by - ay;
                if den < 0 {
                    num = -num;
                    den = -den;
                }
                if num.rem_euclid(den) == 0 {
                    let ix = num.div_euclid(den) as i64;
                    spans.push((ix, ix));
                }
                if gy < y_max {
                    crossings.push((num, den));
                }
            }
        }
        crossings.sort_unstable_by(|&a, &b| cmp_rational(a, b));
        for pair in crossings.as_chunks::<2>().0 {
            let (lo_num, lo_den) = pair[0];
            let (hi_num, hi_den) = pair[1];
            let lo = ceil_div_i128(lo_num, lo_den) as i64;
            let hi = floor_div_i128(hi_num, hi_den) as i64;
            if lo <= hi {
                spans.push((lo, hi));
            }
        }
        spans.sort_unstable();
        let mut merged = 0usize;
        for read in 0..spans.len() {
            if merged > 0 && spans[read].0 <= spans[merged - 1].1.saturating_add(1) {
                spans[merged - 1].1 = spans[merged - 1].1.max(spans[read].1);
            } else {
                spans[merged] = spans[read];
                merged += 1;
            }
        }
        spans.truncate(merged);
        let gy_i32 = i32::try_from(gy).expect("row fits i32");
        for &(lo, hi) in &spans {
            let (lo, hi) = match clip {
                Some(clip) => match clip.cols(lo, hi) {
                    Some(cols) => cols,
                    None => continue,
                },
                None => (lo, hi),
            };
            for x in lo..=hi {
                out.push((i32::try_from(x).expect("column fits i32"), gy_i32));
            }
        }
    }
    out
}

/// Closed vertex-to-vertex stroke of an arbitrary polygon.
///
/// Every `(points[i], points[(i + 1) % n])` pair — the closing edge included —
/// is drawn with the uniform-run symmetric [`line_points`], so the ring has no
/// gap at the first/last vertex and a degenerate collinear polygon still draws
/// its full (retraced) polyline. Segment direction never matters.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn polygon_stroke_points(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    polygon_stroke_points_inner(points, None)
}

/// `polygon_stroke_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn polygon_stroke_points_clipped(points: &[(i32, i32)], clip: Clip) -> Vec<(i32, i32)> {
    polygon_stroke_points_inner(points, Some(clip))
}

fn polygon_stroke_points_inner(points: &[(i32, i32)], clip: Option<Clip>) -> Vec<(i32, i32)> {
    if points.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for index in 0..points.len() {
        let (x0, y0) = points[index];
        let (x1, y1) = points[(index + 1) % points.len()];
        for (x, y) in line_points(x0, y0, x1, y1) {
            if let Some(clip) = clip
                && !clip.contains(x, y)
            {
                continue;
            }
            out.push((x, y));
        }
    }
    out
}

/// Filled pixel ellipse anchored at the top-left `(x, y)` of its `width × height`
/// bounding box, rasterized with Alois Zingl's bounding-box integer midpoint
/// algorithm (`plotEllipseRect`).
///
/// Canonicalized with `major >= minor` and transposed when `width < height`, so
/// a circle has exact 8-fold symmetry, swapping `width` with `height` transposes
/// the cells identically, every ellipse covers all four edges of its bounding
/// box, and its 4-neighbor outline has zero L-corners.
///
/// `width` and `height` must be >= 1. Callers clamp values above 512.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn ellipse_fill_points(x: i32, y: i32, width: i32, height: i32) -> Vec<(i32, i32)> {
    ellipse_fill_points_inner(x, y, width, height, None)
}

/// `ellipse_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn ellipse_fill_points_clipped(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    ellipse_fill_points_inner(x, y, width, height, Some(clip))
}

fn ellipse_fill_points_inner(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Option<Clip>,
) -> Vec<(i32, i32)> {
    if width < 1 || height < 1 {
        return Vec::new();
    }
    let (x, y, w, h) = (
        i64::from(x),
        i64::from(y),
        i64::from(width),
        i64::from(height),
    );
    let fill_rows = (y, y + h - 1);
    let Some((first, last)) = (match clip {
        Some(clip) => clip.rows(fill_rows.0, fill_rows.1),
        None => Some(fill_rows),
    }) else {
        return Vec::new();
    };
    let raster = EllipseRaster::new(x, y, w, h, first, last);
    fill_spans(fill_rows, clip, |py| raster.span(py))
}

/// Filled apex-anchored pixel diamond inside the top-left anchored bounding box
/// `[x, x + width) × [y, y + height)`.
///
/// Odd dimensions produce sharp 1-cell apexes and even dimensions produce clean
/// 2-cell apexes; every diamond touches all four edges of its bounding box and
/// is strictly symmetric left/right, up/down, and under transpose. `width` and
/// `height` must be >= 1. Callers clamp values above 512.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn diamond_fill_points(x: i32, y: i32, width: i32, height: i32) -> Vec<(i32, i32)> {
    diamond_fill_points_inner(x, y, width, height, None)
}

/// `diamond_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn diamond_fill_points_clipped(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    diamond_fill_points_inner(x, y, width, height, Some(clip))
}

fn diamond_fill_points_inner(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Option<Clip>,
) -> Vec<(i32, i32)> {
    if width < 1 || height < 1 {
        return Vec::new();
    }
    let raster = DiamondRaster::new(x, y, width, height);
    fill_spans(raster.rows(), clip, |py| raster.span(py))
}

/// 1-cell outline of `diamond_fill_points`. Same rule as circle and
/// ellipse strokes: a filled cell with a 4-neighbor outside the fill.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn diamond_stroke_points(x: i32, y: i32, width: i32, height: i32) -> Vec<(i32, i32)> {
    diamond_stroke_points_inner(x, y, width, height, None)
}

/// `diamond_stroke_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn diamond_stroke_points_clipped(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    diamond_stroke_points_inner(x, y, width, height, Some(clip))
}

fn diamond_stroke_points_inner(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    clip: Option<Clip>,
) -> Vec<(i32, i32)> {
    if width < 1 || height < 1 {
        return Vec::new();
    }
    let raster = DiamondRaster::new(x, y, width, height);
    outline_spans(raster.rows(), clip, |py| raster.span(py))
}

/// Per-row spans of a rounded rectangle over the inclusive corner box
/// `[left, right] × [top, bottom]`, in absolute coordinates.
///
/// The effective corner radius is `radius.min(min(w, h) / 2)` — a bigger
/// `radius` clamps instead of failing, and `radius == 0` degenerates to the
/// plain rectangle. When `radius > 0`, corners follow the Zingl pixel circle
/// of diameter `min(2 * radius + 1, min(w, h))`, so `radius == 1` trims 1 cell
/// off every corner of boxes `>= 3×3`, and `radius >= min(w, h) / 2` matches
/// `circle(side)` on squares and forms a clean pixel capsule on rectangles.
/// Only the visible corner rows inside `span_first..=span_last` are computed.
struct RoundedRectRaster {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
    radius: i64,
    corner_first: i64,
    corner_spans: Vec<Option<(i64, i64)>>,
}

impl RoundedRectRaster {
    fn new(
        left: i64,
        top: i64,
        right: i64,
        bottom: i64,
        radius: u32,
        span_first: i64,
        span_last: i64,
    ) -> Self {
        let width = right - left + 1;
        let height = bottom - top + 1;
        let min_side = width.min(height);
        let radius = i64::from(radius).min(min_side / 2);
        let (corner_first, corner_spans) = if radius == 0 || span_first > span_last {
            (0, Vec::new())
        } else {
            let mut c_first = i64::MAX;
            let mut c_last = i64::MIN;
            let t0 = span_first.max(top);
            let t1 = span_last.min(top + radius - 1);
            if t0 <= t1 {
                c_first = c_first.min(t0 - top);
                c_last = c_last.max(t1 - top);
            }
            let b0 = span_first.max(bottom - radius + 1);
            let b1 = span_last.min(bottom);
            if b0 <= b1 {
                c_first = c_first.min(bottom - b1);
                c_last = c_last.max(bottom - b0);
            }
            if c_first <= c_last {
                let corner_d = (2 * radius + 1).min(min_side);
                (
                    c_first,
                    ellipse_row_spans(0, 0, corner_d, corner_d, c_first, c_last),
                )
            } else {
                (0, Vec::new())
            }
        };
        Self {
            left,
            top,
            right,
            bottom,
            radius,
            corner_first,
            corner_spans,
        }
    }

    /// Inclusive absolute column span of the fill on row `py`.
    fn span(&self, py: i64) -> Option<(i64, i64)> {
        if py < self.top || py > self.bottom {
            return None;
        }
        if self.radius == 0 {
            return Some((self.left, self.right));
        }
        let mid_first = self.top + self.radius;
        let mid_last = self.bottom - self.radius;
        if (mid_first..=mid_last).contains(&py) {
            return Some((self.left, self.right));
        }
        let idx = if py < mid_first {
            py - self.top
        } else {
            self.bottom - py
        };
        debug_assert!(
            idx >= self.corner_first && idx - self.corner_first < self.corner_spans.len() as i64,
            "corner row {idx} outside cached window"
        );
        let inset = self
            .corner_spans
            .get((idx - self.corner_first) as usize)
            .copied()
            .flatten()
            .map(|(lo, _)| lo.max(0))
            .unwrap_or(self.radius);
        (self.left + inset <= self.right - inset).then_some((self.left + inset, self.right - inset))
    }
}

/// Filled cells of a rounded rectangle over the inclusive corner box
/// `(x0, y0)-(x1, y1)` (reversed corners normalize like [`rect_fill_points`])
/// with corner `radius` in cells.
///
/// `radius` clamps to `min(w, h) / 2` — an oversized value never fails — and
/// `radius == 0` is the plain rectangle, cell for cell. A positive radius cuts
/// each corner with the Zingl pixel circle of diameter
/// `min(2 * radius + 1, min(w, h))`, so `radius == 1` cuts sharp corners on
/// boxes `>= 3×3`, full-radius squares match [`circle_fill_points`], and the
/// fill is strictly symmetric left-right and up-down.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn rounded_rect_fill_points(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: u32,
) -> Vec<(i32, i32)> {
    rounded_rect_fill_points_inner(x0, y0, x1, y1, radius, None)
}

/// `rounded_rect_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn rounded_rect_fill_points_clipped(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: u32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    rounded_rect_fill_points_inner(x0, y0, x1, y1, radius, Some(clip))
}

fn rounded_rect_fill_points_inner(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: u32,
    clip: Option<Clip>,
) -> Vec<(i32, i32)> {
    let (left, top, right, bottom) = rect_bounds(x0, y0, x1, y1);
    let (left, top, right, bottom) = (
        i64::from(left),
        i64::from(top),
        i64::from(right),
        i64::from(bottom),
    );
    let Some((first, last)) = (match clip {
        Some(clip) => clip.rows(top, bottom),
        None => Some((top, bottom)),
    }) else {
        return Vec::new();
    };
    let raster = RoundedRectRaster::new(left, top, right, bottom, radius, first, last);
    fill_spans((top, bottom), clip, |py| raster.span(py))
}

/// 1-cell outline of `rounded_rect_fill_points`, the same row-convex
/// [`outline_spans`] rule as the circle / ellipse / diamond strokes: a filled
/// cell with a 4-neighbor outside the fill. `radius == 0` is therefore the
/// plain `rect` stroke, cell for cell.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn rounded_rect_stroke_points(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: u32,
) -> Vec<(i32, i32)> {
    rounded_rect_stroke_points_inner(x0, y0, x1, y1, radius, None)
}

/// `rounded_rect_stroke_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn rounded_rect_stroke_points_clipped(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: u32,
    clip: Clip,
) -> Vec<(i32, i32)> {
    rounded_rect_stroke_points_inner(x0, y0, x1, y1, radius, Some(clip))
}

fn rounded_rect_stroke_points_inner(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: u32,
    clip: Option<Clip>,
) -> Vec<(i32, i32)> {
    let (left, top, right, bottom) = rect_bounds(x0, y0, x1, y1);
    let (left, top, right, bottom) = (
        i64::from(left),
        i64::from(top),
        i64::from(right),
        i64::from(bottom),
    );
    let Some((first, last)) = (match clip {
        Some(clip) => clip.rows(top, bottom),
        None => Some((top, bottom)),
    }) else {
        return Vec::new();
    };
    let span_first = (first - 1).max(top);
    let span_last = (last + 1).min(bottom);
    let raster = RoundedRectRaster::new(left, top, right, bottom, radius, span_first, span_last);
    outline_spans((top, bottom), clip, |py| raster.span(py))
}

/// Manhattan distance between two integer points, in a width that cannot
/// overflow when the endpoints sit at opposite `i32` extremes.
fn manhattan(a: (i32, i32), b: (i32, i32)) -> i64 {
    (i64::from(b.0) - i64::from(a.0)).abs() + (i64::from(b.1) - i64::from(a.1)).abs()
}

/// Manhattan distance between two `i64` points (used for reflected Catmull-Rom
/// phantom endpoints without overflowing `i32`).
fn manhattan_i64(a: (i64, i64), b: (i64, i64)) -> i64 {
    (b.0 - a.0).abs().saturating_add((b.1 - a.1).abs())
}

/// Canonicalize a point sequence so forward and reversed inputs always sample
/// in the exact same direction. Returns `(canonical, was_reversed)`.
fn canonical_points(points: &[(i32, i32)]) -> (Vec<(i32, i32)>, bool) {
    if points.iter().rev().lt(points.iter()) {
        (points.iter().rev().copied().collect(), true)
    } else {
        (points.to_vec(), false)
    }
}

/// Bounding-box midpoint of control points, used for translation-invariant and
/// mirror-symmetric half-integer tie-breaking during curve rounding.
fn control_midpoint(points: &[(i32, i32)]) -> (f64, f64) {
    let mut min_x = i64::from(points[0].0);
    let mut max_x = min_x;
    let mut min_y = i64::from(points[0].1);
    let mut max_y = min_y;
    for &(x, y) in &points[1..] {
        let (x, y) = (i64::from(x), i64::from(y));
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    ((min_x + max_x) as f64 / 2.0, (min_y + max_y) as f64 / 2.0)
}

/// Round `v` to the nearest integer, breaking exact half-integer ties toward
/// `mid` (and toward `floor` when `v >= mid`).
fn round_toward_mid(v: f64, mid: f64) -> i32 {
    let fl = v.floor();
    let frac = v - fl;
    if (frac - 0.5).abs() <= 1e-12 {
        if v < mid {
            (fl + 1.0) as i32
        } else {
            fl as i32
        }
    } else if frac < 0.5 {
        fl as i32
    } else {
        (fl + 1.0) as i32
    }
}

/// Remove unpinned L-corners (`a -> b -> c` where `a, b` and `b, c` are
/// 4-adjacent and `a, c` are diagonal neighbors) while preferring to drop cells
/// farthest from the continuous curve (`d2`) and keeping symmetric runs
/// mirror-balanced.
fn pixel_perfect_prune(pts: &mut Vec<(i32, i32)>, d2s: &mut Vec<f64>, pinned: &mut Vec<bool>) {
    let mut candidates = Vec::new();
    let mut remove = Vec::new();
    loop {
        candidates.clear();
        let len = pts.len();
        for i in 1..len.saturating_sub(1) {
            if pinned[i] {
                continue;
            }
            let (a, b, c) = (pts[i - 1], pts[i], pts[i + 1]);
            if manhattan(a, b) == 1
                && manhattan(b, c) == 1
                && (i64::from(a.0) - i64::from(c.0)).abs() == 1
                && (i64::from(a.1) - i64::from(c.1)).abs() == 1
            {
                candidates.push(i);
            }
        }
        if candidates.is_empty() {
            break;
        }
        remove.clear();
        remove.resize(len, false);
        let mut start = 0;
        while start < candidates.len() {
            let mut end = start + 1;
            while end < candidates.len() && candidates[end] == candidates[end - 1] + 1 {
                end += 1;
            }
            let run = &candidates[start..end];
            if run.len() == 1 {
                remove[run[0]] = true;
            } else {
                let best = run
                    .iter()
                    .map(|&idx| d2s[idx])
                    .fold(f64::NEG_INFINITY, f64::max);
                let mut top: Vec<usize> = run
                    .iter()
                    .copied()
                    .filter(|&idx| d2s[idx] >= best - 1e-12)
                    .collect();
                if run[0] + run[run.len() - 1] > len - 1 {
                    top.reverse();
                }
                let mut last: Option<usize> = None;
                for idx in top {
                    if last.is_none_or(|prev| idx.abs_diff(prev) > 1) {
                        remove[idx] = true;
                        last = Some(idx);
                    }
                }
            }
            start = end;
        }
        let mut write = 0;
        for read in 0..len {
            if !remove[read] {
                pts[write] = pts[read];
                d2s[write] = d2s[read];
                pinned[write] = pinned[read];
                write += 1;
            }
        }
        pts.truncate(write);
        d2s.truncate(write);
        pinned.truncate(write);
    }
}

/// Round sampled curve positions toward `mid`, collapse consecutive duplicate
/// cells keeping minimum distance `d2` and merged `pinned` flags, bridge any
/// gap (`chebyshev > 1`) with symmetric [`line_points`], and prune unpinned
/// pixel-art L-corners.
fn chain_samples_pixel_perfect(samples: &[(f64, f64, bool)], mid: (f64, f64)) -> Vec<(i32, i32)> {
    let mut pts: Vec<(i32, i32)> = Vec::new();
    let mut d2s: Vec<f64> = Vec::new();
    let mut pinned: Vec<bool> = Vec::new();
    for &(fx, fy, pin) in samples {
        let cell = (round_toward_mid(fx, mid.0), round_toward_mid(fy, mid.1));
        let d2 = (fx - cell.0 as f64).powi(2) + (fy - cell.1 as f64).powi(2);
        if let Some(&prev) = pts.last() {
            if cell == prev {
                let last = d2s.len() - 1;
                d2s[last] = d2s[last].min(d2);
                pinned[last] |= pin;
                continue;
            }
            let cheb = (i64::from(cell.0) - i64::from(prev.0))
                .abs()
                .max((i64::from(cell.1) - i64::from(prev.1)).abs());
            if cheb > 1 {
                let bridge = line_points(prev.0, prev.1, cell.0, cell.1);
                let bridge_len = bridge.len();
                for (idx, bp) in bridge.into_iter().enumerate().skip(1) {
                    pts.push(bp);
                    if idx + 1 == bridge_len {
                        d2s.push(d2);
                        pinned.push(pin);
                    } else {
                        d2s.push(0.0);
                        pinned.push(false);
                    }
                }
            } else {
                pts.push(cell);
                d2s.push(d2);
                pinned.push(pin);
            }
        } else {
            pts.push(cell);
            d2s.push(d2);
            pinned.push(pin);
        }
    }
    pixel_perfect_prune(&mut pts, &mut d2s, &mut pinned);
    pts
}

/// Centripetal knot interval (`alpha = 0.5`, i.e., `|b - a|^0.5 = d2^0.25`).
fn knot_dt(a: (f64, f64), b: (f64, f64)) -> f64 {
    let d2 = (b.0 - a.0).powi(2) + (b.1 - a.1).powi(2);
    if d2 > 0.0 { d2.powf(0.25) } else { 0.0 }
}

/// Linear interpolation between `a` (at `t0`) and `b` (at `t1`) evaluated at `t`.
fn lerp_knot(a: (f64, f64), b: (f64, f64), t0: f64, t1: f64, t: f64) -> (f64, f64) {
    let span = t1 - t0;
    if span == 0.0 {
        a
    } else {
        let w0 = (t1 - t) / span;
        let w1 = (t - t0) / span;
        (w0 * a.0 + w1 * b.0, w0 * a.1 + w1 * b.1)
    }
}

/// Sampling steps for a quadratic Bezier over the symmetric control polygon.
///
/// The span is `|c - p0| + |p1 - c|` (Manhattan), so reversing the path swaps
/// the two legs and yields exactly the same count and cell trajectory.
fn quadratic_bezier_steps(p0: (i32, i32), c: (i32, i32), p1: (i32, i32)) -> usize {
    let span = manhattan(p0, c) + manhattan(c, p1);
    (span * 4).clamp(8, 4096) as usize
}

/// Sampling steps for a cubic Bezier over the control polygon
/// `p0 -> c1 -> c2 -> p1`.
///
/// The span is `|c1 - p0| + |c2 - c1| + |p1 - c2|` (Manhattan); reversing the
/// path (`p1, c2, c1, p0`) walks the same three legs in the opposite order, so
/// the count is direction independent.
fn cubic_bezier_steps(p0: (i32, i32), c1: (i32, i32), c2: (i32, i32), p1: (i32, i32)) -> usize {
    let span = manhattan(p0, c1) + manhattan(c1, c2) + manhattan(c2, p1);
    (span * 4).clamp(8, 4096) as usize
}

/// Sampling steps for one Catmull-Rom segment `p1 -> p2` (with reflected
/// phantom endpoints passed in `i64` to avoid `i32` overflow).
fn catmull_rom_segment_steps(
    p0: (i64, i64),
    p1: (i64, i64),
    p2: (i64, i64),
    p3: (i64, i64),
) -> usize {
    let chord = manhattan_i64(p1, p2);
    let tangents = (manhattan_i64(p0, p2).saturating_add(manhattan_i64(p1, p3))) / 2;
    chord
        .saturating_add(tangents)
        .saturating_mul(4)
        .clamp(4, 512) as usize
}

/// Pixel-perfect quadratic Bezier (P0, control, P1). Direction-independent,
/// free of L-corners, and always includes both endpoints.
pub fn quadratic_bezier_points(
    x0: i32,
    y0: i32,
    cx: i32,
    cy: i32,
    x1: i32,
    y1: i32,
) -> Vec<(i32, i32)> {
    let (pts, rev) = canonical_points(&[(x0, y0), (cx, cy), (x1, y1)]);
    let mid = control_midpoint(&pts);
    let (p0, c, p1) = (pts[0], pts[1], pts[2]);
    let steps = quadratic_bezier_steps(p0, c, p1);
    let (x0, y0, cx, cy, x1, y1) = (
        p0.0 as f64,
        p0.1 as f64,
        c.0 as f64,
        c.1 as f64,
        p1.0 as f64,
        p1.1 as f64,
    );
    let mut samples = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let u = (steps - i) as f64 / steps as f64;
        let x = u * u * x0 + 2.0 * u * t * cx + t * t * x1;
        let y = u * u * y0 + 2.0 * u * t * cy + t * t * y1;
        samples.push((x, y, i == 0 || i == steps));
    }
    let mut out = chain_samples_pixel_perfect(&samples, mid);
    if rev {
        out.reverse();
    }
    out
}

/// Pixel-perfect cubic Bezier (P0, C1, C2, P1). Direction-independent, free of
/// L-corners, and always includes both endpoints.
pub fn cubic_bezier_points(
    p0: (i32, i32),
    c1: (i32, i32),
    c2: (i32, i32),
    p1: (i32, i32),
) -> Vec<(i32, i32)> {
    let (pts, rev) = canonical_points(&[p0, c1, c2, p1]);
    let mid = control_midpoint(&pts);
    let (p0, c1, c2, p1) = (pts[0], pts[1], pts[2], pts[3]);
    let steps = cubic_bezier_steps(p0, c1, c2, p1);
    let (x0, y0, cx1, cy1, cx2, cy2, x1, y1) = (
        p0.0 as f64,
        p0.1 as f64,
        c1.0 as f64,
        c1.1 as f64,
        c2.0 as f64,
        c2.1 as f64,
        p1.0 as f64,
        p1.1 as f64,
    );
    let mut samples = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let u = (steps - i) as f64 / steps as f64;
        let uu = u * u;
        let tt = t * t;
        let x = uu * u * x0 + 3.0 * uu * t * cx1 + 3.0 * u * tt * cx2 + tt * t * x1;
        let y = uu * u * y0 + 3.0 * uu * t * cy1 + 3.0 * u * tt * cy2 + tt * t * y1;
        samples.push((x, y, i == 0 || i == steps));
    }
    let mut out = chain_samples_pixel_perfect(&samples, mid);
    if rev {
        out.reverse();
    }
    out
}

/// Centripetal Catmull-Rom spline (`alpha = 0.5`) through all waypoints
/// (endpoints included), evaluated with Barry-Goldman interpolation and
/// pixel-perfect L-corner pruning. Direction-independent and overshoot-free on
/// uneven waypoint spacing. Two points collapse to a straight line.
pub fn catmull_rom_points(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    match points.len() {
        0 => Vec::new(),
        1 => vec![points[0]],
        2 => line_points(points[0].0, points[0].1, points[1].0, points[1].1),
        n => {
            let (pts, rev) = canonical_points(points);
            let mid = control_midpoint(&pts);
            let mut samples: Vec<(f64, f64, bool)> = Vec::new();
            for i in 0..n - 1 {
                let p1_i = pts[i];
                let p2_i = pts[i + 1];
                let p1 = (p1_i.0 as f64, p1_i.1 as f64);
                let p2 = (p2_i.0 as f64, p2_i.1 as f64);
                if p1_i == p2_i {
                    samples.push((p1.0, p1.1, true));
                    continue;
                }
                let p1_64 = (i64::from(p1_i.0), i64::from(p1_i.1));
                let p2_64 = (i64::from(p2_i.0), i64::from(p2_i.1));
                let p0_64 = if i == 0 || pts[i - 1] == p1_i {
                    (2 * p1_64.0 - p2_64.0, 2 * p1_64.1 - p2_64.1)
                } else {
                    (i64::from(pts[i - 1].0), i64::from(pts[i - 1].1))
                };
                let p3_64 = if i == n - 2 || pts[i + 2] == p2_i {
                    (2 * p2_64.0 - p1_64.0, 2 * p2_64.1 - p1_64.1)
                } else {
                    (i64::from(pts[i + 2].0), i64::from(pts[i + 2].1))
                };
                let p0 = (p0_64.0 as f64, p0_64.1 as f64);
                let p3 = (p3_64.0 as f64, p3_64.1 as f64);
                let t0 = 0.0;
                let t1 = t0 + knot_dt(p0, p1);
                let t2 = t1 + knot_dt(p1, p2);
                let t3 = t2 + knot_dt(p2, p3);
                let steps = catmull_rom_segment_steps(p0_64, p1_64, p2_64, p3_64);
                for s in 0..steps {
                    let w1 = s as f64 / steps as f64;
                    let w0 = (steps - s) as f64 / steps as f64;
                    let t = t1 * w0 + t2 * w1;
                    let a1 = lerp_knot(p0, p1, t0, t1, t);
                    let a2 = lerp_knot(p1, p2, t1, t2, t);
                    let a3 = lerp_knot(p2, p3, t2, t3, t);
                    let b1 = lerp_knot(a1, a2, t0, t2, t);
                    let b2 = lerp_knot(a2, a3, t1, t3, t);
                    let c = lerp_knot(b1, b2, t1, t2, t);
                    samples.push((c.0, c.1, s == 0));
                }
            }
            let last = pts[n - 1];
            samples.push((last.0 as f64, last.1 as f64, true));
            let mut out = chain_samples_pixel_perfect(&samples, mid);
            if rev {
                out.reverse();
            }
            out
        }
    }
}

/// Rasterized polyline of a `curve` path, by the shared curve semantics:
/// 2 points draw a line, 3 points a quadratic Bezier (the middle point is the
/// control point), 4 points a cubic Bezier (the middle two are the control
/// points) and 5+ points a centripetal Catmull-Rom spline through every
/// waypoint. The chained samples form one 8-connected, pixel-perfect, gap-free
/// path whose first and last cells are the two path endpoints.
pub fn curve_path_points(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    match points.len() {
        2 => line_points(points[0].0, points[0].1, points[1].0, points[1].1),
        3 => quadratic_bezier_points(
            points[0].0,
            points[0].1,
            points[1].0,
            points[1].1,
            points[2].0,
            points[2].1,
        ),
        4 => cubic_bezier_points(points[0], points[1], points[2], points[3]),
        _ => catmull_rom_points(points),
    }
}

/// Closed fill of a `curve` path: the sampled polyline of
/// [`curve_path_points`] closed head-to-tail, filled with the integer
/// cell-center polygon even-odd scanline, then unioned with every cell the
/// closed sampled outline runs through — the polyline cells plus the closing
/// edge's [`line_points`] cells. That union ensures an extremely thin petal or
/// tip never vanishes.
///
/// The canvas always clips, so this unclipped form stays for tests.
#[cfg(test)]
pub fn curve_fill_points(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    curve_fill_points_inner(points, None)
}

/// `curve_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn curve_fill_points_clipped(points: &[(i32, i32)], clip: Clip) -> Vec<(i32, i32)> {
    curve_fill_points_inner(points, Some(clip))
}

fn curve_fill_points_inner(points: &[(i32, i32)], clip: Option<Clip>) -> Vec<(i32, i32)> {
    let path = curve_path_points(points);
    if path.is_empty() {
        return Vec::new();
    }
    let mut out = polygon_fill_points_inner(&path, clip);
    // `curve_path_points` is already one 8-connected polyline, so every sample
    // is part of the closed outline. Only the single closing edge still needs
    // `line_points` — re-stroking every adjacent segment would allocate one Vec
    // per sample and duplicate the path cells.
    match clip {
        Some(clip) => out.extend(path.iter().copied().filter(|&(x, y)| clip.contains(x, y))),
        None => out.extend(path.iter().copied()),
    }
    let (first_x, first_y) = path[0];
    let (last_x, last_y) = path[path.len() - 1];
    match clip {
        Some(clip) => out.extend(
            line_points(last_x, last_y, first_x, first_y)
                .into_iter()
                .filter(|&(x, y)| clip.contains(x, y)),
        ),
        None => out.extend(line_points(last_x, last_y, first_x, first_y)),
    }
    out
}

/// One `grid` row reduced to its Unicode columns: every ASCII whitespace
/// character is stripped first (a row may group columns visually), then columns
/// count `char`s. Shared by the row parser and the batch `grid` budgets.
pub fn grid_columns(row: &str) -> Vec<char> {
    row.chars().filter(|ch| !ch.is_ascii_whitespace()).collect()
}

/// What one `grid` character stands for before palette resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridMark {
    /// `.`: keep whatever the cell already holds — never overwritten.
    Skip,
    /// `-`: clear the cell to 空格 (never an H2 white bead).
    Clear,
    /// A legend key the caller maps to a bead (or to `-`).
    Paint(char),
}

/// One request-scoped `sprites` template: the same `legend` + `rows` pair
/// [`parse_grid_legend`] / [`parse_grid_rows`] parse for `grid`, named so the
/// `sprite` op can place it repeatedly inside one call. Templates live only in
/// the `create_canvas` / `draw_batch` request that defines them — never in the
/// canvas state (ADR-0001) — and every definition is validated, referenced or
/// not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpriteDef {
    /// 字符图例：把单字符映射到当前锁定色表的规范化色号（中文名或 MARD 色号）或 -（- 清为空格，不是 H2 白豆）。键必须恰好是单个字符，不得重定义 .（跳过）、- 或空白字符；省略则默认空表，rows 中只允许 .、- 与被剔除的空白
    #[serde(default)]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub legend: BTreeMap<String, String>,
    /// 字符点阵行列表，非空；与 grid 共用解析：每行先剔除全部 ASCII 空白再按 Unicode 字符计列（可插入空格做视觉分组），各行剔除后的列数必须一致。. 固定跳过不覆盖已有格子；- 清为空格（不是 H2 白豆）；其余字符必须在 legend 中
    #[schemars(extend("minItems" = 1))]
    pub rows: Vec<String>,
}

/// Validate `grid` legend keys and keep their raw values for palette
/// resolution.
///
/// A key must be exactly one `char`, and `.`, `-` and whitespace characters are
/// reserved — `.` is the skip mark, `-` clears to 空格 and whitespace is
/// stripped before columns are counted, so none of them may be redefined. An
/// illegal key names itself in the error; the values stay untouched here since
/// resolving them needs the locked palette.
pub fn parse_grid_legend(
    legend: &BTreeMap<String, String>,
) -> Result<BTreeMap<char, &str>, String> {
    let mut parsed = BTreeMap::new();
    for (key, value) in legend {
        let mut chars = key.chars();
        let (Some(first), None) = (chars.next(), chars.next()) else {
            return Err(format!(
                "legend 的键「{key}」非法：键必须恰好是单个字符，当前为 {} 个字符。",
                key.chars().count()
            ));
        };
        if first == '.' || first == '-' || first.is_whitespace() {
            return Err(format!(
                "legend 的键「{key}」非法：`.` 固定跳过不覆盖、`-` 固定清为空格（不是 H2 白豆），空白字符会被剔除，都不得重定义。"
            ));
        }
        parsed.insert(first, value.as_str());
    }
    Ok(parsed)
}

/// Parse the `grid` row matrix against its validated legend keys.
///
/// Every row is stripped to [`grid_columns`] first; the matrix must keep at
/// least one row and one column per row, and every row must have the first
/// row's column count. A ragged or empty row reports its 1-based row number
/// next to its own column count and the first row's; a character outside `.` /
/// `-` / the legend reports its 1-based row and column and the character.
pub fn parse_grid_rows(
    rows: &[String],
    legend: &BTreeMap<char, &str>,
) -> Result<Vec<Vec<GridMark>>, String> {
    if rows.is_empty() {
        return Err("grid 的 rows 不能为空。".into());
    }
    let mut matrix = Vec::with_capacity(rows.len());
    let mut expected = None;
    for (index, row) in rows.iter().enumerate() {
        let number = index + 1;
        let columns = grid_columns(row);
        if columns.is_empty() {
            return Err(format!(
                "grid 第 {number} 行剔除空白后为 0 列（空行），首行为 {} 列；每行必须至少保留 1 个有效字符。",
                expected.unwrap_or(0)
            ));
        }
        let width = columns.len();
        match expected {
            None => expected = Some(width),
            Some(first) if first != width => {
                return Err(format!(
                    "grid 行宽不一致：第 {number} 行剔除空白后为 {width} 列，首行为 {first} 列；各行列数必须一致。"
                ));
            }
            Some(_) => {}
        }
        let mut marks = Vec::with_capacity(width);
        for (column, ch) in columns.into_iter().enumerate() {
            marks.push(match ch {
                '.' => GridMark::Skip,
                '-' => GridMark::Clear,
                key if legend.contains_key(&key) => GridMark::Paint(key),
                unknown => {
                    return Err(format!(
                        "grid 第 {number} 行第 {} 列的字符「{unknown}」未在 legend 中定义（行列为剔除空白后的 1 基序号）；行内只允许 `.`（跳过）、`-`（清为空格）与 legend 键。",
                        column + 1
                    ));
                }
            });
        }
        matrix.push(marks);
    }
    Ok(matrix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn cells(points: Vec<(i32, i32)>) -> BTreeSet<(i32, i32)> {
        points.into_iter().collect()
    }

    fn inside(clip: Clip, (x, y): (i32, i32)) -> bool {
        clip.contains(x, y)
    }

    fn path_has_l_corner(path: &[(i32, i32)]) -> bool {
        path.windows(3).any(|w| {
            let (a, b, c) = (w[0], w[1], w[2]);
            manhattan(a, b) == 1
                && manhattan(b, c) == 1
                && (a.0 - c.0).abs() == 1
                && (a.1 - c.1).abs() == 1
        })
    }

    /// True when a hollow 1px closed stroke contains an interior-adjacent
    /// 90-degree L-corner `(x+sx, y) - (x, y) - (x, y+sy)` whose opposite
    /// diagonal `(x+sx, y+sy)` is not in the stroke (so solid 2×2 caps of
    /// 2-cell-thick tips are not mistaken for L-corners).
    fn stroke_has_l_corner(stroke: &BTreeSet<(i32, i32)>) -> bool {
        stroke.iter().any(|&(x, y)| {
            [(-1, -1), (-1, 1), (1, -1), (1, 1)]
                .iter()
                .any(|&(sx, sy)| {
                    stroke.contains(&(x + sx, y))
                        && stroke.contains(&(x, y + sy))
                        && !stroke.contains(&(x + sx, y + sy))
                })
        })
    }

    fn run_lengths(path: &[(i32, i32)], horizontal_major: bool) -> Vec<usize> {
        let mut runs = Vec::new();
        let mut cur_key: Option<i32> = None;
        for &(x, y) in path {
            let key = if horizontal_major { y } else { x };
            if cur_key == Some(key) {
                *runs.last_mut().unwrap() += 1;
            } else {
                cur_key = Some(key);
                runs.push(1);
            }
        }
        runs
    }

    fn assert_full_bbox(cells: &BTreeSet<(i32, i32)>, x: i32, y: i32, width: i32, height: i32) {
        let min_x = cells.iter().map(|&(cx, _)| cx).min().unwrap();
        let max_x = cells.iter().map(|&(cx, _)| cx).max().unwrap();
        let min_y = cells.iter().map(|&(_, cy)| cy).min().unwrap();
        let max_y = cells.iter().map(|&(_, cy)| cy).max().unwrap();
        assert_eq!(
            (min_x, max_x, min_y, max_y),
            (x, x + width - 1, y, y + height - 1),
            "shape did not touch all 4 edges of {width}x{height} at ({x},{y})"
        );
    }

    fn is_8_connected(cells: &BTreeSet<(i32, i32)>) -> bool {
        if cells.len() <= 1 {
            return true;
        }
        let mut seen = BTreeSet::new();
        let mut stack = vec![*cells.iter().next().unwrap()];
        seen.insert(stack[0]);
        while let Some((x, y)) = stack.pop() {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let next = (x + dx, y + dy);
                    if cells.contains(&next) && seen.insert(next) {
                        stack.push(next);
                    }
                }
            }
        }
        seen.len() == cells.len()
    }

    fn is_hollow(fill: &BTreeSet<(i32, i32)>, stroke: &BTreeSet<(i32, i32)>) -> bool {
        stroke.iter().all(|&(x, y)| {
            fill.contains(&(x, y))
                && [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .any(|(dx, dy)| !fill.contains(&(x + dx, y + dy)))
        })
    }

    fn assert_four_fold(cells: &BTreeSet<(i32, i32)>, x: i32, y: i32, width: i32, height: i32) {
        for &(cx, cy) in cells {
            for (mx, my) in [
                (2 * x + width - 1 - cx, cy),
                (cx, 2 * y + height - 1 - cy),
                (2 * x + width - 1 - cx, 2 * y + height - 1 - cy),
            ] {
                assert!(
                    cells.contains(&(mx, my)),
                    "missing mirror ({mx},{my}) of ({cx},{cy})"
                );
            }
        }
    }

    #[test]
    fn line_uniform_runs_symmetry_and_zero_l_corners() {
        assert_eq!(line_points(0, 0, 0, 0), vec![(0, 0)]);
        assert_eq!(line_points(5, 5, 5, 5), vec![(5, 5)]);
        for dx in 0..=32 {
            for dy in 0..=32 {
                // Test both upward (`^` left leg) and downward (`v` left leg) signs.
                for sy in [-1, 1] {
                    let x0 = 0;
                    let y0 = if sy > 0 { 0 } else { dy };
                    let x1 = dx;
                    let y1 = if sy > 0 { dy } else { 0 };
                    let fwd = line_points(x0, y0, x1, y1);
                    let mut rev = line_points(x1, y1, x0, y0);
                    rev.reverse();
                    assert_eq!(fwd, rev, "reversal ({x0},{y0})-({x1},{y1})");
                    assert_eq!(fwd.first(), Some(&(x0, y0)));
                    assert_eq!(fwd.last(), Some(&(x1, y1)));
                    assert!(!path_has_l_corner(&fwd), "L-corner on ({dx},{dy},sy={sy})");
                    assert!(is_8_connected(&cells(fwd.clone())));

                    let runs = run_lengths(&fwd, dx >= dy);
                    let min_run = *runs.iter().min().unwrap();
                    let max_run = *runs.iter().max().unwrap();
                    assert!(
                        max_run - min_run <= 1,
                        "non-uniform runs on dx={dx}, dy={dy}, sy={sy}: {runs:?}"
                    );

                    // Palindromic whenever major W is even or minor H is odd.
                    let (w, h) = if dx >= dy {
                        (dx + 1, dy + 1)
                    } else {
                        (dy + 1, dx + 1)
                    };
                    if w % 2 == 0 || h % 2 == 1 {
                        let mut rev_runs = runs.clone();
                        rev_runs.reverse();
                        assert_eq!(runs, rev_runs, "not palindromic for W={w}, H={h}");
                    }
                }

                // Strict horizontal mirror symmetry on ALL slopes (including W odd, H even):
                // `^` roof: (0, dy) -> (dx, 0) mirrors (2*dx, dy) -> (dx, 0).
                let left_up = cells(line_points(0, dy, dx, 0));
                let right_up = cells(line_points(2 * dx, dy, dx, 0));
                let mirrored_up: BTreeSet<_> =
                    left_up.iter().map(|&(x, y)| (2 * dx - x, y)).collect();
                assert_eq!(mirrored_up, right_up, "^ roof dx={dx}, dy={dy}");

                // `v` roof: (0, 0) -> (dx, dy) mirrors (2*dx, 0) -> (dx, dy).
                let left_dn = cells(line_points(0, 0, dx, dy));
                let right_dn = cells(line_points(2 * dx, 0, dx, dy));
                let mirrored_dn: BTreeSet<_> =
                    left_dn.iter().map(|&(x, y)| (2 * dx - x, y)).collect();
                assert_eq!(mirrored_dn, right_dn, "v roof dx={dx}, dy={dy}");
            }
        }
    }

    #[test]
    fn rect_bounds_normalize_and_fill_or_stroke() {
        assert_eq!(rect_bounds(4, 3, 1, 1), (1, 1, 4, 3));
        assert_eq!(rect_bounds(2, 2, 2, 2), (2, 2, 2, 2));
        let fill = cells(rect_fill_points(3, 1, 1, 3));
        let expected: BTreeSet<_> = (1..=3).flat_map(|y| (1..=3).map(move |x| (x, y))).collect();
        assert_eq!(fill, expected);
        let stroke = cells(rect_stroke_points(3, 1, 1, 3));
        assert_eq!(stroke.len(), 8);
        assert!(is_hollow(&fill, &stroke));
        assert_eq!(rect_fill_points(0, 0, 0, 0), vec![(0, 0)]);
    }

    #[test]
    fn circle_small_sizes_and_zingl_properties() {
        assert_eq!(cells(circle_fill_points(0, 0, 1)), cells(vec![(0, 0)]));
        assert_eq!(
            cells(circle_fill_points(0, 0, 2)),
            cells(vec![(0, 0), (1, 0), (0, 1), (1, 1)])
        );
        // d=3 is the 5-cell plus/cross, NOT a 3×3 square.
        assert_eq!(
            cells(circle_fill_points(0, 0, 3)),
            cells(vec![(1, 0), (0, 1), (1, 1), (2, 1), (1, 2)])
        );
        for diameter in 1..=64 {
            let fill = cells(circle_fill_points(4, 4, diameter));
            assert_full_bbox(&fill, 4, 4, diameter, diameter);
            assert_four_fold(&fill, 4, 4, diameter, diameter);
            // 8-fold symmetry: equal to its own diagonal transpose around (4, 4).
            let transposed: BTreeSet<_> = fill.iter().map(|&(x, y)| (y, x)).collect();
            assert_eq!(fill, transposed, "8-fold d={diameter}");
            assert!(is_8_connected(&fill), "fill connected d={diameter}");
            let stroke = cells(circle_stroke_points(4, 4, diameter));
            assert_eq!(stroke, outline_of(&fill), "outline4 d={diameter}");
            assert!(is_8_connected(&stroke), "stroke connected d={diameter}");
            assert!(
                !stroke_has_l_corner(&stroke),
                "L-corner on circle d={diameter}"
            );
        }
    }

    #[test]
    fn circle_large_top_row_follows_the_chord() {
        let fill = cells(circle_fill_points(0, 0, 40));
        let top = fill.iter().filter(|(_, y)| *y == 0).count();
        assert!(top < 40, "the top row must taper: {top}");
        assert!(top > 1);
        assert!(fill.len() < 40 * 40);
    }

    #[test]
    fn ellipse_transposes_and_matches_circle_and_is_not_a_rect() {
        for (w, h) in [(1, 1), (2, 2), (5, 5), (9, 4), (4, 9), (12, 1), (1, 12)] {
            let fill = cells(ellipse_fill_points(0, 0, w, h));
            let transposed: BTreeSet<_> = cells(ellipse_fill_points(0, 0, h, w))
                .into_iter()
                .map(|(x, y)| (y, x))
                .collect();
            assert_eq!(fill, transposed, "{w}x{h}");
            assert_four_fold(&fill, 0, 0, w, h);
        }
        for d in 1..=9 {
            assert_eq!(ellipse_fill_points(0, 0, d, d), circle_fill_points(0, 0, d));
            assert_eq!(
                ellipse_stroke_points(0, 0, d, d),
                circle_stroke_points(0, 0, d)
            );
        }
        let flat3 = cells(ellipse_fill_points(0, 0, 9, 3));
        assert!(flat3.len() < 27, "a 9x3 ellipse is not a rectangle");
        let tall3 = cells(ellipse_fill_points(0, 0, 3, 9));
        assert_eq!(tall3.len(), flat3.len());
        let flat2 = cells(ellipse_fill_points(0, 0, 9, 2));
        assert_full_bbox(&flat2, 0, 0, 9, 2);
        let tall2 = cells(ellipse_fill_points(0, 0, 2, 9));
        assert_full_bbox(&tall2, 0, 0, 2, 9);
    }

    #[test]
    fn ellipse_stroke_is_hollow_outline() {
        for (w, h) in [(3, 3), (7, 4), (4, 7), (10, 6)] {
            let fill = cells(ellipse_fill_points(1, 1, w, h));
            let stroke = cells(ellipse_stroke_points(1, 1, w, h));
            assert!(is_hollow(&fill, &stroke), "{w}x{h}");
            assert!(is_8_connected(&stroke));
        }
    }

    #[test]
    fn diamond_apex_anchored_properties_and_bbox_coverage() {
        // Explicit thin/even bounding-box checks.
        let d4x10 = cells(diamond_fill_points(0, 0, 4, 10));
        assert_full_bbox(&d4x10, 0, 0, 4, 10);
        let d8x4 = cells(diamond_fill_points(0, 0, 8, 4));
        assert_full_bbox(&d8x4, 0, 0, 8, 4);
        let d4x2 = cells(diamond_fill_points(0, 0, 4, 2));
        assert_full_bbox(&d4x2, 0, 0, 4, 2);

        for width in 1..=32 {
            for height in 1..=32 {
                let fill = cells(diamond_fill_points(2, 3, width, height));
                assert_full_bbox(&fill, 2, 3, width, height);
                assert_four_fold(&fill, 2, 3, width, height);
                assert!(is_8_connected(&fill), "{width}x{height}");
                let transposed: BTreeSet<_> = cells(diamond_fill_points(0, 0, height, width))
                    .into_iter()
                    .map(|(x, y)| (y + 2, x + 3))
                    .collect();
                assert_eq!(fill, transposed, "transpose {width}x{height}");
                let stroke = cells(diamond_stroke_points(2, 3, width, height));
                assert_eq!(stroke, outline_of(&fill), "outline {width}x{height}");
                assert!(is_8_connected(&stroke), "stroke conn {width}x{height}");
                assert!(
                    !stroke_has_l_corner(&stroke),
                    "L-corner on diamond {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn triangle_fill_and_stroke() {
        let fill = cells(triangle_fill_points(0, 0, 4, 0, 2, 4));
        for vertex in [(0, 0), (4, 0), (2, 4)] {
            assert!(fill.contains(&vertex), "{vertex:?}");
        }
        let stroke = cells(triangle_stroke_points(0, 0, 4, 0, 2, 4));
        assert!(is_hollow(&fill, &stroke));
        assert!(fill.len() > stroke.len());
        assert!(is_8_connected(&fill));
        let awkward = cells(triangle_fill_points(0, 5, 7, 1, 3, 0));
        assert!(is_8_connected(&awkward));
        assert!(is_hollow(
            &awkward,
            &cells(triangle_stroke_points(0, 5, 7, 1, 3, 0))
        ));
    }

    #[test]
    fn triangle_isosceles_symmetry_permutations_and_thin_connectivity() {
        for (a, b, apex, axis2) in [
            ((0, 2), (8, 2), (4, 0), 8),
            ((0, 3), (12, 3), (6, 0), 12),
            ((0, 0), (8, 0), (4, 5), 8),
            ((1, 7), (11, 7), (6, 1), 12),
        ] {
            let fill = cells(triangle_fill_points(a.0, a.1, b.0, b.1, apex.0, apex.1));
            let mirrored: BTreeSet<_> = fill.iter().map(|&(x, y)| (axis2 - x, y)).collect();
            assert_eq!(fill, mirrored, "mirror {a:?} {b:?} {apex:?}");
            // Sharp 1px apex on its row.
            let apex_row: Vec<_> = fill.iter().copied().filter(|&(_, y)| y == apex.1).collect();
            assert_eq!(apex_row, vec![apex], "sharp apex {apex:?}");
            let stroke = cells(triangle_stroke_points(a.0, a.1, b.0, b.1, apex.0, apex.1));
            let mirrored_s: BTreeSet<_> = stroke.iter().map(|&(x, y)| (axis2 - x, y)).collect();
            assert_eq!(stroke, mirrored_s, "stroke mirror {a:?} {b:?} {apex:?}");
        }

        // Exact vertex-permutation invariance across all 6 permutations.
        let tris = [
            [(0, 0), (9, 2), (3, 7)],
            [(0, 0), (15, 1), (1, 2)],
            [(0, 0), (20, 4), (19, 4)],
            [(0, 0), (10, 5), (20, 10)], // collinear
        ];
        let perms = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for v in tris {
            let base_fill = cells(triangle_fill_points(
                v[0].0, v[0].1, v[1].0, v[1].1, v[2].0, v[2].1,
            ));
            let base_stroke = cells(triangle_stroke_points(
                v[0].0, v[0].1, v[1].0, v[1].1, v[2].0, v[2].1,
            ));
            for p in v {
                assert!(base_fill.contains(&p), "missing vertex {p:?} in {v:?}");
            }
            assert!(is_8_connected(&base_fill), "fill disconnected {v:?}");
            assert!(is_8_connected(&base_stroke), "stroke disconnected {v:?}");
            for perm in perms {
                let (a, b, c) = (v[perm[0]], v[perm[1]], v[perm[2]]);
                assert_eq!(
                    cells(triangle_fill_points(a.0, a.1, b.0, b.1, c.0, c.1)),
                    base_fill,
                    "perm fill {perm:?} on {v:?}"
                );
                assert_eq!(
                    cells(triangle_stroke_points(a.0, a.1, b.0, b.1, c.0, c.1)),
                    base_stroke,
                    "perm stroke {perm:?} on {v:?}"
                );
            }
        }

        // Clipped == unclipped ∩ clip across ultra-thin diagonal-bridged triangles.
        let clip = Clip::new(2, 1, 14, 3);
        for v in [
            [(0, 0), (25, 2), (24, 2)],
            [(25, 0), (0, 5), (1, 5)],
            [(0, 0), (1, 1), (18, 4)],
            [(-3, 0), (15, 6), (2, 2)],
            [(0, 0), (10, 2), (20, 4)], // collinear
        ] {
            let uf = cells(triangle_fill_points(
                v[0].0, v[0].1, v[1].0, v[1].1, v[2].0, v[2].1,
            ));
            let cf = cells(triangle_fill_points_clipped(
                v[0].0, v[0].1, v[1].0, v[1].1, v[2].0, v[2].1, clip,
            ));
            let ef: BTreeSet<_> = uf.into_iter().filter(|&p| inside(clip, p)).collect();
            assert_eq!(cf, ef, "clipped fill {v:?}");

            let us = cells(triangle_stroke_points(
                v[0].0, v[0].1, v[1].0, v[1].1, v[2].0, v[2].1,
            ));
            let cs = cells(triangle_stroke_points_clipped(
                v[0].0, v[0].1, v[1].0, v[1].1, v[2].0, v[2].1, clip,
            ));
            let es: BTreeSet<_> = us.into_iter().filter(|&p| inside(clip, p)).collect();
            assert_eq!(cs, es, "clipped stroke {v:?}");
        }
    }

    #[test]
    fn polygon_fill_is_inclusive_integer_cell_center_even_odd() {
        let square = vec![(1, 1), (4, 1), (4, 3), (1, 3)];
        assert_eq!(
            cells(polygon_fill_points(&square)),
            cells(rect_fill_points(1, 1, 4, 3))
        );

        let triangle = [(0, 0), (8, 0), (4, 8)];
        let fill = cells(polygon_fill_points(&triangle));
        assert_eq!(fill, cells(triangle_fill_points(0, 0, 8, 0, 4, 8)));
        let tri_stroke = cells(polygon_stroke_points(&triangle));
        for &(x, y) in &fill {
            let row_min = tri_stroke
                .iter()
                .filter(|&&(_, sy)| sy == y)
                .map(|&(sx, _)| sx)
                .min()
                .unwrap();
            let row_max = tri_stroke
                .iter()
                .filter(|&&(_, sy)| sy == y)
                .map(|&(sx, _)| sx)
                .max()
                .unwrap();
            assert!(
                (row_min..=row_max).contains(&x),
                "polygon fill bled outside stroke at ({x},{y}) (stroke row {row_min}..={row_max})"
            );
        }
        for inside_pt in [(0, 0), (8, 0), (4, 8), (4, 0), (4, 3), (4, 6)] {
            assert!(fill.contains(&inside_pt), "{inside_pt:?}");
        }
        for outside_pt in [(0, 8), (8, 8), (0, 7), (8, 7)] {
            assert!(!fill.contains(&outside_pt), "{outside_pt:?}");
        }

        // An L-shaped polygon is the inclusive union of its two rectangular arms.
        let l_shape = [(0, 0), (3, 0), (3, 3), (6, 3), (6, 6), (0, 6)];
        let mut expected = cells(rect_fill_points(0, 0, 3, 6));
        expected.extend(cells(rect_fill_points(3, 3, 6, 6)));
        assert_eq!(cells(polygon_fill_points(&l_shape)), expected);

        // Self-intersecting bowtie (signed area == 0) still fills properly.
        let bowtie = [(0, 0), (6, 6), (6, 0), (0, 6)];
        let bowtie_fill = cells(polygon_fill_points(&bowtie));
        assert!(bowtie_fill.contains(&(3, 3)));
        assert!(bowtie_fill.contains(&(1, 3)));
        assert!(bowtie_fill.contains(&(5, 3)));
        assert!(!bowtie_fill.contains(&(3, 0)));
        assert!(!bowtie_fill.contains(&(3, 6)));

        // Even-odd hole (nested square connected by coincident bridge edge).
        let with_hole = [
            (0, 0),
            (8, 0),
            (8, 8),
            (0, 8),
            (0, 0),
            (2, 2),
            (2, 6),
            (6, 6),
            (6, 2),
            (2, 2),
        ];
        let hole_fill = cells(polygon_fill_points(&with_hole));
        assert!(hole_fill.contains(&(1, 4)));
        assert!(hole_fill.contains(&(7, 4)));
        assert!(!hole_fill.contains(&(4, 4)));

        // Exact D_4 symmetry (horizontal flip, vertical flip, 90° rotation).
        let shapes_d4: &[&[(i32, i32)]] = &[
            &[(1, 1), (8, 2), (5, 7)],                 // convex
            &[(0, 0), (7, 0), (7, 7), (4, 3), (0, 6)], // concave
            &[
                (0, 0),
                (6, 0),
                (6, 6),
                (4, 6),
                (4, 3),
                (2, 3),
                (2, 6),
                (0, 6),
            ], // U-notch
            &[(0, 0), (7, 5), (7, 0), (0, 5)],         // self-intersecting bowtie
        ];
        for poly in shapes_d4 {
            let base = cells(polygon_fill_points(poly));
            let flip_x_poly: Vec<_> = poly.iter().map(|&(x, y)| (-x, y)).collect();
            let flip_x_exp: BTreeSet<_> = base.iter().map(|&(x, y)| (-x, y)).collect();
            assert_eq!(cells(polygon_fill_points(&flip_x_poly)), flip_x_exp);

            let flip_y_poly: Vec<_> = poly.iter().map(|&(x, y)| (x, -y)).collect();
            let flip_y_exp: BTreeSet<_> = base.iter().map(|&(x, y)| (x, -y)).collect();
            assert_eq!(cells(polygon_fill_points(&flip_y_poly)), flip_y_exp);

            let rot90_poly: Vec<_> = poly.iter().map(|&(x, y)| (-y, x)).collect();
            let rot90_exp: BTreeSet<_> = base.iter().map(|&(x, y)| (-y, x)).collect();
            assert_eq!(cells(polygon_fill_points(&rot90_poly)), rot90_exp);
        }
    }

    #[test]
    fn polygon_fill_survives_horizontal_edges_duplicates_and_closure() {
        let base = vec![(0, 0), (6, 0), (6, 6), (0, 6)];
        let mut noisy = base.clone();
        noisy.insert(1, (6, 0));
        noisy.push((0, 0));
        noisy.push((0, 0));
        assert_eq!(
            cells(polygon_fill_points(&base)),
            cells(polygon_fill_points(&noisy))
        );
        let line: Vec<(i32, i32)> = (0..=6).map(|x| (x, 3)).collect();
        assert!(polygon_fill_points(&line).is_empty());
        let boundary = vec![(0, 0), (4, 0), (4, 4), (0, 4)];
        assert!(cells(polygon_fill_points(&boundary)).contains(&(0, 0)));
        assert!(cells(polygon_fill_points(&boundary)).contains(&(4, 4)));
    }

    #[test]
    fn polygon_stroke_is_the_closed_ring() {
        let polygon = [(0, 0), (6, 0), (3, 5)];
        let stroke = cells(polygon_stroke_points(&polygon));
        assert!(!stroke.is_empty());
        let ring: BTreeSet<_> = [(0, 0), (6, 0), (3, 5)].into_iter().collect();
        assert!(ring.is_subset(&stroke));
        for index in 0..polygon.len() {
            let (x0, y0) = polygon[index];
            let (x1, y1) = polygon[(index + 1) % polygon.len()];
            assert!(cells(line_points(x0, y0, x1, y1)).is_subset(&stroke));
        }
    }

    #[test]
    fn rounded_rect_radius_zero_equals_rect_and_corners_round() {
        for fill in [false, true] {
            assert_eq!(
                cells(if fill {
                    rounded_rect_fill_points(0, 0, 6, 5, 0)
                } else {
                    rounded_rect_stroke_points(0, 0, 6, 5, 0)
                }),
                cells(if fill {
                    rect_fill_points(0, 0, 6, 5)
                } else {
                    rect_stroke_points(0, 0, 6, 5)
                })
            );
        }
        // r = 1 actually cuts all 4 sharp corners on every box >= 3×3.
        for w in 3..=14 {
            for h in 3..=14 {
                let plain = cells(rect_fill_points(0, 0, w - 1, h - 1));
                let r1 = cells(rounded_rect_fill_points(0, 0, w - 1, h - 1, 1));
                assert_ne!(r1, plain, "r=1 must round {w}x{h}");
                assert!(!r1.contains(&(0, 0)));
                assert!(!r1.contains(&(w - 1, 0)));
                assert!(!r1.contains(&(0, h - 1)));
                assert!(!r1.contains(&(w - 1, h - 1)));
                assert!(r1.is_subset(&plain));
                assert_four_fold(&r1, 0, 0, w, h);
                for r in 1..=(w.min(h) as u32 / 2) {
                    let stroke = cells(rounded_rect_stroke_points(0, 0, w - 1, h - 1, r));
                    assert!(
                        !stroke_has_l_corner(&stroke),
                        "L-corner on rounded_rect {w}x{h} r={r}"
                    );
                }
            }
        }
        // Full radius (r >= side / 2) on a square equals circle(side) cell-for-cell.
        for side in 1..=24 {
            let r = (side as u32) / 2;
            assert_eq!(
                cells(rounded_rect_fill_points(0, 0, side - 1, side - 1, r)),
                cells(circle_fill_points(0, 0, side)),
                "square fill side={side}"
            );
            assert_eq!(
                cells(rounded_rect_stroke_points(0, 0, side - 1, side - 1, r)),
                cells(circle_stroke_points(0, 0, side)),
                "square stroke side={side}"
            );
            // Clamping holds above side / 2.
            assert_eq!(
                rounded_rect_fill_points(0, 0, side - 1, side - 1, r + 50),
                rounded_rect_fill_points(0, 0, side - 1, side - 1, r),
                "clamp side={side}"
            );
        }
        let clamped = cells(rounded_rect_fill_points(0, 0, 6, 4, 99));
        assert_eq!(clamped, cells(rounded_rect_fill_points(0, 0, 6, 4, 2)));
    }

    #[test]
    fn rounded_rect_stroke_is_the_hollow_outline() {
        for (w, h, radius) in [(8, 6, 2), (9, 5, 1), (12, 12, 3)] {
            let fill = cells(rounded_rect_fill_points(1, 1, 1 + w, 1 + h, radius));
            let stroke = cells(rounded_rect_stroke_points(1, 1, 1 + w, 1 + h, radius));
            assert!(is_hollow(&fill, &stroke), "{w}x{h} r{radius}");
            assert!(is_8_connected(&stroke));
        }
    }

    #[test]
    #[allow(clippy::type_complexity)] // Test table: (unclipped cells, clipped cells).
    fn clipped_generators_equal_their_unclipped_cells_inside_the_clip() {
        let clip = Clip::new(-2, -1, 5, 4);
        let cases: Vec<(Vec<(i32, i32)>, Vec<(i32, i32)>)> = vec![
            (
                circle_fill_points(-3, -3, 12),
                circle_fill_points_clipped(-3, -3, 12, clip),
            ),
            (
                ellipse_fill_points(-3, -3, 13, 9),
                ellipse_fill_points_clipped(-3, -3, 13, 9, clip),
            ),
            (
                ellipse_stroke_points(-3, -3, 13, 9),
                ellipse_stroke_points_clipped(-3, -3, 13, 9, clip),
            ),
            (
                diamond_fill_points(-3, -3, 13, 9),
                diamond_fill_points_clipped(-3, -3, 13, 9, clip),
            ),
            (
                diamond_stroke_points(-3, -3, 13, 9),
                diamond_stroke_points_clipped(-3, -3, 13, 9, clip),
            ),
            (
                triangle_fill_points(-4, -2, 9, 1, 3, 9),
                triangle_fill_points_clipped(-4, -2, 9, 1, 3, 9, clip),
            ),
            (
                triangle_stroke_points(-4, -2, 9, 1, 3, 9),
                triangle_stroke_points_clipped(-4, -2, 9, 1, 3, 9, clip),
            ),
            (
                polygon_fill_points(&[(-4, -2), (9, 1), (3, 9)]),
                polygon_fill_points_clipped(&[(-4, -2), (9, 1), (3, 9)], clip),
            ),
            (
                polygon_stroke_points(&[(-4, -2), (9, 1), (3, 9)]),
                polygon_stroke_points_clipped(&[(-4, -2), (9, 1), (3, 9)], clip),
            ),
            (
                rounded_rect_fill_points(-3, -3, 9, 8, 2),
                rounded_rect_fill_points_clipped(-3, -3, 9, 8, 2, clip),
            ),
            (
                rounded_rect_stroke_points(-3, -3, 9, 8, 2),
                rounded_rect_stroke_points_clipped(-3, -3, 9, 8, 2, clip),
            ),
            (
                curve_fill_points(&[(0, 0), (8, 0), (8, 6), (0, 6)]),
                curve_fill_points_clipped(&[(0, 0), (8, 0), (8, 6), (0, 6)], clip),
            ),
        ];
        for (unclipped, clipped) in cases {
            let expected: BTreeSet<_> = cells(unclipped)
                .into_iter()
                .filter(|&cell| inside(clip, cell))
                .collect();
            assert_eq!(cells(clipped), expected);
        }
    }

    #[test]
    fn curves_hit_endpoints_waypoints_and_stay_gap_free() {
        for points in [
            vec![(0, 0), (10, 5)],
            vec![(0, 0), (5, 9), (10, 0)],
            vec![(0, 0), (4, 8), (8, 0), (12, 6)],
            vec![(0, 5), (4, 0), (8, 9), (12, 2), (16, 5)],
        ] {
            let path = cells(curve_path_points(&points));
            let first = *points.first().unwrap();
            let last = *points.last().unwrap();
            assert!(path.contains(&first) && path.contains(&last), "{points:?}");
            assert!(is_8_connected(&path), "{points:?}");
        }
        let cubic = curve_path_points(&[(0, 0), (4, 8), (8, 0), (12, 6)]);
        assert_eq!(cubic.first(), Some(&(0, 0)));
        assert_eq!(cubic.last(), Some(&(12, 6)));
        let catmull = curve_path_points(&[(0, 0), (4, 8), (8, 0), (12, 6), (16, 5)]);
        for waypoint in [(4, 8), (8, 0), (12, 6)] {
            assert!(catmull.contains(&waypoint), "{waypoint:?}");
        }
        for window in catmull.windows(2) {
            assert_ne!(window[0], window[1], "consecutive sample repeated");
        }
        let control_bulge = quadratic_bezier_points(0, 0, 5, 8, 10, 0);
        assert!(control_bulge.iter().any(|&(_, y)| y >= 4));
    }

    #[test]
    fn curves_pixel_perfect_symmetry_translation_and_centripetal_no_overshoot() {
        // Zero L-corners on quadratic and cubic Beziers.
        for quad in [
            [(0, 0), (5, 10), (10, 0)],
            [(0, 12), (2, 0), (14, 4)],
            [(-4, 0), (3, -9), (11, 2)],
            [(0, 0), (0, 15), (15, 15)],
        ] {
            let path = curve_path_points(&quad);
            assert!(!path_has_l_corner(&path), "L-corner on quad {quad:?}");
            let mut rev_input = quad;
            rev_input.reverse();
            let mut rev_path = curve_path_points(&rev_input);
            rev_path.reverse();
            assert_eq!(path, rev_path, "quad reversal {quad:?}");
        }
        for cubic in [
            [(0, 0), (1, 10), (9, 10), (10, 0)],
            [(0, 0), (4, 12), (10, -4), (16, 8)],
            [(0, 10), (0, 0), (12, 0), (12, 10)],
        ] {
            let path = curve_path_points(&cubic);
            assert!(!path_has_l_corner(&path), "L-corner on cubic {cubic:?}");
            let mut rev_input = cubic;
            rev_input.reverse();
            let mut rev_path = curve_path_points(&rev_input);
            rev_path.reverse();
            assert_eq!(path, rev_path, "cubic reversal {cubic:?}");
        }

        // Horizontal mirror symmetry and translation invariance on shifted symmetric arches.
        for shift in [(-11, -7), (0, 0), (5, 3), (17, 13)] {
            let q = [
                (shift.0, shift.1),
                (shift.0 + 5, shift.1 + 10),
                (shift.0 + 10, shift.1),
            ];
            let qp = cells(curve_path_points(&q));
            let base_q: BTreeSet<_> = curve_path_points(&[(0, 0), (5, 10), (10, 0)])
                .into_iter()
                .map(|(x, y)| (x + shift.0, y + shift.1))
                .collect();
            assert_eq!(qp, base_q, "quad translation {shift:?}");
            let q_axis2 = 2 * shift.0 + 10;
            let q_mir: BTreeSet<_> = qp.iter().map(|&(x, y)| (q_axis2 - x, y)).collect();
            assert_eq!(qp, q_mir, "quad mirror {shift:?}");

            let c = [
                (shift.0, shift.1),
                (shift.0 + 2, shift.1 + 10),
                (shift.0 + 8, shift.1 + 10),
                (shift.0 + 10, shift.1),
            ];
            let cp = cells(curve_path_points(&c));
            let base_c: BTreeSet<_> = curve_path_points(&[(0, 0), (2, 10), (8, 10), (10, 0)])
                .into_iter()
                .map(|(x, y)| (x + shift.0, y + shift.1))
                .collect();
            assert_eq!(cp, base_c, "cubic translation {shift:?}");
            let c_mir: BTreeSet<_> = cp.iter().map(|&(x, y)| (q_axis2 - x, y)).collect();
            assert_eq!(cp, c_mir, "cubic mirror {shift:?}");
        }

        // Centripetal Catmull-Rom: direction-independent, keeps every waypoint,
        // safe on coincident waypoints, and does NOT overshoot y < 0 on uneven spacing.
        let uneven = [(0, 5), (1, 5), (10, 0), (11, 0), (16, 5)];
        let spline = curve_path_points(&uneven);
        assert!(
            spline.iter().all(|&(_, y)| y >= 0),
            "centripetal Catmull-Rom overshot y < 0: {spline:?}"
        );
        for wp in uneven {
            assert!(spline.contains(&wp), "missing waypoint {wp:?}");
        }
        let mut rev_uneven = uneven;
        rev_uneven.reverse();
        let mut rev_spline = curve_path_points(&rev_uneven);
        rev_spline.reverse();
        assert_eq!(spline, rev_spline, "catmull-rom reversal");

        let dup_waypoints = [(0, 0), (4, 4), (4, 4), (8, 0), (12, 4)];
        let dup_path = curve_path_points(&dup_waypoints);
        assert!(is_8_connected(&cells(dup_path.clone())));
        for wp in dup_waypoints {
            assert!(dup_path.contains(&wp), "missing dup waypoint {wp:?}");
        }

        // Curve fill has zero top-left bleed outside its closed diagonal loop.
        let diag_loop = [(4, 0), (8, 4), (4, 8), (0, 4)];
        let filled = cells(curve_fill_points(&diag_loop));
        for &(x, y) in &filled {
            assert!(
                (0..=8).contains(&x) && (0..=8).contains(&y),
                "out of loop bbox: ({x},{y})"
            );
            assert!(
                (x - 4).abs() + (y - 4).abs() <= 4,
                "bleed outside diagonal diamond loop at ({x},{y})"
            );
        }
    }

    #[test]
    fn curve_fill_is_polygon_fill_plus_the_closed_outline() {
        let points = [(0, 0), (10, 0), (10, 8), (0, 8)];
        let path = curve_path_points(&points);
        let mut outline: BTreeSet<(i32, i32)> = path.iter().copied().collect();
        for index in 0..path.len() {
            let (x0, y0) = path[index];
            let (x1, y1) = path[(index + 1) % path.len()];
            outline.extend(line_points(x0, y0, x1, y1));
        }
        let mut expected = cells(polygon_fill_points(&path));
        expected.extend(outline);
        assert_eq!(cells(curve_fill_points(&points)), expected);
        let thin = [(0, 0), (10, 1), (20, 0)];
        assert!(!curve_fill_points(&thin).is_empty());
    }

    #[test]
    fn grid_parsing_strips_whitespace_and_maps_marks() {
        assert_eq!(grid_columns(" a b\tc "), vec!['a', 'b', 'c']);
        let legend = BTreeMap::from([("a".to_string(), "F2".to_string())]);
        let parsed = parse_grid_legend(&legend).unwrap();
        assert_eq!(parsed.get(&'a'), Some(&"F2"));
        let rows = vec!["a.-".to_string(), ".a.".to_string()];
        let matrix = parse_grid_rows(&rows, &parsed).unwrap();
        assert_eq!(
            matrix[0],
            vec![GridMark::Paint('a'), GridMark::Skip, GridMark::Clear]
        );
        assert_eq!(
            matrix[1],
            vec![GridMark::Skip, GridMark::Paint('a'), GridMark::Skip]
        );
    }

    #[test]
    fn grid_parsing_rejects_bad_legend_and_rows() {
        for key in [".", "-", " ", "ab", ""] {
            let legend = BTreeMap::from([(key.to_string(), "F2".to_string())]);
            assert!(parse_grid_legend(&legend).is_err(), "{key:?}");
        }
        let legend = BTreeMap::new();
        for (rows, fragment) in [
            (vec![], "不能为空"),
            (vec![" ".to_string()], "0 列"),
            (vec!["aZ".to_string()], "未在 legend 中定义"),
        ] {
            let err = parse_grid_rows(&rows, &legend).unwrap_err();
            assert!(err.contains(fragment), "{rows:?}: {err}");
        }
        let defined = BTreeMap::from([('a', "F2")]);
        let err = parse_grid_rows(&["aa".to_string(), "a".to_string()], &defined).unwrap_err();
        assert!(err.contains("行宽不一致"), "{err}");
    }

    #[test]
    fn circle_and_ellipse_fills_cover_their_axis_extents() {
        let circle = cells(circle_fill_points(0, 0, 9));
        assert!(circle.contains(&(4, 0)) && circle.contains(&(4, 8)));
        assert!(circle.contains(&(0, 4)) && circle.contains(&(8, 4)));
        let ellipse = cells(ellipse_fill_points(0, 0, 9, 5));
        assert!(ellipse.contains(&(4, 0)) && ellipse.contains(&(4, 4)));
        assert!(ellipse.contains(&(0, 2)) && ellipse.contains(&(8, 2)));
    }

    fn outline_of(fill: &BTreeSet<(i32, i32)>) -> BTreeSet<(i32, i32)> {
        fill.iter()
            .copied()
            .filter(|&(x, y)| {
                [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .any(|(dx, dy)| !fill.contains(&(x + dx, y + dy)))
            })
            .collect()
    }

    #[test]
    fn ellipse_grid_properties_transpose_bbox_and_zero_l_corners() {
        for width in 1..=32 {
            for height in 1..=32 {
                let fill = cells(ellipse_fill_points(2, 3, width, height));
                assert_full_bbox(&fill, 2, 3, width, height);
                assert_four_fold(&fill, 2, 3, width, height);
                assert!(is_8_connected(&fill), "{width}x{height}");
                let transposed: BTreeSet<_> = cells(ellipse_fill_points(0, 0, height, width))
                    .into_iter()
                    .map(|(x, y)| (y + 2, x + 3))
                    .collect();
                assert_eq!(fill, transposed, "transpose {width}x{height}");
                let stroke = cells(ellipse_stroke_points(2, 3, width, height));
                assert_eq!(stroke, outline_of(&fill), "outline {width}x{height}");
                assert!(is_8_connected(&stroke), "stroke conn {width}x{height}");
                assert!(
                    !stroke_has_l_corner(&stroke),
                    "L-corner on ellipse {width}x{height}"
                );
            }
        }
        assert_eq!(ellipse_fill_points(0, 0, 7, 7), circle_fill_points(0, 0, 7));
    }

    #[test]
    fn circle_ellipse_and_diamond_strokes_are_the_four_neighbor_outlines() {
        for diameter in 1..=12 {
            let fill = cells(circle_fill_points(0, 0, diameter));
            assert_eq!(
                cells(circle_stroke_points(0, 0, diameter)),
                outline_of(&fill),
                "circle d={diameter}"
            );
        }
        for (w, h) in [(1, 1), (5, 3), (3, 5), (8, 8), (11, 4)] {
            let fill = cells(ellipse_fill_points(0, 0, w, h));
            assert_eq!(
                cells(ellipse_stroke_points(0, 0, w, h)),
                outline_of(&fill),
                "ellipse {w}x{h}"
            );
        }
        for (w, h) in [(1, 1), (3, 3), (4, 2), (5, 6), (2, 9)] {
            let fill = cells(diamond_fill_points(0, 0, w, h));
            assert_eq!(
                cells(diamond_stroke_points(0, 0, w, h)),
                outline_of(&fill),
                "diamond {w}x{h}"
            );
        }
    }

    #[test]
    fn rounded_rect_is_strictly_between_its_rect_and_its_circle() {
        let rect = cells(rect_fill_points(0, 0, 8, 8)).len();
        let rounded = cells(rounded_rect_fill_points(0, 0, 8, 8, 2));
        let circle = cells(circle_fill_points(0, 0, 9)).len();
        assert!(
            circle <= rounded.len() && rounded.len() < rect,
            "{rounded:?}"
        );
        assert!(!rounded.contains(&(0, 0)) && !rounded.contains(&(8, 8)));
        assert_four_fold(&rounded, 0, 0, 9, 9);
        // Radius 4 on a 9x9 box matches circle(9) and fills the centre.
        assert_eq!(
            cells(rounded_rect_fill_points(0, 0, 8, 8, 4)),
            cells(circle_fill_points(0, 0, 9))
        );
    }

    #[test]
    fn polygon_collinear_chains_return_empty() {
        let horizontal = vec![(0, 2), (3, 2), (7, 2)];
        assert!(polygon_fill_points(&horizontal).is_empty());
        let diagonal = vec![(0, 0), (1, 1), (2, 2), (3, 3)];
        assert!(polygon_fill_points(&diagonal).is_empty());
        let steep = vec![(0, 1), (1, 3), (2, 5), (3, 7)];
        assert!(polygon_fill_points(&steep).is_empty());
        let identical = vec![(2, 2), (2, 2), (2, 2)];
        assert!(polygon_fill_points(&identical).is_empty());
    }

    #[test]
    fn curve_sampling_is_direction_independent() {
        let forward = curve_path_points(&[(0, 0), (1, 8), (8, 8), (9, 0)]);
        let mut reversed = curve_path_points(&[(9, 0), (8, 8), (1, 8), (0, 0)]);
        reversed.reverse();
        assert_eq!(forward, reversed);
        let coincident = curve_path_points(&[(0, 0), (0, 0), (4, 4), (4, 4)]);
        assert_eq!(coincident.first(), Some(&(0, 0)));
        assert_eq!(coincident.last(), Some(&(4, 4)));
    }

    #[test]
    fn clipped_large_shapes_allocate_only_visible_cells() {
        let clip = Clip::new(0, 0, 9, 9);
        let big = circle_fill_points_clipped(-1000, -1000, 3000, clip);
        assert_eq!(big.len(), 100);
        assert!(big.iter().all(|&(x, y)| clip.contains(x, y)));
        let big_tri = triangle_fill_points_clipped(-5000, -5000, 10000, -5000, 0, 10000, clip);
        assert_eq!(big_tri.len(), 100);
        assert!(big_tri.iter().all(|&(x, y)| clip.contains(x, y)));
        let big_rr = rounded_rect_fill_points_clipped(-1000, -1000, 2000, 2000, 400, clip);
        assert_eq!(big_rr.len(), 100);
        let polygon = [(0, 0), (20, 0), (20, 20), (0, 20)];
        let clipped = polygon_fill_points_clipped(&polygon, clip);
        assert_eq!(clipped.len(), 100);
        let curve = curve_fill_points_clipped(&[(0, 0), (20, 0), (20, 20), (0, 20)], clip);
        assert!(curve.iter().all(|&(x, y)| clip.contains(x, y)));
        assert!(!curve.is_empty());
    }

    #[test]
    fn triangle_stroke_leaves_the_interior_empty() {
        let fill = cells(triangle_fill_points(0, 0, 10, 0, 5, 10));
        let stroke = cells(triangle_stroke_points(0, 0, 10, 0, 5, 10));
        let interior = cells(vec![(5, 5), (5, 6), (5, 4)]);
        assert!(interior.is_subset(&fill));
        assert!(interior.is_disjoint(&stroke));
    }

    #[test]
    fn rect_fill_and_stroke_counts_are_exact() {
        for (x0, y0, x1, y1) in [(0, 0, 0, 0), (0, 0, 4, 3), (2, 2, 0, 0), (-1, -1, 2, 2)] {
            let fill = cells(rect_fill_points(x0, y0, x1, y1));
            let (left, top, right, bottom) = rect_bounds(x0, y0, x1, y1);
            let w = (right - left + 1) as usize;
            let h = (bottom - top + 1) as usize;
            assert_eq!(fill.len(), w * h, "{x0},{y0}-{x1},{y1}");
            let stroke = cells(rect_stroke_points(x0, y0, x1, y1));
            let expected = if w == 1 || h == 1 {
                w * h
            } else {
                2 * (w + h) - 4
            };
            assert_eq!(stroke.len(), expected);
            assert!(is_hollow(&fill, &stroke));
        }
    }

    #[test]
    fn lines_are_thin_bounded_and_keep_both_endpoints() {
        for &(x0, y0, x1, y1) in &[
            (0, 0, 0, 0),
            (0, 0, 10, 0),
            (0, 0, 0, 10),
            (-4, 2, 6, 9),
            (9, -3, 2, 4),
        ] {
            let cells = cells(line_points(x0, y0, x1, y1));
            let expected = (x1 - x0).abs().max((y1 - y0).abs()) as usize + 1;
            assert_eq!(cells.len(), expected, "{x0},{y0}-{x1},{y1}");
            assert!(cells.contains(&(x0, y0)) && cells.contains(&(x1, y1)));
            for &(x, y) in &cells {
                assert!(x >= x0.min(x1) && x <= x0.max(x1));
                assert!(y >= y0.min(y1) && y <= y0.max(y1));
            }
            assert!(is_8_connected(&cells));
        }
    }

    #[test]
    fn every_small_triangle_fill_and_stroke_is_connected() {
        for x1 in 1..=4 {
            for y2 in 1..=4 {
                let fill = cells(triangle_fill_points(0, 0, x1, 0, 0, y2));
                let stroke = cells(triangle_stroke_points(0, 0, x1, 0, 0, y2));
                assert!(is_8_connected(&fill), "{x1}x{y2}");
                assert!(is_8_connected(&stroke), "{x1}x{y2}");
                assert!(stroke.is_subset(&fill), "{x1}x{y2}");
            }
        }
    }

    #[test]
    fn grid_columns_count_unicode_characters() {
        assert_eq!(grid_columns("猫 狗\t鸟"), vec!['猫', '狗', '鸟']);
        assert_eq!(grid_columns("  a b  "), vec!['a', 'b']);
        assert_eq!(grid_columns(""), Vec::<char>::new());
        let legend = BTreeMap::from([('猫', "F2")]);
        let rows = vec!["猫 猫".to_string(), ". 猫".to_string()];
        let marks = parse_grid_rows(&rows, &legend).unwrap();
        assert_eq!(marks[0], vec![GridMark::Paint('猫'), GridMark::Paint('猫')]);
        assert_eq!(marks[1], vec![GridMark::Skip, GridMark::Paint('猫')]);
    }

    #[test]
    fn ellipse_fill_and_stroke_cover_the_axis_extents() {
        for (w, h) in [(1, 1), (5, 3), (3, 5), (8, 8)] {
            let fill = cells(ellipse_fill_points(0, 0, w, h));
            let stroke = cells(ellipse_stroke_points(0, 0, w, h));
            for (x, y) in fill.iter() {
                assert!((0..w).contains(x) && (0..h).contains(y), "{w}x{h}");
            }
            assert!(stroke.is_subset(&fill));
            assert!(
                fill.iter().filter(|(_, y)| *y == 0).count() > 0,
                "{w}x{h} has no top row"
            );
        }
    }

    #[test]
    fn square_ellipses_equal_circles_for_many_sizes() {
        for diameter in 1..=20 {
            assert_eq!(
                ellipse_fill_points(1, 2, diameter, diameter),
                circle_fill_points(1, 2, diameter),
                "d={diameter}"
            );
            assert_eq!(
                ellipse_stroke_points(1, 2, diameter, diameter),
                circle_stroke_points(1, 2, diameter),
                "d={diameter}"
            );
        }
    }

    #[test]
    fn triangle_strokes_stay_inside_their_fills() {
        for x1 in 1..=6 {
            for y1 in 1..=4 {
                for y2 in 1..=6 {
                    let fill = cells(triangle_fill_points(0, 0, x1, y1, 2, y2));
                    let stroke = cells(triangle_stroke_points(0, 0, x1, y1, 2, y2));
                    assert!(stroke.is_subset(&fill), "{x1},{y1},{y2}");
                    assert!(is_8_connected(&stroke), "{x1},{y1},{y2}");
                }
            }
        }
    }
}
