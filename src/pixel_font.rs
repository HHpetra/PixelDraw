//! Pure 1-bit binary pixel fonts for bead pattern sheets and coordinate labels.
//!
//! Every glyph is rendered at an exact integer scale (`1×`, `2×`, …) onto
//! integer pixel coordinates with no anti-aliasing or sub-pixel alpha blending,
//! keeping tiny bead codes crisp on dense sheets.
//!
//! # Licensing
//! - `Tiny3x5`, `Medium4x6`, `Regular5x7` ASCII label tables and the 2-color
//!   pixel badge bitmap (`draw_xhs_badge`) are original to PixelDraw and
//!   licensed under MIT (`LICENSE`); the third-party trademark notice for
//!   "小红书" remains documented in `THIRD_PARTY.md`.
//! - The `FUSION_12_GLYPHS` subset used for the sheet header is extracted from
//!   **Fusion Pixel Font 12px Proportional zh_hans** (`v2026.11.10`,
//!   <https://github.com/TakWolf/fusion-pixel-font>), Copyright (c) 2022 TakWolf,
//!   and remains licensed under the **SIL Open Font License 1.1**
//!   (`assets/FUSION_PIXEL_OFL.txt`; no Reserved Font Name).

use image::{Rgb, RgbImage};

/// Compact ASCII bitmap face for bead codes, index numbers, legend swatches,
/// and `inspect_canvas` coordinate labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFace {
    Tiny3x5,
    Medium4x6,
    Regular5x7,
}

/// One tightly cropped ASCII glyph whose bits are stored MSB-first in each byte
/// (bit 7 = leftmost pixel column).
#[derive(Clone, Copy)]
pub struct AsciiGlyph {
    pub width: u32,
    pub rows: &'static [u8],
}

impl PixelFace {
    /// Largest to smallest face order for automatic fitting.
    pub const ALL_DESC: [Self; 3] = [Self::Regular5x7, Self::Medium4x6, Self::Tiny3x5];

    /// Native glyph height in pixels at `scale = 1`.
    pub const fn height(self) -> u32 {
        match self {
            Self::Tiny3x5 => 5,
            Self::Medium4x6 => 6,
            Self::Regular5x7 => 7,
        }
    }

    /// Look up a supported ASCII label glyph (`A`–`H`, `M`, `0`–`9`, `(`, `)`).
    pub fn glyph(self, ch: char) -> Option<AsciiGlyph> {
        match self {
            Self::Tiny3x5 => tiny_3x5(ch),
            Self::Medium4x6 => medium_4x6(ch),
            Self::Regular5x7 => regular_5x7(ch),
        }
    }

    /// Exact ink width in pixels at integer `scale` (1 scaled pixel gap between
    /// adjacent characters; 0 when `text` is empty or contains an unknown char).
    pub fn measure(self, text: &str, scale: u32) -> Option<u32> {
        if text.is_empty() || scale == 0 {
            return None;
        }
        let mut total = 0u32;
        for (i, ch) in text.chars().enumerate() {
            let g = self.glyph(ch)?;
            if i > 0 {
                total += 1;
            }
            total += g.width;
        }
        Some(total * scale)
    }

    /// Draw `text` with top-left ink box at `(x, y)` using solid integer-scaled
    /// binary pixels.
    pub fn draw(self, image: &mut RgbImage, text: &str, x: i32, y: i32, scale: u32, rgb: [u8; 3]) {
        if text.is_empty() || scale == 0 {
            return;
        }
        let s = scale as i32;
        let mut pen_x = x;
        for (i, ch) in text.chars().enumerate() {
            let Some(g) = self.glyph(ch) else {
                continue;
            };
            if i > 0 {
                pen_x += s;
            }
            for (row_idx, &bits) in g.rows.iter().enumerate() {
                for col in 0..g.width {
                    if (bits & (0x80u8 >> col)) != 0 {
                        put_scaled_pixel(
                            image,
                            pen_x + col as i32 * s,
                            y + row_idx as i32 * s,
                            s,
                            rgb,
                        );
                    }
                }
            }
            pen_x += g.width as i32 * s;
        }
    }
}

