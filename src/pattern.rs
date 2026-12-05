//! Bead chart laid out like a printable pattern sheet: adaptive multi-row
//! pixel-font header, four-sided 1-based index band, counting lines every 10
//! beads from the center, and a swatch legend.
//!
//! All text uses integer-scaled 1-bit binary pixel fonts from
//! [`crate::pixel_font`] (no anti-aliasing or sub-pixel rounding drift). On
//! tight cells (`cell < 32`), 3-character MARD codes such as `M15` or `A12`
//! stack into two rows (`M` over `15`) so each glyph stays large and crisp.
//! Cell labels come strictly from stored canonical MARD codes.

use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::sync::OnceLock;

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

use crate::canvas::CanvasFrame;
use crate::palette::Color;
use crate::pixel_font::{
    HEADER_FONT_H, PixelFace, RectBox, draw_ascii_centered, draw_header_text, measure_header,
};

const LOGO_PNG_BYTES: &[u8] = include_bytes!("../assets/xiaohongshu-logo.png");

const PAGE_RGB: [u8; 3] = [0xFF, 0xFF, 0xFF];
const INDEX_RGB: [u8; 3] = [0x6E, 0xB5, 0xE0];
const INK_RGB: [u8; 3] = [0x2A, 0x21, 0x18];
const MAJOR_LINE_RGB: [u8; 3] = [0x00, 0x00, 0x00];
const MAJOR_LINE_EVERY: u32 = 10;
const MAJOR_LINE_W: u32 = 2;
/// Hard cap for the exported sheet (both sides). Xiaohongshu auto-compresses
/// anything larger and small bead codes lose sharpness after downscale.
const MAX_SHEET_SIDE: u32 = 2048;
const LUMINANCE_THRESHOLD: f32 = 140.0;
const BRAND_NAME: &str = "豆图工坊";
/// Swatch inner width fraction (integer percentage) leaving clean breathing
/// room on both sides so text never reaches the gap to an adjacent swatch.
const LEGEND_INNER_PCT: u32 = 88;
/// Read-only `inspect_canvas` grid preview: one cell block per grid cell, 1px
/// lines on every cell boundary and 0-based coordinate labels outside the grid.
const GRID_CELL_PX: u32 = 16;
const GRID_LINE_RGB: [u8; 3] = [0x80, 0x80, 0x80];
/// Label margins around the grid: row numbers right-aligned on the left, column
/// numbers centered above their cells.
const GRID_TOP_MARGIN: u32 = 20;
const GRID_LEFT_MARGIN: u32 = 28;
const GRID_LABEL_GAP: u32 = 4;

pub fn counts(frame: &CanvasFrame) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    let cells = (frame.width() as usize) * (frame.height() as usize);
    for index in 0..cells {
        if let Some(code) = frame.code_at(index) {
            *counts.entry(code).or_default() += 1;
        }
    }
    counts
}

pub fn encode_png(frame: &CanvasFrame) -> Result<Vec<u8>, image::ImageError> {
    let counts = counts(frame);
    let SheetPlan { cell, layout } = plan_sheet(frame, &counts);
    let grid_w = frame.width();
    let grid_h = frame.height();
    let used: Vec<_> = frame
        .mode()
        .colors()
        .iter()
        .filter(|color| counts.contains_key(color.code))
        .collect();

    let code_renders: HashMap<&'static str, CodeRender> = used
        .iter()
        .map(|color| (color.code, CodeRender::new(color, cell)))
        .collect();
    // Fit one uniform pixel font & scale for every 1-based outer ring number
    // on the sheet so single-, two-, and three-digit indices share one height
    // and stroke weight instead of jumping from `9` to `10`.
    let index_layout = fit_index_layout(grid_w.max(grid_h), cell);
    let mut index_texts: HashMap<u32, String> = HashMap::new();

    let grid_px_w = layout.grid_px_w;
    let grid_px_h = layout.grid_px_h;
    let pad = layout.pad;
    let header_gap = layout.header_gap;
    let legend_gap = layout.gap;
    let swatch = layout.swatch;
    let section_gap = layout.section_gap;
    let per_row = layout.per_row;
    let legend_rows = layout.legend_rows;

    let mut image = RgbImage::from_pixel(layout.sheet_w, layout.sheet_h, Rgb(PAGE_RGB));
    let origin_x = pad;
    let origin_y = pad + layout.header.height + header_gap;
    draw_header(&mut image, &layout.header, pad, layout.content_w);

    for gy in 0..(grid_h + 2) {
        for gx in 0..(grid_w + 2) {
            let x0 = origin_x + gx * cell;
            let y0 = origin_y + gy * cell;
            let cell_box = RectBox {
                x: x0,
                y: y0,
                w: cell,
                h: cell,
            };
            let is_index = gx == 0 || gy == 0 || gx == grid_w + 1 || gy == grid_h + 1;
            if is_index {
                fill_rect(&mut image, x0, y0, x0 + cell, y0 + cell, INDEX_RGB);
                let label = if gy == 0 || gy == grid_h + 1 {
                    (1..=grid_w).contains(&gx).then_some(gx)
                } else if gx == 0 || gx == grid_w + 1 {
                    (1..=grid_h).contains(&gy).then_some(gy)
                } else {
                    None
                };
                if let (Some(number), Some((face, scale))) = (label, index_layout) {
                    let text = index_texts
                        .entry(number)
                        .or_insert_with(|| number.to_string());
                    draw_ascii_centered(&mut image, face, scale, text, cell_box, [255, 255, 255]);
                }
                continue;
            }
            let x = gx - 1;
            let y = gy - 1;
            let index = (y * grid_w + x) as usize;
            let code = frame.code_at(index);
            let render = code.and_then(|code| code_renders.get(code)).copied();
            debug_assert_eq!(
                code.is_some(),
                render.is_some(),
                "per-code render table missed a stored code"
            );
            fill_rect(
                &mut image,
                x0,
                y0,
                x0 + cell,
                y0 + cell,
                render.map_or(PAGE_RGB, |render| render.rgb),
            );
            if let (Some(code), Some(render)) = (code, render)
                && let Some(label_layout) = render.label
            {
                draw_code_label(&mut image, code, label_layout, cell_box, render.ink);
            }
        }
    }

    let grid_right = origin_x + grid_px_w;
    let grid_bottom = origin_y + grid_px_h;
    for bound in major_line_bounds(grid_w, MAJOR_LINE_EVERY) {
        let x0 = (origin_x + (bound + 1) * cell).saturating_sub(MAJOR_LINE_W / 2);
        fill_rect(
            &mut image,
            x0,
            origin_y,
            x0 + MAJOR_LINE_W,
            grid_bottom,
            MAJOR_LINE_RGB,
        );
    }
    for bound in major_line_bounds(grid_h, MAJOR_LINE_EVERY) {
        let y0 = (origin_y + (bound + 1) * cell).saturating_sub(MAJOR_LINE_W / 2);
        fill_rect(
            &mut image,
            origin_x,
            y0,
            grid_right,
            y0 + MAJOR_LINE_W,
            MAJOR_LINE_RGB,
        );
    }

    if legend_rows > 0 {
        let legend_top = origin_y + grid_px_h + section_gap;
        let inner_w = (swatch * LEGEND_INNER_PCT / 100).max(1);
        for (i, color) in used.iter().enumerate() {
            let row = i as u32 / per_row;
            let col = i as u32 % per_row;
            let x0 = pad + col * (swatch + legend_gap);
            let y0 = legend_top + row * (swatch + legend_gap);
            fill_rect(&mut image, x0, y0, x0 + swatch, y0 + swatch, color.rgb);
            let text_rgb = code_renders[color.code].ink;
            let count = format!("({})", counts[color.code]);
            let max_line_h = (swatch * 40 / 100).max(5);
            let code_fit = fit_single_line(color.code, inner_w, max_line_h, 2);
            let count_fit = fit_single_line(&count, inner_w, max_line_h, 2);
            let code_h = code_fit.map_or(0, |(face, scale)| face.height() * scale);
            let count_h = count_fit.map_or(0, |(face, scale)| face.height() * scale);
            let line_gap = if code_fit.is_some() && count_fit.is_some() {
                (swatch / 10).clamp(3, 8)
            } else {
                0
            };
            let total_h = code_h + line_gap + count_h;
            let start_y = y0 + swatch.saturating_sub(total_h) / 2;
            if let Some((face, scale)) = code_fit {
                draw_ascii_centered(
                    &mut image,
                    face,
                    scale,
                    color.code,
                    RectBox {
                        x: x0,
                        y: start_y,
                        w: swatch,
                        h: code_h,
                    },
                    text_rgb,
                );
            }
            if let Some((face, scale)) = count_fit {
                draw_ascii_centered(
                    &mut image,
                    face,
                    scale,
                    &count,
                    RectBox {
                        x: x0,
                        y: start_y + code_h + line_gap,
                        w: swatch,
                        h: count_h,
                    },
                    text_rgb,
                );
            }
        }
    }

    let image = downscale_to_fit(image);
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(image).write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

/// Render the read-only `inspect_canvas` grid preview for `bounds`
/// (`[x0, y0, x1, y1]`, inclusive and normalized): one cell block per grid cell
/// in its bead RGB, 1px grid lines on every cell boundary and 0-based absolute
/// coordinate labels outside the grid.
pub fn encode_grid_preview(
    frame: &CanvasFrame,
    bounds: [u32; 4],
) -> Result<Vec<u8>, image::ImageError> {
    let [x0, y0, x1, y1] = bounds;
    let span_x = x1 - x0 + 1;
    let span_y = y1 - y0 + 1;
    let pitch = GRID_CELL_PX + 1;
    let grid_w = span_x * pitch + 1;
    let grid_h = span_y * pitch + 1;
    let mut image = RgbImage::from_pixel(
        GRID_LEFT_MARGIN + grid_w,
        GRID_TOP_MARGIN + grid_h,
        Rgb(PAGE_RGB),
    );
    let frame_w = frame.width();
    for row in 0..span_y {
        for col in 0..span_x {
            let index = ((y0 + row) * frame_w + (x0 + col)) as usize;
            let rgb = frame.rgb_at(index).unwrap_or(PAGE_RGB);
            let bx = GRID_LEFT_MARGIN + 1 + col * pitch;
            let by = GRID_TOP_MARGIN + 1 + row * pitch;
            fill_rect(
                &mut image,
                bx,
                by,
                bx + GRID_CELL_PX,
                by + GRID_CELL_PX,
                rgb,
            );
        }
    }
    // 1px lines on every cell boundary, the outer frame included.
    for col in 0..=span_x {
        let x = GRID_LEFT_MARGIN + col * pitch;
        fill_rect(
            &mut image,
            x,
            GRID_TOP_MARGIN,
            x + 1,
            GRID_TOP_MARGIN + grid_h,
            GRID_LINE_RGB,
        );
    }
    for row in 0..=span_y {
        let y = GRID_TOP_MARGIN + row * pitch;
        fill_rect(
            &mut image,
            GRID_LEFT_MARGIN,
            y,
            GRID_LEFT_MARGIN + grid_w,
            y + 1,
            GRID_LINE_RGB,
        );
    }
    // 0-based absolute coordinates around the outside of the grid using crisp
    // binary pixel glyphs.
    for col in 0..span_x {
        let text = (x0 + col).to_string();
        let Some((face, scale)) = fit_single_line(&text, GRID_CELL_PX, 7, 1) else {
            continue;
        };
        let bx = GRID_LEFT_MARGIN + 1 + col * pitch;
        draw_ascii_centered(
            &mut image,
            face,
            scale,
            &text,
            RectBox {
                x: bx,
                y: 0,
                w: GRID_CELL_PX,
                h: GRID_TOP_MARGIN,
            },
            INK_RGB,
        );
    }
    let left_max_w = GRID_LEFT_MARGIN.saturating_sub(GRID_LABEL_GAP);
    for row in 0..span_y {
        let text = (y0 + row).to_string();
        let Some((face, scale)) = fit_single_line(&text, left_max_w, 7, 1) else {
            continue;
        };
        let Some(tw) = face.measure(&text, scale) else {
            continue;
        };
        let th = face.height() * scale;
        let by = GRID_TOP_MARGIN + 1 + row * pitch;
        let tx = left_max_w.saturating_sub(tw) as i32;
        let ty = by as i32 + (GRID_CELL_PX as i32 - th as i32) / 2;
        face.draw(&mut image, &text, tx, ty, scale, INK_RGB);
    }
    let mut buf = Vec::new();
    DynamicImage::ImageRgb8(image).write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)?;
    Ok(buf)
}

