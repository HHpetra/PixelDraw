//! Bead chart laid out like a printable pattern sheet: header, four-sided
//! index, counting lines every 10 beads from the center, and a swatch legend.
//! Cell labels come from stored MARD codes. Empty cells and H2 share an RGB
//! and must not be recovered from color.
use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::sync::OnceLock;

use fontdue::{Font, Metrics};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

use crate::canvas::CanvasFrame;
use crate::palette::Color;

const FONT_BYTES: &[u8] = include_bytes!("../assets/SheetFont.ttf");
const LOGO_PNG_BYTES: &[u8] = include_bytes!("../assets/xiaohongshu-logo.png");

const PAGE_RGB: [u8; 3] = [0xFF, 0xFF, 0xFF];
const INDEX_RGB: [u8; 3] = [0x6E, 0xB5, 0xE0];
const INK_RGB: [u8; 3] = [0x2A, 0x21, 0x18];
const MAJOR_LINE_RGB: [u8; 3] = [0x00, 0x00, 0x00];
const MAJOR_LINE_EVERY: u32 = 10;
const MAJOR_LINE_W: u32 = 2;
/// Hard cap for the exported sheet (both sides). Xiaohongshu auto-compresses
/// anything larger and the bead codes become unreadable after downscale.
const MAX_SHEET_SIDE: u32 = 2048;
const LUMINANCE_THRESHOLD: f32 = 140.0;
const HEADER_H: u32 = 44;
const BRAND_NAME: &str = "豆图工坊";
const BRAND_GAP: f32 = 8.0;
/// Breathing room between the header statistics text and the logo/brand.
const HEADER_TEXT_GAP: f32 = 16.0;
/// Bead-code font size as a fraction of cell edge. Large enough that codes
/// stay legible after the sheet is scaled down for social apps.
const CODE_PX_RATIO: f32 = 0.58;
const CODE_PX_MAX: f32 = 28.0;
/// Keep drawn text inside this fraction of the cell so codes do not clip.
const CODE_FIT: f32 = 0.94;
/// Outer ring row/column numbers — same weight as bead codes so they stay
/// readable after platform downscale.
const INDEX_PX_RATIO: f32 = 0.58;
const INDEX_PX_MAX: f32 = 28.0;
const LEGEND_PX_RATIO: f32 = 0.36;
const LEGEND_PX_MAX: f32 = 22.0;
/// Inner width of a legend swatch as a fraction of its edge: the code and its
/// `(count)` line leave breathing room on both sides so neither can touch the
/// gap to the next swatch.
const LEGEND_INNER_RATIO: f32 = 0.88;
/// Height of one legend text row relative to its font size. The two rows are
/// stacked on these heights, so shrinking one row keeps them from colliding.
const LEGEND_LINE_HEIGHT: f32 = 1.15;
/// Smallest font size the sheet considers legible; `draw_text` refuses to paint
/// below it, so fitting returns `None` instead of forcing a size back up.
const MIN_READABLE_PX: f32 = 4.0;
/// Read-only `inspect_canvas` grid preview: one cell block per grid cell, 1px
/// lines on every cell boundary and 0-based coordinate labels outside the grid.
const GRID_CELL_PX: u32 = 16;
const GRID_LINE_RGB: [u8; 3] = [0x80, 0x80, 0x80];
const GRID_LABEL_PX: f32 = 9.0;
/// Label margins around the grid: row numbers right-aligned on the left, column
/// numbers centered above their cells.
const GRID_TOP_MARGIN: u32 = 20;
const GRID_LEFT_MARGIN: u32 = 28;
const GRID_LABEL_GAP: u32 = 4;
const GRID_BASELINE_GAP: u32 = 6;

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
    let SheetPlan {
        header,
        ui_px,
        brand_px,
        cell,
        layout,
    } = plan_sheet(frame, &counts);
    let font = sheet_font();
    let mut glyphs = GlyphCache::default();
    let grid_w = frame.width();
    let grid_h = frame.height();
    let used: Vec<_> = frame
        .mode()
        .colors()
        .iter()
        .filter(|color| counts.contains_key(color.code))
        .collect();
    // One entry per used canonical code: its fill RGB, its `contrast_text_rgb`
    // ink and its fitted, pre-measured code text. `CanvasFrame::code_at` and
    // `rgb_at` already answer in O(1), so what the 16,384-cell pass saves is
    // re-deriving the ink and the fitted text on every cell, not a palette
    // scan. Glyph bitmaps are deliberately absent: `GlyphCache` stays their
    // only source.
    let code_renders: HashMap<&'static str, CodeRender> = used
        .iter()
        .map(|color| (color.code, CodeRender::new(font, color, cell)))
        .collect();
    // Ring numbers repeat on both sides of the grid, so each value is
    // formatted, fitted and measured once for the whole sheet.
    let mut index_texts: HashMap<u32, Option<(String, FittedText)>> = HashMap::new();
    let index_base_px = (cell as f32 * INDEX_PX_RATIO).min(INDEX_PX_MAX);
    let grid_px_w = layout.grid_px_w;
    let grid_px_h = layout.grid_px_h;
    let pad = layout.pad;
    let header_gap = layout.header_gap;
    let legend_gap = layout.gap;
    let swatch = layout.swatch;
    let section_gap = layout.section_gap;
    let content_w = layout.content_w;
    let per_row = layout.per_row;
    let legend_rows = layout.legend_rows;

    let mut image = RgbImage::from_pixel(layout.sheet_w, layout.sheet_h, Rgb(PAGE_RGB));
    let origin_x = pad;
    let origin_y = pad + HEADER_H + header_gap;
    draw_header(
        &mut image,
        font,
        &mut glyphs,
        &header,
        ui_px,
        brand_px,
        pad,
        content_w,
    );

    for gy in 0..(grid_h + 2) {
        for gx in 0..(grid_w + 2) {
            let x0 = origin_x + gx * cell;
            let y0 = origin_y + gy * cell;
            let cx = x0 as f32 + cell as f32 * 0.5;
            let cy = y0 as f32 + cell as f32 * 0.5;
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
                if let Some(number) = label {
                    // The same number appears on both sides of the grid, so it
                    // is formatted, fitted and measured once and then borrowed.
                    let cached = index_texts.entry(number).or_insert_with(|| {
                        let text = number.to_string();
                        let fitted = FittedText::fit(
                            font,
                            &text,
                            fit_cell_text_px(font, &text, cell, index_base_px),
                        );
                        fitted.map(|fitted| (text, fitted))
                    });
                    // Index numbers carry the same bold weight as bead codes.
                    if let Some((text, fitted)) = cached.as_ref() {
                        draw_fitted_centered(
                            &mut image,
                            font,
                            &mut glyphs,
                            text,
                            *fitted,
                            cx,
                            cy,
                            [255, 255, 255],
                            true,
                        );
                    }
                }
                continue;
            }
            let x = gx - 1;
            let y = gy - 1;
            // One table lookup per cell. The table is built from `counts`, which
            // covers exactly the codes the frame stores, so a stored code can
            // never miss it.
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
                && let Some(text) = render.text
            {
                // Codes are bold at the bitmap level so strokes survive platform
                // downscale without the old sub-pixel redraw drift.
                draw_fitted_centered(
                    &mut image,
                    font,
                    &mut glyphs,
                    code,
                    text,
                    cx,
                    cy,
                    render.ink,
                    true,
                );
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
        let base_px = (swatch as f32 * LEGEND_PX_RATIO).min(LEGEND_PX_MAX);
        let inner_w = swatch as f32 * LEGEND_INNER_RATIO;
        for (i, color) in used.iter().enumerate() {
            let row = i as u32 / per_row;
            let col = i as u32 % per_row;
            let x0 = pad + col * (swatch + legend_gap);
            let y0 = legend_top + row * (swatch + legend_gap);
            fill_rect(&mut image, x0, y0, x0 + swatch, y0 + swatch, color.rgb);
            // The per-code table already resolved the ink for this fill.
            let text_rgb = code_renders[color.code].ink;
            let cx = x0 as f32 + swatch as f32 * 0.5;
            let cy = y0 as f32 + swatch as f32 * 0.5;
            let count = format!("({})", counts[color.code]);
            // Both lines fit the swatch inner width on their own; a line that
            // cannot stay readable is skipped rather than drawn over the edge.
            let code_text = FittedText::fit(
                font,
                color.code,
                fit_text_px(font, color.code, base_px, inner_w, MIN_READABLE_PX),
            );
            let count_text = FittedText::fit(
                font,
                &count,
                fit_text_px(font, &count, base_px, inner_w, MIN_READABLE_PX),
            );
            // Stack the two rows on their own scaled heights and center the
            // pair vertically, so a shrunk row never collides with the other.
            let code_h = code_text.map_or(0.0, |text| text.px * LEGEND_LINE_HEIGHT);
            let count_h = count_text.map_or(0.0, |text| text.px * LEGEND_LINE_HEIGHT);
            let total_h = code_h + count_h;
            if let Some(text) = code_text {
                draw_fitted_centered(
                    &mut image,
                    font,
                    &mut glyphs,
                    color.code,
                    text,
                    cx,
                    cy - total_h * 0.5 + code_h * 0.5,
                    text_rgb,
                    false,
                );
            }
            if let Some(text) = count_text {
                draw_fitted_centered(
                    &mut image,
                    font,
                    &mut glyphs,
                    &count,
                    text,
                    cx,
                    cy + total_h * 0.5 - count_h * 0.5,
                    text_rgb,
                    false,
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
///
/// A viewer aid only, per the tool's contract: the sheet layout and
/// [`encode_png`] are untouched, so `save_image` and the drawing previews keep
/// their grid-free output. Cell labels reuse the sheet's embedded font and its
/// read-only text rendering; nothing here reads or writes canvas state.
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
    // 0-based absolute coordinates around the outside of the grid.
    let font = sheet_font();
    let mut glyphs = GlyphCache::default();
    for col in 0..span_x {
        let text = (x0 + col).to_string();
        let Some(px) = fit_text_px(
            font,
            &text,
            GRID_LABEL_PX,
            GRID_CELL_PX as f32,
            MIN_READABLE_PX,
        ) else {
            continue;
        };
        let width = measure_text(font, &text, px);
        let cx = (GRID_LEFT_MARGIN + 1 + col * pitch) as f32 + GRID_CELL_PX as f32 * 0.5;
        draw_text(
            &mut image,
            font,
            &mut glyphs,
            &text,
            cx - width * 0.5,
            (GRID_TOP_MARGIN - GRID_BASELINE_GAP) as f32,
            px,
            INK_RGB,
            false,
        );
    }
    for row in 0..span_y {
        let text = (y0 + row).to_string();
        let max_w = GRID_LEFT_MARGIN as f32 - GRID_LABEL_GAP as f32;
        let Some(px) = fit_text_px(font, &text, GRID_LABEL_PX, max_w, MIN_READABLE_PX) else {
            continue;
        };
        let width = measure_text(font, &text, px);
        let cy = (GRID_TOP_MARGIN + 1 + row * pitch) as f32 + GRID_CELL_PX as f32 * 0.5;
        draw_text(
            &mut image,
            font,
            &mut glyphs,
            &text,
            max_w - width,
            cy + px * 0.35,
            px,
            INK_RGB,
            false,
        );
    }
    let mut buf = Vec::new();
    DynamicImage::ImageRgb8(image).write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)?;
    Ok(buf)
}

/// Everything the renderer needs, measured and solved once: the header text,
/// its fitted font sizes, the cell edge and the sheet layout.
struct SheetPlan {
    header: String,
    ui_px: f32,
    brand_px: f32,
    cell: u32,
    layout: SheetLayout,
}

fn plan_sheet(frame: &CanvasFrame, counts: &BTreeMap<&'static str, usize>) -> SheetPlan {
    let font = sheet_font();
    let used_count = frame
        .mode()
        .colors()
        .iter()
        .filter(|color| counts.contains_key(color.code))
        .count();
    let ui_px = (HEADER_H as f32 * 0.42).clamp(12.0, 22.0);
    let brand_px = (HEADER_H as f32 * 0.48).clamp(14.0, 24.0);
    let header = format!(
        "尺寸 {}\u{00D7}{}  /  色板 MARD {}  /  总颜色数 {}  /  总拼豆数 {}",
        frame.width(),
        frame.height(),
        frame.mode().as_str(),
        counts.len(),
        counts.values().sum::<usize>()
    );
    // The header can be wider than the grid; measure it before solving cells so
    // the legend can use that width instead of collapsing the cells.
    let min_content_w = header_min_content_w(font, &header, ui_px, brand_px);
    let cell = resolve_cell_size(frame.width(), frame.height(), used_count, min_content_w);
    let layout = plan_layout(
        frame.width(),
        frame.height(),
        cell,
        used_count,
        min_content_w,
    );
    SheetPlan {
        header,
        ui_px,
        brand_px,
        cell,
        layout,
    }
}

fn header_min_content_w(font: &Font, header: &str, ui_px: f32, brand_px: f32) -> u32 {
    let (logo_w, _) = logo_dest_size(sheet_logo());
    (measure_text(font, header, ui_px)
        + HEADER_TEXT_GAP
        + logo_w as f32
        + BRAND_GAP
        + measure_text(font, BRAND_NAME, brand_px))
    .ceil() as u32
}

fn resolve_cell_size(grid_w: u32, grid_h: u32, legend_count: usize, min_content_w: u32) -> u32 {
    let fits = |c: u32| layout_fits(&plan_layout(grid_w, grid_h, c, legend_count, min_content_w));
    let mut c = 32;
    while c > 1 && !fits(c) {
        c -= 1;
    }
    c
}

fn layout_fits(layout: &SheetLayout) -> bool {
    layout.sheet_w <= MAX_SHEET_SIDE && layout.sheet_h <= MAX_SHEET_SIDE
}

#[derive(Clone, Copy)]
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
}

/// Sole source of the sheet's dimensions. The renderer consumes these values
/// directly instead of recomputing them.
fn plan_layout(
    grid_w: u32,
    grid_h: u32,
    cell: u32,
    legend_count: usize,
    min_content_w: u32,
) -> SheetLayout {
    let cell = cell.max(1);
    let grid_px_w = grid_w.saturating_add(2).saturating_mul(cell);
    let grid_px_h = grid_h.saturating_add(2).saturating_mul(cell);
    let pad = cell.max(16);
    let gap = (cell / 4).max(6);
    let swatch = (cell * 2).clamp(36, 64);
    // The header may widen the content beyond the grid; the legend lays out
    // against that width, with no padding subtracted.
    let content_w = grid_px_w.max(min_content_w);
    let per_row = ((content_w + gap) / (swatch + gap)).max(1);
    let legend_rows = if legend_count == 0 {
        0
    } else {
        (legend_count as u32).div_ceil(per_row)
    };
    // Swatch rows only: no extra vertical padding inside the legend block.
    let legend_block_h = if legend_rows == 0 {
        0
    } else {
        legend_rows * (swatch + gap) - gap
    };
    let section_gap = if legend_rows == 0 { 0 } else { pad };
    let header_gap = pad / 2;
    let sheet_w = content_w + pad * 2;
    let sheet_h = pad + HEADER_H + header_gap + grid_px_h + section_gap + legend_block_h + pad;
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
    }
}

/// Emergency path for grids so large that even `cell == 1` overflows.
fn downscale_to_fit(image: RgbImage) -> RgbImage {
    let (w, h) = (image.width(), image.height());
    let long = w.max(h);
    if long <= MAX_SHEET_SIDE || w == 0 || h == 0 {
        return image;
    }
    let scale = MAX_SHEET_SIDE as f32 / long as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&image, nw, nh, image::imageops::FilterType::Triangle)
}