/// Integer pixel bounding box `[x, x + w) × [y, y + h)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectBox {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Draw `text` horizontally and vertically centered inside `bounds`.
pub fn draw_ascii_centered(
    image: &mut RgbImage,
    face: PixelFace,
    scale: u32,
    text: &str,
    bounds: RectBox,
    rgb: [u8; 3],
) {
    let Some(tw) = face.measure(text, scale) else {
        return;
    };
    let th = face.height() * scale;
    let x = bounds.x as i32 + (bounds.w as i32 - tw as i32) / 2;
    let y = bounds.y as i32 + (bounds.h as i32 - th as i32) / 2;
    face.draw(image, text, x, y, scale, rgb);
}

/// Encode ASCII bit-pattern rows (`'.'` = off, `'#'` = on) MSB-first into `u8`.
const fn pack_row_u8(s: &str) -> u8 {
    let bytes = s.as_bytes();
    assert!(bytes.len() <= 8);
    let mut out = 0u8;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            out |= 0x80u8 >> i;
        }
        i += 1;
    }
    out
}

macro_rules! glyph_rows {
    ($w:expr, [$($row:literal),+ $(,)?]) => {
        AsciiGlyph {
            width: $w,
            rows: const { &[$(pack_row_u8($row)),+] },
        }
    };
}

/// 5 px tall compact face. `'1'` is 2 px wide so 3-digit index labels up to
/// `128` (`MAX_SIZE`) measure `2 + 1 + 3 + 1 + 3 = 10 px` and fit even inside
/// the tightest 10 px cells; `'G'` is 4 px wide to stay unmistakably distinct
/// from `'6'`; `'M'` is 5 px wide to retain a crisp inner V.
fn tiny_3x5(ch: char) -> Option<AsciiGlyph> {
    let g = match ch {
        '0' => glyph_rows!(3, [".#.", "#.#", "#.#", "#.#", ".#."]),
        '1' => glyph_rows!(2, [".#", "##", ".#", ".#", ".#"]),
        '2' => glyph_rows!(3, ["##.", "..#", ".#.", "#..", "###"]),
        '3' => glyph_rows!(3, ["##.", "..#", ".##", "..#", "##."]),
        '4' => glyph_rows!(3, ["#.#", "#.#", "###", "..#", "..#"]),
        '5' => glyph_rows!(3, ["###", "#..", "##.", "..#", "##."]),
        '6' => glyph_rows!(3, [".##", "#..", "###", "#.#", "###"]),
        '7' => glyph_rows!(3, ["###", "..#", ".#.", ".#.", ".#."]),
        '8' => glyph_rows!(3, ["###", "#.#", "###", "#.#", "###"]),
        '9' => glyph_rows!(3, ["###", "#.#", "###", "..#", "##."]),
        'A' => glyph_rows!(3, [".#.", "#.#", "###", "#.#", "#.#"]),
        'B' => glyph_rows!(3, ["##.", "#.#", "##.", "#.#", "##."]),
        'C' => glyph_rows!(3, [".##", "#..", "#..", "#..", ".##"]),
        'D' => glyph_rows!(3, ["##.", "#.#", "#.#", "#.#", "##."]),
        'E' => glyph_rows!(3, ["###", "#..", "##.", "#..", "###"]),
        'F' => glyph_rows!(3, ["###", "#..", "##.", "#..", "#.."]),
        'G' => glyph_rows!(4, [".###", "#...", "#.##", "#..#", ".###"]),
        'H' => glyph_rows!(3, ["#.#", "#.#", "###", "#.#", "#.#"]),
        'M' => glyph_rows!(5, ["#...#", "##.##", "#.#.#", "#...#", "#...#"]),
        '(' => glyph_rows!(2, [".#", "#.", "#.", "#.", ".#"]),
        ')' => glyph_rows!(2, ["#.", ".#", ".#", ".#", "#."]),
        _ => return None,
    };
    Some(g)
}

