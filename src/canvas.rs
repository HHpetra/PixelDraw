use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU8;

use image::{ImageBuffer, Rgba, imageops::FilterType};

use crate::export::encode_rgba_png;
use crate::palette::{self, BeadId, Color, PalettePack};
use crate::shapes;

pub const MAX_SIZE: u32 = 128;
pub const SCALE: u32 = 8;
/// Target maximum long side (in pixels) for dynamically upscaled `save_image`
/// pixel-art PNG exports (`output = pixel | both | all`).
pub const EXPORT_TARGET_LONG_SIDE: u32 = 1024;
/// Maximum integer nearest-neighbor scale for exported pixel-art PNGs so small
/// canvases (e.g. `4×4`, `16×16`) do not inflate into giant flat blocks.
pub const MAX_EXPORT_SCALE: u32 = 32;

/// Compute the dynamic integer nearest-neighbor scale for an exported pixel-art
/// PNG. Targets a long side at most [`EXPORT_TARGET_LONG_SIDE`] (1024 px) and
/// clamps to `SCALE..=MAX_EXPORT_SCALE` (`8..=32`).
pub fn export_pixel_scale(width: u32, height: u32) -> u32 {
    let long = width.max(height).max(1);
    (EXPORT_TARGET_LONG_SIDE / long).clamp(SCALE, MAX_EXPORT_SCALE)
}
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
/// Result of one region-moving op ([`Canvas::copy_region`] /
/// [`Canvas::mirror_region`]): how many cells changed and whether the
/// destination rectangle missed the canvas entirely — the batch's
/// non-blocking warning trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClippedOutcome {
    /// Cells whose bead code changed.
    pub written: usize,
    /// True when the destination rectangle missed the canvas entirely: nothing
    /// is written, and the batch reports a non-blocking warning.
    pub dest_clipped_empty: bool,
}

/// Maximum number of undo snapshots kept per canvas.
///
/// A one-way history for accidental strokes in one conversation round: pushing
/// past the cap evicts the oldest step from the front.
pub const MAX_UNDO: usize = 16;

/// Result of [`Canvas::paint_grid`] and [`Canvas::paint_sprite`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridOutcome {
    /// Distinct canvas cells written; blocks clipped away are not counted.
    pub written: usize,
    /// Non-skip marks the matrix asked for (the `.` skips excluded), before
    /// clipping. Zero means the matrix asked for nothing at all.
    pub requested: usize,
}