/// Text segments that make up the pattern-sheet header.
#[derive(Clone)]
struct HeaderSpec {
    full: String,
    part_a: String,
    part_b: String,
}

impl HeaderSpec {
    fn from_frame(frame: &CanvasFrame, counts: &BTreeMap<&'static str, usize>) -> Self {
        let part_a = format!(
            "尺寸 {}\u{00D7}{} / 色板 MARD {}",
            frame.width(),
            frame.height(),
            frame.mode().as_str()
        );
        let part_b = format!(
            "总颜色数 {} / 总拼豆数 {}",
            counts.len(),
            counts.values().sum::<usize>()
        );
        let full = format!("{part_a}  /  {part_b}");
        Self {
            full,
            part_a,
            part_b,
        }
    }
}

/// Adaptive header arrangement preventing collisions between stats text and
/// the brand logo/mark on narrow or tiny canvases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderMode {
    /// Wide sheet: stats on the left, `[logo] 豆图工坊` on the right in one row.
    SingleRow,
    /// Medium sheet: row 1 brand mark, row 2 full stats line.
    TwoRows,
    /// Narrow / tiny sheet: row 1 brand mark, row 2 size + palette, row 3 color + bead counts.
    ThreeRows,
}

#[derive(Clone)]
struct HeaderLayout {
    mode: HeaderMode,
    scale: u32,
    logo_w: u32,
    logo_h: u32,
    brand_gap: u32,
    brand_text_w: u32,
    brand_total_w: u32,
    brand_row_h: u32,
    text_row_h: u32,
    row_gap: u32,
    stats_gap: u32,
    min_w: u32,
    height: u32,
    line1: String,
    line2: Option<String>,
}

impl HeaderLayout {
    fn row_metrics(scale: u32) -> (u32, u32, u32, u32, u32, u32, u32) {
        let logo = sheet_logo();
        let (logo_h, brand_gap, inline_gap, row_gap, stats_gap) = if scale >= 2 {
            (26u32, 8u32, 24u32, 8u32, 6u32)
        } else {
            (15u32, 5u32, 14u32, 5u32, 4u32)
        };
        let (logo_w, logo_h) = logo_dest_size(logo, logo_h);
        let text_row_h = HEADER_FONT_H * scale;
        (
            logo_w, logo_h, brand_gap, inline_gap, row_gap, stats_gap, text_row_h,
        )
    }

    fn build(spec: &HeaderSpec, mode: HeaderMode, scale: u32) -> Self {
        let (logo_w, logo_h, brand_gap, inline_gap, row_gap, stats_gap, text_row_h) =
            Self::row_metrics(scale);
        let brand_text_w = measure_header(BRAND_NAME, scale);
        let brand_total_w = logo_w + brand_gap + brand_text_w;
        let brand_row_h = logo_h.max(text_row_h);
        match mode {
            HeaderMode::SingleRow => {
                let stats_w = measure_header(&spec.full, scale);
                Self {
                    mode,
                    scale,
                    logo_w,
                    logo_h,
                    brand_gap,
                    brand_text_w,
                    brand_total_w,
                    brand_row_h,
                    text_row_h,
                    row_gap,
                    stats_gap,
                    min_w: stats_w + inline_gap + brand_total_w,
                    height: brand_row_h,
                    line1: spec.full.clone(),
                    line2: None,
                }
            }
            HeaderMode::TwoRows => {
                let stats_w = measure_header(&spec.full, scale);
                Self {
                    mode,
                    scale,
                    logo_w,
                    logo_h,
                    brand_gap,
                    brand_text_w,
                    brand_total_w,
                    brand_row_h,
                    text_row_h,
                    row_gap,
                    stats_gap,
                    min_w: brand_total_w.max(stats_w),
                    height: brand_row_h + row_gap + text_row_h,
                    line1: spec.full.clone(),
                    line2: None,
                }
            }
            HeaderMode::ThreeRows => {
                let w_a = measure_header(&spec.part_a, scale);
                let w_b = measure_header(&spec.part_b, scale);
                Self {
                    mode,
                    scale,
                    logo_w,
                    logo_h,
                    brand_gap,
                    brand_text_w,
                    brand_total_w,
                    brand_row_h,
                    text_row_h,
                    row_gap,
                    stats_gap,
                    min_w: brand_total_w.max(w_a).max(w_b),
                    height: brand_row_h + row_gap + text_row_h + stats_gap + text_row_h,
                    line1: spec.part_a.clone(),
                    line2: Some(spec.part_b.clone()),
                }
            }
        }
    }

