use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Cursor;
use std::num::NonZeroU8;

use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba, imageops::FilterType};

use crate::palette::{self, BeadId, Color, PalettePack};
use crate::shapes;

pub const MAX_SIZE: u32 = 128;
pub const SCALE: u32 = 8;
/// Diameters and ellipse axes larger than this are capped before rasterization.
/// Same order of magnitude as the old radius cap of 256 (`diameter = 2×radius + 1`).
/// The pixel diamond's bounding-box sides clamp to the same scale.
pub const MAX_AXIS: u32 = 512;
/// Maximum vertices of one polygon. The `polygon` op's `points` publishes the
/// same bound as its schema `maxItems` (with `minItems` 3 mirrored by
/// [`Canvas::paint_polygon`]'s rejection), so the runtime contract and the
/// wire schema cannot drift apart.
pub const MAX_POLYGON_POINTS: usize = 1024;
/// Smallest geometry coordinate the drawing contract accepts: the bounded
/// signed cell range is `-MAX_SIZE..=2 * MAX_SIZE`, so a coordinate may sit a
/// whole canvas to the left of or above the origin.
pub const COORD_MIN: i32 = -(MAX_SIZE as i32);
/// Largest geometry coordinate the drawing contract accepts.
pub const COORD_MAX: i32 = (2 * MAX_SIZE) as i32;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum BrushSize {
    #[default]
    One = 1,
    Two = 2,
    Four = 4,
    Eight = 8,
}

impl BrushSize {
    /// Parse `1` / `2` / `4` / `8`. Missing input defaults to 1.
    pub fn parse(input: Option<u32>) -> Result<Self, CanvasError> {
        match input {
            None | Some(1) => Ok(Self::One),
            Some(2) => Ok(Self::Two),
            Some(4) => Ok(Self::Four),
            Some(8) => Ok(Self::Eight),
            Some(size) => Err(CanvasError::InvalidBrush { size }),
        }
    }

    pub fn size(self) -> u32 {
        self as u32
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelUpdate {
    pub x: i32,
    pub y: i32,
    pub color: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasError {
    InvalidSize {
        width: u32,
        height: u32,
    },
    InvalidBrush {
        size: u32,
    },
    OutOfBounds {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    /// A geometry coordinate outside the accepted `COORD_MIN..=COORD_MAX`
    /// interval. Inside that interval the footprint clips at the canvas edges;
    /// outside it the whole call is rejected before anything is written.
    CoordinateOutOfRange {
        x: i32,
        y: i32,
    },
    UnknownColor {
        color: String,
        pack: &'static PalettePack,
    },
    InvalidOp {
        message: String,
    },
    EmptyUndo,
}

impl std::fmt::Display for CanvasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSize { width, height } => {
                write!(
                    f,
                    "图纸尺寸无效：{width}x{height}，宽和高必须在 1..={MAX_SIZE} 之间"
                )
            }
            Self::InvalidBrush { size } => {
                write!(f, "笔刷大小无效：{size}。只允许 1、2、4、8。")
            }
            Self::OutOfBounds {
                x,
                y,
                width,
                height,
            } => {
                write!(
                    f,
                    "坐标越界：({x}, {y}) 不在 0..{width} x 0..{height} 范围内"
                )
            }
            Self::CoordinateOutOfRange { x, y } => {
                write!(
                    f,
                    "坐标超出允许范围：({x}, {y})。几何图元坐标必须在 {COORD_MIN}..={COORD_MAX} 之间；范围内的负坐标与右下越界自动裁剪，范围外整次拒绝、画布不变。"
                )
            }
            Self::UnknownColor { color, pack } => {
                write!(
                    f,
                    "未知颜色「{color}」。当前色卡包为 {}（pack_id={}），请使用该色卡包中的中文名或 MARD 色号。调用 list_colors 查看完整列表。",
                    pack.name, pack.pack_id
                )?;
                // Every unknown-color entry point (batch pre-validation, the
                // ops execution path, `background_color`) shares this text, so
                // the closest locked-pack candidates show up everywhere.
                let suggestions = palette::suggest_colors(pack, color);
                if suggestions.is_empty() {
                    write!(f, "没有相近的候选色号。")
                } else {
                    write!(f, "最接近的候选：{}。", suggestions.join("、"))
                }
            }
            Self::InvalidOp { message } => {
                write!(f, "{message}")
            }
            Self::EmptyUndo => {
                write!(f, "没有可撤回的绘制步骤。")
            }
        }
    }
}

impl std::error::Error for CanvasError {}

/// Result of [`Canvas::copy_region`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionOutcome {
    /// False when the transplant would not change any cell.
    pub changed: bool,
    /// Cells whose bead code changed. Zero when `changed` is false.
    pub written: usize,
    /// Normalized inclusive source bounds.
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    /// Inclusive destination bounds after clipping to the canvas: exactly the
    /// cells the copy could reach. All zero when `dest_clipped_empty` is true.
    pub nx0: u32,
    pub ny0: u32,
    pub nx1: u32,
    pub ny1: u32,
    /// True when the destination rectangle missed the canvas entirely: nothing
    /// is written, and the batch reports a non-blocking warning.
    pub dest_clipped_empty: bool,
}

/// Result of [`Canvas::mirror_region`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MirrorOutcome {
    /// Cells whose bead code changed. Zero when the mirror would not change any
    /// cell: nothing is written then and no undo step is recorded.
    pub written: usize,
    /// Normalized inclusive source bounds: the whole canvas half when no region
    /// was given, otherwise the normalized region rectangle.
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    /// True when every mirrored target cell fell outside the canvas: nothing is
    /// written, and the batch reports a non-blocking warning. This is the only
    /// warning trigger — a mirror that clips partially or changes nothing stays
    /// quiet.
    pub dest_clipped_empty: bool,
}

/// Result of [`Canvas::outline_region`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutlineOutcome {
    /// Cells rewritten to the outline color. Zero when `color` and `background`
    /// resolve to one target or when no ring cell exists: nothing is written
    /// then and no undo step is recorded.
    pub written: usize,
    /// Normalized inclusive scan bounds: the whole canvas when no region was
    /// given, otherwise the normalized region rectangle.
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Maximum number of undo snapshots kept per canvas.
///
/// A one-way history for accidental strokes in one conversation round: pushing
/// past the cap evicts the oldest step from the front.
pub const MAX_UNDO: usize = 16;

/// Result of [`Canvas::replace_color`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplaceOutcome {
    /// Cells whose bead value changed. Zero when nothing was rewritten, which
    /// happens when `from` and `to` resolve to the same target or when no cell
    /// in the scanned area matched.
    pub written: usize,
    /// Normalized inclusive bounds of the scanned area: the whole canvas when
    /// no region was given, otherwise the normalized region rectangle.
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Result of [`Canvas::paint_grid`] and [`Canvas::paint_sprite`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridOutcome {
    /// Distinct canvas cells written; blocks clipped away are not counted.
    pub written: usize,
    /// Non-skip marks the matrix asked for (the `.` skips excluded), before
    /// clipping. Zero means the matrix asked for nothing at all.
    pub requested: usize,
}

/// Maximum number of cells one [`Canvas::inspect`] region read-back may cover.
///
/// 32×32 = 1024 cells keeps one matrix read-back small enough that a single
/// call cannot flood the caller's context with a whole 128×128 grid.
pub const MAX_INSPECT_AREA: u32 = 1024;

/// Result of [`Canvas::inspect`]: the read-only canvas summary and, when a
/// region was given, that region's cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectOutcome {
    pub width: u32,
    pub height: u32,
    /// The color-card pack locked at canvas creation time.
    pub pack: &'static PalettePack,
    /// Undo steps currently available.
    pub undo_steps: usize,
    /// Distinct canonical bead codes present on the canvas.
    pub used_colors: usize,
    /// Total beads placed; empty cells (空格) are not counted.
    pub total_beads: usize,
    /// `(code, count)` of every used color, in locked-palette order.
    pub counts: Vec<(&'static str, usize)>,
    /// The normalized region read-back, when one was requested.
    pub region: Option<RegionMatrix>,
}

impl InspectOutcome {
    /// Bounds a grid preview draws: the requested region, or the whole canvas.
    pub fn preview_bounds(&self) -> [u32; 4] {
        match &self.region {
            Some(region) => region.bounds(),
            None => [0, 0, self.width - 1, self.height - 1],
        }
    }
}

/// One region read-back of [`Canvas::inspect`]: normalized inclusive bounds and
/// one canonical bead code per cell in row-major order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionMatrix {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    /// Row-major canonical bead codes; `None` is an empty cell (空格).
    pub cells: Vec<Option<&'static str>>,
}

impl RegionMatrix {
    pub fn width(&self) -> u32 {
        self.x1 - self.x0 + 1
    }

    pub fn height(&self) -> u32 {
        self.y1 - self.y0 + 1
    }

    /// Normalized inclusive bounds `[x0, y0, x1, y1]`.
    pub fn bounds(&self) -> [u32; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }

    /// Row/column-numbered matrix text: 0-based absolute coordinates on both
    /// axes, one canonical bead code per cell and `-` for an empty cell (空格).
    ///
    /// Every field is right-aligned to one fixed width — canonical bead codes
    /// are at most three characters and 0-based coordinates at most three
    /// digits on a 128-cell canvas — so each code sits under its column number,
    /// row labels line up on the left, and one column keeps the same character
    /// offset in every row and every call.
    pub fn matrix_text(&self) -> String {
        const CELL_W: usize = 4;
        let width = self.width() as usize;
        let label_w = self.y1.to_string().len();
        let mut lines = Vec::with_capacity(self.height() as usize + 1);
        let mut header = " ".repeat(label_w + 1);
        for x in self.x0..=self.x1 {
            header.push_str(&format!("{x:>CELL_W$}"));
        }
        lines.push(header);
        for row in 0..self.height() as usize {
            let mut line = format!(
                "{y:>label_w$} ",
                y = self.y0 + row as u32,
                label_w = label_w
            );
            for col in 0..width {
                let code = self.cells[row * width + col].unwrap_or("-");
                line.push_str(&format!("{code:>CELL_W$}"));
            }
            lines.push(line);
        }
        lines.join("\n")
    }
}

/// One grid cell.
///
/// `None` is an empty cell (空格, no bead). `Some(color_idx)` stores the
/// bead's frozen 1-based index inside the pack locked at canvas creation
/// time — the `color_idx` half of the stable `(pack_id, color_idx)` bead
/// identity ([`BeadId`]), with the canvas carrying the `pack_id` half. Both
/// halves come from the locked pack, so the canonical bead code and its RGB
/// are read back through it and cannot drift apart.
type Cell = Option<NonZeroU8>;

/// Turn a frozen pack `color_idx` into a stored cell value.
fn cell_from_idx(color_idx: u8) -> Cell {
    Some(NonZeroU8::new(color_idx).expect("color_idx 0 is the empty cell, stored as None"))
}

#[derive(Debug, Clone)]
struct Snapshot {
    cells: Vec<Cell>,
}

/// The mirror map of one open `symmetry` (对称绘制作用域) scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymmetryAxis {
    /// `(gx, gy)` mirrors to `(cx2 - gx, gy)`.
    X,
    /// `(gx, gy)` mirrors to `(gx, cy2 - gy)`.
    Y,
    /// Both directions at once: the four quadrant positions.
    Both,
}

/// One open `symmetry` scope: its mirror map plus the writes captured since
/// the last [`Canvas::sync_symmetry`].
///
/// While the scope is open every cell write is recorded in every open frame —
/// including a repaint of the bead already in the cell and a clear to 空格 —
/// and the sync writes each recorded value to its symmetric position(s), so
/// any child operation gets the symmetric semantics for free. Nested scopes
/// stack: an inner scope's mirror writes are ordinary writes that the outer
/// frame captures in turn.
#[derive(Debug, Clone)]
struct SymmetryFrame {
    axis: SymmetryAxis,
    /// The doubled axis position: `round(center_x * 2)`.
    cx2: i32,
    /// The doubled axis position: `round(center_y * 2)`.
    cy2: i32,
    /// Captured writes in write order: `(gx, gy, value)`.
    writes: Vec<(i32, i32, Cell)>,
    /// Every distinct cell this scope wrote, children and mirror syncs alike.
    touched: BTreeSet<(i32, i32)>,
}

#[derive(Debug, Clone)]
pub struct Canvas {
    width: u32,
    height: u32,
    /// The color-card pack locked at creation time: with the cells' frozen
    /// `color_idx` it forms each cell's stable `(pack_id, color_idx)` bead
    /// identity. Nothing assumes there is only ever one pack.
    pack: &'static PalettePack,
    /// One entry per grid cell: empty, or an entry of the locked palette.
    ///
    /// The single source of truth for occupancy, canonical bead code and RGB.
    cells: Vec<Cell>,
    /// One snapshot per undo step, oldest at the front.
    ///
    /// Capped at [`MAX_UNDO`]: pushing past the cap evicts the oldest step from
    /// the front, and [`Canvas::undo`] pops the newest one from the back. The
    /// history is one-directional — there is no replay path behind it.
    undo: VecDeque<Snapshot>,
    /// Pre-batch state, held while [`Canvas::begin_batch`] is active so the
    /// whole batch collapses into one undo step on [`Canvas::end_batch`].
    pending_batch: Option<Snapshot>,
    /// Whether this batch changed any cell.
    batch_wrote: bool,
    /// The stack of open `symmetry` scopes, innermost last. Always empty
    /// outside one `symmetry` op — the scope lives in the call, never in the
    /// canvas state (ADR-0001).
    symmetry: Vec<SymmetryFrame>,
}

/// Read-only snapshot of the current frame, without undo history or batch state.
///
/// [`Canvas::frame`] copies the current grid into this type so an export path
/// can drop the canvas lock and encode afterwards. It stores the same cell
/// values as [`Canvas`] (the locked pack's frozen `color_idx`), so
/// [`Self::code_at`] and [`Self::rgb_at`] are O(1) reads through the same
/// locked pack with no per-cell color lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasFrame {
    width: u32,
    height: u32,
    pack: &'static PalettePack,
    cells: Vec<Cell>,
}

impl CanvasFrame {
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The color-card pack locked at canvas creation time.
    pub fn pack(&self) -> &'static PalettePack {
        self.pack
    }

    /// The stable bead identity in one cell: [`BeadId::EMPTY`] for 空格,
    /// otherwise the locked pack plus the cell's frozen `color_idx`.
    ///
    /// The snapshot-to-grid seam the session log hashes through (#80 (T3)):
    /// a frame's `width × height` identities are exactly the `canvas_sha256`
    /// preimage cells.
    pub fn bead_at(&self, index: usize) -> Option<BeadId> {
        self.cells.get(index).copied().map(|cell| {
            self.pack
                .bead_id(cell.map_or(0, |color_idx| color_idx.get()))
        })
    }

    /// Canonical bead code stored in one cell, or `None` for an empty cell.
    pub fn code_at(&self, index: usize) -> Option<&'static str> {
        self.color_at(index).map(|color| color.code)
    }

    /// RGB of the bead stored in one cell, or `None` for an empty cell.
    pub fn rgb_at(&self, index: usize) -> Option<[u8; 3]> {
        self.color_at(index).map(|color| color.rgb)
    }

    fn color_at(&self, index: usize) -> Option<&'static Color> {
        self.cells
            .get(index)
            .copied()
            .and_then(|cell| color_of_cell(self.pack, cell))
    }

    /// Render this frame at [`SCALE`] with nearest-neighbor scaling.
    pub fn encode_png_8x(&self) -> Result<Vec<u8>, image::ImageError> {
        encode_png_8x_from(self.width, self.height, |index| self.rgb_at(index))
    }
}

/// Locked pack entry behind a stored cell, or `None` for an empty cell.
fn color_of_cell(pack: &PalettePack, cell: Cell) -> Option<&'static Color> {
    pack.color_at(cell?.get())
}

/// Validated grid length. The size is checked before any color is resolved or
/// any grid is allocated.
fn cell_count(width: u32, height: u32) -> Result<usize, CanvasError> {
    if !(1..=MAX_SIZE).contains(&width) || !(1..=MAX_SIZE).contains(&height) {
        return Err(CanvasError::InvalidSize { width, height });
    }
    Ok((width as usize)
        .checked_mul(height as usize)
        .expect("width and height are capped at MAX_SIZE"))
}

/// The stored cell for the locked pack's white bead (H2).
fn white_cell(pack: &PalettePack) -> Cell {
    let (color_idx, _) = pack.resolve("H2").expect("H2 exists in mard-221");
    cell_from_idx(color_idx)
}

/// Accept one geometry coordinate pair inside `COORD_MIN..=COORD_MAX`.
///
/// The interval is the drawing contract's bounded signed cell range: inside
/// it, negative and slightly overhanging coordinates clip at the canvas edges;
/// outside it the whole call is rejected before a single point is rasterized,
/// so an out-of-range call can never touch the canvas.
fn require_geometry_coord(x: i32, y: i32) -> Result<(), CanvasError> {
    if !(COORD_MIN..=COORD_MAX).contains(&x) || !(COORD_MIN..=COORD_MAX).contains(&y) {
        return Err(CanvasError::CoordinateOutOfRange { x, y });
    }
    Ok(())
}

impl Canvas {
    pub fn new(width: u32, height: u32, pack: &'static PalettePack) -> Result<Self, CanvasError> {
        let len = cell_count(width, height)?;
        let white = white_cell(pack);
        Ok(Self {
            width,
            height,
            pack,
            cells: vec![white; len],
            undo: VecDeque::new(),
            pending_batch: None,
            batch_wrote: false,
            symmetry: Vec::new(),
        })
    }

    pub fn new_empty(
        width: u32,
        height: u32,
        pack: &'static PalettePack,
    ) -> Result<Self, CanvasError> {
        let mut canvas = Self::new(width, height, pack)?;
        canvas.cells.fill(None);
        Ok(canvas)
    }

    /// Fill a new canvas's initial cells with one pack color.
    ///
    /// The size is validated, then the color resolved, and only then is the
    /// whole grid allocated once and filled with the target bead. An invalid
    /// size or color therefore never builds a throwaway canvas. The result has
    /// an empty undo history.
    pub fn new_with_color(
        width: u32,
        height: u32,
        pack: &'static PalettePack,
        color: &str,
    ) -> Result<Self, CanvasError> {
        let len = cell_count(width, height)?;
        let (color_idx, _) = pack
            .resolve(color)
            .ok_or_else(|| CanvasError::UnknownColor {
                color: color.to_string(),
                pack,
            })?;
        let fill = cell_from_idx(color_idx);
        Ok(Self {
            width,
            height,
            pack,
            cells: vec![fill; len],
            undo: VecDeque::new(),
            pending_batch: None,
            batch_wrote: false,
            symmetry: Vec::new(),
        })
    }