/// Shrink `base_px` until `text` fits `max_w`. Returns `None` when even a
/// readable size would still overflow, so callers can skip that stroke instead
/// of forcing the font back up and spilling into the neighbouring cell.
fn fit_text_px(font: &Font, text: &str, base_px: f32, max_w: f32, min_px: f32) -> Option<f32> {
    if text.is_empty() || base_px <= 0.0 || max_w <= 0.0 {
        return None;
    }
    let width = measure_text(font, text, base_px);
    if width <= 0.0 {
        return None;
    }
    if width <= max_w {
        return (base_px >= min_px).then_some(base_px);
    }
    let px = base_px * (max_w / width);
    (px >= min_px).then_some(px)
}

/// Fit text into one bead cell. The font size is capped by the cell box on
/// both axes, then shrunk by the shared width fitting.
fn fit_cell_text_px(font: &Font, text: &str, cell: u32, base_px: f32) -> Option<f32> {
    let cell_px = cell as f32;
    // The box text may occupy inside the cell: the same `CODE_FIT` fraction
    // caps the glyph box on both axes, so the font size can never exceed the
    // cell height even where the width alone would allow more.
    let fit_box = cell_px * CODE_FIT;
    let base_px = base_px.min(fit_box);
    fit_text_px(font, text, base_px, fit_box, MIN_READABLE_PX)
}