    /// Pick the largest readable header mode that fits `available_w` without
    /// overlapping text and brand mark. Falls back to compact 1× three-row mode
    /// on tiny grids, expanding `min_w` only to the widest compact row.
    fn plan(spec: &HeaderSpec, available_w: u32) -> Self {
        let candidates = [
            (HeaderMode::SingleRow, 2),
            (HeaderMode::TwoRows, 2),
            (HeaderMode::ThreeRows, 2),
            (HeaderMode::TwoRows, 1),
        ];
        for (mode, scale) in candidates {
            let layout = Self::build(spec, mode, scale);
            if layout.min_w <= available_w {
                return layout;
            }
        }
        Self::build(spec, HeaderMode::ThreeRows, 1)
    }

    /// Exact integer bounding boxes `(brand_box, stats_line_boxes)` relative to
    /// the sheet image origin `(0, 0)`. Used by both [`draw_header`] and tests.
    fn element_boxes(&self, pad: u32, content_w: u32) -> (RectBox, Vec<RectBox>) {
        let w1 = measure_header(&self.line1, self.scale);
        match self.mode {
            HeaderMode::SingleRow => {
                let text_y = pad + (self.brand_row_h - self.text_row_h) / 2;
                let brand_x = pad + content_w.saturating_sub(self.brand_total_w);
                let brand_box = RectBox {
                    x: brand_x,
                    y: pad,
                    w: self.brand_total_w,
                    h: self.brand_row_h,
                };
                let stats_box = RectBox {
                    x: pad,
                    y: text_y,
                    w: w1,
                    h: self.text_row_h,
                };
                (brand_box, vec![stats_box])
            }
            HeaderMode::TwoRows => {
                let brand_box = RectBox {
                    x: pad,
                    y: pad,
                    w: self.brand_total_w,
                    h: self.brand_row_h,
                };
                let stats_box = RectBox {
                    x: pad,
                    y: pad + self.brand_row_h + self.row_gap,
                    w: w1,
                    h: self.text_row_h,
                };
                (brand_box, vec![stats_box])
            }
            HeaderMode::ThreeRows => {
                let brand_box = RectBox {
                    x: pad,
                    y: pad,
                    w: self.brand_total_w,
                    h: self.brand_row_h,
                };
                let y1 = pad + self.brand_row_h + self.row_gap;
                let y2 = y1 + self.text_row_h + self.stats_gap;
                let w2 = self
                    .line2
                    .as_deref()
                    .map_or(0, |text| measure_header(text, self.scale));
                (
                    brand_box,
                    vec![
                        RectBox {
                            x: pad,
                            y: y1,
                            w: w1,
                            h: self.text_row_h,
                        },
                        RectBox {
                            x: pad,
                            y: y2,
                            w: w2,
                            h: self.text_row_h,
                        },
                    ],
                )
            }
        }
    }
}

/// Everything the renderer needs, measured and solved once.
struct SheetPlan {
    cell: u32,
    layout: SheetLayout,
}

fn plan_sheet(frame: &CanvasFrame, counts: &BTreeMap<&'static str, usize>) -> SheetPlan {
    let used_count = frame
        .mode()
        .colors()
        .iter()
        .filter(|color| counts.contains_key(color.code))
        .count();
    let header_spec = HeaderSpec::from_frame(frame, counts);
    let cell = resolve_cell_size(frame.width(), frame.height(), used_count, &header_spec);
    let layout = plan_layout(
        frame.width(),
        frame.height(),
        cell,
        used_count,
        &header_spec,
    );
    SheetPlan { cell, layout }
}

fn resolve_cell_size(
    grid_w: u32,
    grid_h: u32,
    legend_count: usize,
    header_spec: &HeaderSpec,
) -> u32 {
    let fits = |c: u32| layout_fits(&plan_layout(grid_w, grid_h, c, legend_count, header_spec));
    let mut c = 32;
    while c > 1 && !fits(c) {
        c -= 1;
    }
    c
}

fn layout_fits(layout: &SheetLayout) -> bool {
    layout.sheet_w <= MAX_SHEET_SIDE && layout.sheet_h <= MAX_SHEET_SIDE
}

struct SheetLayout {
    pad: u32,
    gap: u32,
    swatch: u32,
    section_gap: u32,
    header_gap: u32,
    content_w: u32,
    per_row: u32,
    legend_rows: u32,
    grid_px_w: u32,
    grid_px_h: u32,
    sheet_w: u32,
    sheet_h: u32,
    header: HeaderLayout,
}

fn legend_metrics(legend_count: usize, content_w: u32, swatch: u32, gap: u32) -> (u32, u32, u32) {
    let per_row = ((content_w + gap) / (swatch + gap)).max(1);
    if legend_count == 0 {
        return (per_row, 0, 0);
    }
    let rows = (legend_count as u32).div_ceil(per_row);
    let block_h = rows * (swatch + gap) - gap;
    (per_row, rows, block_h)
}

/// Sole source of the sheet's dimensions. For narrow grids carrying many colors,
/// expands the legend horizontally (up to `MAX_SHEET_SIDE`) before shrinking
/// `cell`, and wraps the header cleanly against the resulting `content_w`.
fn plan_layout(
    grid_w: u32,
    grid_h: u32,
    cell: u32,
    legend_count: usize,
    header_spec: &HeaderSpec,
) -> SheetLayout {
    let cell = cell.max(1);
    let grid_px_w = grid_w.saturating_add(2).saturating_mul(cell);
    let grid_px_h = grid_h.saturating_add(2).saturating_mul(cell);
    let pad = cell.max(16);
    let gap = (cell / 4).max(6);
    let swatch = (cell * 2).clamp(36, 64);
    let header_gap = pad / 2;
    let section_gap = if legend_count == 0 { 0 } else { pad };

    let mut header = HeaderLayout::plan(header_spec, grid_px_w);
    let base_w = grid_px_w.max(header.min_w);
    let mut content_w = base_w;
    let (mut per_row, mut legend_rows, mut legend_block_h) =
        legend_metrics(legend_count, content_w, swatch, gap);
    let compute_h = |hdr_h: u32, leg_h: u32| -> u32 {
        pad + hdr_h + header_gap + grid_px_h + section_gap + leg_h + pad
    };
    let mut sheet_h = compute_h(header.height, legend_block_h);

    // If the sheet only overflows vertically because a tall legend is squeezed
    // beneath a narrow grid, widen the sheet horizontally (still within the
    // 2048px cap) to keep bead cells readable.
    let max_content_w = MAX_SHEET_SIDE.saturating_sub(pad.saturating_mul(2));
    if legend_count > 0 && sheet_h > MAX_SHEET_SIDE && base_w < max_content_w {
        let max_per_row = ((max_content_w + gap) / (swatch + gap)).max(1);
        for candidate_cols in (per_row + 1)..=max_per_row {
            let needed_w = candidate_cols * (swatch + gap) - gap;
            let candidate_w = base_w.max(needed_w).min(max_content_w);
            let candidate_hdr = HeaderLayout::plan(header_spec, candidate_w);
            let candidate_w = candidate_w.max(candidate_hdr.min_w);
            if candidate_w > max_content_w {
                continue;
            }
            let (c_per_row, c_rows, c_block_h) =
                legend_metrics(legend_count, candidate_w, swatch, gap);
            let c_h = compute_h(candidate_hdr.height, c_block_h);
            if c_h <= MAX_SHEET_SIDE {
                content_w = candidate_w;
                header = candidate_hdr;
                per_row = c_per_row;
                legend_rows = c_rows;
                legend_block_h = c_block_h;
                sheet_h = c_h;
                break;
            }
        }
    }

    let _ = legend_block_h;
    let sheet_w = content_w + pad * 2;
    SheetLayout {
        pad,
        gap,
        swatch,
        section_gap,
        header_gap,
        content_w,
        per_row,
        legend_rows,
        grid_px_w,
        grid_px_h,
        sheet_w,
        sheet_h,
        header,
    }
}

/// Emergency path for grids so large that even `cell == 1` overflows.
/// Uses nearest-neighbor sampling to preserve crisp pixel edges.
fn downscale_to_fit(image: RgbImage) -> RgbImage {
    let (w, h) = (image.width(), image.height());
    let long = w.max(h);
    if long <= MAX_SHEET_SIDE || w == 0 || h == 0 {
        return image;
    }
    let scale = MAX_SHEET_SIDE as f32 / long as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&image, nw, nh, image::imageops::FilterType::Nearest)
}

/// Largest `(face, scale)` (with `1 <= scale <= max_scale`) that fits `text`
/// inside `max_w × max_h`.
fn fit_single_line(text: &str, max_w: u32, max_h: u32, max_scale: u32) -> Option<(PixelFace, u32)> {
    if text.is_empty() || max_w == 0 || max_h == 0 || max_scale == 0 {
        return None;
    }
    for scale in (1..=max_scale).rev() {
        for face in PixelFace::ALL_DESC {
            let h = face.height() * scale;
            if h > max_h {
                continue;
            }
            if let Some(w) = face.measure(text, scale)
                && w <= max_w
            {
                return Some((face, scale));
            }
        }
    }
    None
}