    /// Canonical bead code stored in one cell, or `None` for an empty cell.
    ///
    /// O(1): the cell holds the locked palette index, so no color lookup runs.
    /// Export paths read a [`CanvasFrame`] instead, so it never copies the undo
    /// history; this per-cell seam stays for tests.
    #[cfg(test)]
    pub fn code_at(&self, index: usize) -> Option<&'static str> {
        self.color_at(index).map(|color| color.code)
    }

    /// RGB of the bead stored in one cell, or `None` for an empty cell.
    ///
    /// Empty cells and `H2` beads stay distinct even though they share a display
    /// color. O(1): the cell holds the locked palette index. Production exports
    /// read a [`CanvasFrame`] snapshot instead; this seam stays for tests.
    #[cfg(test)]
    pub fn rgb_at(&self, index: usize) -> Option<[u8; 3]> {
        self.color_at(index).map(|color| color.rgb)
    }

    /// One canonical bead code per cell, in row-major order.
    ///
    /// Materializes the whole grid for unit tests. Production never copies it:
    /// the 8x preview and the pattern sheet read single cells through
    /// [`CanvasFrame::code_at`] / [`CanvasFrame::rgb_at`], and the transplant
    /// writes its planned grid copy directly.
    #[cfg(test)]
    pub fn codes(&self) -> Vec<Option<&'static str>> {
        self.cells
            .iter()
            .map(|&cell| self.color_of(cell).map(|color| color.code))
            .collect()
    }

    /// Locked pack entry behind a stored cell, or `None` for an empty cell.
    fn color_of(&self, cell: Cell) -> Option<&'static Color> {
        color_of_cell(self.pack, cell)
    }

    /// Locked palette entry at a cell index, or `None` for an empty cell.
    #[cfg(test)]
    fn color_at(&self, index: usize) -> Option<&'static Color> {
        self.cells
            .get(index)
            .copied()
            .and_then(|cell| self.color_of(cell))
    }

    /// Resolve one bead color against the locked pack into its stored cell.
    fn resolve_cell(&self, input: &str) -> Result<Cell, CanvasError> {
        self.pack
            .resolve(input)
            .map(|(color_idx, _)| cell_from_idx(color_idx))
            .ok_or_else(|| CanvasError::UnknownColor {
                color: input.to_string(),
                pack: self.pack,
            })
    }

    /// Resolve one tool color that may be `-` for an empty cell (空格).
    ///
    /// Everything else goes through [`Self::resolve_cell`]; the trimmed `-` is
    /// the empty-cell spelling shared by the nine geometry primitives and the
    /// `pixels`, `flood_fill` and `replace_color` operations, never an H2 white
    /// bead.
    fn resolve_optional_cell(&self, input: &str) -> Result<Cell, CanvasError> {
        if input.trim() == "-" {
            Ok(None)
        } else {
            self.resolve_cell(input)
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The color-card pack locked at creation time.
    pub fn pack(&self) -> &'static PalettePack {
        self.pack
    }

    /// The stable bead identity of one cell by index: [`BeadId::EMPTY`] for
    /// 空格, otherwise the locked pack's `pack_id` with the cell's frozen
    /// `color_idx`. This seam stays for tests; production exports read codes
    /// and RGB through a [`CanvasFrame`] snapshot.
    #[cfg(test)]
    pub fn bead_at(&self, index: usize) -> Option<BeadId> {
        self.cells
            .get(index)
            .copied()
            .map(|cell| self.bead_of(cell))
    }

    /// The stable bead identity stored in one cell: the locked pack plus the
    /// cell's frozen `color_idx`, or [`BeadId::EMPTY`] for 空格.
    fn bead_of(&self, cell: Cell) -> BeadId {
        self.pack
            .bead_id(cell.map_or(0, |color_idx| color_idx.get()))
    }

    /// Copy the current frame for export.
    ///
    /// The copy holds the width, height, locked pack and current cells, but
    /// no undo history and no batch state. Export paths can therefore release
    /// the canvas lock before encoding.
    pub fn frame(&self) -> CanvasFrame {
        CanvasFrame {
            width: self.width,
            height: self.height,
            pack: self.pack,
            cells: self.cells.clone(),
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            cells: self.cells.clone(),
        }
    }

    /// Pre-write state to commit later as one undo step.
    ///
    /// Returns `None` inside a batch: the snapshot taken by
    /// [`Canvas::begin_batch`] already covers every op in the batch, and
    /// [`Canvas::end_batch`] decides whether that one step is kept.
    fn undo_snapshot(&self) -> Option<Snapshot> {
        if self.pending_batch.is_some() {
            return None;
        }
        Some(self.snapshot())
    }

    /// Commit a snapshot taken before a write.
    ///
    /// Callers take the snapshot up front, then commit only once the write has
    /// actually written a cell. This is why a draw that is fully clipped never
    /// pushes a step: it cannot evict the oldest snapshot when the history is
    /// already full, and there is no "push, then pop" pair to keep in sync.
    fn commit_undo(&mut self, snapshot: Option<Snapshot>) {
        if let Some(snapshot) = snapshot {
            self.push_undo_step(snapshot);
        }
    }

    /// Commit one new undo step.
    ///
    /// The single entry point for a drawing commit: every tool that records an
    /// undo step goes through here (directly or through [`Canvas::end_batch`]).
    /// Error paths, zero-change calls and [`Canvas::abort_batch`] never reach
    /// it. The history is one-directional: a new step simply extends it.
    ///
    /// [`Canvas::end_batch`]: Self::end_batch
    fn push_undo_step(&mut self, snapshot: Snapshot) {
        self.push_snapshot(snapshot);
    }

    fn push_snapshot(&mut self, snapshot: Snapshot) {
        self.undo.push_back(snapshot);
        if self.undo.len() > MAX_UNDO {
            self.undo.pop_front();
        }
    }

    /// Number of undo steps currently available.
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Drop every undo step while keeping the current cells.
    ///
    /// `create_canvas`'s initial `ops` are the new canvas's initial picture,
    /// not an undoable step: the freshly built canvas installs with an empty
    /// history.
    pub fn clear_history(&mut self) {
        self.undo.clear();
    }

    /// Read-only report on the canvas, optionally covering one region.
    ///
    /// Nothing is written: cells and the undo history are untouched, so the
    /// call is safe to repeat at any time. The summary always covers the whole
    /// canvas: size, locked color-card pack, remaining undo steps, used colors,
    /// total beads (empty cells excluded) and per-code counts in
    /// locked-palette order. The region's four coordinates are all-or-none — a partial set is
    /// rejected — reversed endpoints normalize like the transplant tools, an
    /// endpoint outside the canvas is rejected, and a region above
    /// [`MAX_INSPECT_AREA`] cells is rejected with a shrink-the-range message.
    pub fn inspect(
        &self,
        x0: Option<u32>,
        y0: Option<u32>,
        x1: Option<u32>,
        y1: Option<u32>,
    ) -> Result<InspectOutcome, CanvasError> {
        let region = match (x0, y0, x1, y1) {
            (None, None, None, None) => None,
            (Some(x0), Some(y0), Some(x1), Some(y1)) => {
                self.require_point(x0, y0)?;
                self.require_point(x1, y1)?;
                let (left, top, right, bottom) =
                    shapes::rect_bounds(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
                let (sx0, sy0, sx1, sy1) = (left as u32, top as u32, right as u32, bottom as u32);
                let area = u64::from(sx1 - sx0 + 1) * u64::from(sy1 - sy0 + 1);
                if area > u64::from(MAX_INSPECT_AREA) {
                    return Err(CanvasError::InvalidOp {
                        message: format!(
                            "区域 ({sx0},{sy0})-({sx1},{sy1}) 面积为 {area} 格，超过单次读回上限 {MAX_INSPECT_AREA} 格，请缩小范围后重试。"
                        ),
                    });
                }
                let width = self.width;
                let cells = (sy0..=sy1)
                    .flat_map(|y| (sx0..=sx1).map(move |x| (y * width + x) as usize))
                    .map(|index| self.color_of(self.cells[index]).map(|color| color.code))
                    .collect();
                Some(RegionMatrix {
                    x0: sx0,
                    y0: sy0,
                    x1: sx1,
                    y1: sy1,
                    cells,
                })
            }
            _ => {
                return Err(CanvasError::InvalidOp {
                    message: "区域坐标 x0/y0/x1/y1 必须 4 个全给或全省略，省略时只返回整图概览；当前只给了一部分。"
                        .into(),
                });
            }
        };
        let palette = self.pack.colors();
        let mut per_color = vec![0usize; palette.len()];
        let mut total_beads = 0usize;
        for &cell in &self.cells {
            if let Some(cell) = cell {
                per_color[usize::from(u8::from(cell)) - 1] += 1;
                total_beads += 1;
            }
        }
        let counts: Vec<(&'static str, usize)> = palette
            .iter()
            .zip(per_color)
            .filter(|(_, count)| *count > 0)
            .map(|(color, count)| (color.code, count))
            .collect();
        let used_colors = counts.len();
        Ok(InspectOutcome {
            width: self.width,
            height: self.height,
            pack: self.pack,
            undo_steps: self.undo.len(),
            used_colors,
            total_beads,
            counts,
            region,
        })
    }

    /// Begin an atomic multi-op drawing step.
    ///
    /// Captures the current state once; the writes that follow join it into a
    /// single undo step when [`Canvas::end_batch`] runs. Taking the snapshot up
    /// front (instead of merging afterwards) means the pre-batch state cannot be
    /// evicted by the batch itself when the history is already full.
    ///
    /// [`Canvas::end_batch`]: Self::end_batch
    pub fn begin_batch(&mut self) {
        debug_assert!(self.pending_batch.is_none(), "nested batches");
        self.pending_batch = Some(self.snapshot());
        self.batch_wrote = false;
    }

    /// End an atomic multi-op drawing step started by [`Canvas::begin_batch`].
    /// Commits one undo step only when the batch changed cells.
    ///
    /// [`Canvas::begin_batch`]: Self::begin_batch
    pub fn end_batch(&mut self) {
        let Some(snapshot) = self.pending_batch.take() else {
            return;
        };
        if self.batch_wrote {
            self.push_undo_step(snapshot);
        }
        self.batch_wrote = false;
        self.symmetry.clear();
    }

    /// Abort an atomic multi-op drawing step started by [`Canvas::begin_batch`].
    ///
    /// Restores the cells captured by [`Canvas::begin_batch`], then clears the
    /// batch state. This is the failure path counterpart of [`Canvas::end_batch`]:
    /// it discards every write made since the batch began instead of committing
    /// them as one step. The undo history is left untouched — no step is pushed
    /// for the aborted batch and no existing step is evicted. Safe no-op when
    /// no batch is active.
    ///
    /// [`Canvas::begin_batch`]: Self::begin_batch
    pub fn abort_batch(&mut self) {
        let Some(snapshot) = self.pending_batch.take() else {
            return;
        };
        self.cells = snapshot.cells;
        self.batch_wrote = false;
        self.symmetry.clear();
    }

    /// Restore the previous canvas state. Returns remaining undo steps.
    ///
    /// Each popped step's cells replace the current grid. The history is
    /// one-directional: an undone step is gone, and only new draws extend the
    /// history again.
    pub fn undo(&mut self, steps: usize) -> Result<usize, CanvasError> {
        if self.undo.is_empty() {
            return Err(CanvasError::EmptyUndo);
        }
        let steps = steps.min(self.undo.len());
        for _ in 0..steps {
            let Some(snap) = self.undo.pop_back() else {
                break;
            };
            self.cells = snap.cells;
        }
        Ok(self.undo.len())
    }

    /// Validate the whole batch, then paint. Any invalid stamp rejects everything.
    /// Returns how many distinct canvas cells were written.
    ///
    /// Every landing point is a bounded signed coordinate inside
    /// `COORD_MIN..=COORD_MAX` (one outside rejects the whole call), and a
    /// thick brush stamps the same `N×N` square down-right from the landing
    /// point that a stroke stamp covers there — no grid alignment is required,
    /// and a footprint that hangs past the right or bottom edge (or lands
    /// outside the canvas) is clipped instead of rejected.
    ///
    /// A cell that already holds the same bead code still counts as written, so
    /// any call that stamps at least one cell records one undo step even when
    /// the picture does not change. This matches the other shape painters and
    /// [`Self::paint_shape_points`]; [`Self::flood_fill`],
    /// [`Self::replace_color`] and [`Self::copy_region`] instead record a step
    /// only when a bead actually changes.
    pub fn paint(
        &mut self,
        updates: &[PixelUpdate],
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        let n = brush.size();
        let mut resolved = Vec::with_capacity(updates.len());
        for update in updates {
            require_geometry_coord(update.x, update.y)?;
            let cell = self.resolve_optional_cell(&update.color)?;
            resolved.push((update.x, update.y, cell));
        }
        if resolved.is_empty() {
            return Ok(0);
        }
        let snapshot = self.undo_snapshot();
        let mut touched = vec![false; self.cells.len()];
        let mut written = 0usize;
        for (x, y, cell) in resolved {
            written += self.stamp_block(x, y, cell, n, &mut touched);
        }
        if written > 0 {
            self.commit_undo(snapshot);
        }
        Ok(written)
    }

    /// Store one cell value for a painting path.
    ///
    /// Every stamp and fill write funnels through here, so occupancy, the
    /// canonical bead code and the bead's RGB are written together and cannot
    /// drift apart. `None` is an empty cell. The write is also recorded in
    /// every open `symmetry` scope, whatever the old value was.
    fn write_cell(&mut self, index: usize, cell: Cell) {
        self.cells[index] = cell;
        self.batch_wrote = true;
        self.capture_write(index, cell);
    }

    /// Record one write in every open `symmetry` frame.
    ///
    /// A write counts even when the cell already held the same bead and when
    /// it clears the cell to 空格: the scope mirrors what its children wrote,
    /// not what happened to change.
    fn capture_write(&mut self, index: usize, cell: Cell) {
        if self.symmetry.is_empty() {
            return;
        }
        let width = self.width as usize;
        let x = (index % width) as i32;
        let y = (index / width) as i32;
        // A nested `both` scope can replay its children into a capture log that
        // grows without bound. Past twice the canvas area, collapse the log to
        // the last write of every cell: only those can decide the final
        // picture, so the replay result cannot change.
        let write_limit = 2 * self.cells.len();
        for frame in &mut self.symmetry {
            frame.writes.push((x, y, cell));
            frame.touched.insert((x, y));
            if frame.writes.len() > write_limit {
                compact_symmetry_writes(&mut frame.writes);
            }
        }
    }

    /// Record the cells a whole-grid swap rewrites in every open `symmetry`
    /// frame. The transplant and mirror copies count a write only when the
    /// bead actually changes — their zero-change contract — so the capture
    /// follows the same rule.
    fn capture_grid_diff(&mut self, next: &[Cell]) {
        if self.symmetry.is_empty() {
            return;
        }
        let writes: Vec<(usize, Cell)> = self
            .cells
            .iter()
            .zip(next)
            .enumerate()
            .filter_map(|(index, (&current, &updated))| {
                (updated != current).then_some((index, updated))
            })
            .collect();
        for (index, cell) in writes {
            self.capture_write(index, cell);
        }
    }

    /// Stamp a brush-sized square with top-left at `(x, y)`, clipping at the edges.
    /// Same footprint as `draw_pixels` at the same coordinates. Marks `touched`
    /// and returns how many previously untouched cells were written.
    fn stamp_block(&mut self, x: i32, y: i32, cell: Cell, n: u32, touched: &mut [bool]) -> usize {
        let mut written = 0;
        for dy in 0..n as i32 {
            for dx in 0..n as i32 {
                let px = x + dx;
                let py = y + dy;
                if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
                    continue;
                }
                let index = (py as u32 * self.width + px as u32) as usize;
                self.write_cell(index, cell);
                if !touched[index] {
                    touched[index] = true;
                    written += 1;
                }
            }
        }
        written
    }

    /// Paint pre-rasterized shape points with a brush stamp on each point.
    /// Coordinates may fall outside the canvas; those stamps are clipped.
    /// `-` clears the stamped cells to empty, like every shape color.
    ///
    /// Resolves the color before stamping anything, so an unknown color rejects
    /// the call before any cell is written. The shape painters resolve the color
    /// even earlier, before rasterizing their points, and then stamp through the
    /// same internal seam.
    ///
    /// Records one undo step when at least one cell is stamped, even if every
    /// stamped cell already holds the same bead code (the contract shared with
    /// [`Self::paint`]). A shape whose stamps miss the canvas entirely records
    /// no step. That differs from the no-change rule of [`Self::flood_fill`],
    /// [`Self::replace_color`] and [`Self::copy_region`].
    ///
    /// Kept as the color-taking seam for callers that already have points; the
    /// shape painters stamp the resolved cell directly, so no production path
    /// calls it.
    #[cfg(test)]
    pub fn paint_shape_points(
        &mut self,
        points: &[(i32, i32)],
        color: &str,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        let cell = self.resolve_optional_cell(color)?;
        Ok(self.stamp_points(points, cell, brush.size()))
    }

    /// True when the `stamp`×`stamp` block with top-left `(x, y)` covers a canvas cell.
    ///
    /// Matches [`Self::stamp_block`]: cells outside the canvas are not writable.
    fn block_hits_canvas(&self, x: i32, y: i32, stamp: u32) -> bool {
        let Ok(n) = i32::try_from(stamp) else {
            return false;
        };
        if n <= 0 {
            return false;
        }
        let left = x.max(0);
        let top = y.max(0);
        let right = x.saturating_add(n).min(self.width as i32);
        let bottom = y.saturating_add(n).min(self.height as i32);
        left < right && top < bottom
    }

    /// Stamp `stamp`×`stamp` blocks on pre-rasterized points.
    ///
    /// `None` clears those cells to empty (not an H2 bead). Blocks that fall
    /// outside the canvas are clipped. The hit test runs first: a point set that
    /// cannot reach the canvas returns without taking a snapshot, so it records
    /// no step and cannot evict the oldest one when the history is full. The
    /// snapshot is taken before the writes and committed only after at least one
    /// cell was stamped, so no step is ever pushed and then dropped. The
    /// returned count is distinct cells, not `points × stamp²`.
    fn stamp_points(&mut self, points: &[(i32, i32)], cell: Cell, stamp: u32) -> usize {
        if !points
            .iter()
            .any(|&(x, y)| self.block_hits_canvas(x, y, stamp))
        {
            return 0;
        }
        let snapshot = self.undo_snapshot();
        let mut touched = vec![false; self.cells.len()];
        let mut written = 0;
        for &(x, y) in points {
            written += self.stamp_block(x, y, cell, stamp, &mut touched);
        }
        debug_assert!(written > 0, "hit test and stamp_block disagreed");
        if written > 0 {
            self.commit_undo(snapshot);
        }
        written
    }

    /// Cell rectangle a filled shape may occupy: the whole canvas.
    fn fill_clip(&self) -> shapes::Clip {
        shapes::Clip::new(0, 0, self.width as i32 - 1, self.height as i32 - 1)
    }

    /// Cell rectangle a stroke point may occupy.
    ///
    /// The brush stamps its `N×N` footprint down-right from the point, so a
    /// point as far as `1 - N` left of or above the canvas can still paint;
    /// right and bottom stop at the last canvas cell.
    fn stroke_clip(&self, brush: BrushSize) -> shapes::Clip {
        let reach = brush.size() as i32 - 1;
        shapes::Clip::new(
            -reach,
            -reach,
            self.width as i32 - 1,
            self.height as i32 - 1,
        )
    }

    /// Draw a line between two bounded signed coordinates.
    ///
    /// Both endpoints must sit inside `COORD_MIN..=COORD_MAX`; the visible
    /// footprint clips at the canvas edges, so an endpoint may lie off the
    /// canvas and still draw an edge-hugging line.
    pub fn paint_line(
        &mut self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: &str,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        require_geometry_coord(x0, y0)?;
        require_geometry_coord(x1, y1)?;
        let cell = self.resolve_optional_cell(color)?;
        let points = shapes::line_points(x0, y0, x1, y1);
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    pub fn paint_rect(
        &mut self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: &str,
        fill: bool,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        require_geometry_coord(x0, y0)?;
        require_geometry_coord(x1, y1)?;
        let cell = self.resolve_optional_cell(color)?;
        let points = if fill {
            shapes::rect_fill_points(x0, y0, x1, y1)
        } else {
            shapes::rect_stroke_points(x0, y0, x1, y1)
        };
        // Fills paint the exact region; brush thickness only applies to strokes.
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    /// Rounded rectangle over the inclusive corner box `(x0, y0)-(x1, y1)`
    /// (reversed corners normalize) with corner `radius` in cells.
    ///
    /// `radius` clamps to `min(w, h) / 2` — an oversized value never fails —
    /// and `radius == 0` paints the plain [`Self::paint_rect`], cell for cell.
    /// A positive radius cuts each corner with the pixel circle of diameter
    /// `2 * radius` (the cell-center rule shared with [`Self::paint_circle`]),
    /// so the fill is strictly symmetric left-right and up-down, and
    /// `fill: false` takes that fill's 1-cell outline (see
    /// [`shapes::rounded_rect_fill_points_clipped`] /
    /// [`shapes::rounded_rect_stroke_points_clipped`]). Both corners must sit
    /// inside `COORD_MIN..=COORD_MAX`; the footprint clips at every canvas
    /// edge. `-` clears the covered cells to 空格 (not an H2 bead), like every
    /// shape color. The fill ignores `brush` like every filled shape; the
    /// stroke stamps the same down-right `N×N` footprint as the other strokes.
    ///
    /// Stamp semantics like [`Self::paint`]: one call that stamps at least one
    /// cell records one undo step even when the picture does not change, and a
    /// footprint that clips down to zero cells records no step.
    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    pub fn paint_rounded_rect(
        &mut self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        radius: u32,
        color: &str,
        fill: bool,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        require_geometry_coord(x0, y0)?;
        require_geometry_coord(x1, y1)?;
        let cell = self.resolve_optional_cell(color)?;
        let points = if fill {
            shapes::rounded_rect_fill_points_clipped(x0, y0, x1, y1, radius, self.fill_clip())
        } else {
            shapes::rounded_rect_stroke_points_clipped(
                x0,
                y0,
                x1,
                y1,
                radius,
                self.stroke_clip(brush),
            )
        };
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    pub fn paint_triangle(
        &mut self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: &str,
        fill: bool,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        require_geometry_coord(x0, y0)?;
        require_geometry_coord(x1, y1)?;
        require_geometry_coord(x2, y2)?;
        let cell = self.resolve_optional_cell(color)?;
        let points = if fill {
            shapes::triangle_fill_points(x0, y0, x1, y1, x2, y2)
        } else {
            shapes::triangle_stroke_points(x0, y0, x1, y1, x2, y2)
        };
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    /// Arbitrary polygon over `points`, closed from the last vertex back to the
    /// first. `fill: true` stamps the even-odd cell-center fill, `fill: false`
    /// the closed vertex-to-vertex Bresenham stroke (see
    /// [`shapes::polygon_fill_points_clipped`] /
    /// [`shapes::polygon_stroke_points_clipped`]).
    ///
    /// The polygon takes 3..=[`MAX_POLYGON_POINTS`] vertices, each inside
    /// `COORD_MIN..=COORD_MAX`; anything else rejects the whole call before a
    /// single bead moves. `-` clears the covered cells to 空格 (not an H2
    /// bead), like every shape color. The fill ignores `brush` like every
    /// filled shape; the stroke stamps the same down-right `N×N` footprint as
    /// the other strokes.
    ///
    /// Stamp semantics like [`Self::paint`]: one call that stamps at least one
    /// cell records one undo step even when the picture does not change, and a
    /// footprint that clips down to zero cells records no step.
    pub fn paint_polygon(
        &mut self,
        points: &[(i32, i32)],
        color: &str,
        fill: bool,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        if points.len() < 3 {
            return Err(CanvasError::InvalidOp {
                message: "多边形至少需要 3 个顶点。".into(),
            });
        }
        if points.len() > MAX_POLYGON_POINTS {
            return Err(CanvasError::InvalidOp {
                message: format!(
                    "多边形最多允许 {MAX_POLYGON_POINTS} 个顶点，当前 {} 个。",
                    points.len()
                ),
            });
        }
        for &(x, y) in points {
            require_geometry_coord(x, y)?;
        }
        let cell = self.resolve_optional_cell(color)?;
        let raster = if fill {
            shapes::polygon_fill_points_clipped(points, self.fill_clip())
        } else {
            shapes::polygon_stroke_points_clipped(points, self.stroke_clip(brush))
        };
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&raster, cell, brush.size()))
    }

    /// Pixel circle anchored at the top-left `(x, y)` of a `diameter`×`diameter` box.
    /// `diameter` must be >= 1; values above [`MAX_AXIS`] are clamped.
    /// The anchor must sit inside `COORD_MIN..=COORD_MAX`; the footprint clips
    /// at every canvas edge.
    pub fn paint_circle(
        &mut self,
        x: i32,
        y: i32,
        diameter: u32,
        color: &str,
        fill: bool,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        require_geometry_coord(x, y)?;
        if diameter == 0 {
            return Err(CanvasError::InvalidOp {
                message: "直径必须是大于等于 1 的整数。".into(),
            });
        }
        let cell = self.resolve_optional_cell(color)?;
        let diameter = diameter.min(MAX_AXIS) as i32;
        let points = if fill {
            shapes::circle_fill_points_clipped(x, y, diameter, self.fill_clip())
        } else {
            shapes::circle_stroke_points_clipped(x, y, diameter, self.stroke_clip(brush))
        };
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    /// Pixel ellipse anchored at the top-left `(x, y)` of a `width`×`height` box.
    /// `width` and `height` must be >= 1; values above [`MAX_AXIS`] are clamped.
    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    pub fn paint_ellipse(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: &str,
        fill: bool,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        require_geometry_coord(x, y)?;
        if width == 0 || height == 0 {
            return Err(CanvasError::InvalidOp {
                message: "椭圆的宽和高必须是大于等于 1 的整数。".into(),
            });
        }
        let cell = self.resolve_optional_cell(color)?;
        let width = width.min(MAX_AXIS) as i32;
        let height = height.min(MAX_AXIS) as i32;
        let points = if fill {
            shapes::ellipse_fill_points_clipped(x, y, width, height, self.fill_clip())
        } else {
            shapes::ellipse_stroke_points_clipped(x, y, width, height, self.stroke_clip(brush))
        };
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    /// Pixel diamond in the top-left anchored `width`×`height` bounding box.
    ///
    /// A cell is inside when its center satisfies the diamond rule over the
    /// box, so odd and even sides are both supported and the fill is strictly
    /// symmetric left/right and up/down; `fill: false` takes that fill's
    /// 1-cell outline. `width` and `height` must be >= 1; values above
    /// [`MAX_AXIS`] are clamped. The anchor may sit off the canvas: the
    /// footprint is clipped at every edge.
    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    pub fn paint_diamond(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: &str,
        fill: bool,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        require_geometry_coord(x, y)?;
        if width == 0 || height == 0 {
            return Err(CanvasError::InvalidOp {
                message: "像素菱形外接矩形的宽和高必须是大于等于 1 的整数。".into(),
            });
        }
        let cell = self.resolve_optional_cell(color)?;
        let width = width.min(MAX_AXIS) as i32;
        let height = height.min(MAX_AXIS) as i32;
        let points = if fill {
            shapes::diamond_fill_points_clipped(x, y, width, height, self.fill_clip())
        } else {
            shapes::diamond_stroke_points_clipped(x, y, width, height, self.stroke_clip(brush))
        };
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    /// Smooth curve through waypoints:
    /// 2 points draw a line, 3 points a quadratic Bezier, 4 points a cubic Bezier,
    /// and 5+ points a Catmull-Rom spline through every waypoint.
    ///
    /// Every path point must sit inside `COORD_MIN..=COORD_MAX`; the visible
    /// path clips at the canvas edges.
    pub fn paint_curve(
        &mut self,
        points: &[(i32, i32)],
        color: &str,
        brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        if points.len() < 2 {
            return Err(CanvasError::InvalidOp {
                message: "曲线至少需要 2 个路径点。".into(),
            });
        }
        for &(x, y) in points {
            require_geometry_coord(x, y)?;
        }
        let cell = self.resolve_optional_cell(color)?;
        let raster = shapes::curve_path_points(points);
        Ok(self.stamp_points(&raster, cell, brush.size()))
    }

    /// Closed fill of a smooth curve: the same sampled polyline as
    /// [`Self::paint_curve`], closed head-to-tail and filled like
    /// [`Self::paint_polygon`] — the even-odd cell-center fill of the sampled
    /// loop plus every cell of the closed sampled outline (the polyline cells
    /// and the closing edge's Bresenham cells), so a thin petal or tip never
    /// drops out.
    ///
    /// A closed fill takes at least 3 path points; one or two points reject
    /// the whole call before a single bead moves. Like every filled shape the
    /// brush is ignored (the fill stamps 1×1) and `-` clears the covered cells
    /// to 空格 (not an H2 bead). Stamp semantics like [`Self::paint`]: one
    /// call that stamps at least one cell records one undo step even when the
    /// picture does not change, and a footprint that clips down to zero cells
    /// records no step.
    pub fn paint_curve_fill(
        &mut self,
        points: &[(i32, i32)],
        color: &str,
        _brush: BrushSize,
    ) -> Result<usize, CanvasError> {
        if points.len() < 3 {
            return Err(CanvasError::InvalidOp {
                message: "曲线闭合填充至少需要 3 个路径点。".into(),
            });
        }
        for &(x, y) in points {
            require_geometry_coord(x, y)?;
        }
        let cell = self.resolve_optional_cell(color)?;
        let raster = shapes::curve_fill_points_clipped(points, self.fill_clip());
        Ok(self.stamp_points(&raster, cell, 1))
    }

    /// Stamp one `grid` character matrix with `(x, y)` as its top-left anchor.
    ///
    /// The structural parse ([`shapes::parse_grid_legend`] /
    /// [`shapes::parse_grid_rows`]) strips every ASCII whitespace character
    /// before columns are counted (rows may group columns visually), keeps the
    /// column count uniform, maps `.` to a skip (never overwriting the cell it
    /// lands on), `-` to 空格 (never an H2 white bead) and every other
    /// character through the legend to its locked-palette bead. The matrix is
    /// flipped left-right (`flip_x`) and top-down (`flip_y`) first, then each
    /// surviving mark expands into a `scale × scale` solid block anchored at
    /// `(x, y)`; anything past the canvas edges clips away.
    ///
    /// Stamp semantics like [`Self::paint`]: a cell that already holds the same
    /// bead still counts as written, so a grid landing on at least one cell
    /// records one undo step even when the picture does not change. A matrix
    /// whose marks are all `.` asked for nothing (`requested == 0`); one whose
    /// marks all clipped away wrote nothing (`written == 0`) — the batch
    /// warning channel distinguishes the two.
    #[allow(clippy::too_many_arguments)] // Parameters mirror the drawing tool parameters.
    pub fn paint_grid(
        &mut self,
        x: i32,
        y: i32,
        legend: &BTreeMap<String, String>,
        rows: &[String],
        scale: u32,
        flip_x: bool,
        flip_y: bool,
    ) -> Result<GridOutcome, CanvasError> {
        require_geometry_coord(x, y)?;
        if !(1..=8).contains(&scale) {
            return Err(CanvasError::InvalidOp {
                message: format!("grid 的 scale 必须是 1 到 8 的整数，当前 {scale}。"),
            });
        }
        let legend = shapes::parse_grid_legend(legend)
            .map_err(|message| CanvasError::InvalidOp { message })?;
        let mut beads = BTreeMap::new();
        for (&key, value) in &legend {
            beads.insert(key, self.resolve_optional_cell(value)?);
        }
        let marks = shapes::parse_grid_rows(rows, &legend)
            .map_err(|message| CanvasError::InvalidOp { message })?;
        let marks = Self::transform_grid_marks(marks, 0, flip_x, flip_y);
        Ok(self.stamp_grid_marks(x, y, &marks, &beads, scale))
    }

    /// Stamp one named template from the caller's request-scoped `sprites`
    /// dictionary with `(x, y)` as the placement's top-left anchor.
    ///
    /// ADR-0001: the dictionary is a parameter of the call, never canvas state,
    /// so a template cannot outlive the `create_canvas` / `draw_batch` request
    /// that defined it — the next call must pass its templates again. The
    /// template's `rows` parse exactly like `grid`
    /// ([`shapes::parse_grid_legend`] / [`shapes::parse_grid_rows`]), and the
    /// op-side `legend` merges over the template's table (the op side wins per
    /// key, every other character keeps the template mapping).
    ///
    /// The transform order is fixed and published on the wire: `rotate`
    /// clockwise in quarter turns first, then `flip_x` / `flip_y` over the
    /// rotated matrix, then the `scale × scale` expansion anchored at `(x, y)`
    /// with everything past the canvas edges clipped away.
    ///
    /// Stamp semantics like [`Self::paint_grid`]: requested/written counts, one
    /// undo step for cells actually reached and no snapshot when nothing can
    /// reach the canvas.
    #[allow(clippy::too_many_arguments)] // Parameters mirror the drawing tool parameters.
    pub fn paint_sprite(
        &mut self,
        sprites: &BTreeMap<String, shapes::SpriteDef>,
        name: &str,
        x: i32,
        y: i32,
        scale: u32,
        rotate: u32,
        flip_x: bool,
        flip_y: bool,
        legend: &BTreeMap<String, String>,
    ) -> Result<GridOutcome, CanvasError> {
        require_geometry_coord(x, y)?;
        if !(1..=8).contains(&scale) {
            return Err(CanvasError::InvalidOp {
                message: format!("sprite 的 scale 必须是 1 到 8 的整数，当前 {scale}。"),
            });
        }
        if !matches!(rotate, 0 | 90 | 180 | 270) {
            return Err(CanvasError::InvalidOp {
                message: format!(
                    "sprite 的 rotate 只能是 0、90、180、270（顺时针），当前 {rotate}。"
                ),
            });
        }
        let template = sprites
            .get(name)
            .ok_or_else(|| CanvasError::InvalidOp {
                message: format!(
                    "sprite 引用了未定义的模板名「{name}」。sprites 模板只在当次 create_canvas / draw_batch 调用内有效，不跨调用保留；请在本次请求的 sprites 中定义。"
                ),
            })?;
        let mut merged = template.legend.clone();
        for (key, value) in legend {
            merged.insert(key.clone(), value.clone());
        }
        let legend = shapes::parse_grid_legend(&merged)
            .map_err(|message| CanvasError::InvalidOp { message })?;
        let mut beads = BTreeMap::new();
        for (&key, value) in &legend {
            beads.insert(key, self.resolve_optional_cell(value)?);
        }
        let marks = shapes::parse_grid_rows(&template.rows, &legend)
            .map_err(|message| CanvasError::InvalidOp { message })?;
        let marks = Self::transform_grid_marks(marks, rotate, flip_x, flip_y);
        Ok(self.stamp_grid_marks(x, y, &marks, &beads, scale))
    }

    /// The fixed `sprite` transform: `rotate` clockwise in quarter turns first
    /// (90 maps `(r, c)` to `(c, h-1-r)`, 270 to `(w-1-c, r)`), then `flip_x` /
    /// `flip_y` over the rotated matrix. The `scale` expansion is not part of
    /// this step — it happens in [`Self::stamp_grid_marks`].
    fn transform_grid_marks(
        marks: Vec<Vec<shapes::GridMark>>,
        rotate: u32,
        flip_x: bool,
        flip_y: bool,
    ) -> Vec<Vec<shapes::GridMark>> {
        let height = marks.len();
        let width = marks.first().map_or(0, Vec::len);
        let mut out = match rotate {
            90 => {
                let mut out = vec![vec![shapes::GridMark::Skip; height]; width];
                for (row, columns) in marks.iter().enumerate() {
                    for (column, &mark) in columns.iter().enumerate() {
                        out[column][height - 1 - row] = mark;
                    }
                }
                out
            }
            180 => {
                let mut out = vec![vec![shapes::GridMark::Skip; width]; height];
                for (row, columns) in marks.iter().enumerate() {
                    for (column, &mark) in columns.iter().enumerate() {
                        out[height - 1 - row][width - 1 - column] = mark;
                    }
                }
                out
            }
            270 => {
                let mut out = vec![vec![shapes::GridMark::Skip; height]; width];
                for (row, columns) in marks.iter().enumerate() {
                    for (column, &mark) in columns.iter().enumerate() {
                        out[width - 1 - column][row] = mark;
                    }
                }
                out
            }
            _ => marks,
        };
        if flip_x {
            for row in &mut out {
                row.reverse();
            }
        }
        if flip_y {
            out.reverse();
        }
        out
    }

    /// Stamp one parsed, already-transformed mark matrix with `(x, y)` as its
    /// top-left anchor, each mark expanding into a `scale × scale` solid block
    /// clipped at the canvas edges. Shared by [`Self::paint_grid`] and
    /// [`Self::paint_sprite`].
    fn stamp_grid_marks(
        &mut self,
        x: i32,
        y: i32,
        marks: &[Vec<shapes::GridMark>],
        beads: &BTreeMap<char, Cell>,
        scale: u32,
    ) -> GridOutcome {
        // Count the marks that asked for a write and hit-test their blocks
        // first: a matrix that cannot reach the canvas returns without taking a
        // snapshot, so it records no step and cannot evict the oldest one when
        // the history is full.
        let mut requested = 0usize;
        let mut hits_canvas = false;
        for (row, columns) in marks.iter().enumerate() {
            for (col, mark) in columns.iter().enumerate() {
                if matches!(mark, shapes::GridMark::Skip) {
                    continue;
                }
                requested += 1;
                let px = x + (col as i32) * (scale as i32);
                let py = y + (row as i32) * (scale as i32);
                hits_canvas |= self.block_hits_canvas(px, py, scale);
            }
        }
        if !hits_canvas {
            return GridOutcome {
                written: 0,
                requested,
            };
        }
        let snapshot = self.undo_snapshot();
        let mut touched = vec![false; self.cells.len()];
        let mut written = 0usize;
        for (row, columns) in marks.iter().enumerate() {
            for (col, mark) in columns.iter().enumerate() {
                let cell = match mark {
                    shapes::GridMark::Skip => continue,
                    shapes::GridMark::Clear => None,
                    shapes::GridMark::Paint(key) => beads[key],
                };
                let px = x + (col as i32) * (scale as i32);
                let py = y + (row as i32) * (scale as i32);
                written += self.stamp_block(px, py, cell, scale, &mut touched);
            }
        }
        debug_assert!(written > 0, "hit test and stamp_block disagreed");
        if written > 0 {
            self.commit_undo(snapshot);
        }
        GridOutcome { written, requested }
    }

    /// 4-connected flood fill replacing the seed bead code (or empty cells).
    /// Returns pixels changed; empty cells are distinct from white beads.
    /// `color` may be `-` to clear the region back to empty cells.
    ///
    /// A seed that already holds the target bead changes nothing and records no
    /// undo step, unlike a same-color repaint through [`Self::paint`].
    pub fn flood_fill(&mut self, x: u32, y: u32, color: &str) -> Result<usize, CanvasError> {
        self.require_point(x, y)?;
        let fill = self.resolve_optional_cell(color)?;
        let seed_index = (y * self.width + x) as usize;
        // Compare stored cells: empty cells and H2 share the same RGB.
        let target = self.cells[seed_index];
        if target == fill {
            return Ok(0);
        }
        let snapshot = self.undo_snapshot();
        let mut stack = vec![(x, y)];
        let mut written = 0;
        while let Some((px, py)) = stack.pop() {
            let index = (py * self.width + px) as usize;
            if self.cells[index] != target {
                continue;
            }
            self.write_cell(index, fill);
            written += 1;
            if px > 0 {
                stack.push((px - 1, py));
            }
            if px + 1 < self.width {
                stack.push((px + 1, py));
            }
            if py > 0 {
                stack.push((px, py - 1));
            }
            if py + 1 < self.height {
                stack.push((px, py + 1));
            }
        }
        debug_assert!(written > 0, "the seed cell always matches the target");
        if written > 0 {
            self.commit_undo(snapshot);
        }
        Ok(written)
    }

    /// Replace beads over the whole canvas or one inclusive region, in one of
    /// two forms: `from` → `to` (a single pair), or `map` (批量映射: source →
    /// new value). Keys and values take a canonical bead code (the locked
    /// palette's Chinese name or MARD code) or `-` for an empty cell, and all
    /// resolve before any cell is written — an unknown color rejects the whole
    /// call even when nothing would match. The four region coordinates must be
    /// given together or omitted together; reversed endpoints are normalized
    /// like the transplant tools, and an endpoint outside the canvas rejects
    /// the call.
    ///
    /// The replacement is single-pass and atomic: every scanned cell is looked
    /// up exactly once against its original value, so `A→B, B→C` never chains.
    /// A mapping that resolves to its own target rewrites nothing, so a pair
    /// resolving to one target or an area with zero matches writes nothing and
    /// records no undo step; an effective replace records one undo step through
    /// the shared commit entry. Inside a batch the writes join the batch step
    /// instead.
    #[allow(clippy::too_many_arguments)] // Parameters mirror the drawing tool parameters.
    pub fn replace_color(
        &mut self,
        from: Option<&str>,
        to: Option<&str>,
        map: Option<&BTreeMap<String, String>>,
        x0: Option<u32>,
        y0: Option<u32>,
        x1: Option<u32>,
        y1: Option<u32>,
    ) -> Result<ReplaceOutcome, CanvasError> {
        // Exactly two legal forms: `from` + `to` together (no map), or a
        // non-empty `map` alone. Everything else is ambiguous and rejected as
        // a whole call before any color resolves.
        if map.is_some() && (from.is_some() || to.is_some()) {
            return Err(CanvasError::InvalidOp {
                message: "「from, to」与「map」互斥：要么同时给 from 与 to 做单组换色，要么只给非空 map 做批量换色，不能混用。"
                    .into(),
            });
        }
        // Resolve the source → target mapping before anything is written.
        // The keys are stable bead identities (`pack_id`, `color_idx`), so two
        // spellings of one source color meet on the same entry.
        let mut mapping: BTreeMap<BeadId, Cell> = BTreeMap::new();
        match (from, to, map) {
            (Some(from), Some(to), None) => {
                let source = self.resolve_optional_cell(from)?;
                let target = self.resolve_optional_cell(to)?;
                mapping.insert(self.bead_of(source), target);
            }
            (None, None, Some(map)) if !map.is_empty() => {
                // Conflicts run on the resolved keys: two spellings of one
                // source must agree on their new value, or the whole call is
                // rejected before a single cell is examined.
                let mut resolved: BTreeMap<BeadId, (Cell, &str, &str)> = BTreeMap::new();
                for (key, value) in map {
                    let source = self.bead_of(self.resolve_optional_cell(key)?);
                    let target = self.resolve_optional_cell(value)?;
                    if let Some(&(held, held_key, held_value)) = resolved.get(&source) {
                        if held != target {
                            return Err(CanvasError::InvalidOp {
                                message: format!(
                                    "map 冲突：「{held_key}→{held_value}」与「{key}→{value}」解析为同一个源色，却映射到不同新值。同一个源只能映射一个新值。"
                                ),
                            });
                        }
                    } else {
                        resolved.insert(source, (target, key.as_str(), value.as_str()));
                    }
                }
                mapping.extend(
                    resolved
                        .into_iter()
                        .map(|(source, (target, _, _))| (source, target)),
                );
            }
            (None, None, Some(_)) => {
                return Err(CanvasError::InvalidOp {
                    message: "map 不能为空：批量换色至少给一组「源→新值」映射；单组换色请改用 from 与 to。"
                        .into(),
                });
            }
            (Some(_), None, None) | (None, Some(_), None) => {
                return Err(CanvasError::InvalidOp {
                    message: "from 与 to 必须同时给出；批量换色请改用非空 map。".into(),
                });
            }
            (None, None, None) => {
                return Err(CanvasError::InvalidOp {
                    message: "必须提供 from 与 to（同时给出），或提供非空 map。".into(),
                });
            }
            _ => unreachable!("map is mutually exclusive with from/to"),
        }
        let (sx0, sy0, sx1, sy1) = match (x0, y0, x1, y1) {
            (None, None, None, None) => (0, 0, self.width - 1, self.height - 1),
            (Some(x0), Some(y0), Some(x1), Some(y1)) => {
                self.require_point(x0, y0)?;
                self.require_point(x1, y1)?;
                let (left, top, right, bottom) =
                    shapes::rect_bounds(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
                (left as u32, top as u32, right as u32, bottom as u32)
            }
            _ => {
                return Err(CanvasError::InvalidOp {
                    message: "区域坐标 x0/y0/x1/y1 必须 4 个全给或全省略，省略时替换整张图纸；当前只给了一部分。"
                        .into(),
                });
            }
        };
        let outcome = ReplaceOutcome {
            written: 0,
            x0: sx0,
            y0: sy0,
            x1: sx1,
            y1: sy1,
        };
        let width = self.width;
        // Single pass: each scanned cell is looked up exactly once against its
        // original value, so chained targets (`A→B, B→C`) can never cascade.
        let matches: Vec<(usize, Cell)> = (sy0..=sy1)
            .flat_map(|y| (sx0..=sx1).map(move |x| (y * width + x) as usize))
            .filter_map(|index| {
                let cell = self.cells[index];
                mapping
                    .get(&self.bead_of(cell))
                    .copied()
                    .filter(|&target| target != cell)
                    .map(|target| (index, target))
            })
            .collect();
        if matches.is_empty() {
            return Ok(outcome);
        }
        let written = matches.len();
        let snapshot = self.undo_snapshot();
        for (index, target) in matches {
            self.write_cell(index, target);
        }
        self.commit_undo(snapshot);
        Ok(ReplaceOutcome { written, ..outcome })
    }

    /// Copy the inclusive source rectangle onto a new position.
    ///
    /// Pass exactly one address pair: relative `(dx, dy)`, or absolute
    /// destination top-left `(tx, ty)`. A source endpoint outside the canvas is
    /// rejected and the canvas is left unchanged. The destination rectangle may
    /// overhang the canvas and clips to it; one that clips down to zero cells
    /// writes nothing and reports [`RegionOutcome::dest_clipped_empty`]. The
    /// source stays. `skip_empty` decides what the source's
    /// empty cells (空格) do at the destination: `false` covers the destination
    /// block cell for cell (empty cells included), `true` overlays only beads
    /// and leaves the destination cells under source empty cells untouched.
    /// When the copy would not change any cell — a `(0, 0)` offset, a uniform
    /// block copied onto matching beads — nothing is written and no undo step
    /// is recorded.
    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    pub fn copy_region(
        &mut self,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        dx: Option<i32>,
        dy: Option<i32>,
        tx: Option<i32>,
        ty: Option<i32>,
        skip_empty: bool,
    ) -> Result<RegionOutcome, CanvasError> {
        self.transplant_region(x0, y0, x1, y1, dx, dy, tx, ty, skip_empty)
    }

    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    fn transplant_region(
        &mut self,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        dx: Option<i32>,
        dy: Option<i32>,
        tx: Option<i32>,
        ty: Option<i32>,
        skip_empty: bool,
    ) -> Result<RegionOutcome, CanvasError> {
        let address = match (dx, dy, tx, ty) {
            (Some(dx), Some(dy), None, None) => RegionAddress::Delta(dx, dy),
            (None, None, Some(tx), Some(ty)) => RegionAddress::Origin(tx, ty),
            _ => {
                return Err(CanvasError::InvalidOp {
                    message: "「dx,dy」与「tx,ty」只能给一组：相对位移填 dx/dy，绝对目标填 tx/ty。"
                        .into(),
                });
            }
        };
        self.require_point(x0, y0)?;
        self.require_point(x1, y1)?;
        let (left, top, right, bottom) =
            shapes::rect_bounds(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
        let sx0 = left as u32;
        let sy0 = top as u32;
        let sx1 = right as u32;
        let sy1 = bottom as u32;
        let w = sx1 - sx0 + 1;
        let h = sy1 - sy0 + 1;
        let (origin_x, origin_y) = match address {
            RegionAddress::Delta(dx, dy) => (
                i64::from(left) + i64::from(dx),
                i64::from(top) + i64::from(dy),
            ),
            RegionAddress::Origin(tx, ty) => (i64::from(tx), i64::from(ty)),
        };
        // #60 (T5): the destination rectangle may overhang the canvas and
        // clips to it. A rectangle that misses the canvas entirely writes
        // nothing — `dest_clipped_empty` names that case for the batch warning.
        let clip_x0 = origin_x.max(0);
        let clip_y0 = origin_y.max(0);
        let clip_x1 = origin_x
            .saturating_add(i64::from(w))
            .min(i64::from(self.width));
        let clip_y1 = origin_y
            .saturating_add(i64::from(h))
            .min(i64::from(self.height));
        let dest_clipped_empty = clip_x0 >= clip_x1 || clip_y0 >= clip_y1;
        let (nx0, ny0, nx1, ny1) = if dest_clipped_empty {
            (0, 0, 0, 0)
        } else {
            (
                u32::try_from(clip_x0).expect("clipped origin is on the canvas"),
                u32::try_from(clip_y0).expect("clipped origin is on the canvas"),
                u32::try_from(clip_x1 - 1).expect("clipped end is on the canvas"),
                u32::try_from(clip_y1 - 1).expect("clipped end is on the canvas"),
            )
        };
        if dest_clipped_empty {
            return Ok(RegionOutcome {
                changed: false,
                written: 0,
                x0: sx0,
                y0: sy0,
                x1: sx1,
                y1: sy1,
                nx0,
                ny0,
                nx1,
                ny1,
                dest_clipped_empty,
            });
        }

        let mut buffer = Vec::with_capacity((w as usize) * (h as usize));
        for y in sy0..=sy1 {
            for x in sx0..=sx1 {
                buffer.push(self.cells[(y * self.width + x) as usize]);
            }
        }
        let place = PlacedRegion {
            ox: origin_x,
            oy: origin_y,
            w,
            h,
        };
        // Read the source block first, then write it at the destination, so a
        // one-cell shift does not sample cells that this same call has already
        // overwritten.
        let mut next = self.cells.clone();
        // One scan over the affected cells yields `written`; `changed` is just
        // its `> 0` form, so no second whole-grid comparison is needed.
        let written = blit_region(
            &mut next,
            &self.cells,
            self.width,
            self.height,
            &buffer,
            &place,
            skip_empty,
        );
        let outcome = RegionOutcome {
            changed: written > 0,
            written,
            x0: sx0,
            y0: sy0,
            x1: sx1,
            y1: sy1,
            nx0,
            ny0,
            nx1,
            ny1,
            dest_clipped_empty,
        };
        if !outcome.changed {
            return Ok(outcome);
        }
        let snapshot = self.undo_snapshot();
        // The whole grid changes at once: copy the planned cells over instead of
        // resolving bead codes back into colors cell by cell.
        self.capture_grid_diff(&next);
        self.cells = next;
        self.commit_undo(snapshot);
        self.batch_wrote = true;
        Ok(outcome)
    }

    /// Mirror-copy one source area onto the far side of an axis, keeping the
    /// source (GLOSSARY wording: 镜像复制 — never an in-place flip).
    ///
    /// `axis` is `horizontal` (mirror along the vertical axis: `x` maps) or
    /// `vertical` (mirror along the horizontal axis: `y` maps), ignoring
    /// surrounding whitespace and case. `center` is the axis position on the
    /// mirrored coordinate line: a finite multiple of `0.5` (such as `15.0` or
    /// `15.5`) inside `0.0..=(width - 1)` for `horizontal` and
    /// `0.0..=(height - 1)` for `vertical`; omitted it defaults to the
    /// geometric center `(width - 1) / 2.0` / `(height - 1) / 2.0`, which lines
    /// up for odd and even canvas sizes alike. With `center2 = round(center * 2)`
    /// a source cell `(sx, sy)` lands on `(center2 - sx, sy)` (`horizontal`) or
    /// `(sx, center2 - sy)` (`vertical`); targets outside the canvas clip away.
    ///
    /// The four region coordinates are all-or-none — omitted they select the
    /// left half (`sx <= floor(center)`, `horizontal`) or the upper half
    /// (`sy <= floor(center)`, `vertical`) — reversed endpoints normalize like
    /// the transplant tools, and an endpoint outside the canvas rejects the
    /// call. `skip_empty` decides what the source's empty cells (空格) do at the
    /// target: `true` leaves whatever the target held under them, `false` covers
    /// the mirrored block cell for cell. The source block is read completely
    /// before a single target is written, so overlapping source and target never
    /// sample this call's own writes. A mirror whose target rectangle misses the
    /// canvas entirely reports [`MirrorOutcome::dest_clipped_empty`]; a mirror
    /// whose result matches the pre-call grid cell for cell writes nothing and
    /// records no undo step.
    #[allow(clippy::too_many_arguments)] // Parameters mirror the drawing tool parameters.
    pub fn mirror_region(
        &mut self,
        axis: &str,
        x0: Option<u32>,
        y0: Option<u32>,
        x1: Option<u32>,
        y1: Option<u32>,
        center: Option<f64>,
        skip_empty: bool,
    ) -> Result<MirrorOutcome, CanvasError> {
        let horizontal = match axis.trim().to_ascii_lowercase().as_str() {
            "horizontal" => true,
            "vertical" => false,
            _ => {
                return Err(CanvasError::InvalidOp {
                    message: format!(
                        "axis 只能是 horizontal 或 vertical（沿垂直中轴左右镜像复制 / 沿水平中轴上下镜像复制，忽略首尾空白、大小写不敏感），当前为「{axis}」。"
                    ),
                });
            }
        };
        // The axis runs along one coordinate line of the canvas: `x` for the
        // vertical axis (horizontal mirroring), `y` for the horizontal one.
        let extent = if horizontal {
            self.width - 1
        } else {
            self.height - 1
        };
        let default_center = f64::from(extent) / 2.0;
        let center = center.unwrap_or(default_center);
        // A legal center is a finite multiple of 0.5 (`15.0`, `15.5`), so its
        // doubled value is an integer.
        let doubled = center * 2.0;
        if !center.is_finite() || doubled != doubled.round() {
            return Err(CanvasError::InvalidOp {
                message: format!(
                    "center 必须是有限数值且为 0.5 的整数倍（如 15.0 或 15.5），当前为 {center}。"
                ),
            });
        }
        if !(0.0..=f64::from(extent)).contains(&center) {
            let axis_name = if horizontal { "horizontal" } else { "vertical" };
            return Err(CanvasError::InvalidOp {
                message: format!(
                    "center 超出画布范围：axis 为 {axis_name} 时 center 必须在 0.0..={extent} 之间，当前为 {center}。"
                ),
            });
        }
        let center2 = i64::from(doubled.round() as i32);
        let floor_center = center.floor() as u32;
        let (sx0, sy0, sx1, sy1) = match (x0, y0, x1, y1) {
            (None, None, None, None) => {
                if horizontal {
                    (0, 0, floor_center, self.height - 1)
                } else {
                    (0, 0, self.width - 1, floor_center)
                }
            }
            (Some(x0), Some(y0), Some(x1), Some(y1)) => {
                self.require_point(x0, y0)?;
                self.require_point(x1, y1)?;
                let (left, top, right, bottom) =
                    shapes::rect_bounds(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
                (left as u32, top as u32, right as u32, bottom as u32)
            }
            _ => {
                return Err(CanvasError::InvalidOp {
                    message: "区域坐标 x0/y0/x1/y1 必须 4 个全给或全省略，省略时 horizontal 取 sx <= floor(center) 的左半画布为源、vertical 取 sy <= floor(center) 的上半画布为源；当前只给了一部分。"
                        .into(),
                });
            }
        };
        // Phase 1 reads every source cell from the pre-call grid and plans the
        // target writes; only then are the writes applied, so source and target
        // may overlap freely (the snapshot-then-blit transplant pattern).
        let width = self.width;
        let height = self.height;
        let mut writes: Vec<(usize, Cell)> = Vec::new();
        let mut dest_clipped_empty = true;
        for y in sy0..=sy1 {
            for x in sx0..=sx1 {
                let (tx, ty) = if horizontal {
                    (center2 - i64::from(x), i64::from(y))
                } else {
                    (i64::from(x), center2 - i64::from(y))
                };
                if tx < 0 || ty < 0 || tx >= i64::from(width) || ty >= i64::from(height) {
                    continue;
                }
                dest_clipped_empty = false;
                let source = self.cells[(y * width + x) as usize];
                if skip_empty && source.is_none() {
                    continue;
                }
                writes.push(((ty as u32 * width + tx as u32) as usize, source));
            }
        }
        let outcome = MirrorOutcome {
            written: 0,
            x0: sx0,
            y0: sy0,
            x1: sx1,
            y1: sy1,
            dest_clipped_empty,
        };
        let mut next = self.cells.clone();
        let mut written = 0;
        for (index, source) in writes {
            next[index] = source;
            if next[index] != self.cells[index] {
                written += 1;
            }
        }
        if written == 0 {
            // The result matches the pre-call grid cell for cell: nothing is
            // written and no undo step is recorded.
            return Ok(MirrorOutcome { written, ..outcome });
        }
        let snapshot = self.undo_snapshot();
        self.capture_grid_diff(&next);
        self.cells = next;
        self.commit_undo(snapshot);
        self.batch_wrote = true;
        Ok(MirrorOutcome { written, ..outcome })
    }

    /// Wrap the subject with a one-cell automatic outline ring.
    ///
    /// The scan covers the whole canvas or the one inclusive region (the four
    /// coordinates are all-or-none, reversed endpoints normalize like the
    /// transplant tools, an endpoint outside the canvas rejects the call).
    /// Every scan cell is judged against the **pre-call** grid: a cell that
    /// equals `background` and touches at least one neighbour that does not —
    /// the subject — is rewritten to `color`. `connectivity` picks the
    /// neighbourhood (`4` = orthogonal, the default; `8` = including the
    /// diagonals) and neighbours may sit outside the scan region; only the
    /// canvas border bounds them.
    ///
    /// Both phases read the pre-call grid and the writes happen only after the
    /// whole ring is collected, so the result is exactly one cell wide and can
    /// never cascade. `color` may be `-` to clear the ring cells to empty
    /// (空格, never an H2 bead); a `color` and `background` resolving to one
    /// target, or a ring of zero cells, writes nothing and records no undo
    /// step — the accounting follows [`Canvas::replace_color`], not the
    /// stamping primitives.
    ///
    /// [`Canvas::replace_color`]: Self::replace_color
    #[allow(clippy::too_many_arguments)] // Parameters mirror the drawing tool parameters.
    pub fn outline_region(
        &mut self,
        color: &str,
        connectivity: Option<u32>,
        background: Option<&str>,
        x0: Option<u32>,
        y0: Option<u32>,
        x1: Option<u32>,
        y1: Option<u32>,
    ) -> Result<OutlineOutcome, CanvasError> {
        let offsets: &[(i64, i64)] = match connectivity.unwrap_or(4) {
            4 => &[(0, -1), (-1, 0), (1, 0), (0, 1)],
            8 => &[
                (0, -1),
                (-1, 0),
                (1, 0),
                (0, 1),
                (-1, -1),
                (1, -1),
                (-1, 1),
                (1, 1),
            ],
            other => {
                return Err(CanvasError::InvalidOp {
                    message: format!(
                        "connectivity 只能是 4 或 8（4 为上下左右邻域、8 含对角邻域，默认 4），当前为 {other}。"
                    ),
                });
            }
        };
        let target = self.resolve_optional_cell(color)?;
        let backdrop = self.resolve_optional_cell(background.unwrap_or("-"))?;
        let (sx0, sy0, sx1, sy1) = match (x0, y0, x1, y1) {
            (None, None, None, None) => (0, 0, self.width - 1, self.height - 1),
            (Some(x0), Some(y0), Some(x1), Some(y1)) => {
                self.require_point(x0, y0)?;
                self.require_point(x1, y1)?;
                let (left, top, right, bottom) =
                    shapes::rect_bounds(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
                (left as u32, top as u32, right as u32, bottom as u32)
            }
            _ => {
                return Err(CanvasError::InvalidOp {
                    message: "区域坐标 x0/y0/x1/y1 必须 4 个全给或全省略，省略时扫描整张图纸；当前只给了一部分。"
                        .into(),
                });
            }
        };
        let outcome = OutlineOutcome {
            written: 0,
            x0: sx0,
            y0: sy0,
            x1: sx1,
            y1: sy1,
        };
        // `color` and `background` resolving to one target cannot rewrite a
        // single cell — report the quiet zero-change outcome right away.
        if target == backdrop {
            return Ok(outcome);
        }
        // Phase 1 reads only the pre-call grid and collects the whole ring
        // before anything is written, so a written ring cell can never seed
        // another one and the outline stays exactly one cell wide.
        let width = self.width;
        let height = self.height;
        let mut ring = Vec::new();
        for y in sy0..=sy1 {
            for x in sx0..=sx1 {
                let index = (y * width + x) as usize;
                if self.cells[index] != backdrop {
                    continue;
                }
                let touches_subject = offsets.iter().any(|(dx, dy)| {
                    let nx = i64::from(x) + dx;
                    let ny = i64::from(y) + dy;
                    (0..i64::from(width)).contains(&nx)
                        && (0..i64::from(height)).contains(&ny)
                        && self.cells[(ny as u32 * width + nx as u32) as usize] != backdrop
                });
                if touches_subject {
                    ring.push(index);
                }
            }
        }
        if ring.is_empty() {
            return Ok(outcome);
        }
        let written = ring.len();
        let snapshot = self.undo_snapshot();
        for index in ring {
            self.write_cell(index, target);
        }
        self.commit_undo(snapshot);
        Ok(OutlineOutcome { written, ..outcome })
    }

    /// Open one `symmetry` (对称绘制作用域) scope on this canvas.
    ///
    /// GLOSSARY wording: every cell the scoped sub-operations write is also
    /// written to its symmetric position(s) by [`Canvas::sync_symmetry`], so a
    /// drawing only ever paints half (or one quadrant) of a symmetric picture.
    /// `axis` takes `x` (mirror left-right along the vertical axis), `y`
    /// (mirror top-bottom along the horizontal axis) or `both` (all four
    /// quadrants), ignoring surrounding whitespace and case. `center_x` /
    /// `center_y` are the axis positions, each a finite multiple of `0.5`
    /// inside `0.0..=(width - 1)` / `0.0..=(height - 1)`; omitted they default
    /// to the geometric center `(width - 1) / 2.0` / `(height - 1) / 2.0`,
    /// which lines up for odd and even canvas sizes alike. With
    /// `cx2 = round(center_x * 2)` a written cell `(gx, gy)` lands on
    /// `(cx2 - gx, gy)` (`x`), `(gx, cy2 - gy)` (`y`) or both plus the far
    /// corner (`both`); targets outside the canvas clip away, and a cell on
    /// the axis line is written exactly once. An illegal axis or center
    /// rejects the scope before a single write is captured.
    ///
    /// ADR-0001: the scope lives in the call — it carries every parameter and
    /// sub-operation with it and stores no drawing state on the canvas.
    pub fn begin_symmetry(
        &mut self,
        axis: &str,
        center_x: Option<f64>,
        center_y: Option<f64>,
    ) -> Result<(), CanvasError> {
        let axis = match axis.trim().to_ascii_lowercase().as_str() {
            "x" => SymmetryAxis::X,
            "y" => SymmetryAxis::Y,
            "both" => SymmetryAxis::Both,
            _ => {
                return Err(CanvasError::InvalidOp {
                    message: format!(
                        "axis 只能是 x、y 或 both（x 沿垂直中轴左右对称、y 沿水平中轴上下对称、both 同时两个方向四向对称，忽略首尾空白、大小写不敏感），当前为「{axis}」。"
                    ),
                });
            }
        };
        let cx2 = Self::symmetry_center2(center_x, self.width - 1, "center_x")?;
        let cy2 = Self::symmetry_center2(center_y, self.height - 1, "center_y")?;
        self.symmetry.push(SymmetryFrame {
            axis,
            cx2,
            cy2,
            writes: Vec::new(),
            touched: BTreeSet::new(),
        });
        Ok(())
    }

    /// One doubled axis position of a `symmetry` scope: a finite multiple of
    /// `0.5` (`15.0`, `15.5`) inside `0.0..=extent`, defaulting to the
    /// geometric center — the same rule the `mirror` op publishes.
    fn symmetry_center2(center: Option<f64>, extent: u32, name: &str) -> Result<i32, CanvasError> {
        let center = center.unwrap_or(f64::from(extent) / 2.0);
        let doubled = center * 2.0;
        if !center.is_finite() || doubled != doubled.round() {
            return Err(CanvasError::InvalidOp {
                message: format!(
                    "{name} 必须是有限数值且为 0.5 的整数倍（如 15.0 或 15.5），当前为 {center}。"
                ),
            });
        }
        if !(0.0..=f64::from(extent)).contains(&center) {
            return Err(CanvasError::InvalidOp {
                message: format!(
                    "{name} 超出画布范围：必须在 0.0..={extent} 之间，当前为 {center}。"
                ),
            });
        }
        Ok(doubled.round() as i32)
    }

    /// Mirror every write captured since the last sync of the innermost
    /// `symmetry` scope onto its symmetric position(s).
    ///
    /// The captured writes replay in write order, so a later write wins at
    /// overlapping targets exactly like the children's own writes. Each write
    /// replays its **whole** orbit — the source cell included, not only the
    /// mirror targets — because one child can write both ends of the same orbit
    /// (two `pixels` landing left and right of the axis, or a `grid` painting
    /// both sides): the last write then wins on every cell of the orbit and the
    /// result stays symmetric. A target equal to its source (the axis line
    /// cell) is de-duplicated, so that cell is still written only once per
    /// replay, and targets outside the canvas clip away. The mirror writes are
    /// ordinary writes: a nested outer scope captures them in turn.
    pub fn sync_symmetry(&mut self) {
        let Some(mut frame) = self.symmetry.pop() else {
            return;
        };
        let width = self.width as i32;
        let height = self.height as i32;
        let writes = std::mem::take(&mut frame.writes);
        for (x, y, cell) in writes {
            // The full symmetric orbit, source cell first. At most four cells,
            // so both the orbit and its clipped/deduplicated targets live on
            // the stack — no per-write heap allocation.
            let mut orbit = [(0i32, 0i32); 4];
            let orbit_len = match frame.axis {
                SymmetryAxis::X => {
                    orbit[0] = (x, y);
                    orbit[1] = (frame.cx2 - x, y);
                    2
                }
                SymmetryAxis::Y => {
                    orbit[0] = (x, y);
                    orbit[1] = (x, frame.cy2 - y);
                    2
                }
                SymmetryAxis::Both => {
                    orbit[0] = (x, y);
                    orbit[1] = (frame.cx2 - x, y);
                    orbit[2] = (x, frame.cy2 - y);
                    orbit[3] = (frame.cx2 - x, frame.cy2 - y);
                    4
                }
            };
            let mut targets = [(0i32, 0i32); 4];
            let mut target_len = 0;
            for &(tx, ty) in &orbit[..orbit_len] {
                if tx < 0 || ty < 0 || tx >= width || ty >= height {
                    continue;
                }
                if targets[..target_len].contains(&(tx, ty)) {
                    continue;
                }
                targets[target_len] = (tx, ty);
                target_len += 1;
            }
            for &(tx, ty) in &targets[..target_len] {
                frame.touched.insert((tx, ty));
                let index = (ty as u32 * self.width + tx as u32) as usize;
                self.write_cell(index, cell);
            }
        }
        self.symmetry.push(frame);
    }

    /// Close the innermost `symmetry` scope and return the number of distinct
    /// cells it wrote — the children's writes and the mirrored ones together.
    pub fn end_symmetry(&mut self) -> usize {
        self.symmetry.pop().map_or(0, |frame| frame.touched.len())
    }

    fn require_point(&self, x: u32, y: u32) -> Result<(), CanvasError> {
        if x >= self.width || y >= self.height {
            return Err(CanvasError::OutOfBounds {
                x,
                y,
                width: self.width,
                height: self.height,
            });
        }
        Ok(())
    }
    /// Render this canvas at `SCALE` with nearest-neighbor scaling.
    ///
    /// Same bytes as [`CanvasFrame::encode_png_8x`]; kept for tests, since
    /// every production export encodes a [`CanvasFrame`] snapshot.
    #[cfg(test)]
    pub fn encode_png_8x(&self) -> Result<Vec<u8>, image::ImageError> {
        encode_png_8x_from(self.width, self.height, |index| self.rgb_at(index))
    }
}

/// Collapse one `symmetry` frame's capture log to the last write of every cell,
/// preserving the relative order of those last writes.
///
/// The capture keeps every write in order so the mirror replay can honour
/// last-write-wins. A nested `both` scope can multiply that log without bound,
/// so past twice the canvas area it is compacted. Dropping every earlier write
/// of a cell cannot change the replayed picture: only the last value written to
/// a cell decides it, and the surviving writes keep their mutual order.
fn compact_symmetry_writes(writes: &mut Vec<(i32, i32, Cell)>) {
    let mut seen = BTreeSet::new();
    let mut kept = Vec::with_capacity(writes.len());
    for &(x, y, cell) in writes.iter().rev() {
        if seen.insert((x, y)) {
            kept.push((x, y, cell));
        }
    }
    kept.reverse();
    *writes = kept;
}

/// Render one frame at [`SCALE`] with nearest-neighbor scaling.
///
/// Empty cells become transparent pixels; beads become opaque. The accessor
/// keeps the render shared between a live canvas and an export frame.
fn encode_png_8x_from(
    width: u32,
    height: u32,
    rgb_at: impl Fn(usize) -> Option<[u8; 3]>,
) -> Result<Vec<u8>, image::ImageError> {
    let img = ImageBuffer::from_fn(width, height, |x, y| {
        let index = (y * width + x) as usize;
        match rgb_at(index) {
            Some([r, g, b]) => Rgba([r, g, b, 255]),
            None => Rgba([0, 0, 0, 0]),
        }
    });
    let scaled = image::imageops::resize(&img, width * SCALE, height * SCALE, FilterType::Nearest);
    let mut buf = Vec::new();
    DynamicImage::ImageRgba8(scaled).write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)?;
    Ok(buf)
}

enum RegionAddress {
    Delta(i32, i32),
    Origin(i32, i32),
}

struct PlacedRegion {
    /// Intended destination top-left; may sit off the canvas, where the blit
    /// clips it.
    ox: i64,
    oy: i64,
    w: u32,
    h: u32,
}

/// Stamp the buffer onto the destination.
///
/// Returns how many distinct cells end up with a different bead code: each
/// destination cell is compared exactly once against `before`, the untouched
/// grid. Cells the intended rectangle places outside the canvas are clipped,
/// and with `skip_empty` the buffer's empty cells (空格) are not stamped at
/// all — the destination keeps whatever it held under them.
fn blit_region(
    cells: &mut [Cell],
    before: &[Cell],
    width: u32,
    height: u32,
    buffer: &[Cell],
    place: &PlacedRegion,
    skip_empty: bool,
) -> usize {
    let mut written = 0;
    for row in 0..place.h {
        for col in 0..place.w {
            let px = place.ox + i64::from(col);
            let py = place.oy + i64::from(row);
            if px < 0 || py < 0 || px >= i64::from(width) || py >= i64::from(height) {
                continue;
            }
            let source = buffer[(row * place.w + col) as usize];
            if skip_empty && source.is_none() {
                continue;
            }
            let index = ((py as u32) * width + (px as u32)) as usize;
            cells[index] = source;
            if before[index] != cells[index] {
                written += 1;
            }
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    /// Display-color view of the grid for assertions that used to read the old
    /// parallel RGB array. Empty cells report the white they displayed as; the
    /// canvas itself stores no RGB for them.
    fn rgbs(canvas: &Canvas) -> Vec<[u8; 3]> {
        let empty = canvas.pack().white_rgb();
        (0..canvas.cells.len())
            .map(|index| canvas.rgb_at(index).unwrap_or(empty))
            .collect()
    }

    // Compare all observable state with the established draw_pixels path.
    fn assert_drawing_state(draw: impl Fn(&mut Canvas, &str, BrushSize)) {
        let mode = palette::mard_221();
        {
            let red = mode.resolve_color("F5").unwrap();
            for empty in [true, false] {
                for brush in [
                    BrushSize::One,
                    BrushSize::Two,
                    BrushSize::Four,
                    BrushSize::Eight,
                ] {
                    let mut canvas = if empty {
                        Canvas::new_empty(9, 9, mode).unwrap()
                    } else {
                        Canvas::new(9, 9, mode).unwrap()
                    };
                    let mut expected = canvas.clone();
                    draw(&mut canvas, red.name, brush);
                    let updates: Vec<_> = rgbs(&canvas)
                        .iter()
                        .enumerate()
                        .filter(|(_, rgb)| **rgb == red.rgb)
                        .map(|(i, _)| stamp((i % 9) as i32, (i / 9) as i32, "f5"))
                        .collect();
                    assert!(!updates.is_empty());
                    expected.paint(&updates, BrushSize::One).unwrap();
                    assert_eq!(
                        canvas.codes(),
                        expected.codes(),
                        "{mode:?}, empty={empty}, {brush:?}"
                    );
                    assert_eq!(
                        canvas.encode_png_8x().unwrap(),
                        expected.encode_png_8x().unwrap()
                    );
                    assert_eq!(
                        crate::pattern::counts(&canvas.frame()),
                        crate::pattern::counts(&expected.frame())
                    );
                    assert_eq!(
                        crate::pattern::encode_png(&canvas.frame()).unwrap(),
                        crate::pattern::encode_png(&expected.frame()).unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn cell_accessors_read_canonical_code_and_rgb_in_place() {
        // The 8x preview, the pattern sheet and transplant write-back read each
        // cell through these accessors instead of a parallel RGB array. Empty
        // cells stay distinct from H2 beads even though they share a display
        // color, and no RGB lookup goes back through the palette by color.
        let mut c = Canvas::new_empty(3, 1, palette::mard_221()).unwrap();
        c.paint(&[stamp(0, 0, "H2"), stamp(2, 0, "正红")], BrushSize::One)
            .unwrap();
        assert_eq!(c.code_at(0), Some("H2"));
        assert_eq!(c.rgb_at(0), Some([0xFE, 0xFF, 0xFF]));
        assert_eq!(c.code_at(1), None);
        assert_eq!(c.rgb_at(1), None);
        assert_eq!(c.code_at(2), Some("F2"));
        assert_eq!(c.rgb_at(2), Some([0xFC, 0x3D, 0x46]));
    }

    #[test]
    fn shape_dash_color_hollows_fill_and_stroke_like_pixels_dash() {
        // Every geometry primitive takes `-` in fill and stroke mode: the cells
        // become empty (空格), never an H2 white bead — exactly what writing
        // `-` through `pixels` at the same cells does.
        let mode = palette::mard_221();
        {
            for fill in [true, false] {
                for name in [
                    "line", "rect", "triangle", "circle", "ellipse", "diamond", "curve",
                ] {
                    let draw = |c: &mut Canvas, color: &str| match name {
                        "line" => {
                            c.paint_line(1, 1, 5, 3, color, BrushSize::One).unwrap();
                        }
                        "rect" => {
                            c.paint_rect(1, 1, 5, 4, color, fill, BrushSize::One)
                                .unwrap();
                        }
                        "triangle" => {
                            c.paint_triangle(1, 1, 6, 1, 3, 5, color, fill, BrushSize::One)
                                .unwrap();
                        }
                        "circle" => {
                            c.paint_circle(1, 1, 5, color, fill, BrushSize::One)
                                .unwrap();
                        }
                        "ellipse" => {
                            c.paint_ellipse(1, 1, 6, 4, color, fill, BrushSize::One)
                                .unwrap();
                        }
                        "diamond" => {
                            c.paint_diamond(1, 1, 6, 5, color, fill, BrushSize::One)
                                .unwrap();
                        }
                        "curve" => {
                            c.paint_curve(&[(1, 1), (3, 0), (5, 4)], color, BrushSize::One)
                                .unwrap();
                        }
                        other => panic!("unknown primitive {other}"),
                    };

                    // Paint the primitive with a bead, then hollow it out with
                    // `-`, and compare against writing `-` through `pixels` at
                    // exactly the cells the first call painted.
                    let mut painted = Canvas::new(8, 8, mode).unwrap();
                    draw(&mut painted, "纯黑");
                    let cells: Vec<(u32, u32)> =
                        cells_with(&painted, black()).into_iter().collect();
                    assert!(!cells.is_empty(), "{name} painted nothing");

                    draw(&mut painted, "-");
                    assert_eq!(painted.undo_len(), 2, "{name} fill={fill}");
                    // The hollowed cells are empty (空格), never H2 white beads;
                    // the untouched background beads stay untouched.
                    for &(x, y) in &cells {
                        assert_eq!(
                            painted.codes()[(y * 8 + x) as usize],
                            None,
                            "{name} fill={fill} kept a bead at ({x},{y})"
                        );
                    }

                    let mut via_pixels = Canvas::new(8, 8, mode).unwrap();
                    let updates: Vec<_> = cells
                        .iter()
                        .map(|&(x, y)| stamp(x as i32, y as i32, "H7"))
                        .collect();
                    via_pixels.paint(&updates, BrushSize::One).unwrap();
                    let clears: Vec<_> = cells
                        .iter()
                        .map(|&(x, y)| stamp(x as i32, y as i32, "-"))
                        .collect();
                    via_pixels.paint(&clears, BrushSize::One).unwrap();
                    assert_eq!(painted.codes(), via_pixels.codes(), "{name} fill={fill}");
                    assert_eq!(rgbs(&painted), rgbs(&via_pixels), "{name} fill={fill}");
                }
            }
        }
    }

    #[test]
    fn geometry_clips_signed_coordinates_and_overflow_to_the_edges() {
        // A rect over the top-left corner keeps its 2x2 on-canvas part.
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        canvas
            .paint_rect(-2, -2, 1, 1, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(
            cells_with(&canvas, black()),
            HashSet::from([(0, 0), (1, 0), (0, 1), (1, 1)])
        );
        // A line crossing the canvas from far left clips to the visible span.
        let mut line = Canvas::new(4, 4, palette::mard_221()).unwrap();
        line.paint_line(-3, 0, 6, 0, "纯黑", BrushSize::One)
            .unwrap();
        assert_eq!(
            cells_with(&line, black()),
            HashSet::from([(0, 0), (1, 0), (2, 0), (3, 0)])
        );
        // Bottom-right overflow: the 3x3 diamond is a plus shape, so only its
        // top tip and left arm survive the 4x4 corner.
        let mut diamond = Canvas::new(4, 4, palette::mard_221()).unwrap();
        diamond
            .paint_diamond(2, 2, 3, 3, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(
            cells_with(&diamond, black()),
            HashSet::from([(3, 2), (2, 3), (3, 3)])
        );
        // Circle, ellipse, triangle and curve over the edges keep exactly
        // their on-canvas cells and hug the edges.
        let mut circle = Canvas::new(8, 8, palette::mard_221()).unwrap();
        circle
            .paint_circle(-2, 1, 5, "纯黑", true, BrushSize::One)
            .unwrap();
        let disk = cells_with(&circle, black());
        let expected: HashSet<(u32, u32)> = shapes::circle_fill_points(-2, 1, 5)
            .into_iter()
            .filter(|&(x, y)| (0..8).contains(&x) && (0..8).contains(&y))
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert_eq!(disk, expected);
        assert!(disk.contains(&(0, 3)), "disk must hug the left edge");
        assert!(
            shapes::circle_fill_points(-2, 1, 5)
                .iter()
                .any(|&(x, _)| x < 0),
            "fixture should actually stick out"
        );

        let mut ellipse = Canvas::new(8, 8, palette::mard_221()).unwrap();
        ellipse
            .paint_ellipse(5, 5, 6, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        let oval = cells_with(&ellipse, black());
        let expected: HashSet<(u32, u32)> = shapes::ellipse_fill_points(5, 5, 6, 4)
            .into_iter()
            .filter(|&(x, y)| (0..8).contains(&x) && (0..8).contains(&y))
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert_eq!(oval, expected);
        assert!(oval.contains(&(7, 6)), "oval must hug the right edge");

        let mut triangle = Canvas::new(8, 8, palette::mard_221()).unwrap();
        triangle
            .paint_triangle(-2, -2, 3, -1, 1, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        let tri = cells_with(&triangle, black());
        let expected: HashSet<(u32, u32)> = shapes::triangle_fill_points(-2, -2, 3, -1, 1, 4)
            .into_iter()
            .filter(|&(x, y)| (0..8).contains(&x) && (0..8).contains(&y))
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert_eq!(tri, expected);
        assert!(!tri.is_empty());

        let mut curve = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let written = curve
            .paint_curve(&[(-3, 4), (2, 2), (10, 4)], "纯黑", BrushSize::One)
            .unwrap();
        assert!(written > 0, "the visible arc must paint");
        assert_eq!(curve.undo_len(), 1);
    }

    #[test]
    fn geometry_out_of_range_coordinates_reject_the_whole_op() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        let before_undo = canvas.undo_len();
        let errors = [
            canvas
                .paint_line(-129, 0, 3, 3, "纯黑", BrushSize::One)
                .unwrap_err(),
            canvas
                .paint_rect(0, 257, 3, 3, "纯黑", true, BrushSize::One)
                .unwrap_err(),
            canvas
                .paint_triangle(0, 0, 300, 0, 1, 3, "纯黑", true, BrushSize::One)
                .unwrap_err(),
            canvas
                .paint_circle(-300, 0, 4, "纯黑", true, BrushSize::One)
                .unwrap_err(),
            canvas
                .paint_ellipse(0, 300, 4, 4, "纯黑", true, BrushSize::One)
                .unwrap_err(),
            canvas
                .paint_diamond(0, -200, 4, 4, "纯黑", true, BrushSize::One)
                .unwrap_err(),
            canvas
                .paint_curve(&[(0, 0), (2, 400)], "纯黑", BrushSize::One)
                .unwrap_err(),
        ];
        for err in errors {
            assert!(
                matches!(&err, CanvasError::CoordinateOutOfRange { .. }),
                "{err:?}"
            );
            let message = err.to_string();
            assert!(message.contains("-128"), "{message}");
            assert!(message.contains("256"), "{message}");
        }
        // The rejected calls changed nothing at all.
        assert_eq!(canvas.codes(), before.as_slice());
        assert_eq!(canvas.undo_len(), before_undo);
        // The interval bounds themselves are legal.
        assert!(
            canvas
                .paint_line(-128, 256, 0, 0, "纯黑", BrushSize::One)
                .is_ok()
        );
    }

    #[test]
    fn line_keeps_bead_state() {
        assert_drawing_state(|c, color, brush| {
            c.paint_line(0, 0, 5, 1, color, brush).unwrap();
        });
    }

    #[test]
    fn rect_keeps_bead_state() {
        for fill in [false, true] {
            assert_drawing_state(|c, color, brush| {
                c.paint_rect(0, 0, 4, 3, color, fill, brush).unwrap();
            });
        }
    }

    #[test]
    fn triangle_keeps_bead_state() {
        for fill in [false, true] {
            assert_drawing_state(|c, color, brush| {
                c.paint_triangle(0, 0, 4, 0, 0, 4, color, fill, brush)
                    .unwrap();
            });
        }
    }

    #[test]
    fn circle_keeps_bead_state() {
        for fill in [false, true] {
            assert_drawing_state(|c, color, brush| {
                c.paint_circle(1, 1, 3, color, fill, brush).unwrap();
            });
        }
    }

    #[test]
    fn ellipse_keeps_bead_state() {
        for fill in [false, true] {
            assert_drawing_state(|c, color, brush| {
                c.paint_ellipse(1, 1, 3, 2, color, fill, brush).unwrap();
            });
        }
    }

    #[test]
    fn diamond_keeps_bead_state() {
        for fill in [false, true] {
            assert_drawing_state(|c, color, brush| {
                c.paint_diamond(2, 2, 7, 5, color, fill, brush).unwrap();
            });
        }
    }

    #[test]
    fn flood_fill_keeps_bead_state() {
        assert_drawing_state(|c, color, _| {
            assert_eq!(c.flood_fill(0, 0, color).unwrap(), 81);
        });
    }

    #[test]
    fn flood_fill_distinguishes_empty_cells_from_white_beads() {
        let mode = palette::mard_221();
        {
            let mut c = Canvas::new_empty(3, 1, mode).unwrap();
            c.paint(&[stamp(1, 0, "H2")], BrushSize::One).unwrap();
            assert_eq!(c.flood_fill(0, 0, "h2").unwrap(), 1);
            assert_eq!(c.codes(), &[Some("H2"), Some("H2"), None]);
            assert_eq!(c.flood_fill(0, 0, "H2").unwrap(), 0);
            assert_eq!(c.flood_fill(1, 0, "F5").unwrap(), 2);
            assert_eq!(c.codes(), &[Some("F5"), Some("F5"), None]);
            assert_eq!(c.flood_fill(2, 0, "F5").unwrap(), 1);
            assert_eq!(crate::pattern::counts(&c.frame()).get("F5"), Some(&3));
        }
    }

    #[test]
    fn shape_and_fill_errors_leave_bead_state_unchanged() {
        let mut c = Canvas::new_empty(4, 4, palette::mard_221()).unwrap();
        c.paint(&[stamp(0, 0, "F5")], BrushSize::One).unwrap();
        let before = c.clone();
        assert!(c.paint_line(0, 0, 3, 3, "invalid", BrushSize::One).is_err());
        assert!(c.flood_fill(0, 0, "invalid").is_err());
        assert!(c.flood_fill(4, 0, "H2").is_err());
        assert_eq!(c.codes(), before.codes());
        assert_eq!(rgbs(&c), rgbs(&before));
    }

    #[test]
    fn empty_white_and_canonical_identity_survive_painting() {
        let mode = palette::mard_221();
        {
            let mut c = Canvas::new_empty(4, 2, mode).unwrap();
            assert!(c.codes().iter().all(Option::is_none));
            c.paint(
                &[stamp(0, 0, "h2"), stamp(1, 0, mode.colors()[0].name)],
                BrushSize::One,
            )
            .unwrap();
            assert_eq!(c.codes()[0], Some("H2"));
            assert_eq!(c.codes()[1], Some(mode.colors()[0].code));
            let rgba = image::load_from_memory(&c.encode_png_8x().unwrap())
                .unwrap()
                .to_rgba8();
            assert_eq!(rgba.get_pixel(0, 0).0[3], 255);
            assert_eq!(rgba.get_pixel(16, 0).0[3], 0);
            let before = c.codes().to_vec();
            assert!(
                c.paint(&[stamp(0, 0, "-"), stamp(2, 0, "invalid")], BrushSize::One)
                    .is_err()
            );
            assert_eq!(c.codes(), before);
            c.paint(&[stamp(0, 0, "-")], BrushSize::Two).unwrap();
            assert!(c.codes()[..2].iter().all(Option::is_none));
            assert_eq!(c.codes()[4], None);
        }
    }

    #[test]
    fn shapes_and_flood_record_codes_on_empty_canvas() {
        let mut c = Canvas::new_empty(4, 4, palette::mard_221()).unwrap();
        c.paint_rect(0, 0, 1, 1, "H7", true, BrushSize::One)
            .unwrap();
        assert_eq!(c.codes()[0], Some("H7"));
        assert_eq!(c.codes()[5], Some("H7"));
        c.flood_fill(3, 3, "H2").unwrap();
        assert_eq!(c.codes()[15], Some("H2"));
        assert_eq!(c.codes()[0], Some("H7"));
        assert!(c.codes().iter().all(Option::is_some));
    }

    #[test]
    fn shapes_sync_codes_for_pattern_on_white_canvas() {
        let mut c = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let written = c.paint_line(0, 0, 7, 0, "F5", BrushSize::One).unwrap();
        assert_eq!(written, 8);
        assert_eq!(c.codes()[..8], [Some("F5"); 8][..]);
        assert_eq!(c.codes()[8], Some("H2"));
        let f5 = c.codes().iter().filter(|code| **code == Some("F5")).count();
        let h2 = c.codes().iter().filter(|code| **code == Some("H2")).count();
        assert_eq!((f5, h2), (8, 56));
    }

    #[test]
    fn distinct_codes_are_not_recovered_from_rgb() {
        let mut c = Canvas::new_empty(128, 2, palette::mard_221()).unwrap();
        for (i, color) in palette::mard_221().colors().iter().enumerate() {
            c.paint(
                &[stamp((i % 128) as i32, (i / 128) as i32, color.code)],
                BrushSize::One,
            )
            .unwrap();
            assert_eq!(c.codes()[i], Some(color.code));
        }
    }

    #[test]
    fn rejects_invalid_size() {
        assert!(matches!(
            Canvas::new(0, 16, palette::mard_221()),
            Err(CanvasError::InvalidSize { .. })
        ));
        assert!(matches!(
            Canvas::new(16, 129, palette::mard_221()),
            Err(CanvasError::InvalidSize { .. })
        ));
    }

    #[test]
    fn paints_and_rejects_out_of_bounds() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let ok = canvas
            .paint(
                &[PixelUpdate {
                    x: 1,
                    y: 2,
                    color: "中国红".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        assert_eq!(ok, 1);

        // #60 (T5): a landing point past the edge no longer rejects the call —
        // its footprint clips to zero cells and the canvas stays untouched.
        let clipped = canvas
            .paint(
                &[PixelUpdate {
                    x: 4,
                    y: 0,
                    color: "纯黑".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        assert_eq!(clipped, 0);
        assert_eq!(canvas.codes()[0], Some("H2"));
    }

    #[test]
    fn rejects_unknown_color_without_painting() {
        let mut canvas = Canvas::new(2, 2, palette::mard_221()).unwrap();
        let err = canvas
            .paint(
                &[
                    PixelUpdate {
                        x: 0,
                        y: 0,
                        color: "纯黑".into(),
                    },
                    PixelUpdate {
                        x: 1,
                        y: 1,
                        color: "彩虹".into(),
                    },
                ],
                BrushSize::One,
            )
            .unwrap_err();
        assert!(matches!(err, CanvasError::UnknownColor { .. }));
        let message = err.to_string();
        assert!(message.contains("mard-221（pack_id=1）"), "{message}");
        assert!(message.contains("list_colors"), "{message}");
        assert!(!message.contains("白色、"), "{message}");
    }

    /// #78 (T1): with the single `mard-221` pack every published Chinese name
    /// resolves — 「鹅黄」 is A15 — so nothing paints a partial picture when a
    /// later name is unknown: the whole call is rejected first.
    #[test]
    fn an_unknown_name_rejects_the_whole_paint() {
        let mut canvas = Canvas::new(2, 2, palette::mard_221()).unwrap();
        let err = canvas
            .paint(
                &[
                    PixelUpdate {
                        x: 0,
                        y: 0,
                        color: "纯黑".into(),
                    },
                    PixelUpdate {
                        x: 1,
                        y: 1,
                        color: "彩虹".into(),
                    },
                ],
                BrushSize::One,
            )
            .unwrap_err();
        assert!(matches!(err, CanvasError::UnknownColor { .. }));
        assert_eq!(rgbs(&canvas)[0], palette::mard_221().white_rgb());
    }

    #[test]
    fn unknown_names_reject_and_the_locked_pack_stays() {
        let mut canvas = Canvas::new(2, 2, palette::mard_221()).unwrap();
        assert_eq!(canvas.pack(), palette::mard_221());
        let err = canvas
            .paint(
                &[PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "红色".into(),
                }],
                BrushSize::One,
            )
            .unwrap_err();
        match &err {
            CanvasError::UnknownColor { pack, .. } => assert_eq!(*pack, palette::mard_221()),
            other => panic!("expected UnknownColor, got {other:?}"),
        }
        canvas
            .paint(
                &[PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "正红".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        assert_eq!(rgbs(&canvas)[0], [0xFC, 0x3D, 0x46]);
        canvas
            .paint(
                &[PixelUpdate {
                    x: 1,
                    y: 1,
                    color: "纯白".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        assert_eq!(rgbs(&canvas)[3], [0xFD, 0xFB, 0xFF]);
    }

    #[test]
    fn png_is_scaled_8x() {
        let canvas = Canvas::new(3, 2, palette::mard_221()).unwrap();
        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap();
        assert_eq!(img.width(), 24);
        assert_eq!(img.height(), 16);
    }

    #[test]
    fn nearest_neighbor_keeps_solid_pixels() {
        let mut canvas = Canvas::new(2, 1, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "纯黑".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0), &Rgb([0, 0, 0]));
        assert_eq!(img.get_pixel(7, 7), &Rgb([0, 0, 0]));
        assert_eq!(img.get_pixel(8, 0), &Rgb([254, 255, 255]));
    }

    fn stamp(x: i32, y: i32, color: &str) -> PixelUpdate {
        PixelUpdate {
            x,
            y,
            color: color.into(),
        }
    }

    #[test]
    fn undo_restores_previous_states() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        assert_eq!(canvas.undo_len(), 0);
        assert!(matches!(canvas.undo(1), Err(CanvasError::EmptyUndo)));

        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        canvas
            .paint(&[stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 2);
        assert_eq!(canvas.codes()[0], Some("F2"));
        assert_eq!(canvas.codes()[1], Some("H7"));

        let remaining = canvas.undo(1).unwrap();
        assert_eq!(remaining, 1);
        assert_eq!(canvas.codes()[0], Some("F2"));
        assert_eq!(canvas.codes()[1], Some("H2"));
        canvas.undo(1).unwrap();
        assert_eq!(canvas.codes()[0], Some("H2"));
        assert!(matches!(canvas.undo(1), Err(CanvasError::EmptyUndo)));
    }

    /// #57: the undo history keeps at most 16 steps and evicts the oldest step
    /// on overflow. Reverts are one-directional and restore the previous grid
    /// exactly, cell by cell.
    #[test]
    fn undo_keeps_at_most_16_steps_and_evicts_the_oldest() {
        let mut canvas = Canvas::new(20, 1, palette::mard_221()).unwrap();
        for i in 0..17u32 {
            canvas
                .paint(&[stamp(i as i32, 0, "正红")], BrushSize::One)
                .unwrap();
        }
        // 17 recorded steps overflow the 16-step cap, so the oldest step — the
        // blank canvas from before the first stamp — is evicted.
        assert_eq!(canvas.undo_len(), 16);

        // Reverting a few steps at a time restores each earlier grid exactly.
        assert_eq!(canvas.undo(1).unwrap(), 15);
        assert_eq!(canvas.codes()[16], Some("H2"));
        assert_eq!(canvas.codes()[15], Some("F2"));
        assert_eq!(canvas.undo(2).unwrap(), 13);
        assert_eq!(canvas.codes()[14], Some("H2"));
        assert_eq!(canvas.codes()[13], Some("F2"));

        // The surviving history ends one stamp past the blank canvas; the
        // evicted oldest step is unreachable and further undos report none.
        assert_eq!(canvas.undo(13).unwrap(), 0);
        assert_eq!(canvas.codes()[0], Some("F2"));
        assert!(canvas.codes()[1..].iter().all(|code| *code == Some("H2")));
        assert!(matches!(canvas.undo(1), Err(CanvasError::EmptyUndo)));
    }

    /// #57: the three creation fills set only the initial cells — `white` lays
    /// H2 beads, `empty` leaves empty cells and `background_color` lays that
    /// bead everywhere. The fill is ordinary cell state: a draw rewrites it
    /// like any other cell and an undo restores the creation grid exactly, so
    /// nothing about the creation lives outside the grid itself.
    #[test]
    fn create_fill_variants_set_only_the_initial_cells() {
        let variants: [(Canvas, Vec<Option<&'static str>>); 3] = [
            (
                Canvas::new(2, 2, palette::mard_221()).unwrap(),
                vec![Some("H2"); 4],
            ),
            (
                Canvas::new_empty(2, 2, palette::mard_221()).unwrap(),
                vec![None; 4],
            ),
            (
                Canvas::new_with_color(2, 2, palette::mard_221(), "正红").unwrap(),
                vec![Some("F2"); 4],
            ),
        ];
        for (mut canvas, expected) in variants {
            assert_eq!(canvas.codes(), expected.as_slice());
            assert_eq!(canvas.undo_len(), 0);

            // A draw rewrites the fill like any other cell, and one undo
            // restores the creation grid exactly.
            canvas
                .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
                .unwrap();
            assert_eq!(canvas.codes()[0], Some("H7"));
            canvas.undo(1).unwrap();
            assert_eq!(canvas.codes(), expected.as_slice());
        }

        // The whole fill is plain cells: replacing it recolors every cell and
        // undoing brings the creation grid back cell by cell.
        let mut filled = Canvas::new_with_color(2, 2, palette::mard_221(), "正红").unwrap();
        assert_eq!(
            filled
                .replace_color(Some("F2"), Some("纯黑"), None, None, None, None, None)
                .unwrap()
                .written,
            4
        );
        assert_eq!(filled.codes(), &vec![Some("H7"); 4][..]);
        filled.undo(1).unwrap();
        assert_eq!(filled.codes(), &vec![Some("F2"); 4][..]);
    }

    /// #57: zero-change calls and aborted batches record no undo step — only
    /// effective draws and batches that actually write commit history.
    #[test]
    fn zero_change_calls_and_aborted_batches_record_no_undo_step() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 1);

        // Zero-change calls record no undo step.
        assert_eq!(canvas.flood_fill(0, 0, "正红").unwrap(), 0);
        assert_eq!(
            canvas
                .copy_region(0, 0, 1, 1, Some(0), Some(0), None, None, false)
                .unwrap()
                .written,
            0
        );
        assert_eq!(canvas.undo_len(), 1);

        // An aborted batch rolls back its writes and records nothing.
        canvas.begin_batch();
        canvas
            .paint(&[stamp(3, 3, "纯黑")], BrushSize::One)
            .unwrap();
        canvas.abort_batch();
        assert_eq!(canvas.undo_len(), 1);
        assert_eq!(canvas.codes()[3 + 8 * 3], Some("H2"));

        // A batch that writes nothing commits no undo step.
        canvas.begin_batch();
        canvas.flood_fill(0, 0, "正红").unwrap();
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), 1);

        // A batch that writes commits exactly one undo step, and so does a
        // single effective draw.
        canvas.begin_batch();
        canvas
            .paint(&[stamp(4, 4, "纯黑")], BrushSize::One)
            .unwrap();
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), 2);
        canvas
            .paint(&[stamp(5, 5, "明黄")], BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 3);
    }

    #[test]
    fn undo_caps_history_and_batches_merge_into_one_step() {
        let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
        for i in 0..(MAX_UNDO + 5) {
            let x = (i % 16) as u32;
            let y = ((i / 16) % 16) as u32;
            canvas
                .paint(&[stamp(x as i32, y as i32, "正红")], BrushSize::One)
                .unwrap();
        }
        assert_eq!(canvas.undo_len(), MAX_UNDO);

        let mut batch = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let blank = batch.codes().to_vec();
        batch.begin_batch();
        batch.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        batch.paint(&[stamp(1, 0, "纯黑")], BrushSize::One).unwrap();
        batch.paint(&[stamp(2, 0, "明黄")], BrushSize::One).unwrap();
        batch.end_batch();
        assert_eq!(batch.undo_len(), 1);
        batch.undo(1).unwrap();
        assert_eq!(batch.codes(), &blank[..]);
    }

    #[test]
    fn batch_undo_survives_a_full_history() {
        // The batch snapshot is taken up front, so a batch issued while the
        // history is full must still revert as a single step. Merging after the
        // fact used to lose the pre-batch state to eviction.
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        for i in 0..MAX_UNDO {
            canvas
                .paint(
                    &[stamp((i % 8) as i32, (i / 8) as i32, "H7")],
                    BrushSize::One,
                )
                .unwrap();
        }
        assert_eq!(canvas.undo_len(), MAX_UNDO);
        let before = canvas.codes().to_vec();

        canvas.begin_batch();
        for y in 4..8 {
            canvas.paint_line(0, y, 7, y, "F5", BrushSize::One).unwrap();
        }
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), MAX_UNDO);
        assert_eq!(canvas.codes()[4 * 8], Some("F5"));

        canvas.undo(1).unwrap();
        assert_eq!(
            canvas.codes(),
            &before[..],
            "one undo must revert the batch"
        );
    }

    #[test]
    fn empty_batch_records_no_undo_step() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        canvas.begin_batch();
        // Filling the seed with the color already there writes nothing.
        canvas.flood_fill(0, 0, "H2").unwrap();
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), 0);

        canvas.begin_batch();
        canvas.paint_line(0, 0, 7, 0, "H7", BrushSize::One).unwrap();
        canvas.flood_fill(0, 0, "H7").unwrap();
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), 1);
    }

    /// Paint one bead per cell until the undo history is full.
    ///
    /// Needs a canvas with at least [`MAX_UNDO`] cells; every step writes one
    /// fresh cell, so the history reaches the cap without any no-op step.
    fn paint_full_undo_history(canvas: &mut Canvas) {
        let width = canvas.width();
        for i in 0..MAX_UNDO {
            let x = (i as u32) % width;
            let y = (i as u32) / width;
            let color = if i % 2 == 0 { "正红" } else { "纯黑" };
            canvas
                .paint(&[stamp(x as i32, y as i32, color)], BrushSize::One)
                .unwrap();
        }
        assert_eq!(canvas.undo_len(), MAX_UNDO);
    }

    #[test]
    fn fully_clipped_shapes_keep_the_oldest_step_of_a_full_history() {
        // 8×8 canvas: legal anchors whose every rasterized cell is outside.
        // This used to push a snapshot, evict the oldest step at the cap, and
        // then drop the new one, leaving one step fewer than the cap.
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let blank = canvas.codes().to_vec();
        paint_full_undo_history(&mut canvas);
        let full = canvas.codes().to_vec();

        let written = [
            canvas
                .paint_circle(7, 7, 512, "碧绿", true, BrushSize::One)
                .unwrap(),
            canvas
                .paint_circle(7, 7, 512, "碧绿", false, BrushSize::One)
                .unwrap(),
            canvas
                .paint_ellipse(7, 7, 512, 511, "湖蓝", true, BrushSize::One)
                .unwrap(),
            canvas
                .paint_ellipse(7, 7, 511, 512, "湖蓝", false, BrushSize::One)
                .unwrap(),
        ];
        assert_eq!(written, [0, 0, 0, 0]);
        assert_eq!(canvas.undo_len(), MAX_UNDO);
        assert_eq!(canvas.codes(), full.as_slice());

        // Every one of the earlier steps is still reachable, so undoing all
        // of them lands back on the blank canvas the history started from.
        canvas.undo(MAX_UNDO).unwrap();
        assert_eq!(canvas.codes(), blank.as_slice());
        assert_eq!(canvas.undo_len(), 0);
    }

    #[test]
    fn repeated_zero_hit_shapes_leave_a_full_history_untouched() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let blank = canvas.codes().to_vec();
        paint_full_undo_history(&mut canvas);
        let full = canvas.codes().to_vec();

        for _ in 0..5 {
            // Brush footprints that miss the 8×8 canvas on every point.
            assert_eq!(
                canvas
                    .paint_shape_points(&[(9, 9), (9, 0), (0, 9)], "纯黑", BrushSize::Four)
                    .unwrap(),
                0
            );
            // A point set entirely past the right edge: every stamp is clipped.
            assert_eq!(
                canvas
                    .paint_shape_points(&[(8, 8), (12, 3)], "纯黑", BrushSize::One)
                    .unwrap(),
                0
            );
            assert_eq!(
                canvas
                    .paint_circle(7, 7, 512, "正红", false, BrushSize::One)
                    .unwrap(),
                0
            );
            assert_eq!(canvas.undo_len(), MAX_UNDO);
            assert_eq!(canvas.codes(), full.as_slice());
        }

        canvas.undo(MAX_UNDO).unwrap();
        assert_eq!(canvas.codes(), blank.as_slice());
    }

    #[test]
    fn clipped_shape_in_a_full_batch_keeps_the_pre_batch_state() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        paint_full_undo_history(&mut canvas);
        let before = canvas.codes().to_vec();

        // A batch made only of fully clipped ops writes nothing, so it records
        // no empty step and does not evict an older one.
        canvas.begin_batch();
        assert_eq!(
            canvas
                .paint_shape_points(&[(8, 8), (12, 3)], "纯黑", BrushSize::One)
                .unwrap(),
            0
        );
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), MAX_UNDO);
        assert_eq!(canvas.codes(), before.as_slice());

        // Mixing a clipped op with a real one keeps one step for the batch, and
        // that step restores the state from before the batch.
        canvas.begin_batch();
        assert_eq!(
            canvas
                .paint_shape_points(&[(8, 8), (12, 3)], "纯黑", BrushSize::One)
                .unwrap(),
            0
        );
        canvas
            .paint(&[stamp(0, 0, "明黄")], BrushSize::One)
            .unwrap();
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), MAX_UNDO);
        assert_ne!(canvas.codes(), before.as_slice());
        canvas.undo(1).unwrap();
        assert_eq!(canvas.codes(), before.as_slice());
        assert_eq!(canvas.undo_len(), MAX_UNDO - 1);
    }

    #[test]
    fn abort_batch_restores_the_pre_batch_state_and_keeps_undo() {
        // Aborting must roll the cells back to the snapshot taken by
        // begin_batch, and must not add or evict a step.
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        assert_eq!(canvas.undo_len(), 1);

        canvas.begin_batch();
        canvas
            .paint(&[stamp(1, 1, "明黄")], BrushSize::One)
            .unwrap();
        canvas.flood_fill(0, 0, "正红").unwrap();
        assert_eq!(canvas.codes()[0], Some("F2"));
        assert_eq!(canvas.codes()[4 + 1], Some("A4"));

        canvas.abort_batch();
        assert_eq!(canvas.codes(), before.as_slice());
        assert_eq!(canvas.undo_len(), 1);

        // The one earlier step is still the only reachable step.
        canvas.undo(1).unwrap();
        assert!(canvas.codes().iter().all(|code| *code == Some("H2")));

        // Without an active batch, aborting is a safe no-op.
        canvas.abort_batch();
        assert_eq!(canvas.undo_len(), 0);
    }

    #[test]
    fn abort_batch_leaves_a_full_history_and_reaches_the_blank_canvas() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let blank = canvas.codes().to_vec();
        paint_full_undo_history(&mut canvas);
        let full = canvas.codes().to_vec();

        canvas.begin_batch();
        canvas.paint_line(0, 0, 7, 0, "F5", BrushSize::One).unwrap();
        canvas.flood_fill(7, 7, "纯黑").unwrap();
        canvas.abort_batch();

        assert_eq!(canvas.undo_len(), MAX_UNDO);
        assert_eq!(canvas.codes(), full.as_slice());

        // All earlier steps survive, so undoing them lands on the blank
        // canvas the history started from.
        canvas.undo(MAX_UNDO).unwrap();
        assert_eq!(canvas.codes(), blank.as_slice());
        assert_eq!(canvas.undo_len(), 0);
    }

    #[test]
    fn frame_copies_the_current_grid_without_history_or_batch_state() {
        let mut canvas = Canvas::new(3, 2, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "H2"), stamp(2, 1, "F2")], BrushSize::One)
            .unwrap();
        let frame = canvas.frame();
        assert_eq!(frame.width(), 3);
        assert_eq!(frame.height(), 2);
        assert_eq!(frame.pack(), palette::mard_221());
        for index in 0..6 {
            assert_eq!(frame.code_at(index), canvas.code_at(index));
            assert_eq!(frame.rgb_at(index), canvas.rgb_at(index));
        }
        assert_eq!(
            frame.encode_png_8x().unwrap(),
            canvas.encode_png_8x().unwrap()
        );
        let counts = crate::pattern::counts(&frame);
        assert_eq!(counts.get("H2"), Some(&5));
        assert_eq!(counts.get("F2"), Some(&1));

        // The frame is a copy: later draws do not reach it, and it carries no
        // undo history to replay.
        canvas.paint(&[stamp(1, 0, "H7")], BrushSize::One).unwrap();
        assert_eq!(frame.code_at(1), Some("H2"));
        assert_eq!(canvas.code_at(1), Some("H7"));
    }

    #[test]
    fn transplant_changed_agrees_with_written() {
        let mut canvas = Canvas::new(6, 6, palette::mard_221()).unwrap();
        // A uniform block copied onto matching beads changes no cell: nothing
        // is written and no undo step is recorded.
        let copied = canvas
            .copy_region(0, 0, 2, 2, Some(2), Some(2), None, None, false)
            .unwrap();
        assert!(!copied.changed);
        assert_eq!(copied.written, 0);
        assert_eq!(canvas.undo_len(), 0);

        canvas
            .paint(&[stamp(1, 1, "正红"), stamp(2, 1, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        let undo = canvas.undo_len();
        let copied = canvas
            .copy_region(1, 1, 2, 1, Some(0), Some(2), None, None, false)
            .unwrap();
        // Independent oracle: count the cells that differ between the public
        // before/after grid views.
        let changed_cells = canvas
            .codes()
            .iter()
            .zip(before.iter())
            .filter(|(after, before)| after != before)
            .count();
        assert!(copied.written > 0);
        assert_eq!(copied.written, changed_cells);
        assert_eq!(copied.changed, copied.written > 0);
        assert_eq!(canvas.undo_len(), undo + 1);

        // Overlapping copy: the destination covers half of the source, so those
        // cells count only when their final bead differs from the pre-copy grid.
        let mut overlap = Canvas::new(6, 6, palette::mard_221()).unwrap();
        overlap
            .paint(
                &[
                    stamp(1, 1, "正红"),
                    stamp(2, 1, "正红"),
                    stamp(1, 2, "正红"),
                    stamp(2, 2, "正红"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let before_overlap = overlap.codes().to_vec();
        let copied = overlap
            .copy_region(1, 1, 2, 2, Some(1), Some(0), None, None, false)
            .unwrap();
        // The source stays and the shared column (2, 1)/(2, 2) already holds
        // red, so only the new right column turns red: two changes.
        assert_eq!(copied.written, 2, "{copied:?}");
        assert!(copied.changed);
        let changed_cells = overlap
            .codes()
            .iter()
            .zip(before_overlap.iter())
            .filter(|(after, before)| after != before)
            .count();
        assert_eq!(copied.written, changed_cells);
    }

    #[test]
    fn same_color_repaint_records_a_step_unlike_flood_fill() {
        // Documented contract: `paint` and shape stamps always record a step
        // when they write a cell, even if the cell already holds that bead.
        // The bulk fillers and the transplant tools only record a step when
        // something actually changes.
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let blank = canvas.codes().to_vec();
        canvas
            .paint(&[stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        canvas
            .paint(&[stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        canvas
            .paint_line(1, 1, 1, 1, "正红", BrushSize::One)
            .unwrap();
        canvas
            .paint_rect(1, 1, 1, 1, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 4);
        assert_eq!(cell(&canvas, 1, 1), Some("F2"));

        let undo = canvas.undo_len();
        assert_eq!(canvas.flood_fill(1, 1, "正红").unwrap(), 0);
        assert_eq!(canvas.undo_len(), undo);

        let mut uniform = Canvas::new(4, 4, palette::mard_221()).unwrap();
        assert_eq!(
            uniform
                .replace_color(Some("H2"), Some("雪白"), None, None, None, None, None)
                .unwrap()
                .written,
            0
        );
        assert_eq!(uniform.undo_len(), 0);

        canvas.undo(4).unwrap();
        assert_eq!(canvas.codes(), blank.as_slice());
        assert_eq!(canvas.undo_len(), 0);
    }

    #[test]
    fn curve_paints_through_control_points() {
        let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
        let written = canvas
            .paint_curve(&[(0, 8), (4, 0), (8, 8), (12, 0)], "纯黑", BrushSize::One)
            .unwrap();
        assert!(written > 10);
        // Cubic Bezier: start P0 (0,8), end P1 (12,0).
        assert_eq!(canvas.codes()[8 * 16], Some("H7"));
        assert_eq!(canvas.codes()[12], Some("H7"));
        assert!(canvas.undo_len() == 1);

        let err = canvas
            .paint_curve(&[(0, 0)], "纯黑", BrushSize::One)
            .unwrap_err();
        assert!(matches!(err, CanvasError::InvalidOp { .. }));
        // A path point past the right edge but inside the coordinate range
        // clips to the visible row instead of failing.
        let mut clipped = Canvas::new(16, 16, palette::mard_221()).unwrap();
        let written = clipped
            .paint_curve(&[(0, 0), (99, 0)], "纯黑", BrushSize::One)
            .unwrap();
        assert_eq!(written, 16);
        assert_eq!(
            cells_with(&clipped, black()),
            (0..16u32).map(|x| (x, 0)).collect()
        );
    }

    /// #67 (T4): a closed curve fill needs at least 3 path points — one or two
    /// points reject the call, name the closed-fill minimum and write nothing —
    /// while three points stamp the hand-derived petal `#####` / `.###.` (the
    /// same literal art the rasterizer tests lock) in one undo step.
    #[test]
    fn paint_curve_fill_rejects_under_three_path_points() {
        let mut canvas = Canvas::new(5, 2, palette::mard_221()).unwrap();
        for points in [&[(0, 0)][..], &[(0, 0), (4, 0)][..]] {
            let err = canvas
                .paint_curve_fill(points, "纯黑", BrushSize::One)
                .unwrap_err();
            assert!(matches!(&err, CanvasError::InvalidOp { .. }));
            let text = err.to_string();
            assert!(text.contains("闭合填充"), "{text}");
            assert!(text.contains("3 个路径点"), "{text}");
        }
        assert_eq!(canvas.undo_len(), 0);
        assert!(canvas.codes().iter().all(|code| *code == Some("H2")));

        let written = canvas
            .paint_curve_fill(&[(0, 0), (2, 2), (4, 0)], "纯黑", BrushSize::One)
            .unwrap();
        assert_eq!(written, 8);
        assert_eq!(canvas.undo_len(), 1);
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
            ]
        );
    }

    /// #67 (T4): `color: "-"` clears the filled cells to 空格 (never an H2
    /// bead) and the fill ignores `brush` like every filled shape — brush 8
    /// stamps exactly the same eight petal cells as brush 1. Each fill is one
    /// undo step like every stamp.
    #[test]
    fn paint_curve_fill_dash_clears_to_empty_and_ignores_the_brush() {
        let petal = [(0, 0), (2, 2), (4, 0)];
        let filled = [
            Some("H7"),
            Some("H7"),
            Some("H7"),
            Some("H7"),
            Some("H7"),
            Some("H2"),
            Some("H7"),
            Some("H7"),
            Some("H7"),
            Some("H2"),
        ];

        let mut thick = Canvas::new(5, 2, palette::mard_221()).unwrap();
        assert_eq!(
            thick
                .paint_curve_fill(&petal, "纯黑", BrushSize::Eight)
                .unwrap(),
            8
        );
        assert_eq!(thick.codes(), filled);
        assert_eq!(thick.undo_len(), 1);

        let mut cleared = Canvas::new(5, 2, palette::mard_221()).unwrap();
        cleared
            .paint_rect(0, 0, 4, 1, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(
            cleared
                .paint_curve_fill(&petal, "-", BrushSize::Eight)
                .unwrap(),
            8
        );
        assert_eq!(
            cleared.codes(),
            [
                None,
                None,
                None,
                None,
                None,
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
            ]
        );
        assert_eq!(cleared.undo_len(), 2);
    }

    #[test]
    fn brush_parse_only_allows_1_2_4_8() {
        assert_eq!(BrushSize::parse(None).unwrap(), BrushSize::One);
        assert_eq!(BrushSize::parse(Some(1)).unwrap(), BrushSize::One);
        assert_eq!(BrushSize::parse(Some(2)).unwrap(), BrushSize::Two);
        assert_eq!(BrushSize::parse(Some(4)).unwrap(), BrushSize::Four);
        assert_eq!(BrushSize::parse(Some(8)).unwrap(), BrushSize::Eight);
        assert!(matches!(
            BrushSize::parse(Some(3)),
            Err(CanvasError::InvalidBrush { size: 3 })
        ));
        assert!(matches!(
            BrushSize::parse(Some(0)),
            Err(CanvasError::InvalidBrush { size: 0 })
        ));
    }

    #[test]
    fn brush_two_fills_aligned_block() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let written = canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::Two)
            .unwrap();
        assert_eq!(written, 4);
        let red = [0xFC, 0x3D, 0x46];
        let white = palette::mard_221().white_rgb();
        assert_eq!(rgbs(&canvas)[0], red);
        assert_eq!(rgbs(&canvas)[1], red);
        assert_eq!(rgbs(&canvas)[8], red);
        assert_eq!(rgbs(&canvas)[9], red);
        assert_eq!(rgbs(&canvas)[2], white);
        assert_eq!(rgbs(&canvas)[16], white);
    }

    #[test]
    fn shape_stroke_uses_brush_thickness_without_alignment() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let written = canvas
            .paint_line(1, 1, 5, 1, "纯黑", BrushSize::Two)
            .unwrap();
        // Horizontal centerline y=1, brush 2 → rows 1..=2 (top-left of each stamp).
        assert!(written >= 10);
        let black = [0, 0, 0];
        let white = palette::mard_221().white_rgb();
        assert_eq!(rgbs(&canvas)[9], black); // (1,1)
        assert_eq!(rgbs(&canvas)[10], black); // (2,1)
        assert_eq!(rgbs(&canvas)[8 + 2], black); // (2,2) below centerline
        assert_eq!(rgbs(&canvas)[1], white); // (1,0) not covered
    }

    #[test]
    fn brush_footprint_matches_between_pixels_and_stroke() {
        let mut via_pixels = Canvas::new(8, 8, palette::mard_221()).unwrap();
        via_pixels
            .paint(&[stamp(2, 2, "纯黑")], BrushSize::Two)
            .unwrap();
        let mut via_stroke = Canvas::new(8, 8, palette::mard_221()).unwrap();
        via_stroke
            .paint_line(2, 2, 2, 2, "纯黑", BrushSize::Two)
            .unwrap();
        assert_eq!(rgbs(&via_pixels), rgbs(&via_stroke));
        assert_eq!(via_pixels.codes(), via_stroke.codes());

        let mut via_pixels4 = Canvas::new(8, 8, palette::mard_221()).unwrap();
        via_pixels4
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::Four)
            .unwrap();
        let mut via_stroke4 = Canvas::new(8, 8, palette::mard_221()).unwrap();
        via_stroke4
            .paint_line(0, 0, 0, 0, "纯黑", BrushSize::Four)
            .unwrap();
        assert_eq!(rgbs(&via_pixels4), rgbs(&via_stroke4));

        // #60 (T5): unaligned and edge-hugging landing points keep the same
        // 同坐标同 brush 覆盖相同格子 rule — `pixels` and a stroke stamp agree
        // cell for cell.
        for (x, y, brush) in [
            (1, 3, BrushSize::Two),
            (6, 6, BrushSize::Four),
            (7, 7, BrushSize::Eight),
        ] {
            let mut via_pixels = Canvas::new(8, 8, palette::mard_221()).unwrap();
            via_pixels.paint(&[stamp(x, y, "纯黑")], brush).unwrap();
            let mut via_stroke = Canvas::new(8, 8, palette::mard_221()).unwrap();
            via_stroke.paint_line(x, y, x, y, "纯黑", brush).unwrap();
            assert_eq!(via_pixels.codes(), via_stroke.codes(), "{x},{y},{brush:?}");
        }
    }

    /// #60 (T5): a thick `pixels` brush needs no grid alignment and never
    /// refuses a landing point whose `N×N` footprint hangs past the right or
    /// bottom edge — the square extends down-right from the landing point and
    /// clips at the canvas. Expected squares are hand-counted from the ticket
    /// rule 「一律从落点向右下铺 N×N 并裁剪到画布」.
    #[test]
    fn pixels_brush_footprints_clip_down_right_without_grid_alignment() {
        // Unaligned landing (1, 3) with brush 2 paints exactly the 2×2 square.
        let mut unaligned = Canvas::new(6, 6, palette::mard_221()).unwrap();
        assert_eq!(
            unaligned
                .paint(&[stamp(1, 3, "纯黑")], BrushSize::Two)
                .unwrap(),
            4
        );
        assert_eq!(
            cells_with(&unaligned, [0, 0, 0]),
            HashSet::from([(1, 3), (2, 3), (1, 4), (2, 4)])
        );

        // Brush 4 landing at (6, 6) of an 8×8 canvas keeps only the overlapping
        // corner of its 4×4 square: columns 6..=7 and rows 6..=7.
        let mut corner = Canvas::new(8, 8, palette::mard_221()).unwrap();
        assert_eq!(
            corner
                .paint(&[stamp(6, 6, "纯黑")], BrushSize::Four)
                .unwrap(),
            4
        );
        assert_eq!(
            cells_with(&corner, [0, 0, 0]),
            HashSet::from([(6, 6), (7, 6), (6, 7), (7, 7)])
        );

        // Brush 8 landing at (7, 7) keeps a single cell of its 8×8 square.
        let mut tiny = Canvas::new(8, 8, palette::mard_221()).unwrap();
        assert_eq!(
            tiny.paint(&[stamp(7, 7, "纯黑")], BrushSize::Eight)
                .unwrap(),
            1
        );
        assert_eq!(cells_with(&tiny, [0, 0, 0]), HashSet::from([(7, 7)]));
    }

    /// #60 (T5): a landing point whose whole `N×N` footprint misses the canvas
    /// writes nothing and records no undo step — the clipping rule taken to its
    /// zero-cell end. A full history keeps its oldest step through such calls
    /// (行为保持：快照先取后提交), so a fully clipped stamp can never evict one.
    #[test]
    fn pixels_clip_fully_clipped_landings_without_recording_undo() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        // (8, 0) brush 1 lands one cell past the right edge …
        assert_eq!(
            canvas
                .paint(&[stamp(8, 0, "纯黑")], BrushSize::One)
                .unwrap(),
            0
        );
        // … (-2, 0) brush 2 keeps nothing of its (−2..0)×(0..2) square …
        assert_eq!(
            canvas
                .paint(&[stamp(-2, 0, "纯黑")], BrushSize::Two)
                .unwrap(),
            0
        );
        // … and a mixed call still paints only the overlapping stamp. The
        // fully clipped one adds neither cells nor a step.
        assert_eq!(
            canvas
                .paint(&[stamp(-2, 0, "纯黑"), stamp(0, 0, "纯黑")], BrushSize::One)
                .unwrap(),
            1
        );
        assert_eq!(canvas.undo_len(), 1);
        canvas.undo(1).unwrap();
        assert_eq!(canvas.undo_len(), 0);
        assert!(canvas.codes().iter().all(|code| *code == Some("H2")));

        // A full history is untouched by fully clipped stamps.
        paint_full_undo_history(&mut canvas);
        assert_eq!(canvas.undo_len(), MAX_UNDO);
        assert_eq!(
            canvas
                .paint(&[stamp(-128, 7, "纯黑")], BrushSize::Eight)
                .unwrap(),
            0
        );
        assert_eq!(canvas.undo_len(), MAX_UNDO);
    }

    /// #60 (T5): `pixels` landing points share the bounded signed coordinate
    /// range with the geometry primitives — `-128..=256` — and one coordinate
    /// outside it rejects the whole call before a single cell is written.
    #[test]
    fn pixels_reject_coordinates_out_of_the_signed_range() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        for bad in [
            stamp(-129, 0, "纯黑"),
            stamp(0, -129, "纯黑"),
            stamp(257, 0, "纯黑"),
            stamp(0, 257, "纯黑"),
        ] {
            let err = canvas
                .paint(&[stamp(0, 0, "纯黑"), bad.clone()], BrushSize::One)
                .unwrap_err();
            assert!(
                matches!(err, CanvasError::CoordinateOutOfRange { .. }),
                "{bad:?}: {err}"
            );
            assert_eq!(canvas.undo_len(), 0);
            assert!(canvas.codes().iter().all(|code| *code == Some("H2")));
        }
        // The range endpoints themselves are legal and clip to zero cells.
        assert_eq!(
            canvas
                .paint(
                    &[stamp(-128, -128, "纯黑"), stamp(256, 256, "纯黑")],
                    BrushSize::One
                )
                .unwrap(),
            0
        );
        assert_eq!(canvas.undo_len(), 0);
    }

    /// #60 (T5): `skip_empty` decides what the source's 空格 cells do at the
    /// destination — `false` covers the destination block cell for cell
    /// (empty cells included), `true` overlays only the source's beads and
    /// leaves each destination cell under a source 空格 untouched. Expected
    /// rows come from the ticket: 「false 目标整块覆盖（空格也覆盖）；
    /// true 时源区域空格不覆盖目标格子」.
    #[test]
    fn copy_region_skip_empty_false_covers_empty_cells_and_true_keeps_them() {
        // Source row [正红, 空格] onto destination beads [纯黑, 纯黑].
        let mut covered = Canvas::new_empty(4, 1, palette::mard_221()).unwrap();
        covered
            .paint(
                &[
                    stamp(0, 0, "正红"),
                    stamp(2, 0, "纯黑"),
                    stamp(3, 0, "纯黑"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let outcome = covered
            .copy_region(0, 0, 1, 0, None, None, Some(2), Some(0), false)
            .unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.written, 2);
        assert_eq!(covered.codes(), &[Some("F2"), None, Some("F2"), None][..]);

        // The same copy with skip_empty keeps the destination bead under the
        // source's empty cell: only one cell changes.
        let mut overlay = Canvas::new_empty(4, 1, palette::mard_221()).unwrap();
        overlay
            .paint(
                &[
                    stamp(0, 0, "正红"),
                    stamp(2, 0, "纯黑"),
                    stamp(3, 0, "纯黑"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let outcome = overlay
            .copy_region(0, 0, 1, 0, None, None, Some(2), Some(0), true)
            .unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.written, 1);
        assert_eq!(
            overlay.codes(),
            &[Some("F2"), None, Some("F2"), Some("H7")][..]
        );
    }

    /// #60 (T5): the destination rectangle may overhang the canvas and clips
    /// to it — the overlapping cells are written, fed from the source cells
    /// that map onto them. A destination that clips down to zero cells changes
    /// nothing and reports `dest_clipped_empty` (for the batch warning). The
    /// reported destination bounds are the clipped, actually written ones.
    #[test]
    fn copy_region_clips_the_destination_and_flags_a_fully_clipped_one() {
        // 4x2 canvas with beads [正红, 纯黑] in row 0.
        let mut canvas = Canvas::new(4, 2, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let undo = canvas.undo_len();

        // dx=3 puts the 2-cell source at (3..5, 0): only (3, 0) survives the
        // right edge, fed from source (0, 0) — 正红.
        let outcome = canvas
            .copy_region(0, 0, 1, 0, Some(3), Some(0), None, None, false)
            .unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.written, 1);
        assert!(!outcome.dest_clipped_empty);
        assert_eq!(
            (outcome.nx0, outcome.ny0, outcome.nx1, outcome.ny1),
            (3, 0, 3, 0)
        );
        assert_eq!(cell(&canvas, 3, 0), Some("F2"));
        assert_eq!(canvas.undo_len(), undo + 1);

        // tx=-1 shifts the source one cell left of the origin: only column 0
        // lands, fed from source column 1 — 纯黑.
        let outcome = canvas
            .copy_region(0, 0, 1, 0, None, None, Some(-1), Some(0), false)
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert!(!outcome.dest_clipped_empty);
        assert_eq!(
            (outcome.nx0, outcome.ny0, outcome.nx1, outcome.ny1),
            (0, 0, 0, 0)
        );
        assert_eq!(cell(&canvas, 0, 0), Some("H7"));

        // A destination entirely past the right edge clips to nothing: no
        // change, no undo step, and the flag names the empty clip.
        let before = canvas.codes().to_vec();
        let undo = canvas.undo_len();
        for (dx, dy, tx, ty) in [
            (Some(9), Some(0), None, None),
            (None, None, Some(9), Some(0)),
            (None, None, Some(0), Some(-5)),
            (Some(i32::MIN), Some(i32::MAX), None, None),
        ] {
            let outcome = canvas
                .copy_region(0, 0, 0, 0, dx, dy, tx, ty, false)
                .unwrap();
            assert!(!outcome.changed, "{dx:?},{dy:?},{tx:?},{ty:?}");
            assert_eq!(outcome.written, 0);
            assert!(outcome.dest_clipped_empty, "{dx:?},{dy:?},{tx:?},{ty:?}");
        }
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo);
    }

    /// #60 (T5): the `map` form replaces in ONE pass — every cell is looked up
    /// exactly once against the original grid, so `A→B, B→C` never chains: an
    /// A cell ends at B while a B cell ends at C. Identity entries rewrite
    /// nothing, and an all-identity or zero-match map is a zero-change call
    /// that records no undo step. Expected rows follow the spec example
    /// 「{"A": "B", "B": "C"} 不得链式串色」.
    #[test]
    fn replace_color_map_replaces_in_one_pass_without_chaining() {
        // [正红, 纯黑] with 正红→纯黑 and 纯黑→明黄: (0, 0) must end at 纯黑,
        // not chain on to 明黄.
        let mut canvas = Canvas::new(2, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let undo = canvas.undo_len();
        let map = BTreeMap::from([
            ("正红".to_string(), "纯黑".to_string()),
            ("纯黑".to_string(), "明黄".to_string()),
        ]);
        let outcome = canvas
            .replace_color(None, None, Some(&map), None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 2);
        assert_eq!(canvas.codes(), &[Some("H7"), Some("A4")][..]);
        assert_eq!(canvas.undo_len(), undo + 1);

        // A mixed identity entry rewrites nothing on its own side.
        canvas.undo(1).unwrap();
        let map = BTreeMap::from([
            ("正红".to_string(), "F2".to_string()),
            ("纯黑".to_string(), "明黄".to_string()),
        ]);
        let outcome = canvas
            .replace_color(None, None, Some(&map), None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(canvas.codes(), &[Some("F2"), Some("A4")][..]);
        assert_eq!(canvas.undo_len(), undo + 1);

        // All-identity and zero-match maps are zero-change: no undo step.
        let undo = canvas.undo_len();
        for map in [
            BTreeMap::from([("正红".to_string(), "F2".to_string())]),
            BTreeMap::from([("纯黑".to_string(), "明黄".to_string())]),
        ] {
            let outcome = canvas
                .replace_color(None, None, Some(&map), None, None, None, None)
                .unwrap();
            assert_eq!(outcome.written, 0, "{map:?}");
        }
        assert_eq!(canvas.undo_len(), undo);
    }

    /// #60 (T5): two map keys that resolve to one canonical source but map to
    /// different new values are a conflict and reject the whole call (spec:
    /// 「多个键解析为同一个规范化目标但映射到不同新值，视为冲突并报错拒绝」) —
    /// while duplicate keys with one shared target collapse to a single
    /// mapping.
    #[test]
    fn replace_color_map_rejects_conflicting_sources_and_keeps_the_canvas() {
        let mut canvas = Canvas::new(2, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        let undo = canvas.undo_len();

        // 正红 and F2 are one bead (different spellings); 纯黑 and H7 too.
        for map in [
            BTreeMap::from([
                ("正红".to_string(), "纯黑".to_string()),
                ("F2".to_string(), "明黄".to_string()),
            ]),
            BTreeMap::from([
                ("F2".to_string(), "明黄".to_string()),
                ("正红".to_string(), "纯黑".to_string()),
            ]),
            BTreeMap::from([
                ("纯黑".to_string(), "-".to_string()),
                ("H7".to_string(), "明黄".to_string()),
            ]),
        ] {
            let err = canvas
                .replace_color(None, None, Some(&map), None, None, None, None)
                .unwrap_err();
            assert!(
                matches!(err, CanvasError::InvalidOp { .. }),
                "{map:?}: {err}"
            );
            assert!(err.to_string().contains("冲突"), "{map:?}: {err}");
        }
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo);

        // Two spellings of one source with one shared target are not a
        // conflict: a single 正红 → 纯黑 rewrite happens.
        let map = BTreeMap::from([
            ("正红".to_string(), "纯黑".to_string()),
            ("F2".to_string(), "H7".to_string()),
        ]);
        let outcome = canvas
            .replace_color(None, None, Some(&map), None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(canvas.codes(), &[Some("H7"), Some("H7")][..]);
        assert_eq!(canvas.undo_len(), undo + 1);
    }

    /// #60 (T5): `replace_color` accepts exactly two parameter forms: `from`
    /// and `to` together, or a non-empty `map` alone (ticket: 合法组合仅两种).
    /// Both forms at once, half a pair, an empty map and no parameters at all
    /// are all rejected whole, leaving cells and undo untouched.
    #[test]
    fn replace_color_rejects_every_ambiguous_parameter_combination() {
        type Combo<'a> = (
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a BTreeMap<String, String>>,
        );
        let mut canvas = Canvas::new(3, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        let undo = canvas.undo_len();

        let map = BTreeMap::from([("正红".to_string(), "纯黑".to_string())]);
        let empty: BTreeMap<String, String> = BTreeMap::new();
        let cases: [Combo<'_>; 7] = [
            (Some("正红"), Some("纯黑"), Some(&map)),
            (Some("正红"), None, Some(&map)),
            (None, Some("纯黑"), Some(&map)),
            (Some("正红"), None, None),
            (None, Some("纯黑"), None),
            (None, None, Some(&empty)),
            (None, None, None),
        ];
        for (from, to, map) in cases {
            let err = canvas
                .replace_color(from, to, map, None, None, None, None)
                .unwrap_err();
            assert!(
                matches!(err, CanvasError::InvalidOp { .. }),
                "{from:?},{to:?},{map:?}: {err}"
            );
        }
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo);

        // The two legal forms still work.
        assert_eq!(
            canvas
                .replace_color(Some("正红"), Some("纯黑"), None, None, None, None, None)
                .unwrap()
                .written,
            1
        );
        assert_eq!(
            canvas
                .replace_color(None, None, Some(&map), None, None, None, None)
                .unwrap()
                .written,
            0
        );
        assert_eq!(canvas.undo_len(), undo + 1);
    }

    #[test]
    fn huge_diameter_is_capped_without_hanging() {
        let mut canvas = Canvas::new(128, 128, palette::mard_221()).unwrap();
        let before = canvas.undo_len();
        let written = canvas
            .paint_circle(0, 0, u32::MAX, "纯黑", true, BrushSize::One)
            .unwrap();
        assert!(written > 0);
        assert_eq!(canvas.undo_len(), before + 1);
        let mut capped = Canvas::new(128, 128, palette::mard_221()).unwrap();
        capped
            .paint_circle(0, 0, MAX_AXIS, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&canvas), rgbs(&capped));
        let mut also = Canvas::new(128, 128, palette::mard_221()).unwrap();
        also.paint_circle(0, 0, MAX_AXIS + 1, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&canvas), rgbs(&also));
        let mut smaller = Canvas::new(128, 128, palette::mard_221()).unwrap();
        smaller
            .paint_circle(0, 0, MAX_AXIS - 1, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_ne!(rgbs(&canvas), rgbs(&smaller));

        let mut ellipse = Canvas::new(128, 128, palette::mard_221()).unwrap();
        ellipse
            .paint_ellipse(0, 0, 3_000_000_000, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        let mut ellipse_cap = Canvas::new(128, 128, palette::mard_221()).unwrap();
        ellipse_cap
            .paint_ellipse(0, 0, MAX_AXIS, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&ellipse), rgbs(&ellipse_cap));
        assert!(rgbs(&ellipse).contains(&[0, 0, 0]));
    }

    #[test]
    fn fully_clipped_circle_records_no_undo() {
        // A diameter-512 disk anchored at the origin does not reach an 8×8 corner.
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let before = canvas.undo_len();
        let written = canvas
            .paint_circle(0, 0, 512, "纯黑", false, BrushSize::One)
            .unwrap();
        assert_eq!(written, 0);
        assert_eq!(canvas.undo_len(), before);
        assert!(
            rgbs(&canvas)
                .iter()
                .all(|pixel| *pixel == palette::mard_221().white_rgb())
        );
        let filled = canvas
            .paint_circle(0, 0, MAX_AXIS, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(filled, 0);
        assert_eq!(canvas.undo_len(), before);
    }

    /// #66 (T3): `paint_polygon` stamps the even-odd cell-center fill and the
    /// closed vertex stroke of `shapes::polygon_*` onto the canvas, one call is
    /// one undo step, and the cells read back as the same literal art the
    /// rasterizer tests lock.
    #[test]
    fn paint_polygon_fills_and_strokes_the_locked_shapes() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let written = canvas
            .paint_polygon(&[(0, 0), (4, 0), (0, 4)], "纯黑", true, BrushSize::Two)
            .unwrap();
        assert_eq!(written, 10);
        assert_eq!(canvas.undo_len(), 1);
        // The fill ignores `brush`: exactly the ten triangle cells, everything
        // else keeps its H2 background bead.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H2"),
                Some("H7"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
            ]
        );

        let mut ring = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let stroked = ring
            .paint_polygon(
                &[(0, 0), (2, 0), (2, 2), (0, 2)],
                "纯黑",
                false,
                BrushSize::One,
            )
            .unwrap();
        assert_eq!(stroked, 8);
        assert_eq!(
            ring.codes(),
            [
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
            ]
        );
    }

    /// #66 (T3): `color: "-"` clears the covered cells to 空格 in both modes
    /// (never an H2 bead), and a thick stroke brush stamps the same down-right
    /// `N×N` footprint every other stroke uses.
    #[test]
    fn paint_polygon_dash_clears_to_empty_and_brush_strokes_down_right() {
        let mut cleared = Canvas::new(4, 4, palette::mard_221()).unwrap();
        cleared
            .paint_rect(0, 0, 3, 3, "纯黑", true, BrushSize::One)
            .unwrap();
        let written = cleared
            .paint_polygon(&[(0, 0), (4, 0), (0, 4)], "-", true, BrushSize::One)
            .unwrap();
        assert_eq!(written, 10);
        assert_eq!(
            cleared.codes(),
            [
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("H7"),
                None,
                None,
                Some("H7"),
                Some("H7"),
                None,
                Some("H7"),
                Some("H7"),
                Some("H7"),
            ]
        );

        let mut thick = Canvas::new(4, 4, palette::mard_221()).unwrap();
        thick
            .paint_polygon(&[(0, 0), (1, 1), (0, 2)], "纯黑", false, BrushSize::Two)
            .unwrap();
        // Stroke cells (0,0), (0,1), (1,1), (0,2) each stamp 2×2 down-right.
        assert_eq!(
            thick.codes(),
            [
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H2"),
            ]
        );
    }

    /// #68 (T5): `paint_rounded_rect` stamps the rounded-rectangle fill and
    /// its one-cell outline; `color: "-"` clears to 空格 in both modes (never
    /// an H2 bead), fills ignore `brush`, and a thick stroke stamps the same
    /// down-right `N×N` footprint every other stroke uses.
    #[test]
    fn paint_rounded_rect_rounds_corners_and_hollows_with_dash() {
        let mut canvas = Canvas::new(10, 10, palette::mard_221()).unwrap();
        // The 10×10 fill with `radius` 4 covers 88 cells and leaves the four
        // corner notches empty; the fill ignores `brush`.
        let written = canvas
            .paint_rounded_rect(0, 0, 9, 9, 4, "纯黑", true, BrushSize::Two)
            .unwrap();
        assert_eq!(written, 88);
        assert_eq!(canvas.undo_len(), 1);
        for &(x, y) in &[
            (0, 0),
            (1, 0),
            (8, 0),
            (9, 0),
            (0, 9),
            (1, 9),
            (8, 9),
            (9, 9),
            (0, 1),
            (9, 1),
            (0, 8),
            (9, 8),
        ] {
            assert_eq!(
                canvas.code_at((y * 10 + x) as usize),
                Some("H2"),
                "notch ({x},{y}) kept its bead"
            );
        }
        for &(x, y) in &[(2, 0), (1, 1), (0, 2), (5, 5), (7, 9)] {
            assert_eq!(
                canvas.code_at((y * 10 + x) as usize),
                Some("H7"),
                "fill ({x},{y})"
            );
        }

        // `-` hollows the 2×2 box to 空格, not back to H2.
        let written = canvas
            .paint_rounded_rect(4, 4, 5, 5, 1, "-", true, BrushSize::One)
            .unwrap();
        assert_eq!(written, 4);
        for &(x, y) in &[(4, 4), (5, 4), (4, 5), (5, 5)] {
            assert_eq!(
                canvas.code_at((y * 10 + x) as usize),
                None,
                "hollow ({x},{y})"
            );
        }

        // A thick stroke stamps the down-right footprint: the 2×2 outline
        // points cover the 3×3 block at the top-left and clip at the edges.
        let mut thick = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let written = thick
            .paint_rounded_rect(0, 0, 1, 1, 0, "纯黑", false, BrushSize::Two)
            .unwrap();
        assert_eq!(written, 9);
        assert_eq!(
            thick.codes(),
            [
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
            ]
        );
    }

    /// #68 (T5): `radius` 0 paints the plain `rect`, cell for cell, in both
    /// modes and with any brush (reversed corners normalize the same way), and
    /// the stamp semantics match the other shapes: one call that stamps at
    /// least one cell records one undo step even when the picture does not
    /// change, a fully clipped footprint records none, and out-of-range
    /// coordinates / unknown colors reject before anything is written.
    #[test]
    fn paint_rounded_rect_radius_zero_matches_paint_rect_and_keeps_stamp_undo_rules() {
        for fill in [true, false] {
            for brush in [BrushSize::One, BrushSize::Four] {
                let mut rect = Canvas::new(6, 5, palette::mard_221()).unwrap();
                rect.paint_rect(1, 0, 4, 3, "正红", fill, brush).unwrap();
                let mut rounded = Canvas::new(6, 5, palette::mard_221()).unwrap();
                rounded
                    .paint_rounded_rect(4, 3, 1, 0, 0, "正红", fill, brush)
                    .unwrap();
                assert_eq!(
                    rounded.codes(),
                    rect.codes(),
                    "radius 0 must match rect (fill={fill})"
                );
                assert_eq!(rounded.undo_len(), rect.undo_len());
            }
        }

        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        assert_eq!(
            canvas
                .paint_rounded_rect(200, 200, 210, 210, 2, "纯黑", true, BrushSize::One)
                .unwrap(),
            0
        );
        assert_eq!(canvas.undo_len(), 0, "a fully clipped call records no step");
        // `radius` 1 keeps every cell of a 4×4 box: the smallest pixel circle
        // is a square, so its quadrants cut nothing.
        assert_eq!(
            canvas
                .paint_rounded_rect(0, 0, 3, 3, 1, "纯黑", true, BrushSize::One)
                .unwrap(),
            16
        );
        assert_eq!(canvas.undo_len(), 1);
        // Restamping the same beads still counts as one stamp step.
        canvas
            .paint_rounded_rect(0, 0, 3, 3, 1, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 2);

        let err = canvas
            .paint_rounded_rect(300, 0, 310, 10, 2, "纯黑", true, BrushSize::One)
            .unwrap_err()
            .to_string();
        assert!(err.contains("坐标超出允许范围"), "{err}");
        let err = canvas
            .paint_rounded_rect(0, 0, 3, 3, 1, "彩虹", true, BrushSize::One)
            .unwrap_err()
            .to_string();
        assert!(err.contains("最接近的候选"), "{err}");
        assert_eq!(canvas.undo_len(), 2, "the rejected calls recorded nothing");
    }

    /// #66 (T3): the vertex contract is enforced at the canvas seam — 3 and
    /// 1024 vertices draw, 2 and 1025 are rejected by name, a coordinate
    /// outside `-128..=256` and an unknown color reject the whole call before
    /// anything is written, and the duplicate-vertex spelling of the same
    /// square is accepted.
    #[test]
    fn paint_polygon_rejects_short_and_oversized_vertex_lists_and_bad_inputs() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let err = canvas
            .paint_polygon(&[(0, 0), (2, 0)], "纯黑", true, BrushSize::One)
            .unwrap_err()
            .to_string();
        assert!(err.contains("至少需要 3 个顶点"), "{err}");

        let mut oversized = vec![(0, 0), (2, 0), (2, 2)];
        oversized.extend(std::iter::repeat_n((0, 2), 1022));
        assert_eq!(oversized.len(), 1025);
        let err = canvas
            .paint_polygon(&oversized, "纯黑", true, BrushSize::One)
            .unwrap_err()
            .to_string();
        assert!(err.contains("最多允许"), "{err}");
        assert!(err.contains("1024"), "{err}");

        let mut maximal = vec![(0, 0), (2, 0), (2, 2)];
        maximal.extend(std::iter::repeat_n((0, 2), 1021));
        assert_eq!(maximal.len(), MAX_POLYGON_POINTS);
        assert_eq!(
            canvas
                .paint_polygon(&maximal, "纯黑", true, BrushSize::One)
                .unwrap(),
            4
        );
        assert!(
            canvas
                .paint_polygon(&[(0, 0), (2, 0)], "纯黑", true, BrushSize::One)
                .is_err()
        );

        for bad in [[(300, 0), (310, 0), (300, 10)], [(-129, 0), (0, 0), (0, 1)]] {
            let err = canvas
                .paint_polygon(&bad, "纯黑", true, BrushSize::One)
                .unwrap_err()
                .to_string();
            assert!(err.contains("坐标超出允许范围"), "{err}");
        }
        let err = canvas
            .paint_polygon(&[(0, 0), (2, 0), (0, 2)], "彩虹", true, BrushSize::One)
            .unwrap_err()
            .to_string();
        assert!(err.contains("未知颜色"), "{err}");
        // Every rejection happened before a single bead moved: the canvas is
        // still the maximal square and history is untouched.
        assert_eq!(
            canvas
                .codes()
                .iter()
                .filter(|cell| **cell == Some("H7"))
                .count(),
            4
        );
        assert_eq!(canvas.undo_len(), 1);
    }

    /// #66 (T3): a polygon whose footprint clips down to zero canvas cells
    /// records no undo step — legal coordinates, nothing to stamp.
    #[test]
    fn fully_clipped_polygon_records_no_undo() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let before = canvas.undo_len();
        for fill in [true, false] {
            let written = canvas
                .paint_polygon(
                    &[(200, 200), (210, 200), (200, 210)],
                    "纯黑",
                    fill,
                    BrushSize::Eight,
                )
                .unwrap();
            assert_eq!(written, 0, "fill={fill}");
        }
        assert_eq!(canvas.undo_len(), before);
    }

    #[test]
    fn flood_fill_dash_clears_to_empty() {
        let mut canvas = Canvas::new(6, 6, palette::mard_221()).unwrap();
        canvas
            .paint_rect(1, 1, 4, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(canvas.codes()[2 * 6 + 2], Some("H7"));
        let cleared = canvas.flood_fill(2, 2, "-").unwrap();
        assert_eq!(cleared, 16);
        assert_eq!(canvas.codes()[2 * 6 + 2], None);
        assert_eq!(canvas.codes()[0], Some("H2"));
        // White beads are a distinct region: clearing them empties that region.
        assert_eq!(canvas.flood_fill(0, 0, "-").unwrap(), 20);
        assert_eq!(canvas.codes()[0], None);
        // Clearing already-empty is a no-op and records no undo.
        let undo_before = canvas.undo_len();
        assert_eq!(canvas.flood_fill(0, 0, "-").unwrap(), 0);
        assert_eq!(canvas.undo_len(), undo_before);
    }

    /// #48: `replace_color` over the whole canvas rewrites every cell holding
    /// the `from` bead code in one call — names, MARD codes and `-` all resolve
    /// — records exactly one undo step, and the undo restores the previous
    /// beads cell by cell.
    #[test]
    fn replace_color_rewrites_the_whole_canvas_and_undoes_once() {
        let mut canvas = Canvas::new(4, 2, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    stamp(0, 0, "正红"),
                    stamp(1, 0, "纯黑"),
                    stamp(2, 0, "F2"),
                    stamp(3, 1, "纯黑"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let undo_before = canvas.undo_len();

        let outcome = canvas
            .replace_color(Some("正红"), Some("明黄"), None, None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 2);
        assert_eq!(
            (outcome.x0, outcome.y0, outcome.x1, outcome.y1),
            (0, 0, 3, 1)
        );
        let codes = canvas.codes();
        assert_eq!(codes[0], Some("A4"));
        assert_eq!(codes[1], Some("H7"));
        assert_eq!(codes[2], Some("A4"));
        assert_eq!(codes[3], Some("H2"));
        assert_eq!(codes[7], Some("H7"));
        assert_eq!(canvas.undo_len(), undo_before + 1);

        // MARD codes work as `from` too, matching the same stored bead.
        let outcome = canvas
            .replace_color(Some("a4"), Some("纯黑"), None, None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 2);
        assert_eq!(canvas.codes()[0], Some("H7"));
        assert_eq!(canvas.codes()[2], Some("H7"));
        assert_eq!(canvas.undo_len(), undo_before + 2);

        canvas.undo(2).unwrap();
        let codes = canvas.codes();
        assert_eq!(codes[0], Some("F2"));
        assert_eq!(codes[1], Some("H7"));
        assert_eq!(codes[2], Some("F2"));
        assert_eq!(codes[3], Some("H2"));
        assert_eq!(codes[7], Some("H7"));
    }

    /// #48: the optional region limits the replacement to one inclusive
    /// rectangle; reversed endpoints are normalized exactly like the transplant
    /// tools, and cells outside the region keep their beads.
    #[test]
    fn replace_color_scans_only_the_normalized_region() {
        let mut canvas = Canvas::new(4, 3, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    stamp(0, 0, "正红"),
                    stamp(3, 0, "正红"),
                    stamp(0, 2, "正红"),
                    stamp(3, 2, "正红"),
                    stamp(1, 1, "正红"),
                ],
                BrushSize::One,
            )
            .unwrap();

        let outcome = canvas
            .replace_color(
                Some("F2"),
                Some("纯黑"),
                None,
                Some(3),
                Some(1),
                Some(0),
                Some(0),
            )
            .unwrap();
        assert_eq!(outcome.written, 3);
        assert_eq!(
            (outcome.x0, outcome.y0, outcome.x1, outcome.y1),
            (0, 0, 3, 1)
        );

        // A one-cell region touches only that cell; the other red bead at
        // (3,2) survives.
        let outcome = canvas
            .replace_color(
                Some("正红"),
                Some("明黄"),
                None,
                Some(0),
                Some(2),
                Some(1),
                Some(2),
            )
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(
            (outcome.x0, outcome.y0, outcome.x1, outcome.y1),
            (0, 2, 1, 2)
        );
        let codes = canvas.codes();
        assert_eq!(codes[0], Some("H7"));
        assert_eq!(codes[3], Some("H7"));
        assert_eq!(codes[5], Some("H7"));
        assert_eq!(codes[8], Some("A4"));
        assert_eq!(codes[11], Some("F2"));
    }

    /// #48: `-` is the empty cell on both sides — as `from` it matches only
    /// empty cells (never H2 white beads), as `to` it clears matches back to
    /// empty cells (never H2 white beads).
    #[test]
    fn replace_color_converts_between_beads_and_empty_cells() {
        let mut canvas = Canvas::new_empty(3, 1, palette::mard_221()).unwrap();
        canvas.paint(&[stamp(1, 0, "H2")], BrushSize::One).unwrap();

        // `-` matches the two empty cells only; the white bead is untouched.
        let outcome = canvas
            .replace_color(Some("-"), Some("纯黑"), None, None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 2);
        let codes = canvas.codes();
        assert_eq!(codes[0], Some("H7"));
        assert_eq!(codes[1], Some("H2"));
        assert_eq!(codes[2], Some("H7"));

        // Clearing with `-` empties cells instead of writing white beads.
        let outcome = canvas
            .replace_color(Some("H7"), Some(" - "), None, None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 2);
        let codes = canvas.codes();
        assert_eq!(codes[0], None);
        assert_eq!(codes[1], Some("H2"));
        assert_eq!(codes[2], None);
    }

    /// #48: `from` and `to` resolving to one target, or a scan area with zero
    /// matching cells, writes nothing: no undo step is recorded. An effective
    /// replace records one step through the shared commit entry.
    #[test]
    fn replace_color_zero_change_records_no_undo_step() {
        let mut canvas = Canvas::new(4, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        canvas
            .paint(&[stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        let undo_before = canvas.undo_len();

        // Same target through two spellings of one bead and `-` to `-` ...
        assert_eq!(
            canvas
                .replace_color(Some("正红"), Some("F2"), None, None, None, None, None)
                .unwrap()
                .written,
            0
        );
        assert_eq!(
            canvas
                .replace_color(Some("H2"), Some("雪白"), None, None, None, None, None)
                .unwrap()
                .written,
            0
        );
        assert_eq!(
            canvas
                .replace_color(Some("-"), Some("-"), None, None, None, None, None)
                .unwrap()
                .written,
            0
        );
        // ... and a target with zero matching cells in the scanned area.
        assert_eq!(
            canvas
                .replace_color(Some("明黄"), Some("纯黑"), None, None, None, None, None)
                .unwrap()
                .written,
            0
        );
        assert_eq!(
            canvas
                .replace_color(
                    Some("正红"),
                    Some("明黄"),
                    None,
                    Some(2),
                    Some(0),
                    Some(3),
                    Some(0)
                )
                .unwrap()
                .written,
            0
        );
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo_before);

        // An effective replace records exactly one step.
        assert_eq!(
            canvas
                .replace_color(Some("H2"), Some("纯黑"), None, None, None, None, None)
                .unwrap()
                .written,
            2
        );
        assert_eq!(
            canvas.codes(),
            &[Some("F2"), Some("H7"), Some("H7"), Some("H7")][..]
        );
        assert_eq!(canvas.undo_len(), undo_before + 1);
    }

    /// #48: `replace_color` joins `draw_batch`'s single undo step: replaces and
    /// other writes collapse into one step, a batch whose replace changes
    /// nothing commits no step, and an aborted batch rolls its replace back
    /// with everything else.
    #[test]
    fn replace_color_joins_the_batch_undo_step() {
        let mut canvas = Canvas::new(4, 2, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        let undo_before = canvas.undo_len();

        canvas.begin_batch();
        assert_eq!(
            canvas
                .replace_color(Some("正红"), Some("纯黑"), None, None, None, None, None)
                .unwrap()
                .written,
            1
        );
        canvas
            .paint(&[stamp(3, 1, "明黄")], BrushSize::One)
            .unwrap();
        assert_eq!(
            canvas
                .replace_color(Some("明黄"), Some("湖蓝"), None, None, None, None, None)
                .unwrap()
                .written,
            1
        );
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), undo_before + 1);
        let codes = canvas.codes();
        assert_eq!(codes[0], Some("H7"));
        assert_eq!(codes[7], Some("C4"));

        canvas.undo(1).unwrap();
        assert_eq!(canvas.codes(), &before[..]);

        // A batch whose replace changes nothing commits no step.
        canvas.begin_batch();
        assert_eq!(
            canvas
                .replace_color(Some("正红"), Some("F2"), None, None, None, None, None)
                .unwrap()
                .written,
            0
        );
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), undo_before);

        // An aborted batch rolls the replace back with everything else.
        canvas.begin_batch();
        assert_eq!(
            canvas
                .replace_color(Some("正红"), Some("纯黑"), None, None, None, None, None)
                .unwrap()
                .written,
            1
        );
        canvas.abort_batch();
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo_before);
    }

    /// #48: an unknown `from` or `to` rejects the whole call — even a pair of
    /// identical illegal strings, and even when nothing would match — as does a
    /// partial region or an out-of-canvas endpoint. None of them writes a cell
    /// or records an undo step, and inside a batch the failure rejects every
    /// write of the batch.
    #[test]
    fn replace_color_rejects_illegal_input_without_touching_the_canvas() {
        let mut canvas = Canvas::new(3, 2, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.codes().to_vec();
        let undo_before = canvas.undo_len();

        for (from, to) in [
            ("彩虹", "纯黑"),
            ("纯黑", "彩虹"),
            // Identical strings are still unknown colors, never a silent no-op.
            ("彩虹", "彩虹"),
            ("a99", "纯黑"),
            ("纯黑", "鹅黄色"),
            ("", "纯黑"),
            ("纯黑", "  "),
        ] {
            let err = canvas
                .replace_color(Some(from), Some(to), None, None, None, None, None)
                .unwrap_err();
            assert!(
                matches!(err, CanvasError::UnknownColor { .. }),
                "{from} -> {to}: {err}"
            );
        }
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo_before);

        // The four region coordinates are all-or-none.
        for region in [
            (Some(0), None, Some(1), None),
            (None, Some(0), None, Some(1)),
            (Some(0), Some(0), Some(1), None),
            (None, None, Some(1), Some(1)),
        ] {
            let err = canvas
                .replace_color(
                    Some("正红"),
                    Some("纯黑"),
                    None,
                    region.0,
                    region.1,
                    region.2,
                    region.3,
                )
                .unwrap_err();
            assert!(matches!(err, CanvasError::InvalidOp { .. }), "{err}");
        }
        // Every endpoint must lie on the canvas, reversed or not.
        for (x0, y0, x1, y1) in [(3, 0, 0, 0), (0, 2, 1, 1), (0, 0, 9, 9), (0, 0, 3, 1)] {
            let err = canvas
                .replace_color(
                    Some("正红"),
                    Some("纯黑"),
                    None,
                    Some(x0),
                    Some(y0),
                    Some(x1),
                    Some(y1),
                )
                .unwrap_err();
            assert!(matches!(err, CanvasError::OutOfBounds { .. }), "{err}");
        }
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo_before);

        // Inside a batch the failure rejects every write of the batch.
        canvas.begin_batch();
        canvas
            .paint(&[stamp(2, 1, "纯黑")], BrushSize::One)
            .unwrap();
        assert!(
            canvas
                .replace_color(Some("正红"), Some("彩虹"), None, None, None, None, None)
                .is_err()
        );
        canvas.abort_batch();
        assert_eq!(canvas.codes(), &before[..]);
        assert_eq!(canvas.undo_len(), undo_before);
    }

    #[test]
    fn rect_fill_and_stroke_differ() {
        let mut canvas = Canvas::new(6, 6, palette::mard_221()).unwrap();
        canvas
            .paint_rect(1, 1, 3, 3, "中国红", true, BrushSize::One)
            .unwrap();
        let red = [0xE7, 0x00, 0x2F];
        let white = palette::mard_221().white_rgb();
        assert_eq!(rgbs(&canvas)[7], red);
        assert_eq!(rgbs(&canvas)[2 * 6 + 2], red);
        assert_eq!(rgbs(&canvas)[0], white);

        let mut stroke = Canvas::new(6, 6, palette::mard_221()).unwrap();
        stroke
            .paint_rect(1, 1, 3, 3, "纯黑", false, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&stroke)[7], [0, 0, 0]);
        assert_eq!(rgbs(&stroke)[2 * 6 + 2], white);
        assert_eq!(rgbs(&stroke)[9], [0, 0, 0]);
    }

    #[test]
    fn triangle_fill_and_stroke_differ() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        canvas
            .paint_triangle(1, 1, 6, 1, 1, 6, "中国红", true, BrushSize::One)
            .unwrap();
        let red = [0xE7, 0x00, 0x2F];
        let white = palette::mard_221().white_rgb();
        assert_eq!(rgbs(&canvas)[9], red);
        assert_eq!(rgbs(&canvas)[2 * 8 + 2], red);
        assert_eq!(rgbs(&canvas)[7 * 8 + 7], white);

        let mut stroke = Canvas::new(8, 8, palette::mard_221()).unwrap();
        stroke
            .paint_triangle(1, 1, 6, 1, 1, 6, "纯黑", false, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&stroke)[9], [0, 0, 0]);
        assert_eq!(rgbs(&stroke)[14], [0, 0, 0]);
        assert_eq!(rgbs(&stroke)[6 * 8 + 1], [0, 0, 0]);
        assert_eq!(rgbs(&stroke)[3 * 8 + 3], white);
    }

    #[test]
    fn circle_and_ellipse_fill_and_flood() {
        let mut canvas = Canvas::new(9, 9, palette::mard_221()).unwrap();
        canvas
            .paint_circle(2, 2, 5, "深蓝", true, BrushSize::One)
            .unwrap();
        let blue = [0x0F, 0x54, 0xC0];
        let yellow = [0xFB, 0xED, 0x56];
        let white = palette::mard_221().white_rgb();
        // Center cell of the diameter-5 disk. The box corner is outside it.
        assert_eq!(rgbs(&canvas)[4 * 9 + 4], blue);
        assert_eq!(rgbs(&canvas)[2 * 9 + 2], white);
        canvas.flood_fill(0, 0, "明黄").unwrap();
        assert_eq!(rgbs(&canvas)[0], yellow);
        assert_eq!(rgbs(&canvas)[4 * 9 + 4], blue);

        let mut ellipse = Canvas::new(9, 9, palette::mard_221()).unwrap();
        ellipse
            .paint_ellipse(1, 3, 7, 3, "纯黑", true, BrushSize::One)
            .unwrap();
        // Equator of a 7×3 ellipse is the middle row and spans the full width.
        assert_eq!(rgbs(&ellipse)[4 * 9 + 1], [0, 0, 0]);
        assert_eq!(rgbs(&ellipse)[4 * 9 + 7], [0, 0, 0]);
        assert_eq!(rgbs(&ellipse)[4 * 9 + 4], [0, 0, 0]);
        assert_eq!(rgbs(&ellipse)[2 * 9 + 4], white);
    }

    #[test]
    fn shape_unknown_color_rejects_whole_op() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let err = canvas
            .paint_line(0, 0, 3, 3, "彩虹", BrushSize::One)
            .unwrap_err();
        assert!(matches!(err, CanvasError::UnknownColor { .. }));
        assert_eq!(rgbs(&canvas)[0], palette::mard_221().white_rgb());
    }

    #[test]
    fn shapes_resolve_color_before_rasterizing_huge_geometry() {
        // The color is resolved and rejected before any shape points are
        // generated, so a huge circle/ellipse/diamond (or any other primitive)
        // cannot allocate a large rasterization only to fail on the color.
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let before_codes = canvas.codes().to_vec();
        let before_undo = canvas.undo_len();
        let is_unknown_color = |err: CanvasError| matches!(err, CanvasError::UnknownColor { .. });

        assert!(is_unknown_color(
            canvas
                .paint_line(0, 0, 3, 3, "彩虹", BrushSize::One)
                .unwrap_err()
        ));
        assert!(is_unknown_color(
            canvas
                .paint_rect(0, 0, 3, 3, "彩虹", true, BrushSize::One)
                .unwrap_err()
        ));
        assert!(is_unknown_color(
            canvas
                .paint_triangle(0, 0, 3, 0, 0, 3, "彩虹", true, BrushSize::One)
                .unwrap_err()
        ));
        assert!(is_unknown_color(
            canvas
                .paint_circle(0, 0, MAX_AXIS, "彩虹", true, BrushSize::One)
                .unwrap_err()
        ));
        assert!(is_unknown_color(
            canvas
                .paint_ellipse(0, 0, MAX_AXIS, MAX_AXIS, "彩虹", false, BrushSize::One)
                .unwrap_err()
        ));
        assert!(is_unknown_color(
            canvas
                .paint_diamond(2, 2, MAX_AXIS, MAX_AXIS, "彩虹", true, BrushSize::One)
                .unwrap_err()
        ));
        assert!(is_unknown_color(
            canvas
                .paint_curve(
                    &[(0, 0), (3, 3), (0, 3), (3, 0), (2, 2)],
                    "彩虹",
                    BrushSize::One
                )
                .unwrap_err()
        ));

        assert_eq!(canvas.codes(), before_codes.as_slice());
        assert_eq!(canvas.undo_len(), before_undo);
    }

    /// #61 (T6): an unknown-color error carries the closest candidates of the
    /// locked palette in `中文名(色号)` form — whatever entry point produced the
    /// error — and keeps the base wording every existing assertion relies on.
    #[test]
    fn unknown_color_errors_carry_the_closest_locked_palette_candidates() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let err = canvas
            .paint_line(0, 0, 3, 3, "f", BrushSize::One)
            .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("未知颜色「f」"), "{message}");
        assert!(
            message.contains("调用 list_colors 查看完整列表"),
            "{message}"
        );
        assert!(
            message.contains("珊瑚红(F1)、正红(F2)、火红(F3)、大红(F4)、中国红(F5)"),
            "{message}"
        );

        let err = Canvas::new_with_color(2, 2, palette::mard_221(), "彩虹").unwrap_err();
        assert!(err.to_string().contains("最接近的候选："), "{err}");
    }

    #[test]
    fn geometry_errors_outrank_unknown_color_on_shapes() {
        // Geometry is validated before the color, so an out-of-range coordinate
        // or a zero size still reports the geometry problem even when the color
        // is also invalid.
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let coordinate = canvas
            .paint_circle(400, 0, MAX_AXIS, "彩虹", true, BrushSize::One)
            .unwrap_err();
        assert!(matches!(
            coordinate,
            CanvasError::CoordinateOutOfRange { x: 400, y: 0 }
        ));
        let diameter = canvas
            .paint_circle(0, 0, 0, "彩虹", true, BrushSize::One)
            .unwrap_err();
        assert!(matches!(diameter, CanvasError::InvalidOp { .. }));
        let extent = canvas
            .paint_ellipse(0, 0, 4, 0, "彩虹", true, BrushSize::One)
            .unwrap_err();
        assert!(matches!(extent, CanvasError::InvalidOp { .. }));
        let sides = canvas
            .paint_diamond(4, 0, 0, 2, "彩虹", true, BrushSize::One)
            .unwrap_err();
        assert!(matches!(sides, CanvasError::InvalidOp { .. }));
        let too_short = canvas
            .paint_curve(&[(0, 0)], "彩虹", BrushSize::One)
            .unwrap_err();
        assert!(matches!(too_short, CanvasError::InvalidOp { .. }));
        let waypoint = canvas
            .paint_curve(&[(0, 0), (4, 300)], "彩虹", BrushSize::One)
            .unwrap_err();
        assert!(matches!(
            waypoint,
            CanvasError::CoordinateOutOfRange { x: 4, y: 300 }
        ));
        assert_eq!(canvas.undo_len(), 0);
    }

    /// #60 (T5): the two stamps land in one call — the mixed batch paints both
    /// squares and the whole call records one undo step, where the retired
    /// alignment rule used to reject the second stamp outright.
    #[test]
    fn brush_four_and_eight_fill_their_aligned_squares() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        assert_eq!(
            canvas
                .paint(&[stamp(4, 0, "正红")], BrushSize::Four)
                .unwrap(),
            16
        );
        assert_eq!(
            canvas
                .paint(&[stamp(0, 0, "正红"), stamp(2, 0, "纯黑")], BrushSize::Four)
                .unwrap(),
            24
        );
        assert_eq!(
            canvas
                .paint(&[stamp(0, 4, "正红")], BrushSize::Eight)
                .unwrap(),
            32
        );

        let mut small = Canvas::new(8, 8, palette::mard_221()).unwrap();
        assert_eq!(
            small
                .paint(&[stamp(0, 0, "正红")], BrushSize::Eight)
                .unwrap(),
            64
        );
    }

    /// #60 (T5): the landing points that used to report a footprint-overflow
    /// error now clip — each thick brush paints exactly the part of its
    /// down-right `N×N` square that overlaps the canvas. The expected cell
    /// sets are the hand-clipped squares of the old footprint ranges (e.g.
    /// brush 4 at (8, 0) of a 10×10 canvas keeps columns 8..=9, rows 0..=3).
    #[test]
    fn thick_brush_footprints_clip_at_the_right_and_bottom_edges() {
        // (8..12, 0..4) clipped to (8..10, 0..4): 8 cells past the right edge.
        let mut right = Canvas::new(10, 10, palette::mard_221()).unwrap();
        assert_eq!(
            right
                .paint(&[stamp(8, 0, "纯黑")], BrushSize::Four)
                .unwrap(),
            8
        );
        assert_eq!(
            cells_with(&right, [0, 0, 0]),
            HashSet::from([
                (8, 0),
                (9, 0),
                (8, 1),
                (9, 1),
                (8, 2),
                (9, 2),
                (8, 3),
                (9, 3),
            ])
        );

        // (0..4, 8..12) clipped to (0..4, 8..10): 8 cells past the bottom edge.
        let mut bottom = Canvas::new(10, 10, palette::mard_221()).unwrap();
        assert_eq!(
            bottom
                .paint(&[stamp(0, 8, "纯黑")], BrushSize::Four)
                .unwrap(),
            8
        );
        assert_eq!(
            cells_with(&bottom, [0, 0, 0]),
            HashSet::from([
                (0, 8),
                (1, 8),
                (2, 8),
                (3, 8),
                (0, 9),
                (1, 9),
                (2, 9),
                (3, 9),
            ])
        );

        // Brush 2 at (8, 0) of a 9×9 canvas keeps one column.
        let mut narrow = Canvas::new(9, 9, palette::mard_221()).unwrap();
        assert_eq!(
            narrow
                .paint(&[stamp(8, 0, "纯黑")], BrushSize::Two)
                .unwrap(),
            2
        );
        assert_eq!(
            cells_with(&narrow, [0, 0, 0]),
            HashSet::from([(8, 0), (8, 1)])
        );

        // Brush 8 at (8, 0) of the 10×10 canvas clips at the right and bottom
        // edges at once: (8..16) × (0..8) keeps (8..10) × (0..8), 16 cells.
        let mut both = Canvas::new(10, 10, palette::mard_221()).unwrap();
        assert_eq!(
            both.paint(&[stamp(8, 0, "纯黑")], BrushSize::Eight)
                .unwrap(),
            16
        );
        for x in 8..10 {
            for y in 0..8 {
                assert_eq!(cell(&both, x, y), Some("H7"), "{x},{y}");
            }
        }
        for x in 0..10 {
            for y in 8..10 {
                assert_eq!(cell(&both, x, y), Some("H2"), "{x},{y}");
            }
        }
        for x in 0..8 {
            for y in 0..8 {
                assert_eq!(cell(&both, x, y), Some("H2"), "{x},{y}");
            }
        }
    }

    // --- Drawing quality on the canvas: gaps and unnecessary bulk ---

    use std::collections::HashSet;

    fn black() -> [u8; 3] {
        [0, 0, 0]
    }

    fn cells_with(canvas: &Canvas, rgb: [u8; 3]) -> HashSet<(u32, u32)> {
        rgbs(canvas)
            .iter()
            .enumerate()
            .filter(|(_, p)| **p == rgb)
            .map(|(i, _)| ((i as u32) % canvas.width(), (i as u32) / canvas.width()))
            .collect()
    }

    fn is_8_connected_region(cells: &HashSet<(u32, u32)>) -> bool {
        let Some(&start) = cells.iter().next() else {
            return true;
        };
        let mut seen = HashSet::from([start]);
        let mut stack = vec![start];
        while let Some((x, y)) = stack.pop() {
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 {
                        continue;
                    }
                    let next = (nx as u32, ny as u32);
                    if cells.contains(&next) && seen.insert(next) {
                        stack.push(next);
                    }
                }
            }
        }
        seen.len() == cells.len()
    }

    /// Paint a line with brush 1 and assert it is a thin connected path:
    /// exact cell count, 8-connected, and no two cells sharing a major coordinate.
    fn assert_line_paints_thin(canvas_size: u32, x0: i32, y0: i32, x1: i32, y1: i32) {
        let mut canvas = Canvas::new(canvas_size, canvas_size, palette::mard_221()).unwrap();
        let written = canvas
            .paint_line(x0, y0, x1, y1, "纯黑", BrushSize::One)
            .unwrap();
        let cells = cells_with(&canvas, black());
        let dx = x1.abs_diff(x0);
        let dy = y1.abs_diff(y0);
        assert_eq!(
            written,
            dx.max(dy) as usize + 1,
            "line {x0},{y0}->{x1},{y1} painted extra cells"
        );
        assert_eq!(cells.len(), written);
        assert!(cells.contains(&(x0 as u32, y0 as u32)) && cells.contains(&(x1 as u32, y1 as u32)));
        assert!(
            is_8_connected_region(&cells),
            "line {x0},{y0}->{x1},{y1} has a gap: {cells:?}"
        );
        if dx >= dy {
            let mut xs: Vec<u32> = cells.iter().map(|c| c.0).collect();
            xs.sort_unstable();
            let n = xs.len();
            xs.dedup();
            assert_eq!(
                xs.len(),
                n,
                "line {x0},{y0}->{x1},{y1} is thicker than 1px in y"
            );
        } else {
            let mut ys: Vec<u32> = cells.iter().map(|c| c.1).collect();
            ys.sort_unstable();
            let n = ys.len();
            ys.dedup();
            assert_eq!(
                ys.len(),
                n,
                "line {x0},{y0}->{x1},{y1} is thicker than 1px in x"
            );
        }
    }

    #[test]
    fn lines_in_all_directions_paint_without_gaps_or_bulk() {
        // Horizontal / vertical / both diagonals / shallow / steep, both directions.
        let segments = [
            (0, 0, 15, 0),
            (15, 0, 0, 0),
            (0, 15, 0, 0),
            (0, 0, 0, 15),
            (0, 0, 15, 15),
            (15, 15, 0, 0),
            (15, 0, 0, 15),
            (0, 15, 15, 0),
            (0, 0, 15, 2),
            (15, 2, 0, 0),
            (0, 15, 2, 0),
            (2, 0, 0, 15),
            (0, 0, 15, 3),
            (0, 0, 3, 15),
            (1, 1, 14, 7),
            (14, 1, 1, 7),
            (1, 14, 7, 1),
            (1, 1, 7, 14),
            (4, 4, 12, 4),
            (4, 4, 4, 12),
        ];
        for &(x0, y0, x1, y1) in &segments {
            assert_line_paints_thin(16, x0, y0, x1, y1);
        }
    }

    #[test]
    fn horizontal_line_does_not_bleed_into_neighbor_rows() {
        let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
        canvas
            .paint_line(2, 8, 12, 8, "纯黑", BrushSize::One)
            .unwrap();
        let cells = cells_with(&canvas, black());
        assert_eq!(cells.len(), 11);
        assert!(
            cells.iter().all(|&(_, y)| y == 8),
            "vertical bleed: {cells:?}"
        );
    }

    #[test]
    fn vertical_line_does_not_bleed_into_neighbor_columns() {
        let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
        canvas
            .paint_line(6, 1, 6, 11, "纯黑", BrushSize::One)
            .unwrap();
        let cells = cells_with(&canvas, black());
        assert_eq!(cells.len(), 11);
        assert!(
            cells.iter().all(|&(x, _)| x == 6),
            "horizontal bleed: {cells:?}"
        );
    }

    #[test]
    fn brush_one_stamps_exactly_one_cell() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(3, 4, "纯黑")], BrushSize::One)
            .unwrap();
        let cells = cells_with(&canvas, black());
        assert_eq!(cells, HashSet::from([(3, 4)]));
    }

    #[test]
    fn stroke_shapes_leave_interior_unpainted() {
        let mut rect = Canvas::new(16, 16, palette::mard_221()).unwrap();
        rect.paint_rect(2, 2, 12, 10, "纯黑", false, BrushSize::One)
            .unwrap();
        let rect_cells = cells_with(&rect, black());
        assert!(!rect_cells.contains(&(5, 5)), "rect stroke filled interior");
        assert!(rect_cells.contains(&(2, 2)) && rect_cells.contains(&(12, 10)));
        assert!(is_8_connected_region(&rect_cells));

        let mut circle = Canvas::new(16, 16, palette::mard_221()).unwrap();
        circle
            .paint_circle(2, 2, 11, "纯黑", false, BrushSize::One)
            .unwrap();
        let circle_cells = cells_with(&circle, black());
        let circle_fill: HashSet<(u32, u32)> = shapes::circle_fill_points(2, 2, 11)
            .into_iter()
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert!(circle_fill.contains(&(7, 7)));
        assert!(
            !circle_cells.contains(&(7, 7)),
            "circle stroke filled center"
        );
        assert!(circle_cells.is_subset(&circle_fill));
        assert!(is_8_connected_region(&circle_cells), "circle ring has gaps");

        let mut ellipse = Canvas::new(16, 16, palette::mard_221()).unwrap();
        ellipse
            .paint_ellipse(2, 4, 12, 8, "纯黑", false, BrushSize::One)
            .unwrap();
        let ellipse_cells = cells_with(&ellipse, black());
        let ellipse_fill: HashSet<(u32, u32)> = shapes::ellipse_fill_points(2, 4, 12, 8)
            .into_iter()
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert!(ellipse_fill.contains(&(8, 8)));
        assert!(
            !ellipse_cells.contains(&(8, 8)),
            "ellipse stroke filled center"
        );
        assert!(ellipse_cells.is_subset(&ellipse_fill));
        assert!(is_8_connected_region(&ellipse_cells));

        let mut triangle = Canvas::new(16, 16, palette::mard_221()).unwrap();
        triangle
            .paint_triangle(2, 2, 13, 2, 2, 13, "纯黑", false, BrushSize::One)
            .unwrap();
        let tri_cells = cells_with(&triangle, black());
        assert!(
            !tri_cells.contains(&(4, 4)),
            "triangle stroke filled interior"
        );
        assert!(is_8_connected_region(&tri_cells));
    }

    #[test]
    fn fills_cover_their_strokes_without_out_of_bounds() {
        let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
        canvas
            .paint_rect(3, 3, 10, 9, "纯黑", true, BrushSize::One)
            .unwrap();
        let cells = cells_with(&canvas, black());
        assert_eq!(cells.len(), 8 * 7);
        assert!(
            cells
                .iter()
                .all(|&(x, y)| (3..=10).contains(&x) && (3..=9).contains(&y))
        );

        let mut circle = Canvas::new(16, 16, palette::mard_221()).unwrap();
        circle
            .paint_circle(3, 3, 9, "纯黑", true, BrushSize::One)
            .unwrap();
        let disk = cells_with(&circle, black());
        let expected: HashSet<(u32, u32)> = shapes::circle_fill_points(3, 3, 9)
            .into_iter()
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert_eq!(disk, expected);
        assert!(disk.contains(&(7, 7)));
        assert!(
            disk.iter()
                .all(|&(x, y)| (3..12).contains(&x) && (3..12).contains(&y))
        );
    }

    #[test]
    fn circle_and_ellipse_off_canvas_anchors_clip_and_zero_sizes_error() {
        // An anchor just off the canvas is a legal bounded coordinate: the
        // footprint clips and a fully clipped call writes nothing and records
        // no undo step.
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let circle = canvas
            .paint_circle(8, 0, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(circle, 0);
        let ellipse = canvas
            .paint_ellipse(0, 8, 4, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(ellipse, 0);
        assert_eq!(canvas.undo_len(), 0);
        assert!(
            rgbs(&canvas)
                .iter()
                .all(|pixel| *pixel == palette::mard_221().white_rgb())
        );

        let zero = canvas
            .paint_circle(0, 0, 0, "纯黑", true, BrushSize::One)
            .unwrap_err();
        assert!(zero.to_string().contains("直径"));
        let zero_ellipse = canvas
            .paint_ellipse(0, 0, 4, 0, "纯黑", true, BrushSize::One)
            .unwrap_err();
        assert!(zero_ellipse.to_string().contains("宽和高"));
        assert_eq!(canvas.undo_len(), 0);

        let written = canvas
            .paint_circle(6, 5, 5, "纯黑", true, BrushSize::One)
            .unwrap();
        let cells = cells_with(&canvas, black());
        let expected: HashSet<(u32, u32)> = shapes::circle_fill_points(6, 5, 5)
            .into_iter()
            .filter(|&(x, y)| (0..8).contains(&x) && (0..8).contains(&y))
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert_eq!(cells, expected);
        assert_eq!(written, expected.len());
        assert!(written > 0);
        assert!(
            shapes::circle_fill_points(6, 5, 5)
                .iter()
                .any(|&(x, y)| x >= 8 || y >= 8),
            "fixture should actually overflow"
        );
    }

    #[test]
    fn circle_and_ellipse_each_record_one_undo_step() {
        let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
        canvas
            .paint_circle(1, 1, 9, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 1);
        let after_circle = rgbs(&canvas);
        canvas
            .paint_ellipse(0, 8, 6, 4, "正红", false, BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 2);
        canvas.undo(1).unwrap();
        assert_eq!(rgbs(&canvas), after_circle);
        assert_eq!(canvas.undo_len(), 1);
        canvas.undo(1).unwrap();
        assert!(
            rgbs(&canvas)
                .iter()
                .all(|pixel| *pixel == palette::mard_221().white_rgb())
        );
    }

    #[test]
    fn circle_fill_ignores_brush_and_stroke_brush_stays_hollow() {
        let mut thin_fill = Canvas::new(32, 32, palette::mard_221()).unwrap();
        thin_fill
            .paint_circle(0, 0, 16, "纯黑", true, BrushSize::One)
            .unwrap();
        let mut thick_fill = Canvas::new(32, 32, palette::mard_221()).unwrap();
        thick_fill
            .paint_circle(0, 0, 16, "纯黑", true, BrushSize::Eight)
            .unwrap();
        assert_eq!(rgbs(&thin_fill), rgbs(&thick_fill));

        let mut thin = Canvas::new(32, 32, palette::mard_221()).unwrap();
        thin.paint_circle(0, 0, 16, "纯黑", false, BrushSize::One)
            .unwrap();
        let mut thick = Canvas::new(32, 32, palette::mard_221()).unwrap();
        thick
            .paint_circle(0, 0, 16, "纯黑", false, BrushSize::Two)
            .unwrap();
        let thin_cells = cells_with(&thin, black());
        let thick_cells = cells_with(&thick, black());
        assert!(thin_cells.is_subset(&thick_cells));
        assert!(thick_cells.len() > thin_cells.len());
        // The four cells around the center of an even diameter stay empty.
        for cell in [(7, 7), (8, 7), (7, 8), (8, 8)] {
            assert!(!thick_cells.contains(&cell), "brush 2 filled {cell:?}");
        }
        assert!(is_8_connected_region(&thick_cells));

        let mut ellipse = Canvas::new(32, 32, palette::mard_221()).unwrap();
        ellipse
            .paint_ellipse(1, 1, 16, 16, "纯黑", false, BrushSize::Two)
            .unwrap();
        let cells = cells_with(&ellipse, black());
        for cell in [(8, 8), (9, 8), (8, 9), (9, 9)] {
            assert!(!cells.contains(&cell), "ellipse brush filled {cell:?}");
        }
    }

    #[test]
    fn diamond_matches_pixels_and_records_one_undo() {
        let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
        let before = canvas.clone();
        let err = canvas
            .paint_diamond(2, 2, 7, 5, "彩虹", true, BrushSize::One)
            .unwrap_err();
        assert!(matches!(err, CanvasError::UnknownColor { .. }));
        assert_eq!(rgbs(&canvas), rgbs(&before));
        assert_eq!(canvas.codes(), before.codes());
        assert_eq!(canvas.undo_len(), 0);

        let zero = canvas
            .paint_diamond(2, 2, 0, 5, "纯黑", true, BrushSize::One)
            .unwrap_err();
        assert!(matches!(zero, CanvasError::InvalidOp { .. }));
        assert_eq!(canvas.undo_len(), 0);
        assert_eq!(rgbs(&canvas), rgbs(&before));

        canvas
            .paint_diamond(3, 2, 7, 5, "纯黑", true, BrushSize::Eight)
            .unwrap();
        assert_eq!(canvas.undo_len(), 1);
        let cells = cells_with(&canvas, black());
        let mut via_pixels = Canvas::new(16, 16, palette::mard_221()).unwrap();
        let updates: Vec<_> = cells
            .iter()
            .map(|&(x, y)| stamp(x as i32, y as i32, "H7"))
            .collect();
        via_pixels.paint(&updates, BrushSize::One).unwrap();
        assert_eq!(canvas.codes(), via_pixels.codes());
        assert_eq!(rgbs(&canvas), rgbs(&via_pixels));
        assert_eq!(
            canvas.encode_png_8x().unwrap(),
            via_pixels.encode_png_8x().unwrap()
        );
        assert_eq!(
            crate::pattern::counts(&canvas.frame()),
            crate::pattern::counts(&via_pixels.frame())
        );

        let expected: HashSet<(u32, u32)> = shapes::diamond_fill_points(3, 2, 7, 5)
            .into_iter()
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert_eq!(cells, expected);
        // Brush is ignored for fills: the same diamond with brush 1 matches.
        let mut thin = Canvas::new(16, 16, palette::mard_221()).unwrap();
        thin.paint_diamond(3, 2, 7, 5, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&canvas), rgbs(&thin));

        let after = rgbs(&canvas);
        canvas
            .paint_diamond(2, 2, 5, 5, "正红", false, BrushSize::One)
            .unwrap();
        assert_eq!(canvas.undo_len(), 2);
        canvas.undo(1).unwrap();
        assert_eq!(rgbs(&canvas), after);
        assert_eq!(canvas.undo_len(), 1);
    }

    #[test]
    fn diamond_clips_past_the_edges_and_caps_the_sides_at_512() {
        // A bounding box leaving the canvas at the bottom right keeps only its
        // on-canvas cells; the hand-computed 4x4 silhouette is 2,4,4,2.
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let written = canvas
            .paint_diamond(5, 3, 4, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        let cells = cells_with(&canvas, black());
        let expected: HashSet<(u32, u32)> = HashSet::from([
            (6, 3),
            (7, 3),
            (5, 4),
            (6, 4),
            (7, 4),
            (5, 5),
            (6, 5),
            (7, 5),
            (6, 6),
            (7, 6),
        ]);
        assert_eq!(cells, expected);
        assert_eq!(written, expected.len());

        // The same box over the top-left corner clips the other way and keeps
        // the mirrored silhouette: rows 3,3,2 inside the canvas.
        let mut corner = Canvas::new(8, 8, palette::mard_221()).unwrap();
        corner
            .paint_diamond(-1, -1, 4, 4, "纯黑", true, BrushSize::One)
            .unwrap();
        let corner_cells = cells_with(&corner, black());
        assert_eq!(
            corner_cells,
            HashSet::from([
                (0, 0),
                (1, 0),
                (2, 0),
                (0, 1),
                (1, 1),
                (2, 1),
                (0, 2),
                (1, 2)
            ])
        );

        // Sides above 512 clamp at 512; one side less stays distinguishable.
        let mut huge = Canvas::new(128, 128, palette::mard_221()).unwrap();
        huge.paint_diamond(0, 0, u32::MAX, 200, "纯黑", true, BrushSize::One)
            .unwrap();
        let mut capped = Canvas::new(128, 128, palette::mard_221()).unwrap();
        capped
            .paint_diamond(0, 0, MAX_AXIS, 200, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&huge), rgbs(&capped));
        let mut also = Canvas::new(128, 128, palette::mard_221()).unwrap();
        also.paint_diamond(0, 0, MAX_AXIS + 1, 200, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&huge), rgbs(&also));
        let mut smaller = Canvas::new(128, 128, palette::mard_221()).unwrap();
        smaller
            .paint_diamond(0, 0, MAX_AXIS - 1, 200, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_ne!(rgbs(&huge), rgbs(&smaller));

        let mut tall = Canvas::new(128, 128, palette::mard_221()).unwrap();
        tall.paint_diamond(0, 0, 200, u32::MAX, "纯黑", true, BrushSize::One)
            .unwrap();
        let mut tall_cap = Canvas::new(128, 128, palette::mard_221()).unwrap();
        tall_cap
            .paint_diamond(0, 0, 200, MAX_AXIS, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(rgbs(&tall), rgbs(&tall_cap));
    }

    #[test]
    fn diamond_stroke_stays_hollow_and_brush_thickens_it() {
        let mut thin = Canvas::new(24, 24, palette::mard_221()).unwrap();
        thin.paint_diamond(4, 5, 13, 11, "纯黑", false, BrushSize::One)
            .unwrap();
        let thin_cells = cells_with(&thin, black());
        let fill: HashSet<(u32, u32)> = shapes::diamond_fill_points(4, 5, 13, 11)
            .into_iter()
            .map(|(x, y)| (x as u32, y as u32))
            .collect();
        assert!(fill.contains(&(10, 10)));
        assert!(
            !thin_cells.contains(&(10, 10)),
            "diamond stroke filled center"
        );
        assert!(thin_cells.is_subset(&fill));
        assert!(is_8_connected_region(&thin_cells));
        assert!(thin_cells.len() * 2 < fill.len());

        let mut thick = Canvas::new(24, 24, palette::mard_221()).unwrap();
        thick
            .paint_diamond(4, 5, 13, 11, "纯黑", false, BrushSize::Two)
            .unwrap();
        let thick_cells = cells_with(&thick, black());
        assert!(thin_cells.is_subset(&thick_cells));
        assert!(thick_cells.len() > thin_cells.len());
        assert!(
            !thick_cells.contains(&(10, 10)),
            "brush 2 filled the center"
        );
        assert!(is_8_connected_region(&thick_cells));
    }

    #[test]
    fn curves_paint_contiguous_paths() {
        let cases: [&[(i32, i32)]; 3] = [
            &[(1, 12), (8, 1), (15, 12)],
            &[(1, 15), (1, 1), (15, 1), (15, 15)],
            &[(1, 8), (5, 1), (11, 15), (15, 8), (12, 2)],
        ];
        for points in cases {
            let mut canvas = Canvas::new(16, 16, palette::mard_221()).unwrap();
            canvas.paint_curve(points, "纯黑", BrushSize::One).unwrap();
            let cells = cells_with(&canvas, black());
            let start = (points[0].0 as u32, points[0].1 as u32);
            let end = (
                points[points.len() - 1].0 as u32,
                points[points.len() - 1].1 as u32,
            );
            assert!(cells.contains(&start), "curve missing start");
            assert!(cells.contains(&end), "curve missing end");
            assert!(
                is_8_connected_region(&cells),
                "curve {points:?} has a gap ({ } cells)",
                cells.len()
            );
        }
    }

    #[test]
    fn flood_fill_stays_inside_closed_boundaries() {
        let mut canvas = Canvas::new(12, 12, palette::mard_221()).unwrap();
        // Hollow rectangle border in black on white background.
        canvas
            .paint_rect(2, 2, 9, 9, "纯黑", false, BrushSize::One)
            .unwrap();
        let filled = canvas.flood_fill(5, 5, "正红").unwrap();
        let red = palette::mard_221().resolve_color("正红").unwrap();
        let red_cells = cells_with(&canvas, red.rgb);
        // Interior of 8×8 border is 6×6 = 36 cells.
        assert_eq!(filled, 36);
        assert_eq!(red_cells.len(), 36);
        assert!(
            red_cells
                .iter()
                .all(|&(x, y)| (3..=8).contains(&x) && (3..=8).contains(&y))
        );
        // Exterior white and the black border stay untouched.
        assert_eq!(canvas.codes()[0], Some("H2"));
        assert_eq!(canvas.codes()[2 * 12 + 2], Some("H7"));
    }

    #[test]
    fn reversed_lines_paint_the_same_cells() {
        // Shallow slopes used to differ when drawn end-to-start.
        let pairs = [
            ((0, 0), (15, 2)),
            ((0, 0), (8, 1)),
            ((1, 12), (14, 3)),
            ((15, 15), (0, 7)),
        ];
        for &(a, b) in &pairs {
            let mut forward = Canvas::new(16, 16, palette::mard_221()).unwrap();
            forward
                .paint_line(a.0, a.1, b.0, b.1, "纯黑", BrushSize::One)
                .unwrap();
            let mut backward = Canvas::new(16, 16, palette::mard_221()).unwrap();
            backward
                .paint_line(b.0, b.1, a.0, a.1, "纯黑", BrushSize::One)
                .unwrap();
            assert_eq!(
                rgbs(&forward),
                rgbs(&backward),
                "direction changed the painted cells for {a:?}->{b:?}"
            );
            assert_eq!(forward.codes(), backward.codes());
        }
    }

    fn cell(canvas: &Canvas, x: u32, y: u32) -> Option<&'static str> {
        canvas.codes()[(y * canvas.width() + x) as usize]
    }

    /// #60 (T5): source endpoints outside the canvas and ambiguous addressing
    /// still reject the whole call without touching cells or undo — while the
    /// destination rectangle's overhang is clipped now (covered by
    /// `copy_region_clips_the_destination_and_flags_a_fully_clipped_one`).
    #[test]
    fn region_transplant_rejects_source_out_of_bounds_without_undo() {
        let mut canvas = Canvas::new(4, 3, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        let codes = canvas.codes().to_vec();
        let undo = canvas.undo_len();

        let err = canvas
            .copy_region(0, 0, 4, 0, Some(0), Some(0), None, None, false)
            .unwrap_err();
        assert_eq!(err.to_string(), "坐标越界：(4, 0) 不在 0..4 x 0..3 范围内");

        // `dx,dy` and `tx,ty` stay mutually exclusive: exactly one pair.
        for (dx, dy, tx, ty) in [
            (Some(1), Some(0), Some(2), Some(0)),
            (Some(1), None, None, None),
            (None, None, None, None),
        ] {
            let err = canvas
                .copy_region(0, 0, 0, 0, dx, dy, tx, ty, false)
                .unwrap_err();
            assert!(err.to_string().contains("只能给一组"), "{err}");
        }

        canvas.begin_batch();
        assert!(
            canvas
                .copy_region(0, 0, 9, 0, Some(1), Some(0), None, None, false)
                .is_err()
        );
        canvas.abort_batch();

        assert_eq!(canvas.codes(), &codes[..]);
        assert_eq!(canvas.undo_len(), undo);
    }

    #[test]
    fn region_transplant_skips_undo_when_nothing_changes() {
        let mut canvas = Canvas::new(4, 2, palette::mard_221()).unwrap();
        let codes = canvas.codes().to_vec();
        let same_place = canvas
            .copy_region(0, 0, 1, 1, Some(0), Some(0), None, None, false)
            .unwrap();
        assert!(!same_place.changed);
        assert_eq!(same_place.written, 0);
        assert_eq!(canvas.undo_len(), 0);
        let onto_matching = canvas
            .copy_region(0, 0, 1, 0, Some(2), Some(0), None, None, false)
            .unwrap();
        assert!(!onto_matching.changed);
        assert_eq!(canvas.codes(), &codes[..]);
        assert_eq!(canvas.undo_len(), 0);

        let mut empty = Canvas::new_empty(4, 2, palette::mard_221()).unwrap();
        assert!(
            !empty
                .copy_region(0, 0, 1, 0, Some(2), Some(1), None, None, false)
                .unwrap()
                .changed
        );
        assert_eq!(empty.undo_len(), 0);
        assert!(empty.codes().iter().all(Option::is_none));

        let mut red = Canvas::new_with_color(4, 2, palette::mard_221(), "正红").unwrap();
        assert!(
            !red.copy_region(0, 0, 1, 0, None, None, Some(2), Some(0), false)
                .unwrap()
                .changed
        );
        assert_eq!(red.undo_len(), 0);
        assert!(red.codes().iter().all(|code| *code == Some("F2")));

        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let undo = canvas.undo_len();
        assert!(
            !canvas
                .copy_region(0, 0, 0, 0, Some(0), Some(0), None, None, false)
                .unwrap()
                .changed
        );
        assert_eq!(canvas.undo_len(), undo);
        assert_eq!(cell(&canvas, 0, 0), Some("H7"));

        canvas.begin_batch();
        assert!(
            !canvas
                .copy_region(1, 0, 1, 0, Some(0), Some(0), None, None, false)
                .unwrap()
                .changed
        );
        canvas.end_batch();
        assert_eq!(canvas.undo_len(), undo);
    }

    #[test]
    fn copy_region_keeps_source_and_empty_block_erases_destination() {
        let mut canvas = Canvas::new(4, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let outcome = canvas
            .copy_region(0, 0, 1, 0, Some(2), Some(0), None, None, false)
            .unwrap();
        assert!(outcome.changed);
        assert_eq!(
            canvas.codes(),
            &[Some("F2"), Some("H7"), Some("F2"), Some("H7")]
        );
        assert_eq!(canvas.undo_len(), 2);
        canvas.undo(1).unwrap();
        assert_eq!(
            canvas.codes(),
            &[Some("F2"), Some("H7"), Some("H2"), Some("H2")]
        );

        let mut empty_source = Canvas::new_empty(4, 1, palette::mard_221()).unwrap();
        empty_source
            .paint(&[stamp(2, 0, "正红"), stamp(3, 0, "纯黑")], BrushSize::One)
            .unwrap();
        empty_source
            .copy_region(0, 0, 1, 0, None, None, Some(2), Some(0), false)
            .unwrap();
        assert_eq!(empty_source.codes(), &[None, None, None, None]);
        assert_eq!(empty_source.undo_len(), 2);
    }

    // --- Clipped rasterization writes the same cells ---

    #[test]
    fn shape_strokes_keep_every_cell_their_brush_can_reach() {
        const W: u32 = 12;
        const H: u32 = 11;
        // The brush stamps down-right from each point, exactly like `paint`.
        let stamped = |points: &[(i32, i32)], brush: BrushSize| -> HashSet<(u32, u32)> {
            let n = brush.size() as i32;
            let mut cells = HashSet::new();
            for &(x, y) in points {
                for dy in 0..n {
                    for dx in 0..n {
                        let (px, py) = (x + dx, y + dy);
                        if (0..W as i32).contains(&px) && (0..H as i32).contains(&py) {
                            cells.insert((px as u32, py as u32));
                        }
                    }
                }
            }
            cells
        };
        for brush in [
            BrushSize::One,
            BrushSize::Two,
            BrushSize::Four,
            BrushSize::Eight,
        ] {
            let mut circle = Canvas::new(W, H, palette::mard_221()).unwrap();
            circle.paint_circle(0, 0, 30, "纯黑", false, brush).unwrap();
            assert_eq!(
                cells_with(&circle, black()),
                stamped(&shapes::circle_stroke_points(0, 0, 30), brush),
                "circle brush {brush:?}"
            );
            assert_eq!(circle.undo_len(), 1, "circle brush {brush:?}");

            let mut ellipse = Canvas::new(W, H, palette::mard_221()).unwrap();
            ellipse
                .paint_ellipse(0, 0, 30, 21, "纯黑", false, brush)
                .unwrap();
            assert_eq!(
                cells_with(&ellipse, black()),
                stamped(&shapes::ellipse_stroke_points(0, 0, 30, 21), brush),
                "ellipse brush {brush:?}"
            );

            // The diamond's left and top sides sit outside the canvas, so its
            // stroke reaches negative coordinates; only the down-right brush
            // footprint lets those points touch the canvas.
            let mut diamond = Canvas::new(W, H, palette::mard_221()).unwrap();
            diamond
                .paint_diamond(-4, -3, 10, 8, "纯黑", false, brush)
                .unwrap();
            assert_eq!(
                cells_with(&diamond, black()),
                stamped(&shapes::diamond_stroke_points(-4, -3, 10, 8), brush),
                "diamond brush {brush:?}"
            );
            assert_eq!(diamond.undo_len(), 1, "diamond brush {brush:?}");
        }
    }

    #[test]
    fn shape_fills_keep_only_the_cells_on_the_canvas() {
        const W: u32 = 12;
        const H: u32 = 11;
        let on_canvas = |points: &[(i32, i32)]| -> HashSet<(u32, u32)> {
            points
                .iter()
                .filter(|&&(x, y)| (0..W as i32).contains(&x) && (0..H as i32).contains(&y))
                .map(|&(x, y)| (x as u32, y as u32))
                .collect()
        };
        // Fills ignore the brush size.
        for brush in [BrushSize::One, BrushSize::Eight] {
            let mut circle = Canvas::new(W, H, palette::mard_221()).unwrap();
            circle.paint_circle(6, 2, 30, "纯黑", true, brush).unwrap();
            assert_eq!(
                cells_with(&circle, black()),
                on_canvas(&shapes::circle_fill_points(6, 2, 30)),
                "circle brush {brush:?}"
            );

            let mut ellipse = Canvas::new(W, H, palette::mard_221()).unwrap();
            ellipse
                .paint_ellipse(8, 9, 30, 21, "纯黑", true, brush)
                .unwrap();
            assert_eq!(
                cells_with(&ellipse, black()),
                on_canvas(&shapes::ellipse_fill_points(8, 9, 30, 21)),
                "ellipse brush {brush:?}"
            );

            let mut diamond = Canvas::new(W, H, palette::mard_221()).unwrap();
            diamond
                .paint_diamond(1, 1, 30, 27, "纯黑", true, brush)
                .unwrap();
            assert_eq!(
                cells_with(&diamond, black()),
                on_canvas(&shapes::diamond_fill_points(1, 1, 30, 27)),
                "diamond brush {brush:?}"
            );
        }
    }

    #[test]
    fn maximal_diamond_hits_the_canvas_only_when_filled() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        // A 255x255 diamond centered on the canvas: its 1-cell outline hugs the
        // bounding box far outside the canvas, so no brush stamp reaches the
        // canvas and the fully clipped call records no undo step.
        let written = canvas
            .paint_diamond(-123, -123, 255, 255, "纯黑", false, BrushSize::Eight)
            .unwrap();
        assert_eq!(written, 0);
        assert_eq!(canvas.undo_len(), 0);
        assert!(
            rgbs(&canvas)
                .iter()
                .all(|pixel| *pixel == palette::mard_221().white_rgb())
        );
        // The same bounding box as a fill covers the canvas completely.
        let filled = canvas
            .paint_diamond(-123, -123, 255, 255, "纯黑", true, BrushSize::Eight)
            .unwrap();
        assert_eq!(filled, 64);
        assert_eq!(canvas.undo_len(), 1);
    }

    /// #50: `inspect` reports the canvas summary as observed state — size,
    /// locked palette, remaining undo steps, used colors, total beads and
    /// per-code counts in locked-palette order (H7 before F5 before B5 here,
    /// not alphabetical) — and reading it changes nothing.
    #[test]
    fn inspect_reports_summary_counts_in_palette_order() {
        let mut canvas = Canvas::new_empty(4, 3, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    PixelUpdate {
                        x: 0,
                        y: 0,
                        color: "中国红".into(),
                    },
                    PixelUpdate {
                        x: 1,
                        y: 0,
                        color: "纯黑".into(),
                    },
                    PixelUpdate {
                        x: 2,
                        y: 0,
                        color: "纯黑".into(),
                    },
                ],
                BrushSize::One,
            )
            .unwrap();
        canvas
            .paint(
                &[PixelUpdate {
                    x: 3,
                    y: 2,
                    color: "碧绿".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        let before = canvas.codes();
        let report = canvas.inspect(None, None, None, None).unwrap();
        assert_eq!((report.width, report.height), (4, 3));
        assert_eq!(report.pack, palette::mard_221());
        assert_eq!(report.undo_steps, 2);
        assert_eq!(report.used_colors, 3);
        assert_eq!(report.total_beads, 4);
        assert_eq!(report.counts, [("B5", 1), ("F5", 1), ("H7", 2)]);
        assert!(report.region.is_none());
        assert_eq!(canvas.codes(), before);
        assert_eq!(canvas.undo_len(), 2);
    }

    /// #50: the reported undo steps follow the history without touching it,
    /// and the counts describe the creation fill as plain cells.
    #[test]
    fn inspect_reports_undo_steps() {
        let mut canvas = Canvas::new_with_color(3, 2, palette::mard_221(), "明黄").unwrap();
        canvas
            .paint(
                &[PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "纯黑".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        canvas.undo(1).unwrap();
        let report = canvas.inspect(None, None, None, None).unwrap();
        assert_eq!(report.undo_steps, 0);
        assert_eq!(report.used_colors, 1);
        assert_eq!(report.total_beads, 6);
        assert_eq!(report.counts, [("A4", 6)]);
    }

    /// #50: a region reads back as a row/column-numbered matrix of canonical
    /// bead codes — 0-based absolute coordinates, `-` for an empty cell, fields
    /// aligned so each code sits under its column number — and reversed
    /// endpoints normalize to the same rectangle without touching the canvas.
    #[test]
    fn inspect_region_matrix_lines_up_rows_and_columns() {
        let mut canvas = Canvas::new_empty(4, 3, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    PixelUpdate {
                        x: 1,
                        y: 0,
                        color: "H2".into(),
                    },
                    PixelUpdate {
                        x: 3,
                        y: 0,
                        color: "E16".into(),
                    },
                    PixelUpdate {
                        x: 2,
                        y: 1,
                        color: "H7".into(),
                    },
                    PixelUpdate {
                        x: 1,
                        y: 2,
                        color: "E16".into(),
                    },
                    PixelUpdate {
                        x: 2,
                        y: 2,
                        color: "H2".into(),
                    },
                ],
                BrushSize::One,
            )
            .unwrap();
        let before = canvas.codes();
        let expected = "     1   2   3\n0   H2   - E16\n1    -  H7   -\n2  E16  H2   -";
        let report = canvas.inspect(Some(1), Some(0), Some(3), Some(2)).unwrap();
        let region = report.region.as_ref().unwrap();
        assert_eq!((region.x0, region.y0, region.x1, region.y1), (1, 0, 3, 2));
        assert_eq!(region.cells.len(), 9);
        assert_eq!(region.matrix_text(), expected);
        let reversed = canvas.inspect(Some(3), Some(2), Some(1), Some(0)).unwrap();
        assert_eq!(
            reversed.region.as_ref().unwrap().matrix_text(),
            expected,
            "reversed endpoints must normalize to the same matrix"
        );
        assert_eq!(canvas.codes(), before);
    }

    /// #50: region coordinates are all-or-none, both endpoints must be on the
    /// canvas, and a read-back above the 1024-cell cap is rejected with a
    /// shrink-the-range message while exactly 1024 cells stay legal.
    #[test]
    fn inspect_rejects_partial_regions_out_of_bounds_and_oversized_areas() {
        let canvas = Canvas::new(40, 40, palette::mard_221()).unwrap();
        let err = canvas.inspect(Some(1), None, Some(2), None).unwrap_err();
        assert!(matches!(err, CanvasError::InvalidOp { .. }), "{err}");
        assert!(err.to_string().contains("必须 4 个全给或全省略"), "{err}");
        let err = canvas
            .inspect(Some(0), Some(0), Some(40), Some(39))
            .unwrap_err();
        assert!(matches!(err, CanvasError::OutOfBounds { .. }), "{err}");
        // 33×32 = 1056 cells is over the cap; the message names the cap and
        // asks for a smaller range.
        let err = canvas
            .inspect(Some(0), Some(0), Some(32), Some(31))
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("1024"), "{text}");
        assert!(text.contains("缩小范围"), "{text}");
        // A full 32×32 = 1024-cell read-back is still accepted.
        let report = canvas
            .inspect(Some(0), Some(0), Some(31), Some(31))
            .unwrap();
        assert_eq!(report.region.as_ref().unwrap().cells.len(), 1024);
    }

    /// #64 (T1): `grid` stamps its character matrix with `(x, y)` as the
    /// top-left anchor — every legend character writes its canonical bead and
    /// the requested/written counts cover exactly the non-skip marks.
    #[test]
    fn grid_stamps_legend_cells_at_the_top_left_anchor() {
        let mut canvas = Canvas::new_empty(3, 2, palette::mard_221()).unwrap();
        let legend = BTreeMap::from([
            ("a".to_string(), "正红".to_string()),
            ("b".to_string(), "纯黑".to_string()),
        ]);
        let outcome = canvas
            .paint_grid(
                0,
                0,
                &legend,
                &["ab".to_string(), "ba".to_string()],
                1,
                false,
                false,
            )
            .unwrap();
        assert_eq!(outcome.written, 4);
        assert_eq!(outcome.requested, 4);
        // 3 columns per canvas row: the 2×2 matrix fills (0,0)-(1,1) and the
        // third column of both rows stays empty.
        assert_eq!(
            canvas.codes(),
            [Some("F2"), Some("H7"), None, Some("H7"), Some("F2"), None]
        );

        // The anchor moves the whole matrix: one cell at (2, 1) lands exactly
        // there and nowhere else.
        let outcome = canvas
            .paint_grid(2, 1, &legend, &["a".to_string()], 1, false, false)
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("H7"),
                None,
                Some("H7"),
                Some("F2"),
                Some("F2")
            ]
        );
    }

    /// #64 (T1): `.` never overwrites the cell it lands on and `-` clears its
    /// cell to 空格 — never an H2 white bead — while a legend character
    /// overwrites whatever was there.
    #[test]
    fn grid_dot_keeps_the_existing_cell_and_dash_clears_to_empty() {
        let mut canvas = Canvas::new(3, 1, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[stamp(0, 0, "纯黑"), stamp(1, 0, "纯黑"), stamp(2, 0, "H2")],
                BrushSize::One,
            )
            .unwrap();
        let legend = BTreeMap::from([("a".to_string(), "正红".to_string())]);
        let outcome = canvas
            .paint_grid(0, 0, &legend, &[".-a".to_string()], 1, false, false)
            .unwrap();
        // `.` is a skip, so only the `-` and the `a` mark count as requested.
        assert_eq!(outcome.requested, 2);
        assert_eq!(outcome.written, 2);
        assert_eq!(canvas.codes(), [Some("H7"), None, Some("F2")]);
        assert_ne!(canvas.codes()[1], Some("H2"), "`-` must clear to 空格");
    }

    /// #64 (T1): ASCII whitespace inside a row is visual grouping only — it is
    /// stripped before columns are counted, so `a b` and `ab` are the same
    /// two-column row and a tab joins the two as well.
    #[test]
    fn grid_rows_ignore_ascii_whitespace_when_grouping_columns() {
        let mut canvas = Canvas::new_empty(3, 2, palette::mard_221()).unwrap();
        let legend = BTreeMap::from([
            ("a".to_string(), "正红".to_string()),
            ("b".to_string(), "纯黑".to_string()),
        ]);
        let outcome = canvas
            .paint_grid(
                1,
                0,
                &legend,
                &["a b".to_string(), "\ta b".to_string()],
                1,
                false,
                false,
            )
            .unwrap();
        assert_eq!(outcome.written, 4);
        assert_eq!(
            canvas.codes(),
            [None, Some("F2"), Some("H7"), None, Some("F2"), Some("H7")]
        );
    }

    /// #64 (T1): row-matrix errors name their 1-based positions — a ragged or
    /// empty row reports its own column count next to the first row's, an
    /// unknown character reports its 1-based row and column and the character —
    /// and a rejected grid leaves every cell untouched.
    #[test]
    fn grid_row_errors_name_their_positions() {
        let mut canvas = Canvas::new_empty(2, 2, palette::mard_221()).unwrap();
        let before = canvas.codes();
        let legend = BTreeMap::from([
            ("a".to_string(), "纯黑".to_string()),
            ("b".to_string(), "纯黑".to_string()),
        ]);

        let err = canvas
            .paint_grid(
                0,
                0,
                &legend,
                &["ab".to_string(), "a".to_string()],
                1,
                false,
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("第 2 行"), "{err}");
        assert!(err.contains("1 列"), "{err}");
        assert!(err.contains("2 列"), "{err}");

        let err = canvas
            .paint_grid(
                0,
                0,
                &legend,
                &["ab".to_string(), "  ".to_string()],
                1,
                false,
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("第 2 行"), "{err}");
        assert!(err.contains("0 列"), "{err}");
        assert!(err.contains("2 列"), "{err}");

        let err = canvas
            .paint_grid(0, 0, &legend, &[], 1, false, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("rows"), "{err}");

        let err = canvas
            .paint_grid(
                0,
                0,
                &legend,
                &["ab".to_string(), "bz".to_string()],
                1,
                false,
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("第 2 行"), "{err}");
        assert!(err.contains("第 2 列"), "{err}");
        assert!(err.contains('z'), "{err}");

        assert_eq!(canvas.codes(), before, "a rejected grid writes nothing");
    }

    /// #64 (T1): legend keys must be exactly one character and may never
    /// redefine `.`, `-` or whitespace; a legend value must resolve against the
    /// locked palette (or be `-` for 空格), and an unknown value reports the
    /// closest locked-palette candidates without touching the canvas.
    #[test]
    fn grid_legend_keys_and_values_are_validated() {
        let mut canvas = Canvas::new_empty(1, 1, palette::mard_221()).unwrap();
        let rows = ["a".to_string()];

        for key in ["ab", "", ".", "-", " "] {
            let legend = BTreeMap::from([(key.to_string(), "纯黑".to_string())]);
            let err = canvas
                .paint_grid(0, 0, &legend, &rows, 1, false, false)
                .unwrap_err()
                .to_string();
            if key == "ab" || key.is_empty() {
                assert!(err.contains("单个字符"), "{key}: {err}");
            } else {
                assert!(err.contains("不得重定义"), "{key}: {err}");
            }
        }

        let legend = BTreeMap::from([("a".to_string(), "彩虹".to_string())]);
        let err = canvas
            .paint_grid(0, 0, &legend, &rows, 1, false, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("未知颜色"), "{err}");
        assert!(err.contains("最接近的候选"), "{err}");
        assert!(err.contains('('), "{err}");
        assert_eq!(canvas.codes(), [None], "a rejected grid writes nothing");

        // A legend value of `-` is 空格: it clears the cell instead of dropping
        // an H2 white bead into it.
        let mut canvas = Canvas::new(1, 1, palette::mard_221()).unwrap();
        let legend = BTreeMap::from([("a".to_string(), "-".to_string())]);
        let outcome = canvas
            .paint_grid(0, 0, &legend, &rows, 1, false, false)
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(canvas.codes(), [None]);
    }

    /// #64 (T1): `flip_x` / `flip_y` mirror the matrix before `scale` expands
    /// every surviving mark into its solid block anchored at `(x, y)`.
    #[test]
    fn grid_flips_the_matrix_and_expands_each_cell_by_scale() {
        let mut canvas = Canvas::new_empty(4, 4, palette::mard_221()).unwrap();
        let legend = BTreeMap::from([
            ("a".to_string(), "纯黑".to_string()),
            ("b".to_string(), "正红".to_string()),
        ]);
        // `ab` flipped left-right becomes `ba`, then each cell grows into a
        // 2×2 block: 正红 owns (0,0)-(1,1), 纯黑 (2,0)-(3,1).
        canvas
            .paint_grid(0, 0, &legend, &["ab".to_string()], 2, true, false)
            .unwrap();
        // `a`/`b` flipped top-down becomes `b`/`a` at (0,2) and (0,3).
        canvas
            .paint_grid(
                0,
                2,
                &legend,
                &["a".to_string(), "b".to_string()],
                1,
                false,
                true,
            )
            .unwrap();
        // Both flips at once: the 2×2 matrix lands on (2,2)-(3,3) diagonally
        // mirrored.
        canvas
            .paint_grid(
                2,
                2,
                &legend,
                &["ab".to_string(), "ba".to_string()],
                1,
                true,
                true,
            )
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("F2"),
                Some("H7"),
                Some("H7"),
                Some("F2"),
                Some("F2"),
                Some("H7"),
                Some("H7"),
                Some("F2"),
                None,
                Some("H7"),
                Some("F2"),
                Some("H7"),
                None,
                Some("F2"),
                Some("H7"),
            ]
        );
    }

    /// #64 (T1): blocks past the canvas edges clip down to the visible part —
    /// negative anchors and bottom-right overflow alike — while an anchor
    /// outside the bounded coordinate range rejects the whole call instead.
    #[test]
    fn grid_clips_to_the_canvas_and_rejects_out_of_range_anchors() {
        let mut canvas = Canvas::new_empty(2, 2, palette::mard_221()).unwrap();
        let legend = BTreeMap::from([("a".to_string(), "纯黑".to_string())]);
        let rows = ["aa".to_string(), "aa".to_string()];
        // A negative anchor clips the top-left part away: only (0,0) lands.
        let outcome = canvas
            .paint_grid(-1, -1, &legend, &rows, 1, false, false)
            .unwrap();
        assert_eq!(outcome.requested, 4);
        assert_eq!(outcome.written, 1);
        // Bottom-right overflow clips the same way: only (1,1) lands.
        let outcome = canvas
            .paint_grid(1, 1, &legend, &rows, 1, false, false)
            .unwrap();
        assert_eq!(outcome.requested, 4);
        assert_eq!(outcome.written, 1);
        assert_eq!(canvas.codes(), [Some("H7"), None, None, Some("H7")]);

        for (x, y) in [(-129, 0), (257, 0), (0, -129), (0, 257)] {
            let err = canvas
                .paint_grid(x, y, &legend, &["a".to_string()], 1, false, false)
                .unwrap_err()
                .to_string();
            assert!(err.contains("坐标超出允许范围"), "({x}, {y}): {err}");
        }
    }

    /// #64 (T1): `scale` is an integer of 1..=8 — outside that the call is
    /// rejected — and a legal scale expands each mark into a solid block.
    #[test]
    fn grid_scale_must_be_between_one_and_eight() {
        let mut canvas = Canvas::new_empty(8, 8, palette::mard_221()).unwrap();
        let legend = BTreeMap::from([("a".to_string(), "纯黑".to_string())]);
        for scale in [0, 9, 100] {
            let err = canvas
                .paint_grid(0, 0, &legend, &["a".to_string()], scale, false, false)
                .unwrap_err()
                .to_string();
            assert!(err.contains("1 到 8"), "scale {scale}: {err}");
        }
        let outcome = canvas
            .paint_grid(0, 0, &legend, &["a".to_string()], 8, false, false)
            .unwrap();
        assert_eq!(outcome.written, 64);
    }

    /// #64 (T1): stamp semantics — a grid that writes at least one cell records
    /// exactly one undo step that restores the previous cells, while a matrix
    /// of all `.` (nothing was asked for) or one clipped down to zero cells
    /// writes nothing and records no step at all.
    #[test]
    fn grid_records_one_undo_step_only_for_cells_it_writes() {
        let mut canvas = Canvas::new_empty(2, 2, palette::mard_221()).unwrap();
        let legend = BTreeMap::from([("a".to_string(), "纯黑".to_string())]);

        let outcome = canvas
            .paint_grid(0, 0, &legend, &[".".to_string()], 1, false, false)
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (0, 0));
        let outcome = canvas
            .paint_grid(200, 200, &legend, &["a".to_string()], 1, false, false)
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (0, 1));
        assert_eq!(canvas.undo_len(), 0);

        canvas
            .paint_grid(0, 0, &legend, &["a".to_string()], 1, false, false)
            .unwrap();
        assert_eq!(canvas.undo_len(), 1);
        assert_eq!(canvas.codes(), [Some("H7"), None, None, None]);
        canvas.undo(1).unwrap();
        assert_eq!(canvas.codes(), [None, None, None, None]);
    }

    /// One `sprites` template: a `grid` legend + rows pair under a name.
    fn sprite_def(legend: &[(&str, &str)], rows: &[&str]) -> shapes::SpriteDef {
        shapes::SpriteDef {
            legend: legend
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            rows: rows.iter().map(|row| row.to_string()).collect(),
        }
    }

    /// #65 (T2): `sprite` stamps a named template from the caller's dictionary
    /// with `(x, y)` as the placement's top-left anchor, and one call may place
    /// the same template several times at different anchors. Marks outside the
    /// canvas clip away while still counting as requested.
    #[test]
    fn sprite_stamps_the_named_template_at_the_anchor() {
        let sprites = BTreeMap::from([(
            "ab".to_string(),
            sprite_def(&[("a", "正红"), ("b", "纯黑")], &["ab"]),
        )]);
        let mut canvas = Canvas::new_empty(4, 2, palette::mard_221()).unwrap();
        let outcome = canvas
            .paint_sprite(&sprites, "ab", 0, 0, 1, 0, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (2, 2));
        // Hand-derived 4×2 rows: `F2 H7 · ·` / `· · · ·`.
        assert_eq!(
            canvas.codes(),
            [Some("F2"), Some("H7"), None, None, None, None, None, None]
        );

        // The same template again at (3, 1): the first column lands on the
        // last cell and the second column clips away.
        let outcome = canvas
            .paint_sprite(&sprites, "ab", 3, 1, 1, 0, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (1, 2));
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("H7"),
                None,
                None,
                None,
                None,
                None,
                Some("F2")
            ]
        );
    }

    /// #65 (T2): `rotate` turns the matrix clockwise in quarter turns — 0
    /// keeps `ab/cd`, 90 yields `ca/db`, 180 yields `dc/ba` and 270 yields
    /// `bd/ac` (hand-derived from the (r, c) → (c, h-1-r) quarter-turn).
    #[test]
    fn sprite_rotates_clockwise_in_quarter_turns() {
        let sprites = BTreeMap::from([(
            "q".to_string(),
            sprite_def(
                &[("a", "正红"), ("b", "纯黑"), ("c", "明黄"), ("d", "湖蓝")],
                &["ab", "cd"],
            ),
        )]);
        let red = Some("F2");
        let black = Some("H7");
        let yellow = Some("A4");
        let blue = Some("C4");
        for (rotate, expected) in [
            (0, [red, black, yellow, blue]),
            (90, [yellow, red, blue, black]),
            (180, [blue, yellow, black, red]),
            (270, [black, blue, red, yellow]),
        ] {
            let mut canvas = Canvas::new_empty(2, 2, palette::mard_221()).unwrap();
            let outcome = canvas
                .paint_sprite(
                    &sprites,
                    "q",
                    0,
                    0,
                    1,
                    rotate,
                    false,
                    false,
                    &BTreeMap::new(),
                )
                .unwrap();
            assert_eq!(
                (outcome.written, outcome.requested),
                (4, 4),
                "rotate {rotate}"
            );
            assert_eq!(canvas.codes(), expected, "rotate {rotate}");
        }
    }

    /// #65 (T2): the transform order is fixed — rotate (clockwise) first, then
    /// flip_x / flip_y over the rotated matrix, and the scale expansion last.
    /// `rotate: 90` + `flip_x` of `ab/cd` is the rotated `ca/db` flipped to
    /// `ac/bd`; flipping first would have produced `db/ca` instead.
    #[test]
    fn sprite_applies_flips_after_rotation_and_scale_last() {
        let sprites = BTreeMap::from([(
            "q".to_string(),
            sprite_def(
                &[("a", "正红"), ("b", "纯黑"), ("c", "明黄"), ("d", "湖蓝")],
                &["ab", "cd"],
            ),
        )]);
        let mut canvas = Canvas::new_empty(4, 4, palette::mard_221()).unwrap();
        let outcome = canvas
            .paint_sprite(&sprites, "q", 0, 0, 2, 90, true, false, &BTreeMap::new())
            .unwrap();
        // `requested` counts the matrix's non-skip marks (4), `written` the
        // scaled cells they cover (4 marks × 2×2).
        assert_eq!((outcome.written, outcome.requested), (16, 4));
        // Hand-derived rows of the scaled result (`ac` / `bd`, each cell a 2×2
        // block): F2 F2 A4 A4 / F2 F2 A4 A4 / H7 H7 C4 C4 / H7 H7 C4 C4.
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("F2"),
                Some("A4"),
                Some("A4"),
                Some("F2"),
                Some("F2"),
                Some("A4"),
                Some("A4"),
                Some("H7"),
                Some("H7"),
                Some("C4"),
                Some("C4"),
                Some("H7"),
                Some("H7"),
                Some("C4"),
                Some("C4"),
            ]
        );

        // flip_x + flip_y without a rotation: `ab/cd` → `ba/dc` → `dc/ba`.
        let mut canvas = Canvas::new_empty(2, 2, palette::mard_221()).unwrap();
        canvas
            .paint_sprite(&sprites, "q", 0, 0, 1, 0, true, true, &BTreeMap::new())
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [Some("C4"), Some("A4"), Some("H7"), Some("F2")]
        );
    }

    /// #65 (T2): the op-side `legend` override merges over the template's table
    /// (op side wins per key, every other character keeps the template
    /// mapping), `-` clears to 空格, and redefining `.` / `-` / whitespace or
    /// a multi-character key is rejected without touching the canvas.
    #[test]
    fn sprite_legend_override_recolors_only_named_characters() {
        let sprites = BTreeMap::from([(
            "ab".to_string(),
            sprite_def(&[("a", "纯黑"), ("b", "正红")], &["ab"]),
        )]);
        let mut canvas = Canvas::new_empty(2, 1, palette::mard_221()).unwrap();
        let outcome = canvas
            .paint_sprite(
                &sprites,
                "ab",
                0,
                0,
                1,
                0,
                false,
                false,
                &BTreeMap::from([("a".to_string(), "明黄".to_string())]),
            )
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (2, 2));
        // Only `a` is overridden; `b` keeps the template's 正红.
        assert_eq!(canvas.codes(), [Some("A4"), Some("F2")]);

        // An override of `-` clears its cell to 空格 (never an H2 bead).
        canvas
            .paint_sprite(
                &sprites,
                "ab",
                0,
                0,
                1,
                0,
                false,
                false,
                &BTreeMap::from([("a".to_string(), "-".to_string())]),
            )
            .unwrap();
        assert_eq!(canvas.codes(), [None, Some("F2")]);

        let before = canvas.codes();
        for bad in [".", "-", " ", "ab"] {
            let err = canvas
                .paint_sprite(
                    &sprites,
                    "ab",
                    0,
                    0,
                    1,
                    0,
                    false,
                    false,
                    &BTreeMap::from([(bad.to_string(), "纯黑".to_string())]),
                )
                .unwrap_err();
            let text = err.to_string();
            assert!(text.contains("legend 的键"), "override {bad}: {text}");
            assert_eq!(canvas.codes(), before, "override {bad}");
        }
    }

    /// #65 (T2) / ADR-0001: templates are request-scoped state — the canvas
    /// keeps no template dictionary, so a name placed from one call's `sprites`
    /// is undefined on the next call unless that call passes it again.
    #[test]
    fn sprite_rejects_undefined_names_and_keeps_no_template_state_across_calls() {
        let sprites = BTreeMap::from([("a".to_string(), sprite_def(&[("a", "纯黑")], &["a"]))]);
        let mut canvas = Canvas::new_empty(1, 1, palette::mard_221()).unwrap();
        canvas
            .paint_sprite(&sprites, "a", 0, 0, 1, 0, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(canvas.codes(), [Some("H7")]);

        // The next call carries no dictionary: last call's template is gone.
        let err = canvas
            .paint_sprite(
                &BTreeMap::new(),
                "a",
                0,
                0,
                1,
                0,
                false,
                false,
                &BTreeMap::new(),
            )
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("未定义的模板名"), "{text}");
        assert!(text.contains("不跨调用"), "{text}");
        // An empty name can never match a template either.
        let err = canvas
            .paint_sprite(&sprites, "", 0, 0, 1, 0, false, false, &BTreeMap::new())
            .unwrap_err();
        assert!(err.to_string().contains("未定义的模板名"), "{err}");
        assert_eq!(canvas.codes(), [Some("H7")]);
    }

    /// #69 (T6): `mirror` mirror-copies the source area onto the far side of the
    /// axis and keeps the source. With the region omitted and
    /// `axis: "horizontal"` the source is the left half (`sx <= floor(center)`)
    /// and the default center is the geometric one `(width - 1) / 2.0`, so the
    /// copy lands on the right axis partner.
    #[test]
    fn mirror_copies_the_left_half_onto_the_right_at_the_default_center() {
        // 5-wide (odd): center = (5-1)/2 = 2.0, center2 = 4, so the source
        // columns 0..=2 map x -> 4-x (0->4, 1->3, 2->2). Hand-derived row 0:
        // F2 A4 · A4 F2, row 1 untouched.
        let mut canvas = Canvas::new_empty(5, 2, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(1, 0, "明黄")], BrushSize::One)
            .unwrap();
        let before = canvas.undo_len();
        let outcome = canvas
            .mirror_region("horizontal", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("A4"),
                None,
                Some("A4"),
                Some("F2"),
                None,
                None,
                None,
                None,
                None
            ]
        );
        assert_eq!(outcome.written, 2);
        assert!(!outcome.dest_clipped_empty);
        assert_eq!(canvas.undo_len(), before + 1);
    }

    /// #69 (T6): the omitted-region default centers line up for odd and even
    /// canvas sizes alike — `vertical` mirrors the upper half (`sy <=
    /// floor(center)`) downward and `horizontal` the left half rightward, each
    /// around `(size - 1) / 2.0`. All expectations are hand-derived from the
    /// `center2 = round(center * 2)` mapping.
    #[test]
    fn mirror_default_centers_align_for_odd_and_even_sizes() {
        // Even height 6: center = 2.5, center2 = 5, source rows 0..=2 map
        // y -> 5-y (0->5, 2->3). Column 0 holds F2 at row 0, column 1 H7 at
        // row 2.
        let mut canvas = Canvas::new_empty(2, 6, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(1, 2, "纯黑")], BrushSize::One)
            .unwrap();
        canvas
            .mirror_region("VERTICAL", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                None,
                None,
                None,
                None,
                Some("H7"),
                None,
                Some("H7"),
                None,
                None,
                Some("F2"),
                None,
            ]
        );

        // Odd height 5: center = 2.0, center2 = 4, source rows 0..=2 map
        // y -> 4-y (0->4, 2->2 onto itself).
        let mut canvas = Canvas::new_empty(1, 5, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        canvas
            .mirror_region("vertical", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(canvas.codes(), [Some("F2"), None, None, None, Some("F2")]);

        // Even width 6: center = 2.5, center2 = 5, source columns 0..=2 map
        // x -> 5-x (0->5, 2->3); the trailing whitespace of the axis name is
        // ignored as well.
        let mut canvas = Canvas::new_empty(6, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(2, 0, "纯黑")], BrushSize::One)
            .unwrap();
        canvas
            .mirror_region("  horizontal  ", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [Some("F2"), None, Some("H7"), Some("H7"), None, Some("F2")]
        );
    }

    /// #69 (T6): a custom `.0` / `.5` center and an explicit source region (the
    /// four coordinates given in reverse still normalize) drive the mirror, and
    /// targets outside the canvas clip away — a fully clipped target is the
    /// `dest_clipped_empty` warning case and writes nothing.
    #[test]
    fn mirror_takes_custom_half_integer_centers_and_explicit_regions() {
        // center 3.5 on width 8: center2 = 7, region (1,0)-(0,0) normalizes to
        // columns 0..=1 and maps x -> 7-x (0->7, 1->6).
        let mut canvas = Canvas::new_empty(8, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let outcome = canvas
            .mirror_region(
                "horizontal",
                Some(1),
                Some(0),
                Some(0),
                Some(0),
                Some(3.5),
                true,
            )
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("H7"),
                None,
                None,
                None,
                None,
                Some("H7"),
                Some("F2")
            ]
        );
        assert_eq!((outcome.x0, outcome.x1), (0, 1));
        assert_eq!(outcome.written, 2);

        // center 2.0: center2 = 4, columns 4..=5 map to 0 and -1 (clipped).
        let mut canvas = Canvas::new_empty(8, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(4, 0, "纯黑"), stamp(5, 0, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.undo_len();
        let outcome = canvas
            .mirror_region(
                "horizontal",
                Some(4),
                Some(0),
                Some(5),
                Some(0),
                Some(2.0),
                true,
            )
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
                Some("F2"),
                None,
                None
            ]
        );
        assert_eq!(outcome.written, 1);
        assert!(!outcome.dest_clipped_empty);
        assert_eq!(canvas.undo_len(), before + 1);

        // center 0.0: center2 = 0, column 5 maps to -5 — every target clips out.
        let outcome = canvas
            .mirror_region(
                "horizontal",
                Some(5),
                Some(0),
                Some(5),
                Some(0),
                Some(0.0),
                true,
            )
            .unwrap();
        assert!(outcome.dest_clipped_empty);
        assert_eq!(outcome.written, 0);
        assert_eq!(canvas.undo_len(), before + 1);
    }

    /// #69 (T6): `skip_empty` decides what the source's empty cells (空格) do at
    /// the target, and a source overlapping its own target never samples this
    /// call's own writes (the snapshot-then-blit transplant pattern).
    #[test]
    fn mirror_skip_empty_and_overlapping_regions_never_pollute() {
        // Default region on width 4: center 1.5, center2 = 3, columns 0..=1 map
        // to 3 and 2. With `skip_empty` the empty source column 0 leaves the
        // target's A4 in place.
        let mut canvas = Canvas::new_empty(4, 1, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    stamp(1, 0, "纯黑"),
                    stamp(2, 0, "明黄"),
                    stamp(3, 0, "明黄"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let outcome = canvas
            .mirror_region("horizontal", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(canvas.codes(), [None, Some("H7"), Some("H7"), Some("A4")]);
        assert_eq!(outcome.written, 1);

        // Whole-row source overlapping its own target, center 1.5 (center2 = 3,
        // mapping x -> 3-x). The pre-call row F2 · H7 · is read as a snapshot:
        // `skip_empty: false` covers the reversed block cell for cell (empty
        // cells included), `skip_empty: true` only moves the beads.
        let mut canvas = Canvas::new_empty(4, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(2, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let outcome = canvas
            .mirror_region(
                "horizontal",
                Some(0),
                Some(0),
                Some(3),
                Some(0),
                Some(1.5),
                false,
            )
            .unwrap();
        assert_eq!(canvas.codes(), [None, Some("H7"), None, Some("F2")]);
        assert_eq!(outcome.written, 4);

        let mut canvas = Canvas::new_empty(4, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(2, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let outcome = canvas
            .mirror_region(
                "horizontal",
                Some(0),
                Some(0),
                Some(3),
                Some(0),
                Some(1.5),
                true,
            )
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [Some("F2"), Some("H7"), Some("H7"), Some("F2")]
        );
        assert_eq!(outcome.written, 2);
    }

    /// #69 (T6): an illegal axis, a center that is not a finite 0.5-multiple or
    /// leaves the canvas, a partial region and an endpoint outside the canvas
    /// each reject the whole call — the canvas and the undo history stay as
    /// they were.
    #[test]
    fn mirror_rejects_illegal_axis_center_and_region_arguments() {
        let mut canvas = Canvas::new_empty(6, 2, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.codes();
        let undo = canvas.undo_len();

        for axis in ["diagonal", "", "x", "左右"] {
            let err = canvas
                .mirror_region(axis, None, None, None, None, None, true)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("axis 只能是 horizontal 或 vertical"),
                "{axis}: {err}"
            );
        }
        for center in [0.25, f64::NAN, f64::INFINITY, -1.0] {
            let err = canvas
                .mirror_region("horizontal", None, None, None, None, Some(center), true)
                .unwrap_err()
                .to_string();
            if center == -1.0 {
                assert!(err.contains("center 超出画布范围"), "{center}: {err}");
            } else {
                assert!(err.contains("0.5 的整数倍"), "{center}: {err}");
            }
        }
        // The range follows the axis: horizontal reads the width, vertical the
        // height (here 6 wide but only 2 high).
        let err = canvas
            .mirror_region("horizontal", None, None, None, None, Some(6.0), true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("center 超出画布范围"), "{err}");
        let err = canvas
            .mirror_region("vertical", None, None, None, None, Some(2.0), true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("center 超出画布范围"), "{err}");

        let err = canvas
            .mirror_region("horizontal", Some(0), None, None, None, None, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("必须 4 个全给或全省略"), "{err}");
        let err = canvas
            .mirror_region("horizontal", Some(6), Some(0), Some(6), Some(0), None, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("坐标越界"), "{err}");

        assert_eq!(canvas.codes(), before);
        assert_eq!(canvas.undo_len(), undo);
    }

    /// #69 (T6): a mirror whose result matches the pre-call grid cell for cell
    /// writes nothing and records no undo step — the accounting follows
    /// `copy_region`, not the stamping primitives.
    #[test]
    fn mirror_records_no_undo_step_when_the_result_is_unchanged() {
        // Already symmetric about center 2.0: F2 A4 · A4 F2 mirrors onto itself.
        let mut canvas = Canvas::new_empty(5, 1, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    stamp(0, 0, "正红"),
                    stamp(1, 0, "明黄"),
                    stamp(3, 0, "明黄"),
                    stamp(4, 0, "正红"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let before = canvas.codes();
        let undo = canvas.undo_len();
        for skip_empty in [true, false] {
            let outcome = canvas
                .mirror_region("horizontal", None, None, None, None, None, skip_empty)
                .unwrap();
            assert_eq!(outcome.written, 0, "skip_empty={skip_empty}");
            assert!(!outcome.dest_clipped_empty);
        }
        assert_eq!(canvas.codes(), before);
        assert_eq!(canvas.undo_len(), undo);
    }

    /// #69 (T6): `outline` wraps the subject with a one-cell ring over the
    /// cells that equal `background` and touch a non-`background` neighbour.
    /// With the default `connectivity: 4` and the default `background` (`-`,
    /// the empty cell) a 2×2 subject grows its orthogonal ring only — the
    /// diagonal corners stay empty and nothing cascades.
    #[test]
    fn outline_wraps_the_subject_with_a_one_cell_4_connected_ring() {
        // Pre-call grid (`.` = empty, F = subject):
        //   . . . . .
        //   . F F . .
        //   . F F . .
        //   . . . . .
        //   . . . . .
        let mut canvas = Canvas::new_empty(5, 5, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    stamp(1, 1, "正红"),
                    stamp(2, 1, "正红"),
                    stamp(1, 2, "正红"),
                    stamp(2, 2, "正红"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let before = canvas.undo_len();
        let outcome = canvas
            .outline_region("纯黑", None, None, None, None, None, None)
            .unwrap();
        // Hand-derived result (`H` = ring): the eight orthogonal neighbours of
        // the 2×2 block and nothing else — (0,0), (3,0), (0,3), (3,3) are two
        // cells away and stay empty.
        assert_eq!(
            canvas.codes(),
            [
                None,
                Some("H7"),
                Some("H7"),
                None,
                None,
                Some("H7"),
                Some("F2"),
                Some("F2"),
                Some("H7"),
                None,
                Some("H7"),
                Some("F2"),
                Some("F2"),
                Some("H7"),
                None,
                None,
                Some("H7"),
                Some("H7"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ]
        );
        assert_eq!(outcome.written, 8);
        assert_eq!(canvas.undo_len(), before + 1);
    }

    /// #69 (T6): `connectivity: 8` rings the diagonal cells too, so the same
    /// 2×2 subject grows a strictly larger ring than the 4-connected default.
    #[test]
    fn outline_eight_connectivity_also_rings_the_diagonal_cells() {
        // Same pre-call grid as the 4-connected ring test; the four diagonal
        // corners (0,0), (3,0), (0,3), (3,3) join the ring now.
        let mut canvas = Canvas::new_empty(5, 5, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    stamp(1, 1, "正红"),
                    stamp(2, 1, "正红"),
                    stamp(1, 2, "正红"),
                    stamp(2, 2, "正红"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let outcome = canvas
            .outline_region("纯黑", Some(8), None, None, None, None, None)
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                // y=0
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                None,
                // y=1
                Some("H7"),
                Some("F2"),
                Some("F2"),
                Some("H7"),
                None,
                // y=2
                Some("H7"),
                Some("F2"),
                Some("F2"),
                Some("H7"),
                None,
                // y=3
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                None,
                // y=4
                None,
                None,
                None,
                None,
                None,
            ]
        );
        assert_eq!(outcome.written, 12);
    }

    /// #69 (T6): `background` names the "outside" target — a white canvas sends
    /// `H2`, and only the `H2` cells touching the subject are rewritten — while
    /// the optional region limits where cells may be rewritten. Neighbours are
    /// read from the whole pre-call grid, so a subject outside the region still
    /// rings the cells inside it.
    #[test]
    fn outline_takes_the_background_target_and_the_scan_region() {
        // White 5×5 canvas, subject at (2,2); scan only columns 0..=1. The
        // in-region cell (1,2) touches the out-of-region subject and becomes the
        // ring; (1,1) and (1,3) touch only white cells and stay white.
        let mut canvas = Canvas::new(5, 5, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(2, 2, "正红")], BrushSize::One)
            .unwrap();
        let outcome = canvas
            .outline_region("纯黑", None, Some("H2"), Some(0), Some(0), Some(1), Some(4))
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                // y=0
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                // y=1
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                // y=2
                Some("H2"),
                Some("H7"),
                Some("F2"),
                Some("H2"),
                Some("H2"),
                // y=3
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                // y=4
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
            ]
        );
        assert_eq!(outcome.written, 1);
    }

    /// #69 (T6): `color: "-"` clears the ring cells to empty (空格, never an H2
    /// bead), `color` and `background` resolving to one target rewrite nothing,
    /// and every zero-change outline records no undo step.
    #[test]
    fn outline_dash_clears_the_ring_and_zero_change_records_no_undo() {
        // White canvas + 2×2 subject: the eight `H2` ring cells become empty.
        let mut canvas = Canvas::new(5, 5, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    stamp(1, 1, "正红"),
                    stamp(2, 1, "正红"),
                    stamp(1, 2, "正红"),
                    stamp(2, 2, "正红"),
                ],
                BrushSize::One,
            )
            .unwrap();
        let before = canvas.undo_len();
        let outcome = canvas
            .outline_region("-", None, Some("H2"), None, None, None, None)
            .unwrap();
        assert_eq!(
            canvas.codes(),
            [
                // y=0: the ring cleared (1,0) and (2,0)
                Some("H2"),
                None,
                None,
                Some("H2"),
                Some("H2"),
                // y=1: (0,1) and (3,1) cleared, the subject stays
                None,
                Some("F2"),
                Some("F2"),
                None,
                Some("H2"),
                // y=2
                None,
                Some("F2"),
                Some("F2"),
                None,
                Some("H2"),
                // y=3: (1,3) and (2,3) cleared
                Some("H2"),
                None,
                None,
                Some("H2"),
                Some("H2"),
                // y=4
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
                Some("H2"),
            ]
        );
        assert_eq!(outcome.written, 8);
        assert_eq!(canvas.undo_len(), before + 1);

        // `color` and `background` resolving to one target rewrite nothing.
        let mut canvas = Canvas::new(5, 5, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(2, 2, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.codes();
        let undo = canvas.undo_len();
        let outcome = canvas
            .outline_region("H2", None, Some("H2"), None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 0);
        assert_eq!(canvas.codes(), before);
        assert_eq!(canvas.undo_len(), undo);

        // The default background is the empty cell: a canvas without empty cells
        // has no ring candidates at all.
        let outcome = canvas
            .outline_region("纯黑", None, None, None, None, None, None)
            .unwrap();
        assert_eq!(outcome.written, 0);
        assert_eq!(canvas.codes(), before);
        assert_eq!(canvas.undo_len(), undo);
    }

    /// #69 (T6): an illegal `connectivity`, a partial region, an endpoint
    /// outside the canvas and an unknown color (with its closest locked-palette
    /// candidates) each reject the whole call — the canvas and the undo history
    /// stay as they were.
    #[test]
    fn outline_rejects_illegal_connectivity_region_and_colors() {
        let mut canvas = Canvas::new_empty(4, 4, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        let before = canvas.codes();
        let undo = canvas.undo_len();

        for connectivity in [0, 1, 5, 7, 9] {
            let err = canvas
                .outline_region("纯黑", Some(connectivity), None, None, None, None, None)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("connectivity 只能是 4 或 8"),
                "{connectivity}: {err}"
            );
        }
        let err = canvas
            .outline_region("纯黑", None, None, Some(0), Some(0), None, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("必须 4 个全给或全省略"), "{err}");
        assert!(err.contains("扫描整张图纸"), "{err}");
        let err = canvas
            .outline_region("纯黑", None, None, Some(0), Some(0), Some(4), Some(0))
            .unwrap_err()
            .to_string();
        assert!(err.contains("坐标越界"), "{err}");
        for color in ["彩虹", "蓝"] {
            let err = canvas
                .outline_region(color, None, None, None, None, None, None)
                .unwrap_err()
                .to_string();
            assert!(err.contains("未知颜色"), "{color}: {err}");
            assert!(err.contains("最接近的候选"), "{color}: {err}");
        }
        let err = canvas
            .outline_region("纯黑", None, Some("彩虹"), None, None, None, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("未知颜色"), "{err}");
        assert!(err.contains("最接近的候选"), "{err}");

        assert_eq!(canvas.codes(), before);
        assert_eq!(canvas.undo_len(), undo);
    }

    /// #70 (T7): one `symmetry` scope mirrors every cell its children write —
    /// including a clear to 空格 and a repaint of the bead already there — onto
    /// the axis partner(s): `x` maps `(gx, gy)` to `(cx2 - gx, gy)`, `y` to
    /// `(gx, cy2 - gy)` and `both` to all four quadrant positions. Hand-derived
    /// rows on odd and even canvases, with the default centers and explicit
    /// half-integer ones alike.
    #[test]
    fn symmetry_mirrors_every_written_cell_on_each_axis() {
        // Odd 5×3: the default centers are (width-1)/2 = 2.0 (cx2 = 4) and
        // (height-1)/2 = 1.0 (cy2 = 2).
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑"), stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 4);
        // Hand-derived rows: `H7 · · · H7` / `· F2 · F2 ·` / `· · · · ·`.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
                None,
                Some("F2"),
                None,
                Some("F2"),
                None,
                None,
                None,
                None,
                None,
                None,
            ]
        );

        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry(" Y ", None, None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑"), stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 3);
        // Hand-derived rows: `H7 · · · ·` / `· F2 · · ·` / `H7 · · · ·` — the
        // bead on the horizontal axis line (1,1) is written once.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                None,
                None,
                None,
                Some("F2"),
                None,
                None,
                None,
                Some("H7"),
                None,
                None,
                None,
                None,
            ]
        );

        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("both", None, None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑"), stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 6);
        // Hand-derived rows: `H7 · · · H7` / `· F2 · F2 ·` / `H7 · · · H7`.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
                None,
                Some("F2"),
                None,
                Some("F2"),
                None,
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
            ]
        );

        // Even 4×2: the default centers are 1.5 (cx2 = 3) and 0.5 (cy2 = 1).
        let mut canvas = Canvas::new_empty(4, 2, palette::mard_221()).unwrap();
        canvas.begin_symmetry("BOTH", None, None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 4);
        // Hand-derived rows: `H7 · · H7` / `H7 · · H7`.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                Some("H7"),
                Some("H7"),
                None,
                None,
                Some("H7"),
            ]
        );

        // Explicit 1.5 center on the odd width: cx2 = 3, so (0, 0) lands on
        // (3, 0) instead of the default (4, 0).
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", Some(1.5), None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 2);
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                Some("H7"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ]
        );

        // A clear to 空格 mirrors like any other write.
        let mut canvas = Canvas::new(4, 1, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas.paint(&[stamp(0, 0, "-")], BrushSize::One).unwrap();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        // Hand-derived row: `· H2 H2 ·`.
        assert_eq!(canvas.codes(), [None, Some("H2"), Some("H2"), None]);
    }

    /// #70 (T7): the capture records every write, not only the ones that change
    /// a bead — repainting the bead already sitting in a cell still mirrors it —
    /// and a cell on the axis of symmetry is written exactly once.
    #[test]
    fn symmetry_records_same_value_writes_and_writes_the_axis_cell_once() {
        let mut canvas = Canvas::new_empty(4, 1, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        // The same bead again: no cell changes, yet the write still mirrors.
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 2);
        // Hand-derived row: `H7 · · H7`.
        assert_eq!(canvas.codes(), [Some("H7"), None, None, Some("H7")]);

        // On a 3×3 canvas both default axes run through (1, 1): one write, one
        // cell, no duplicates and no conflicting rewrites.
        let mut canvas = Canvas::new_empty(3, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("both", None, None).unwrap();
        canvas
            .paint(&[stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 1);
        assert_eq!(
            canvas.codes(),
            [None, None, None, None, Some("F2"), None, None, None, None]
        );
    }

    /// #54 review: one child can write both ends of the same symmetric orbit
    /// with different colors (two `pixels` landings, or one `grid` row). Every
    /// captured write replays its whole orbit — source cell included — so the
    /// last write wins on every cell of the orbit and the result stays
    /// symmetric instead of swapping the two colors across the axis.
    #[test]
    fn symmetry_replays_a_whole_orbit_so_one_child_stays_symmetric() {
        // axis=x, center 3.5 (cx2 = 7): the orbit of (3, 0) is {(3, 0), (4, 0)}.
        let mut canvas = Canvas::new_empty(8, 1, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", Some(3.5), None).unwrap();
        canvas
            .paint(&[stamp(3, 0, "正红"), stamp(4, 0, "湖蓝")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        // Hand-derived row: the left landing F2 then the right landing C4, so
        // the last write wins on both sides.
        assert_eq!(
            canvas.codes(),
            [None, None, None, Some("C4"), Some("C4"), None, None, None]
        );

        // The same through one `grid` child on the same orbit.
        let mut canvas = Canvas::new_empty(8, 1, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", Some(3.5), None).unwrap();
        canvas
            .paint_grid(
                3,
                0,
                &BTreeMap::from([
                    ("a".to_string(), "正红".to_string()),
                    ("b".to_string(), "湖蓝".to_string()),
                ]),
                &[String::from("ab")],
                1,
                false,
                false,
            )
            .unwrap();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        assert_eq!(
            canvas.codes(),
            [None, None, None, Some("C4"), Some("C4"), None, None, None]
        );

        // axis=both on a 6×6 canvas with centers 2.5 / 2.5 (cx2 = cy2 = 5):
        // (1, 1) and (4, 4) share the orbit {(1,1), (4,1), (1,4), (4,4)}, and
        // the second landing's color wins on all four cells.
        let mut canvas = Canvas::new_empty(6, 6, palette::mard_221()).unwrap();
        canvas.begin_symmetry("both", Some(2.5), Some(2.5)).unwrap();
        canvas
            .paint(&[stamp(1, 1, "正红"), stamp(4, 4, "湖蓝")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        let codes = canvas.codes();
        for (x, y) in [(1, 1), (4, 1), (1, 4), (4, 4)] {
            assert_eq!(
                codes[(y * 6 + x) as usize],
                Some("C4"),
                "orbit cell ({x}, {y})"
            );
        }
    }

    /// #54 review: an inner scope's orbit replay and the enclosing scope's
    /// mirror both keep one orbit symmetric when the child writes both of its
    /// ends — the inner last-write-wins picture is what the outer scope mirrors.
    #[test]
    fn symmetry_nested_scopes_keep_each_orbit_symmetric() {
        // Outer x center 3.5 (cx2 = 7), inner x center 1.5 (cx2 = 3). The child
        // writes (0, 0) F2 then (3, 0) C4; inner orbit {0, 3} ends C4, and the
        // outer mirror copies that to {7, 4}.
        let mut canvas = Canvas::new_empty(8, 1, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", Some(3.5), None).unwrap();
        canvas.begin_symmetry("x", Some(1.5), None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红"), stamp(3, 0, "湖蓝")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        let codes = canvas.codes();
        for x in [0, 3, 4, 7] {
            assert_eq!(codes[x as usize], Some("C4"), "cell {x}");
        }
        assert_eq!(codes[1], None);
        assert_eq!(codes[2], None);
        assert_eq!(codes[5], None);
        assert_eq!(codes[6], None);
    }

    /// #54 review: past twice the canvas area the capture log compacts to the
    /// last write of every cell. The replayed picture is unchanged — only the
    /// last value of (0, 0) can matter — so both orbit cells keep it.
    #[test]
    fn symmetry_compacts_a_long_capture_log_without_changing_the_picture() {
        // 4×4 = 16 cells, so the log compacts once it passes 32 entries.
        let mut canvas = Canvas::new_empty(4, 4, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        let mut updates = Vec::new();
        for index in 0..40 {
            let color = if index % 2 == 0 { "正红" } else { "湖蓝" };
            updates.push(stamp(0, 0, color));
        }
        canvas.paint(&updates, BrushSize::One).unwrap();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        let codes = canvas.codes();
        // The last update is C4 and the default center 1.5 maps 0 to 3.
        assert_eq!(codes[0], Some("C4"));
        assert_eq!(codes[3], Some("C4"));
    }

    /// #54 review: compaction drops every write except the last one per cell,
    /// and the surviving writes keep their relative order so last-write-wins is
    /// unchanged.
    #[test]
    fn symmetry_compaction_keeps_the_last_write_of_each_cell_in_order() {
        let red = cell_from_idx(1);
        let blue = cell_from_idx(2);
        let mut writes = vec![
            (0, 0, red),
            (1, 0, blue),
            (0, 0, blue),
            (2, 0, red),
            (1, 0, red),
            (2, 0, blue),
        ];
        compact_symmetry_writes(&mut writes);
        assert_eq!(writes, vec![(0, 0, blue), (1, 0, red), (2, 0, blue)]);
    }

    /// #70 (T7): `grid` and `sprite` inherit the symmetric semantics without
    /// any per-primitive work: every mark the child matrix writes (and its
    /// mirror) lands, `.` skips never write and therefore never mirror.
    #[test]
    fn symmetry_mirrors_grid_and_sprite_writes() {
        let sprites = BTreeMap::from([("点".to_string(), sprite_def(&[("a", "纯黑")], &["a"]))]);
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas
            .paint_grid(
                0,
                0,
                &BTreeMap::from([("a".to_string(), "正红".to_string())]),
                &[String::from("a.")],
                1,
                false,
                false,
            )
            .unwrap();
        canvas.sync_symmetry();
        canvas
            .paint_sprite(&sprites, "点", 0, 1, 1, 0, false, false, &BTreeMap::new())
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 4);
        // Hand-derived rows: `F2 · · · F2` / `H7 · · · H7` / `· · · · ·`.
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                None,
                None,
                None,
                Some("F2"),
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
                None,
                None,
                None,
                None,
                None,
            ]
        );
    }

    /// #70 (T7): `polygon`, `rounded_rect` and `curve` closed fill inherit the
    /// symmetric semantics too. The polygon and the radius-0 rounded rect carry
    /// hand-derived footprints; the curve fill is checked against the spec rule
    /// "the scope writes the child's footprint plus its mirror" using a second
    /// run of the same child outside the scope as the reference footprint and
    /// the hand-computed `cx2 - gx` mapping for the mirror half.
    #[test]
    fn symmetry_mirrors_polygon_rounded_rect_and_curve_fill_writes() {
        // polygon: even-odd cell-center fill of the square (0,0)-(2,2) covers
        // exactly the 2×2 cells (0..1, 0..1); the mirror lands at x 3..4.
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas
            .paint_polygon(
                &[(0, 0), (2, 0), (2, 2), (0, 2)],
                "正红",
                true,
                BrushSize::One,
            )
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 8);
        // Hand-derived rows: `F2 F2 · F2 F2` / `F2 F2 · F2 F2` / `· · · · ·`.
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("F2"),
                None,
                Some("F2"),
                Some("F2"),
                Some("F2"),
                Some("F2"),
                None,
                Some("F2"),
                Some("F2"),
                None,
                None,
                None,
                None,
                None,
            ]
        );

        // rounded_rect with radius 0 paints the plain filled rect cell for cell.
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas
            .paint_rounded_rect(0, 0, 1, 1, 0, "纯黑", true, BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 8);
        // Hand-derived rows: `H7 H7 · H7 H7` / `H7 H7 · H7 H7` / `· · · · ·`.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                Some("H7"),
                None,
                Some("H7"),
                Some("H7"),
                Some("H7"),
                Some("H7"),
                None,
                Some("H7"),
                Some("H7"),
                None,
                None,
                None,
                None,
                None,
            ]
        );

        // curve closed fill: the scope's result must be exactly the child's own
        // footprint plus its hand-computed x-mirror at cx2 = 4.
        let points = [(0, 0), (3, 1), (0, 2)];
        let mut reference = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        reference
            .paint_curve_fill(&points, "明黄", BrushSize::One)
            .unwrap();
        let footprint: Vec<(i32, i32)> = reference
            .codes()
            .iter()
            .enumerate()
            .filter(|(_, code)| code.is_some())
            .map(|(index, _)| ((index % 5) as i32, (index / 5) as i32))
            .collect();
        assert!(!footprint.is_empty(), "the reference fill must cover cells");

        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas
            .paint_curve_fill(&points, "明黄", BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        canvas.end_symmetry();
        let codes = canvas.codes();
        for y in 0..3 {
            for x in 0..5 {
                let mirrored = footprint
                    .iter()
                    .any(|&(fx, fy)| (fx, fy) == (x, y) || (4 - fx, fy) == (x, y));
                assert_eq!(
                    codes[(y * 5 + x) as usize],
                    if mirrored { Some("A4") } else { None },
                    "cell ({x}, {y}) of the symmetric curve fill"
                );
            }
        }
    }

    /// #70 (T7): `mirror` and `outline` compose with the scope like every other
    /// child — the outline even sees the synced symmetric subject of the
    /// earlier children, because the scope syncs after each child.
    #[test]
    fn symmetry_mirrors_mirror_and_outline_writes() {
        // `mirror` copies (0, 0) to (3, 0) at center 1.5; the scope mirrors
        // that write back to (1, 0).
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        canvas
            .mirror_region(
                "horizontal",
                Some(0),
                Some(0),
                Some(0),
                Some(0),
                Some(1.5),
                true,
            )
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 4);
        // Hand-derived rows: `F2 F2 · F2 F2` / `· · · · ·` / `· · · · ·`.
        assert_eq!(
            canvas.codes(),
            [
                Some("F2"),
                Some("F2"),
                None,
                Some("F2"),
                Some("F2"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ]
        );

        // The outline runs after the grid child synced, so it rings the whole
        // symmetric subject and its own ring cells mirror onto themselves.
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas
            .paint_grid(
                0,
                1,
                &BTreeMap::from([("a".to_string(), "正红".to_string())]),
                &[String::from("a")],
                1,
                false,
                false,
            )
            .unwrap();
        canvas.sync_symmetry();
        canvas
            .outline_region("纯黑", None, None, None, None, None, None)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 8);
        // Hand-derived rows: `H7 · · · H7` / `F2 H7 · H7 F2` / `H7 · · · H7` —
        // the two beads stay red and each ring cell sits on a bead's outer
        // neighbour.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
                Some("F2"),
                Some("H7"),
                None,
                Some("H7"),
                Some("F2"),
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
            ]
        );
    }

    /// #70 (T7): nested scopes compose their mirror maps — an inner `y` scope's
    /// mirror writes are themselves mirrored by the outer `x` scope, so one
    /// bead lands in all four quadrants.
    #[test]
    fn symmetry_scopes_nest_and_compose_their_mirror_maps() {
        let mut canvas = Canvas::new_empty(5, 3, palette::mard_221()).unwrap();
        canvas.begin_symmetry("x", None, None).unwrap();
        canvas.begin_symmetry("y", None, None).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 2);
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 4);
        // Hand-derived rows: `H7 · · · H7` / `· · · · ·` / `H7 · · · H7`.
        assert_eq!(
            canvas.codes(),
            [
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
                None,
                None,
                None,
                None,
                None,
                Some("H7"),
                None,
                None,
                None,
                Some("H7"),
            ]
        );
    }

    /// #70 (T7): an illegal axis or center rejects the scope before a single
    /// write can be captured — the canvas stays untouched and later writes are
    /// not mirrored by a half-open scope.
    #[test]
    fn symmetry_rejects_illegal_axes_and_centers() {
        let mut canvas = Canvas::new_empty(4, 3, palette::mard_221()).unwrap();
        canvas
            .paint(&[stamp(0, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let before = canvas.codes();

        for axis in ["z", "", "horizontal", "xx"] {
            let err = canvas
                .begin_symmetry(axis, None, None)
                .unwrap_err()
                .to_string();
            assert!(err.contains("axis 只能是 x、y 或 both"), "{axis}: {err}");
        }
        let err = canvas
            .begin_symmetry("x", Some(0.25), None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("center_x 必须是有限数值且为 0.5 的整数倍"),
            "{err}"
        );
        let err = canvas
            .begin_symmetry("y", None, Some(f64::NAN))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("center_y 必须是有限数值且为 0.5 的整数倍"),
            "{err}"
        );
        let err = canvas
            .begin_symmetry("x", Some(3.5), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("center_x 超出画布范围"), "{err}");
        assert!(err.contains("0.0..=3"), "{err}");
        let err = canvas
            .begin_symmetry("x", None, Some(-0.5))
            .unwrap_err()
            .to_string();
        assert!(err.contains("center_y 超出画布范围"), "{err}");

        // A rejected scope leaves nothing open: the next write is not mirrored.
        canvas
            .paint(&[stamp(1, 1, "正红")], BrushSize::One)
            .unwrap();
        canvas.sync_symmetry();
        assert_eq!(canvas.end_symmetry(), 0);
        let mut expected = before.to_vec();
        expected[5] = Some("F2");
        assert_eq!(canvas.codes(), expected);
    }

    /// #78 (T1): a canvas cell's stable identity is the `(pack_id, color_idx)`
    /// pair — the locked pack's `pack_id` with the cell's frozen `color_idx`,
    /// [`BeadId::EMPTY`] for 空格 — never a slot of some single table.
    /// `雪白 H2` stores `(1, 185)` on the canvas and on the export frame.
    #[test]
    fn canvas_cells_carry_the_stable_pack_identity() {
        let mut canvas = Canvas::new_empty(2, 1, palette::mard_221()).unwrap();
        assert_eq!(canvas.bead_at(0), Some(BeadId::EMPTY));
        canvas
            .paint(&[stamp(0, 0, "雪白"), stamp(1, 0, "-")], BrushSize::One)
            .unwrap();
        let white = BeadId {
            pack_id: 1,
            color_idx: 185,
        };
        assert_eq!(canvas.bead_at(0), Some(white));
        assert_eq!(canvas.bead_at(1), Some(BeadId::EMPTY));
        assert_eq!(canvas.bead_at(2), None, "outside the grid");
        assert_eq!(canvas.frame().bead_at(0), Some(white));
    }
}