/// 6 px tall medium face for mid-sized cells and stacked 3-char codes.
fn medium_4x6(ch: char) -> Option<AsciiGlyph> {
    let g = match ch {
        '0' => glyph_rows!(4, [".##.", "#..#", "#..#", "#..#", "#..#", ".##."]),
        '1' => glyph_rows!(3, [".#.", "##.", ".#.", ".#.", ".#.", "###"]),
        '2' => glyph_rows!(4, [".##.", "#..#", "..#.", ".#..", "#...", "####"]),
        '3' => glyph_rows!(4, ["###.", "...#", ".##.", "...#", "#..#", ".##."]),
        '4' => glyph_rows!(4, ["..#.", ".##.", "#.#.", "####", "..#.", "..#."]),
        '5' => glyph_rows!(4, ["####", "#...", "###.", "...#", "#..#", ".##."]),
        '6' => glyph_rows!(4, [".##.", "#...", "###.", "#..#", "#..#", ".##."]),
        '7' => glyph_rows!(4, ["####", "...#", "..#.", ".#..", ".#..", ".#.."]),
        '8' => glyph_rows!(4, [".##.", "#..#", ".##.", "#..#", "#..#", ".##."]),
        '9' => glyph_rows!(4, [".##.", "#..#", ".###", "...#", "...#", ".##."]),
        'A' => glyph_rows!(4, [".##.", "#..#", "#..#", "####", "#..#", "#..#"]),
        'B' => glyph_rows!(4, ["###.", "#..#", "###.", "#..#", "#..#", "###."]),
        'C' => glyph_rows!(4, [".###", "#...", "#...", "#...", "#...", ".###"]),
        'D' => glyph_rows!(4, ["###.", "#..#", "#..#", "#..#", "#..#", "###."]),
        'E' => glyph_rows!(4, ["####", "#...", "###.", "#...", "#...", "####"]),
        'F' => glyph_rows!(4, ["####", "#...", "###.", "#...", "#...", "#..."]),
        'G' => glyph_rows!(4, [".###", "#...", "#.##", "#..#", "#..#", ".###"]),
        'H' => glyph_rows!(4, ["#..#", "#..#", "####", "#..#", "#..#", "#..#"]),
        'M' => glyph_rows!(5, ["#...#", "##.##", "#.#.#", "#...#", "#...#", "#...#"]),
        '(' => glyph_rows!(2, [".#", "#.", "#.", "#.", "#.", ".#"]),
        ')' => glyph_rows!(2, ["#.", ".#", ".#", ".#", ".#", "#."]),
        _ => return None,
    };
    Some(g)
}

/// 7 px tall classic pixel face (`'0'` is slashed to stay unmistakable next to `'D'`).
fn regular_5x7(ch: char) -> Option<AsciiGlyph> {
    let g = match ch {
        '0' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "#..##", "#.#.#", "##..#", "#...#", ".###."
            ]
        ),
        '1' => glyph_rows!(3, [".#.", "##.", ".#.", ".#.", ".#.", ".#.", "###"]),
        '2' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "....#", "..##.", ".#...", "#....", "#####"
            ]
        ),
        '3' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "....#", "..##.", "....#", "#...#", ".###."
            ]
        ),
        '4' => glyph_rows!(
            5,
            [
                "...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#."
            ]
        ),
        '5' => glyph_rows!(
            5,
            [
                "#####", "#....", "####.", "....#", "....#", "#...#", ".###."
            ]
        ),
        '6' => glyph_rows!(
            5,
            [
                ".###.", "#....", "####.", "#...#", "#...#", "#...#", ".###."
            ]
        ),
        '7' => glyph_rows!(
            5,
            [
                "#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#..."
            ]
        ),
        '8' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###."
            ]
        ),
        '9' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "#...#", ".####", "....#", "#...#", ".###."
            ]
        ),
        'A' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"
            ]
        ),
        'B' => glyph_rows!(
            5,
            [
                "####.", "#...#", "#...#", "####.", "#...#", "#...#", "####."
            ]
        ),
        'C' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "#....", "#....", "#....", "#...#", ".###."
            ]
        ),
        'D' => glyph_rows!(
            5,
            [
                "####.", "#...#", "#...#", "#...#", "#...#", "#...#", "####."
            ]
        ),
        'E' => glyph_rows!(
            5,
            [
                "#####", "#....", "#....", "####.", "#....", "#....", "#####"
            ]
        ),
        'F' => glyph_rows!(
            5,
            [
                "#####", "#....", "#....", "####.", "#....", "#....", "#...."
            ]
        ),
        'G' => glyph_rows!(
            5,
            [
                ".###.", "#...#", "#....", "#..##", "#...#", "#...#", ".####"
            ]
        ),
        'H' => glyph_rows!(
            5,
            [
                "#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"
            ]
        ),
        'M' => glyph_rows!(
            5,
            [
                "#...#", "##.##", "#.#.#", "#.#.#", "#...#", "#...#", "#...#"
            ]
        ),
        '(' => glyph_rows!(3, ["..#", ".#.", "#..", "#..", "#..", ".#.", "..#"]),
        ')' => glyph_rows!(3, ["#..", ".#.", "..#", "..#", "..#", ".#.", "#.."]),
        _ => return None,
    };
    Some(g)
}