/// Largest `(face, scale, row_gap)` for a two-row stacked label (`top` over
/// `bottom`, e.g. `M` over `15`) at `scale` fitting inside `max_w × max_h`.
///
/// Only widens `row_gap` to `2` at `scale == 1` when `max_h` has at least 2 px
/// to spare so the gap between neighboring cells stays larger than the gap
/// between the two stacked rows of the same cell.
fn fit_stacked_pair(
    top: &str,
    bottom: &str,
    max_w: u32,
    max_h: u32,
    scale: u32,
) -> Option<(PixelFace, u32, u32)> {
    if scale == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let min_gap = scale;
    for face in PixelFace::ALL_DESC {
        let base_h = face.height() * scale * 2;
        let gap = if scale == 1 && face == PixelFace::Regular5x7 && base_h + 4 <= max_h {
            2
        } else if base_h + min_gap <= max_h {
            min_gap
        } else {
            continue;
        };
        if let (Some(wt), Some(wb)) = (face.measure(top, scale), face.measure(bottom, scale))
            && wt <= max_w
            && wb <= max_w
        {
            return Some((face, scale, gap));
        }
    }
    None
}

/// Placement chosen for a canonical MARD code inside a `cell × cell` box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodeLayout {
    Single {
        face: PixelFace,
        scale: u32,
    },
    /// 3-character code split into series letter (`&code[..1]`) above the two
    /// digits (`&code[1..]`), used on small/medium cells where horizontal text
    /// would shrink or crowd adjacent cells.
    Stacked {
        face: PixelFace,
        scale: u32,
        row_gap: u32,
    },
}

/// Pick a uniform, crisp pixel-font layout for `code` in a `cell × cell` box.
///
/// Reserves at least a 1 px border on every side (`safe = cell - 2`) whenever
/// possible so labels stay clear of 2 px black 10-bead major counting lines,
/// and extra horizontal/vertical breathing room at `scale = 2` so repeated
/// codes in adjacent same-color cells stay visually separated.
fn fit_code_layout(code: &str, cell: u32) -> Option<CodeLayout> {
    if code.is_empty() || cell == 0 {
        return None;
    }
    let safe = cell.saturating_sub(2);
    let safe_2x_h = cell.saturating_sub(6);
    let safe_2x_stack = cell.saturating_sub(4);
    let is_three_char_mard = code.len() == 3 && code.is_ascii();
    if is_three_char_mard {
        // Full-size cells (`cell >= 32`): fit all 3-char codes horizontally at
        // 2× pixel strokes while keeping >= 3 px horizontal margin per side
        // (>= 6 px between adjacent cells).
        if let Some((face, scale)) = fit_single_line("M28", safe_2x_h, safe, 2)
            && scale >= 2
        {
            return Some(CodeLayout::Single { face, scale });
        }
        // Medium & small cells (`cell < 32`, e.g. 64×64..128×128): stack `M`
        // over `28` so glyphs stay large with clear per-cell grouping.
        if let Some((face, scale, row_gap)) =
            fit_stacked_pair("M", "28", safe_2x_stack, safe_2x_stack, 2)
        {
            return Some(CodeLayout::Stacked {
                face,
                scale,
                row_gap,
            });
        }
        if let Some((face, scale, row_gap)) = fit_stacked_pair("M", "28", safe, safe, 1) {
            return Some(CodeLayout::Stacked {
                face,
                scale,
                row_gap,
            });
        }
        if let Some((face, scale, row_gap)) = fit_stacked_pair("M", "28", cell, cell, 1) {
            return Some(CodeLayout::Stacked {
                face,
                scale,
                row_gap,
            });
        }
        // Tightest cells (`cell <= 10`): fall back to exact horizontal fit if
        // this particular code fits strictly inside `cell × cell`.
        return fit_single_line(code, cell, cell, 1)
            .map(|(face, scale)| CodeLayout::Single { face, scale });
    }

    // 2-character codes (e.g. `H2`, `F5`, `M8`): uniform scale across all
    // 2-char codes based on worst-case width `"M8"`.
    if let Some((face, scale)) = fit_single_line("M8", safe_2x_h, safe, 2)
        && scale >= 2
    {
        return Some(CodeLayout::Single { face, scale });
    }
    if let Some((face, scale)) = fit_single_line("M8", safe, safe, 1) {
        return Some(CodeLayout::Single { face, scale });
    }
    fit_single_line(code, cell, cell, 1).map(|(face, scale)| CodeLayout::Single { face, scale })
}

/// Uniform crisp pixel-font layout shared by every 1-based outer ring index on
/// a sheet whose longest side is `max_index`.
fn fit_index_layout(max_index: u32, cell: u32) -> Option<(PixelFace, u32)> {
    if max_index == 0 || cell == 0 {
        return None;
    }
    let safe = cell.saturating_sub(2);
    // Worst-case index label width for `1..=max_index` (`MAX_SIZE = 128`, so
    // every 3-digit index starts with `'1'`).
    let sample = match max_index {
        1..=9 => "8",
        10..=99 => "88",
        100..=199 => "188",
        200..=999 => "888",
        _ => return None,
    };
    fit_single_line(sample, safe, safe, 2).or_else(|| fit_single_line(sample, cell, cell, 1))
}

fn draw_code_label(
    image: &mut RgbImage,
    code: &str,
    layout: CodeLayout,
    cell_box: RectBox,
    rgb: [u8; 3],
) {
    match layout {
        CodeLayout::Single { face, scale } => {
            draw_ascii_centered(image, face, scale, code, cell_box, rgb);
        }
        CodeLayout::Stacked {
            face,
            scale,
            row_gap,
        } => {
            let (top, bottom) = code.split_at(1);
            let row_h = face.height() * scale;
            let total_h = row_h * 2 + row_gap;
            let start_y = cell_box.y + cell_box.h.saturating_sub(total_h) / 2;
            draw_ascii_centered(
                image,
                face,
                scale,
                top,
                RectBox {
                    x: cell_box.x,
                    y: start_y,
                    w: cell_box.w,
                    h: row_h,
                },
                rgb,
            );
            draw_ascii_centered(
                image,
                face,
                scale,
                bottom,
                RectBox {
                    x: cell_box.x,
                    y: start_y + row_h + row_gap,
                    w: cell_box.w,
                    h: row_h,
                },
                rgb,
            );
        }
    }
}

/// Precomputed render properties for one canonical bead code.
#[derive(Clone, Copy)]
struct CodeRender {
    rgb: [u8; 3],
    ink: [u8; 3],
    label: Option<CodeLayout>,
}

impl CodeRender {
    fn new(color: &Color, cell: u32) -> Self {
        Self {
            rgb: color.rgb,
            ink: contrast_text_rgb(color.rgb),
            label: fit_code_layout(color.code, cell),
        }
    }
}

/// Bead-boundary indices in `0..=n`: outer edges plus every `every` beads
/// expanding from the middle pixel.
fn major_line_bounds(n: u32, every: u32) -> Vec<u32> {
    if n == 0 {
        return Vec::new();
    }
    let every = every.max(1);
    let center = n / 2;
    let mut bounds = vec![0, center, n];
    let mut right = center;
    while right + every <= n {
        right += every;
        bounds.push(right);
    }
    let mut left = center;
    while left >= every {
        left -= every;
        bounds.push(left);
    }
    bounds.sort_unstable();
    bounds.dedup();
    bounds
}

fn contrast_text_rgb(bg: [u8; 3]) -> [u8; 3] {
    let lum = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;
    if lum >= LUMINANCE_THRESHOLD {
        [0, 0, 0]
    } else {
        [255, 255, 255]
    }
}

struct LogoRgba {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

fn sheet_logo() -> &'static LogoRgba {
    static LOGO: OnceLock<LogoRgba> = OnceLock::new();
    LOGO.get_or_init(|| {
        let img = image::load_from_memory(LOGO_PNG_BYTES)
            .expect("embedded xiaohongshu logo")
            .to_rgba8();
        LogoRgba {
            width: img.width(),
            height: img.height(),
            data: img.into_raw(),
        }
    })
}

fn logo_dest_size(logo: &LogoRgba, logo_h: u32) -> (u32, u32) {
    let logo_w = if logo.height == 0 {
        logo_h
    } else {
        ((logo.width as f32) * (logo_h as f32 / logo.height as f32))
            .round()
            .max(1.0) as u32
    };
    (logo_w, logo_h)
}