/// Read-only whole-canvas report: size, locked pack, remaining undo steps,
/// used colors, total beads (empty cells excluded) and per-code counts in
/// locked-palette order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasSummary {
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
    #[cfg(test)]
    pub fn bead_at(&self, index: usize) -> Option<BeadId> {
        self.cells.get(index).copied().map(|cell| {
            self.pack
                .bead_id(cell.map_or(0, |color_idx| color_idx.get()))
        })
    }

    /// Every cell's stable bead identity in row-major order — exactly the
    /// `canvas_sha256` preimage and the `.bfp` cell matrix.
    pub fn bead_cells(&self) -> Vec<BeadId> {
        self.cells
            .iter()
            .map(|&cell| {
                self.pack
                    .bead_id(cell.map_or(0, |color_idx| color_idx.get()))
            })
            .collect()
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

    /// Dynamic integer scale used when exporting this frame as a pixel-art PNG.
    pub fn export_scale(&self) -> u32 {
        export_pixel_scale(self.width, self.height)
    }

    /// Render this frame at [`SCALE`] (8x) with nearest-neighbor scaling for
    /// lightweight in-context MCP previews.
    ///
    /// Empty cells become transparent pixels; beads become opaque.
    pub fn encode_png_8x(&self) -> Result<Vec<u8>, png::EncodingError> {
        self.encode_png_scaled(SCALE)
    }

    /// Render this frame at its dynamic export scale ([`Self::export_scale`])
    /// with nearest-neighbor scaling for `save_image` disk PNG exports.
    ///
    /// Empty cells become transparent pixels; beads become opaque.
    pub fn encode_png_export(&self) -> Result<Vec<u8>, png::EncodingError> {
        self.encode_png_scaled(self.export_scale())
    }

    fn encode_png_scaled(&self, scale: u32) -> Result<Vec<u8>, png::EncodingError> {
        debug_assert!(scale >= 1);
        let img = ImageBuffer::from_fn(self.width, self.height, |x, y| {
            let index = (y * self.width + x) as usize;
            match self.rgb_at(index) {
                Some([r, g, b]) => Rgba([r, g, b, 255]),
                None => Rgba([0, 0, 0, 0]),
            }
        });
        let scaled = image::imageops::resize(
            &img,
            self.width * scale,
            self.height * scale,
            FilterType::Nearest,
        );
        encode_rgba_png(&scaled)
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
    /// New canvas whose every initial cell holds `fill`.
    fn with_fill(
        width: u32,
        height: u32,
        pack: &'static PalettePack,
        fill: Cell,
    ) -> Result<Self, CanvasError> {
        let len = cell_count(width, height)?;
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

    pub fn new(width: u32, height: u32, pack: &'static PalettePack) -> Result<Self, CanvasError> {
        Self::with_fill(width, height, pack, white_cell(pack))
    }

    pub fn new_empty(
        width: u32,
        height: u32,
        pack: &'static PalettePack,
    ) -> Result<Self, CanvasError> {
        Self::with_fill(width, height, pack, None)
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
        cell_count(width, height)?;
        let (color_idx, _) = pack
            .resolve(color)
            .ok_or_else(|| CanvasError::UnknownColor {
                color: color.to_string(),
                pack,
            })?;
        Self::with_fill(width, height, pack, cell_from_idx(color_idx))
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
    #[cfg(test)]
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
    /// it. The history is one-directional: a new step simply extends it, and
    /// pushing past [`MAX_UNDO`] evicts the oldest step.
    ///
    /// [`Canvas::end_batch`]: Self::end_batch
    fn push_undo_step(&mut self, snapshot: Snapshot) {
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

    /// Read-only whole-canvas report.
    ///
    /// Nothing is written: cells and the undo history are untouched, so the
    /// call is safe to repeat at any time. Covers size, locked color-card pack,
    /// remaining undo steps, used colors, total beads (empty cells excluded)
    /// and per-code counts in locked-palette order.
    pub fn summary(&self) -> CanvasSummary {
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
        CanvasSummary {
            width: self.width,
            height: self.height,
            pack: self.pack,
            undo_steps: self.undo.len(),
            used_colors: counts.len(),
            total_beads,
            counts,
        }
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
    /// [`Self::stamp_points`]; [`Self::flood_fill`],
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
    /// A positive radius cuts each corner with the Zingl pixel circle of
    /// diameter `min(2 * radius + 1, min(w, h))` (shared with
    /// [`Self::paint_circle`]), so `radius == 1` trims 1 cell off corners of
    /// boxes `>= 3×3`, full-radius squares match [`Self::paint_circle`], the
    /// fill is strictly symmetric left-right and up-down, and `fill: false`
    /// takes that fill's 1-cell outline (see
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

    /// Triangle over three bounded signed vertices `(x0, y0)`, `(x1, y1)`,
    /// `(x2, y2)`. Non-collinear triangles use exact integer cell-center
    /// rational edge intersections with minimal symmetric diagonal-gap bridging;
    /// collinear triangles emit the three uniform-run symmetric edges.
    /// `fill: false` takes the 1-cell outline of that fill (see
    /// [`shapes::triangle_fill_points_clipped`] /
    /// [`shapes::triangle_stroke_points_clipped`]).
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
            shapes::triangle_fill_points_clipped(x0, y0, x1, y1, x2, y2, self.fill_clip())
        } else {
            shapes::triangle_stroke_points_clipped(x0, y0, x1, y1, x2, y2, self.stroke_clip(brush))
        };
        let brush = if fill { BrushSize::One } else { brush };
        Ok(self.stamp_points(&points, cell, brush.size()))
    }

    /// Arbitrary polygon over `points`, closed from the last vertex back to the
    /// first. `fill: true` stamps the boundary-inclusive integer cell-center
    /// even-odd fill, `fill: false` the closed vertex-to-vertex uniform-run
    /// symmetric line stroke (see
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

    /// Pixel circle anchored at the top-left `(x, y)` of a `diameter`×`diameter`
    /// box, rasterized with Alois Zingl's bounding-box integer midpoint
    /// algorithm. `diameter` must be >= 1; values above [`MAX_AXIS`] are clamped.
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

    /// Pixel ellipse anchored at the top-left `(x, y)` of a `width`×`height`
    /// box, rasterized with Alois Zingl's canonicalized bounding-box integer
    /// midpoint algorithm (exact transpose symmetry, zero L-corners). `width`
    /// and `height` must be >= 1; values above [`MAX_AXIS`] are clamped.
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

    /// Apex-anchored pixel diamond in the top-left anchored `width`×`height`
    /// bounding box.
    ///
    /// Odd dimensions get sharp 1-cell apexes and even dimensions get clean
    /// 2-cell apexes; every diamond touches all four edges of its bounding box
    /// and is strictly symmetric left/right, up/down, and under transpose.
    /// `fill: false` takes that fill's 1-cell outline. `width` and `height`
    /// must be >= 1; values above [`MAX_AXIS`] are clamped. The anchor may sit
    /// off the canvas: the footprint is clipped at every edge.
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

    /// Pixel-perfect smooth curve through waypoints (L-corner pruned and
    /// direction-independent): 2 points draw a line, 3 points a quadratic
    /// Bezier, 4 points a cubic Bezier, and 5+ points a centripetal Catmull-Rom
    /// spline (`alpha = 0.5`) through every waypoint.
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
    /// [`Self::paint_polygon`] — the boundary-inclusive integer cell-center
    /// even-odd fill of the sampled loop plus every cell of the closed sampled
    /// outline (the polyline cells and the closing edge's [`shapes::line_points`]
    /// cells), so a thin petal or tip never drops out.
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
    ) -> Result<usize, CanvasError> {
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
        let (sx0, sy0, sx1, sy1) = self.resolve_optional_region(
            x0,
            y0,
            x1,
            y1,
            (0, 0, self.width - 1, self.height - 1),
            "替换整张图纸",
        )?;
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
            return Ok(0);
        }
        let written = matches.len();
        let snapshot = self.undo_snapshot();
        for (index, target) in matches {
            self.write_cell(index, target);
        }
        self.commit_undo(snapshot);
        Ok(written)
    }

    /// Copy the inclusive source rectangle onto a new position.
    ///
    /// Pass exactly one address pair: relative `(dx, dy)`, or absolute
    /// destination top-left `(tx, ty)`. A source endpoint outside the canvas is
    /// rejected and the canvas is left unchanged. The destination rectangle may
    /// overhang the canvas and clips to it; one that clips down to zero cells
    /// writes nothing and reports [`ClippedOutcome::dest_clipped_empty`]. The
    /// source stays. `skip_empty` decides what the source's empty cells (空格)
    /// do at the destination: `false` covers the destination block cell for
    /// cell (empty cells included), `true` overlays only beads and leaves the
    /// destination cells under source empty cells untouched. When the copy
    /// would not change any cell — a `(0, 0)` offset, a uniform block copied
    /// onto matching beads — nothing is written and no undo step is recorded.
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
    ) -> Result<ClippedOutcome, CanvasError> {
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
        let (sx0, sy0, sx1, sy1) = (left as u32, top as u32, right as u32, bottom as u32);
        let w = sx1 - sx0 + 1;
        let h = sy1 - sy0 + 1;
        let (origin_x, origin_y) = match address {
            RegionAddress::Delta(dx, dy) => (
                i64::from(left) + i64::from(dx),
                i64::from(top) + i64::from(dy),
            ),
            RegionAddress::Origin(tx, ty) => (i64::from(tx), i64::from(ty)),
        };
        // The destination rectangle may overhang the canvas and clips to it.
        let clip_x0 = origin_x.max(0);
        let clip_y0 = origin_y.max(0);
        let clip_x1 = origin_x
            .saturating_add(i64::from(w))
            .min(i64::from(self.width));
        let clip_y1 = origin_y
            .saturating_add(i64::from(h))
            .min(i64::from(self.height));
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return Ok(ClippedOutcome {
                written: 0,
                dest_clipped_empty: true,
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
        let written = blit_region(
            &mut next,
            &self.cells,
            self.width,
            self.height,
            &buffer,
            &place,
            skip_empty,
        );
        if written == 0 {
            return Ok(ClippedOutcome {
                written,
                dest_clipped_empty: false,
            });
        }
        let snapshot = self.undo_snapshot();
        // The whole grid changes at once: copy the planned cells over instead of
        // resolving bead codes back into colors cell by cell.
        self.capture_grid_diff(&next);
        self.cells = next;
        self.commit_undo(snapshot);
        self.batch_wrote = true;
        Ok(ClippedOutcome {
            written,
            dest_clipped_empty: false,
        })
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
    /// canvas entirely reports [`ClippedOutcome::dest_clipped_empty`]; a mirror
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
    ) -> Result<ClippedOutcome, CanvasError> {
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
        let range_prefix = if horizontal {
            "axis 为 horizontal 时 center 必须在 "
        } else {
            "axis 为 vertical 时 center 必须在 "
        };
        let (center, center2) =
            Self::parse_half_step_center(center, extent, "center", range_prefix)?;
        let center2 = i64::from(center2);
        let floor_center = center.floor() as u32;
        let default_region = if horizontal {
            (0, 0, floor_center, self.height - 1)
        } else {
            (0, 0, self.width - 1, floor_center)
        };
        let (sx0, sy0, sx1, sy1) = self.resolve_optional_region(
            x0,
            y0,
            x1,
            y1,
            default_region,
            "horizontal 取 sx <= floor(center) 的左半画布为源、vertical 取 sy <= floor(center) 的上半画布为源",
        )?;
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
        let mut next = self.cells.clone();
        let mut written = 0;
        for (index, source) in writes {
            next[index] = source;
            if next[index] != self.cells[index] {
                written += 1;
            }
        }
        let outcome = ClippedOutcome {
            written,
            dest_clipped_empty,
        };
        if written == 0 {
            // The result matches the pre-call grid cell for cell: nothing is
            // written and no undo step is recorded.
            return Ok(outcome);
        }
        let snapshot = self.undo_snapshot();
        self.capture_grid_diff(&next);
        self.cells = next;
        self.commit_undo(snapshot);
        self.batch_wrote = true;
        Ok(outcome)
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
    ) -> Result<usize, CanvasError> {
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
        let (sx0, sy0, sx1, sy1) = self.resolve_optional_region(
            x0,
            y0,
            x1,
            y1,
            (0, 0, self.width - 1, self.height - 1),
            "扫描整张图纸",
        )?;
        // `color` and `background` resolving to one target cannot rewrite a
        // single cell — report the quiet zero-change outcome right away.
        if target == backdrop {
            return Ok(0);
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
            return Ok(0);
        }
        let written = ring.len();
        let snapshot = self.undo_snapshot();
        for index in ring {
            self.write_cell(index, target);
        }
        self.commit_undo(snapshot);
        Ok(written)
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
        let (_, cx2) =
            Self::parse_half_step_center(center_x, self.width - 1, "center_x", "必须在 ")?;
        let (_, cy2) =
            Self::parse_half_step_center(center_y, self.height - 1, "center_y", "必须在 ")?;
        self.symmetry.push(SymmetryFrame {
            axis,
            cx2,
            cy2,
            writes: Vec::new(),
            touched: BTreeSet::new(),
        });
        Ok(())
    }

    /// One doubled axis position of a `symmetry` scope or a `mirror` center: a
    /// finite multiple of `0.5` (`15.0`, `15.5`) inside `0.0..=extent`,
    /// defaulting to the geometric center. `range_prefix` opens the
    /// out-of-range sentence so each op keeps its own published wording.
    fn parse_half_step_center(
        center: Option<f64>,
        extent: u32,
        name: &str,
        range_prefix: &str,
    ) -> Result<(f64, i32), CanvasError> {
        let center = center.unwrap_or(f64::from(extent) / 2.0);
        // A legal center is a finite multiple of 0.5, so its doubled value is
        // an integer.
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
                    "{name} 超出画布范围：{range_prefix}0.0..={extent} 之间，当前为 {center}。"
                ),
            });
        }
        Ok((center, doubled.round() as i32))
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

    /// Resolve the optional `x0/y0/x1/y1` region: all four given (normalized
    /// like the transplant tools) or all omitted (`default`). A partial set is
    /// rejected with `omitted` naming what omission means for this op.
    #[allow(clippy::too_many_arguments)] // Coordinates mirror the drawing tool parameters.
    fn resolve_optional_region(
        &self,
        x0: Option<u32>,
        y0: Option<u32>,
        x1: Option<u32>,
        y1: Option<u32>,
        default: (u32, u32, u32, u32),
        omitted: &str,
    ) -> Result<(u32, u32, u32, u32), CanvasError> {
        match (x0, y0, x1, y1) {
            (None, None, None, None) => Ok(default),
            (Some(x0), Some(y0), Some(x1), Some(y1)) => {
                self.require_point(x0, y0)?;
                self.require_point(x1, y1)?;
                let (left, top, right, bottom) =
                    shapes::rect_bounds(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
                Ok((left as u32, top as u32, right as u32, bottom as u32))
            }
            _ => Err(CanvasError::InvalidOp {
                message: format!(
                    "区域坐标 x0/y0/x1/y1 必须 4 个全给或全省略，省略时{omitted}；当前只给了一部分。"
                ),
            }),
        }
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
    use crate::palette;

    fn pack() -> &'static PalettePack {
        palette::mard_221()
    }

    fn canvas(width: u32, height: u32) -> Canvas {
        Canvas::new(width, height, pack()).unwrap()
    }

    fn empty(width: u32, height: u32) -> Canvas {
        Canvas::new_empty(width, height, pack()).unwrap()
    }

    fn stamp(x: i32, y: i32, color: &str) -> PixelUpdate {
        PixelUpdate {
            x,
            y,
            color: color.into(),
        }
    }

    fn codes(canvas: &Canvas) -> Vec<Option<&'static str>> {
        canvas.codes()
    }

    fn color_cells(canvas: &Canvas, code: &str) -> Vec<(u32, u32)> {
        codes(canvas)
            .iter()
            .enumerate()
            .filter(|(_, cell)| **cell == Some(code))
            .map(|(index, _)| {
                (
                    (index as u32) % canvas.width(),
                    (index as u32) / canvas.width(),
                )
            })
            .collect()
    }

    fn grid_legend(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn sprite_def(legend: &[(&str, &str)], rows: &[&str]) -> shapes::SpriteDef {
        shapes::SpriteDef {
            legend: grid_legend(legend),
            rows: rows.iter().map(|row| (*row).to_string()).collect(),
        }
    }

    #[test]
    fn new_canvas_variants_and_validation() {
        let white = canvas(3, 2);
        assert_eq!((white.width(), white.height()), (3, 2));
        assert_eq!(white.pack().name, "mard-221");
        assert!(codes(&white).iter().all(|code| *code == Some("H2")));

        let blank = empty(2, 2);
        assert!(codes(&blank).iter().all(Option::is_none));

        let colored = Canvas::new_with_color(2, 2, pack(), "正红").unwrap();
        assert!(codes(&colored).iter().all(|code| *code == Some("F2")));

        for (width, height) in [(0, 1), (1, 0), (129, 1), (1, 129)] {
            assert!(matches!(
                Canvas::new(width, height, pack()),
                Err(CanvasError::InvalidSize { .. })
            ));
        }
        assert!(matches!(
            Canvas::new_with_color(0, 1, pack(), "正红"),
            Err(CanvasError::InvalidSize { .. })
        ));
        let unknown = Canvas::new_with_color(1, 1, pack(), "彩虹").unwrap_err();
        assert!(unknown.to_string().contains("未知颜色"));
    }

    #[test]
    fn cell_identity_and_frame_snapshot() {
        let mut c = empty(2, 1);
        c.paint(&[stamp(0, 0, "H2")], BrushSize::One).unwrap();
        assert_eq!(c.code_at(0), Some("H2"));
        assert_eq!(c.rgb_at(0), Some([0xFE, 0xFF, 0xFF]));
        assert_eq!(c.code_at(1), None);
        assert_eq!(c.rgb_at(1), None);
        assert_eq!(
            c.bead_at(0),
            Some(BeadId {
                pack_id: 1,
                color_idx: 185
            })
        );
        assert_eq!(c.bead_at(1), Some(BeadId::EMPTY));

        let frame = c.frame();
        assert_eq!(frame.bead_cells().len(), 2);
        assert_eq!(frame.bead_at(1), Some(BeadId::EMPTY));
        assert_eq!(frame.code_at(0), Some("H2"));
        // The frame carries no undo history: drawing on the canvas afterwards
        // does not change it.
        c.paint(&[stamp(1, 0, "正红")], BrushSize::One).unwrap();
        assert_eq!(frame.code_at(1), None);
        assert!(frame.encode_png_8x().unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn paint_pixels_brushes_clip_and_dash() {
        let mut c = canvas(4, 4);
        assert_eq!(c.paint(&[stamp(1, 1, "正红")], BrushSize::One).unwrap(), 1);
        assert_eq!(color_cells(&c, "F2"), vec![(1, 1)]);
        assert_eq!(c.undo_len(), 1);

        assert_eq!(c.paint(&[stamp(1, 1, "正红")], BrushSize::One).unwrap(), 1);
        assert_eq!(c.undo_len(), 2, "same-color repaint still records a step");

        let mut thick = canvas(6, 6);
        thick.paint(&[stamp(1, 1, "正红")], BrushSize::Two).unwrap();
        assert_eq!(
            color_cells(&thick, "F2"),
            vec![(1, 1), (2, 1), (1, 2), (2, 2)]
        );

        let mut clipped = canvas(3, 3);
        clipped
            .paint(&[stamp(2, 2, "正红")], BrushSize::Eight)
            .unwrap();
        assert_eq!(color_cells(&clipped, "F2"), vec![(2, 2)]);

        let mut cleared = canvas(2, 2);
        cleared.paint(&[stamp(0, 0, "-")], BrushSize::One).unwrap();
        assert_eq!(cleared.code_at(0), None);

        assert!(matches!(
            c.paint(&[stamp(3, 0, "正红")], BrushSize::One),
            Ok(1)
        ));
        assert!(matches!(
            Canvas::new(1, 1, pack())
                .unwrap()
                .paint(&[stamp(0, 0, "正红")], BrushSize::Four)
                .unwrap(),
            1
        ));
        for (x, y) in [(COORD_MIN - 1, 0), (0, COORD_MAX + 1)] {
            let mut c = canvas(3, 3);
            assert!(matches!(
                c.paint(&[stamp(x, y, "正红")], BrushSize::One),
                Err(CanvasError::CoordinateOutOfRange { .. })
            ));
            assert_eq!(c.undo_len(), 0, "rejection must not touch the canvas");
        }
    }

    #[test]
    fn geometry_contracts_and_dash() {
        let mut c = canvas(8, 8);
        assert!(c.paint_line(0, 0, 7, 7, "正红", BrushSize::One).unwrap() > 0);
        assert_eq!(c.undo_len(), 1);

        let mut filled = canvas(8, 8);
        assert_eq!(
            filled
                .paint_rect(1, 1, 5, 4, "正红", true, BrushSize::One)
                .unwrap(),
            20
        );
        let mut stroked = canvas(8, 8);
        assert_eq!(
            stroked
                .paint_rect(1, 1, 5, 4, "正红", false, BrushSize::One)
                .unwrap(),
            14
        );
        let mut triangle = canvas(10, 10);
        assert!(
            triangle
                .paint_triangle(0, 0, 8, 0, 4, 8, "正红", true, BrushSize::One)
                .unwrap()
                > 0
        );
        let mut circle = canvas(9, 9);
        circle
            .paint_circle(0, 0, 1, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(color_cells(&circle, "F2"), vec![(0, 0)]);
        let mut ellipse = canvas(9, 9);
        ellipse
            .paint_ellipse(0, 0, 5, 5, "正红", true, BrushSize::One)
            .unwrap();
        let mut circle5 = canvas(9, 9);
        circle5
            .paint_circle(0, 0, 5, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(codes(&ellipse), codes(&circle5));

        let mut diamond = canvas(9, 9);
        diamond
            .paint_diamond(1, 1, 3, 3, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(color_cells(&diamond, "F2").len(), 5);

        let mut polygon = canvas(9, 9);
        let vertices = [(1, 1), (5, 1), (5, 4), (1, 4)];
        polygon
            .paint_polygon(&vertices, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(
            color_cells(&polygon, "F2").len(),
            shapes::polygon_fill_points(&vertices).len()
        );

        let mut rounded = canvas(10, 10);
        rounded
            .paint_rounded_rect(1, 1, 8, 8, 0, "正红", true, BrushSize::One)
            .unwrap();
        let mut plain = canvas(10, 10);
        plain
            .paint_rect(1, 1, 8, 8, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(codes(&rounded), codes(&plain));
        let mut round2 = canvas(10, 10);
        round2
            .paint_rounded_rect(1, 1, 8, 8, 2, "正红", true, BrushSize::One)
            .unwrap();
        assert_ne!(codes(&round2), codes(&plain));

        let mut curve = canvas(8, 8);
        curve
            .paint_curve(&[(0, 0), (7, 7)], "正红", BrushSize::One)
            .unwrap();
        let mut line = canvas(8, 8);
        line.paint_line(0, 0, 7, 7, "正红", BrushSize::One).unwrap();
        assert_eq!(codes(&curve), codes(&line));
        let mut curve_fill = canvas(12, 12);
        curve_fill
            .paint_curve_fill(&[(1, 1), (10, 1), (10, 10), (1, 10)], "正红")
            .unwrap();
        assert!(!color_cells(&curve_fill, "F2").is_empty());

        // `-` clears exactly the cells the bead painted.
        let mut hollow = canvas(8, 8);
        hollow
            .paint_circle(1, 1, 5, "正红", true, BrushSize::One)
            .unwrap();
        let painted = color_cells(&hollow, "F2");
        hollow
            .paint_circle(1, 1, 5, "-", true, BrushSize::One)
            .unwrap();
        assert!(
            painted
                .iter()
                .all(|&(x, y)| hollow.code_at((y * 8 + x) as usize).is_none())
        );
        assert_eq!(hollow.undo_len(), 2);
    }

    #[test]
    fn geometry_clips_and_rejects_out_of_range() {
        let mut c = canvas(4, 4);
        c.paint_rect(-2, -2, 1, 1, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(color_cells(&c, "F2").len(), 4);

        let mut line = canvas(4, 4);
        line.paint_line(-3, 0, 6, 0, "正红", BrushSize::One)
            .unwrap();
        assert_eq!(color_cells(&line, "F2").len(), 4);

        let mut outside = canvas(4, 4);
        assert_eq!(
            outside
                .paint_rect(10, 10, 12, 12, "正红", true, BrushSize::One)
                .unwrap(),
            0
        );
        assert_eq!(outside.undo_len(), 0, "fully clipped shapes record no step");

        let mut reject = canvas(4, 4);
        assert!(matches!(
            reject.paint_rect(COORD_MIN - 1, 0, 2, 2, "正红", true, BrushSize::One),
            Err(CanvasError::CoordinateOutOfRange { .. })
        ));
        assert!(matches!(
            reject.paint_circle(0, 0, 0, "正红", true, BrushSize::One),
            Err(CanvasError::InvalidOp { .. })
        ));
        assert!(matches!(
            reject.paint_ellipse(0, 0, 0, 3, "正红", true, BrushSize::One),
            Err(CanvasError::InvalidOp { .. })
        ));
        assert!(matches!(
            reject.paint_diamond(0, 0, 3, 0, "正红", true, BrushSize::One),
            Err(CanvasError::InvalidOp { .. })
        ));
        assert!(matches!(
            reject.paint_polygon(&[(0, 0), (1, 1)], "正红", true, BrushSize::One),
            Err(CanvasError::InvalidOp { .. })
        ));
        assert!(matches!(
            reject.paint_curve(&[(0, 0)], "正红", BrushSize::One),
            Err(CanvasError::InvalidOp { .. })
        ));
        assert!(matches!(
            reject.paint_curve_fill(&[(0, 0), (1, 1)], "正红"),
            Err(CanvasError::InvalidOp { .. })
        ));
        assert_eq!(reject.undo_len(), 0);
    }

    #[test]
    fn undo_history_batches_and_abort() {
        let mut c = canvas(6, 4);
        for index in 0..20 {
            c.paint(&[stamp(index % 6, index / 6, "正红")], BrushSize::One)
                .unwrap();
        }
        assert_eq!(c.undo_len(), MAX_UNDO, "history is capped at 16 steps");
        assert_eq!(c.undo(3).unwrap(), MAX_UNDO - 3);
        assert_eq!(c.undo(99).unwrap(), 0);
        assert!(matches!(c.undo(1), Err(CanvasError::EmptyUndo)));

        let mut batch = canvas(4, 4);
        batch.begin_batch();
        batch.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        batch.paint(&[stamp(1, 1, "纯黑")], BrushSize::One).unwrap();
        batch.end_batch();
        assert_eq!(batch.undo_len(), 1);
        assert_eq!(batch.undo(1).unwrap(), 0);
        assert_eq!(batch.code_at(0), Some("H2"));

        let mut aborted = canvas(4, 4);
        aborted
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        let before = codes(&aborted);
        aborted.begin_batch();
        aborted
            .paint(&[stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        aborted.abort_batch();
        assert_eq!(codes(&aborted), before);
        assert_eq!(aborted.undo_len(), 1);

        let mut noop = canvas(4, 4);
        noop.begin_batch();
        assert_eq!(
            noop.paint_rect(20, 20, 22, 22, "正红", true, BrushSize::One)
                .unwrap(),
            0
        );
        noop.end_batch();
        assert_eq!(noop.undo_len(), 0);

        let mut cleared = canvas(2, 2);
        cleared
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        cleared.clear_history();
        assert_eq!(cleared.undo_len(), 0);
    }

    #[test]
    fn flood_fill_distinguishes_empty_from_white_and_stays_inside_edges() {
        let mut c = canvas(5, 5);
        assert_eq!(c.flood_fill(0, 0, "正红").unwrap(), 25);
        assert_eq!(c.undo_len(), 1);
        assert_eq!(c.flood_fill(0, 0, "正红").unwrap(), 0);
        assert_eq!(c.undo_len(), 1, "same-color flood records no step");

        let mut boxed = canvas(5, 5);
        boxed
            .paint_rect(0, 2, 4, 2, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(boxed.flood_fill(0, 0, "正红").unwrap(), 10);
        assert!(color_cells(&boxed, "F2").iter().all(|(_, y)| *y < 2));

        let mut dash = canvas(3, 3);
        assert_eq!(dash.flood_fill(1, 1, "-").unwrap(), 9);
        assert!(codes(&dash).iter().all(Option::is_none));
        assert!(matches!(
            dash.flood_fill(3, 0, "正红"),
            Err(CanvasError::OutOfBounds { .. })
        ));
    }

    #[test]
    fn replace_color_contract() {
        let mut c = canvas(3, 2);
        c.paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        assert_eq!(
            c.replace_color(Some("正红"), Some("纯黑"), None, None, None, None, None)
                .unwrap(),
            1
        );
        assert_eq!(color_cells(&c, "H7").len(), 2);

        let mut chained = canvas(3, 2);
        chained
            .paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let map = grid_legend(&[("正红", "纯黑"), ("纯黑", "雪白")]);
        assert_eq!(
            chained
                .replace_color(None, None, Some(&map), None, None, None, None)
                .unwrap(),
            2
        );
        assert_eq!(chained.code_at(0), Some("H7"));
        assert_eq!(chained.code_at(1), Some("H2"));

        let mut region = canvas(4, 4);
        region
            .paint(&[stamp(0, 0, "正红"), stamp(3, 3, "正红")], BrushSize::One)
            .unwrap();
        assert_eq!(
            region
                .replace_color(
                    Some("正红"),
                    Some("纯黑"),
                    None,
                    Some(2),
                    Some(2),
                    Some(3),
                    Some(3)
                )
                .unwrap(),
            1
        );
        assert_eq!(region.code_at(0), Some("F2"));
        assert_eq!(region.code_at(15), Some("H7"));

        let mut conflict = canvas(2, 2);
        let clash = grid_legend(&[("正红", "纯黑"), ("F2", "雪白")]);
        let err = conflict
            .replace_color(None, None, Some(&clash), None, None, None, None)
            .unwrap_err();
        assert!(err.to_string().contains("map 冲突"));

        for (from, to, map) in [
            (Some("正红"), None, None),
            (None, Some("正红"), None),
            (None, None, Some(BTreeMap::new())),
            (Some("正红"), Some("纯黑"), Some(BTreeMap::new())),
        ] {
            let mut c = canvas(2, 2);
            assert!(
                c.replace_color(from, to, map.as_ref(), None, None, None, None)
                    .is_err()
            );
            assert_eq!(c.undo_len(), 0);
        }
        let mut same = canvas(2, 2);
        assert_eq!(
            same.replace_color(Some("正红"), Some("正红"), None, None, None, None, None)
                .unwrap(),
            0
        );
        assert_eq!(same.undo_len(), 0);
        assert!(matches!(
            same.replace_color(Some("正红"), Some("纯黑"), None, Some(0), None, None, None),
            Err(CanvasError::InvalidOp { .. })
        ));
    }

    #[test]
    fn copy_region_contract() {
        let mut c = canvas(4, 4);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        let outcome = c
            .copy_region(0, 0, 0, 0, Some(2), Some(0), None, None, false)
            .unwrap();
        assert_eq!((outcome.written, outcome.dest_clipped_empty), (1, false));
        assert_eq!(c.code_at(0), Some("F2"));
        assert_eq!(c.code_at(2), Some("F2"));

        let mut absolute = canvas(4, 4);
        absolute
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        absolute
            .copy_region(0, 0, 0, 0, None, None, Some(3), Some(3), false)
            .unwrap();
        assert_eq!(absolute.code_at(15), Some("F2"));

        let mut overlay = empty(3, 1);
        overlay
            .paint(&[stamp(2, 0, "正红")], BrushSize::One)
            .unwrap();
        // Source (0,0) is empty: covering erases, transparent keeps.
        overlay
            .copy_region(0, 0, 0, 0, Some(2), Some(0), None, None, false)
            .unwrap();
        assert_eq!(overlay.code_at(2), None);
        let mut transparent = empty(3, 1);
        transparent
            .paint(&[stamp(2, 0, "正红")], BrushSize::One)
            .unwrap();
        let outcome = transparent
            .copy_region(0, 0, 0, 0, Some(2), Some(0), None, None, true)
            .unwrap();
        assert_eq!(outcome.written, 0);
        assert_eq!(transparent.code_at(2), Some("F2"));

        let mut far = canvas(4, 4);
        let outcome = far
            .copy_region(0, 0, 1, 1, Some(100), Some(0), None, None, false)
            .unwrap();
        assert!(outcome.dest_clipped_empty);
        assert_eq!(outcome.written, 0);
        assert_eq!(far.undo_len(), 0);

        let mut noop = canvas(4, 4);
        noop.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        assert_eq!(
            noop.copy_region(0, 0, 0, 0, Some(0), Some(0), None, None, false)
                .unwrap()
                .written,
            0
        );
        assert!(matches!(
            noop.copy_region(0, 0, 0, 0, Some(1), None, None, None, false),
            Err(CanvasError::InvalidOp { .. })
        ));
        assert!(matches!(
            noop.copy_region(9, 9, 9, 9, Some(1), Some(1), None, None, false),
            Err(CanvasError::OutOfBounds { .. })
        ));
    }

    #[test]
    fn mirror_contract() {
        let mut even = canvas(4, 1);
        even.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        let outcome = even
            .mirror_region("horizontal", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(even.code_at(3), Some("F2"));

        let mut odd = canvas(5, 1);
        odd.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        odd.mirror_region("horizontal", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(odd.code_at(4), Some("F2"));

        let mut custom = canvas(5, 5);
        custom
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        custom
            .mirror_region("horizontal", None, None, None, None, Some(1.0), true)
            .unwrap();
        assert_eq!(custom.code_at(2), Some("F2"));

        let mut skip = empty(3, 1);
        skip.paint(&[stamp(2, 0, "纯黑")], BrushSize::One).unwrap();
        skip.mirror_region("horizontal", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(skip.code_at(2), Some("H7"), "skip_empty keeps the target");
        let mut cover = empty(3, 1);
        cover.paint(&[stamp(2, 0, "纯黑")], BrushSize::One).unwrap();
        cover
            .mirror_region("horizontal", None, None, None, None, None, false)
            .unwrap();
        assert_eq!(
            cover.code_at(2),
            None,
            "covering copies the source empty cell"
        );

        let mut sym = canvas(4, 1);
        sym.paint(&[stamp(0, 0, "正红"), stamp(3, 0, "正红")], BrushSize::One)
            .unwrap();
        assert_eq!(
            sym.mirror_region("horizontal", None, None, None, None, None, true)
                .unwrap()
                .written,
            0
        );

        let mut clipped = canvas(2, 1);
        assert!(
            clipped
                .mirror_region("horizontal", None, None, None, None, Some(10.0), true)
                .unwrap_err()
                .to_string()
                .contains("center")
        );
        for axis in ["diagonal", ""] {
            assert!(
                canvas(2, 2)
                    .mirror_region(axis, None, None, None, None, None, true)
                    .is_err()
            );
        }
        assert!(
            canvas(2, 2)
                .mirror_region("horizontal", None, None, None, None, Some(0.3), true)
                .is_err()
        );
    }

    #[test]
    fn outline_contract() {
        let mut c = canvas(5, 5);
        c.paint(&[stamp(2, 2, "纯黑")], BrushSize::One).unwrap();
        assert_eq!(
            c.outline_region("正红", None, Some("H2"), None, None, None, None)
                .unwrap(),
            4
        );
        assert_eq!(color_cells(&c, "F2").len(), 4);
        let mut diagonals = canvas(5, 5);
        diagonals
            .paint(&[stamp(2, 2, "纯黑")], BrushSize::One)
            .unwrap();
        assert_eq!(
            diagonals
                .outline_region("正红", Some(8), Some("H2"), None, None, None, None)
                .unwrap(),
            8
        );
        assert_eq!(color_cells(&diagonals, "F2").len(), 8);

        let mut dash = canvas(3, 3);
        dash.paint(&[stamp(1, 1, "纯黑")], BrushSize::One).unwrap();
        assert_eq!(
            dash.outline_region("-", None, Some("H2"), None, None, None, None)
                .unwrap(),
            4
        );
        assert!(codes(&dash).iter().filter(|code| code.is_none()).count() >= 4);

        let mut region = canvas(5, 5);
        region
            .paint(&[stamp(2, 2, "纯黑")], BrushSize::One)
            .unwrap();
        assert_eq!(
            region
                .outline_region("正红", None, Some("H2"), Some(0), Some(0), Some(2), Some(2))
                .unwrap(),
            2
        );

        let mut quiet = canvas(3, 3);
        quiet.paint(&[stamp(1, 1, "纯黑")], BrushSize::One).unwrap();
        assert_eq!(
            quiet
                .outline_region("纯黑", None, Some("-"), None, None, None, None)
                .unwrap(),
            0
        );
        assert!(matches!(
            quiet.outline_region("正红", Some(6), Some("-"), None, None, None, None),
            Err(CanvasError::InvalidOp { .. })
        ));
    }

    #[test]
    fn grid_contract() {
        let mut c = canvas(4, 4);
        let legend = grid_legend(&[("a", "正红")]);
        let rows = vec!["aa".to_string()];
        assert_eq!(
            c.paint_grid(1, 1, &legend, &rows, 1, false, false)
                .unwrap()
                .written,
            2
        );
        assert_eq!(color_cells(&c, "F2"), vec![(1, 1), (2, 1)]);

        assert_eq!(
            c.paint_grid(1, 1, &legend, &rows, 2, false, false)
                .unwrap()
                .written,
            6
        );
        let asymmetric = vec!["ab".to_string()];
        let two_colors = grid_legend(&[("a", "正红"), ("b", "纯黑")]);
        let mut flipped = canvas(3, 1);
        flipped
            .paint_grid(0, 0, &two_colors, &asymmetric, 1, true, false)
            .unwrap();
        assert_eq!(flipped.code_at(0), Some("H7"));
        assert_eq!(flipped.code_at(1), Some("F2"));

        let mut marks = canvas(3, 1);
        marks.paint(&[stamp(0, 0, "纯黑")], BrushSize::One).unwrap();
        marks
            .paint_grid(0, 0, &legend, &[".-a".to_string()], 1, false, false)
            .unwrap();
        assert_eq!(marks.code_at(0), Some("H7"));
        assert_eq!(marks.code_at(1), None);
        assert_eq!(marks.code_at(2), Some("F2"));

        let mut spaced = canvas(4, 1);
        spaced
            .paint_grid(0, 0, &legend, &[" a  a ".to_string()], 1, false, false)
            .unwrap();
        assert_eq!(color_cells(&spaced, "F2").len(), 2);

        let mut clipped = canvas(2, 1);
        let outcome = clipped
            .paint_grid(1, 0, &legend, &rows, 1, false, false)
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (1, 2));
        let mut away = canvas(2, 1);
        let outcome = away
            .paint_grid(-10, 0, &legend, &rows, 1, false, false)
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (0, 2));
        assert_eq!(away.undo_len(), 0);
        let mut dots = canvas(2, 1);
        let outcome = dots
            .paint_grid(0, 0, &BTreeMap::new(), &["..".to_string()], 1, false, false)
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (0, 0));

        for rows in [
            vec![],
            vec![" ".to_string()],
            vec!["aa".to_string(), "a".to_string()],
        ] {
            assert!(
                canvas(3, 3)
                    .paint_grid(0, 0, &legend, &rows, 1, false, false)
                    .is_err()
            );
        }
        assert!(
            canvas(3, 3)
                .paint_grid(0, 0, &legend, &["aZ".to_string()], 1, false, false)
                .is_err()
        );
        for scale in [0, 9] {
            assert!(
                canvas(3, 3)
                    .paint_grid(0, 0, &legend, &rows, scale, false, false)
                    .is_err()
            );
        }
        assert!(
            canvas(3, 3)
                .paint_grid(COORD_MAX + 1, 0, &legend, &rows, 1, false, false)
                .is_err()
        );
        assert!(
            canvas(3, 3)
                .paint_grid(0, 0, &grid_legend(&[(".", "正红")]), &rows, 1, false, false)
                .is_err()
        );
    }

    #[test]
    fn sprite_contract() {
        let template = sprite_def(&[("a", "正红"), ("b", "纯黑")], &["ab"]);
        let sprites = BTreeMap::from([("t".to_string(), template)]);

        let mut c = canvas(4, 4);
        assert_eq!(
            c.paint_sprite(&sprites, "t", 0, 0, 1, 0, false, false, &BTreeMap::new())
                .unwrap()
                .written,
            2
        );
        assert_eq!(color_cells(&c, "F2"), vec![(0, 0)]);
        assert_eq!(color_cells(&c, "H7"), vec![(1, 0)]);

        let mut rotated = canvas(4, 4);
        rotated
            .paint_sprite(&sprites, "t", 0, 0, 1, 90, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(color_cells(&rotated, "F2"), vec![(0, 0)]);
        assert_eq!(color_cells(&rotated, "H7"), vec![(0, 1)]);

        let mut flipped = canvas(4, 4);
        flipped
            .paint_sprite(&sprites, "t", 0, 0, 1, 0, true, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(color_cells(&flipped, "F2"), vec![(1, 0)]);

        let mut scaled = canvas(6, 6);
        scaled
            .paint_sprite(&sprites, "t", 0, 0, 2, 0, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(color_cells(&scaled, "F2").len(), 4);

        let mut override_legend = canvas(4, 4);
        override_legend
            .paint_sprite(
                &sprites,
                "t",
                0,
                0,
                1,
                0,
                false,
                false,
                &grid_legend(&[("a", "雪白")]),
            )
            .unwrap();
        assert_eq!(override_legend.code_at(0), Some("H2"));

        let mut empty_sprites = canvas(2, 2);
        assert!(
            empty_sprites
                .paint_sprite(
                    &BTreeMap::new(),
                    "t",
                    0,
                    0,
                    1,
                    0,
                    false,
                    false,
                    &BTreeMap::new()
                )
                .is_err()
        );
    }

    #[test]
    fn symmetry_contract() {
        let mut c = canvas(5, 5);
        c.begin_symmetry("x", None, None).unwrap();
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        c.sync_symmetry();
        assert_eq!(c.end_symmetry(), 2);
        assert_eq!(color_cells(&c, "F2").len(), 2);
        assert_eq!(c.code_at(4), Some("F2"));

        let mut both = canvas(5, 5);
        both.begin_symmetry("both", None, None).unwrap();
        both.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        both.sync_symmetry();
        assert_eq!(both.end_symmetry(), 4);
        for (x, y) in [(0, 0), (4, 0), (0, 4), (4, 4)] {
            assert_eq!(both.code_at((y * 5 + x) as usize), Some("F2"));
        }

        let mut axis = canvas(5, 5);
        axis.begin_symmetry("x", None, None).unwrap();
        axis.paint(&[stamp(2, 2, "正红")], BrushSize::One).unwrap();
        axis.sync_symmetry();
        assert_eq!(axis.end_symmetry(), 1);

        let mut nested = canvas(5, 5);
        nested.begin_symmetry("x", None, None).unwrap();
        nested.begin_symmetry("y", None, None).unwrap();
        nested
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        nested.sync_symmetry();
        nested.end_symmetry();
        nested.sync_symmetry();
        nested.end_symmetry();
        assert_eq!(color_cells(&nested, "F2").len(), 4);

        let mut grid = canvas(4, 4);
        grid.begin_symmetry("x", None, None).unwrap();
        grid.paint_grid(
            0,
            0,
            &grid_legend(&[("a", "正红")]),
            &["a".to_string()],
            1,
            false,
            false,
        )
        .unwrap();
        grid.sync_symmetry();
        grid.end_symmetry();
        assert_eq!(color_cells(&grid, "F2").len(), 2);

        for axis in ["q", ""] {
            assert!(canvas(3, 3).begin_symmetry(axis, None, None).is_err());
        }
        assert!(canvas(3, 3).begin_symmetry("x", Some(0.3), None).is_err());
        assert!(canvas(3, 3).begin_symmetry("x", Some(9.0), None).is_err());
    }

    #[test]
    fn summary_and_palette_identity() {
        let mut c = canvas(3, 2);
        let summary = c.summary();
        assert_eq!(
            (summary.width, summary.height, summary.undo_steps),
            (3, 2, 0)
        );
        assert_eq!((summary.used_colors, summary.total_beads), (1, 6));
        assert_eq!(summary.counts, vec![("H2", 6)]);

        c.paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let summary = c.summary();
        assert_eq!(summary.undo_steps, 1);
        assert_eq!(summary.used_colors, 3);
        assert_eq!(
            summary
                .counts
                .iter()
                .map(|(code, _)| *code)
                .collect::<Vec<_>>(),
            ["F2", "H2", "H7"]
        );

        let blank = empty(2, 2).summary();
        assert_eq!(
            (blank.used_colors, blank.total_beads, blank.counts.len()),
            (0, 0, 0)
        );
        assert_eq!(blank.pack.pack_id, 1);
    }

    #[test]
    fn unknown_color_errors_carry_suggestions_and_leave_canvas_alone() {
        let mut c = canvas(3, 3);
        let err = c.paint(&[stamp(0, 0, "正缸")], BrushSize::One).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("未知颜色") && message.contains("正红(F2)"),
            "{message}"
        );
        assert_eq!(c.undo_len(), 0);
        assert_eq!(c.code_at(0), Some("H2"));
    }

    #[test]
    fn shape_strokes_honour_brush_and_fills_ignore_it() {
        let mut one = canvas(8, 8);
        one.paint_line(0, 0, 7, 7, "正红", BrushSize::One).unwrap();
        let mut four = canvas(8, 8);
        four.paint_line(0, 0, 7, 7, "正红", BrushSize::Four)
            .unwrap();
        assert!(color_cells(&four, "F2").len() > color_cells(&one, "F2").len());

        let mut fill = canvas(8, 8);
        fill.paint_rect(1, 1, 6, 6, "正红", true, BrushSize::Four)
            .unwrap();
        let mut fill1 = canvas(8, 8);
        fill1
            .paint_rect(1, 1, 6, 6, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(codes(&fill), codes(&fill1));
        for brush in [1, 2, 4, 8] {
            assert_eq!(BrushSize::parse(Some(brush)).unwrap().size(), brush);
        }
        assert!(BrushSize::parse(Some(3)).is_err());
        assert_eq!(BrushSize::parse(None).unwrap(), BrushSize::One);
    }

    #[test]
    fn copy_region_snapshots_the_source_before_writing() {
        let mut c = empty(3, 1);
        c.paint(
            &[
                stamp(0, 0, "正红"),
                stamp(1, 0, "纯黑"),
                stamp(2, 0, "明黄"),
            ],
            BrushSize::One,
        )
        .unwrap();
        c.copy_region(0, 0, 1, 0, Some(1), Some(0), None, None, false)
            .unwrap();
        let codes: Vec<Option<&str>> = codes(&c);
        assert_eq!(codes, [Some("F2"), Some("F2"), Some("H7")]);

        let mut clipped = empty(3, 1);
        clipped
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        let outcome = clipped
            .copy_region(0, 0, 0, 0, None, None, Some(-4), Some(0), false)
            .unwrap();
        assert!(outcome.dest_clipped_empty && outcome.written == 0);
        assert_eq!(clipped.undo_len(), 1, "a clipped copy records no step");
    }

    #[test]
    fn mirror_vertical_custom_center_and_explicit_region() {
        let mut vertical = canvas(1, 5);
        vertical
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        vertical
            .mirror_region("vertical", None, None, None, None, None, true)
            .unwrap();
        assert_eq!(vertical.code_at(4), Some("F2"));

        let mut custom = canvas(5, 1);
        custom
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        custom
            .mirror_region("horizontal", None, None, None, None, Some(1.5), true)
            .unwrap();
        assert_eq!(custom.code_at(3), Some("F2"));

        let mut region = canvas(5, 1);
        region
            .paint(&[stamp(0, 0, "正红"), stamp(4, 0, "纯黑")], BrushSize::One)
            .unwrap();
        region
            .mirror_region(
                "horizontal",
                Some(0),
                Some(0),
                Some(0),
                Some(0),
                Some(2.0),
                true,
            )
            .unwrap();
        assert_eq!(region.code_at(4), Some("F2"));
        assert_eq!(region.undo_len(), 2);
    }

    #[test]
    fn outline_only_scans_the_requested_region() {
        let mut c = canvas(5, 5);
        c.paint(&[stamp(2, 2, "纯黑")], BrushSize::One).unwrap();
        assert_eq!(
            c.outline_region("正红", None, Some("H2"), Some(0), Some(0), Some(1), Some(1))
                .unwrap(),
            0
        );
        assert_eq!(c.undo_len(), 1);
        assert_eq!(
            c.outline_region("正红", None, Some("H2"), Some(1), Some(1), Some(2), Some(2))
                .unwrap(),
            2
        );
    }

    #[test]
    fn grid_flip_y_and_scale_follow_the_published_order() {
        let legend = grid_legend(&[("a", "正红")]);
        let mut c = canvas(3, 3);
        let rows = vec!["a.".to_string(), "..".to_string()];
        c.paint_grid(0, 0, &legend, &rows, 1, false, true).unwrap();
        assert_eq!(c.code_at(0), Some("H2"), "`.` skips and leaves the bead");
        assert_eq!(c.code_at(3), Some("F2"));

        let mut scaled = canvas(4, 4);
        let outcome = scaled
            .paint_grid(0, 0, &legend, &["a".to_string()], 3, false, false)
            .unwrap();
        assert_eq!(outcome.written, 9);
        assert_eq!(color_cells(&scaled, "F2").len(), 9);
    }

    #[test]
    fn sprite_rotations_flips_and_scale_order() {
        let template = sprite_def(&[("a", "正红"), ("b", "纯黑")], &["ab"]);
        let sprites = BTreeMap::from([("t".to_string(), template)]);

        let mut r180 = canvas(2, 1);
        r180.paint_sprite(&sprites, "t", 0, 0, 1, 180, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(r180.code_at(0), Some("H7"));
        assert_eq!(r180.code_at(1), Some("F2"));

        let mut r270 = canvas(2, 2);
        r270.paint_sprite(&sprites, "t", 0, 0, 1, 270, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(color_cells(&r270, "F2"), vec![(0, 1)]);
        assert_eq!(color_cells(&r270, "H7"), vec![(0, 0)]);

        let vertical = BTreeMap::from([(
            "v".to_string(),
            sprite_def(&[("a", "正红"), ("b", "纯黑")], &["a", "b"]),
        )]);
        let mut flipped_y = canvas(1, 2);
        flipped_y
            .paint_sprite(&vertical, "v", 0, 0, 1, 0, false, true, &BTreeMap::new())
            .unwrap();
        assert_eq!(flipped_y.code_at(0), Some("H7"));
        assert_eq!(flipped_y.code_at(1), Some("F2"));

        let mut clip = canvas(2, 1);
        let outcome = clip
            .paint_sprite(&sprites, "t", 1, 0, 4, 0, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(outcome.requested, 2);
    }

    #[test]
    fn symmetry_y_custom_centers_and_single_axis_cells() {
        let mut y = canvas(5, 5);
        y.begin_symmetry("y", None, None).unwrap();
        y.paint(&[stamp(1, 0, "正红")], BrushSize::One).unwrap();
        y.sync_symmetry();
        y.end_symmetry();
        assert_eq!(y.code_at(21), Some("F2"));

        let mut axis = canvas(5, 5);
        axis.begin_symmetry("x", None, None).unwrap();
        axis.paint(&[stamp(2, 2, "正红")], BrushSize::One).unwrap();
        axis.sync_symmetry();
        assert_eq!(axis.end_symmetry(), 1);
        assert_eq!(color_cells(&axis, "F2").len(), 1);

        let mut custom = canvas(4, 1);
        custom.begin_symmetry("x", Some(1.0), None).unwrap();
        custom
            .paint(&[stamp(0, 0, "正红")], BrushSize::One)
            .unwrap();
        custom.sync_symmetry();
        custom.end_symmetry();
        assert_eq!(custom.code_at(2), Some("F2"));

        let mut compaction = canvas(1, 1);
        compaction.begin_symmetry("both", None, None).unwrap();
        for _ in 0..10 {
            compaction
                .paint(&[stamp(0, 0, "正红")], BrushSize::One)
                .unwrap();
        }
        compaction.sync_symmetry();
        compaction.end_symmetry();
        assert_eq!(compaction.code_at(0), Some("F2"));
        assert_eq!(compaction.undo_len(), 10);
    }

    #[test]
    fn replace_color_converts_beads_and_empty_cells_in_a_normalized_region() {
        let mut c = empty(3, 1);
        c.paint(&[stamp(0, 0, "正红"), stamp(2, 0, "正红")], BrushSize::One)
            .unwrap();
        assert_eq!(
            c.replace_color(
                Some("正红"),
                Some("-"),
                None,
                Some(2),
                Some(0),
                Some(2),
                Some(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(c.code_at(0), Some("F2"));
        assert_eq!(c.code_at(2), None);
        let map = grid_legend(&[("-", "纯黑")]);
        assert_eq!(
            c.replace_color(None, None, Some(&map), None, None, None, None)
                .unwrap(),
            2
        );
        assert_eq!(c.code_at(0), Some("F2"));
        assert_eq!(c.code_at(1), Some("H7"));
        assert_eq!(c.code_at(2), Some("H7"));
    }

    #[test]
    fn full_history_survives_clipped_calls_and_aborted_batches() {
        let mut c = canvas(4, 4);
        for index in 0..MAX_UNDO {
            c.paint(
                &[stamp(index as i32 % 4, index as i32 / 4, "正红")],
                BrushSize::One,
            )
            .unwrap();
        }
        assert_eq!(c.undo_len(), MAX_UNDO);
        c.paint_rect(100, 100, 102, 102, "纯黑", true, BrushSize::One)
            .unwrap();
        assert_eq!(
            c.undo_len(),
            MAX_UNDO,
            "a fully clipped call keeps every step"
        );

        let before = codes(&c);
        c.begin_batch();
        c.paint(&[stamp(3, 3, "纯黑")], BrushSize::One).unwrap();
        c.abort_batch();
        assert_eq!(codes(&c), before);
        assert_eq!(c.undo_len(), MAX_UNDO);
        assert_eq!(c.undo(MAX_UNDO).unwrap(), 0);
        assert!(codes(&c).iter().all(|code| *code == Some("H2")));
    }

    #[test]
    fn curve_fill_clears_cells_with_dash_and_ignores_brush() {
        let mut c = canvas(8, 8);
        let points = [(1, 1), (6, 1), (6, 6), (1, 6)];
        let written = c.paint_curve_fill(&points, "纯黑").unwrap();
        assert!(written > 0);
        let painted = color_cells(&c, "H7");
        c.paint_curve_fill(&points, "-").unwrap();
        assert!(
            painted
                .iter()
                .all(|&(x, y)| c.code_at((y * 8 + x) as usize).is_none())
        );
    }

    #[test]
    fn rounded_rect_clamps_oversized_radius() {
        let mut clamped = canvas(8, 4);
        clamped
            .paint_rounded_rect(0, 0, 6, 4, 99, "正红", true, BrushSize::One)
            .unwrap();
        let mut half = canvas(8, 4);
        half.paint_rounded_rect(0, 0, 6, 4, 2, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(codes(&clamped), codes(&half));
    }

    #[test]
    fn thick_brushes_clip_without_alignment() {
        let mut c = canvas(4, 4);
        c.paint(&[stamp(-1, -1, "正红")], BrushSize::Four).unwrap();
        assert_eq!(c.undo_len(), 1);
        assert_eq!(color_cells(&c, "F2").len(), 9);
        let mut edge = canvas(4, 4);
        edge.paint_line(3, 3, 3, 3, "纯黑", BrushSize::Four)
            .unwrap();
        assert_eq!(color_cells(&edge, "H7"), vec![(3, 3)]);
    }

    #[test]
    fn polygon_dash_and_brush_stroke() {
        let polygon = [(1, 1), (5, 1), (5, 4), (1, 4)];
        let mut c = canvas(8, 8);
        c.paint_polygon(&polygon, "正红", false, BrushSize::Two)
            .unwrap();
        let thick = color_cells(&c, "F2").len();
        let mut thin = canvas(8, 8);
        thin.paint_polygon(&polygon, "正红", false, BrushSize::One)
            .unwrap();
        assert!(thick > color_cells(&thin, "F2").len());
        thin.paint_polygon(&polygon, "-", false, BrushSize::One)
            .unwrap();
        assert!(color_cells(&thin, "F2").is_empty());
    }

    #[test]
    fn summary_tracks_undo_steps_and_low_frequency_counts() {
        let mut c = canvas(2, 2);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        c.paint(&[stamp(1, 0, "纯黑")], BrushSize::One).unwrap();
        let summary = c.summary();
        assert_eq!(summary.undo_steps, 2);
        assert_eq!(summary.counts.len(), 3);
        assert_eq!(summary.total_beads, 4);
    }

    #[test]
    fn png_preview_scales_by_eight_and_keeps_transparency() {
        let mut c = empty(2, 2);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        let png = c.frame().encode_png_8x().unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), (16, 16));
        assert_eq!(image.get_pixel(0, 0).0, [0xFC, 0x3D, 0x46, 255]);
        assert_eq!(
            image.get_pixel(15, 15).0[3],
            0,
            "empty cells are transparent"
        );
    }

    #[test]
    fn pixel_export_scale_adapts_to_canvas_size_within_1024_and_keeps_transparency() {
        for (w, h, expected_scale) in [
            (1, 1, 32),
            (4, 4, 32),
            (16, 16, 32),
            (24, 24, 32),
            (32, 32, 32),
            (36, 36, 28),
            (52, 52, 19),
            (64, 64, 16),
            (52, 104, 9),
            (104, 52, 9),
            (104, 104, 9),
            (128, 128, 8),
        ] {
            let scale = export_pixel_scale(w, h);
            assert_eq!(scale, expected_scale, "{w}x{h}");
            assert_eq!(export_pixel_scale(h, w), scale, "transpose {w}x{h}");
        }
        let mut prev = MAX_EXPORT_SCALE;
        for side in 1..=MAX_SIZE {
            let scale = export_pixel_scale(side, side);
            assert!((SCALE..=MAX_EXPORT_SCALE).contains(&scale), "side={side}");
            assert!(side * scale <= EXPORT_TARGET_LONG_SIDE, "side={side}");
            assert!(scale <= prev, "non-increasing at side={side}");
            prev = scale;
        }
        let mut c = empty(52, 52);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        let exported = c.frame().encode_png_export().unwrap();
        let img = image::load_from_memory(&exported).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (52 * 19, 52 * 19));
        assert_eq!(img.get_pixel(0, 0).0, [0xFC, 0x3D, 0x46, 255]);
        assert_eq!(img.get_pixel(18, 18).0, [0xFC, 0x3D, 0x46, 255]);
        assert_eq!(img.get_pixel(19, 0).0[3], 0, "empty cells stay transparent");
    }

    #[test]
    fn undo_can_take_a_partial_number_of_steps() {
        let mut c = canvas(3, 1);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        c.paint(&[stamp(1, 0, "纯黑")], BrushSize::One).unwrap();
        c.paint(&[stamp(2, 0, "明黄")], BrushSize::One).unwrap();
        assert_eq!(c.undo(2).unwrap(), 1);
        assert_eq!(c.code_at(0), Some("F2"));
        assert_eq!(c.code_at(1), Some("H2"));
        assert_eq!(c.code_at(2), Some("H2"));
    }

    #[test]
    fn batch_end_and_abort_without_begin_are_noops() {
        let mut c = canvas(2, 2);
        c.end_batch();
        c.abort_batch();
        assert_eq!(c.undo_len(), 0);
        assert!(codes(&c).iter().all(|code| *code == Some("H2")));
    }

    #[test]
    fn oversized_axes_are_capped_before_rasterizing() {
        let mut c = canvas(4, 4);
        assert_eq!(
            c.paint_circle(-100, -100, 1000, "正红", true, BrushSize::One)
                .unwrap(),
            16
        );
        let mut ellipse = canvas(4, 4);
        ellipse
            .paint_ellipse(-100, -100, 600, 600, "正红", true, BrushSize::One)
            .unwrap();
        assert_eq!(color_cells(&ellipse, "F2").len(), 16);
    }

    #[test]
    fn grid_scale_expansion_clips_at_the_edges() {
        let mut c = canvas(4, 4);
        let legend = grid_legend(&[("a", "正红")]);
        let outcome = c
            .paint_grid(3, 3, &legend, &["a".to_string()], 8, false, false)
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (1, 1));
        assert_eq!(color_cells(&c, "F2"), vec![(3, 3)]);
    }

    #[test]
    fn sprite_requested_counts_distinguish_skip_and_clip() {
        let dots = sprite_def(&[], &[".."]);
        let sprites = BTreeMap::from([("dots".to_string(), dots)]);
        let mut c = canvas(2, 2);
        let outcome = c
            .paint_sprite(&sprites, "dots", 0, 0, 1, 0, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (0, 0));

        let one = sprite_def(&[("a", "正红")], &["a"]);
        let sprites = BTreeMap::from([("one".to_string(), one)]);
        let mut away = canvas(2, 2);
        let outcome = away
            .paint_sprite(&sprites, "one", -9, 0, 1, 0, false, false, &BTreeMap::new())
            .unwrap();
        assert_eq!((outcome.written, outcome.requested), (0, 1));
        assert_eq!(away.undo_len(), 0);
    }

    #[test]
    fn symmetry_mirrors_a_replace_color_child() {
        let mut c = canvas(5, 1);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        c.begin_symmetry("x", None, None).unwrap();
        c.replace_color(Some("正红"), Some("纯黑"), None, None, None, None, None)
            .unwrap();
        c.sync_symmetry();
        c.end_symmetry();
        assert_eq!(c.code_at(0), Some("H7"));
        assert_eq!(c.code_at(4), Some("H7"));
    }

    #[test]
    fn copy_region_partial_overhang_clips_without_warning() {
        let mut c = canvas(3, 1);
        c.paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let outcome = c
            .copy_region(0, 0, 1, 0, None, None, Some(2), Some(0), false)
            .unwrap();
        assert_eq!((outcome.written, outcome.dest_clipped_empty), (1, false));
        assert_eq!(c.code_at(2), Some("F2"));
    }

    #[test]
    fn polygon_and_curve_reject_more_than_1024_points() {
        let too_many: Vec<(i32, i32)> = (0..=1024).map(|index| (index, 0)).collect();
        let mut c = canvas(8, 8);
        assert!(
            c.paint_polygon(&too_many, "正红", false, BrushSize::One)
                .is_err()
        );
        assert!(c.paint_curve(&too_many, "正红", BrushSize::One).is_err());
        assert_eq!(c.undo_len(), 0);
    }

    #[test]
    fn geometry_error_matrix_leaves_the_canvas_untouched() {
        let mut c = canvas(4, 4);
        let before = codes(&c);
        let errors = [
            c.paint_circle(0, 0, 0, "正红", true, BrushSize::One)
                .is_err(),
            c.paint_ellipse(0, 0, 0, 1, "正红", true, BrushSize::One)
                .is_err(),
            c.paint_ellipse(0, 0, 1, 0, "正红", true, BrushSize::One)
                .is_err(),
            c.paint_diamond(0, 0, 0, 1, "正红", true, BrushSize::One)
                .is_err(),
            c.paint_diamond(0, 0, 1, 0, "正红", true, BrushSize::One)
                .is_err(),
            c.paint_polygon(&[(0, 0), (1, 1)], "正红", true, BrushSize::One)
                .is_err(),
            c.paint_polygon(
                &[(0, 0), (1025, 0), (0, 1025)],
                "正红",
                true,
                BrushSize::One,
            )
            .is_err(),
            c.paint_curve(&[(0, 0)], "正红", BrushSize::One).is_err(),
            c.paint_curve_fill(&[(0, 0), (1, 1)], "正红").is_err(),
        ];
        assert!(errors.iter().all(|error| *error));
        assert_eq!(codes(&c), before);
        assert_eq!(c.undo_len(), 0);
        assert!(
            c.paint_line(COORD_MIN - 1, 0, 0, 0, "正红", BrushSize::One)
                .is_err()
        );
        assert!(
            c.paint_rect(0, 0, COORD_MAX + 1, 0, "正红", true, BrushSize::One)
                .is_err()
        );
    }

    #[test]
    fn replace_color_form_matrix() {
        let mut c = canvas(3, 2);
        c.paint(&[stamp(0, 0, "正红"), stamp(1, 0, "纯黑")], BrushSize::One)
            .unwrap();
        let before = codes(&c);
        for (from, to, map) in [
            (Some("正红"), None, None),
            (None, Some("正红"), None),
            (None, None, Some(BTreeMap::new())),
        ] {
            let map = map.as_ref();
            assert!(
                c.replace_color(from, to, map, None, None, None, None)
                    .is_err()
            );
        }
        assert!(
            c.replace_color(
                Some("正红"),
                Some("纯黑"),
                Some(&BTreeMap::new()),
                None,
                None,
                None,
                None
            )
            .is_err()
        );
        assert!(
            c.replace_color(Some("正红"), Some("纯黑"), None, Some(0), None, None, None)
                .is_err()
        );
        assert!(
            c.replace_color(
                Some("正红"),
                Some("纯黑"),
                None,
                Some(0),
                Some(0),
                Some(9),
                Some(9)
            )
            .is_err()
        );
        assert_eq!(codes(&c), before);
        assert_eq!(c.undo_len(), 1);
    }

    #[test]
    fn copy_region_addressing_and_source_errors() {
        let mut c = canvas(4, 4);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        for (dx, dy, tx, ty) in [
            (Some(1), Some(0), Some(2), None),
            (Some(1), None, None, None),
            (None, None, None, None),
            (Some(0), Some(0), Some(1), Some(1)),
        ] {
            assert!(
                c.copy_region(0, 0, 0, 0, dx, dy, tx, ty, false).is_err(),
                "{dx:?} {dy:?} {tx:?} {ty:?}"
            );
        }
        for (x0, y0, x1, y1) in [(0, 0, 9, 0), (0, 0, 0, 9), (9, 9, 9, 9)] {
            assert!(
                c.copy_region(x0, y0, x1, y1, Some(1), Some(1), None, None, false)
                    .is_err()
            );
        }
        assert_eq!(c.undo_len(), 1);
    }

    #[test]
    fn mirror_axis_and_center_matrix() {
        for axis in ["horizontal", " Horizontal ", "HORIZONTAL"] {
            let mut c = canvas(4, 1);
            c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
            c.mirror_region(axis, None, None, None, None, None, true)
                .unwrap();
            assert_eq!(c.code_at(3), Some("F2"), "{axis}");
        }
        for axis in ["vertical", " Vertical"] {
            let mut c = canvas(1, 4);
            c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
            c.mirror_region(axis, None, None, None, None, None, true)
                .unwrap();
            assert_eq!(c.code_at(3), Some("F2"), "{axis}");
        }
        for axis in ["diagonal", "", "x"] {
            assert!(
                canvas(2, 2)
                    .mirror_region(axis, None, None, None, None, None, true)
                    .is_err()
            );
        }
        for center in [0.25, -1.0, 5.0, f64::NAN] {
            assert!(
                canvas(4, 1)
                    .mirror_region("horizontal", None, None, None, None, Some(center), true)
                    .is_err(),
                "{center}"
            );
        }
        assert!(
            canvas(4, 1)
                .mirror_region("horizontal", Some(0), None, None, None, None, true)
                .is_err()
        );
        for center in [0.0, 1.5, 3.0] {
            let mut c = canvas(4, 1);
            c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
            assert!(
                c.mirror_region("horizontal", None, None, None, None, Some(center), true)
                    .is_ok()
            );
        }
    }

    #[test]
    fn outline_connectivity_and_background_matrix() {
        let mut four = canvas(5, 5);
        four.paint(&[stamp(2, 2, "纯黑")], BrushSize::One).unwrap();
        assert_eq!(
            four.outline_region("正红", None, Some("H2"), None, None, None, None)
                .unwrap(),
            4
        );
        let mut eight = canvas(5, 5);
        eight.paint(&[stamp(2, 2, "纯黑")], BrushSize::One).unwrap();
        assert_eq!(
            eight
                .outline_region("正红", Some(8), Some("H2"), None, None, None, None)
                .unwrap(),
            8
        );
        let mut empty_background = empty(5, 5);
        empty_background
            .paint(&[stamp(2, 2, "纯黑")], BrushSize::One)
            .unwrap();
        assert_eq!(
            empty_background
                .outline_region("正红", None, None, None, None, None, None)
                .unwrap(),
            4
        );
        assert_eq!(
            empty_background
                .outline_region("纯黑", None, Some("H2"), None, None, None, None)
                .unwrap(),
            0
        );
        for connectivity in [0, 5, 9] {
            assert!(
                canvas(3, 3)
                    .outline_region(
                        "正红",
                        Some(connectivity),
                        Some("H2"),
                        None,
                        None,
                        None,
                        None
                    )
                    .is_err()
            );
        }
        assert!(
            canvas(3, 3)
                .outline_region("彩虹", None, Some("H2"), None, None, None, None)
                .is_err()
        );
    }

    #[test]
    fn sprite_rotation_flip_scale_matrix() {
        let template = sprite_def(&[("a", "正红"), ("b", "纯黑"), ("c", "明黄")], &["abc"]);
        let sprites = BTreeMap::from([("t".to_string(), template)]);
        for rotate in [0, 90, 180, 270] {
            let mut c = canvas(3, 3);
            let outcome = c
                .paint_sprite(
                    &sprites,
                    "t",
                    0,
                    0,
                    1,
                    rotate,
                    false,
                    false,
                    &BTreeMap::new(),
                )
                .unwrap();
            assert_eq!(outcome.written, 3, "rotate {rotate}");
            let cells = color_cells(&c, "F2");
            if rotate == 90 || rotate == 270 {
                assert_eq!(cells.len(), 1);
                assert!(cells[0].0 <= 2 && cells[0].1 <= 2);
            }
        }
        let mut scaled = canvas(6, 6);
        assert_eq!(
            scaled
                .paint_sprite(&sprites, "t", 0, 0, 2, 0, false, false, &BTreeMap::new())
                .unwrap()
                .written,
            12
        );
        let mut flipped = canvas(3, 1);
        flipped
            .paint_sprite(&sprites, "t", 0, 0, 1, 0, true, false, &BTreeMap::new())
            .unwrap();
        assert_eq!(flipped.code_at(1), Some("H7"));
        assert_eq!(flipped.code_at(2), Some("F2"));
        for rotate in [45, 360] {
            assert!(
                canvas(3, 3)
                    .paint_sprite(
                        &sprites,
                        "t",
                        0,
                        0,
                        1,
                        rotate,
                        false,
                        false,
                        &BTreeMap::new()
                    )
                    .is_err()
            );
        }
        for scale in [0, 9] {
            assert!(
                canvas(3, 3)
                    .paint_sprite(
                        &sprites,
                        "t",
                        0,
                        0,
                        scale,
                        0,
                        false,
                        false,
                        &BTreeMap::new()
                    )
                    .is_err()
            );
        }
    }

    #[test]
    fn symmetry_axis_and_center_matrix() {
        for (axis, center_x, center_y, expected) in [
            ("x", None, None, 2),
            ("y", None, None, 2),
            ("both", None, None, 4),
            ("X", Some(1.5), None, 2),
            ("both", Some(1.5), Some(1.5), 4),
        ] {
            let mut c = canvas(4, 4);
            c.begin_symmetry(axis, center_x, center_y).unwrap();
            c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
            c.sync_symmetry();
            assert_eq!(
                c.end_symmetry(),
                expected,
                "{axis} {center_x:?} {center_y:?}"
            );
            assert_eq!(color_cells(&c, "F2").len(), expected);
        }
        for (axis, cx, cy) in [
            ("q", None, None),
            ("x", Some(0.3), None),
            ("x", Some(-1.0), None),
            ("y", None, Some(9.0)),
        ] {
            assert!(canvas(3, 3).begin_symmetry(axis, cx, cy).is_err());
        }
    }

    #[test]
    fn clipped_outcomes_agree_between_copy_and_mirror() {
        let mut c = canvas(3, 3);
        c.paint(&[stamp(0, 0, "正红")], BrushSize::One).unwrap();
        let partial = c
            .copy_region(0, 0, 1, 1, None, None, Some(2), Some(2), false)
            .unwrap();
        assert!(!partial.dest_clipped_empty && partial.written > 0);
        let empty = c
            .copy_region(0, 0, 1, 1, None, None, Some(9), Some(9), false)
            .unwrap();
        assert!(empty.dest_clipped_empty && empty.written == 0);
        let mirror_empty = c
            .mirror_region(
                "horizontal",
                Some(0),
                Some(0),
                Some(0),
                Some(0),
                Some(0.0),
                true,
            )
            .unwrap();
        assert!(mirror_empty.dest_clipped_empty || mirror_empty.written == 0);
    }

    #[test]
    fn paint_brush_table_and_footprint_clipping() {
        for (brush, expected) in [
            (BrushSize::One, 1),
            (BrushSize::Two, 4),
            (BrushSize::Four, 16),
            (BrushSize::Eight, 16),
        ] {
            let mut c = canvas(4, 4);
            c.paint(&[stamp(0, 0, "正红")], brush).unwrap();
            assert_eq!(color_cells(&c, "F2").len(), expected, "{brush:?}");
        }
        let mut corner = canvas(4, 4);
        corner
            .paint(&[stamp(2, 2, "正红")], BrushSize::Four)
            .unwrap();
        assert_eq!(color_cells(&corner, "F2").len(), 4);
        let mut outside = canvas(4, 4);
        assert_eq!(
            outside
                .paint(&[stamp(-8, -8, "正红")], BrushSize::Eight)
                .unwrap(),
            0
        );
        assert_eq!(outside.undo_len(), 0);
    }

    #[test]
    fn summary_reports_palette_order_and_low_frequency_codes() {
        let mut c = canvas(3, 1);
        c.paint(
            &[
                stamp(0, 0, "正红"),
                stamp(1, 0, "纯黑"),
                stamp(2, 0, "明黄"),
            ],
            BrushSize::One,
        )
        .unwrap();
        let summary = c.summary();
        let codes: Vec<&str> = summary.counts.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes, ["A4", "F2", "H7"]);
        assert!(summary.counts.iter().all(|(_, count)| *count == 1));
        assert_eq!((summary.used_colors, summary.total_beads), (3, 3));
    }
}