// ---------------------------------------------------------------------------
// Header pixel bitmap subset: Fusion Pixel Font 12px Proportional zh_hans
// Version: v2026.11.10 (https://github.com/TakWolf/fusion-pixel-font)
// License: SIL Open Font License 1.1 (see assets/FUSION_PIXEL_OFL.txt)
//
// Baseline is `y = 10` in the 11 px tall ink box (`0..11`), matching the BDF
// coordinates `top = 10 - (bbx_h + bbx_yoff)`. Every bitmap row is stored
// MSB-first in `u16` (bit 15 = column 0).
// ---------------------------------------------------------------------------

/// Native ink height (in pixels at `scale = 1`) of the header pixel font.
pub const HEADER_FONT_H: u32 = 11;

#[derive(Clone, Copy)]
struct HeaderGlyph {
    advance: u32,
    width: u32,
    x_off: u32,
    top: u32,
    rows: &'static [u16],
}

fn header_glyph(ch: char) -> Option<HeaderGlyph> {
    const fn g(
        advance: u32,
        width: u32,
        x_off: u32,
        top: u32,
        rows: &'static [u16],
    ) -> HeaderGlyph {
        HeaderGlyph {
            advance,
            width,
            x_off,
            top,
            rows,
        }
    }
    let glyph = match ch {
        ' ' => g(6, 0, 0, 0, &[]),
        '(' => g(
            6,
            3,
            1,
            0,
            &[
                0x2000, 0x4000, 0x4000, 0x8000, 0x8000, 0x8000, 0x8000, 0x8000, 0x4000, 0x4000,
                0x2000,
            ],
        ),
        ')' => g(
            6,
            3,
            1,
            0,
            &[
                0x8000, 0x4000, 0x4000, 0x2000, 0x2000, 0x2000, 0x2000, 0x2000, 0x4000, 0x4000,
                0x8000,
            ],
        ),
        '-' => g(6, 5, 0, 6, &[0xF800]),
        '/' => g(
            6,
            5,
            0,
            0,
            &[
                0x0800, 0x0800, 0x1000, 0x1000, 0x2000, 0x2000, 0x2000, 0x4000, 0x4000, 0x8000,
                0x8000,
            ],
        ),
        '0' => g(
            6,
            5,
            0,
            1,
            &[
                0x7000, 0x8800, 0x8800, 0x9800, 0xA800, 0xC800, 0x8800, 0x8800, 0x7000,
            ],
        ),
        '1' => g(
            6,
            3,
            1,
            1,
            &[
                0x4000, 0xC000, 0x4000, 0x4000, 0x4000, 0x4000, 0x4000, 0x4000, 0xE000,
            ],
        ),
        '2' => g(
            6,
            5,
            0,
            1,
            &[
                0x7000, 0x8800, 0x0800, 0x0800, 0x1000, 0x2000, 0x4000, 0x8000, 0xF800,
            ],
        ),
        '3' => g(
            6,
            5,
            0,
            1,
            &[
                0x7000, 0x8800, 0x0800, 0x0800, 0x3000, 0x0800, 0x0800, 0x8800, 0x7000,
            ],
        ),
        '4' => g(
            6,
            5,
            0,
            1,
            &[
                0x1000, 0x3000, 0x3000, 0x5000, 0x5000, 0x9000, 0xF800, 0x1000, 0x1000,
            ],
        ),
        '5' => g(
            6,
            5,
            0,
            1,
            &[
                0xF800, 0x8000, 0x8000, 0x8000, 0xF000, 0x0800, 0x0800, 0x8800, 0x7000,
            ],
        ),
        '6' => g(
            6,
            5,
            0,
            1,
            &[
                0x7000, 0x8800, 0x8000, 0x8000, 0xF000, 0x8800, 0x8800, 0x8800, 0x7000,
            ],
        ),
        '7' => g(
            6,
            5,
            0,
            1,
            &[
                0xF800, 0x0800, 0x0800, 0x1000, 0x1000, 0x2000, 0x2000, 0x2000, 0x2000,
            ],
        ),
        '8' => g(
            6,
            5,
            0,
            1,
            &[
                0x7000, 0x8800, 0x8800, 0x8800, 0x7000, 0x8800, 0x8800, 0x8800, 0x7000,
            ],
        ),
        '9' => g(
            6,
            5,
            0,
            1,
            &[
                0x7000, 0x8800, 0x8800, 0x8800, 0x7800, 0x0800, 0x0800, 0x8800, 0x7000,
            ],
        ),
        'A' => g(
            8,
            7,
            0,
            1,
            &[
                0x1000, 0x1000, 0x2800, 0x2800, 0x4400, 0x7C00, 0x4400, 0x8200, 0x8200,
            ],
        ),
        'D' => g(
            7,
            6,
            0,
            1,
            &[
                0xF000, 0x8800, 0x8400, 0x8400, 0x8400, 0x8400, 0x8400, 0x8800, 0xF000,
            ],
        ),
        'M' => g(
            8,
            7,
            0,
            1,
            &[
                0x8200, 0x8200, 0xC600, 0xC600, 0xAA00, 0xAA00, 0x9200, 0x9200, 0x9200,
            ],
        ),
        'R' => g(
            7,
            6,
            0,
            1,
            &[
                0xF800, 0x8400, 0x8400, 0x8400, 0xF800, 0x9000, 0x8800, 0x8800, 0x8400,
            ],
        ),
        '\u{00D7}' => g(6, 5, 0, 4, &[0x8800, 0x5000, 0x2000, 0x5000, 0x8800]),
        '图' => g(
            12,
            11,
            0,
            0,
            &[
                0xFFE0, 0x8820, 0x8F20, 0xB120, 0x8E20, 0xF1E0, 0x8C20, 0x8320, 0x9820, 0x8620,
                0xFFE0,
            ],
        ),
        '坊' => g(
            12,
            11,
            0,
            0,
            &[
                0x4200, 0x4100, 0x5FE0, 0xE400, 0x4400, 0x47C0, 0x4440, 0x6440, 0xC840, 0x0840,
                0x1180,
            ],
        ),
        '寸' => g(
            12,
            11,
            0,
            0,
            &[
                0x0080, 0x0080, 0xFFE0, 0x0080, 0x0080, 0x2080, 0x1080, 0x1080, 0x0080, 0x0080,
                0x0380,
            ],
        ),
        '尺' => g(
            12,
            11,
            0,
            0,
            &[
                0x3FC0, 0x2040, 0x2040, 0x2040, 0x3FC0, 0x2200, 0x2200, 0x2100, 0x4100, 0x4080,
                0x8060,
            ],
        ),
        '工' => g(
            12,
            11,
            0,
            0,
            &[
                0x7FC0, 0x0400, 0x0400, 0x0400, 0x0400, 0x0400, 0x0400, 0x0400, 0x0400, 0x0400,
                0xFFE0,
            ],
        ),
        '总' => g(
            12,
            11,
            0,
            0,
            &[
                0x2080, 0x1100, 0x7FC0, 0x4040, 0x4040, 0x7FC0, 0x0000, 0x5440, 0x5220, 0x90A0,
                0x0F80,
            ],
        ),
        '拼' => g(
            12,
            11,
            0,
            0,
            &[
                0x4420, 0x4240, 0xEFE0, 0x4240, 0x4240, 0x6240, 0xCFE0, 0x4240, 0x4240, 0x4440,
                0xC840,
            ],
        ),
        '数' => g(
            12,
            11,
            0,
            0,
            &[
                0x9500, 0x5900, 0xFDE0, 0x3240, 0x5940, 0x9540, 0x2140, 0xFD40, 0x2480, 0x3940,
                0xC620,
            ],
        ),
        '板' => g(
            12,
            11,
            0,
            0,
            &[
                0x2060, 0x2780, 0xF400, 0x2400, 0x27E0, 0x6420, 0x7620, 0xA540, 0x2480, 0x2540,
                0x2A20,
            ],
        ),
        '色' => g(
            12,
            11,
            0,
            0,
            &[
                0x2000, 0x3F00, 0x4100, 0xFFC0, 0x4440, 0x4440, 0x7FC0, 0x4000, 0x4020, 0x4020,
                0x3FE0,
            ],
        ),
        '豆' => g(
            12,
            11,
            0,
            0,
            &[
                0xFFE0, 0x0000, 0x7FC0, 0x4040, 0x4040, 0x7FC0, 0x0000, 0x2080, 0x1080, 0x1100,
                0xFFE0,
            ],
        ),
        '颜' => g(
            12,
            11,
            0,
            0,
            &[
                0x23E0, 0xF880, 0x53E0, 0x2220, 0xFAA0, 0x92A0, 0xA2A0, 0x8AA0, 0xB080, 0x8940,
                0xB220,
            ],
        ),
        _ => return None,
    };
    Some(glyph)
}