/// Font size that fills most of a bead cell, shrinking only when the code
/// would clip. Keeps codes readable after external downscale.
fn fit_code_px(font: &Font, text: &str, cell: u32) -> Option<f32> {
    let base_px = (cell as f32 * CODE_PX_RATIO).min(CODE_PX_MAX);
    fit_cell_text_px(font, text, cell, base_px)
}

/// Fitted text with its advance width measured once at that size, so centering
/// a sheet's repeated labels costs nothing per cell.
#[derive(Clone, Copy)]
struct FittedText {
    px: f32,
    width: f32,
}

impl FittedText {
    /// Pair a fitted size with its measured width. `None` carries the fitting's
    /// "skip this stroke" decision through unchanged.
    fn fit(font: &Font, text: &str, px: Option<f32>) -> Option<Self> {
        px.map(|px| Self {
            px,
            width: measure_text(font, text, px),
        })
    }
}

/// Everything one canonical code needs while the grid is drawn: its fill RGB,
/// the contrast ink its label is painted in, and the fitted, pre-measured code
/// text. Built once per used code; it holds no glyph bitmap.
#[derive(Clone, Copy)]
struct CodeRender {
    rgb: [u8; 3],
    ink: [u8; 3],
    text: Option<FittedText>,
}

impl CodeRender {
    fn new(font: &Font, color: &Color, cell: u32) -> Self {
        Self {
            rgb: color.rgb,
            ink: contrast_text_rgb(color.rgb),
            text: FittedText::fit(font, color.code, fit_code_px(font, color.code, cell)),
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

fn sheet_font() -> &'static Font {
    static FONT: OnceLock<Font> = OnceLock::new();
    FONT.get_or_init(|| {
        Font::from_bytes(FONT_BYTES, fontdue::FontSettings::default())
            .expect("embedded pattern-sheet font")
    })
}

struct Glyph {
    metrics: Metrics,
    bitmap: Vec<u8>,
}

#[derive(Default)]
struct GlyphCache {
    /// Keyed by glyph, font size bits and the bold flag, so a cell's position
    /// can never influence the rasterized bitmap it draws.
    glyphs: HashMap<(char, u32, bool), Glyph>,
}

impl GlyphCache {
    fn get(&mut self, font: &Font, ch: char, px: f32, bold: bool) -> &Glyph {
        self.glyphs
            .entry((ch, px.to_bits(), bold))
            .or_insert_with(|| {
                let (metrics, mut bitmap) = font.rasterize(ch, px);
                if bold {
                    thicken_horizontally(&mut bitmap, metrics.width, metrics.height);
                }
                Glyph { metrics, bitmap }
            })
    }
}

/// Deterministic horizontal bold on the rasterized coverage mask: each pixel
/// keeps the stronger of its own coverage and a fixed share of its left
/// neighbour. The glyph box and advance width are left untouched, so centering
/// and the fitted width budget cannot drift, and the result depends only on the
/// glyph, its size and this flag — never on where it lands on the sheet.
fn thicken_horizontally(bitmap: &mut [u8], width: usize, height: usize) {
    /// Share of the left neighbour's coverage folded in (about one half).
    const NEIGHBOUR_WEIGHT: u32 = 128;
    for row in 0..height {
        let base = row * width;
        // Right to left so each pixel reads its neighbour's *original* coverage
        // instead of cascading the thickening across the whole glyph.
        for col in (1..width).rev() {
            let mixed = ((u32::from(bitmap[base + col - 1]) * NEIGHBOUR_WEIGHT + 127) / 255) as u8;
            if mixed > bitmap[base + col] {
                bitmap[base + col] = mixed;
            }
        }
    }
}

fn measure_text(font: &Font, text: &str, px: f32) -> f32 {
    text.chars()
        .map(|ch| font.metrics(ch, px).advance_width)
        .sum()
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

fn logo_dest_size(logo: &LogoRgba) -> (u32, u32) {
    let logo_h = (HEADER_H as f32 * 0.72).round().clamp(18.0, 36.0) as u32;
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

#[allow(clippy::too_many_arguments)] // Mirrors the sheet layout parameters.
fn draw_header(
    image: &mut RgbImage,
    font: &Font,
    cache: &mut GlyphCache,
    header: &str,
    ui_px: f32,
    brand_px: f32,
    pad: u32,
    content_w: u32,
) {
    let cy = pad as f32 + HEADER_H as f32 * 0.5;
    draw_text(
        image,
        font,
        cache,
        header,
        pad as f32,
        cy + ui_px * 0.35,
        ui_px,
        INK_RGB,
        false,
    );
    let logo = sheet_logo();
    let (logo_w_est, logo_h) = logo_dest_size(logo);
    let brand_w = measure_text(font, BRAND_NAME, brand_px);
    let brand_x = pad as f32 + content_w as f32 - brand_w;
    let logo_x = (brand_x - BRAND_GAP - logo_w_est as f32).round().max(0.0) as u32;
    let logo_y = pad + HEADER_H.saturating_sub(logo_h) / 2;
    let logo_w = blit_logo(image, logo, logo_x, logo_y, logo_h);
    draw_text(
        image,
        font,
        cache,
        BRAND_NAME,
        (logo_x + logo_w) as f32 + BRAND_GAP,
        cy + brand_px * 0.35,
        brand_px,
        INK_RGB,
        false,
    );
}

#[allow(clippy::too_many_arguments)] // Text drawing needs font, cache, geometry and ink.
fn draw_fitted_centered(
    image: &mut RgbImage,
    font: &Font,
    cache: &mut GlyphCache,
    text: &str,
    fitted: FittedText,
    cx: f32,
    cy: f32,
    rgb: [u8; 3],
    bold: bool,
) {
    draw_text(
        image,
        font,
        cache,
        text,
        cx - fitted.width * 0.5,
        cy + fitted.px * 0.35,
        fitted.px,
        rgb,
        bold,
    );
}

#[allow(clippy::too_many_arguments)] // Text drawing needs font, cache, geometry and ink.
fn draw_text(
    image: &mut RgbImage,
    font: &Font,
    cache: &mut GlyphCache,
    text: &str,
    x: f32,
    baseline: f32,
    px: f32,
    rgb: [u8; 3],
    bold: bool,
) {
    if text.is_empty() || px < MIN_READABLE_PX {
        return;
    }
    let mut pen_x = x;
    for ch in text.chars() {
        let glyph = cache.get(font, ch, px, bold);
        let metrics = &glyph.metrics;
        let glyph_x = pen_x + metrics.xmin as f32;
        let glyph_y = baseline - (metrics.height as f32 + metrics.ymin as f32);
        for row in 0..metrics.height {
            for col in 0..metrics.width {
                let cover = glyph.bitmap[row * metrics.width + col];
                if cover <= 2 {
                    continue;
                }
                blend(
                    image,
                    (glyph_x + col as f32).round() as i32,
                    (glyph_y + row as f32).round() as i32,
                    rgb,
                    cover,
                );
            }
        }
        pen_x += metrics.advance_width;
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

fn blend(image: &mut RgbImage, x: i32, y: i32, rgb: [u8; 3], cover: u8) {
    if x < 0 || y < 0 {
        return;
    }
    let (x, y) = (x as u32, y as u32);
    if x >= image.width() || y >= image.height() {
        return;
    }
    let a = f32::from(cover) / 255.0;
    let inv = 1.0 - a;
    let pixel = image.get_pixel_mut(x, y);
    for (i, rgb_c) in rgb.iter().enumerate() {
        pixel.0[i] = (f32::from(*rgb_c) * a + f32::from(pixel.0[i]) * inv).round() as u8;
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
    };

    fn sheet_plan(c: &Canvas) -> SheetPlan {
        plan_sheet(&c.frame(), &counts(&c.frame()))
    }

    /// Cell edge, page pad and grid origin of the sheet for this canvas.
    fn origins(c: &Canvas) -> (u32, u32, u32) {
        let plan = sheet_plan(c);
        let pad = plan.layout.pad;
        (plan.cell, pad, pad + HEADER_H + plan.layout.header_gap)
    }

    #[test]
    fn shape_codes_drive_chart_counts_not_just_rgb() {
        // Issue #3: primitives used to leave codes as H2/empty, so charts were wrong.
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
        let im = image::load_from_memory(&encode_png(&c.frame()).unwrap())
            .unwrap()
            .to_rgb8();
        let (cell, pad, origin_y) = origins(&c);
        let inset = |x: u32, y: u32| {
            let x0 = pad + (x + 1) * cell;
            let y0 = origin_y + (y + 1) * cell;
            (x0 + 3, y0 + 3, x0 + cell - 3, y0 + cell - 3)
        };
        let (x0, y0, x1, y1) = inset(2, 0);
        assert!((y0..y1).all(|y| (x0..x1).all(|x| im.get_pixel(x, y).0 == [255; 3])));
        let (x0, y0, x1, y1) = inset(0, 0);
        assert!((y0..y1).any(|y| {
            (x0..x1).any(|x| {
                let p = im.get_pixel(x, y).0;
                p[0] < 40 && p[1] < 40 && p[2] < 40
            })
        }));
        let (x0, y0, x1, y1) = inset(1, 0);
        assert!(
            (y0..y1).any(|y| { (x0..x1).any(|x| im.get_pixel(x, y).0.iter().all(|v| *v > 240)) })
        );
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
        let im = image::load_from_memory(&encode_png(&c.frame()).unwrap())
            .unwrap()
            .to_rgb8();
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
            (pad..pad + HEADER_H)
                .any(|y| { (pad..pad + 80).any(|x| im.get_pixel(x, y).0 != [255; 3]) })
        );
    }

    #[test]
    fn font_covers_codes_and_counting_lines_expand_from_center() {
        let font = sheet_font();
        for ch in "尺寸色板总颜色数拼豆×/MARD豆图工坊() 0123456789".chars() {
            assert_ne!(font.lookup_glyph_index(ch), 0, "{ch}");
        }
        for mode in [
            PaletteMode::Colors24,
            PaletteMode::Colors144,
            PaletteMode::Colors221,
        ] {
            for color in mode.colors() {
                for ch in color.code.chars() {
                    assert_ne!(font.lookup_glyph_index(ch), 0, "{}", color.code);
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
        let im = image::load_from_memory(&encode_png(&c.frame()).unwrap())
            .unwrap()
            .to_rgb8();
        let (cell, pad, _) = origins(&c);
        assert!(im.width() > (1 + 2) * cell + pad);
        assert!(counts(&c.frame()).is_empty());
        assert!((0..im.width()).any(|x| {
            (pad..pad + HEADER_H).any(|y| {
                let p = im.get_pixel(x, y).0;
                p[0] > 200 && p[1] < 80 && p[2] < 100
            })
        }));
    }

    #[test]
    fn sheet_stays_within_xhs_cap_and_codes_fit_cells() {
        let font = sheet_font();
        let px = fit_code_px(font, "A12", 20).expect("A12 fits in a 20px cell");
        assert!(px >= MIN_READABLE_PX);
        assert!(measure_text(font, "A12", px) <= 20.0 * CODE_FIT + 0.5);
        // A cell too small for a readable code is skipped, not forced back up.
        assert_eq!(fit_code_px(font, "A12", 2), None);

        // Typical XHS grid: 104×104 with a full legend.
        let mut c = Canvas::new(104, 104, PaletteMode::Colors221).unwrap();
        c.paint_line(0, 0, 103, 0, "F5", BrushSize::One).unwrap();
        let im = image::load_from_memory(&encode_png(&c.frame()).unwrap())
            .unwrap()
            .to_rgb8();
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);
    }

    fn decode(c: &Canvas) -> RgbImage {
        image::load_from_memory(&encode_png(&c.frame()).unwrap())
            .unwrap()
            .to_rgb8()
    }

    /// Bounding box of the four-sided index band (the only INDEX_RGB pixels),
    /// which frames the grid exactly.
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

    /// Rightmost non-page pixel in a row range, for checking that content is
    /// not clipped by the sheet edge.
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
        // 12×16 with 180 distinct codes: the header widens the content, so the
        // legend must lay out against that width instead of collapsing the
        // cells to fit a legend squeezed into the grid width.
        let mode = PaletteMode::Colors221;
        let mut c = Canvas::new_empty(12, 16, mode).unwrap();
        let updates: Vec<PixelUpdate> = mode
            .colors()
            .iter()
            .take(180)
            .enumerate()
            .map(|(i, color)| PixelUpdate {
                x: (i % 12) as u32,
                y: (i / 12) as u32,
                color: color.code.to_string(),
            })
            .collect();
        c.paint(&updates, BrushSize::One).unwrap();
        assert_eq!(counts(&c.frame()).len(), 180);

        let im = decode(&c);
        let (min_x, min_y, max_x, _) = index_band_bounds(&im);
        let cell = (max_x - min_x + 1) / (12 + 2);
        assert!(
            cell >= 8,
            "12×16 with 180 codes collapsed the cells to {cell}px"
        );
        assert!(im.width() <= MAX_SHEET_SIDE, "width {}", im.width());
        assert!(im.height() <= MAX_SHEET_SIDE, "height {}", im.height());
        // The sheet must widen for the header instead of clipping it: the
        // header keeps at least the page pad on its right edge.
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
        // The grid starts at x = pad, so the index band's left edge is the pad.
        let pad = min_x;
        let grid_bottom = max_y + 1;
        assert!(
            im.height() > grid_bottom + pad,
            "expected a legend block below the grid (sheet {}px, grid bottom {grid_bottom}, pad {pad})",
            im.height()
        );
    }

    #[test]
    fn empty_canvas_reserves_no_legend_height() {
        let c = Canvas::new_empty(16, 16, PaletteMode::Colors221).unwrap();
        let im = decode(&c);
        let (min_x, min_y, max_x, max_y) = index_band_bounds(&im);
        let pad = min_x;
        let grid_bottom = max_y + 1;

        // No legend block: the page below the grid is exactly the bottom pad.
        assert_eq!(bottom_margin_to(&im, grid_bottom), pad);
        assert!(
            (grid_bottom..im.height())
                .all(|y| (0..im.width()).all(|x| im.get_pixel(x, y).0 == PAGE_RGB))
        );

        // Header above the index band.
        assert!((0..min_y).any(|y| (0..im.width()).any(|x| im.get_pixel(x, y).0 != PAGE_RGB)));
        // Counting lines inside the grid.
        assert!(
            (min_y..grid_bottom)
                .any(|y| { (min_x..max_x + 1).any(|x| im.get_pixel(x, y).0 == MAJOR_LINE_RGB) })
        );
        // Four-sided 1-based index band, complete on all four sides.
        let cell = (max_x - min_x + 1) / (16 + 2);
        assert!(cell >= 1);
        assert_eq!(max_x - min_x + 1, (16 + 2) * cell);
        assert_eq!(max_y - min_y + 1, (16 + 2) * cell);
    }

    #[test]
    fn large_grid_is_downscaled_to_cap() {
        // Pathological layout: even cell=1 overflows the cap.
        let cell = resolve_cell_size(3000, 8, 2, 0);
        assert_eq!(cell, 1);
        let wide = RgbImage::from_pixel(3000, 8, Rgb(PAGE_RGB));
        let fitted = downscale_to_fit(wide);
        assert!(fitted.width() <= MAX_SHEET_SIDE);
        assert!(fitted.height() <= MAX_SHEET_SIDE);

        // Full-size canvas must still produce a printable sheet under the cap.
        let mut c = Canvas::new(128, 128, PaletteMode::Colors221).unwrap();
        c.paint_line(0, 0, 127, 0, "F5", BrushSize::One).unwrap();
        let im = image::load_from_memory(&encode_png(&c.frame()).unwrap())
            .unwrap()
            .to_rgb8();
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);
    }

    /// Paint every cell of a `width × height` canvas, cycling through the
    /// first `used` palette colors.
    fn canvas_cycling(width: u32, height: u32, used: usize) -> Canvas {
        let mode = PaletteMode::Colors221;
        let mut c = Canvas::new(width, height, mode).unwrap();
        let colors = mode.colors();
        let updates: Vec<PixelUpdate> = (0..(width * height))
            .map(|i| PixelUpdate {
                x: i % width,
                y: i / width,
                color: colors[(i as usize) % used].code.to_string(),
            })
            .collect();
        c.paint(&updates, BrushSize::One).unwrap();
        c
    }

    #[test]
    fn legend_count_stays_inside_the_swatch() {
        // 128×128 of one bead: a single minimum-width legend swatch holding the
        // largest possible count, `(16384)`.
        let c = Canvas::new(128, 128, PaletteMode::Colors221).unwrap();
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let layout = plan.layout;
        assert_eq!(layout.swatch, 36, "expected a minimum-width legend swatch");
        let legend_top =
            layout.pad + HEADER_H + layout.header_gap + layout.grid_px_h + layout.section_gap;
        let swatch_x0 = layout.pad;
        let swatch_x1 = swatch_x0 + layout.swatch;
        // Neither side of the swatch may receive ink: the right strip is the
        // gap before the next swatch, the left strip is the page padding.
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
        // The count line sits in the lower half of the swatch, and it is still
        // drawn there, just fitted to the swatch width.
        let count_top = legend_top + layout.swatch / 2;
        let count_ink = (count_top..legend_top + layout.swatch)
            .any(|y| (swatch_x0..swatch_x1).any(|x| im.get_pixel(x, y).0[0] < 128));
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
        let origin_y = pad + HEADER_H + plan.layout.header_gap;
        let grid_w = c.frame().width();
        let grid_h = c.frame().height();
        // Every cell still carries its 3-character code: some pixel inside the
        // cell is far enough from the fill to be ink (counting lines excluded).
        for gy in 0..grid_h {
            for gx in 0..grid_w {
                let fill = colors[((gy * grid_w + gx) as usize) % colors.len()].rgb;
                let x0 = pad + (gx + 1) * cell;
                let y0 = origin_y + (gy + 1) * cell;
                let inked = (y0..y0 + cell).any(|y| {
                    (x0..x0 + cell).any(|x| {
                        let p = im.get_pixel(x, y).0;
                        p != fill && p != MAJOR_LINE_RGB
                    })
                });
                assert!(inked, "cell ({gx}, {gy}) lost its code");
            }
        }
        // The 1-based index band: label-free corners catch any number that
        // spills out of its cell, and every labelled cell keeps its number.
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
        let mut labels = Vec::new();
        for gx in 1..=grid_w {
            labels.push((gx, 0));
            labels.push((gx, grid_h + 1));
        }
        for gy in 1..=grid_h {
            labels.push((0, gy));
            labels.push((grid_w + 1, gy));
        }
        for (gx, gy) in labels {
            let x0 = pad + gx * cell;
            let y0 = origin_y + gy * cell;
            let inked = (y0..y0 + cell).any(|y| {
                (x0..x0 + cell).any(|x| {
                    let p = im.get_pixel(x, y).0;
                    p != INDEX_RGB && p != MAJOR_LINE_RGB
                })
            });
            assert!(inked, "index cell ({gx}, {gy}) lost its number");
        }
        // Adjacent legend swatches never receive each other's text.
        let swatch = plan.layout.swatch;
        let legend_gap = plan.layout.gap;
        let legend_top = origin_y + plan.layout.grid_px_h + plan.layout.section_gap;
        for (i, _) in colors.iter().enumerate() {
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
    fn minimum_cell_index_numbers_stay_inside_their_cells() {
        // 2×127 with all 221 codes hits the smallest cell edge the layout can
        // produce; the side index runs to 127 and used to be forced to 8px.
        let mode = PaletteMode::Colors221;
        let c = canvas_cycling(2, 127, mode.colors().len());
        assert_eq!(counts(&c.frame()).len(), mode.colors().len());
        let plan = sheet_plan(&c);
        // The old 8px index floor overflowed a cell once `0.94 * cell < 12px`.
        assert!(
            plan.cell < 12,
            "expected a small cell edge, got {}",
            plan.cell
        );
        let im = decode(&c);
        assert!(im.width() <= MAX_SHEET_SIDE);
        assert!(im.height() <= MAX_SHEET_SIDE);

        let cell = plan.cell;
        let pad = plan.layout.pad;
        let origin_y = pad + HEADER_H + plan.layout.header_gap;
        let grid_w = c.frame().width();
        let grid_h = c.frame().height();
        // Nothing may bleed into the page margin just outside the left index
        // band: the band starts at x = pad, so column `pad - 1` stays page white.
        for y in origin_y..(origin_y + (grid_h + 2) * cell) {
            assert_eq!(
                im.get_pixel(pad - 1, y).0,
                PAGE_RGB,
                "ink bled into the left page margin at y={y}"
            );
        }
        // Label-free corner cells: 3-digit index entries must not spill in.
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
                        "3-digit index bled into the corner cell at ({x}, {y})"
                    );
                }
            }
        }
        // The 3-digit side numbers are still drawn in their own cells.
        for gy in [100u32, grid_h] {
            let x0 = pad;
            let y0 = origin_y + gy * cell;
            let inked = (y0..y0 + cell).any(|y| {
                (x0..x0 + cell).any(|x| {
                    let p = im.get_pixel(x, y).0;
                    p != INDEX_RGB && p != MAJOR_LINE_RGB
                })
            });
            assert!(inked, "3-digit index {gy} was not drawn");
        }
    }

    /// #34: bold strokes must be a property of the glyph, not of the cell
    /// position. Two adjacent `H2` beads render the same code at the same font
    /// size, so their in-cell ink masks have to match pixel for pixel.
    #[test]
    fn adjacent_h2_cells_render_identical_ink() {
        let mode = PaletteMode::Colors221;
        let c = Canvas::new(12, 12, mode).unwrap();
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let fill = crate::palette::resolve_color(mode, "H2").unwrap().rgb;
        let cell = plan.cell;
        let ink = |gx: u32, gy: u32| -> Vec<Vec<bool>> {
            let x0 = plan.layout.pad + (gx + 1) * cell;
            let y0 = plan.layout.pad + HEADER_H + plan.layout.header_gap + (gy + 1) * cell;
            (0..cell)
                .map(|dy| {
                    (0..cell)
                        .map(|dx| im.get_pixel(x0 + dx, y0 + dy).0 != fill)
                        .collect()
                })
                .collect()
        };
        // Cells (1, 2) and (2, 2) sit between counting lines on all sides.
        let left = ink(1, 2);
        let right = ink(2, 2);
        let count = |mask: &[Vec<bool>]| mask.iter().flatten().filter(|v| **v).count();
        assert!(count(&left) > 0, "the H2 bead code was not drawn");
        assert_eq!(
            count(&left),
            count(&right),
            "adjacent H2 cells rendered different ink amounts"
        );
        assert_eq!(
            left, right,
            "adjacent H2 cells rendered different glyph bitmaps"
        );
    }

    /// #34: boldening happens inside the glyph bitmap, so ink may never escape
    /// the bead cell it labels (including the right-hand `CODE_FIT` margin).
    #[test]
    fn bold_code_ink_stays_inside_its_cell() {
        let mode = PaletteMode::Colors221;
        let mut c = Canvas::new_empty(128, 128, mode).unwrap();
        let (gx, gy) = (6u32, 6u32);
        c.paint(
            &[PixelUpdate {
                x: gx,
                y: gy,
                color: "A12".into(),
            }],
            BrushSize::One,
        )
        .unwrap();
        let plan = sheet_plan(&c);
        // The 2048px sheet cap squeezes this cell down to its tight layout.
        assert!(plan.cell <= 16, "expected a tight cell, got {}", plan.cell);
        let im = decode(&c);
        let cell = plan.cell;
        let x0 = plan.layout.pad + (gx + 1) * cell;
        let y0 = plan.layout.pad + HEADER_H + plan.layout.header_gap + (gy + 1) * cell;
        let fill = crate::palette::resolve_color(mode, "A12").unwrap().rgb;
        let mut right = None;
        for y in y0..y0 + cell {
            for x in x0..x0 + cell {
                if im.get_pixel(x, y).0 != fill {
                    right = Some(right.map_or(x, |r: u32| r.max(x)));
                }
            }
        }
        let right = right.expect("the A12 code was not drawn");
        // The right margin the layout reserves for a fitted code.
        let margin = ((cell as f32 * (1.0 - CODE_FIT)) / 2.0).ceil() as u32;
        assert!(
            right + margin < x0 + cell,
            "bold ink reached the cell edge: right {right}, margin {margin}, edge {}",
            x0 + cell
        );
        // This cell is framed by counting lines, so its 2px ring is clean page.
        for y in (y0 - 2)..(y0 + cell + 2) {
            for x in (x0 - 2)..(x0 + cell + 2) {
                if (x0..x0 + cell).contains(&x) && (y0..y0 + cell).contains(&y) {
                    continue;
                }
                assert_eq!(
                    im.get_pixel(x, y).0,
                    PAGE_RGB,
                    "bold ink escaped the cell at ({x}, {y})"
                );
            }
        }
    }

    /// #34: the bold variant is cached per (char, size, bold) and is a pure
    /// function of the glyph: same bitmap everywhere, same advance and bitmap
    /// box as the plain glyph, and no ink outside that box.
    #[test]
    fn bold_glyph_bitmaps_are_deterministic_and_keep_the_glyph_box() {
        let font = sheet_font();
        let mut cache = GlyphCache::default();
        let px = 20.0;
        struct Snapshot {
            bitmap: Vec<u8>,
            box_: (usize, usize, i32, i32, f32),
        }
        let snapshot = |g: &Glyph| Snapshot {
            bitmap: g.bitmap.clone(),
            box_: (
                g.metrics.width,
                g.metrics.height,
                g.metrics.xmin,
                g.metrics.ymin,
                g.metrics.advance_width,
            ),
        };
        let first = snapshot(cache.get(font, 'H', px, true));
        // Unrelated lookups must not change the cached bold variant.
        let _ = cache.get(font, 'H', px, false);
        let _ = cache.get(font, '2', px, true);
        let second = snapshot(cache.get(font, 'H', px, true));
        assert_eq!(
            first.bitmap, second.bitmap,
            "bold glyph bitmap depended on cache history"
        );
        assert_eq!(
            first.box_, second.box_,
            "bold glyph metrics depended on cache history"
        );

        let plain = snapshot(cache.get(font, 'H', px, false));
        assert_eq!(
            first.box_, plain.box_,
            "bolding changed the advance width or glyph box"
        );
        assert_eq!(
            first.bitmap.len(),
            first.box_.0 * first.box_.1,
            "bold glyph bitmap changed size"
        );
        let mut added = 0;
        for (bold, plain) in first.bitmap.iter().zip(plain.bitmap.iter()) {
            assert!(*bold >= *plain, "bolding removed glyph coverage");
            if bold > plain {
                added += 1;
            }
        }
        assert!(added > 0, "bold glyph added no coverage");
    }

    /// #35: every bead cell is filled from the palette entry of the code it
    /// stores — the same value the per-code render table caches — and a space
    /// stays on the page color, so H2 remains distinguishable from an empty
    /// cell.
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
        let plan = sheet_plan(&c);
        let im = decode(&c);
        let cell = plan.cell;
        // Inside corner of a cell's top row: clear of the centered code and of
        // the counting lines drawn on the cell borders.
        let inset = |gx: u32| {
            (
                plan.layout.pad + (gx + 1) * cell + 2,
                plan.layout.pad + HEADER_H + plan.layout.header_gap + cell + 2,
            )
        };
        for (gx, code) in [(0u32, "F5"), (1, "A12"), (2, "H2")] {
            let (x, y) = inset(gx);
            assert_eq!(
                im.get_pixel(x, y).0,
                crate::palette::resolve_color(mode, code).unwrap().rgb,
                "cell of {code} was not filled from its canonical code"
            );
        }
        let (h2_x, h2_y) = inset(2);
        assert_ne!(
            im.get_pixel(h2_x, h2_y).0,
            PAGE_RGB,
            "the H2 bead was drawn as a space"
        );
        let (space_x, space_y) = inset(3);
        assert_eq!(
            im.get_pixel(space_x, space_y).0,
            PAGE_RGB,
            "the empty cell was not left blank"
        );
    }

    #[test]
    fn fit_text_px_skips_sizes_below_the_readable_floor() {
        let font = sheet_font();
        // A 3-digit index in a 10px cell is fitted below the old 8px floor
        // instead of being pushed back up over the cell edge.
        let index_base = 10.0 * INDEX_PX_RATIO;
        let px = fit_cell_text_px(font, "128", 10, index_base).expect("readable fit");
        assert!(px < 8.0, "index kept the old 8px floor: {px}");
        assert!(px >= MIN_READABLE_PX);
        assert!(measure_text(font, "128", px) <= 10.0 * CODE_FIT + f32::EPSILON);
        // A wide code in an 8px cell shrinks below the old 6px floor as well.
        let px = fit_code_px(font, "A12", 8).expect("readable fit");
        assert!(px < 6.0, "code kept the old 6px floor: {px}");
        assert!(px >= MIN_READABLE_PX);
        assert!(measure_text(font, "A12", px) <= 8.0 * CODE_FIT + f32::EPSILON);
        // When even the readable floor overflows, fitting returns None so the
        // caller skips the stroke instead of drawing past the cell.
        assert_eq!(fit_code_px(font, "A12", 4), None);
        assert_eq!(fit_cell_text_px(font, "128", 4, 4.0 * INDEX_PX_RATIO), None);
        assert_eq!(fit_text_px(font, "128", 12.0, 2.0, MIN_READABLE_PX), None);
        assert_eq!(
            fit_text_px(font, "128", 12.0, 100.0, MIN_READABLE_PX),
            Some(12.0)
        );
    }
}
