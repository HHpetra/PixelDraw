//! Bead chart laid out like a printable pattern sheet: adaptive multi-row
//! pixel-font header, four-sided 1-based index band, centered 5- and 10-bead
//! counting lines (e.g. `52 -> 1 + 50 + 1`, `104 -> 2 + 100 + 2`), and a swatch
//! legend.
//!
//! All text uses integer-scaled 1-bit binary pixel fonts from
//! [`crate::pixel_font`] (no anti-aliasing or sub-pixel rounding drift). On
//! tight cells (`cell < 32`), 3-character MARD codes such as `M15` or `A12`
//! stack into two rows (`M` over `15`) so each glyph stays large and crisp.
//! Cell labels come strictly from stored canonical MARD codes.

use std::collections::{BTreeMap, HashMap};

use image::{Rgb, RgbImage};

use crate::canvas::CanvasFrame;
use crate::export::encode_rgb_png;
use crate::palette::{Color, PalettePack};
use crate::pixel_font::{
    HEADER_FONT_H, PixelFace, RectBox, brand_badge_size, draw_ascii_centered, draw_brand_badge,
    draw_header_text, measure_header,
};

const PAGE_RGB: [u8; 3] = [0xFF, 0xFF, 0xFF];
const INDEX_RGB: [u8; 3] = [0x6E, 0xB5, 0xE0];
const INK_RGB: [u8; 3] = [0x2A, 0x21, 0x18];
const FRAME_LINE_RGB: [u8; 3] = [0x00, 0x00, 0x00];
const FRAME_LINE_W: u32 = 2;
const MAJOR_LINE_RGB: [u8; 3] = [0xDC, 0x26, 0x26];
const MAJOR_LINE_EVERY: u32 = 10;
const MAJOR_LINE_W: u32 = 4;
const MAJOR_LINE_W_COMPACT: u32 = 2;
/// Minimum cell edge in pixels where every bead code and outer ring index
/// label keeps at least 2 px border clearance on all four sides, allowing a
/// centered 4 px (`2 + 2`) red 10-bead counting line without touching glyphs.
const MAJOR_LINE_WIDE_MIN_CELL: u32 = 30;
const MINOR_LINE_RGB: [u8; 3] = [0x00, 0x00, 0x00];
const MINOR_LINE_EVERY: u32 = 5;
const MINOR_LINE_W: u32 = 2;

fn major_line_width(cell: u32) -> u32 {
    if cell >= MAJOR_LINE_WIDE_MIN_CELL {
        MAJOR_LINE_W
    } else {
        MAJOR_LINE_W_COMPACT
    }
}
/// Hard cap for the exported sheet (both sides). Social platforms auto-compress
/// anything larger and small bead codes lose sharpness after downscale.
const MAX_SHEET_SIDE: u32 = 2048;
/// Upper bound on one bead cell edge in pixels when the sheet still fits inside
/// [`MAX_SHEET_SIDE`]. At 38–40 px, all 3-character MARD codes fit horizontally
/// in `Regular5x7 @ 2×` at the same height as 2-character codes.
const MAX_CELL_PX: u32 = 40;
/// Upper bound on page margin padding so larger cells (`cell > 32`) spend the
/// remaining vertical budget on bead cells instead of oversized blank margins.
const MAX_PAGE_PAD: u32 = 32;
const LUMINANCE_THRESHOLD: f32 = 140.0;
const BRAND_NAME: &str = "豆图工坊";
/// Swatch inner width fraction (integer percentage) leaving clean breathing
/// room on both sides so text never reaches the gap to an adjacent swatch.
const LEGEND_INNER_PCT: u32 = 88;
/// Read-only grid preview: one cell block per grid cell, 1px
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

pub fn encode_png(frame: &CanvasFrame, show_brand: bool) -> Result<Vec<u8>, png::EncodingError> {
    let counts = counts(frame);
    let SheetPlan { cell, layout } = plan_sheet(frame, &counts, show_brand);
    let grid_w = frame.width();
    let grid_h = frame.height();
    let used: Vec<_> = frame
        .pack()
        .colors()
        .iter()
        .filter(|color| counts.contains_key(color.code))
        .collect();

    let code_extents = PackCodeExtents::from_pack(frame.pack());
    let code_renders: HashMap<&'static str, CodeRender> = used
        .iter()
        .map(|color| (color.code, CodeRender::new(color, cell, &code_extents)))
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

    draw_counting_lines(
        &mut image,
        RectBox {
            x: origin_x,
            y: origin_y,
            w: grid_px_w,
            h: grid_px_h,
        },
        grid_w,
        grid_h,
        cell,
    );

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
    encode_rgb_png(&image)
}

/// Render the read-only grid preview of one whole canvas: one cell block per
/// grid cell in its bead RGB, 1px grid lines on every cell boundary and 0-based
/// absolute coordinate labels outside the grid.
pub fn encode_grid_preview(frame: &CanvasFrame) -> Result<Vec<u8>, png::EncodingError> {
    let span_x = frame.width();
    let span_y = frame.height();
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
            let index = (row * frame_w + col) as usize;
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
        let text = col.to_string();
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
        let text = row.to_string();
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
    encode_rgb_png(&image)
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
            frame.pack().name.trim_start_matches("mard-")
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
    /// Wide sheet: stats on the left, `[关注] 豆图工坊` on the right in one row
    /// (or stats only on one row when `show_brand` is `false`).
    SingleRow,
    /// Medium sheet (with brand): row 1 brand mark, row 2 full stats line.
    TwoRows,
    /// Narrow / tiny sheet (with brand): row 1 brand mark, row 2 size + palette, row 3 color + bead counts.
    ThreeRows,
    /// Narrow / tiny sheet (without brand): row 1 size + palette, row 2 color + bead counts.
    StatsTwoRows,
}