/// Whether the header bitmap subset contains `ch`.
#[cfg(test)]
pub fn has_header_glyph(ch: char) -> bool {
    header_glyph(ch).is_some()
}

/// Exact right-most pixel extent of `text` at integer `scale` (no trailing
/// inter-character blank counted past the last inked glyph, and never under
/// `pen_x` for trailing spaces).
pub fn measure_header(text: &str, scale: u32) -> u32 {
    if text.is_empty() || scale == 0 {
        return 0;
    }
    let mut pen_x = 0u32;
    let mut max_right = 0u32;
    for ch in text.chars() {
        let Some(g) = header_glyph(ch) else {
            continue;
        };
        if g.width > 0 {
            max_right = max_right.max(pen_x + g.x_off + g.width);
        } else {
            max_right = max_right.max(pen_x + g.advance);
        }
        pen_x += g.advance;
    }
    max_right * scale
}

/// Draw a header line with top-left box `(x, y)` using solid integer-scaled
/// binary pixels.
pub fn draw_header_text(
    image: &mut RgbImage,
    text: &str,
    x: u32,
    y: u32,
    scale: u32,
    rgb: [u8; 3],
) {
    if text.is_empty() || scale == 0 {
        return;
    }
    let s = scale as i32;
    let mut pen_x = x as i32;
    let base_y = y as i32;
    for ch in text.chars() {
        let Some(g) = header_glyph(ch) else {
            continue;
        };
        let gx = pen_x + g.x_off as i32 * s;
        let gy = base_y + g.top as i32 * s;
        for (row_idx, &bits) in g.rows.iter().enumerate() {
            for col in 0..g.width {
                if (bits & (0x8000u16 >> col)) != 0 {
                    put_scaled_pixel(image, gx + col as i32 * s, gy + row_idx as i32 * s, s, rgb);
                }
            }
        }
        pen_x += g.advance as i32 * s;
    }
}