fn blit_logo(image: &mut RgbImage, logo: &LogoRgba, dest_x: u32, dest_y: u32, dest_h: u32) -> u32 {
    if logo.width == 0 || logo.height == 0 || dest_h == 0 {
        return 0;
    }
    let scale = dest_h as f32 / logo.height as f32;
    let dest_w = ((logo.width as f32) * scale).round().max(1.0) as u32;
    for dy in 0..dest_h {
        for dx in 0..dest_w {
            let sx = ((dx as f32 + 0.5) / scale).floor() as u32;
            let sy = ((dy as f32 + 0.5) / scale).floor() as u32;
            if sx >= logo.width || sy >= logo.height {
                continue;
            }
            let si = ((sy * logo.width + sx) * 4) as usize;
            blend_rgba(
                image,
                dest_x + dx,
                dest_y + dy,
                [
                    logo.data[si],
                    logo.data[si + 1],
                    logo.data[si + 2],
                    logo.data[si + 3],
                ],
            );
        }
    }
    dest_w
}

fn draw_header(image: &mut RgbImage, header: &HeaderLayout, pad: u32, content_w: u32) {
    let (brand_box, stats_boxes) = header.element_boxes(pad, content_w);
    let logo = sheet_logo();
    let logo_y = brand_box.y + brand_box.h.saturating_sub(header.logo_h) / 2;
    let drawn_logo_w = blit_logo(image, logo, brand_box.x, logo_y, header.logo_h);
    debug_assert_eq!(drawn_logo_w, header.logo_w);
    let brand_text_y = brand_box.y + brand_box.h.saturating_sub(header.text_row_h) / 2;
    draw_header_text(
        image,
        BRAND_NAME,
        brand_box.x + drawn_logo_w + header.brand_gap,
        brand_text_y,
        header.scale,
        INK_RGB,
    );
    debug_assert_eq!(
        brand_box.w,
        header.logo_w + header.brand_gap + header.brand_text_w
    );
    draw_header_text(
        image,
        &header.line1,
        stats_boxes[0].x,
        stats_boxes[0].y,
        header.scale,
        INK_RGB,
    );
    if let (Some(line2), Some(box2)) = (header.line2.as_deref(), stats_boxes.get(1)) {
        draw_header_text(image, line2, box2.x, box2.y, header.scale, INK_RGB);
    }
}

fn blend_rgba(image: &mut RgbImage, x: u32, y: u32, src: [u8; 4]) {
    if x >= image.width() || y >= image.height() {
        return;
    }
    let a = f32::from(src[3]) / 255.0;
    if a <= 0.0 {
        return;
    }
    let inv = 1.0 - a;
    let pixel = image.get_pixel_mut(x, y);
    for (i, src_c) in src.iter().take(3).enumerate() {
        pixel.0[i] = (f32::from(*src_c) * a + f32::from(pixel.0[i]) * inv).round() as u8;
    }
}