#[derive(Clone)]
struct HeaderLayout {
    mode: HeaderMode,
    show_brand: bool,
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
        let (brand_gap, inline_gap, row_gap, stats_gap) = if scale >= 2 {
            (8u32, 24u32, 8u32, 6u32)
        } else {
            (5u32, 14u32, 5u32, 4u32)
        };
        let (logo_w, logo_h) = brand_badge_size(scale);
        let text_row_h = HEADER_FONT_H * scale;
        (
            logo_w, logo_h, brand_gap, inline_gap, row_gap, stats_gap, text_row_h,
        )
    }

    fn build(spec: &HeaderSpec, mode: HeaderMode, scale: u32, show_brand: bool) -> Self {
        let (logo_w, logo_h, brand_gap, inline_gap, row_gap, stats_gap, text_row_h) =
            Self::row_metrics(scale);
        let brand_text_w = measure_header(BRAND_NAME, scale);
        let brand_total_w = logo_w + brand_gap + brand_text_w;
        let brand_row_h = logo_h.max(text_row_h);
        match mode {
            HeaderMode::SingleRow => {
                let stats_w = measure_header(&spec.full, scale);
                let (min_w, height) = if show_brand {
                    (stats_w + inline_gap + brand_total_w, brand_row_h)
                } else {
                    (stats_w, text_row_h)
                };
                Self {
                    mode,
                    show_brand,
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
                    min_w,
                    height,
                    line1: spec.full.clone(),
                    line2: None,
                }
            }
            HeaderMode::TwoRows => {
                let stats_w = measure_header(&spec.full, scale);
                Self {
                    mode,
                    show_brand,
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
                    show_brand,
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
            HeaderMode::StatsTwoRows => {
                let w_a = measure_header(&spec.part_a, scale);
                let w_b = measure_header(&spec.part_b, scale);
                Self {
                    mode,
                    show_brand: false,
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
                    min_w: w_a.max(w_b),
                    height: text_row_h + stats_gap + text_row_h,
                    line1: spec.part_a.clone(),
                    line2: Some(spec.part_b.clone()),
                }
            }
        }
    }

    /// Pick the largest readable header mode that fits `available_w` without
    /// overlapping text and brand mark. Falls back to compact 1× wrapped mode
    /// on tiny grids, expanding `min_w` only to the widest compact row.
    fn plan(spec: &HeaderSpec, available_w: u32, show_brand: bool) -> Self {
        let (candidates, fallback): (&[(HeaderMode, u32)], (HeaderMode, u32)) = if show_brand {
            (
                &[
                    (HeaderMode::SingleRow, 2),
                    (HeaderMode::TwoRows, 2),
                    (HeaderMode::ThreeRows, 2),
                    (HeaderMode::TwoRows, 1),
                ],
                (HeaderMode::ThreeRows, 1),
            )
        } else {
            (
                &[
                    (HeaderMode::SingleRow, 2),
                    (HeaderMode::StatsTwoRows, 2),
                    (HeaderMode::SingleRow, 1),
                ],
                (HeaderMode::StatsTwoRows, 1),
            )
        };
        for &(mode, scale) in candidates {
            let layout = Self::build(spec, mode, scale, show_brand);
            if layout.min_w <= available_w {
                return layout;
            }
        }
        Self::build(spec, fallback.0, fallback.1, show_brand)
    }

    /// Exact integer bounding boxes `(brand_box, stats_line_boxes)` relative to
    /// the sheet image origin `(0, 0)`. Used by both [`draw_header`] and tests.
    fn element_boxes(&self, pad: u32, content_w: u32) -> (Option<RectBox>, Vec<RectBox>) {
        let w1 = measure_header(&self.line1, self.scale);
        match self.mode {
            HeaderMode::SingleRow if self.show_brand => {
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
                (Some(brand_box), vec![stats_box])
            }
            HeaderMode::SingleRow => {
                let stats_box = RectBox {
                    x: pad,
                    y: pad,
                    w: w1,
                    h: self.text_row_h,
                };
                (None, vec![stats_box])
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
                (self.show_brand.then_some(brand_box), vec![stats_box])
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
                    self.show_brand.then_some(brand_box),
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
            HeaderMode::StatsTwoRows => {
                let y1 = pad;
                let y2 = y1 + self.text_row_h + self.stats_gap;
                let w2 = self
                    .line2
                    .as_deref()
                    .map_or(0, |text| measure_header(text, self.scale));
                (
                    None,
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

fn plan_sheet(
    frame: &CanvasFrame,
    counts: &BTreeMap<&'static str, usize>,
    show_brand: bool,
) -> SheetPlan {
    let used_count = frame
        .pack()
        .colors()
        .iter()
        .filter(|color| counts.contains_key(color.code))
        .count();
    let header_spec = HeaderSpec::from_frame(frame, counts);
    let cell = resolve_cell_size(
        frame.width(),
        frame.height(),
        used_count,
        &header_spec,
        show_brand,
    );
    let layout = plan_layout(
        frame.width(),
        frame.height(),
        cell,
        used_count,
        &header_spec,
        show_brand,
    );
    SheetPlan { cell, layout }
}

fn resolve_cell_size(
    grid_w: u32,
    grid_h: u32,
    legend_count: usize,
    header_spec: &HeaderSpec,
    show_brand: bool,
) -> u32 {
    let fits = |c: u32| {
        layout_fits(&plan_layout(
            grid_w,
            grid_h,
            c,
            legend_count,
            header_spec,
            show_brand,
        ))
    };
    let mut c = MAX_CELL_PX;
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
    show_brand: bool,
) -> SheetLayout {
    let cell = cell.max(1);
    let grid_px_w = grid_w.saturating_add(2).saturating_mul(cell);
    let grid_px_h = grid_h.saturating_add(2).saturating_mul(cell);
    let pad = cell.clamp(16, MAX_PAGE_PAD);
    let gap = (cell / 4).max(6);
    let swatch = (cell * 2).clamp(36, 64);
    let header_gap = pad / 2;
    let section_gap = if legend_count == 0 { 0 } else { pad };

    let mut header = HeaderLayout::plan(header_spec, grid_px_w, show_brand);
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
            let candidate_hdr = HeaderLayout::plan(header_spec, candidate_w, show_brand);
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

/// Worst-case native (`scale = 1`) glyph widths across every canonical code in
/// one palette pack, indexed in [`PixelFace::ALL_DESC`] order.
///
/// Sizing against the pack's real codes keeps all 2-char codes uniform and all
/// 3-char codes uniform without penalizing `mard-221` for hypothetical codes it
/// does not contain (its M series ends at `M15`, not `M28`).
#[derive(Clone, Copy)]
struct PackCodeExtents {
    three_single: [u32; 3],
    three_top: [u32; 3],
    three_bottom: [u32; 3],
    two_single: [u32; 3],
}

impl PackCodeExtents {
    fn from_pack(pack: &PalettePack) -> Self {
        let mut out = Self {
            three_single: [0; 3],
            three_top: [0; 3],
            three_bottom: [0; 3],
            two_single: [0; 3],
        };
        for color in pack.colors() {
            let code = color.code;
            for (idx, face) in PixelFace::ALL_DESC.into_iter().enumerate() {
                if code.len() == 3 && code.is_ascii() {
                    if let Some(w) = face.measure(code, 1) {
                        out.three_single[idx] = out.three_single[idx].max(w);
                    }
                    let (top, bottom) = code.split_at(1);
                    if let Some(wt) = face.measure(top, 1) {
                        out.three_top[idx] = out.three_top[idx].max(wt);
                    }
                    if let Some(wb) = face.measure(bottom, 1) {
                        out.three_bottom[idx] = out.three_bottom[idx].max(wb);
                    }
                } else if let Some(w) = face.measure(code, 1) {
                    out.two_single[idx] = out.two_single[idx].max(w);
                }
            }
        }
        out
    }
}

/// Largest `(face, scale)` among `faces` whose pack worst-case width and `code`
/// width both fit inside `max_w × max_h` at exact integer `scale`.
fn fit_single_uniform(
    code: &str,
    pack_widths: &[u32; 3],
    face_indices: &[usize],
    max_w: u32,
    max_h: u32,
    scale: u32,
) -> Option<(PixelFace, u32)> {
    if code.is_empty() || max_w == 0 || max_h == 0 || scale == 0 {
        return None;
    }
    for &idx in face_indices {
        let face = PixelFace::ALL_DESC[idx];
        if face.height() * scale > max_h {
            continue;
        }
        let worst_w = pack_widths[idx].saturating_mul(scale);
        if worst_w > max_w {
            continue;
        }
        if let Some(w) = face.measure(code, scale)
            && w <= max_w
        {
            return Some((face, scale));
        }
    }
    None
}

/// Largest `(face, scale, row_gap)` for a two-row stacked label (`top` over
/// `bottom`, e.g. `M` over `15`) at `scale` fitting inside `max_w × max_h`.
///
/// At `scale == 2`, requires `cell - total_h >= row_gap + 1` so both top and
/// bottom borders stay at least 1 px clear of counting lines and the vertical
/// gap between adjacent cells remains strictly larger than the intra-cell gap.
/// At `scale == 1`, widens `row_gap` to `2` only when `max_h` has at least 2 px
/// to spare for the same grouping reason.
fn fit_stacked_uniform(
    top: &str,
    bottom: &str,
    extents: &PackCodeExtents,
    max_w: u32,
    max_h: u32,
    scale: u32,
) -> Option<(PixelFace, u32, u32)> {
    if scale == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let min_gap = scale;
    for (idx, face) in PixelFace::ALL_DESC.into_iter().enumerate() {
        let base_h = face.height() * scale * 2;
        let gap = if scale >= 2 {
            // `max_h` here is the full cell height so we enforce strict
            // `inter_cell_gap > row_gap` (`top_pad >= 1`, `bot_pad >= 2` at 2×).
            if base_h + min_gap * 2 < max_h {
                min_gap
            } else {
                continue;
            }
        } else if face == PixelFace::Regular5x7 && base_h + 4 <= max_h {
            2
        } else if base_h + min_gap <= max_h {
            min_gap
        } else {
            continue;
        };
        let worst_t = extents.three_top[idx].saturating_mul(scale);
        let worst_b = extents.three_bottom[idx].saturating_mul(scale);
        if worst_t > max_w || worst_b > max_w {
            continue;
        }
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
/// possible so labels stay clear of 2 px frame / 5-bead minor counting lines
/// (and compact 2 px 10-bead major lines on `cell < 30`),
/// and 2 px per side at `scale = 2` (`safe_2x_h = cell - 4`, clearing the 4 px
/// red 10-bead major line on `cell >= 30` and giving >= 4 px between adjacent
/// cells — double the 2 px intra-code character gap).
fn fit_code_layout(code: &str, cell: u32, extents: &PackCodeExtents) -> Option<CodeLayout> {
    if code.is_empty() || cell == 0 {
        return None;
    }
    let safe = cell.saturating_sub(2);
    let safe_2x_h = cell.saturating_sub(4);
    let is_three_char_mard = code.len() == 3 && code.is_ascii();
    if is_three_char_mard {
        // Horizontal 2× only when at least `Medium4x6` (12 px tall) fits every
        // 3-char code in the pack: for `mard-221`, `cell >= 38` uses
        // `Regular5x7 @ 2×` (14 px, same height as 2-char codes) and
        // `cell = 32..=37` uses `Medium4x6 @ 2×` (12 px). Smaller cells skip
        // down to stacked 2× rather than shrinking horizontally to `Tiny3x5`.
        if let Some((face, scale)) =
            fit_single_uniform(code, &extents.three_single, &[0, 1], safe_2x_h, safe, 2)
        {
            return Some(CodeLayout::Single { face, scale });
        }
        let (top, bottom) = code.split_at(1);
        // Medium cells (e.g. `cell = 25..=31` for `mard-221`): stack `M` over
        // `15` at 2× strokes (`Medium4x6` at 29..=31, `Tiny3x5` at 25..=28).
        if let Some((face, scale, row_gap)) =
            fit_stacked_uniform(top, bottom, extents, safe_2x_h, cell, 2)
        {
            return Some(CodeLayout::Stacked {
                face,
                scale,
                row_gap,
            });
        }
        if let Some((face, scale, row_gap)) =
            fit_stacked_uniform(top, bottom, extents, safe, safe, 1)
        {
            return Some(CodeLayout::Stacked {
                face,
                scale,
                row_gap,
            });
        }
        if let Some((face, scale, row_gap)) =
            fit_stacked_uniform(top, bottom, extents, cell, cell, 1)
        {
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
    // 2-char codes based on the pack's real worst-case width.
    if let Some((face, scale)) =
        fit_single_uniform(code, &extents.two_single, &[0, 1, 2], safe_2x_h, safe, 2)
    {
        return Some(CodeLayout::Single { face, scale });
    }
    if let Some((face, scale)) =
        fit_single_uniform(code, &extents.two_single, &[0, 1, 2], safe, safe, 1)
    {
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
    fn new(color: &Color, cell: u32, extents: &PackCodeExtents) -> Self {
        Self {
            rgb: color.rgb,
            ink: contrast_text_rgb(color.rgb),
            label: fit_code_layout(color.code, cell, extents),
        }
    }
}

/// Categorized bead-boundary indices in `0..=n` for one pattern-sheet axis.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CountingLines {
    /// Outer grid borders (`0`, `n`, black, 2 px).
    frame: Vec<u32>,
    /// 10-bead major counting lines strictly inside `0..n` (red, 4 px when
    /// `cell >= 30`, 2 px on tighter cells).
    major: Vec<u32>,
    /// 5-bead minor counting lines strictly inside `0..n` (black, 2 px).
    minor: Vec<u32>,
}

/// Compute centered 5- and 10-bead counting-line boundaries in `0..=n`.
///
/// Chooses the largest multiple of 5 sharing the parity of `n` so both edges
/// keep equal `0..=4`-bead margins with no size-specific special cases:
/// - Even `n`: largest multiple of 10 (`52 -> 1 + 50 + 1`,
///   `104 -> 2 + 100 + 2`, `50 -> 50`, `32 -> 1 + 30 + 1`, `16 -> 3 + 10 + 3`).
/// - Odd `n >= 5`: largest `10k + 5` (`29 -> 2 + 25 + 2`, `25 -> 25`,
///   `15 -> 15`).
///
/// When `core >= 10`, boundaries at `margin + 10k` strictly inside `0..n`
/// become `major` (red, 4 px on `cell >= 30` / 2 px on tighter cells) and
/// `margin + 10k + 5` become `minor` (2 px black). Single 5-bead cores
/// (`7, 9, 11, 13`) emit symmetric `minor` edges so a lone red line never sits
/// on only one side.
fn counting_lines(n: u32) -> CountingLines {
    if n == 0 {
        return CountingLines {
            frame: Vec::new(),
            major: Vec::new(),
            minor: Vec::new(),
        };
    }
    let frame = vec![0, n];
    let mut major = Vec::new();
    let mut minor = Vec::new();
    let core = if n.is_multiple_of(2) {
        (n / MAJOR_LINE_EVERY) * MAJOR_LINE_EVERY
    } else if n >= MINOR_LINE_EVERY {
        ((n - MINOR_LINE_EVERY) / MAJOR_LINE_EVERY) * MAJOR_LINE_EVERY + MINOR_LINE_EVERY
    } else {
        0
    };
    if core > 0 {
        let margin = (n - core) / 2;
        let has_major_span = core >= MAJOR_LINE_EVERY;
        for offset in (0..=core).step_by(MINOR_LINE_EVERY as usize) {
            let pos = margin + offset;
            if pos == 0 || pos == n {
                continue;
            }
            if has_major_span && offset.is_multiple_of(MAJOR_LINE_EVERY) {
                major.push(pos);
            } else {
                minor.push(pos);
            }
        }
    }
    CountingLines {
        frame,
        major,
        minor,
    }
}

/// Paint counting lines across the full grid (including the four outer index
/// bands) in ascending priority order: minor 5-bead -> major 10-bead -> frame.
fn draw_counting_lines(
    image: &mut RgbImage,
    grid_box: RectBox,
    grid_w: u32,
    grid_h: u32,
    cell: u32,
) {
    let cols = counting_lines(grid_w);
    let rows = counting_lines(grid_h);
    let grid_right = grid_box.x + grid_box.w;
    let grid_bottom = grid_box.y + grid_box.h;
    let major_w = major_line_width(cell);
    let layers = [
        (&cols.minor, &rows.minor, MINOR_LINE_W, MINOR_LINE_RGB),
        (&cols.major, &rows.major, major_w, MAJOR_LINE_RGB),
        (&cols.frame, &rows.frame, FRAME_LINE_W, FRAME_LINE_RGB),
    ];
    for (xs, ys, width, rgb) in layers {
        let half = width / 2;
        for &bound in xs {
            let x0 = (grid_box.x + (bound + 1) * cell).saturating_sub(half);
            fill_rect(image, x0, grid_box.y, x0 + width, grid_bottom, rgb);
        }
        for &bound in ys {
            let y0 = (grid_box.y + (bound + 1) * cell).saturating_sub(half);
            fill_rect(image, grid_box.x, y0, grid_right, y0 + width, rgb);
        }
    }
}

fn contrast_text_rgb(bg: [u8; 3]) -> [u8; 3] {
    let lum = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;
    if lum >= LUMINANCE_THRESHOLD {
        [0, 0, 0]
    } else {
        [255, 255, 255]
    }
}

fn draw_header(image: &mut RgbImage, header: &HeaderLayout, pad: u32, content_w: u32) {
    let (brand_box, stats_boxes) = header.element_boxes(pad, content_w);
    if let Some(brand_box) = brand_box {
        let logo_y = brand_box.y + brand_box.h.saturating_sub(header.logo_h) / 2;
        let drawn_logo_w = draw_brand_badge(image, brand_box.x, logo_y, header.scale);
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
    }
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
        palette::{self},
        pixel_font,
    };

    fn sheet_plan(c: &Canvas) -> SheetPlan {
        plan_sheet(&c.frame(), &counts(&c.frame()), true)
    }

    fn mard_extents() -> PackCodeExtents {
        PackCodeExtents::from_pack(palette::mard_221())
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

    fn is_counting_line_rgb(rgb: [u8; 3]) -> bool {
        rgb == FRAME_LINE_RGB || rgb == MAJOR_LINE_RGB || rgb == MINOR_LINE_RGB
    }

    fn boxes_overlap(a: RectBox, b: RectBox) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn shape_codes_drive_chart_counts_not_just_rgb() {
        let mut white = Canvas::new(8, 8, palette::mard_221()).unwrap();
        white.paint_line(0, 0, 7, 0, "F5", BrushSize::One).unwrap();
        assert_eq!(
            counts(&white.frame()),
            BTreeMap::from([("F5", 8), ("H2", 56)])
        );

        let mut empty = Canvas::new_empty(8, 8, palette::mard_221()).unwrap();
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
        let mut c = Canvas::new_empty(3, 1, palette::mard_221()).unwrap();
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
        let mut c = Canvas::new_empty(3, 1, palette::mard_221()).unwrap();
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
            FRAME_LINE_RGB
        );
        let swatch = (cell * 2).clamp(36, 64);
        let gap = (cell / 4).max(6);
        let legend_top = origin_y + (1 + 2) * cell + pad;
        assert_eq!(
            im.get_pixel(pad + 4, legend_top + 4).0,
            palette::mard_221().resolve_color("H2").unwrap().rgb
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
                palette::mard_221(),
                palette::mard_221(),
                palette::mard_221(),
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
        assert_eq!(
            counting_lines(0),
            CountingLines {
                frame: vec![],
                major: vec![],
                minor: vec![],
            }
        );
        assert_eq!(
            counting_lines(20),
            CountingLines {
                frame: vec![0, 20],
                major: vec![10],
                minor: vec![5, 15],
            }
        );
        assert_eq!(
            counting_lines(15),
            CountingLines {
                frame: vec![0, 15],
                major: vec![10],
                minor: vec![5],
            }
        );
        assert_eq!(
            counting_lines(30),
            CountingLines {
                frame: vec![0, 30],
                major: vec![10, 20],
                minor: vec![5, 15, 25],
            }
        );
        assert_eq!(contrast_text_rgb([0; 3]), [255; 3]);
        assert_eq!(contrast_text_rgb([255; 3]), [0; 3]);

        let c = Canvas::new_empty(1, 1, palette::mard_221()).unwrap();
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
            let mut c = Canvas::new(w, h, palette::mard_221()).unwrap();
            c.paint_line(0, 0, w as i32 - 1, 0, "F5", BrushSize::One)
                .unwrap();
            let plan = sheet_plan(&c);
            let layout = &plan.layout;
            let (brand_box, stats_boxes) =
                layout.header.element_boxes(layout.pad, layout.content_w);
            let brand_box = brand_box.expect("brand enabled by default");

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
        let extents = mard_extents();
        // Compact sheets (`<= 44×44` with a single legend row) grow up to
        // `cell = 40` and render 3-char codes in `Regular5x7 @ 2×` (14 px tall,
        // matching 2-char codes).
        let c32 = Canvas::new(32, 32, palette::mard_221()).unwrap();
        assert_eq!(sheet_plan(&c32).cell, 40);
        for cell in 38..=40 {
            assert_eq!(
                fit_code_layout("M15", cell, &extents),
                Some(CodeLayout::Single {
                    face: PixelFace::Regular5x7,
                    scale: 2,
                }),
                "cell={cell}"
            );
        }
        // 52×52 sheet with one legend row grows to `cell = 34` (<= 2048 px);
        // `cell = 32..=37` renders all `mard-221` 3-char codes horizontally in
        // `Medium4x6 @ 2×` (12 px tall, max width 28 px, >= 2 px margin/side).
        let c52 = Canvas::new(52, 52, palette::mard_221()).unwrap();
        let plan52 = sheet_plan(&c52);
        assert_eq!(plan52.cell, 34);
        assert!(plan52.layout.sheet_w <= MAX_SHEET_SIDE);
        assert!(plan52.layout.sheet_h <= MAX_SHEET_SIDE);
        for cell in 32..=37 {
            assert_eq!(
                fit_code_layout("M15", cell, &extents),
                Some(CodeLayout::Single {
                    face: PixelFace::Medium4x6,
                    scale: 2,
                }),
                "cell={cell}"
            );
        }
        // Every real 3-char code in `mard-221` keeps >= 2 px horizontal margin
        // per side at the tightest cell of each horizontal 2× tier.
        for color in palette::mard_221()
            .colors()
            .iter()
            .filter(|c| c.code.len() == 3)
        {
            assert!(
                PixelFace::Medium4x6.measure(color.code, 2).unwrap() <= 32 - 4,
                "{} overflowed cell=32 Medium4x6@2x",
                color.code
            );
            assert!(
                PixelFace::Regular5x7.measure(color.code, 2).unwrap() <= 38 - 4,
                "{} overflowed cell=38 Regular5x7@2x",
                color.code
            );
        }
        // A hypothetical code wider than any real `mard-221` 3-char code still
        // refuses to overflow `cell = 32` horizontally and falls back to stack.
        assert_eq!(
            fit_code_layout("M28", 32, &extents),
            Some(CodeLayout::Stacked {
                face: PixelFace::Medium4x6,
                scale: 2,
                row_gap: 2,
            })
        );
        // Medium/small cells (`cell < 32`): stack `M` over `15` while keeping
        // inter-cell vertical gap strictly greater than `row_gap`.
        for cell in 29..=31 {
            assert_eq!(
                fit_code_layout("M15", cell, &extents),
                Some(CodeLayout::Stacked {
                    face: PixelFace::Medium4x6,
                    scale: 2,
                    row_gap: 2,
                }),
                "cell={cell}"
            );
        }
        for cell in 25..=28 {
            assert_eq!(
                fit_code_layout("M15", cell, &extents),
                Some(CodeLayout::Stacked {
                    face: PixelFace::Tiny3x5,
                    scale: 2,
                    row_gap: 2,
                }),
                "cell={cell}"
            );
        }
        for cell in [11, 12, 13, 15, 16, 20, 24, 25, 27, 28, 29, 30, 31] {
            assert!(
                matches!(
                    fit_code_layout("M15", cell, &extents),
                    Some(CodeLayout::Stacked { .. })
                ),
                "expected stacked M15 at cell={cell}, got {:?}",
                fit_code_layout("M15", cell, &extents)
            );
        }
        // 2-char codes stay single-line.
        assert!(matches!(
            fit_code_layout("H2", 13, &extents),
            Some(CodeLayout::Single { .. })
        ));
        // On a 128×128 sheet with `M15`, both top (`M`) and bottom (`15`) halves carry solid ink.
        let mut c = Canvas::new_empty(128, 128, palette::mard_221()).unwrap();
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
        let fill = palette::mard_221().resolve_color("M15").unwrap().rgb;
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
    fn sheet_stays_within_size_cap_and_codes_fit_cells() {
        let extents = mard_extents();
        assert!(fit_code_layout("A12", 20, &extents).is_some());
        assert_eq!(fit_code_layout("A12", 2, &extents), None);

        // Typical large pegboard grid: 104×104 with a legend.
        let mut c = Canvas::new(104, 104, palette::mard_221()).unwrap();
        c.paint_line(0, 0, 103, 0, "F5", BrushSize::One).unwrap();
        let im = decode(&c);
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);
    }

    fn decode(c: &Canvas) -> RgbImage {
        image::load_from_memory(&encode_png(&c.frame(), true).unwrap())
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
        let mode = palette::mard_221();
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
        let mut c = Canvas::new_empty(8, 8, palette::mard_221()).unwrap();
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
        let c = Canvas::new_empty(16, 16, palette::mard_221()).unwrap();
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
                .any(|y| (min_x..max_x + 1).any(|x| im.get_pixel(x, y).0 == FRAME_LINE_RGB))
        );
        assert!(
            (min_y..grid_bottom)
                .any(|y| (min_x..max_x + 1).any(|x| im.get_pixel(x, y).0 == MAJOR_LINE_RGB))
        );
        assert!(
            (min_y..grid_bottom)
                .any(|y| (min_x..max_x + 1).any(|x| im.get_pixel(x, y).0 == MINOR_LINE_RGB))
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
        let cell = resolve_cell_size(3000, 8, 2, &spec, true);
        assert_eq!(cell, 1);
        let wide = RgbImage::from_pixel(3000, 8, Rgb(PAGE_RGB));
        let fitted = downscale_to_fit(wide);
        assert!(fitted.width() <= MAX_SHEET_SIDE);
        assert!(fitted.height() <= MAX_SHEET_SIDE);

        let mut c = Canvas::new(128, 128, palette::mard_221()).unwrap();
        c.paint_line(0, 0, 127, 0, "F5", BrushSize::One).unwrap();
        let im = decode(&c);
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);
    }

    fn canvas_cycling(width: u32, height: u32, used: usize) -> Canvas {
        let mode = palette::mard_221();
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
        let c = Canvas::new(128, 128, palette::mard_221()).unwrap();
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
        let mode = palette::mard_221();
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
                            p == fill || p == ink || is_counting_line_rgb(p),
                            "non-binary pixel {p:?} at ({x},{y}) in cell ({gx},{gy})"
                        );
                        if p == ink && p != FRAME_LINE_RGB {
                            inked = true;
                        } else if p == ink && p == FRAME_LINE_RGB {
                            // Strictly interior pixel (away from 1px border frame line).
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
                        p == INDEX_RGB || p == FRAME_LINE_RGB,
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
        let mode = palette::mard_221();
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
                    assert!(p == INDEX_RGB || p == FRAME_LINE_RGB);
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
        let mode = palette::mard_221();
        let c = Canvas::new(12, 12, mode).unwrap();
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let fill = mode.resolve_color("H2").unwrap().rgb;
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
        // Both cells sit strictly inside `1..6` on a 12×12 grid, away from any
        // counting line border (`1` and `6`).
        let left = ink(2, 2);
        let right = ink(3, 2);
        assert!(left.iter().flatten().any(|v| *v));
        assert_eq!(left, right);
    }

    #[test]
    fn bead_code_stays_strictly_inside_cell_with_border_clearance() {
        let mode = palette::mard_221();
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
        let fill = mode.resolve_color("A12").unwrap().rgb;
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
        let mode = palette::mard_221();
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
            assert_eq!(im.get_pixel(x, y).0, mode.resolve_color(code).unwrap().rgb);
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
        let extents = mard_extents();
        assert_eq!(fit_index_layout(128, 9), None);
        assert_eq!(fit_index_layout(128, 4), None);
        assert_eq!(fit_code_layout("A12", 4, &extents), None);
        assert_eq!(fit_code_layout("M15", 8, &extents), None);
    }

    #[test]
    fn outer_ring_indices_share_uniform_glyph_height_across_digit_lengths() {
        let c = Canvas::new_empty(128, 128, palette::mard_221()).unwrap();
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

    #[test]
    fn encoded_sheets_use_lossless_indexed_png_and_binary_brand_badge() {
        // Low-color sheet: 6 fixed sheet colors (white, blue index, ink brown,
        // black frame & 5-bead line, red 10-bead line, brand badge red) + 3 bead colors
        // = 9 <= 16 -> 4-bit PNG-4.
        let mut small = Canvas::new_empty(16, 16, palette::mard_221()).unwrap();
        small
            .paint(
                &[
                    PixelUpdate {
                        x: 0,
                        y: 0,
                        color: "B23".into(),
                    },
                    PixelUpdate {
                        x: 1,
                        y: 0,
                        color: "M15".into(),
                    },
                    PixelUpdate {
                        x: 2,
                        y: 0,
                        color: "G20".into(),
                    },
                ],
                BrushSize::One,
            )
            .unwrap();
        let small_png = encode_png(&small.frame(), true).unwrap();
        assert_eq!((small_png[24], small_png[25]), (4, 3), "expected PNG-4");

        // Header badge uses strictly BRAND_BADGE_RGB and pure white (no AA fringe).
        let plan = sheet_plan(&small);
        let (brand_box, _) = plan
            .layout
            .header
            .element_boxes(plan.layout.pad, plan.layout.content_w);
        let brand_box = brand_box.expect("brand enabled");
        let im = image::load_from_memory(&small_png).unwrap().to_rgb8();
        let mut red_count = 0usize;
        let mut white_inside = 0usize;
        for y in brand_box.y..brand_box.y + plan.layout.header.logo_h {
            for x in brand_box.x..brand_box.x + plan.layout.header.logo_w {
                let p = im.get_pixel(x, y).0;
                assert!(
                    p == pixel_font::BRAND_BADGE_RGB || p == PAGE_RGB,
                    "anti-aliased fringe pixel {p:?} inside brand badge at ({x}, {y})"
                );
                if p == pixel_font::BRAND_BADGE_RGB {
                    red_count += 1;
                } else {
                    white_inside += 1;
                }
            }
        }
        assert!(red_count > 0 && white_inside > 0);

        // Even a full 221-color sheet stays <= 256 unique colors -> lossless PNG-8.
        let mode = palette::mard_221();
        let full = canvas_cycling(16, 16, mode.colors().len());
        let full_png = encode_png(&full.frame(), true).unwrap();
        assert_eq!((full_png[24], full_png[25]), (8, 3), "expected PNG-8");
    }

    #[test]
    fn show_brand_false_omits_badge_and_compacts_header() {
        for (w, h) in [(1, 1), (8, 8), (16, 16), (32, 32), (52, 52), (104, 104)] {
            let mut c = Canvas::new(w, h, palette::mard_221()).unwrap();
            c.paint_line(0, 0, w as i32 - 1, 0, "F5", BrushSize::One)
                .unwrap();
            let branded_plan = plan_sheet(&c.frame(), &counts(&c.frame()), true);
            let plain_plan = plan_sheet(&c.frame(), &counts(&c.frame()), false);
            let (brand_box, stats_boxes) = plain_plan
                .layout
                .header
                .element_boxes(plain_plan.layout.pad, plain_plan.layout.content_w);
            assert!(brand_box.is_none(), "{w}x{h} should omit brand box");
            assert!(plain_plan.layout.header.height <= branded_plan.layout.header.height);
            if w <= 16 {
                assert!(
                    plain_plan.layout.header.height < branded_plan.layout.header.height,
                    "{w}x{h} should drop the separate brand row"
                );
            }
            for &sb in &stats_boxes {
                assert!(sb.x >= plain_plan.layout.pad);
                assert!(sb.x + sb.w <= plain_plan.layout.sheet_w - plain_plan.layout.pad);
                assert!(sb.y >= plain_plan.layout.pad);
                assert!(sb.y + sb.h <= plain_plan.layout.pad + plain_plan.layout.header.height);
            }
            let png = encode_png(&c.frame(), false).unwrap();
            let im = image::load_from_memory(&png).unwrap().to_rgb8();
            let header_bottom = plain_plan.layout.pad
                + plain_plan.layout.header.height
                + plain_plan.layout.header_gap;
            let mut has_ink = false;
            for y in 0..header_bottom {
                for x in 0..im.width() {
                    let p = im.get_pixel(x, y).0;
                    assert_ne!(
                        p,
                        pixel_font::BRAND_BADGE_RGB,
                        "{w}x{h}: found brand badge red at ({x}, {y}) with show_brand=false"
                    );
                    if p == INK_RGB {
                        has_ink = true;
                        assert!(
                            x < im.width() - plain_plan.layout.pad,
                            "{w}x{h}: header ink clipped at x={x}"
                        );
                    }
                }
            }
            assert!(has_ink, "{w}x{h}: stats text missing when show_brand=false");
            if w >= 52 {
                // The top-right quadrant where the brand mark would sit stays clean white.
                let right_start = im.width() - plain_plan.layout.pad - 120;
                assert!(
                    (0..header_bottom).all(
                        |y| (right_start..im.width()).all(|x| im.get_pixel(x, y).0 == PAGE_RGB)
                    ),
                    "{w}x{h}: unexpected ink in right header area"
                );
            }
        }
    }

    #[test]
    fn counting_lines_match_pegboard_sizes_and_symmetry_invariants() {
        assert_eq!(
            counting_lines(52),
            CountingLines {
                frame: vec![0, 52],
                major: vec![1, 11, 21, 31, 41, 51],
                minor: vec![6, 16, 26, 36, 46],
            }
        );
        assert_eq!(
            counting_lines(104),
            CountingLines {
                frame: vec![0, 104],
                major: vec![2, 12, 22, 32, 42, 52, 62, 72, 82, 92, 102],
                minor: vec![7, 17, 27, 37, 47, 57, 67, 77, 87, 97],
            }
        );
        assert_eq!(
            counting_lines(50),
            CountingLines {
                frame: vec![0, 50],
                major: vec![10, 20, 30, 40],
                minor: vec![5, 15, 25, 35, 45],
            }
        );
        assert_eq!(
            counting_lines(32),
            CountingLines {
                frame: vec![0, 32],
                major: vec![1, 11, 21, 31],
                minor: vec![6, 16, 26],
            }
        );
        assert_eq!(
            counting_lines(16),
            CountingLines {
                frame: vec![0, 16],
                major: vec![3, 13],
                minor: vec![8],
            }
        );
        assert_eq!(
            counting_lines(29),
            CountingLines {
                frame: vec![0, 29],
                major: vec![2, 12, 22],
                minor: vec![7, 17, 27],
            }
        );
        assert_eq!(
            counting_lines(11),
            CountingLines {
                frame: vec![0, 11],
                major: vec![],
                minor: vec![3, 8],
            }
        );
        assert_eq!(
            counting_lines(8),
            CountingLines {
                frame: vec![0, 8],
                major: vec![],
                minor: vec![],
            }
        );

        for n in 1..=128 {
            let lines = counting_lines(n);
            assert_eq!(lines.frame, vec![0, n], "n={n}");
            for list in [&lines.frame, &lines.major, &lines.minor] {
                assert!(list.windows(2).all(|w| w[0] < w[1]), "n={n}: {list:?}");
                assert!(list.iter().all(|&b| b <= n), "n={n}: {list:?}");
            }
            for &b in &lines.major {
                assert!(b > 0 && b < n && !lines.minor.contains(&b), "n={n}");
            }
            for &b in &lines.minor {
                assert!(b > 0 && b < n, "n={n}");
            }
            let mut interior = [lines.major.as_slice(), lines.minor.as_slice()].concat();
            interior.sort_unstable();
            if let (Some(&first), Some(&last)) = (interior.first(), interior.last()) {
                assert_eq!(first, n - last, "asymmetric margin for n={n}");
                assert!(first <= MINOR_LINE_EVERY, "margin > 5 for n={n}");
                assert!(
                    interior.windows(2).all(|w| w[1] - w[0] == MINOR_LINE_EVERY),
                    "non-5-bead gap for n={n}: {interior:?}"
                );
            }
            assert!(
                lines
                    .major
                    .windows(2)
                    .all(|w| w[1] - w[0] == MAJOR_LINE_EVERY),
                "non-10-bead major gap for n={n}: {:?}",
                lines.major
            );
            if n.is_multiple_of(2) {
                let mirrored_major: Vec<u32> = lines.major.iter().rev().map(|&b| n - b).collect();
                let mirrored_minor: Vec<u32> = lines.minor.iter().rev().map(|&b| n - b).collect();
                assert_eq!(lines.major, mirrored_major, "n={n}");
                assert_eq!(lines.minor, mirrored_minor, "n={n}");
            }
        }
    }

    #[test]
    fn pattern_sheet_draws_layered_pegboard_lines_and_keeps_margin_codes_clear() {
        let mut c = Canvas::new_empty(52, 104, palette::mard_221()).unwrap();
        // Paint beads inside the outer margins (1-bead on width 52, 2-bead on
        // height 104) and on both sides of the center red 10-bead line `52`.
        for (x, y, code) in [
            (0, 0, "M15"),
            (51, 0, "A12"),
            (0, 51, "H2"),
            (0, 52, "H7"),
            (25, 103, "B23"),
        ] {
            c.paint(
                &[PixelUpdate {
                    x,
                    y,
                    color: code.into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        }
        let (cell, pad, origin_y) = origins(&c);
        let im = decode(&c);
        let mid_col_y = origin_y + 3 * cell + cell / 2;
        let mid_row_x = pad + 3 * cell + cell / 2;

        // Vertical lines on width 52: black frame (0, 52), red 10-bead (1, 11..51),
        // black 5-bead (6, 16..46), all 2 px centered on cell boundaries.
        for b in [0u32, 52] {
            let px = pad + (b + 1) * cell;
            assert_eq!(im.get_pixel(px - 1, mid_col_y).0, FRAME_LINE_RGB);
            assert_eq!(im.get_pixel(px, mid_col_y).0, FRAME_LINE_RGB);
        }
        for b in [1u32, 11, 21, 31, 41, 51] {
            let px = pad + (b + 1) * cell;
            assert_eq!(im.get_pixel(px - 1, mid_col_y).0, MAJOR_LINE_RGB);
            assert_eq!(im.get_pixel(px, mid_col_y).0, MAJOR_LINE_RGB);
        }
        for b in [6u32, 16, 26, 36, 46] {
            let px = pad + (b + 1) * cell;
            assert_eq!(im.get_pixel(px - 1, mid_col_y).0, MINOR_LINE_RGB);
            assert_eq!(im.get_pixel(px, mid_col_y).0, MINOR_LINE_RGB);
            assert_eq!(im.get_pixel(px - 2, mid_col_y).0, PAGE_RGB);
            assert_eq!(im.get_pixel(px + 1, mid_col_y).0, PAGE_RGB);
        }

        // Horizontal lines on height 104 follow the same centered rule
        // (`2 + 100 + 2`): 2-bead top/bottom margin (4 total), red 10-bead lines
        // including the exact center `52`, black 5-bead lines at `7, 17, …, 97`.
        for b in [0u32, 104] {
            let py = origin_y + (b + 1) * cell;
            assert_eq!(im.get_pixel(mid_row_x, py - 1).0, FRAME_LINE_RGB);
            assert_eq!(im.get_pixel(mid_row_x, py).0, FRAME_LINE_RGB);
        }
        for b in [2u32, 12, 22, 32, 42, 52, 62, 72, 82, 92, 102] {
            let py = origin_y + (b + 1) * cell;
            assert_eq!(im.get_pixel(mid_row_x, py - 1).0, MAJOR_LINE_RGB);
            assert_eq!(im.get_pixel(mid_row_x, py).0, MAJOR_LINE_RGB);
        }
        for b in [7u32, 17, 27, 37, 47, 57, 67, 77, 87, 97] {
            let py = origin_y + (b + 1) * cell;
            assert_eq!(im.get_pixel(mid_row_x, py - 1).0, MINOR_LINE_RGB);
            assert_eq!(im.get_pixel(mid_row_x, py).0, MINOR_LINE_RGB);
        }

        // Layer priority at crossings: red major over black minor, black frame over red major.
        let red_x = pad + (11 + 1) * cell;
        let minor_y = origin_y + (7 + 1) * cell;
        assert_eq!(im.get_pixel(red_x, minor_y).0, MAJOR_LINE_RGB);
        assert_eq!(im.get_pixel(red_x, minor_y - 1).0, MAJOR_LINE_RGB);
        let top_frame_y = origin_y + cell;
        assert_eq!(im.get_pixel(red_x, top_frame_y).0, FRAME_LINE_RGB);

        // Margin and center-line-adjacent bead labels remain strictly inside their cells.
        for (gx, gy, code) in [
            (0u32, 0u32, "M15"),
            (51, 0, "A12"),
            (0, 51, "H2"),
            (0, 52, "H7"),
            (25, 103, "B23"),
        ] {
            let fill = palette::mard_221().resolve_color(code).unwrap().rgb;
            let ink = contrast_text_rgb(fill);
            let x0 = pad + (gx + 1) * cell;
            let y0 = origin_y + (gy + 1) * cell;
            let interior_ink = (y0 + 1..y0 + cell - 1)
                .any(|y| (x0 + 1..x0 + cell - 1).any(|x| im.get_pixel(x, y).0 == ink));
            assert!(interior_ink, "bead ({gx},{gy}) {code} lost its label");
        }

        // Standard 52×52 sheet (`cell >= 30`) widens the red 10-bead major line
        // to 4 px centered (`[px - 2, px + 2)`) while keeping 2 px black minor
        // lines and keeping at least 2 px clearance around every 221-pack label.
        let c52 = Canvas::new_empty(52, 52, palette::mard_221()).unwrap();
        let (cell52, pad52, origin_y52) = origins(&c52);
        assert!(cell52 >= MAJOR_LINE_WIDE_MIN_CELL, "cell52={cell52}");
        let im52 = decode(&c52);
        let probe_y = origin_y52 + 3 * cell52 + cell52 / 2;
        for b in [1u32, 11, 21, 31, 41, 51] {
            let px = pad52 + (b + 1) * cell52;
            for dx in [px - 2, px - 1, px, px + 1] {
                assert_eq!(im52.get_pixel(dx, probe_y).0, MAJOR_LINE_RGB, "b={b}");
            }
            assert_eq!(im52.get_pixel(px - 3, probe_y).0, PAGE_RGB, "b={b}");
            assert_eq!(im52.get_pixel(px + 2, probe_y).0, PAGE_RGB, "b={b}");
        }
        let extents = mard_extents();
        for cell_px in MAJOR_LINE_WIDE_MIN_CELL..=MAX_CELL_PX {
            for color in palette::mard_221().colors() {
                let layout = fit_code_layout(color.code, cell_px, &extents)
                    .expect("code fits when cell >= 30");
                let (w, h) = match layout {
                    CodeLayout::Single { face, scale } => (
                        face.measure(color.code, scale).unwrap(),
                        face.height() * scale,
                    ),
                    CodeLayout::Stacked {
                        face,
                        scale,
                        row_gap,
                    } => {
                        let (top, bottom) = color.code.split_at(1);
                        let wt = face.measure(top, scale).unwrap();
                        let wb = face.measure(bottom, scale).unwrap();
                        (wt.max(wb), face.height() * scale * 2 + row_gap)
                    }
                };
                assert!(
                    w <= cell_px - MAJOR_LINE_W && h <= cell_px - MAJOR_LINE_W,
                    "{} ({w}x{h}) intrudes into 4px major line at cell={cell_px}",
                    color.code
                );
            }
            let (idx_face, idx_scale) =
                fit_index_layout(99, cell_px).expect("2-digit index fits when cell >= 30");
            assert!(
                idx_face.measure("88", idx_scale).unwrap() <= cell_px - MAJOR_LINE_W
                    && idx_face.height() * idx_scale <= cell_px - MAJOR_LINE_W,
                "index intrudes into 4px major line at cell={cell_px}"
            );
        }
    }
}