/// Brand red used for the 2-color pixel-font Xiaohongshu header badge.
pub const XHS_RED_RGB: [u8; 3] = [0xFF, 0x24, 0x42];
const XHS_BADGE_PAD_X: u32 = 3;
const XHS_BADGE_PAD_Y: u32 = 2;
const XHS_BADGE_GAP: u32 = 1;
/// Native (`scale = 1`) width of the `[小红书]` badge: `3 + 11 + 1 + 11 + 1 + 10 + 3`.
const XHS_BADGE_NATIVE_W: u32 = 40;
/// Native (`scale = 1`) height of the `[小红书]` badge: `2 + 11 + 2`.
const XHS_BADGE_NATIVE_H: u32 = 15;

/// Encode one wide pixel-art row (`'.'` = off, `'#'` = on) MSB-first into `u16`.
const fn pack_row_u16(s: &str) -> u16 {
    let bytes = s.as_bytes();
    assert!(bytes.len() <= 16);
    let mut out = 0u16;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            out |= 0x8000u16 >> i;
        }
        i += 1;
    }
    out
}

struct BadgeGlyph {
    width: u32,
    rows: [u16; 11],
}

/// Original 11 px tall 1-bit pixel bitmaps for `小`, `红`, `书`, matching the
/// optical height of the 12 px header font while adding only a single color
/// (`XHS_RED_RGB`) alongside white.
const XHS_BADGE_GLYPHS: [BadgeGlyph; 3] = [
    // 小 (11×11)
    BadgeGlyph {
        width: 11,
        rows: [
            pack_row_u16(".....#....."),
            pack_row_u16(".....#....."),
            pack_row_u16(".....#....."),
            pack_row_u16("..#..#..#.."),
            pack_row_u16("..#..#..#.."),
            pack_row_u16(".#...#...#."),
            pack_row_u16(".#...#...#."),
            pack_row_u16("#....#....#"),
            pack_row_u16("#....#....#"),
            pack_row_u16("...#.#....."),
            pack_row_u16("....#......"),
        ],
    },
    // 红 (11×11)
    BadgeGlyph {
        width: 11,
        rows: [
            pack_row_u16("..#........"),
            pack_row_u16(".#...#####."),
            pack_row_u16(".#.#...#..."),
            pack_row_u16("#..#...#..."),
            pack_row_u16("####...#..."),
            pack_row_u16("..#....#..."),
            pack_row_u16(".#.....#..."),
            pack_row_u16("####...#..."),
            pack_row_u16(".......#..."),
            pack_row_u16("..##...#..."),
            pack_row_u16("##..#######"),
        ],
    },
    // 书 (10×11)
    BadgeGlyph {
        width: 10,
        rows: [
            pack_row_u16("....#....."),
            pack_row_u16("....#...#."),
            pack_row_u16(".######..#"),
            pack_row_u16("....#.#..."),
            pack_row_u16("....#.#..."),
            pack_row_u16("##########"),
            pack_row_u16("....#....#"),
            pack_row_u16("....#....#"),
            pack_row_u16("....#....#"),
            pack_row_u16("....#..##."),
            pack_row_u16("....#....."),
        ],
    },
];