fn fill_rect(image: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, rgb: [u8; 3]) {
    let x1 = x1.min(image.width());
    let y1 = y1.min(image.height());
    for y in y0..y1 {
        for x in x0..x1 {
            image.put_pixel(x, y, Rgb(rgb));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        canvas::{BrushSize, Canvas, PixelUpdate},
        palette::PaletteMode,
        pixel_font,
    };

    fn sheet_plan(c: &Canvas) -> SheetPlan {
        plan_sheet(&c.frame(), &counts(&c.frame()))
    }

    /// Cell edge, page pad and grid origin of the sheet for this canvas.
    fn origins(c: &Canvas) -> (u32, u32, u32) {
        let plan = sheet_plan(c);
        let pad = plan.layout.pad;
        (
            plan.cell,
            pad,
            pad + plan.layout.header.height + plan.layout.header_gap,
        )
    }

    fn boxes_overlap(a: RectBox, b: RectBox) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn shape_codes_drive_chart_counts_not_just_rgb() {
        let mut white = Canvas::new(8, 8, PaletteMode::Colors221).unwrap();
        white.paint_line(0, 0, 7, 0, "F5", BrushSize::One).unwrap();
        assert_eq!(
            counts(&white.frame()),
            BTreeMap::from([("F5", 8), ("H2", 56)])
        );

        let mut empty = Canvas::new_empty(8, 8, PaletteMode::Colors221).unwrap();
        empty.paint_line(0, 0, 7, 0, "F5", BrushSize::One).unwrap();
        assert_eq!(counts(&empty.frame()), BTreeMap::from([("F5", 8)]));

        empty.flood_fill(0, 1, "H2").unwrap();
        assert_eq!(
            counts(&empty.frame()),
            BTreeMap::from([("F5", 8), ("H2", 56)])
        );
    }

    #[test]
    fn chart_counts_final_beads_and_leaves_empty_cells_unlabelled() {
        let mut c = Canvas::new_empty(3, 1, PaletteMode::Colors221).unwrap();
        c.paint(
            &[
                PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "H2".into(),
                },
                PixelUpdate {
                    x: 1,
                    y: 0,
                    color: "纯黑".into(),
                },
            ],
            BrushSize::One,
        )
        .unwrap();
        assert_eq!(counts(&c.frame()), BTreeMap::from([("H2", 1), ("H7", 1)]));
        let im = decode(&c);
        let (cell, pad, origin_y) = origins(&c);
        let inset = |x: u32, y: u32| {
            let x0 = pad + (x + 1) * cell;
            let y0 = origin_y + (y + 1) * cell;
            (x0 + 3, y0 + 3, x0 + cell - 3, y0 + cell - 3)
        };
        let (x0, y0, x1, y1) = inset(2, 0);
        assert!((y0..y1).all(|y| (x0..x1).all(|x| im.get_pixel(x, y).0 == [255; 3])));
        let (x0, y0, x1, y1) = inset(0, 0);
        assert!((y0..y1).any(|y| (x0..x1).any(|x| im.get_pixel(x, y).0 == [0, 0, 0])));
        let (x0, y0, x1, y1) = inset(1, 0);
        assert!((y0..y1).any(|y| (x0..x1).any(|x| im.get_pixel(x, y).0 == [255, 255, 255])));
        c.paint(
            &[PixelUpdate {
                x: 1,
                y: 0,
                color: "-".into(),
            }],
            BrushSize::One,
        )
        .unwrap();
        assert_eq!(counts(&c.frame()), BTreeMap::from([("H2", 1)]));
    }

    #[test]
    fn index_legend_and_counting_lines_follow_the_sheet_layout() {
        let mut c = Canvas::new_empty(3, 1, PaletteMode::Colors221).unwrap();
        c.paint(
            &[
                PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "H2".into(),
                },
                PixelUpdate {
                    x: 1,
                    y: 0,
                    color: "H7".into(),
                },
            ],
            BrushSize::One,
        )
        .unwrap();
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let (cell, pad, origin_y) = origins(&c);
        assert_eq!(im.get_pixel(pad + 4, origin_y + cell + 4).0, INDEX_RGB);
        let line_x = pad + cell - 1;
        assert_eq!(
            im.get_pixel(line_x, origin_y + cell + cell / 2).0,
            MAJOR_LINE_RGB
        );
        let swatch = (cell * 2).clamp(36, 64);
        let gap = (cell / 4).max(6);
        let legend_top = origin_y + (1 + 2) * cell + pad;
        assert_eq!(
            im.get_pixel(pad + 4, legend_top + 4).0,
            crate::palette::resolve_color(PaletteMode::Colors221, "H2")
                .unwrap()
                .rgb
        );
        assert_eq!(
            im.get_pixel(pad + swatch + gap + 4, legend_top + 4).0,
            [0, 0, 0]
        );
        assert!(
            (pad..pad + plan.layout.header.height)
                .any(|y| (pad..pad + 80).any(|x| im.get_pixel(x, y).0 != [255; 3]))
        );
    }

    #[test]
    fn pixel_fonts_cover_all_header_and_palette_glyphs() {
        for ch in "尺寸色板总颜色数拼豆×/MARD豆图工坊() 0123456789".chars() {
            assert!(
                pixel_font::has_header_glyph(ch),
                "missing header glyph {ch}"
            );
        }
        for face in PixelFace::ALL_DESC {
            for ch in "()0123456789".chars() {
                assert!(face.glyph(ch).is_some(), "{face:?} missing {ch}");
            }
            for mode in [
                PaletteMode::Colors24,
                PaletteMode::Colors144,
                PaletteMode::Colors221,
            ] {
                for color in mode.colors() {
                    for ch in color.code.chars() {
                        assert!(
                            face.glyph(ch).is_some(),
                            "{face:?} missing {ch} in {}",
                            color.code
                        );
                    }
                }
            }
        }
        assert_eq!(major_line_bounds(20, 10), vec![0, 10, 20]);
        assert_eq!(major_line_bounds(15, 10), vec![0, 7, 15]);
        assert_eq!(major_line_bounds(30, 10), vec![0, 5, 15, 25, 30]);
        assert!(major_line_bounds(0, 10).is_empty());
        assert_eq!(contrast_text_rgb([0; 3]), [255; 3]);
        assert_eq!(contrast_text_rgb([255; 3]), [0; 3]);

        let c = Canvas::new_empty(1, 1, PaletteMode::Colors24).unwrap();
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let (cell, pad, _) = origins(&c);
        assert!(im.width() > (1 + 2) * cell + pad);
        assert!(counts(&c.frame()).is_empty());
        assert!((0..im.width()).any(|x| {
            (pad..pad + plan.layout.header.height).any(|y| {
                let p = im.get_pixel(x, y).0;
                p[0] > 200 && p[1] < 80 && p[2] < 100
            })
        }));
    }

    #[test]
    fn header_wraps_on_small_sheets_and_never_overlaps_logo() {
        for (w, h) in [
            (1, 1),
            (3, 3),
            (6, 6),
            (8, 8),
            (10, 10),
            (12, 12),
            (16, 16),
            (20, 20),
            (24, 24),
            (32, 32),
            (64, 64),
            (104, 104),
            (128, 128),
        ] {
            let mut c = Canvas::new(w, h, PaletteMode::Colors221).unwrap();
            c.paint_line(0, 0, w as i32 - 1, 0, "F5", BrushSize::One)
                .unwrap();
            let plan = sheet_plan(&c);
            let layout = &plan.layout;
            let (brand_box, stats_boxes) =
                layout.header.element_boxes(layout.pad, layout.content_w);

            // Brand box and every stats row lie inside the padded header box.
            for bx in std::iter::once(brand_box).chain(stats_boxes.iter().copied()) {
                assert!(bx.x >= layout.pad, "{w}x{h}: left overflow {bx:?}");
                assert!(
                    bx.x + bx.w <= layout.sheet_w - layout.pad,
                    "{w}x{h}: right overflow {bx:?} vs sheet_w={} pad={}",
                    layout.sheet_w,
                    layout.pad
                );
                assert!(bx.y >= layout.pad, "{w}x{h}: top overflow {bx:?}");
                assert!(
                    bx.y + bx.h <= layout.pad + layout.header.height,
                    "{w}x{h}: bottom overflow {bx:?} vs header_h={}",
                    layout.header.height
                );
            }
            // Brand mark never collides with any stats line, and stats lines never collide.
            for &sb in &stats_boxes {
                assert!(
                    !boxes_overlap(brand_box, sb),
                    "{w}x{h}: brand {brand_box:?} overlaps stats {sb:?}"
                );
            }
            if stats_boxes.len() == 2 {
                assert!(
                    !boxes_overlap(stats_boxes[0], stats_boxes[1]),
                    "{w}x{h}: stats lines overlap: {stats_boxes:?}"
                );
            }

            // Tiny sheets wrap into multiple rows instead of forcing a single 700px line.
            if w <= 16 {
                assert_ne!(
                    layout.header.mode,
                    HeaderMode::SingleRow,
                    "{w}x{h} should wrap header instead of single row"
                );
            }
            // Wide sheets keep the compact single-row header.
            if w >= 32 {
                assert_eq!(
                    layout.header.mode,
                    HeaderMode::SingleRow,
                    "{w}x{h} should stay single row"
                );
            }

            // Verify actual rendered header pixels stay inside horizontal padding.
            let im = decode(&c);
            let min_y = layout.pad + layout.header.height + layout.header_gap;
            let header_right = ink_right_in_rows(&im, 0..min_y).expect("header ink");
            assert!(
                header_right < im.width() - layout.pad,
                "{w}x{h}: rendered header pixel at x={header_right} touched right pad"
            );
        }
    }

    #[test]
    fn three_char_codes_stack_on_small_cells_and_stay_horizontal_on_large_cells() {
        // Full-size 32×32 sheet (cell = 32): 3-char code stays single-line at 2×
        // with at least 3 px horizontal margin per side (`Tiny3x5 × 2`: M28 = 26 px).
        assert_eq!(
            fit_code_layout("M15", 32),
            Some(CodeLayout::Single {
                face: PixelFace::Tiny3x5,
                scale: 2,
            })
        );
        // Medium/small cells (incl. 64×64 at cell=28 down to 128×128): stack `M` over `15`.
        assert_eq!(
            fit_code_layout("M15", 28),
            Some(CodeLayout::Stacked {
                face: PixelFace::Tiny3x5,
                scale: 2,
                row_gap: 2,
            })
        );
        for cell in [11, 12, 13, 15, 16, 20, 24, 27, 28, 30, 31] {
            assert!(
                matches!(
                    fit_code_layout("M15", cell),
                    Some(CodeLayout::Stacked { .. })
                ),
                "expected stacked M15 at cell={cell}, got {:?}",
                fit_code_layout("M15", cell)
            );
        }
        // 2-char codes stay single-line.
        assert!(matches!(
            fit_code_layout("H2", 13),
            Some(CodeLayout::Single { .. })
        ));
        // On a 128×128 sheet with `M15`, both top (`M`) and bottom (`15`) halves carry solid ink.
        let mut c = Canvas::new_empty(128, 128, PaletteMode::Colors221).unwrap();
        c.paint(
            &[PixelUpdate {
                x: 6,
                y: 6,
                color: "M15".into(),
            }],
            BrushSize::One,
        )
        .unwrap();
        let (cell, pad, origin_y) = origins(&c);
        let im = decode(&c);
        let fill = crate::palette::resolve_color(PaletteMode::Colors221, "M15")
            .unwrap()
            .rgb;
        let expected_ink = contrast_text_rgb(fill);
        let x0 = pad + 7 * cell;
        let y0 = origin_y + 7 * cell;
        let mid_y = y0 + cell / 2;
        let mut top_ink = 0usize;
        let mut bot_ink = 0usize;
        for y in y0..y0 + cell {
            for x in x0..x0 + cell {
                let p = im.get_pixel(x, y).0;
                // Strictly binary: every pixel in the cell is either exact fill or exact ink.
                assert!(
                    p == fill || p == expected_ink,
                    "anti-aliased fringe pixel {p:?} at ({x}, {y}) on fill {fill:?}"
                );
                if p == expected_ink {
                    if y < mid_y {
                        top_ink += 1;
                    } else {
                        bot_ink += 1;
                    }
                }
            }
        }
        assert!(top_ink > 0, "stacked top letter M missing");
        assert!(bot_ink > 0, "stacked bottom digits 15 missing");
    }

    #[test]
    fn sheet_stays_within_xhs_cap_and_codes_fit_cells() {
        assert!(fit_code_layout("A12", 20).is_some());
        assert_eq!(fit_code_layout("A12", 2), None);

        // Typical XHS grid: 104×104 with a legend.
        let mut c = Canvas::new(104, 104, PaletteMode::Colors221).unwrap();
        c.paint_line(0, 0, 103, 0, "F5", BrushSize::One).unwrap();
        let im = decode(&c);
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);
    }

    fn decode(c: &Canvas) -> RgbImage {
        image::load_from_memory(&encode_png(&c.frame()).unwrap())
            .unwrap()
            .to_rgb8()
    }

    fn index_band_bounds(im: &RgbImage) -> (u32, u32, u32, u32) {
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0, 0);
        for y in 0..im.height() {
            for x in 0..im.width() {
                if im.get_pixel(x, y).0 == INDEX_RGB {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        (min_x, min_y, max_x, max_y)
    }

    fn bottom_margin_to(im: &RgbImage, top: u32) -> u32 {
        let content_bottom = (top..im.height())
            .rev()
            .find(|&y| (0..im.width()).any(|x| im.get_pixel(x, y).0 != PAGE_RGB))
            .map(|y| y + 1)
            .unwrap_or(top);
        im.height() - content_bottom
    }

    fn ink_right_in_rows(im: &RgbImage, rows: std::ops::Range<u32>) -> Option<u32> {
        let mut right = None;
        for y in rows {
            for x in 0..im.width() {
                if im.get_pixel(x, y).0 != PAGE_RGB {
                    right = Some(right.map_or(x, |r: u32| r.max(x)));
                }
            }
        }
        right
    }

    #[test]
    fn narrow_grid_with_many_codes_keeps_cells_readable() {
        let mode = PaletteMode::Colors221;
        let mut c = Canvas::new_empty(12, 16, mode).unwrap();
        let updates: Vec<PixelUpdate> = mode
            .colors()
            .iter()
            .take(180)
            .enumerate()
            .map(|(i, color)| PixelUpdate {
                x: (i % 12) as i32,
                y: (i / 12) as i32,
                color: color.code.to_string(),
            })
            .collect();
        c.paint(&updates, BrushSize::One).unwrap();
        assert_eq!(counts(&c.frame()).len(), 180);

        let im = decode(&c);
        let (min_x, min_y, max_x, _) = index_band_bounds(&im);
        let cell = (max_x - min_x + 1) / (12 + 2);
        assert!(
            cell >= 16,
            "12×16 with 180 codes collapsed the cells to {cell}px"
        );
        assert!(im.width() <= MAX_SHEET_SIDE, "width {}", im.width());
        assert!(im.height() <= MAX_SHEET_SIDE, "height {}", im.height());
        let header_right = ink_right_in_rows(&im, 0..min_y).expect("header ink");
        let header_margin = im.width() - (header_right + 1);
        assert!(
            header_margin >= min_x,
            "header was clipped: {header_margin}px right margin, pad {min_x}px"
        );
    }

    #[test]
    fn legend_bottom_margin_matches_page_padding() {
        let mut c = Canvas::new_empty(8, 8, PaletteMode::Colors221).unwrap();
        c.paint(
            &[
                PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "A1".into(),
                },
                PixelUpdate {
                    x: 1,
                    y: 0,
                    color: "B5".into(),
                },
                PixelUpdate {
                    x: 2,
                    y: 0,
                    color: "F5".into(),
                },
            ],
            BrushSize::One,
        )
        .unwrap();
        let im = decode(&c);
        let (min_x, _, _, max_y) = index_band_bounds(&im);
        let pad = min_x;
        let grid_bottom = max_y + 1;
        assert!(im.height() > grid_bottom + pad);
        assert_eq!(bottom_margin_to(&im, grid_bottom), pad);
    }

    #[test]
    fn empty_canvas_reserves_no_legend_height() {
        let c = Canvas::new_empty(16, 16, PaletteMode::Colors221).unwrap();
        let im = decode(&c);
        let (min_x, min_y, max_x, max_y) = index_band_bounds(&im);
        let pad = min_x;
        let grid_bottom = max_y + 1;

        assert_eq!(bottom_margin_to(&im, grid_bottom), pad);
        assert!(
            (grid_bottom..im.height())
                .all(|y| (0..im.width()).all(|x| im.get_pixel(x, y).0 == PAGE_RGB))
        );
        assert!((0..min_y).any(|y| (0..im.width()).any(|x| im.get_pixel(x, y).0 != PAGE_RGB)));
        assert!(
            (min_y..grid_bottom)
                .any(|y| (min_x..max_x + 1).any(|x| im.get_pixel(x, y).0 == MAJOR_LINE_RGB))
        );
        let cell = (max_x - min_x + 1) / (16 + 2);
        assert_eq!(max_x - min_x + 1, (16 + 2) * cell);
        assert_eq!(max_y - min_y + 1, (16 + 2) * cell);
    }

    #[test]
    fn large_grid_is_downscaled_to_cap() {
        let spec = HeaderSpec {
            full: "尺寸 3000×8 / 色板 MARD 24  /  总颜色数 2 / 总拼豆数 16".into(),
            part_a: "尺寸 3000×8 / 色板 MARD 24".into(),
            part_b: "总颜色数 2 / 总拼豆数 16".into(),
        };
        let cell = resolve_cell_size(3000, 8, 2, &spec);
        assert_eq!(cell, 1);
        let wide = RgbImage::from_pixel(3000, 8, Rgb(PAGE_RGB));
        let fitted = downscale_to_fit(wide);
        assert!(fitted.width() <= MAX_SHEET_SIDE);
        assert!(fitted.height() <= MAX_SHEET_SIDE);

        let mut c = Canvas::new(128, 128, PaletteMode::Colors221).unwrap();
        c.paint_line(0, 0, 127, 0, "F5", BrushSize::One).unwrap();
        let im = decode(&c);
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);
    }

    fn canvas_cycling(width: u32, height: u32, used: usize) -> Canvas {
        let mode = PaletteMode::Colors221;
        let mut c = Canvas::new(width, height, mode).unwrap();
        let colors = mode.colors();
        let updates: Vec<PixelUpdate> = (0..(width * height))
            .map(|i| PixelUpdate {
                x: (i % width) as i32,
                y: (i / width) as i32,
                color: colors[(i as usize) % used].code.to_string(),
            })
            .collect();
        c.paint(&updates, BrushSize::One).unwrap();
        c
    }

    #[test]
    fn legend_count_stays_inside_the_swatch() {
        let c = Canvas::new(128, 128, PaletteMode::Colors221).unwrap();
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let layout = plan.layout;
        assert_eq!(layout.swatch, 36, "expected a minimum-width legend swatch");
        let legend_top = layout.pad
            + layout.header.height
            + layout.header_gap
            + layout.grid_px_h
            + layout.section_gap;
        let swatch_x0 = layout.pad;
        let swatch_x1 = swatch_x0 + layout.swatch;
        for y in legend_top..legend_top + layout.swatch {
            for x in swatch_x1..swatch_x1 + layout.gap {
                assert_eq!(
                    im.get_pixel(x, y).0,
                    PAGE_RGB,
                    "count text bled into the legend gap at ({x}, {y})"
                );
            }
            for x in (swatch_x0 - layout.gap)..swatch_x0 {
                assert_eq!(
                    im.get_pixel(x, y).0,
                    PAGE_RGB,
                    "count text bled into the page padding at ({x}, {y})"
                );
            }
        }
        let count_top = legend_top + layout.swatch / 2;
        let count_ink = (count_top..legend_top + layout.swatch)
            .any(|y| (swatch_x0..swatch_x1).any(|x| im.get_pixel(x, y).0 == [0, 0, 0]));
        assert!(
            count_ink,
            "the (16384) count was not drawn in the lower half of the swatch"
        );
    }

    #[test]
    fn full_color_grid_keeps_codes_and_three_digit_index_inside_cells() {
        let mode = PaletteMode::Colors221;
        let colors = mode.colors();
        let c = canvas_cycling(128, 128, colors.len());
        assert_eq!(counts(&c.frame()).len(), colors.len());
        let plan = sheet_plan(&c);
        let im = decode(&c);
        assert!(im.width() <= MAX_SHEET_SIDE, "width {}", im.width());
        assert!(im.height() <= MAX_SHEET_SIDE, "height {}", im.height());

        let cell = plan.cell;
        let pad = plan.layout.pad;
        let origin_y = pad + plan.layout.header.height + plan.layout.header_gap;
        let grid_w = c.frame().width();
        let grid_h = c.frame().height();
        for gy in 0..grid_h {
            for gx in 0..grid_w {
                let fill = colors[((gy * grid_w + gx) as usize) % colors.len()].rgb;
                let ink = contrast_text_rgb(fill);
                let x0 = pad + (gx + 1) * cell;
                let y0 = origin_y + (gy + 1) * cell;
                let mut inked = false;
                for y in y0..y0 + cell {
                    for x in x0..x0 + cell {
                        let p = im.get_pixel(x, y).0;
                        // Every non-counting-line pixel is strictly fill or solid ink.
                        assert!(
                            p == fill || p == ink || p == MAJOR_LINE_RGB,
                            "non-binary pixel {p:?} at ({x},{y}) in cell ({gx},{gy})"
                        );
                        if p == ink && p != MAJOR_LINE_RGB {
                            inked = true;
                        } else if p == ink && p == MAJOR_LINE_RGB {
                            // Strictly interior pixel (away from 1px border major line).
                            if x > x0 && x + 1 < x0 + cell && y > y0 && y + 1 < y0 + cell {
                                inked = true;
                            }
                        }
                    }
                }
                assert!(inked, "cell ({gx}, {gy}) lost its code");
            }
        }
        for (gx, gy) in [
            (0, 0),
            (grid_w + 1, 0),
            (0, grid_h + 1),
            (grid_w + 1, grid_h + 1),
        ] {
            let x0 = pad + gx * cell;
            let y0 = origin_y + gy * cell;
            for y in y0..y0 + cell {
                for x in x0..x0 + cell {
                    let p = im.get_pixel(x, y).0;
                    assert!(
                        p == INDEX_RGB || p == MAJOR_LINE_RGB,
                        "index text bled into the corner cell at ({x}, {y})"
                    );
                }
            }
        }
        for gx in 1..=grid_w {
            for gy in [0, grid_h + 1] {
                let x0 = pad + gx * cell;
                let y0 = origin_y + gy * cell;
                let inked = (y0..y0 + cell)
                    .any(|y| (x0..x0 + cell).any(|x| im.get_pixel(x, y).0 == [255, 255, 255]));
                assert!(inked, "index cell ({gx}, {gy}) lost its number");
            }
        }
        for gy in 1..=grid_h {
            for gx in [0, grid_w + 1] {
                let x0 = pad + gx * cell;
                let y0 = origin_y + gy * cell;
                let inked = (y0..y0 + cell)
                    .any(|y| (x0..x0 + cell).any(|x| im.get_pixel(x, y).0 == [255, 255, 255]));
                assert!(inked, "index cell ({gx}, {gy}) lost its number");
            }
        }
        let swatch = plan.layout.swatch;
        let legend_gap = plan.layout.gap;
        let legend_top = origin_y + plan.layout.grid_px_h + plan.layout.section_gap;
        for i in 0..colors.len() {
            let col = i as u32 % plan.layout.per_row;
            if col + 1 >= plan.layout.per_row {
                continue;
            }
            let row = i as u32 / plan.layout.per_row;
            let x0 = pad + col * (swatch + legend_gap);
            let y0 = legend_top + row * (swatch + legend_gap);
            for y in y0..y0 + swatch {
                for x in (x0 + swatch)..(x0 + swatch + legend_gap) {
                    assert_eq!(
                        im.get_pixel(x, y).0,
                        PAGE_RGB,
                        "legend ink in the swatch gap at ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn narrow_tall_full_color_sheet_widens_legend_and_keeps_index_in_bounds() {
        let mode = PaletteMode::Colors221;
        let c = canvas_cycling(2, 127, mode.colors().len());
        assert_eq!(counts(&c.frame()).len(), mode.colors().len());
        let plan = sheet_plan(&c);
        assert!(
            plan.cell >= 12,
            "expected legend widening to keep cell >= 12px, got {}",
            plan.cell
        );
        let im = decode(&c);
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);

        let cell = plan.cell;
        let pad = plan.layout.pad;
        let origin_y = pad + plan.layout.header.height + plan.layout.header_gap;
        let grid_w = c.frame().width();
        let grid_h = c.frame().height();
        for y in origin_y..(origin_y + (grid_h + 2) * cell) {
            assert_eq!(
                im.get_pixel(pad - 1, y).0,
                PAGE_RGB,
                "ink bled into the left page margin at y={y}"
            );
        }
        for (gx, gy) in [
            (0, 0),
            (grid_w + 1, 0),
            (0, grid_h + 1),
            (grid_w + 1, grid_h + 1),
        ] {
            let x0 = pad + gx * cell;
            let y0 = origin_y + gy * cell;
            for y in y0..y0 + cell {
                for x in x0..x0 + cell {
                    let p = im.get_pixel(x, y).0;
                    assert!(p == INDEX_RGB || p == MAJOR_LINE_RGB);
                }
            }
        }
        for gy in [100u32, grid_h] {
            let x0 = pad;
            let y0 = origin_y + gy * cell;
            let inked = (y0..y0 + cell)
                .any(|y| (x0..x0 + cell).any(|x| im.get_pixel(x, y).0 == [255, 255, 255]));
            assert!(inked, "3-digit index {gy} was not drawn");
        }
    }

    #[test]
    fn adjacent_h2_cells_render_identical_ink() {
        let mode = PaletteMode::Colors221;
        let c = Canvas::new(12, 12, mode).unwrap();
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let fill = crate::palette::resolve_color(mode, "H2").unwrap().rgb;
        let cell = plan.cell;
        let origin_y = plan.layout.pad + plan.layout.header.height + plan.layout.header_gap;
        let ink = |gx: u32, gy: u32| -> Vec<Vec<bool>> {
            let x0 = plan.layout.pad + (gx + 1) * cell;
            let y0 = origin_y + (gy + 1) * cell;
            (0..cell)
                .map(|dy| {
                    (0..cell)
                        .map(|dx| im.get_pixel(x0 + dx, y0 + dy).0 != fill)
                        .collect()
                })
                .collect()
        };
        let left = ink(1, 2);
        let right = ink(2, 2);
        assert!(left.iter().flatten().any(|v| *v));
        assert_eq!(left, right);
    }

    #[test]
    fn bead_code_stays_strictly_inside_cell_with_border_clearance() {
        let mode = PaletteMode::Colors221;
        let mut c = Canvas::new_empty(128, 128, mode).unwrap();
        let (gx, gy) = (6u32, 6u32);
        c.paint(
            &[PixelUpdate {
                x: gx as i32,
                y: gy as i32,
                color: "A12".into(),
            }],
            BrushSize::One,
        )
        .unwrap();
        let plan = sheet_plan(&c);
        assert!(plan.cell <= 16, "expected a tight cell, got {}", plan.cell);
        let im = decode(&c);
        let cell = plan.cell;
        let x0 = plan.layout.pad + (gx + 1) * cell;
        let y0 =
            plan.layout.pad + plan.layout.header.height + plan.layout.header_gap + (gy + 1) * cell;
        let fill = crate::palette::resolve_color(mode, "A12").unwrap().rgb;
        for y in y0..y0 + cell {
            for x in x0..x0 + cell {
                if x == x0 || x + 1 == x0 + cell || y == y0 || y + 1 == y0 + cell {
                    assert_eq!(
                        im.get_pixel(x, y).0,
                        fill,
                        "code ink touched 1px cell border at ({x}, {y})"
                    );
                }
            }
        }
        for y in (y0 - 2)..(y0 + cell + 2) {
            for x in (x0 - 2)..(x0 + cell + 2) {
                if (x0..x0 + cell).contains(&x) && (y0..y0 + cell).contains(&y) {
                    continue;
                }
                assert_eq!(im.get_pixel(x, y).0, PAGE_RGB);
            }
        }
    }

    #[test]
    fn bead_cells_are_filled_from_their_canonical_code() {
        let mode = PaletteMode::Colors221;
        let mut c = Canvas::new_empty(4, 4, mode).unwrap();
        c.paint(
            &[
                PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "F5".into(),
                },
                PixelUpdate {
                    x: 1,
                    y: 0,
                    color: "A12".into(),
                },
                PixelUpdate {
                    x: 2,
                    y: 0,
                    color: "H2".into(),
                },
            ],
            BrushSize::One,
        )
        .unwrap();
        let (cell, pad, origin_y) = origins(&c);
        let im = decode(&c);
        let inset = |gx: u32| (pad + (gx + 1) * cell + 2, origin_y + cell + 2);
        for (gx, code) in [(0u32, "F5"), (1, "A12"), (2, "H2")] {
            let (x, y) = inset(gx);
            assert_eq!(
                im.get_pixel(x, y).0,
                crate::palette::resolve_color(mode, code).unwrap().rgb
            );
        }
        let (h2_x, h2_y) = inset(2);
        assert_ne!(im.get_pixel(h2_x, h2_y).0, PAGE_RGB);
        let (space_x, space_y) = inset(3);
        assert_eq!(im.get_pixel(space_x, space_y).0, PAGE_RGB);
    }

    #[test]
    fn tight_index_and_code_labels_skip_instead_of_overflowing() {
        // Every 3-digit index up to 128 fits strictly inside even a 10px cell.
        let (face, scale) = fit_index_layout(128, 10).expect("128 fits 10px cell");
        assert!(face.measure("128", scale).unwrap() <= 10);
        assert!(face.height() * scale <= 10);
        // Smaller than 10px: skipped cleanly instead of overflowing.
        assert_eq!(fit_index_layout(128, 9), None);
        assert_eq!(fit_index_layout(128, 4), None);
        assert_eq!(fit_code_layout("A12", 4), None);
        assert_eq!(fit_code_layout("M15", 8), None);
    }

    #[test]
    fn outer_ring_indices_share_uniform_glyph_height_across_digit_lengths() {
        let c = Canvas::new_empty(128, 128, PaletteMode::Colors221).unwrap();
        let (cell, pad, origin_y) = origins(&c);
        let im = decode(&c);
        let ink_span_y = |gx: u32| -> (u32, u32) {
            let x0 = pad + gx * cell;
            let (mut min_y, mut max_y) = (u32::MAX, 0u32);
            for dy in 0..cell {
                for dx in 0..cell {
                    if im.get_pixel(x0 + dx, origin_y + dy).0 == [255, 255, 255] {
                        min_y = min_y.min(dy);
                        max_y = max_y.max(dy);
                    }
                }
            }
            assert!(min_y <= max_y, "missing white index ink at gx={gx}");
            (min_y, max_y)
        };
        let baseline = ink_span_y(1);
        for gx in [9u32, 10, 99, 100, 128] {
            assert_eq!(
                ink_span_y(gx),
                baseline,
                "index {gx} changed vertical span/scale vs index 1"
            );
        }
    }
}
