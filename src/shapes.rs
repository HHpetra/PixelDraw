//! Rasterize pixel-art primitives to center-line / interior points.
//! Coordinates are signed so thick brushes can expand past the origin;
//! the canvas clips when stamping.

use std::collections::BTreeMap;

use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Integer Bresenham line. Same endpoints always cover the same pixels,
/// regardless of draw direction (A→B equals reversed B→A).
pub fn line_points(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    // Canonicalize start/end so tie-breaking does not depend on call order.
    let reverse = (x1, y1) < (x0, y0);
    let (ax, ay, bx, by) = if reverse {
        (x1, y1, x0, y0)
    } else {
        (x0, y0, x1, y1)
    };
    let mut points = Vec::new();
    let mut x = ax;
    let mut y = ay;
    let dx = (bx - ax).abs();
    let dy = -(by - ay).abs();
    let sx = if ax < bx { 1 } else { -1 };
    let sy = if ay < by { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        points.push((x, y));
        if x == bx && y == by {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
    if reverse {
        points.reverse();
    }
    points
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

/// 1px boundary of a filled cell set (cells with a 4-neighbor outside).
/// Used so shape strokes stay hollow, thin, and consistent with their fill.
fn outline_cells(fill: &[(i32, i32)]) -> Vec<(i32, i32)> {
    use std::collections::HashSet;
    let set: HashSet<(i32, i32)> = fill.iter().copied().collect();
    fill.iter()
        .copied()
        .filter(|&(x, y)| {
            !set.contains(&(x + 1, y))
                || !set.contains(&(x - 1, y))
                || !set.contains(&(x, y + 1))
                || !set.contains(&(x, y - 1))
        })
        .collect()
}

/// Inclusive columns of one ellipse row.
///
/// `max_dx2` is the greatest squared doubled-offset allowed on this row.
/// Cell centers sit on odd or even doubled coordinates (same parity as
/// `1 - width`), so the span is every column whose center satisfies
/// `|dx|² <= max_dx2`, with no second rounding rule.
fn column_span(width: i64, max_dx2: i64) -> Option<(i64, i64)> {
    let max_dx = i64::try_from((max_dx2.max(0) as u64).isqrt()).expect("half-width fits i64");
    offset_span(width, max_dx)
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

/// Per-row spans of a top-left anchored ellipse, in absolute coordinates.
struct EllipseRaster {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
    w2: i64,
    h2: i64,
}

impl EllipseRaster {
    fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        let width = i64::from(width);
        let height = i64::from(height);
        Self {
            x: i64::from(x),
            y: i64::from(y),
            width,
            height,
            w2: width * width,
            h2: height * height,
        }
    }

    /// Inclusive absolute rows the ellipse occupies.
    fn rows(&self) -> (i64, i64) {
        (self.y, self.y + self.height - 1)
    }

    /// Inclusive absolute column span of the fill on row `py`.
    fn span(&self, py: i64) -> Option<(i64, i64)> {
        let row = py - self.y;
        if row < 0 || row >= self.height {
            return None;
        }
        let dy = 2 * row + 1 - self.height;
        let dy2 = dy * dy;
        debug_assert!(dy2 < self.h2, "row outside the ellipse");
        let max_dx2 = self.w2 * (self.h2 - dy2) / self.h2;
        let (col_min, col_max) = column_span(self.width, max_dx2)?;
        Some((self.x + col_min, self.x + col_max))
    }
}

/// Inclusive columns whose doubled center offset `|2*col + 1 - width|` is at
/// most `max_dx`.
///
/// A direct offset bound (not a squared one): `col` runs over
/// `ceil((width - 1 - max_dx) / 2)` ..= `floor((width - 1 + max_dx) / 2)`, so
/// the parity of the cell centers falls out of the rounding instead of a
/// second rule.
fn offset_span(width: i64, max_dx: i64) -> Option<(i64, i64)> {
    // ceil((width - 1 - max_dx) / 2).
    let span_start = width - 1 - max_dx;
    let col_min = (if span_start >= 0 {
        (span_start + 1) / 2
    } else {
        span_start / 2
    })
    .max(0);
    let col_max = ((width - 1 + max_dx) / 2).min(width - 1);
    (col_min <= col_max).then_some((col_min, col_max))
}

/// Per-row spans of a top-left anchored pixel diamond, in absolute coordinates.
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
    /// A cell's doubled center offsets are `dx2 = |2*(gx-x)+1-w|` and
    /// `dy2 = |2*(gy-y)+1-h|`, and the cell is filled when
    /// `dx2*h + dy2*w <= w*h`. On one row `dy2` is fixed, so the rule solves to
    /// `dx2 <= w*(h-dy2)/h` (floored) and [`offset_span`] turns that offset
    /// bound into the inclusive column interval. `h - dy2` is always `>= 1`;
    /// when the floored bound is `0` and the row has no cell center on the
    /// axis (even width), the row is empty — exactly what the rule says.
    fn span(&self, py: i64) -> Option<(i64, i64)> {
        let row = py - self.y;
        if row < 0 || row >= self.height {
            return None;
        }
        let dy2 = (2 * row + 1 - self.height).abs();
        let max_dx = self.width * (self.height - dy2) / self.height;
        let (col_min, col_max) = offset_span(self.width, max_dx)?;
        Some((self.x + col_min, self.x + col_max))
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

/// 1-cell outline of `circle_fill_points`. Same predicate, so the stroke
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
    let raster = EllipseRaster::new(x, y, width, height);
    outline_spans(raster.rows(), clip, |py| raster.span(py))
}

fn edge(ax: i32, ay: i32, bx: i32, by: i32, px: i32, py: i32) -> i64 {
    (bx as i64 - ax as i64) * (py as i64 - ay as i64)
        - (by as i64 - ay as i64) * (px as i64 - ax as i64)
}

pub fn triangle_stroke_points(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
) -> Vec<(i32, i32)> {
    // Degenerate (collinear) triangles have no interior — the three edges
    // already form a thin polyline. Otherwise contour the fill so the ring
    // always sits on the same boundary as `triangle_fill_points` (Bresenham
    // edges can fall outside the barycentric fill on acute/flat triangles).
    if edge(x0, y0, x1, y1, x2, y2) == 0 {
        return collinear_triangle_edges(x0, y0, x1, y1, x2, y2);
    }
    outline_cells(&triangle_fill_points(x0, y0, x1, y1, x2, y2))
}

fn collinear_triangle_edges(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
) -> Vec<(i32, i32)> {
    let mut points = line_points(x0, y0, x1, y1);
    points.extend(line_points(x1, y1, x2, y2));
    points.extend(line_points(x2, y2, x0, y0));
    points
}

pub fn triangle_fill_points(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
) -> Vec<(i32, i32)> {
    let area = edge(x0, y0, x1, y1, x2, y2);
    if area == 0 {
        return collinear_triangle_edges(x0, y0, x1, y1, x2, y2);
    }
    // Center-in barycentric pixels alone leave thin triangles as disconnected
    // islands (a sharp tip can sit two steps away from the rest). The stroke
    // is the outline of this fill, so those islands become gaps. Span each
    // row from the leftmost to the rightmost pixel of the barycentric set
    // and the three Bresenham edges — edges cover every y, and the span
    // closes the islands without leaving the vertex bounding box.
    let left = x0.min(x1).min(x2);
    let right = x0.max(x1).max(x2);
    let top = y0.min(y1).min(y2);
    let bottom = y0.max(y1).max(y2);
    let rows = (bottom - top + 1) as usize;
    let mut min_x = vec![i32::MAX; rows];
    let mut max_x = vec![i32::MIN; rows];
    let mut cover = |x: i32, y: i32| {
        let i = (y - top) as usize;
        min_x[i] = min_x[i].min(x);
        max_x[i] = max_x[i].max(x);
    };
    for y in top..=bottom {
        for x in left..=right {
            let w0 = edge(x1, y1, x2, y2, x, y);
            let w1 = edge(x2, y2, x0, y0, x, y);
            let w2 = edge(x0, y0, x1, y1, x, y);
            let same_sign = (w0 >= 0 && w1 >= 0 && w2 >= 0) || (w0 <= 0 && w1 <= 0 && w2 <= 0);
            if same_sign {
                cover(x, y);
            }
        }
    }
    for (x, y) in line_points(x0, y0, x1, y1)
        .into_iter()
        .chain(line_points(x1, y1, x2, y2))
        .chain(line_points(x2, y2, x0, y0))
    {
        cover(x, y);
    }
    let mut points = Vec::new();
    for (i, y) in (top..=bottom).enumerate() {
        for x in min_x[i]..=max_x[i] {
            points.push((x, y));
        }
    }
    points
}

/// Filled cells of an arbitrary polygon under the even-odd rule.
///
/// A cell belongs to the fill when the closed polyline
/// `p[0] → p[1] → … → p[n-1] → p[0]` crosses the horizontal line through its
/// center `(gx + 0.5, gy + 0.5)` an odd number of times — or when that center
/// lands exactly on the boundary, the same inclusive convention as the pixel
/// circle / ellipse / diamond `<=` predicate, so single-cell corners and
/// extremely narrow strips never drop a cell.
///
/// Everything is exact doubled-integer arithmetic: vertices double to even
/// coordinates and a scanline sits at the odd `2*gy + 1`, so a scanline never
/// hits a vertex, a horizontal edge never crosses anything and a duplicate
/// vertex contributes a zero-length edge that vanishes. Each crossing is the
/// exact rational `num / den` of its edge with the scanline, so a center on an
/// edge is compared exactly instead of being rounded one way or the other.
/// The closing edge is edge `n-1 → 0`, counted by exactly the same rule as
/// every other edge.
///
/// Degenerate (zero-area / collinear) polygons fall out of the same rule with
/// no special case: usually empty, but a chain that runs exactly through cell
/// centers keeps those cells.
///
/// The canvas always clips; the unclipped form is also used to tell a
/// degenerate zero-area ring apart from a fill the canvas clipped away.
pub fn polygon_fill_points(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    polygon_fill_points_inner(points, None)
}

/// `polygon_fill_points` restricted to `clip`; no clipped-away cell is allocated.
pub fn polygon_fill_points_clipped(points: &[(i32, i32)], clip: Clip) -> Vec<(i32, i32)> {
    polygon_fill_points_inner(points, Some(clip))
}

fn polygon_fill_points_inner(points: &[(i32, i32)], clip: Option<Clip>) -> Vec<(i32, i32)> {
    if points.len() < 2 {
        return Vec::new();
    }
    // The fill stays inside the vertices' bounding box (convex hull), and cell
    // centers sit at `gy + 0.5`, so only rows `top ..= bottom - 1` can hold one.
    let mut top = i64::from(points[0].1);
    let mut bottom = top;
    for &(_, y) in points {
        let y = i64::from(y);
        top = top.min(y);
        bottom = bottom.max(y);
    }
    let (first, last) = match clip {
        Some(clip) => match clip.rows(top, bottom - 1) {
            Some(rows) => rows,
            None => return Vec::new(),
        },
        None => (top, bottom - 1),
    };
    let doubled: Vec<(i64, i64)> = points
        .iter()
        .map(|&(x, y)| (2 * i64::from(x), 2 * i64::from(y)))
        .collect();
    let mut crossings: Vec<(i64, i64)> = Vec::with_capacity(points.len());
    let mut spans: Vec<(i64, i64)> = Vec::new();
    let mut out = Vec::new();
    for gy in first..=last {
        let scan = 2 * gy + 1;
        crossings.clear();
        for index in 0..doubled.len() {
            let (x0, y0) = doubled[index];
            let (x1, y1) = doubled[(index + 1) % doubled.len()];
            if y0 == y1 {
                continue;
            }
            // Half-open in `y` with the strict form: `scan` is odd and the
            // endpoints are even, so equality is impossible and each shared
            // vertex is counted by exactly one of its two edges.
            if (y0 < scan && scan < y1) || (y1 < scan && scan < y0) {
                let mut num = x0 * (y1 - y0) + (x1 - x0) * (scan - y0);
                let mut den = y1 - y0;
                if den < 0 {
                    num = -num;
                    den = -den;
                }
                crossings.push((num, den));
            }
        }
        crossings.sort_unstable_by(|a, b| (a.0 * b.1).cmp(&(b.0 * a.1)));
        spans.clear();
        for pair in crossings.as_chunks::<2>().0 {
            let (lo_num, lo_den) = pair[0];
            let (hi_num, hi_den) = pair[1];
            // Centers `2*gx + 1` inside `[lo, hi]` with both ends inclusive:
            // `gx >= ceil((lo - 1) / 2)` and `gx <= floor((hi - 1) / 2)`, where
            // `lo = lo_num / lo_den` and `hi = hi_num / hi_den` are the exact
            // doubled crossing coordinates.
            let lo = ceil_div(lo_num - lo_den, 2 * lo_den);
            let hi = floor_div(hi_num - hi_den, 2 * hi_den);
            if lo > hi {
                continue;
            }
            match spans.last_mut() {
                // Coincident crossings can hand the shared boundary cell to two
                // spans; merge so every cell is emitted once.
                Some(last) if lo <= last.1 + 1 => last.1 = last.1.max(hi),
                _ => spans.push((lo, hi)),
            }
        }
        for &(lo, hi) in &spans {
            let (lo, hi) = match clip {
                Some(clip) => match clip.cols(lo, hi) {
                    Some(cols) => cols,
                    None => continue,
                },
                None => (lo, hi),
            };
            let gy = i32::try_from(gy).expect("row fits i32");
            for x in lo..=hi {
                out.push((i32::try_from(x).expect("column fits i32"), gy));
            }
        }
    }
    out
}

/// `ceil(value / divisor)` for a positive divisor.
fn ceil_div(value: i64, divisor: i64) -> i64 {
    debug_assert!(divisor > 0);
    value.div_euclid(divisor) + i64::from(value.rem_euclid(divisor) != 0)
}

/// `floor(value / divisor)` for a positive divisor.
fn floor_div(value: i64, divisor: i64) -> i64 {
    debug_assert!(divisor > 0);
    value.div_euclid(divisor)
}

/// Closed vertex-to-vertex stroke of an arbitrary polygon.
///
/// Every `(points[i], points[(i + 1) % n])` pair — the closing edge included —
/// is drawn with the symmetric [`line_points`] Bresenham, so the ring has no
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

/// Filled pixel ellipse anchored at the top-left `(x, y)`.
///
/// A cell `(i, j)` is inside when its center `(i+0.5, j+0.5)` lies in the
/// ellipse centered at `(x + width/2, y + height/2)` with half-axes
/// `width/2` and `height/2`. In doubled integers that is
/// `dx = 2*(i-x)+1-width`, `dy = 2*(j-y)+1-height`, and
/// `dx² * height² + dy² * width² <= width² * height²`.
///
/// Each row takes one half-width from that inequality
/// (`dx² <= width² * (height² - dy²) / height²`, floored). There is no
/// half-pixel cover test, no analytic `+1`, and no transpose clamp: the
/// predicate is symmetric, so a circle is its own transpose and swapping
/// `width` with `height` swaps the cells.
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
    let raster = EllipseRaster::new(x, y, width, height);
    fill_spans(raster.rows(), clip, |py| raster.span(py))
}

/// Filled pixel diamond inside the top-left anchored bounding box
/// `[x, x + width) × [y, y + height)`.
///
/// A cell `(gx, gy)` is inside when its center satisfies the diamond rule over
/// the box: with the doubled center offsets `dx2 = |2*(gx-x)+1-width|` and
/// `dy2 = |2*(gy-y)+1-height|`, the cell is filled when
/// `dx2 * height + dy2 * width <= width * height`. There is no coverage test
/// and no second rule, so odd and even sides are both supported and the fill
/// is strictly symmetric left/right and up/down. `width` and `height` must be
/// >= 1. Callers clamp values above 512.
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

/// 1-cell outline of `diamond_fill_points`. Same predicate as circle and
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
/// plain rectangle. The middle cross (every row `top + radius ..= bottom -
/// radius` and every column `left + radius ..= right - radius`) is filled
/// outright; each `radius × radius` corner keeps exactly the cells of the
/// pixel circle of diameter `2 * radius` anchored at that corner, and the
/// three other corners mirror that quadrant. Mirroring is what makes the fill
/// strictly symmetric left-right and up-down, and every row stays one
/// contiguous span — the fill is row-convex exactly like the circle / ellipse /
/// diamond, so [`fill_spans`] and [`outline_spans`] apply unchanged.
struct RoundedRectRaster {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
    radius: i64,
    /// The corner pixel circle: diameter `2 * radius`, anchored top-left.
    corner: EllipseRaster,
}

impl RoundedRectRaster {
    fn new(x0: i32, y0: i32, x1: i32, y1: i32, radius: u32) -> Self {
        let (left, top, right, bottom) = rect_bounds(x0, y0, x1, y1);
        let width = i64::from(right) - i64::from(left) + 1;
        let height = i64::from(bottom) - i64::from(top) + 1;
        let radius = i64::from(radius).min(width.min(height) / 2);
        let diameter = i32::try_from(2 * radius).expect("clamped radius fits i32");
        Self {
            left: i64::from(left),
            top: i64::from(top),
            right: i64::from(right),
            bottom: i64::from(bottom),
            radius,
            corner: EllipseRaster::new(left, top, diameter, diameter),
        }
    }

    /// Inclusive absolute rows the rounded rectangle occupies.
    fn rows(&self) -> (i64, i64) {
        (self.top, self.bottom)
    }

    /// Inclusive absolute column span of the fill on row `py`.
    ///
    /// Rows of the middle cross span the whole box. A corner row takes its
    /// inset from the top-left corner circle's span on the matching top row —
    /// the bottom band mirrors the top band row for row, and the mirrored
    /// right quadrant cuts the same inset off the right side. With
    /// `radius == 0` every row is a middle row, so the shape is the plain
    /// rectangle.
    fn span(&self, py: i64) -> Option<(i64, i64)> {
        if py < self.top || py > self.bottom {
            return None;
        }
        let mid_first = self.top + self.radius;
        let mid_last = self.bottom - self.radius;
        if (mid_first..=mid_last).contains(&py) {
            return Some((self.left, self.right));
        }
        let row = if py < mid_first {
            py
        } else {
            self.top + self.bottom - py
        };
        // The corner circle of diameter `2 * radius` spans every one of its
        // rows, so a `None` can only mean the quadrant keeps nothing and the
        // row degenerates to the plain cross band.
        let inset = self
            .corner
            .span(row)
            .map(|(lo, _)| (lo - self.left).max(0))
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
/// each corner with the pixel circle of diameter `2 * radius` (the cell-center
/// rule of [`circle_fill_points`]), so the fill is strictly symmetric
/// left-right and up-down.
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
    let raster = RoundedRectRaster::new(x0, y0, x1, y1, radius);
    fill_spans(raster.rows(), clip, |py| raster.span(py))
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
    let raster = RoundedRectRaster::new(x0, y0, x1, y1, radius);
    outline_spans(raster.rows(), clip, |py| raster.span(py))
}

/// Manhattan distance between two integer points, in a width that cannot
/// overflow when the endpoints sit at opposite `i32` extremes.
fn manhattan(a: (i32, i32), b: (i32, i32)) -> i64 {
    (i64::from(b.0) - i64::from(a.0)).abs() + (i64::from(b.1) - i64::from(a.1)).abs()
}

/// Connect sampled curve positions with Bresenham lines so short segments stay gap-free.
///
/// Consecutive samples that round to the same cell collapse, and each
/// connection skips its first point because the previous connection (or the
/// very first sample) already emitted it. The result therefore has no
/// consecutive duplicate coordinates while keeping the first and last samples
/// (the curve endpoints) and an 8-connected, gap-free path.
fn chain_samples(samples: &[(f64, f64)]) -> Vec<(i32, i32)> {
    let mut points = Vec::new();
    let Some(&(fx, fy)) = samples.first() else {
        return points;
    };
    let mut prev = (fx.round() as i32, fy.round() as i32);
    points.push(prev);
    for &(fx, fy) in &samples[1..] {
        let next = (fx.round() as i32, fy.round() as i32);
        if next != prev {
            points.extend(
                line_points(prev.0, prev.1, next.0, next.1)
                    .into_iter()
                    .skip(1),
            );
            prev = next;
        }
    }
    points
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

/// Sampling steps for one uniform Catmull-Rom segment `p1 -> p2`.
///
/// The chord `p1..p2` alone is blind to the tangents, so two coincident
/// waypoints with distant neighbors used to collapse to the floor. Uniform
/// Catmull-Rom has half-tangents `(p2 - p0) / 2` at `p1` and `(p3 - p1) / 2` at
/// `p2`; adding their two Manhattan lengths keeps the segment smooth, while the
/// 512 cap bounds what one segment may allocate.
fn catmull_rom_segment_steps(
    p0: (i32, i32),
    p1: (i32, i32),
    p2: (i32, i32),
    p3: (i32, i32),
) -> usize {
    let chord = manhattan(p1, p2);
    let tangents = (manhattan(p0, p2) + manhattan(p1, p3)) / 2;
    ((chord + tangents) * 4).clamp(4, 512) as usize
}

/// Quadratic Bezier (P0, control, P1). Always includes both endpoints.
pub fn quadratic_bezier_points(
    x0: i32,
    y0: i32,
    cx: i32,
    cy: i32,
    x1: i32,
    y1: i32,
) -> Vec<(i32, i32)> {
    let steps = quadratic_bezier_steps((x0, y0), (cx, cy), (x1, y1));
    let (x0, y0, cx, cy, x1, y1) = (
        x0 as f64, y0 as f64, cx as f64, cy as f64, x1 as f64, y1 as f64,
    );
    let mut samples = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let u = 1.0 - t;
        let x = u * u * x0 + 2.0 * u * t * cx + t * t * x1;
        let y = u * u * y0 + 2.0 * u * t * cy + t * t * y1;
        samples.push((x, y));
    }
    chain_samples(&samples)
}

/// Cubic Bezier (P0, C1, C2, P1). Always includes both endpoints.
pub fn cubic_bezier_points(
    p0: (i32, i32),
    c1: (i32, i32),
    c2: (i32, i32),
    p1: (i32, i32),
) -> Vec<(i32, i32)> {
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
        let u = 1.0 - t;
        let uu = u * u;
        let tt = t * t;
        let x = uu * u * x0 + 3.0 * uu * t * cx1 + 3.0 * u * tt * cx2 + tt * t * x1;
        let y = uu * u * y0 + 3.0 * uu * t * cy1 + 3.0 * u * tt * cy2 + tt * t * y1;
        samples.push((x, y));
    }
    chain_samples(&samples)
}

/// Catmull-Rom curve through all waypoints (endpoints included).
/// Two points collapse to a straight line.
pub fn catmull_rom_points(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    match points.len() {
        0 => Vec::new(),
        1 => vec![points[0]],
        2 => line_points(points[0].0, points[0].1, points[1].0, points[1].1),
        n => {
            let mut samples: Vec<(f64, f64)> = Vec::new();
            for i in 0..n - 1 {
                let p0 = points[i.saturating_sub(1)];
                let p1 = points[i];
                let p2 = points[i + 1];
                let p3 = points[(i + 2).min(n - 1)];
                let (x0, y0) = (p0.0 as f64, p0.1 as f64);
                let (x1, y1) = (p1.0 as f64, p1.1 as f64);
                let (x2, y2) = (p2.0 as f64, p2.1 as f64);
                let (x3, y3) = (p3.0 as f64, p3.1 as f64);
                let steps = catmull_rom_segment_steps(p0, p1, p2, p3);
                for step in 0..steps {
                    let t = step as f64 / steps as f64;
                    let t2 = t * t;
                    let t3 = t2 * t;
                    // Uniform Catmull-Rom, equivalent to a cubic Bezier of the segment.
                    let x = 0.5
                        * ((2.0 * x1)
                            + (-x0 + x2) * t
                            + (2.0 * x0 - 5.0 * x1 + 4.0 * x2 - x3) * t2
                            + (-x0 + 3.0 * x1 - 3.0 * x2 + x3) * t3);
                    let y = 0.5
                        * ((2.0 * y1)
                            + (-y0 + y2) * t
                            + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
                            + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3);
                    samples.push((x, y));
                }
            }
            let last = points[n - 1];
            samples.push((last.0 as f64, last.1 as f64));
            chain_samples(&samples)
        }
    }
}

/// Rasterized polyline of a `curve` path, by the shared curve semantics:
/// 2 points draw a line, 3 points a quadratic Bezier (the middle point is the
/// control point), 4 points a cubic Bezier (the middle two are the control
/// points) and 5+ points a Catmull-Rom spline through every waypoint. The
/// chained samples form one 8-connected, gap-free path whose first and last
/// cells are the two path endpoints.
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
/// [`curve_path_points`] closed head-to-tail, filled with the polygon
/// even-odd cell-center scanline, then unioned with every cell the closed
/// sampled outline runs through — the polyline cells plus the closing edge's
/// Bresenham cells. That union is the deliberate difference from the plain
/// polygon fill: an extremely thin petal or tip can lose its whole row to the
/// cell-center rule and would otherwise vanish.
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
    // Bresenham — re-stroking every adjacent segment would allocate one Vec per
    // sample and duplicate the path cells.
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

    fn bresenham(x0: i32, y0: i32, x1: i32, y1: i32) -> BTreeSet<(i32, i32)> {
        let (mut x, mut y) = (x0, y0);
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut out = BTreeSet::new();
        loop {
            out.insert((x, y));
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
        out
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
    fn line_is_bresenham_in_every_direction() {
        for &(x0, y0, x1, y1) in &[
            (0, 0, 9, 0),
            (0, 0, 0, 9),
            (0, 0, 9, 4),
            (0, 9, 9, 0),
            (-3, -2, 7, 8),
            (5, 5, 5, 5),
        ] {
            let expected = bresenham(x0, y0, x1, y1);
            let painted = cells(line_points(x0, y0, x1, y1));
            assert_eq!(painted, expected, "({x0},{y0})-({x1},{y1})");
            assert_eq!(painted, cells(line_points(x1, y1, x0, y0)));
            assert!(is_8_connected(&painted));
        }
        assert_eq!(line_points(0, 0, 0, 0), vec![(0, 0)]);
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
    fn circle_small_sizes_and_cell_center_rule() {
        assert_eq!(cells(circle_fill_points(0, 0, 1)), cells(vec![(0, 0)]));
        let two = cells(circle_fill_points(0, 0, 2));
        assert_eq!(two, cells(vec![(0, 0), (1, 0), (0, 1), (1, 1)]));
        for diameter in 1..=12 {
            let fill = cells(circle_fill_points(4, 4, diameter));
            assert_four_fold(&fill, 4, 4, diameter, diameter);
            assert!(is_8_connected(&fill));
            let stroke = cells(circle_stroke_points(4, 4, diameter));
            assert!(is_hollow(&fill, &stroke), "d={diameter}");
            assert!(is_8_connected(&stroke));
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
        let flat = cells(ellipse_fill_points(0, 0, 9, 2));
        assert!(flat.len() < 18, "a flat ellipse is not a rectangle");
        let tall = cells(ellipse_fill_points(0, 0, 2, 9));
        assert_eq!(tall.len(), flat.len());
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
    fn diamond_matches_cell_center_oracle_in_both_parities() {
        for width in 1..=10 {
            for height in 1..=10 {
                let fill = cells(diamond_fill_points(2, 3, width, height));
                let mut expected = BTreeSet::new();
                for gy in 3..3 + height {
                    for gx in 2..2 + width {
                        let dx2 = (2 * (gx - 2) + 1 - width).abs();
                        let dy2 = (2 * (gy - 3) + 1 - height).abs();
                        if dx2 * height + dy2 * width <= width * height {
                            expected.insert((gx, gy));
                        }
                    }
                }
                assert_eq!(fill, expected, "{width}x{height}");
                assert_four_fold(&fill, 2, 3, width, height);
                let stroke = cells(diamond_stroke_points(2, 3, width, height));
                assert!(is_hollow(&fill, &stroke), "{width}x{height}");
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
    fn polygon_fill_is_the_even_odd_cell_center_scanline() {
        let square = vec![(1, 1), (4, 1), (4, 3), (1, 3)];
        // Cell centers strictly inside the polygon: rows 1..=2, columns 1..=3.
        assert_eq!(
            cells(polygon_fill_points(&square)),
            cells(rect_fill_points(1, 1, 3, 2))
        );

        let triangle = [(0, 0), (8, 0), (4, 8)];
        let fill = cells(polygon_fill_points(&triangle));
        for inside in [(4, 0), (4, 3), (4, 6)] {
            assert!(fill.contains(&inside), "{inside:?}");
        }
        for outside in [(0, 8), (8, 8), (0, 7), (8, 7)] {
            assert!(!fill.contains(&outside), "{outside:?}");
        }

        // An L-shaped polygon is the union of its two rectangular arms.
        let l_shape = [(0, 0), (3, 0), (3, 3), (6, 3), (6, 6), (0, 6)];
        let mut expected = cells(rect_fill_points(0, 0, 2, 5));
        expected.extend(cells(rect_fill_points(3, 3, 5, 5)));
        assert_eq!(cells(polygon_fill_points(&l_shape)), expected);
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
            assert!(bresenham(x0, y0, x1, y1).is_subset(&stroke));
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
        let plain = cells(rect_fill_points(0, 0, 8, 8));
        let rounded = cells(rounded_rect_fill_points(0, 0, 8, 8, 2));
        assert!(!rounded.contains(&(0, 0)));
        assert!(rounded.contains(&(4, 4)));
        assert!(rounded.is_subset(&plain));
        assert_four_fold(&rounded, 0, 0, 9, 9);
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
    fn curve_fill_is_polygon_fill_plus_the_closed_outline() {
        let points = [(0, 0), (10, 0), (10, 8), (0, 8)];
        let path = curve_path_points(&points);
        let mut outline: BTreeSet<(i32, i32)> = path.iter().copied().collect();
        for index in 0..path.len() {
            let (x0, y0) = path[index];
            let (x1, y1) = path[(index + 1) % path.len()];
            outline.extend(bresenham(x0, y0, x1, y1));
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

    fn ellipse_oracle(x: i32, y: i32, width: i32, height: i32) -> BTreeSet<(i32, i32)> {
        let (w, h) = (i64::from(width), i64::from(height));
        let mut cells = BTreeSet::new();
        for gy in y..y + height {
            for gx in x..x + width {
                let dx2 = (2 * i64::from(gx - x) + 1 - w).abs();
                let dy2 = (2 * i64::from(gy - y) + 1 - h).abs();
                if dx2 * dx2 * h * h <= w * w * (h * h - dy2 * dy2) {
                    cells.insert((gx, gy));
                }
            }
        }
        cells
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
    fn ellipse_matches_the_exact_cell_center_oracle() {
        for width in 1..=12 {
            for height in 1..=12 {
                assert_eq!(
                    cells(ellipse_fill_points(2, 3, width, height)),
                    ellipse_oracle(2, 3, width, height),
                    "{width}x{height}"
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
        // Radius 4 on a 9x9 box clamps to 4 and still fills the centre.
        assert!(cells(rounded_rect_fill_points(0, 0, 8, 8, 4)).contains(&(4, 4)));
    }

    #[test]
    fn polygon_degenerate_chains_keep_only_their_cell_centers() {
        // A chain running exactly through cell centers keeps those cells.
        let centers: Vec<(i32, i32)> = vec![(0, 0), (1, 1), (2, 2), (3, 3)];
        assert!(!polygon_fill_points(&centers).is_empty());
        // The same chain one cell off the centers encloses zero area.
        let off = vec![(0, 1), (1, 3), (2, 5), (3, 7)];
        assert!(polygon_fill_points(&off).is_empty());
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