/// Exact `(width, height)` in pixels of the 2-color `[小红书]` header badge at
/// integer `scale` (`40×15` at `1×`, `80×30` at `2×`).
pub const fn xhs_badge_size(scale: u32) -> (u32, u32) {
    (XHS_BADGE_NATIVE_W * scale, XHS_BADGE_NATIVE_H * scale)
}

/// Draw the crisp 2-color pixel-font `[小红书]` rounded pill badge with
/// top-left `(x, y)` at integer `scale`. Emits strictly [`XHS_RED_RGB`] and
/// pure white `[255, 255, 255]` (no anti-aliased fringe colors).
pub fn draw_xhs_badge(image: &mut RgbImage, x: u32, y: u32, scale: u32) -> u32 {
    if scale == 0 {
        return 0;
    }
    let s = scale as i32;
    let ox = x as i32;
    let oy = y as i32;
    for py in 0..XHS_BADGE_NATIVE_H {
        let dy = py.min(XHS_BADGE_NATIVE_H - 1 - py);
        for px in 0..XHS_BADGE_NATIVE_W {
            let dx = px.min(XHS_BADGE_NATIVE_W - 1 - px);
            // 2-step pixel corner chamfer for a crisp rounded pill with zero AA.
            if dx + dy <= 1 {
                continue;
            }
            put_scaled_pixel(
                image,
                ox + px as i32 * s,
                oy + py as i32 * s,
                s,
                XHS_RED_RGB,
            );
        }
    }
    let mut pen_x = XHS_BADGE_PAD_X;
    for glyph in &XHS_BADGE_GLYPHS {
        for (row_idx, &bits) in glyph.rows.iter().enumerate() {
            for col in 0..glyph.width {
                if (bits & (0x8000u16 >> col)) != 0 {
                    put_scaled_pixel(
                        image,
                        ox + (pen_x + col) as i32 * s,
                        oy + (XHS_BADGE_PAD_Y + row_idx as u32) as i32 * s,
                        s,
                        [255, 255, 255],
                    );
                }
            }
        }
        pen_x += glyph.width + XHS_BADGE_GAP;
    }
    XHS_BADGE_NATIVE_W * scale
}

#[inline]
fn put_scaled_pixel(image: &mut RgbImage, x: i32, y: i32, scale: i32, rgb: [u8; 3]) {
    let img_w = image.width() as i32;
    let img_h = image.height() as i32;
    for dy in 0..scale {
        let py = y + dy;
        if py < 0 || py >= img_h {
            continue;
        }
        for dx in 0..scale {
            let px = x + dx;
            if px < 0 || px >= img_w {
                continue;
            }
            image.put_pixel(px as u32, py as u32, Rgb(rgb));
        }
    }
}
