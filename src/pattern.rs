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

    let index_px = (cell as f32 * INDEX_PX_RATIO).clamp(8.0, INDEX_PX_MAX);
    let index_fit = (cell as f32 * CODE_FIT).max(8.0);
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
                    (1..=grid_w).contains(&gx).then(|| gx.to_string())
                } else if gx == 0 || gx == grid_w + 1 {
                    (1..=grid_h).contains(&gy).then(|| gy.to_string())
                } else {
                    None
                };
                if let Some(text) = label {
                    let mut ix = index_px;
                    let w = measure_text(font, &text, ix);
                    if w > index_fit && w > 0.0 {
                        ix *= index_fit / w;
                    }
                    let ix = ix.max(8.0);
                    // Match bead-code weight: second pass thickens strokes.
                    draw_text_centered(
                        &mut image,
                        font,
                        &mut glyphs,
                        &text,
                        cx,
                        cy,
                        ix,
                        [255, 255, 255],
                    );
                    draw_text_centered(
                        &mut image,
                        font,
                        &mut glyphs,
                        &text,
                        cx + 0.45,
                        cy,
                        ix,
                        [255, 255, 255],
                    );
                }
                continue;
            }
            let x = gx - 1;
            let y = gy - 1;
            // Read the stored cell directly: O(1) canonical code and RGB.
            let index = (y * grid_w + x) as usize;
            let code = frame.code_at(index);
            let fill = frame.rgb_at(index).unwrap_or(PAGE_RGB);
            fill_rect(&mut image, x0, y0, x0 + cell, y0 + cell, fill);
            if let Some(code) = code {
                let code_px = fit_code_px(font, code, cell);
                let ink = contrast_text_rgb(fill);
                // Second pass at +0.45px thickens strokes so codes survive
                // platform downscale (XHS compress) without going muddy.
                draw_text_centered(&mut image, font, &mut glyphs, code, cx, cy, code_px, ink);
                draw_text_centered(
                    &mut image,
                    font,
                    &mut glyphs,
                    code,
                    cx + 0.45,
                    cy,
                    code_px,
                    ink,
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
        let swatch_px = (swatch as f32 * LEGEND_PX_RATIO).clamp(9.0, 22.0);
        let line_gap = swatch_px * 1.15;
        for (i, color) in used.iter().enumerate() {
            let row = i as u32 / per_row;
            let col = i as u32 % per_row;
            let x0 = pad + col * (swatch + legend_gap);
            let y0 = legend_top + row * (swatch + legend_gap);
            fill_rect(&mut image, x0, y0, x0 + swatch, y0 + swatch, color.rgb);
            let text_rgb = contrast_text_rgb(color.rgb);
            let cx = x0 as f32 + swatch as f32 * 0.5;
            let cy = y0 as f32 + swatch as f32 * 0.5;
            let count = format!("({})", counts[color.code]);
            draw_text_centered(
                &mut image,
                font,
                &mut glyphs,
                color.code,
                cx,
                cy - line_gap * 0.5,
                swatch_px,
                text_rgb,
            );
            draw_text_centered(
                &mut image,
                font,
                &mut glyphs,
                &count,
                cx,
                cy + line_gap * 0.5,
                swatch_px,
                text_rgb,
            );
        }
    }

    let image = downscale_to_fit(image);
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(image).write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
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

/// Font size that fills most of a bead cell, shrinking only when the code
/// would clip. Keeps codes readable after external downscale.
fn fit_code_px(font: &Font, text: &str, cell: u32) -> f32 {
    let mut px = (cell as f32 * CODE_PX_RATIO).clamp(6.0, CODE_PX_MAX);
    let max_w = cell as f32 * CODE_FIT;
    let w = measure_text(font, text, px);
    if w > max_w && w > 0.0 {
        px *= max_w / w;
    }
    px.max(6.0)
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
    glyphs: HashMap<(char, u32), Glyph>,
}

impl GlyphCache {
    fn get(&mut self, font: &Font, ch: char, px: f32) -> &Glyph {
        self.glyphs.entry((ch, px.to_bits())).or_insert_with(|| {
            let (metrics, bitmap) = font.rasterize(ch, px);
            Glyph { metrics, bitmap }
        })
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
    );
}

#[allow(clippy::too_many_arguments)] // Text drawing needs font, cache, geometry and ink.
fn draw_text_centered(
    image: &mut RgbImage,
    font: &Font,
    cache: &mut GlyphCache,
    text: &str,
    cx: f32,
    cy: f32,
    px: f32,
    rgb: [u8; 3],
) {
    let text_w = measure_text(font, text, px);
    draw_text(
        image,
        font,
        cache,
        text,
        cx - text_w * 0.5,
        cy + px * 0.35,
        px,
        rgb,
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
) {
    if text.is_empty() || px < 4.0 {
        return;
    }
    let mut pen_x = x;
    for ch in text.chars() {
        let glyph = cache.get(font, ch, px);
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
        let px = fit_code_px(font, "A12", 20);
        assert!(px >= 6.0);
        assert!(measure_text(font, "A12", px) <= 20.0 * CODE_FIT + 0.5);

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
        let bottom = bottom_margin_to(&im, grid_bottom);
        assert!(
            grid_bottom + bottom > grid_bottom,
            "expected a legend below the grid"
        );
        assert_eq!(
            bottom, pad,
            "legend bottom margin was {bottom}px, pad {pad}px"
        );
        assert_ne!(bottom, pad * 3, "legend block kept its old doubled padding");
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
}
