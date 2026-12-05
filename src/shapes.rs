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
    use std::collections::HashSet;

    fn sorted(mut points: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
        points.sort_unstable();
        points.dedup();
        points
    }

    fn unique(points: &[(i32, i32)]) -> HashSet<(i32, i32)> {
        points.iter().copied().collect()
    }

    /// Cells covered by exactly one of the two trajectories.
    ///
    /// Reversing a Bezier is the same curve walked backward, but the
    /// floating-point terms are summed in the opposite order, so a sample
    /// sitting exactly on a half-cell can round differently. The two rasters
    /// may therefore differ by a cell or two even when sampling is symmetric.
    fn cell_difference(a: &[(i32, i32)], b: &[(i32, i32)]) -> usize {
        let a = unique(a);
        let b = unique(b);
        a.symmetric_difference(&b).count()
    }

    /// Cells whose centers lie inside the top-left-anchored ellipse.
    /// Independent of the row half-width formula used by the rasterizer.
    fn oracle_ellipse(x: i32, y: i32, width: i32, height: i32) -> HashSet<(i32, i32)> {
        let w = i64::from(width);
        let h = i64::from(height);
        let limit = w * w * h * h;
        let mut cells = HashSet::new();
        for row in 0..height {
            for col in 0..width {
                let dx = 2 * i64::from(col) + 1 - w;
                let dy = 2 * i64::from(row) + 1 - h;
                if dx * dx * h * h + dy * dy * w * w <= limit {
                    cells.insert((x + col, y + row));
                }
            }
        }
        cells
    }

    fn row_width(fill: &HashSet<(i32, i32)>, y: i32, x0: i32, width: i32) -> i32 {
        (x0..x0 + width).filter(|&x| fill.contains(&(x, y))).count() as i32
    }

    /// Cells of the top row whose centers satisfy the circle predicate.
    fn true_top_chord(diameter: i32) -> i32 {
        let d = i64::from(diameter);
        (0..d)
            .filter(|&col| {
                let dx = 2 * col + 1 - d;
                let dy = 1 - d;
                dx * dx + dy * dy <= d * d
            })
            .count() as i32
    }

    #[test]
    fn line_is_bresenham() {
        assert_eq!(
            line_points(0, 0, 3, 0),
            vec![(0, 0), (1, 0), (2, 0), (3, 0)]
        );
        assert_eq!(line_points(0, 0, 0, 2), vec![(0, 0), (0, 1), (0, 2)]);
        assert_eq!(line_points(1, 1, 1, 1), vec![(1, 1)]);
        let diag = line_points(0, 0, 2, 2);
        assert_eq!(diag, vec![(0, 0), (1, 1), (2, 2)]);
    }

    #[test]
    fn rect_normalizes_corners() {
        assert_eq!(rect_bounds(3, 4, 1, 2), (1, 2, 3, 4));
        assert_eq!(rect_fill_points(1, 1, 1, 1), vec![(1, 1)]);
        let stroke = sorted(rect_stroke_points(0, 0, 2, 2));
        assert_eq!(
            stroke,
            sorted(vec![
                (0, 0),
                (1, 0),
                (2, 0),
                (0, 1),
                (2, 1),
                (0, 2),
                (1, 2),
                (2, 2)
            ])
        );
    }

    fn widths_top_to_bottom(fill: &HashSet<(i32, i32)>, size: i32) -> Vec<i32> {
        (0..size).map(|y| row_width(fill, y, 0, size)).collect()
    }

    /// Row widths from the equator toward the top, inclusive.
    fn widths_equator_to_top(fill: &HashSet<(i32, i32)>, diameter: i32) -> Vec<i32> {
        let equator = if diameter % 2 == 0 {
            diameter / 2 - 1
        } else {
            diameter / 2
        };
        (0..=equator)
            .rev()
            .map(|y| row_width(fill, y, 0, diameter))
            .collect()
    }

    fn assert_four_fold(fill: &HashSet<(i32, i32)>, width: i32, height: i32) {
        for &(x, y) in fill {
            assert!(
                fill.contains(&(width - 1 - x, y)),
                "left-right mismatch at ({x},{y})"
            );
            assert!(
                fill.contains(&(x, height - 1 - y)),
                "up-down mismatch at ({x},{y})"
            );
            assert!(fill.contains(&(width - 1 - x, height - 1 - y)));
        }
    }

    #[test]
    fn circle_diameter_one_is_one_cell_and_two_is_four() {
        assert_eq!(circle_fill_points(5, 5, 1), vec![(5, 5)]);
        assert_eq!(
            sorted(circle_fill_points(3, 4, 2)),
            vec![(3, 4), (3, 5), (4, 4), (4, 5)]
        );
        // Nothing outside the bounding box.
        let fill = unique(&circle_fill_points(5, 5, 4));
        assert!(
            fill.iter()
                .all(|&(x, y)| (5..9).contains(&x) && (5..9).contains(&y))
        );
        assert!(!fill.contains(&(5, 9)));
        assert!(!fill.contains(&(9, 5)));
    }

    #[test]
    fn circle_shape_follows_cell_center_rules() {
        for diameter in 1..=64 {
            let fill = unique(&circle_fill_points(0, 0, diameter));
            assert_eq!(
                fill,
                oracle_ellipse(0, 0, diameter, diameter),
                "d={diameter} drifted from the cell-center predicate"
            );
            assert_four_fold(&fill, diameter, diameter);
            let equator = if diameter % 2 == 0 {
                diameter / 2 - 1
            } else {
                diameter / 2
            };
            assert_eq!(
                row_width(&fill, equator, 0, diameter),
                diameter,
                "d={diameter} equator"
            );
            if diameter % 2 == 0 {
                assert_eq!(row_width(&fill, diameter / 2, 0, diameter), diameter);
                let mid = diameter / 2;
                for &(dx, dy) in &[(-1, -1), (0, -1), (-1, 0), (0, 0)] {
                    assert!(
                        fill.contains(&(mid + dx, mid + dy)),
                        "d={diameter} missing central cell"
                    );
                }
            } else {
                let mid = diameter / 2;
                assert!(
                    fill.contains(&(mid, mid)),
                    "d={diameter} missing center cell"
                );
            }
            let mut prev = row_width(&fill, equator, 0, diameter);
            for y in (0..equator).rev() {
                let width = row_width(&fill, y, 0, diameter);
                assert!(
                    width <= prev,
                    "d={diameter} y={y}: silhouette grew {prev} -> {width}"
                );
                prev = width;
            }
            assert_eq!(
                row_width(&fill, 0, 0, diameter),
                true_top_chord(diameter),
                "d={diameter} top chord"
            );
            if diameter >= 4 {
                assert!(
                    row_width(&fill, 0, 0, diameter) < diameter,
                    "d={diameter} top is as wide as the equator"
                );
            }
        }
        // Locked silhouettes: equator → top. Diameter 9 used to be 9,9,7,7,3.
        assert_eq!(
            widths_equator_to_top(&unique(&circle_fill_points(0, 0, 9)), 9),
            vec![9, 9, 9, 7, 5]
        );
        assert_eq!(
            widths_equator_to_top(&unique(&circle_fill_points(0, 0, 16)), 16),
            vec![16, 16, 16, 14, 14, 12, 10, 6]
        );
        assert_eq!(
            widths_top_to_bottom(&unique(&circle_fill_points(0, 0, 9)), 9)[0],
            5
        );
    }

    #[test]
    fn large_circle_top_matches_the_chord_not_a_cone() {
        // A "drop at most one cell per row" floor would leave a blunt cone.
        // The top row is the real chord, much narrower than the equator.
        for diameter in [32, 64, 128, 256, 512] {
            let fill = unique(&circle_fill_points(0, 0, diameter));
            let top = row_width(&fill, 0, 0, diameter);
            let equator = if diameter % 2 == 0 {
                diameter / 2 - 1
            } else {
                diameter / 2
            };
            assert_eq!(row_width(&fill, equator, 0, diameter), diameter);
            assert_eq!(top, true_top_chord(diameter), "d={diameter}");
            assert!(top < diameter / 2, "d={diameter} top={top} is conical");
            assert_eq!(fill, oracle_ellipse(0, 0, diameter, diameter));
        }
    }

    #[test]
    fn flat_ellipse_is_not_a_rectangle() {
        // Height 1 is a bar: every cell center sits on the axis.
        let bar = unique(&ellipse_fill_points(0, 0, 20, 1));
        assert_eq!(bar.len(), 20);
        // A wide flat ellipse is inset from its box. Very flat ones (20×2)
        // can share one width on both rows; taller ones taper toward the pole.
        for &(width, height) in &[(20, 2), (20, 4), (15, 4), (32, 3), (7, 4)] {
            let fill = unique(&ellipse_fill_points(0, 0, width, height));
            assert_eq!(fill, oracle_ellipse(0, 0, width, height));
            assert!(
                fill.len() < (width * height) as usize,
                "{width}x{height} filled its box"
            );
            let mid = if height % 2 == 0 {
                height / 2 - 1
            } else {
                height / 2
            };
            let middle = row_width(&fill, mid, 0, width);
            let top = row_width(&fill, 0, 0, width);
            assert!(top <= middle, "{width}x{height} top={top} middle={middle}");
            assert!(top < width, "{width}x{height} top row is the full width");
        }
        let tapered = unique(&ellipse_fill_points(0, 0, 20, 4));
        assert!(row_width(&tapered, 0, 0, 20) < row_width(&tapered, 1, 0, 20));
    }

    #[test]
    fn ellipse_matches_oracle_transpose_and_circle() {
        for width in 1..=64 {
            for height in 1..=64 {
                let fill = unique(&ellipse_fill_points(0, 0, width, height));
                assert_eq!(
                    fill,
                    oracle_ellipse(0, 0, width, height),
                    "{width}x{height} drifted from the cell-center predicate"
                );
                let turned = unique(&ellipse_fill_points(0, 0, height, width));
                let transpose: HashSet<(i32, i32)> = turned.iter().map(|&(x, y)| (y, x)).collect();
                assert_eq!(fill, transpose, "{width}x{height} is not the transpose");
                if width == height {
                    assert_eq!(fill, unique(&circle_fill_points(0, 0, width)));
                }
            }
        }
        for &(x, y, width, height) in &[
            (5, 7, 9, 16),
            (1, 0, 2, 2),
            (4, 4, 1, 8),
            (-3, 2, 15, 6),
            (0, 0, 512, 3),
            (0, 0, 3, 512),
            (2, 2, 512, 512),
        ] {
            assert_eq!(
                unique(&ellipse_fill_points(x, y, width, height)),
                oracle_ellipse(x, y, width, height),
                "anchor ({x},{y}) {width}x{height}"
            );
        }
    }

    #[test]
    fn tall_ellipse_tapers_to_a_single_cell() {
        // A 3×12 ellipse fills its equator and tapers to one cell at each pole.
        let fill = unique(&ellipse_fill_points(2, 1, 3, 12));
        assert_eq!(fill, oracle_ellipse(2, 1, 3, 12));
        assert_eq!(row_width(&fill, 1 + 5, 2, 3), 3, "equator width");
        assert_eq!(row_width(&fill, 1 + 6, 2, 3), 3, "equator width");
        assert_eq!(row_width(&fill, 1, 2, 3), 1, "top pole");
        assert_eq!(row_width(&fill, 1 + 11, 2, 3), 1, "bottom pole");
        let mut prev = 3;
        for y in (1..1 + 5).rev() {
            let width = row_width(&fill, y, 2, 3);
            assert!(width <= prev, "y={y} widened to {width} from {prev}");
            prev = width;
        }
    }

    #[test]
    fn triangle_fill_and_stroke() {
        let fill = sorted(triangle_fill_points(0, 0, 4, 0, 0, 4));
        assert!(fill.contains(&(0, 0)));
        assert!(fill.contains(&(1, 1)));
        assert!(fill.contains(&(0, 3)));
        assert!(!fill.contains(&(3, 3)));
        let stroke = sorted(triangle_stroke_points(0, 0, 2, 0, 0, 2));
        assert!(stroke.contains(&(0, 0)));
        assert!(stroke.contains(&(2, 0)));
        assert!(stroke.contains(&(0, 2)));
        assert!(stroke.contains(&(1, 1)) || stroke.contains(&(0, 1)));
    }

    #[test]
    fn ellipse_fill_covers_axis_extents() {
        // 7×3 ellipse anchored at (4, 4): equator is the full middle row,
        // the bounding box is y = 4..=6, and the corners of that box are outside.
        let fill = unique(&ellipse_fill_points(4, 4, 7, 3));
        assert_eq!(fill, oracle_ellipse(4, 4, 7, 3));
        assert!(fill.contains(&(4, 5)));
        assert!(fill.contains(&(10, 5)));
        assert!(fill.contains(&(7, 5)));
        assert!(
            !fill.contains(&(4, 4)),
            "corner of the box is outside the ellipse"
        );
        assert!(!fill.contains(&(7, 3)));
        assert!(!fill.contains(&(7, 7)));
        assert!(
            fill.iter()
                .all(|&(x, y)| (4..11).contains(&x) && (4..7).contains(&y))
        );
    }

    #[test]
    fn bezier_includes_endpoints_and_bulges_toward_control() {
        let quad = sorted(quadratic_bezier_points(0, 0, 8, 0, 8, 8));
        assert!(quad.contains(&(0, 0)));
        assert!(quad.contains(&(8, 8)));
        // Mid-curve should lean toward the control point (8,0).
        assert!(quad.iter().any(|&(x, y)| x >= 5 && y <= 3));

        let cubic = sorted(cubic_bezier_points((0, 8), (0, 0), (8, 0), (8, 8)));
        assert!(cubic.contains(&(0, 8)));
        assert!(cubic.contains(&(8, 8)));
        assert!(cubic.iter().any(|&(x, y)| x <= 3 && y <= 3));
    }

    #[test]
    fn catmull_rom_passes_through_waypoints() {
        let path = catmull_rom_points(&[(0, 8), (4, 0), (8, 8)]);
        assert!(path.contains(&(0, 8)));
        assert!(path.contains(&(4, 0)));
        assert!(path.contains(&(8, 8)));
        assert_eq!(
            catmull_rom_points(&[(1, 1), (3, 1)]),
            line_points(1, 1, 3, 1)
        );
    }

    // --- Drawing quality: continuity (no gaps) and thinness (no extra bulk) ---

    /// Consecutive samples may sit on the same pixel, but never jump.
    fn is_8_connected_path(points: &[(i32, i32)]) -> bool {
        points
            .windows(2)
            .all(|w| (w[0].0 - w[1].0).abs() <= 1 && (w[0].1 - w[1].1).abs() <= 1)
    }

    /// Every cell is reachable from an arbitrary start via 8-neighbors.
    fn is_8_connected_region(cells: &HashSet<(i32, i32)>) -> bool {
        let Some(&start) = cells.iter().next() else {
            return true;
        };
        let mut seen = HashSet::from([start]);
        let mut stack = vec![start];
        while let Some((x, y)) = stack.pop() {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let next = (x + dx, y + dy);
                    if cells.contains(&next) && seen.insert(next) {
                        stack.push(next);
                    }
                }
            }
        }
        seen.len() == cells.len()
    }

    /// Bresenham line: endpoints on the path, one cell per major-axis step
    /// (never two cells sharing a major coordinate → no unnecessary thickness),
    /// and 8-connected samples with no gaps.
    fn assert_line_quality(x0: i32, y0: i32, x1: i32, y1: i32) {
        let points = line_points(x0, y0, x1, y1);
        assert_eq!(points.first(), Some(&(x0, y0)), "{x0},{y0}->{x1},{y1}");
        assert_eq!(points.last(), Some(&(x1, y1)), "{x0},{y0}->{x1},{y1}");
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        assert_eq!(
            points.len(),
            dx.max(dy) as usize + 1,
            "line should be thin: {x0},{y0}->{x1},{y1}"
        );
        for w in points.windows(2) {
            let step_x = (w[0].0 - w[1].0).abs();
            let step_y = (w[0].1 - w[1].1).abs();
            // Orthogonal or diagonal neighbor; never a jump, never a duplicate.
            assert!(
                step_x <= 1 && step_y <= 1 && step_x + step_y >= 1,
                "gap or duplicate step {w:?} on {x0},{y0}->{x1},{y1}"
            );
        }
        let mut xs: Vec<i32> = points.iter().map(|p| p.0).collect();
        xs.sort_unstable();
        let count = xs.len();
        xs.dedup();
        let mut ys: Vec<i32> = points.iter().map(|p| p.1).collect();
        ys.sort_unstable();
        let count_y = ys.len();
        ys.dedup();
        if dx >= dy {
            assert_eq!(
                xs.len(),
                count,
                "two cells share a column (thick) {x0},{y0}->{x1},{y1}"
            );
        } else {
            assert_eq!(
                ys.len(),
                count_y,
                "two cells share a row (thick) {x0},{y0}->{x1},{y1}"
            );
        }
    }

    #[test]
    fn lines_in_all_directions_are_connected_and_thin() {
        // Axis-aligned, diagonals, shallow, steep, and every sign combination.
        let deltas = [
            (0, 0),
            (7, 0),
            (0, 7),
            (-7, 0),
            (0, -7),
            (6, 6),
            (6, -6),
            (-6, 6),
            (-6, -6),
            (8, 1),
            (8, -1),
            (-8, 1),
            (-8, -1),
            (1, 8),
            (1, -8),
            (-1, 8),
            (-1, -8),
            (8, 2),
            (8, 3),
            (5, 8),
            (2, 8),
            (3, 5),
            (4, 4),
            (5, 3),
        ];
        for &(dx, dy) in &deltas {
            // Keep both endpoints inside a 17×17 field around the origin.
            let (x0, y0) = if dx >= 0 && dy >= 0 {
                (0, 0)
            } else if dx < 0 && dy >= 0 {
                (-dx, 0)
            } else if dx >= 0 && dy < 0 {
                (0, -dy)
            } else {
                (-dx, -dy)
            };
            let (x1, y1) = (x0 + dx, y0 + dy);
            assert_line_quality(x0, y0, x1, y1);
            // Reversing the endpoints must stay thin and gap-free.
            assert_line_quality(x1, y1, x0, y0);
        }
    }

    #[test]
    fn line_neighbors_are_not_implicitly_thickened() {
        // A long shallow line must not spill into adjacent rows.
        let points = line_points(0, 0, 12, 2);
        let rows: HashSet<i32> = points.iter().map(|p| p.1).collect();
        assert!(rows.len() <= 3, "shallow line spread over rows {rows:?}");
        let points = line_points(0, 0, 2, 12);
        let cols: HashSet<i32> = points.iter().map(|p| p.0).collect();
        assert!(cols.len() <= 3, "steep line spread over cols {cols:?}");
    }

    #[test]
    fn rect_stroke_is_hollow_and_fill_is_exact_block() {
        let stroke = unique(&rect_stroke_points(1, 1, 6, 5));
        for y in 2..5 {
            for x in 2..6 {
                assert!(
                    !stroke.contains(&(x, y)),
                    "stroke leaked into interior ({x},{y})"
                );
            }
        }
        for x in 1..=6 {
            assert!(stroke.contains(&(x, 1)), "missing top edge x={x}");
            assert!(stroke.contains(&(x, 5)), "missing bottom edge x={x}");
        }
        for y in 1..=5 {
            assert!(stroke.contains(&(1, y)), "missing left edge y={y}");
            assert!(stroke.contains(&(6, y)), "missing right edge y={y}");
        }
        // 1px border of a 6×5 block: 2w + 2h − 4 = 18 cells.
        assert_eq!(
            stroke.len(),
            2 * 6 + 2 * 5 - 4,
            "stroke thicker or thinner than a 1px border"
        );

        let fill = unique(&rect_fill_points(1, 1, 6, 5));
        assert_eq!(fill.len(), 6 * 5);
        assert!(stroke.is_subset(&fill));
    }

    #[test]
    fn lines_are_direction_independent() {
        // Drawing A→B must cover exactly the same pixels as B→A.
        let pairs = [
            ((0, 0), (8, 1)),
            ((0, 0), (4, 1)),
            ((0, 0), (5, 2)),
            ((0, 0), (15, 2)),
            ((0, 0), (7, 0)),
            ((0, 0), (0, 7)),
            ((1, 1), (6, 6)),
            ((6, 1), (1, 6)),
            ((2, 10), (11, 3)),
            ((0, 0), (1, 8)),
        ];
        for &(a, b) in &pairs {
            let forward = line_points(a.0, a.1, b.0, b.1);
            let mut backward = line_points(b.0, b.1, a.0, a.1);
            backward.reverse();
            assert_eq!(
                forward, backward,
                "direction-dependent raster for {a:?}->{b:?}"
            );
        }
    }

    fn interior_cells(fill: &HashSet<(i32, i32)>) -> HashSet<(i32, i32)> {
        fill.iter()
            .copied()
            .filter(|&(x, y)| {
                fill.contains(&(x + 1, y))
                    && fill.contains(&(x - 1, y))
                    && fill.contains(&(x, y + 1))
                    && fill.contains(&(x, y - 1))
            })
            .collect()
    }

    fn assert_stroke_outline(fill: &HashSet<(i32, i32)>, stroke: &HashSet<(i32, i32)>) {
        assert!(
            stroke.is_subset(fill),
            "stroke outside fill: {:?}",
            stroke.difference(fill).take(8).collect::<Vec<_>>()
        );
        assert!(
            stroke.is_disjoint(&interior_cells(fill)),
            "stroke filled the interior"
        );
        assert!(is_8_connected_region(stroke), "stroke is not 8-connected");
    }

    #[test]
    fn circle_stroke_is_the_outline_of_the_fill() {
        for diameter in 1..=64 {
            let fill = unique(&circle_fill_points(2, 3, diameter));
            let stroke = unique(&circle_stroke_points(2, 3, diameter));
            assert_stroke_outline(&fill, &stroke);
            if diameter >= 8 {
                assert!(
                    stroke.len() * 2 < fill.len(),
                    "d={diameter} stroke looks filled: {} vs {}",
                    stroke.len(),
                    fill.len()
                );
            }
        }
        // Diameter 9 anchored at (1, 1): the unique center cell is interior.
        let stroke = unique(&circle_stroke_points(1, 1, 9));
        assert!(!stroke.contains(&(5, 5)));
        let fill = unique(&circle_fill_points(1, 1, 9));
        assert!(fill.contains(&(5, 5)));
    }

    #[test]
    fn ellipse_stroke_is_hollow_and_connected() {
        for &(width, height) in &[(9, 9), (16, 10), (7, 4), (4, 12), (2, 2), (1, 8)] {
            let fill = unique(&ellipse_fill_points(1, 2, width, height));
            let stroke = unique(&ellipse_stroke_points(1, 2, width, height));
            assert_stroke_outline(&fill, &stroke);
            if width >= 8 && height >= 8 {
                assert!(stroke.len() * 2 < fill.len());
            }
        }
    }

    /// Cells whose centers satisfy the pixel diamond's bounding-box rule.
    ///
    /// For the box `[x, x + width) × [y, y + height)` and the doubled cell-center
    /// offsets `dx2 = |2*(gx - x) + 1 - width|`, `dy2 = |2*(gy - y) + 1 - height|`,
    /// cell `(gx, gy)` is filled when `dx2 * height + dy2 * width <= width * height`
    /// (the `i128` products cannot overflow). Independent of
    /// [`diamond_fill_points`]: it iterates the box cell by cell instead of
    /// solving per-row column spans.
    fn oracle_diamond(x: i32, y: i32, width: i32, height: i32) -> HashSet<(i32, i32)> {
        let w = i128::from(width);
        let h = i128::from(height);
        let mut cells = HashSet::new();
        for row in 0..height {
            for col in 0..width {
                let dx2 = (2 * i128::from(col) + 1 - w).abs();
                let dy2 = (2 * i128::from(row) + 1 - h).abs();
                if dx2 * h + dy2 * w <= w * h {
                    cells.insert((x + col, y + row));
                }
            }
        }
        cells
    }

    /// Filled cells per row inside the bounding box, top to bottom.
    fn box_row_widths(
        fill: &HashSet<(i32, i32)>,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Vec<i32> {
        (0..height)
            .map(|row| row_width(fill, y + row, x, width))
            .collect()
    }

    /// Four-way symmetry inside the bounding box: mirroring a filled cell left
    /// to right, top to bottom, or both lands on a filled cell again.
    fn assert_box_symmetry(fill: &HashSet<(i32, i32)>, x: i32, y: i32, width: i32, height: i32) {
        for &(px, py) in fill {
            let col = px - x;
            let row = py - y;
            assert!(
                (0..width).contains(&col) && (0..height).contains(&row),
                "({px},{py}) left the {width}x{height} bounding box"
            );
            for (mirror_col, mirror_row) in [
                (width - 1 - col, row),
                (col, height - 1 - row),
                (width - 1 - col, height - 1 - row),
            ] {
                assert!(
                    fill.contains(&(x + mirror_col, y + mirror_row)),
                    "symmetry broke at ({px},{py}) in {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn diamond_matches_cell_center_oracle() {
        for width in 1..=24 {
            for height in 1..=24 {
                let fill = unique(&diamond_fill_points(-2, 3, width, height));
                assert_eq!(
                    fill,
                    oracle_diamond(-2, 3, width, height),
                    "{width}x{height} drifted from the cell-center predicate"
                );
                assert_box_symmetry(&fill, -2, 3, width, height);
                // Transposing the box swaps the roles of the anchor: the
                // transposed fill of (x, y, width, height) is the fill of
                // (y, x, height, width).
                let turned = unique(&diamond_fill_points(3, -2, height, width));
                let transpose: HashSet<(i32, i32)> = turned.iter().map(|&(x, y)| (y, x)).collect();
                assert_eq!(fill, transpose, "{width}x{height} is not the transpose");
                if height % 2 == 1 {
                    // The middle row of an odd height sits on the box center
                    // line and spans the full box.
                    assert_eq!(
                        row_width(&fill, 3 + height / 2, -2, width),
                        width,
                        "{width}x{height} middle row"
                    );
                }
            }
        }
        for &(x, y, width, height) in &[
            (5, 7, 9, 16),
            (1, 0, 1, 1),
            (4, 4, 2, 3),
            (3, 8, 6, 2),
            (-3, 2, 15, 6),
            (0, 0, 512, 3),
            (0, 0, 3, 512),
            (2, 2, 512, 512),
        ] {
            let fill = unique(&diamond_fill_points(x, y, width, height));
            assert_eq!(
                fill,
                oracle_diamond(x, y, width, height),
                "anchor ({x},{y}) {width}x{height}"
            );
            assert_box_symmetry(&fill, x, y, width, height);
        }
        // Locked silhouettes: 1x1 is one cell, 3x3 is the plus shape, 2x2 is
        // the full block, and odd/even mixes taper symmetrically on both axes.
        assert_eq!(
            unique(&diamond_fill_points(5, 5, 1, 1)),
            HashSet::from([(5, 5)])
        );
        assert_eq!(
            sorted(diamond_fill_points(5, 5, 3, 3)),
            sorted(vec![(6, 5), (5, 6), (6, 6), (7, 6), (6, 7)])
        );
        assert_eq!(
            sorted(diamond_fill_points(0, 0, 2, 2)),
            sorted(vec![(0, 0), (1, 0), (0, 1), (1, 1)])
        );
        assert_eq!(
            box_row_widths(&unique(&diamond_fill_points(0, 0, 4, 4)), 0, 0, 4, 4),
            vec![2, 4, 4, 2]
        );
        assert_eq!(
            box_row_widths(&unique(&diamond_fill_points(0, 0, 5, 3)), 0, 0, 5, 3),
            vec![1, 5, 1]
        );
        assert_eq!(
            box_row_widths(&unique(&diamond_fill_points(0, 0, 3, 5)), 0, 0, 3, 5),
            vec![1, 1, 3, 1, 1]
        );
    }

    #[test]
    fn diamond_stroke_is_the_outline_of_the_fill() {
        for width in 1..=16 {
            for height in 1..=16 {
                let fill = unique(&diamond_fill_points(2, 3, width, height));
                let stroke = unique(&diamond_stroke_points(2, 3, width, height));
                assert_stroke_outline(&fill, &stroke);
                assert_box_symmetry(&stroke, 2, 3, width, height);
                if width >= 4 && height >= 4 {
                    // Big enough to have interior cells: the outline stays
                    // strictly thinner than the fill.
                    assert!(
                        stroke.len() < fill.len(),
                        "{width}x{height} stroke looks filled: {} vs {}",
                        stroke.len(),
                        fill.len()
                    );
                }
            }
        }
        // 1x1 fill and outline are the same single cell; the 3x3 plus has an
        // interior center cell, so its outline is the four tips.
        assert_eq!(
            unique(&diamond_stroke_points(5, 5, 1, 1)),
            HashSet::from([(5, 5)])
        );
        assert_eq!(
            sorted(diamond_stroke_points(5, 5, 3, 3)),
            sorted(vec![(6, 5), (5, 6), (7, 6), (6, 7)])
        );
        assert!(unique(&diamond_fill_points(5, 5, 3, 3)).contains(&(6, 6)));
        // Large boxes keep the outline well under half of the fill.
        for &(x, y, width, height) in &[
            (1, 1, 17, 11),
            (0, 0, 25, 25),
            (4, 2, 13, 41),
            (3, 3, 41, 15),
        ] {
            let fill = unique(&diamond_fill_points(x, y, width, height));
            let stroke = unique(&diamond_stroke_points(x, y, width, height));
            assert_stroke_outline(&fill, &stroke);
            assert!(stroke.len() * 2 < fill.len());
        }
        // A 5x5 box diamond keeps its center cell out of the outline.
        let stroke = unique(&diamond_stroke_points(2, 2, 5, 5));
        assert!(!stroke.contains(&(4, 4)));
        let fill = unique(&diamond_fill_points(2, 2, 5, 5));
        assert!(fill.contains(&(4, 4)));
    }

    #[test]
    fn triangle_stroke_has_edges_without_filling() {
        let stroke = unique(&triangle_stroke_points(2, 2, 12, 2, 2, 12));
        assert!(stroke.contains(&(2, 2)));
        assert!(stroke.contains(&(12, 2)));
        assert!(stroke.contains(&(2, 12)));
        assert!(stroke.contains(&(2, 7)), "left edge broken");
        assert!(stroke.contains(&(7, 2)), "top edge broken");
        assert!(!stroke.contains(&(4, 4)), "stroke filled interior");
        assert!(is_8_connected_region(&stroke), "triangle outline has gaps");

        let fill = unique(&triangle_fill_points(2, 2, 12, 2, 2, 12));
        assert!(fill.contains(&(3, 3)), "fill missing interior");
        assert!(fill.contains(&(2, 2)));
        assert!(stroke.is_subset(&fill));
        assert!(fill.len() > stroke.len());
    }

    #[test]
    fn triangle_stroke_stays_inside_fill_on_awkward_shapes() {
        // Bresenham edges can fall outside the barycentric fill on acute and
        // flat triangles; the stroke must still be the fill's contour.
        let cases = [
            (2, 2, 12, 2, 2, 12),
            (10, 1, 2, 12, 18, 12),
            (10, 1, 8, 14, 12, 14),
            (2, 8, 16, 8, 9, 9),
            (3, 2, 14, 6, 5, 13),
            (5, 5, 7, 5, 6, 7),
            (5, 5, 15, 5, 10, 6),
            (2, 2, 2, 12, 12, 2),
            // Thin tips used to rasterize as separate islands, so the
            // outline stroke broke between the base and the tip.
            (0, 0, 0, 1, 1, 3),
            (0, 0, 0, 1, 2, 6),
            (1, 0, 8, 1, 4, 2),
        ];
        for &(x0, y0, x1, y1, x2, y2) in &cases {
            let fill = unique(&triangle_fill_points(x0, y0, x1, y1, x2, y2));
            let stroke = unique(&triangle_stroke_points(x0, y0, x1, y1, x2, y2));
            for vertex in [(x0, y0), (x1, y1), (x2, y2)] {
                assert!(fill.contains(&vertex), "fill missing {vertex:?}");
                assert!(stroke.contains(&vertex), "stroke missing {vertex:?}");
            }
            assert!(
                stroke.is_subset(&fill),
                "stroke outside fill for ({x0},{y0})-({x1},{y1})-({x2},{y2}): {:?}",
                stroke.difference(&fill).collect::<Vec<_>>()
            );
            assert!(is_8_connected_region(&fill), "fill has gaps");
            assert!(is_8_connected_region(&stroke), "stroke has gaps");
        }
    }

    #[test]
    fn every_small_triangle_fill_and_stroke_is_connected() {
        for x0 in 0..6 {
            for y0 in 0..6 {
                for x1 in 0..6 {
                    for y1 in 0..6 {
                        for x2 in 0..6 {
                            for y2 in 0..6 {
                                let fill = unique(&triangle_fill_points(x0, y0, x1, y1, x2, y2));
                                let stroke =
                                    unique(&triangle_stroke_points(x0, y0, x1, y1, x2, y2));
                                for vertex in [(x0, y0), (x1, y1), (x2, y2)] {
                                    assert!(
                                        fill.contains(&vertex),
                                        "fill dropped {vertex:?} ({x0},{y0})-({x1},{y1})-({x2},{y2})"
                                    );
                                    assert!(
                                        stroke.contains(&vertex),
                                        "stroke dropped {vertex:?} ({x0},{y0})-({x1},{y1})-({x2},{y2})"
                                    );
                                }
                                assert!(
                                    stroke.is_subset(&fill) && is_8_connected_region(&stroke),
                                    "broken stroke ({x0},{y0})-({x1},{y1})-({x2},{y2})"
                                );
                                assert!(
                                    is_8_connected_region(&fill),
                                    "broken fill ({x0},{y0})-({x1},{y1})-({x2},{y2})"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // --- Row-convex outlines and canvas clipping ---

    /// Every cell with at least one 4-neighbor outside the fill.
    ///
    /// Independent of the row-span outline: it only looks at the filled cell
    /// set, which the cell-center oracles above already validate.
    fn outline_oracle(fill: &HashSet<(i32, i32)>) -> HashSet<(i32, i32)> {
        fill.iter()
            .copied()
            .filter(|&(x, y)| {
                !fill.contains(&(x + 1, y))
                    || !fill.contains(&(x - 1, y))
                    || !fill.contains(&(x, y + 1))
                    || !fill.contains(&(x, y - 1))
            })
            .collect()
    }

    fn inside_clip(cells: &HashSet<(i32, i32)>, clip: Clip) -> HashSet<(i32, i32)> {
        cells
            .iter()
            .copied()
            .filter(|&(x, y)| clip.contains(x, y))
            .collect()
    }

    #[test]
    fn row_convex_circle_strokes_match_the_four_neighbor_oracle() {
        for diameter in 1..=64 {
            let fill = unique(&circle_fill_points(1, 2, diameter));
            let stroke = unique(&circle_stroke_points(1, 2, diameter));
            assert_eq!(
                stroke,
                outline_oracle(&fill),
                "circle d={diameter} drifted from the 4-neighbor outline"
            );
        }
        // Large outlines must stay exact too, not just small ones.
        for diameter in [65, 127, 128, 255, 256, 511, 512] {
            let fill = unique(&circle_fill_points(0, 0, diameter));
            let stroke = unique(&circle_stroke_points(0, 0, diameter));
            assert_eq!(
                stroke,
                outline_oracle(&fill),
                "circle d={diameter} drifted from the 4-neighbor outline"
            );
            assert!(
                stroke.len() * 8 < fill.len(),
                "d={diameter} stroke looks filled"
            );
        }
        // Chain the cell-center oracle straight into the outline definition.
        for diameter in [1, 2, 3, 8, 9, 16, 17, 31, 32, 33, 64, 127, 128] {
            let oracle = oracle_ellipse(0, 0, diameter, diameter);
            assert_eq!(
                unique(&circle_stroke_points(0, 0, diameter)),
                outline_oracle(&oracle),
                "oracle circle d={diameter}"
            );
        }
    }

    #[test]
    fn row_convex_ellipse_strokes_match_the_four_neighbor_oracle() {
        for width in 1..=24 {
            for height in 1..=24 {
                let fill = unique(&ellipse_fill_points(-2, 3, width, height));
                let stroke = unique(&ellipse_stroke_points(-2, 3, width, height));
                assert_eq!(
                    stroke,
                    outline_oracle(&fill),
                    "{width}x{height} drifted from the 4-neighbor outline"
                );
            }
        }
        for &(x, y, width, height) in &[
            (0, 0, 512, 512),
            (0, 0, 512, 3),
            (0, 0, 3, 512),
            (4, 6, 255, 257),
            (0, 0, 256, 255),
            (-5, -3, 31, 32),
            (1, 2, 2, 2),
            (0, 0, 1, 512),
            (0, 0, 512, 1),
        ] {
            let fill = unique(&ellipse_fill_points(x, y, width, height));
            let stroke = unique(&ellipse_stroke_points(x, y, width, height));
            assert_eq!(
                stroke,
                outline_oracle(&fill),
                "ellipse {width}x{height} at ({x},{y})"
            );
            // Swapping width and height transposes the outline as well.
            let turned_fill = unique(&ellipse_fill_points(x, y, height, width));
            let turned_stroke = unique(&ellipse_stroke_points(x, y, height, width));
            assert_eq!(
                turned_stroke,
                outline_oracle(&turned_fill),
                "turned ellipse {width}x{height} at ({x},{y})"
            );
        }
        // Chain the cell-center oracle straight into the outline definition.
        for &(width, height) in &[
            (1, 8),
            (8, 1),
            (2, 2),
            (3, 12),
            (12, 3),
            (9, 16),
            (16, 9),
            (7, 4),
            (4, 12),
            (31, 2),
            (2, 31),
        ] {
            let oracle = oracle_ellipse(0, 0, width, height);
            assert_eq!(
                unique(&ellipse_stroke_points(0, 0, width, height)),
                outline_oracle(&oracle),
                "oracle ellipse {width}x{height}"
            );
        }
    }

    #[test]
    fn row_convex_diamond_strokes_match_the_four_neighbor_oracle() {
        for width in 1..=20 {
            for height in 1..=20 {
                let fill = unique(&diamond_fill_points(2, 3, width, height));
                let stroke = unique(&diamond_stroke_points(2, 3, width, height));
                assert_eq!(
                    stroke,
                    outline_oracle(&fill),
                    "{width}x{height} drifted from the 4-neighbor outline"
                );
            }
        }
        for &(x, y, width, height) in &[
            (0, 0, 511, 511),
            (0, 0, 511, 1),
            (0, 0, 1, 511),
            (1, 2, 2, 5),
            (3, 3, 256, 128),
            (0, 0, 128, 256),
            (5, 7, 1, 1),
            (-3, 2, 31, 17),
        ] {
            let fill = unique(&diamond_fill_points(x, y, width, height));
            let stroke = unique(&diamond_stroke_points(x, y, width, height));
            assert_eq!(
                stroke,
                outline_oracle(&fill),
                "diamond ({x},{y}) {width}x{height}"
            );
        }
        // Chain the cell-center oracle straight into the outline definition.
        for &(width, height) in &[
            (1, 1),
            (1, 8),
            (8, 1),
            (2, 2),
            (3, 12),
            (12, 3),
            (9, 16),
            (16, 9),
            (7, 4),
            (31, 2),
            (2, 31),
        ] {
            let oracle = oracle_diamond(0, 0, width, height);
            assert_eq!(
                unique(&diamond_stroke_points(0, 0, width, height)),
                outline_oracle(&oracle),
                "oracle diamond {width}x{height}"
            );
        }
    }

    // --- Polygon: even-odd cell-center fill and the closed vertex stroke ---

    /// Cells rendered as `#` / `.` rows over the `(x0, y0)`-anchored
    /// `width × height` box, so polygon expectations can be written as
    /// hand-drawn literal art instead of re-derived point lists.
    fn art(cells: &HashSet<(i32, i32)>, x0: i32, y0: i32, width: i32, height: i32) -> Vec<String> {
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|col| {
                        if cells.contains(&(x0 + col, y0 + row)) {
                            '#'
                        } else {
                            '.'
                        }
                    })
                    .collect()
            })
            .collect()
    }

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_string()).collect()
    }

    /// #66 (T3): the polygon fill is the deterministic even-odd cell-center
    /// scanline — a cell belongs to the fill when the closed polyline crosses
    /// the horizontal line through its center `(gx + 0.5, gy + 0.5)` an odd
    /// number of times to its left. The literal art is hand-derived from that
    /// rule (the square's four centers sit strictly inside, the 45° triangle
    /// keeps `4 - row` centers per row, the trapezoid's slanted sides take a
    /// center in when it falls on or inside the side).
    #[test]
    fn polygon_fill_is_the_even_odd_cell_center_scanline() {
        // Axis-aligned square over the four unit cells of the box.
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[(0, 0), (2, 0), (2, 2), (0, 2)])),
                0,
                0,
                4,
                4
            ),
            rows(&["##..", "##..", "....", "...."])
        );
        // Right triangle with a 45° hypotenuse `x + y = 4`; the centers with
        // `gx + gy + 1 <= 4` stay in, which is `4 - row` cells on row `row`.
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[(0, 0), (4, 0), (0, 4)])),
                0,
                0,
                4,
                4
            ),
            rows(&["####", "###.", "##..", "#..."])
        );
        // Trapezoid `(1,0) (3,0) (4,4) (0,4)`: the sides reach the half-cell
        // marks only from row 2 down, so the top rows stay one cell narrower.
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[(1, 0), (3, 0), (4, 4), (0, 4)])),
                0,
                0,
                4,
                4
            ),
            rows(&[".##.", ".##.", "####", "####"])
        );
    }

    /// #66 (T3): concave and self-intersecting polygons pair the sorted
    /// crossings the even-odd way — one span per crossing pair, never the
    /// winding fill. The U-shape crosses four times per interior row and keeps
    /// two spans; the four-point star keeps its thin arms; the bowtie keeps
    /// both lobes where the winding rule would drop one.
    #[test]
    fn polygon_fill_pairs_crossings_the_even_odd_way() {
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[
                    (0, 0),
                    (4, 0),
                    (4, 4),
                    (3, 4),
                    (3, 1),
                    (1, 1),
                    (1, 4),
                    (0, 4)
                ])),
                0,
                0,
                4,
                4
            ),
            rows(&["####", "#..#", "#..#", "#..#"])
        );
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[
                    (4, 0),
                    (5, 3),
                    (8, 4),
                    (5, 5),
                    (4, 8),
                    (3, 5),
                    (0, 4),
                    (3, 3)
                ])),
                0,
                0,
                8,
                8
            ),
            rows(&[
                "........", "...##...", "...##...", ".######.", ".######.", "...##...", "...##...",
                "........",
            ])
        );
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[(0, 0), (4, 0), (0, 4), (4, 4)])),
                0,
                0,
                4,
                4
            ),
            rows(&["####", ".##.", ".##.", "####"])
        );
    }

    /// #66 (T3): horizontal edges cross no scanline, duplicate vertices are
    /// zero-length edges, and the closing edge is one of the `n` edges — so
    /// every spelling of the same square fills the same four cells.
    #[test]
    fn polygon_fill_ignores_horizontal_edges_duplicate_vertices_and_repeated_closure() {
        let expected = rows(&["##..", "##..", "....", "...."]);
        let squares: [&[(i32, i32)]; 4] = [
            &[(0, 0), (2, 0), (2, 2), (0, 2)],
            &[(0, 0), (2, 0), (2, 2), (2, 2), (0, 2)],
            &[(0, 0), (2, 0), (2, 2), (0, 2), (0, 0)],
            &[(0, 0), (2, 0), (2, 2), (0, 2), (0, 0), (0, 0)],
        ];
        for square in squares {
            assert_eq!(
                art(&unique(&polygon_fill_points(square)), 0, 0, 4, 4),
                expected,
                "{square:?}"
            );
        }
    }

    /// #66 (T3): a cell whose center lands exactly on an edge counts as
    /// inside — the same inclusive convention as the pixel circle / ellipse /
    /// diamond `<=` predicate — so single-cell corners and extremely narrow
    /// strips never drop their cells. Degenerate (zero-area / collinear)
    /// polygons fall out of the very same rule with no special case: usually
    /// empty, but a chain running exactly through cell centers keeps those
    /// cells. This is the defined degenerate-fill behaviour.
    #[test]
    fn polygon_fill_counts_boundary_centers_and_keeps_degenerate_chains_natural() {
        // Extreme thin strip: both centers sit exactly on the slanted edges.
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[(0, 0), (2, 0), (1, 1)])),
                0,
                0,
                3,
                2
            ),
            rows(&["##.", "..."])
        );
        // Single-cell corner rows: one center per row, each exactly on an edge.
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[(0, 0), (1, 1), (0, 2)])),
                0,
                0,
                2,
                3
            ),
            rows(&["#.", "#.", ".."])
        );
        // Collinear along a horizontal line: no scanline ever crosses → empty.
        assert!(polygon_fill_points(&[(0, 0), (2, 0), (4, 0)]).is_empty());
        // Collinear diagonal chain: exactly the two cells whose centers lie on
        // the doubled-over segment are kept.
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&[(0, 0), (1, 1), (2, 2)])),
                0,
                0,
                3,
                3
            ),
            rows(&["#..", ".#.", "..."])
        );
    }

    /// #66 (T3): `fill: false` strokes every `(p[i], p[(i + 1) % n])` pair with
    /// symmetric Bresenham — the closing edge included — so the ring has no
    /// gap, the stroke of a degenerate collinear polygon retraces its full
    /// polyline, and the thin tip triangle keeps its closing column.
    #[test]
    fn polygon_stroke_strokes_the_closed_ring_and_degenerate_chains() {
        assert_eq!(
            art(
                &unique(&polygon_stroke_points(&[(0, 0), (2, 0), (2, 2), (0, 2)])),
                0,
                0,
                3,
                3
            ),
            rows(&["###", "#.#", "###"])
        );
        assert_eq!(
            art(
                &unique(&polygon_stroke_points(&[(0, 0), (2, 2), (4, 4)])),
                0,
                0,
                5,
                5
            ),
            rows(&["#....", ".#...", "..#..", "...#.", "....#"])
        );
        assert_eq!(
            art(
                &unique(&polygon_stroke_points(&[(0, 0), (1, 1), (0, 2)])),
                0,
                0,
                2,
                3
            ),
            rows(&["#.", "##", "#."])
        );
    }

    // --- Rounded rectangle: pixel-circle corners over the middle cross ---

    /// #68 (T5): the rounded-rectangle fill keeps the middle cross and cuts
    /// each `radius × radius` corner with the pixel circle of diameter
    /// `2 * radius` — the literal art is hand-derived from the cell-center
    /// rule alone (a 10×10 box with `radius` 4 and an 8×8 box with `radius` 3),
    /// and every corner quadrant holds exactly the pixel circle anchored at
    /// that corner, the three other corners being its mirrors.
    #[test]
    fn rounded_rect_fill_cuts_the_corners_from_the_pixel_circle_quadrants() {
        let fill = unique(&rounded_rect_fill_points(0, 0, 9, 9, 4));
        assert_eq!(
            art(&fill, 0, 0, 10, 10),
            rows(&[
                "..######..",
                ".########.",
                "##########",
                "##########",
                "##########",
                "##########",
                "##########",
                "##########",
                ".########.",
                "..######..",
            ])
        );

        let fill = unique(&rounded_rect_fill_points(0, 0, 7, 7, 3));
        assert_eq!(
            art(&fill, 0, 0, 8, 8),
            rows(&[
                ".######.", "########", "########", "########", "########", "########", "########",
                ".######.",
            ])
        );

        // The top-left corner keeps exactly the pixel circle of diameter 2r
        // anchored at `(x0, y0)` inside its `r × r` quadrant, and the three
        // other corners are its left-right / up-down mirrors.
        for &(x0, y0, x1, y1, radius) in &[
            (0, 0, 9, 9, 4),
            (2, 3, 12, 8, 3),
            (-4, -2, 5, 7, 5),
            (1, 1, 20, 6, 2),
            (0, 0, 7, 7, 3),
            (0, 0, 3, 9, 1),
        ] {
            let r = radius as i32;
            let fill = unique(&rounded_rect_fill_points(x0, y0, x1, y1, radius));
            let circle = unique(&circle_fill_points(x0, y0, 2 * r));
            for &(cx, cy) in &circle {
                if cx >= x0 + r || cy >= y0 + r {
                    continue; // Outside the top-left quadrant.
                }
                for (px, py) in [
                    (cx, cy),
                    (x0 + x1 - cx, cy),
                    (cx, y0 + y1 - cy),
                    (x0 + x1 - cx, y0 + y1 - cy),
                ] {
                    assert!(
                        fill.contains(&(px, py)),
                        "corner cell ({px},{py}) of ({x0},{y0})-({x1},{y1}) r={radius} is missing"
                    );
                    assert!(
                        (x0..=x1).contains(&px) && (y0..=y1).contains(&py),
                        "({px},{py}) left the bounding box"
                    );
                }
            }
        }
    }

    /// The rounded-rectangle fill assembled from the spec text alone: the
    /// middle cross plus the four pixel-circle corner quadrants (the pixel
    /// circle of diameter `2 * radius` anchored at `(x0, y0)`, its top-left
    /// quadrant kept and mirrored to the other three corners), `radius`
    /// clamped to `min(w, h) / 2` and reversed corners normalized. Independent
    /// of the row-span rasterizer.
    fn oracle_rounded_rect(x0: i32, y0: i32, x1: i32, y1: i32, radius: u32) -> HashSet<(i32, i32)> {
        let (left, top, right, bottom) = rect_bounds(x0, y0, x1, y1);
        let w = right - left + 1;
        let h = bottom - top + 1;
        let r = i32::try_from(radius).unwrap_or(i32::MAX).min(w.min(h) / 2);
        if r == 0 {
            return unique(&rect_fill_points(left, top, right, bottom));
        }
        let mut cells = HashSet::new();
        for y in top..=bottom {
            for x in (left + r)..=(right - r) {
                cells.insert((x, y));
            }
        }
        for y in (top + r)..=(bottom - r) {
            for x in left..=right {
                cells.insert((x, y));
            }
        }
        for (cx, cy) in circle_fill_points(left, top, 2 * r) {
            if cx >= left + r || cy >= top + r {
                continue; // Outside the top-left quadrant.
            }
            for (px, py) in [
                (cx, cy),
                (left + right - cx, cy),
                (cx, top + bottom - cy),
                (left + right - cx, top + bottom - cy),
            ] {
                cells.insert((px, py));
            }
        }
        cells
    }

    /// #68 (T5): across sizes, radii and reversed corners the fill equals the
    /// spec's construction cell for cell — the middle cross plus the four
    /// pixel-circle quadrants — so the row-span rasterizer cannot drift from
    /// the definition.
    #[test]
    fn rounded_rect_fill_is_the_cross_plus_the_pixel_circle_quadrants() {
        for &(x0, y0, x1, y1, radius) in &[
            (0, 0, 9, 9, 4),
            (0, 0, 7, 7, 3),
            (0, 0, 9, 5, 3),
            (2, 3, 12, 8, 3),
            (-4, -2, 5, 7, 5),
            (1, 1, 20, 6, 2),
            (0, 0, 3, 9, 1),
            (5, 5, 5, 5, 0),
            (0, 0, 15, 15, 8),
            (0, 0, 9, 9, 99),
            (7, 9, 0, 2, 3),
            (-128, -128, 256, 256, 64),
        ] {
            assert_eq!(
                unique(&rounded_rect_fill_points(x0, y0, x1, y1, radius)),
                oracle_rounded_rect(x0, y0, x1, y1, radius),
                "({x0},{y0})-({x1},{y1}) r={radius}"
            );
        }
    }

    /// #68 (T5): the rounded-rectangle stroke is the 1-cell outline of its
    /// fill — the same four-neighbor definition the circle / ellipse / diamond
    /// strokes lock — for every small size and radius, for clamped oversized
    /// radii, and for the big shapes.
    #[test]
    fn row_convex_rounded_rect_strokes_match_the_four_neighbor_oracle() {
        for width in 1..=16 {
            for height in 1..=12 {
                for radius in 0..=8u32 {
                    let x0 = 2;
                    let y0 = 3;
                    let fill = unique(&rounded_rect_fill_points(
                        x0,
                        y0,
                        x0 + width - 1,
                        y0 + height - 1,
                        radius,
                    ));
                    let stroke = unique(&rounded_rect_stroke_points(
                        x0,
                        y0,
                        x0 + width - 1,
                        y0 + height - 1,
                        radius,
                    ));
                    assert_eq!(
                        stroke,
                        outline_oracle(&fill),
                        "{width}x{height} r={radius} drifted from the 4-neighbor outline"
                    );
                }
            }
        }
        for &(x0, y0, x1, y1, radius) in &[
            (-128, -128, 256, 256, 64),
            (0, 0, 200, 7, 4),
            (0, 0, 9, 9, 99),
            (0, 0, 31, 15, 16),
        ] {
            let fill = unique(&rounded_rect_fill_points(x0, y0, x1, y1, radius));
            let stroke = unique(&rounded_rect_stroke_points(x0, y0, x1, y1, radius));
            assert_eq!(
                stroke,
                outline_oracle(&fill),
                "({x0},{y0})-({x1},{y1}) r={radius}"
            );
        }
    }

    /// #68 (T5): the one-cell ring rounds the corners exactly like the fill
    /// does — the hand-drawn art is derived from the four-neighbor outline
    /// definition alone (10×10 with `radius` 4, 8×8 with `radius` 3).
    #[test]
    fn rounded_rect_stroke_rounds_the_corners_in_one_cell_rings() {
        let stroke = unique(&rounded_rect_stroke_points(0, 0, 9, 9, 4));
        assert_eq!(
            art(&stroke, 0, 0, 10, 10),
            rows(&[
                "..######..",
                ".#......#.",
                "#........#",
                "#........#",
                "#........#",
                "#........#",
                "#........#",
                "#........#",
                ".#......#.",
                "..######..",
            ])
        );

        let stroke = unique(&rounded_rect_stroke_points(0, 0, 7, 7, 3));
        assert_eq!(
            art(&stroke, 0, 0, 8, 8),
            rows(&[
                ".######.", "#......#", "#......#", "#......#", "#......#", "#......#", "#......#",
                ".######.",
            ])
        );
    }

    /// #68 (T5): `radius` 0 draws the plain `rect`, cell for cell, in both
    /// modes — including the degenerate 1×1 / 1×N / N×1 boxes and a radius that
    /// clamps down to 0 — and reversed corners normalize the same way.
    #[test]
    fn rounded_rect_radius_zero_matches_the_plain_rect_cell_for_cell() {
        for &(x0, y0, x1, y1, radius) in &[
            (1, 1, 1, 1, 0),
            (2, 3, 2, 9, 0),
            (2, 3, 9, 3, 0),
            (0, 0, 4, 4, 0),
            (5, 7, 1, 2, 0),
            (-4, -2, 5, 7, 0),
            // A radius that clamps down to 0 on a thin box is the plain rect.
            (0, 0, 9, 0, 5),
            (0, 0, 0, 9, 1),
            (1, 1, 1, 1, 3),
            (2, 3, 2, 9, 2),
        ] {
            assert_eq!(
                sorted(rounded_rect_fill_points(x0, y0, x1, y1, radius)),
                sorted(rect_fill_points(x0, y0, x1, y1)),
                "fill ({x0},{y0})-({x1},{y1}) r={radius}"
            );
            assert_eq!(
                sorted(rounded_rect_stroke_points(x0, y0, x1, y1, radius)),
                sorted(rect_stroke_points(x0, y0, x1, y1)),
                "stroke ({x0},{y0})-({x1},{y1}) r={radius}"
            );
        }
    }

    /// #68 (T5): an oversized `radius` clamps to half the short side instead
    /// of failing — `radius` 99 on the 8×6 box draws exactly the `radius` 3
    /// shape, whose hand-derived art still rounds every corner — and the
    /// clamped result stays a legal rounded rectangle in both modes.
    #[test]
    fn rounded_rect_clamps_the_radius_to_half_the_short_side() {
        assert_eq!(
            art(
                &unique(&rounded_rect_fill_points(0, 0, 7, 5, 99)),
                0,
                0,
                8,
                6
            ),
            rows(&[
                ".######.", "########", "########", "########", "########", ".######.",
            ])
        );
        for radius in [4, 8, 512, u32::MAX] {
            assert_eq!(
                sorted(rounded_rect_fill_points(0, 0, 7, 5, radius)),
                sorted(rounded_rect_fill_points(0, 0, 7, 5, 3)),
                "fill clamps at r={radius}"
            );
            assert_eq!(
                sorted(rounded_rect_stroke_points(0, 0, 7, 5, radius)),
                sorted(rounded_rect_stroke_points(0, 0, 7, 5, 3)),
                "stroke clamps at r={radius}"
            );
        }
    }

    /// #68 (T5): the fill — and with it the one-cell outline — is strictly
    /// symmetric left-right, up-down and diagonally inside the bounding box,
    /// for every box shape and radius.
    #[test]
    fn rounded_rect_fill_is_four_fold_symmetric() {
        for &(x0, y0, x1, y1, radius) in &[
            (0, 0, 9, 9, 4),
            (0, 0, 7, 5, 3),
            (2, 3, 12, 8, 3),
            (0, 0, 15, 15, 8),
            (0, 0, 3, 9, 1),
            (0, 0, 9, 9, 99),
            (0, 0, 12, 7, 5),
            (0, 0, 6, 6, 3),
        ] {
            let width = x1 - x0 + 1;
            let height = y1 - y0 + 1;
            let fill = unique(&rounded_rect_fill_points(x0, y0, x1, y1, radius));
            assert_box_symmetry(&fill, x0, y0, width, height);
            let stroke = unique(&rounded_rect_stroke_points(x0, y0, x1, y1, radius));
            assert_box_symmetry(&stroke, x0, y0, width, height);
        }
    }

    #[test]
    fn clipped_generators_equal_the_unclipped_cells_inside_the_clip() {
        let clips = [
            Clip::new(0, 0, 7, 7),
            Clip::new(2, 3, 9, 11),
            Clip::new(-4, -5, 3, 2),
            Clip::new(-100, -100, 100, 100),
            // Reversed and disjoint rectangles contain no cells.
            Clip::new(6, 6, 5, 5),
            Clip::new(1000, 1000, 1007, 1007),
        ];
        let ellipses = [
            (0, 0, 9, 9),
            (0, 0, 16, 10),
            (3, 4, 7, 4),
            (-2, -3, 31, 32),
            (0, 0, 512, 512),
            (0, 0, 512, 3),
            (0, 0, 3, 512),
            (5, 1, 1, 1),
        ];
        for &(x, y, width, height) in &ellipses {
            let fill = unique(&ellipse_fill_points(x, y, width, height));
            let stroke = unique(&ellipse_stroke_points(x, y, width, height));
            let circle_fill = unique(&circle_fill_points(x, y, width));
            let circle_stroke = unique(&circle_stroke_points(x, y, width));
            for clip in clips {
                assert_eq!(
                    unique(&ellipse_fill_points_clipped(x, y, width, height, clip)),
                    inside_clip(&fill, clip),
                    "fill {width}x{height} at ({x},{y}) clip {clip:?}"
                );
                assert_eq!(
                    unique(&ellipse_stroke_points_clipped(x, y, width, height, clip)),
                    inside_clip(&stroke, clip),
                    "stroke {width}x{height} at ({x},{y}) clip {clip:?}"
                );
                // The circle helpers are the square special case.
                assert_eq!(
                    unique(&circle_fill_points_clipped(x, y, width, clip)),
                    inside_clip(&circle_fill, clip),
                    "circle fill d={width} at ({x},{y}) clip {clip:?}"
                );
                assert_eq!(
                    unique(&circle_stroke_points_clipped(x, y, width, clip)),
                    inside_clip(&circle_stroke, clip),
                    "circle stroke d={width} at ({x},{y}) clip {clip:?}"
                );
            }
        }
        for &(x, y, width, height) in &[
            (2, 3, 1, 1),
            (2, 3, 2, 9),
            (2, 3, 9, 2),
            (2, 3, 17, 11),
            (0, 0, 511, 511),
            (-6, 4, 31, 17),
        ] {
            let fill = unique(&diamond_fill_points(x, y, width, height));
            let stroke = unique(&diamond_stroke_points(x, y, width, height));
            for clip in clips {
                assert_eq!(
                    unique(&diamond_fill_points_clipped(x, y, width, height, clip)),
                    inside_clip(&fill, clip),
                    "diamond fill ({x},{y}) {width}x{height} clip {clip:?}"
                );
                assert_eq!(
                    unique(&diamond_stroke_points_clipped(x, y, width, height, clip)),
                    inside_clip(&stroke, clip),
                    "diamond stroke ({x},{y}) {width}x{height} clip {clip:?}"
                );
            }
        }
        // #66 (T3): the polygon fill and stroke generators clip the same way.
        let polygons: [&[(i32, i32)]; 5] = [
            &[(0, 0), (2, 0), (2, 2), (0, 2)],
            &[(0, 0), (4, 0), (0, 4)],
            &[
                (0, 0),
                (4, 0),
                (4, 4),
                (3, 4),
                (3, 1),
                (1, 1),
                (1, 4),
                (0, 4),
            ],
            &[
                (4, 0),
                (5, 3),
                (8, 4),
                (5, 5),
                (4, 8),
                (3, 5),
                (0, 4),
                (3, 3),
            ],
            &[(0, 0), (1, 1), (2, 2)],
        ];
        for polygon in polygons {
            let fill = unique(&polygon_fill_points(polygon));
            let stroke = unique(&polygon_stroke_points(polygon));
            for clip in clips {
                assert_eq!(
                    unique(&polygon_fill_points_clipped(polygon, clip)),
                    inside_clip(&fill, clip),
                    "polygon fill {polygon:?} clip {clip:?}"
                );
                assert_eq!(
                    unique(&polygon_stroke_points_clipped(polygon, clip)),
                    inside_clip(&stroke, clip),
                    "polygon stroke {polygon:?} clip {clip:?}"
                );
            }
        }
        // #68 (T5): the rounded-rectangle fill and stroke generators clip the
        // same way.
        for &(x0, y0, x1, y1, radius) in &[
            (0, 0, 9, 9, 4),
            (2, 3, 12, 8, 3),
            (-4, -2, 5, 7, 5),
            (0, 0, 7, 5, 99),
            (1, 1, 1, 1, 0),
            (0, 0, 3, 9, 1),
        ] {
            let fill = unique(&rounded_rect_fill_points(x0, y0, x1, y1, radius));
            let stroke = unique(&rounded_rect_stroke_points(x0, y0, x1, y1, radius));
            for clip in clips {
                assert_eq!(
                    unique(&rounded_rect_fill_points_clipped(
                        x0, y0, x1, y1, radius, clip
                    )),
                    inside_clip(&fill, clip),
                    "rounded_rect fill ({x0},{y0})-({x1},{y1}) r={radius} clip {clip:?}"
                );
                assert_eq!(
                    unique(&rounded_rect_stroke_points_clipped(
                        x0, y0, x1, y1, radius, clip
                    )),
                    inside_clip(&stroke, clip),
                    "rounded_rect stroke ({x0},{y0})-({x1},{y1}) r={radius} clip {clip:?}"
                );
            }
        }
    }

    #[test]
    fn clipped_large_shapes_allocate_only_visible_cells() {
        // The unclipped outline is O(perimeter), never O(area).
        assert!(circle_stroke_points(0, 0, 512).len() < 8 * 512);
        assert!(circle_fill_points(0, 0, 512).len() > 8 * 512);

        let visible = Clip::new(0, 0, 7, 7);
        // A 512 disk whose left rim crosses the visible rows: only the clipped
        // pieces of 8 rows are generated, at most six segments per row.
        let rim = ellipse_stroke_points_clipped(0, -252, 512, 512, visible);
        assert!(!rim.is_empty(), "fixture should show part of the rim");
        assert!(
            rim.len() <= 6 * 8,
            "clipped stroke kept {} points",
            rim.len()
        );

        // A disk covering the clip yields exactly the visible cells.
        assert_eq!(
            ellipse_fill_points_clipped(-256, -256, 512, 512, visible).len(),
            8 * 8
        );
        // A disk entirely outside the clip allocates nothing.
        assert!(ellipse_fill_points_clipped(0, 0, 512, 512, visible).is_empty());
        assert!(ellipse_stroke_points_clipped(0, 0, 512, 512, visible).is_empty());

        // Same bounds for a maximal diamond centered on the visible area.
        assert_eq!(
            diamond_fill_points_clipped(-127, -127, 255, 255, visible).len(),
            8 * 8
        );
        let tip = Clip::new(248, 124, 255, 131);
        let edge = diamond_stroke_points_clipped(0, 0, 255, 255, tip);
        assert!(
            !edge.is_empty(),
            "fixture should show part of the diamond edge"
        );
        assert!(
            edge.len() <= 6 * 8,
            "clipped diamond stroke kept {} points",
            edge.len()
        );
    }

    #[test]
    fn curves_stay_gap_free_from_start_to_end() {
        let quad = quadratic_bezier_points(0, 12, 8, 0, 16, 12);
        assert!(is_8_connected_path(&quad), "quadratic Bezier has a gap");
        assert!(quad.contains(&(0, 12)) && quad.contains(&(16, 12)));

        let cubic = cubic_bezier_points((0, 16), (0, 0), (16, 0), (16, 16));
        assert!(is_8_connected_path(&cubic), "cubic Bezier has a gap");
        assert!(cubic.contains(&(0, 16)) && cubic.contains(&(16, 16)));

        let spline = catmull_rom_points(&[(0, 16), (4, 0), (12, 16), (16, 4)]);
        assert!(is_8_connected_path(&spline), "Catmull-Rom has a gap");
        assert!(spline.contains(&(0, 16)));
        assert!(spline.contains(&(16, 4)));

        // Curves must not paint a solid blob (no unnecessary bulk).
        let area = 17 * 17;
        assert!(unique(&quad).len() * 2 < area);
        assert!(unique(&cubic).len() * 2 < area);
        assert!(unique(&spline).len() * 2 < area);
    }

    // --- Curve sampling: symmetric step counts and tangent-aware splines ---

    #[test]
    fn bezier_step_estimates_do_not_depend_on_path_direction() {
        let quadratics = [
            (0, 0, 8, 0, 8, 8),
            (0, 12, 8, 0, 16, 12),
            (2, 9, 14, 3, 5, 17),
            (-3, 4, 7, -2, 11, 6),
        ];
        for &(x0, y0, cx, cy, x1, y1) in &quadratics {
            let forward = quadratic_bezier_steps((x0, y0), (cx, cy), (x1, y1));
            let reversed = quadratic_bezier_steps((x1, y1), (cx, cy), (x0, y0));
            assert_eq!(
                forward, reversed,
                "quadratic steps differ for ({x0},{y0}) ({cx},{cy}) ({x1},{y1})"
            );
            let a = quadratic_bezier_points(x0, y0, cx, cy, x1, y1);
            let b = quadratic_bezier_points(x1, y1, cx, cy, x0, y0);
            assert!(
                a.len().abs_diff(b.len()) <= 2,
                "quadratic sample count {} vs {} for ({x0},{y0}) ({cx},{cy}) ({x1},{y1})",
                a.len(),
                b.len()
            );
            let diff = cell_difference(&a, &b);
            assert!(
                diff <= 2,
                "quadratic trajectories differ by {diff} cells for \
                 ({x0},{y0}) ({cx},{cy}) ({x1},{y1})"
            );
        }

        let cubics = [
            ((0, 8), (0, 0), (8, 0), (8, 8)),
            ((1, 14), (3, 2), (13, 2), (15, 14)),
            ((-2, 5), (4, -3), (10, 13), (16, 4)),
        ];
        for &(p0, c1, c2, p1) in &cubics {
            let forward = cubic_bezier_steps(p0, c1, c2, p1);
            let reversed = cubic_bezier_steps(p1, c2, c1, p0);
            assert_eq!(
                forward, reversed,
                "cubic steps differ for {p0:?} {c1:?} {c2:?} {p1:?}"
            );
            let a = cubic_bezier_points(p0, c1, c2, p1);
            let b = cubic_bezier_points(p1, c2, c1, p0);
            assert!(
                a.len().abs_diff(b.len()) <= 2,
                "cubic sample count {} vs {} for {p0:?} {p1:?}",
                a.len(),
                b.len()
            );
            let diff = cell_difference(&a, &b);
            assert!(
                diff <= 2,
                "cubic trajectories differ by {diff} cells for {p0:?} {c1:?} {c2:?} {p1:?}"
            );
        }
    }

    #[test]
    fn catmull_rom_keeps_sampling_when_adjacent_waypoints_coincide() {
        // p1 == p2, while both neighbors are far away: the old chord-only
        // span collapsed this segment to the 4-step floor.
        let waypoints = [(0, 16), (16, 0), (16, 0), (32, 16)];
        let steps =
            catmull_rom_segment_steps(waypoints[0], waypoints[1], waypoints[2], waypoints[3]);
        assert!(steps >= 16, "coincident segment collapsed to {steps} steps");
        let path = catmull_rom_points(&waypoints);
        assert!(path.len() >= 16, "collapsed to {} samples", path.len());
        assert!(is_8_connected_path(&path), "coincident segment has gaps");
        for waypoint in waypoints {
            assert!(path.contains(&waypoint), "missing waypoint {waypoint:?}");
        }
        // The segment must bow off its (degenerate) chord instead of
        // collapsing onto the coincident endpoint.
        assert!(
            path.iter().any(|&(x, y)| (x - 16).abs() <= 2 && y < -1),
            "coincident segment stayed on the chord: {path:?}"
        );

        // Nearly coincident waypoints: still far more than the 4-step floor.
        let nearly = [(0, 16), (16, 0), (17, 0), (32, 16)];
        let steps = catmull_rom_segment_steps(nearly[0], nearly[1], nearly[2], nearly[3]);
        assert!(steps >= 16, "nearly coincident segment has {steps} steps");
        let path = catmull_rom_points(&nearly);
        assert!(path.len() >= 16);
        assert!(is_8_connected_path(&path));
        for waypoint in nearly {
            assert!(path.contains(&waypoint), "missing waypoint {waypoint:?}");
        }

        // The per-segment cap still bounds the allocation.
        assert!(catmull_rom_segment_steps((0, 100_000), (0, 0), (1, 0), (100_000, 100_000)) <= 512);
    }

    #[test]
    fn curve_samples_never_repeat_a_consecutive_cell() {
        let curves = [
            quadratic_bezier_points(0, 12, 8, 0, 16, 12),
            cubic_bezier_points((0, 16), (0, 0), (16, 0), (16, 16)),
            catmull_rom_points(&[(0, 16), (4, 0), (12, 16), (16, 4)]),
            catmull_rom_points(&[(2, 2), (2, 2), (10, 10), (10, 10), (18, 2)]),
            catmull_rom_points(&[(0, 0), (0, 0), (8, 8)]),
        ];
        for curve in curves {
            assert!(!curve.is_empty());
            assert!(is_8_connected_path(&curve), "gap in {curve:?}");
            assert!(
                curve.windows(2).all(|w| w[0] != w[1]),
                "consecutive duplicate cell in {curve:?}"
            );
        }
    }

    // --- Curve fill (#67, T4): closed sampled path, even-odd fill + outline ---

    /// #67 (T4): closing the sampled curve fills the loop and never drops a
    /// thin petal or a tip. The literal art is hand-derived: the quadratic
    /// `x(t) = 4t, y(t) = 4t(1 - t)` over 32 exact binary-fraction samples
    /// rounds to the arc `(0,0) (1,0) (1,1) (2,1) (3,1) (4,0)` and the closing
    /// edge retraces row 0, so the plain even-odd fill of the same sampled
    /// polyline keeps only the three centers between the arc's two row-0
    /// crossings — the tips `(0,0) (4,0)` and the arc `(1,1) (2,1) (3,1)` are
    /// exactly the closed outline's contribution. The straight case is the
    /// degenerate petal: `x(t) = 8t` on row 0, whose collinear polygon fill is
    /// empty (the T3 degenerate rule) and whose whole row is outline.
    #[test]
    fn curve_fill_closes_the_sampled_path_and_keeps_thin_petal_tips() {
        let straight = [(0, 0), (4, 0), (8, 0)];
        assert!(polygon_fill_points(&curve_path_points(&straight)).is_empty());
        assert_eq!(
            art(&unique(&curve_fill_points(&straight)), 0, 0, 9, 1),
            rows(&["#########"])
        );
        let petal = [(0, 0), (2, 2), (4, 0)];
        assert_eq!(
            art(
                &unique(&polygon_fill_points(&curve_path_points(&petal))),
                0,
                0,
                5,
                2
            ),
            rows(&[".###.", "....."])
        );
        assert_eq!(
            art(&unique(&curve_fill_points(&petal)), 0, 0, 5, 2),
            rows(&["#####", ".###."])
        );
    }

    /// #67 (T4): the closed curve fill is exactly the spec composition — the
    /// polygon even-odd fill of the sampled polyline plus every cell of its
    /// closed outline (the sampled polyline cells and the head-to-tail closing
    /// edge's Bresenham cells). Locking the composition keeps a later rewrite
    /// from dropping the outline half (which is what keeps thin petals and
    /// tips) or from feeding the raw path points instead of the sampled
    /// polyline to the scanline. One case per curve kind: quadratic Bezier,
    /// cubic Bezier and the Catmull-Rom spline.
    #[test]
    fn curve_fill_is_the_polygon_fill_plus_the_closed_outline_cells() {
        for points in [
            &[(0, 0), (4, 4), (8, 0)][..],
            &[(0, 0), (0, 6), (6, 6), (6, 0)][..],
            &[(4, 0), (8, 3), (7, 8), (1, 8), (0, 3)][..],
        ] {
            let sampled = curve_path_points(points);
            let mut expected = unique(&polygon_fill_points(&sampled));
            expected.extend(unique(&polygon_stroke_points(&sampled)));
            assert_eq!(unique(&curve_fill_points(points)), expected, "{points:?}");
        }
    }

    /// #67 (T4): the cubic bulb fills inside and keeps the rounded bottom
    /// sample the even-odd scanline cannot see — the deepest sample lands
    /// exactly on `(3.0, 4.5)` and rounds to the single cell `(3, 5)` below
    /// every scanline of the bulb, so only the outline half of the composition
    /// keeps it. The hand-picked cells keep 1+ cells of margin from the
    /// sampled walls: the two middle rows are inside the U, the outside cells
    /// sit past the last scanline or past the side walls.
    #[test]
    fn curve_fill_fills_inside_the_cubic_bulb_and_keeps_the_rounded_tip() {
        let points = [(0, 0), (0, 6), (6, 6), (6, 0)];
        let fill = unique(&curve_fill_points(&points));
        for inside in [(3, 1), (3, 2), (2, 2), (4, 2), (3, 5)] {
            assert!(fill.contains(&inside), "missing cell {inside:?}");
        }
        for outside in [(0, 5), (6, 5), (3, 6), (0, 6), (6, 6)] {
            assert!(!fill.contains(&outside), "leaked into {outside:?}");
        }
        // The union never drops a silhouette cell of the sampled path.
        for cell in curve_path_points(&points) {
            assert!(fill.contains(&cell), "silhouette cell {cell:?} dropped");
        }
    }

    /// #67 (T4): the closed Catmull-Rom loop fills inside. The loop runs
    /// through the pentagon `(4,0) (8,3) (7,8) (1,8) (0,3)` and closes on the
    /// chord `(0,3) → (4,0)`; the sampled silhouette deviates from it by less
    /// than a cell, so the hand-picked cells keep 1+ cells of margin — the two
    /// middle rows are inside, the outsides are past the chord, past the left
    /// wall and past the right wall.
    #[test]
    fn curve_fill_fills_inside_the_catmull_rom_loop() {
        let points = [(4, 0), (8, 3), (7, 8), (1, 8), (0, 3)];
        let fill = unique(&curve_fill_points(&points));
        for inside in [(4, 4), (4, 6)] {
            assert!(fill.contains(&inside), "missing cell {inside:?}");
        }
        for outside in [(0, 0), (0, 9), (9, 4)] {
            assert!(!fill.contains(&outside), "leaked into {outside:?}");
        }
        for cell in curve_path_points(&points) {
            assert!(fill.contains(&cell), "silhouette cell {cell:?} dropped");
        }
    }

    /// #67 (T4): the clipped form returns exactly the unclipped cells that
    /// fall inside the clip, like every other clipped generator.
    #[test]
    fn curve_fill_clipped_returns_only_the_cells_inside_the_clip() {
        let points = [(0, 0), (2, 2), (4, 0)];
        let clip = Clip::new(1, 0, 3, 1);
        let expected: HashSet<(i32, i32)> = unique(&curve_fill_points(&points))
            .into_iter()
            .filter(|&(x, y)| clip.contains(x, y))
            .collect();
        assert_eq!(unique(&curve_fill_points_clipped(&points, clip)), expected);
    }
}
