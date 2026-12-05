use std::fmt::Write as _;

/// One MARD bead color exposed to the drawing tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub name: &'static str,
    pub code: &'static str,
    pub rgb: [u8; 3],
}

/// Palette locked onto a canvas at creation time.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PaletteMode {
    Colors24,
    Colors144,
    #[default]
    Colors221,
}

impl PaletteMode {
    /// Parse `"24"` / `"144"` / `"221"`. Missing or empty input defaults to 221.
    pub fn parse(input: Option<&str>) -> Result<Self, String> {
        match input.map(str::trim).filter(|value| !value.is_empty()) {
            None => Ok(Self::Colors221),
            Some("24") => Ok(Self::Colors24),
            Some("144") => Ok(Self::Colors144),
            Some("221") => Ok(Self::Colors221),
            Some(other) => Err(format!(
                "色表参数无效：「{other}」。请使用 \"24\"、\"144\" 或 \"221\"。"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Colors24 => "24",
            Self::Colors144 => "144",
            Self::Colors221 => "221",
        }
    }

    pub fn colors(self) -> &'static [Color] {
        match self {
            Self::Colors24 => COLORS_24,
            Self::Colors144 => COLORS_144,
            Self::Colors221 => COLORS_221,
        }
    }

    /// Display color of the white bead (`H2`).
    ///
    /// Kept for tests that compare rendered pixels; the canvas itself reads RGB
    /// back from the cell's stored palette entry.
    #[cfg(test)]
    pub fn white_rgb(self) -> [u8; 3] {
        resolve_color(self, "H2")
            .map(|color| color.rgb)
            .expect("H2 exists in all palettes")
    }
}

macro_rules! colors {
    ($($name:literal, $code:literal, $r:expr, $g:expr, $b:expr);+ $(;)?) => {
        &[
            $(
                Color {
                    name: $name,
                    code: $code,
                    rgb: [$r, $g, $b],
                }
            ),+
        ]
    };
}

#[path = "palette_221.rs"]
mod palette_221;
pub use palette_221::COLORS_221;

/// Byte-wise comparison for MARD codes; `str` equality is not usable in `const`.
const fn code_eq(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut i = 0;
    while i < left.len() {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Look up one MARD code in `COLORS_221`, the single source of truth for the
/// Chinese name and RGB of every code.
const fn color_from_221(code: &str) -> Option<Color> {
    let mut palette = COLORS_221;
    loop {
        match palette {
            [first, rest @ ..] => {
                if code_eq(first.code, code) {
                    return Some(*first);
                }
                palette = rest;
            }
            [] => return None,
        }
    }
}

/// Declare a subset palette as an ordered list of MARD codes. The name and RGB
/// of each entry are derived from `COLORS_221`; a code missing there fails
/// compilation with the offending code named in the panic.
macro_rules! derived_colors {
    ($($code:literal);+ $(;)?) => {
        &[
            $(
                match color_from_221($code) {
                    Some(color) => color,
                    None => panic!(concat!("MARD code ", $code, " missing from COLORS_221")),
                }
            ),+
        ]
    };
}

/// 24-color subset. Each code uses the same name and RGB as the 221 palette.
pub const COLORS_24: &[Color] = derived_colors![
    "H2";
    "H3";
    "H4";
    "H7";
    "A4";
    "A6";
    "A7";
    "F5";
    "F2";
    "E6";
    "E11";
    "E16";
    "G8";
    "G13";
    "B5";
    "B8";
    "B2";
    "C4";
    "C8";
    "C12";
    "C11";
    "D7";
    "D13";
    "F11";
];

/// 144-color subset. Each code uses the same name and RGB as the 221 palette.
pub const COLORS_144: &[Color] = derived_colors![
    "A1";
    "A3";
    "A4";
    "A5";
    "A6";
    "A7";
    "A8";
    "A9";
    "A10";
    "A11";
    "A12";
    "A13";
    "A14";
    "A15";
    "A17";
    "A18";
    "A19";
    "A26";
    "B1";
    "B2";
    "B3";
    "B4";
    "B5";
    "B6";
    "B7";
    "B8";
    "B9";
    "B10";
    "B11";
    "B12";
    "B13";
    "B14";
    "B15";
    "B17";
    "B19";
    "B21";
    "B22";
    "B23";
    "B25";
    "B32";
    "C2";
    "C3";
    "C4";
    "C5";
    "C6";
    "C7";
    "C8";
    "C9";
    "C11";
    "C12";
    "C13";
    "C15";
    "C16";
    "C18";
    "C19";
    "C20";
    "C22";
    "C24";
    "C26";
    "C29";
    "D1";
    "D2";
    "D3";
    "D4";
    "D5";
    "D6";
    "D7";
    "D8";
    "D10";
    "D12";
    "D13";
    "D14";
    "D15";
    "D18";
    "D21";
    "D25";
    "E1";
    "E4";
    "E5";
    "E6";
    "E7";
    "E9";
    "E10";
    "E11";
    "E12";
    "E13";
    "E14";
    "E16";
    "E18";
    "E21";
    "E22";
    "E24";
    "F1";
    "F2";
    "F3";
    "F4";
    "F5";
    "F6";
    "F7";
    "F8";
    "F9";
    "F10";
    "F11";
    "F12";
    "F13";
    "F14";
    "F15";
    "F17";
    "F19";
    "F25";
    "G1";
    "G2";
    "G3";
    "G4";
    "G6";
    "G7";
    "G8";
    "G10";
    "G13";
    "G14";
    "G16";
    "G17";
    "G19";
    "G20";
    "H2";
    "H3";
    "H4";
    "H5";
    "H6";
    "H7";
    "H9";
    "H12";
    "H13";
    "H15";
    "H16";
    "H20";
    "M1";
    "M2";
    "M4";
    "M6";
    "M9";
    "M12";
    "M13";
    "M14";
];

/// Resolve a Chinese name or MARD code to its RGB against the locked palette.
///
/// Kept for tests: production reads RGB from the stored palette entry of a cell
/// instead of converting a bead code back to a color.
#[cfg(test)]
pub fn resolve(mode: PaletteMode, input: &str) -> Option<[u8; 3]> {
    resolve_color(mode, input).map(|color| color.rgb)
}

/// Resolve identity as well as RGB; different bead codes may share an RGB value.
///
/// Kept for tests: the canvas resolves a color once into a stored cell and reads
/// its entry back, so production never converts a bead code to a color.
#[cfg(test)]
pub fn resolve_color(mode: PaletteMode, input: &str) -> Option<&'static Color> {
    resolve_index(mode, input).map(|(_, color)| color)
}

/// Resolve a Chinese name or MARD code to its 0-based palette index and entry.
///
/// The index is stable for the palette locked at canvas creation time, so the
/// canvas can store one compact cell value per grid cell and read the canonical
/// code and RGB back in O(1).
pub fn resolve_index(mode: PaletteMode, input: &str) -> Option<(usize, &'static Color)> {
    let input = input.trim();
    mode.colors()
        .iter()
        .enumerate()
        .find(|(_, color)| color.name == input || color.code.eq_ignore_ascii_case(input))
}

pub fn format_list(mode: PaletteMode) -> String {
    let colors = mode.colors();
    let mut out = format!(
        "{} 色模式，共 {} 色。请使用下列中文名或 MARD 色号（色号大小写不敏感）：\n",
        mode.as_str(),
        colors.len()
    );
    for color in colors {
        let _ = writeln!(out, "{} {}", color.name, color.code);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn assert_unique(colors: &[Color]) {
        let mut names = HashSet::new();
        let mut codes = HashSet::new();
        for color in colors {
            assert!(
                names.insert(color.name),
                "duplicate name in palette: {}",
                color.name
            );
            let code = color.code.to_ascii_uppercase();
            assert!(
                codes.insert(code.clone()),
                "duplicate code in palette: {code}"
            );
        }
    }

    #[test]
    fn default_mode_is_221() {
        assert_eq!(PaletteMode::parse(None).unwrap(), PaletteMode::Colors221);
        assert_eq!(
            PaletteMode::parse(Some("")).unwrap(),
            PaletteMode::Colors221
        );
        assert_eq!(
            PaletteMode::parse(Some("221")).unwrap(),
            PaletteMode::Colors221
        );
        assert_eq!(
            PaletteMode::parse(Some("144")).unwrap(),
            PaletteMode::Colors144
        );
        assert_eq!(
            PaletteMode::parse(Some("24")).unwrap(),
            PaletteMode::Colors24
        );
        assert!(PaletteMode::parse(Some("96")).is_err());
        assert_eq!(PaletteMode::default(), PaletteMode::Colors221);
    }

    #[test]
    fn palette_lengths() {
        assert_eq!(COLORS_24.len(), 24);
        assert_eq!(COLORS_144.len(), 144);
        assert_eq!(COLORS_221.len(), 221);
    }

    #[test]
    fn names_and_codes_unique_within_each_mode() {
        assert_unique(COLORS_24);
        assert_unique(COLORS_144);
        assert_unique(COLORS_221);
    }

    #[test]
    fn colors_144_series_quotas() {
        let mut counts = HashMap::new();
        for color in COLORS_144 {
            let series = color
                .code
                .chars()
                .next()
                .expect("MARD codes start with a letter");
            *counts.entry(series).or_insert(0usize) += 1;
        }
        assert_eq!(counts.get(&'A'), Some(&18));
        assert_eq!(counts.get(&'B'), Some(&22));
        assert_eq!(counts.get(&'C'), Some(&20));
        assert_eq!(counts.get(&'D'), Some(&16));
        assert_eq!(counts.get(&'E'), Some(&16));
        assert_eq!(counts.get(&'F'), Some(&18));
        assert_eq!(counts.get(&'G'), Some(&14));
        assert_eq!(counts.get(&'H'), Some(&12));
        assert_eq!(counts.get(&'M'), Some(&8));
    }

    #[test]
    fn colors_221_series_counts() {
        let mut counts = HashMap::new();
        for color in COLORS_221 {
            let series = color
                .code
                .chars()
                .next()
                .expect("MARD codes start with a letter");
            *counts.entry(series).or_insert(0usize) += 1;
        }
        assert_eq!(counts.get(&'A'), Some(&26));
        assert_eq!(counts.get(&'B'), Some(&32));
        assert_eq!(counts.get(&'C'), Some(&29));
        assert_eq!(counts.get(&'D'), Some(&26));
        assert_eq!(counts.get(&'E'), Some(&24));
        assert_eq!(counts.get(&'F'), Some(&25));
        assert_eq!(counts.get(&'G'), Some(&21));
        assert_eq!(counts.get(&'H'), Some(&23));
        assert_eq!(counts.get(&'M'), Some(&15));
    }

    #[test]
    fn shared_codes_use_the_same_name_and_rgb() {
        for subset in [COLORS_24, COLORS_144] {
            for color in subset {
                let found = COLORS_221
                    .iter()
                    .find(|candidate| candidate.code == color.code)
                    .unwrap_or_else(|| panic!("221 missing code {}", color.code));
                assert_eq!(found.name, color.name, "name mismatch for {}", color.code);
                assert_eq!(found.rgb, color.rgb, "rgb mismatch for {}", color.code);
            }
        }
    }

    #[test]
    fn resolves_in_locked_mode_only() {
        assert_eq!(
            resolve(PaletteMode::Colors24, "中国红"),
            Some([0xE7, 0x00, 0x2F])
        );
        assert_eq!(
            resolve(PaletteMode::Colors24, " 雪白 "),
            Some([0xFE, 0xFF, 0xFF])
        );
        assert_eq!(
            resolve(PaletteMode::Colors24, "中国红"),
            resolve(PaletteMode::Colors221, "中国红")
        );
        assert_eq!(
            resolve(PaletteMode::Colors144, "正红"),
            Some([0xFC, 0x3D, 0x46])
        );
        assert_eq!(
            resolve(PaletteMode::Colors221, "正红"),
            Some([0xFC, 0x3D, 0x46])
        );
        assert_eq!(
            resolve(PaletteMode::Colors24, "正红"),
            Some([0xFC, 0x3D, 0x46])
        );
        assert_eq!(
            resolve(PaletteMode::Colors221, "纯白"),
            Some([0xFD, 0xFB, 0xFF])
        );
        assert_eq!(resolve(PaletteMode::Colors144, "纯白"), None);
        assert_eq!(resolve(PaletteMode::Colors24, "纯白"), None);
        assert_eq!(resolve(PaletteMode::Colors24, "鹅黄"), None);
    }

    #[test]
    fn resolves_mard_code_in_mode() {
        assert_eq!(resolve(PaletteMode::Colors24, "H7"), Some([0, 0, 0]));
        assert_eq!(
            resolve(PaletteMode::Colors24, "h2"),
            Some([0xFE, 0xFF, 0xFF])
        );
        assert_eq!(
            resolve(PaletteMode::Colors144, "h2"),
            Some([0xFE, 0xFF, 0xFF])
        );
        assert_eq!(
            resolve(PaletteMode::Colors221, "h2"),
            Some([0xFE, 0xFF, 0xFF])
        );
        assert_eq!(
            resolve(PaletteMode::Colors221, "H1"),
            Some([0xFD, 0xFB, 0xFF])
        );
    }

    #[test]
    fn rejects_unknown_color() {
        assert_eq!(resolve(PaletteMode::Colors221, "彩虹"), None);
        assert_eq!(resolve(PaletteMode::Colors24, ""), None);
        assert_eq!(resolve(PaletteMode::Colors221, "#FF0000"), None);
    }

    #[test]
    fn format_list_mentions_mode_and_a_name() {
        let list_221 = format_list(PaletteMode::Colors221);
        assert!(list_221.contains("221 色模式"));
        assert!(list_221.contains("正红 F2"));
        assert!(list_221.contains("纯白 H1"));
        assert!(list_221.contains("中国红 F5"));
        let list_144 = format_list(PaletteMode::Colors144);
        assert!(list_144.contains("144 色模式"));
        assert!(list_144.contains("正红 F2"));
        assert!(list_144.contains("中国红 F5"));
        let list_24 = format_list(PaletteMode::Colors24);
        assert!(list_24.contains("24 色模式"));
        assert!(list_24.contains("中国红 F5"));
        assert!(list_24.contains("雪白 H2"));
    }
}
