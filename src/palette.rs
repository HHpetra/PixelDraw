use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::OnceLock;

/// One MARD bead color exposed to the drawing tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub name: &'static str,
    pub code: &'static str,
    pub rgb: [u8; 3],
}

impl Color {
    /// The color's `#RRGGBB` value with uppercase hex digits.
    pub fn hex(self) -> String {
        let [r, g, b] = self.rgb;
        format!("#{r:02X}{g:02X}{b:02X}")
    }
}

/// The frozen `mard-221` pack JSON, embedded at compile time.
///
/// This file is the single source of truth for the pack identity and every
/// canonical code, Chinese name and `#RRGGBB`, and its LF-normalized UTF-8
/// bytes are exactly what [`palette_sha256`] covers. Nothing is read from the
/// working directory at runtime, so every client that starts the MCP server
/// sees the same definition.
pub const MARD_221_JSON: &str = include_str!("../assets/mard-221.json");

/// One color row of an external pack JSON, before it is frozen into a
/// [`PalettePack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackColor {
    /// Frozen 1-based index inside the pack (`color_idx`, `1..=255`).
    pub idx: u8,
    pub code: String,
    pub name_zh: String,
    pub rgb: [u8; 3],
}

/// A whole external pack JSON: identity plus its ordered color rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackTable {
    pub pack_id: u16,
    pub name: String,
    pub version: String,
    pub colors: Vec<PackColor>,
}

/// Parse one external pack JSON into its identity and ordered color rows.
///
/// The validation is strict on purpose — the pack JSON is the single source of
/// truth every later artifact derives from, so a broken pack is refused with a
/// clear reason instead of loading with silently shifted colors: the file must
/// be an object carrying exactly `pack_id` / `name` / `version` / `colors`,
/// `pack_id` must sit in `1..=65535`, the color rows must number `1..=255`
/// with `idx` running `1..=n` without a gap, every code and Chinese name must
/// be non-empty and unique, and every `hex` must be a literal `#RRGGBB`.
pub fn parse_pack_json(text: &str) -> Result<PackTable, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|err| format!("色卡包 JSON 解析失败：{err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "色卡包 JSON 顶层必须是对象。".to_string())?;
    for key in object.keys() {
        if !matches!(key.as_str(), "pack_id" | "name" | "version" | "colors") {
            return Err(format!("色卡包含有未知字段「{key}」。"));
        }
    }
    let pack_id = object
        .get("pack_id")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "色卡包缺少字段 pack_id（或不是整数）。".to_string())?;
    if !(1..=u64::from(u16::MAX)).contains(&pack_id) {
        return Err(format!(
            "色卡包 pack_id 无效：{pack_id}。必须在 1..=65535（0 保留给空格）。"
        ));
    }
    let name = object
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "色卡包缺少字段 name（或不是字符串）。".to_string())?;
    if name.trim().is_empty() {
        return Err("色卡包 name 不能为空。".to_string());
    }
    let version = object
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "色卡包缺少字段 version（或不是字符串）。".to_string())?;
    if version.trim().is_empty() {
        return Err("色卡包 version 不能为空。".to_string());
    }
    let rows = object
        .get("colors")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "色卡包缺少字段 colors（或不是数组）。".to_string())?;
    if rows.is_empty() || rows.len() > usize::from(u8::MAX) {
        return Err(format!(
            "色卡包颜色条数无效：{}。必须在 1..=255（0 保留给空格）。",
            rows.len()
        ));
    }
    let mut codes = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut colors = Vec::with_capacity(rows.len());
    for (position, row) in rows.iter().enumerate() {
        let entry = position + 1;
        let row = row
            .as_object()
            .ok_or_else(|| format!("色卡包第 {entry} 条颜色必须是对象。"))?;
        for key in row.keys() {
            if !matches!(key.as_str(), "idx" | "code" | "name_zh" | "hex") {
                return Err(format!("色卡包第 {entry} 条颜色含有未知字段「{key}」。"));
            }
        }
        let idx = row
            .get("idx")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| format!("色卡包第 {entry} 条颜色缺少字段 idx（或不是整数）。"))?;
        if idx != entry as u64 {
            return Err(format!(
                "色卡包颜色序号必须从 1 连续递增：第 {entry} 条的 idx 为 {idx}，应为 {entry}。"
            ));
        }
        let code = row
            .get("code")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("色卡包第 {entry} 条颜色缺少字段 code（或不是字符串）。"))?;
        let code = code.trim();
        if code.is_empty() {
            return Err(format!("色卡包第 {entry} 条颜色的色号不能为空。"));
        }
        if !codes.insert(code.to_ascii_uppercase()) {
            return Err(format!("色卡包色号重复：「{code}」。"));
        }
        let name_zh = row.get("name_zh").and_then(serde_json::Value::as_str).ok_or_else(|| {
            format!("色卡包第 {entry} 条颜色缺少字段 name_zh（或不是字符串）。")
        })?;
        let name_zh = name_zh.trim();
        if name_zh.is_empty() {
            return Err(format!("色卡包第 {entry} 条颜色的中文名不能为空。"));
        }
        if !names.insert(name_zh) {
            return Err(format!("色卡包中文名重复：「{name_zh}」。"));
        }
        let hex = row
            .get("hex")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("色卡包第 {entry} 条颜色缺少字段 hex（或不是字符串）。"))?;
        let rgb = parse_pack_hex(entry, hex)?;
        colors.push(PackColor {
            idx: idx as u8,
            code: code.to_string(),
            name_zh: name_zh.to_string(),
            rgb,
        });
    }
    Ok(PackTable {
        pack_id: pack_id as u16,
        name: name.to_string(),
        version: version.to_string(),
        colors,
    })
}

/// Parse one pack `hex` value: exactly `#` plus six ASCII hex digits, in any
/// letter case. Anything else names the offending row and value.
fn parse_pack_hex(entry: usize, hex: &str) -> Result<[u8; 3], String> {
    let reject = || format!("色卡包第 {entry} 条颜色的 HEX 非法：「{hex}」。必须是 #RRGGBB 形式。");
    let digits = hex.strip_prefix('#').ok_or_else(reject)?;
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(reject());
    }
    parse_hex_color(hex).map_err(|_| reject())
}

impl PackTable {
    /// The frozen `mard-221` contract on top of the structural checks:
    /// `pack_id = 1`, the name `mard-221` and exactly 221 colors. A pack is
    /// only loaded as the built-in one when it satisfies all three.
    pub fn check_mard_221_frozen(&self) -> Result<(), String> {
        if self.pack_id != 1 {
            return Err(format!(
                "mard-221 色卡包契约不符：pack_id 必须为 1，当前为 {}。",
                self.pack_id
            ));
        }
        if self.name != "mard-221" {
            return Err(format!(
                "mard-221 色卡包契约不符：name 必须为 mard-221，当前为「{}」。",
                self.name
            ));
        }
        if self.colors.len() != 221 {
            return Err(format!(
                "mard-221 色卡包契约不符：必须恰好 221 条颜色，当前 {} 条。",
                self.colors.len()
            ));
        }
        Ok(())
    }
}

/// The stable identity of one placed bead: its color-card pack and the
/// frozen 1-based index inside that pack.
///
/// `(0, 0)` is the empty cell (空格): `pack_id = 0` and `color_idx = 0` are
/// reserved for it and never allocated to a color (`pack_id` runs `1..=65535`,
/// `color_idx` runs `1..=255`). Today only `pack_id = 1` (`mard-221`,
/// `color_idx 1..=221`) exists, but every boundary that stores or serializes
/// a bead speaks this pair instead of a bare palette slot, so a second pack
/// never re-maps old data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BeadId {
    pub pack_id: u16,
    pub color_idx: u8,
}

impl BeadId {
    /// The empty cell (空格): no bead at all.
    pub const EMPTY: Self = Self {
        pack_id: 0,
        color_idx: 0,
    };
}

/// One color-card pack, locked onto a canvas at creation time.
///
/// The colors are kept in their frozen `color_idx` order (`color_idx` is
/// `position + 1`, guaranteed by the loader's continuity check). A canvas
/// cell stores exactly that `color_idx` while the canvas carries this pack's
/// `pack_id` — together the stable `(pack_id, color_idx)` bead identity of
/// every grid cell, with `(0, 0)` reserved for 空格.
#[derive(Debug, PartialEq, Eq)]
pub struct PalettePack {
    pub pack_id: u16,
    pub name: &'static str,
    pub version: &'static str,
    sha256: &'static str,
    colors: &'static [Color],
}

impl PalettePack {
    /// Every color of the pack, in frozen `color_idx` order.
    pub fn colors(&self) -> &'static [Color] {
        self.colors
    }

    /// The pack's deterministic [`palette_sha256`], 64 lowercase hex digits.
    pub fn sha256(&self) -> &'static str {
        self.sha256
    }

    /// The pack entry at one frozen `color_idx`, or `None` for the reserved
    /// `color_idx = 0` (空格) and anything past the pack's last color.
    pub fn color_at(&self, color_idx: u8) -> Option<&'static Color> {
        self.colors.get(usize::from(color_idx.checked_sub(1)?))
    }

    /// Resolve a Chinese name or MARD code — trimmed, code ASCII-case-
    /// insensitive — to its frozen pack index and entry. The index is the
    /// `color_idx` half of the stable `(pack_id, color_idx)` bead identity.
    pub fn resolve(&self, input: &str) -> Option<(u8, &'static Color)> {
        let input = input.trim();
        self.colors
            .iter()
            .enumerate()
            .find(|(_, color)| color.name == input || color.code.eq_ignore_ascii_case(input))
            .map(|(position, color)| (position as u8 + 1, color))
    }

    /// The stable bead identity behind one frozen `color_idx` of this pack;
    /// `color_idx = 0` is the reserved 空格 identity [`BeadId::EMPTY`].
    pub fn bead_id(&self, color_idx: u8) -> BeadId {
        if color_idx == 0 {
            BeadId::EMPTY
        } else {
            BeadId {
                pack_id: self.pack_id,
                color_idx,
            }
        }
    }
}

/// Freeze a validated pack table into the `&'static` runtime form every
/// boundary reads: the strings and color rows are leaked once per pack, so
/// cell read-backs return `&'static` entries without any per-cell lookup.
fn freeze_pack(table: PackTable, sha256: String) -> PalettePack {
    let colors: &'static [Color] = Box::leak(
        table
            .colors
            .into_iter()
            .map(|row| Color {
                name: Box::leak(row.name_zh.into_boxed_str()),
                code: Box::leak(row.code.into_boxed_str()),
                rgb: row.rgb,
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    PalettePack {
        pack_id: table.pack_id,
        name: Box::leak(table.name.into_boxed_str()),
        version: Box::leak(table.version.into_boxed_str()),
        sha256: Box::leak(sha256.into_boxed_str()),
        colors,
    }
}

/// The deterministic `palette_sha256` of one pack JSON: SHA-256 over the
/// UTF-8 bytes of the file normalized to LF line endings (every CRLF and
/// every lone CR becomes one LF) with no BOM, rendered as 64 lowercase hex
/// digits. Normalizing first makes the digest byte-identical across checkouts
/// — Windows `core.autocrlf=true` included — so the same frozen pack always
/// reports the same hash.
pub fn palette_sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(normalized.as_bytes()) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

static MARD_221_PACK: OnceLock<Result<PalettePack, String>> = OnceLock::new();

/// Load the built-in `mard-221` pack from the embedded JSON, validating it
/// exactly once. A broken pack answers with its clear reason instead of a
/// silently shifted palette — the server refuses to start on it.
pub fn load_mard_221() -> Result<&'static PalettePack, String> {
    let built = MARD_221_PACK.get_or_init(|| {
        let table = parse_pack_json(MARD_221_JSON)?;
        table.check_mard_221_frozen()?;
        Ok(freeze_pack(table, palette_sha256(MARD_221_JSON)))
    });
    match built {
        Ok(pack) => Ok(pack),
        Err(err) => Err(err.clone()),
    }
}

/// The one built-in color-card pack, `mard-221` (`pack_id = 1`).
pub fn mard_221() -> &'static PalettePack {
    load_mard_221().unwrap_or_else(|err| panic!("内置 mard-221 色卡包无效：{err}"))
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

/// Lower bound on one [`suggest_colors`] answer: a thin match list is padded
/// with the closest edit-distance colors.
pub(crate) const MIN_SUGGESTIONS: usize = 3;
/// Upper bound on one [`suggest_colors`] answer.
pub(crate) const MAX_SUGGESTIONS: usize = 5;

/// Closest locked-palette candidates for an unknown color input, each formatted
/// `中文名(色号)`.
///
/// The lookup never leaves `mode.colors()`: a candidate is always a color of
/// the palette locked at canvas creation time. Matching runs in priority
/// order — an ASCII-case-insensitive MARD code prefix first, then the input as
/// a substring of the Chinese name, then a simple edit distance against the
/// name and the code — and the matches of the first tier that hit keep palette
/// order (the distance tier keeps it on ties), so the suggestion list is
/// stable across calls and carries between [`MIN_SUGGESTIONS`] and
/// [`MAX_SUGGESTIONS`] entries. A blank input carries no signal at all and
/// answers with no candidates.
pub fn suggest_colors(mode: PaletteMode, input: &str) -> Vec<String> {
    let input = input.trim();
    if input.is_empty() {
        return Vec::new();
    }
    let upper = input.to_ascii_uppercase();
    let prefix: Vec<&Color> = mode
        .colors()
        .iter()
        .filter(|color| color.code.to_ascii_uppercase().starts_with(&upper))
        .collect();
    let substring: Vec<&Color> = mode
        .colors()
        .iter()
        .filter(|color| color.name.contains(input))
        .collect();
    let mut distant: Vec<(usize, &Color)> = mode
        .colors()
        .iter()
        .map(|color| {
            let distance = edit_distance(input, color.name)
                .min(edit_distance(&upper, &color.code.to_ascii_uppercase()));
            (distance, color)
        })
        .collect();
    distant.sort_by_key(|(distance, _)| *distance);
    let tier: Vec<&Color> = if !prefix.is_empty() {
        prefix
    } else if !substring.is_empty() {
        substring
    } else {
        distant.iter().map(|&(_, color)| color).collect()
    };
    let mut picked: Vec<&Color> = tier.iter().copied().take(MAX_SUGGESTIONS).collect();
    // A thin tier is padded from the distance ranking so an answer always
    // carries between [`MIN_SUGGESTIONS`] and [`MAX_SUGGESTIONS`] candidates.
    for &(_, color) in &distant {
        if picked.len() >= MIN_SUGGESTIONS {
            break;
        }
        if !picked.iter().any(|kept| kept.code == color.code) {
            picked.push(color);
        }
    }
    picked
        .iter()
        .map(|color| format!("{}({})", color.name, color.code))
        .collect()
}

/// Simple Levenshtein edit distance over characters (insert, delete,
/// substitute), used only to rank color suggestions.
fn edit_distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0usize; right.len() + 1];
    for (i, &l) in left.iter().enumerate() {
        current[0] = i + 1;
        for (j, &r) in right.iter().enumerate() {
            current[j + 1] = (previous[j] + usize::from(l != r))
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

/// MARD series letters accepted by `format_list`'s `series` filter, in listing
/// order.
const SERIES: &[char] = &['A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'M'];

/// Parse the optional `series` filter into one uppercase MARD series letter.
/// Surrounding whitespace is ignored and the letter is case-insensitive;
/// anything else — including an empty or blank value — is an error naming the
/// legal series.
fn parse_series(input: Option<&str>) -> Result<Option<char>, String> {
    let Some(raw) = input else {
        return Ok(None);
    };
    let mut letters = raw.trim().chars();
    match (letters.next(), letters.next()) {
        (Some(letter), None) => {
            let letter = letter.to_ascii_uppercase();
            if SERIES.contains(&letter) {
                Ok(Some(letter))
            } else {
                Err(illegal_series(raw))
            }
        }
        _ => Err(illegal_series(raw)),
    }
}

fn illegal_series(raw: &str) -> String {
    format!(
        "色系参数无效：「{raw}」。合法色系为 A、B、C、D、E、F、G、H、M（忽略首尾空白、大小写不敏感）。"
    )
}

pub fn format_list(mode: PaletteMode, series: Option<&str>) -> Result<String, String> {
    let series = parse_series(series)?;
    let colors: Vec<&Color> = mode
        .colors()
        .iter()
        .filter(|color| series.is_none_or(|series| color.code.starts_with(series)))
        .collect();
    let mut out = match series {
        Some(series) => format!(
            "{} 色模式，色系 {series}，共 {} 色。请使用下列中文名或 MARD 色号（色号大小写不敏感）：\n",
            mode.as_str(),
            colors.len()
        ),
        None => format!(
            "{} 色模式，共 {} 色。请使用下列中文名或 MARD 色号（色号大小写不敏感）：\n",
            mode.as_str(),
            colors.len()
        ),
    };
    for color in colors {
        let _ = writeln!(out, "{} {} {}", color.name, color.code, color.hex());
    }
    Ok(out)
}

/// Parse one `match_colors` target color into its `[r, g, b]` bytes.
///
/// The input is an optional `#` followed by exactly six ASCII hex digits after
/// surrounding whitespace is ignored, in any letter case. The three bytes are
/// the normalized form the answer echoes as an uppercase `#RRGGBB`. Everything
/// else is rejected with a reason naming what is wrong: the 3-digit shorthand,
/// an 8-digit value carrying alpha, a wrong digit count, an illegal character
/// and the empty string each report their own clause, so an aggregated
/// `match_colors` error can quote them per item.
pub fn parse_hex_color(input: &str) -> Result<[u8; 3], String> {
    let trimmed = input.trim();
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.is_empty() {
        return Err("空字符串不是合法色值，请提供 6 位十六进制色值（可带 #）。".to_string());
    }
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(
            "含非法字符，请只用 ASCII 十六进制数字 0-9、A-F（大小写混写均可）。".to_string(),
        );
    }
    match digits.len() {
        6 => {
            let mut rgb = [0u8; 3];
            for (index, byte) in rgb.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16)
                    .map_err(|_| "含非法字符，请只用 ASCII 十六进制数字 0-9、A-F。".to_string())?;
            }
            Ok(rgb)
        }
        3 => Err("不支持 3 位简写，请展开为 6 位十六进制（如 #FF8800）。".to_string()),
        8 => Err("不支持 8 位含透明度色值，请去掉透明度、只留 6 位。".to_string()),
        len => Err(format!(
            "长度不对（去掉 # 后 {len} 位），请提供 6 位十六进制色值（可带 #，忽略首尾空白）。"
        )),
    }
}

/// Oklab coordinates `(L, a, b)` of one sRGB color — Björn Ottosson's standard
/// transform in pure `f64`: the sRGB bytes normalize to `[0.0, 1.0]` and go
/// through the piecewise linear-RGB transfer, the 3×3 matrix to `l, m, s`, the
/// cube roots and the 3×3 matrix to `(L, a, b)`.
fn oklab(rgb: [u8; 3]) -> [f64; 3] {
    let mut linear = [0.0; 3];
    for (channel, byte) in linear.iter_mut().zip(rgb) {
        let c = f64::from(byte) / 255.0;
        *channel = if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        };
    }
    let [r, g, b] = linear;
    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;
    let (l, m, s) = (l.cbrt(), m.cbrt(), s.cbrt());
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

/// Perceptual color difference `Δ`: the Euclidean distance of two sRGB colors
/// in Oklab. `0.0` is an exact hit and smaller is closer.
fn oklab_delta(left: [u8; 3], right: [u8; 3]) -> f64 {
    let [l1, a1, b1] = oklab(left);
    let [l2, a2, b2] = oklab(right);
    ((l1 - l2).powi(2) + (a1 - a2).powi(2) + (b1 - b2).powi(2)).sqrt()
}

/// The `top_k` nearest palette candidates for one target color, each as
/// `(palette index, entry, Δ)`, closest first.
///
/// The lookup never leaves `palette`: a candidate is always an entry of the
/// palette the call was given (the palette locked at canvas creation time for
/// `match_colors`). The sort key is `(Δ, palette index)` with
/// [`f64::total_cmp`], so two candidates at exactly the same distance keep the
/// palette's existing order and the same input always answers with the same
/// sequence. A `top_k` above the palette length truncates to the palette
/// length.
pub fn nearest_colors(
    palette: &[Color],
    target: [u8; 3],
    top_k: usize,
) -> Vec<(usize, &Color, f64)> {
    let mut ranked: Vec<(usize, &Color, f64)> = palette
        .iter()
        .enumerate()
        .map(|(index, color)| (index, color, oklab_delta(target, color.rgb)))
        .collect();
    ranked.sort_by(|left, right| left.2.total_cmp(&right.2).then(left.0.cmp(&right.0)));
    ranked.truncate(top_k);
    ranked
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

    /// Every `format_list` line is exactly `{name} {code} #RRGGBB`: the hex
    /// value is uppercase and parses back to exactly that color's `Color.rgb`,
    /// while the `{name} {code}` prefix every existing assertion relies on
    /// stays intact. The four near-white values named in spec #18 stay
    /// byte-exact.
    #[test]
    fn format_list_lines_carry_uppercase_hex_matching_rgb() {
        for mode in [
            PaletteMode::Colors24,
            PaletteMode::Colors144,
            PaletteMode::Colors221,
        ] {
            let text = format_list(mode, None).unwrap();
            for color in mode.colors() {
                let prefix = format!("{} {}", color.name, color.code);
                let line = text
                    .lines()
                    .find(|line| line.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{prefix} missing from {} list", mode.as_str()));
                let mut fields = line.split_whitespace();
                assert_eq!(fields.next(), Some(color.name), "{line}");
                assert_eq!(fields.next(), Some(color.code), "{line}");
                let hex = fields.next().expect("hex value").to_string();
                assert_eq!(fields.next(), None, "{line} must be name code #RRGGBB");
                assert!(hex.starts_with('#') && hex.len() == 7, "{hex}");
                let digits = &hex[1..];
                assert!(
                    digits
                        .chars()
                        .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c)),
                    "{hex} must use uppercase hex digits"
                );
                let value = u32::from_str_radix(digits, 16).unwrap();
                assert_eq!(
                    [(value >> 16) as u8, (value >> 8) as u8, value as u8],
                    color.rgb,
                    "{line}"
                );
            }
        }
        for literal in [
            "雪白 H2 #FEFFFF",
            "纯白 H1 #FDFBFF",
            "乳白 H18 #FFFDF0",
            "暖白 H19 #F6EFE2",
            "中国红 F5 #E7002F",
            "纯黑 H7 #000000",
        ] {
            assert!(
                format_list(PaletteMode::Colors221, None)
                    .unwrap()
                    .contains(literal),
                "{literal}"
            );
        }
    }

    /// The `series` filter lists exactly one MARD series and nothing else:
    /// every listed code starts with that letter, the line count matches the
    /// pinned per-series counts of the 221 table, and a subset palette filters
    /// the same way (a series without colors lists none).
    #[test]
    fn format_list_filters_one_mard_series() {
        for (series, count, first, last) in [
            ("A", 26, "淡鹅黄 A1", "向日葵 A26"),
            ("B", 32, "荧光黄绿 B1", "橄榄 B32"),
            ("C", 29, "薄荷青 C1", "靛蓝 C29"),
            ("D", 26, "淡紫 D1", "兰花紫 D26"),
            ("E", 24, "浅粉 E1", "紫藤 E24"),
            ("F", 25, "珊瑚红 F1", "朱砂红 F25"),
            ("G", 21, "浅肤色 G1", "黄棕 G21"),
            ("H", 23, "纯白 H1", "橄榄灰 H23"),
            ("M", 15, "莫兰迪绿 M1", "莫兰迪中灰 M15"),
        ] {
            let text = format_list(PaletteMode::Colors221, Some(series)).unwrap();
            let mut codes = Vec::new();
            for line in text.lines().skip(1) {
                let mut fields = line.split_whitespace();
                fields.next().expect("name");
                let code = fields.next().expect("code");
                fields.next().expect("hex");
                assert_eq!(fields.next(), None, "{line}");
                assert!(
                    code.starts_with(series),
                    "{line} does not belong to series {series}"
                );
                codes.push(code);
            }
            assert_eq!(codes.len(), count, "series {series}: {codes:?}");
            assert!(text.contains(first), "{first} missing from series {series}");
            assert!(text.contains(last), "{last} missing from series {series}");
            if series != "F" {
                assert!(!text.contains("正红 F2"), "series {series} leaked F2");
            }
        }

        let f24 = format_list(PaletteMode::Colors24, Some("F")).unwrap();
        let codes: Vec<&str> = f24
            .lines()
            .skip(1)
            .map(|line| line.split_whitespace().nth(1).unwrap())
            .collect();
        assert_eq!(codes, ["F5", "F2", "F11"]);
        assert!(f24.contains("中国红 F5 #E7002F"));
        let m24 = format_list(PaletteMode::Colors24, Some("M")).unwrap();
        assert_eq!(m24.lines().count(), 1, "{m24}");
    }

    /// The `series` value ignores surrounding whitespace and letter case: a
    /// padded lowercase letter lists exactly what the uppercase one lists.
    #[test]
    fn format_list_series_ignores_case_and_surrounding_whitespace() {
        let expected = format_list(PaletteMode::Colors221, Some("H")).unwrap();
        for input in ["h", " H ", "\tH\r\n", "  h"] {
            assert_eq!(
                format_list(PaletteMode::Colors221, Some(input)).unwrap(),
                expected,
                "{input:?}"
            );
        }
        assert_eq!(
            format_list(PaletteMode::Colors144, Some(" m ")).unwrap(),
            format_list(PaletteMode::Colors144, Some("M")).unwrap()
        );
    }

    /// Anything that is not one of the nine MARD series letters — including an
    /// empty or blank value — is an error naming the legal series.
    #[test]
    fn format_list_rejects_illegal_series_by_naming_the_legal_ones() {
        for input in ["Z", "", "   ", "\t", "AA", "A1", "1", "-"] {
            let err = format_list(PaletteMode::Colors221, Some(input)).unwrap_err();
            assert!(
                err.contains("A、B、C、D、E、F、G、H、M"),
                "{input:?} must name the legal series: {err}"
            );
        }
        assert!(format_list(PaletteMode::Colors221, None).is_ok());
    }

    /// #61 (T6): an unknown input that looks like the start of a MARD code is
    /// answered with the locked palette's code-prefix matches in palette order,
    /// each formatted `中文名(色号)`, and the prefix match ignores ASCII case.
    /// The 24 palette's whole F series is the hand-checked expectation from the
    /// AGENTS.md 221 table (F5 中国红, F2 正红, F11 深棕) in `COLORS_24` order.
    #[test]
    fn suggest_colors_prefers_case_insensitive_mard_code_prefixes() {
        assert_eq!(
            suggest_colors(PaletteMode::Colors24, "f").join("、"),
            "中国红(F5)、正红(F2)、深棕(F11)"
        );
        assert_eq!(
            suggest_colors(PaletteMode::Colors24, "F").join("、"),
            "中国红(F5)、正红(F2)、深棕(F11)"
        );
    }

    /// #61 (T6): when no code prefix matches, a Chinese-name substring does:
    /// the input may be a fragment of the name (or carry one), and the first
    /// five matches of the 221 palette in table order are the hand-checked
    /// expectation from the AGENTS.md 221 table (朱红 A14, 品红 D13, 紫红 D21,
    /// 粉红 E2, 洋红 E5 are the first five names carrying 「红」).
    #[test]
    fn suggest_colors_matches_chinese_name_substrings() {
        assert_eq!(
            suggest_colors(PaletteMode::Colors221, "红").join("、"),
            "朱红(A14)、品红(D13)、紫红(D21)、粉红(E2)、洋红(E5)"
        );
    }

    /// #61 (T6): with neither a code prefix nor a name substring match the
    /// candidates fall back to a simple edit distance against the Chinese name
    /// and the MARD code, padded out to at least three entries. The
    /// hand-checked top of the list is 正红(F2): 「正缸」 is exactly one
    /// substitution away from 「正红」 and nothing in the 24 palette is closer.
    #[test]
    fn suggest_colors_falls_back_to_a_simple_edit_distance() {
        let suggestions = suggest_colors(PaletteMode::Colors24, "正缸");
        assert_eq!(suggestions.first().map(String::as_str), Some("正红(F2)"));
        assert!(
            (3..=MAX_SUGGESTIONS).contains(&suggestions.len()),
            "{suggestions:?}"
        );
    }

    /// #61 (T6): suggestions never leave the palette locked at canvas creation
    /// time. 「莫兰迪」 is a name substring of six 221 colors (M1、M2、M4、M9、
    /// M10、M15), but the 144 palette only carries four of them and the answer
    /// is exactly those four in `COLORS_144` order; the 24 palette's F prefix
    /// answer carries no 221/144-only code such as F1 珊瑚红 or F3 火红.
    #[test]
    fn suggest_colors_stays_inside_the_locked_palette() {
        assert_eq!(
            suggest_colors(PaletteMode::Colors144, "莫兰迪").join("、"),
            "莫兰迪绿(M1)、莫兰迪灰绿(M2)、莫兰迪米(M4)、莫兰迪灰棕(M9)"
        );
        let in_24 = suggest_colors(PaletteMode::Colors24, "f").join("、");
        assert!(!in_24.contains("珊瑚红(F1)"), "{in_24}");
        assert!(!in_24.contains("火红(F3)"), "{in_24}");
    }

    /// #61 (T6): a tier that only finds one or two colors is padded with the
    /// closest edit-distance colors up to three candidates, so an unknown-color
    /// error always carries 3~5 suggestions. 「正」 is a name substring of
    /// exactly one 24-palette color (正红 F2), and that match keeps the front
    /// of the list.
    #[test]
    fn suggest_colors_pads_a_short_match_list_up_to_three() {
        let suggestions = suggest_colors(PaletteMode::Colors24, "正");
        assert_eq!(suggestions.first().map(String::as_str), Some("正红(F2)"));
        assert!(
            (3..=MAX_SUGGESTIONS).contains(&suggestions.len()),
            "{suggestions:?}"
        );
    }

    /// #61 (T6): pure noise input still answers with a stable suggestion list —
    /// the same candidates on every call, 3~5 of them, each a `中文名(色号)` of
    /// the locked palette — while an empty input reports no candidates at all
    /// instead of padding half the palette in.
    #[test]
    fn suggest_colors_is_stable_for_pure_noise_and_empty_for_no_input() {
        for mode in [PaletteMode::Colors24, PaletteMode::Colors221] {
            let first = suggest_colors(mode, "！！！");
            assert_eq!(first, suggest_colors(mode, "！！！"));
            assert!((3..=MAX_SUGGESTIONS).contains(&first.len()), "{first:?}");
            for entry in &first {
                let (name, code) = entry.split_once('(').unwrap_or_else(|| panic!("{entry}"));
                let code = code.strip_suffix(')').unwrap_or_else(|| panic!("{entry}"));
                assert!(
                    mode.colors()
                        .iter()
                        .any(|c| c.name == name && c.code == code),
                    "{entry} is not a {} palette entry",
                    mode.as_str()
                );
            }
        }
        assert!(suggest_colors(PaletteMode::Colors221, "").is_empty());
        assert!(suggest_colors(PaletteMode::Colors221, "   ").is_empty());
    }

    #[test]
    fn format_list_mentions_mode_and_a_name() {
        let list_221 = format_list(PaletteMode::Colors221, None).unwrap();
        assert!(list_221.contains("221 色模式"));
        assert!(list_221.contains("正红 F2"));
        assert!(list_221.contains("纯白 H1"));
        assert!(list_221.contains("中国红 F5"));
        let list_144 = format_list(PaletteMode::Colors144, None).unwrap();
        assert!(list_144.contains("144 色模式"));
        assert!(list_144.contains("正红 F2"));
        assert!(list_144.contains("中国红 F5"));
        let list_24 = format_list(PaletteMode::Colors24, None).unwrap();
        assert!(list_24.contains("24 色模式"));
        assert!(list_24.contains("中国红 F5"));
        assert!(list_24.contains("雪白 H2"));
    }

    /// #55 / #73 (T1): a `match_colors` target color is an optional `#` plus
    /// exactly six ASCII hex digits after ignoring surrounding whitespace, in
    /// any letter case; the parse normalizes to the three bytes the answer
    /// echoes as an uppercase `#RRGGBB`.
    #[test]
    fn hex_color_parsing_accepts_optional_hash_case_and_whitespace() {
        assert_eq!(parse_hex_color("#FEFFFF"), Ok([0xFE, 0xFF, 0xFF]));
        assert_eq!(parse_hex_color("feffff"), Ok([0xFE, 0xFF, 0xFF]));
        assert_eq!(parse_hex_color(" #fF8800 "), Ok([0xFF, 0x88, 0x00]));
        assert_eq!(parse_hex_color("\tFF8800\r\n"), Ok([0xFF, 0x88, 0x00]));
        assert_eq!(parse_hex_color("000000"), Ok([0, 0, 0]));
    }

    /// #55 / #73 (T1): the 3-digit shorthand, an 8-digit value with alpha, any
    /// illegal character, the wrong digit count and the empty string are all
    /// rejected, and every reason names what is wrong so the aggregated
    /// `match_colors` error can quote it.
    #[test]
    fn hex_color_parsing_rejects_shorthand_alpha_illegal_and_empty() {
        for (input, reason) in [
            ("#fff", "3 位简写"),
            ("FFF", "3 位简写"),
            ("FF880011", "8 位"),
            ("#ff880011", "8 位"),
            ("#ff880x", "非法字符"),
            ("red", "非法字符"),
            ("#FF 8800", "非法字符"),
            ("##FF0000", "非法字符"),
            ("#FF880", "长度"),
            ("FF88", "长度"),
            ("", "空字符串"),
            ("   ", "空字符串"),
        ] {
            let err = parse_hex_color(input).unwrap_err();
            assert!(
                err.contains(reason),
                "{input:?} must report {reason}: {err}"
            );
        }
    }

    /// #55 / #73 (T1): an exact palette hex matches its own bead first at
    /// Δ=0.000 — `#FEFFFF` is 雪白 H2 and `#000000` is 纯黑 H7 in the 221 table.
    #[test]
    fn nearest_colors_hits_an_exact_bead_at_delta_zero() {
        let white = nearest_colors(COLORS_221, [0xFE, 0xFF, 0xFF], 3);
        assert_eq!(white[0].1.name, "雪白");
        assert_eq!(white[0].1.code, "H2");
        assert_eq!(white[0].2, 0.0);
        assert_eq!(COLORS_221[white[0].0].code, "H2");
        let black = nearest_colors(COLORS_221, [0, 0, 0], 3);
        assert_eq!(black[0].1.name, "纯黑");
        assert_eq!(black[0].1.code, "H7");
        assert_eq!(black[0].2, 0.0);
    }

    /// #55 / #73 (T1): the ranking is perceptual — pure red lands on the red
    /// beads (never a green or a blue), and a light warm gray separates the
    /// warm beads from the cool grays instead of mixing them by raw RGB. The
    /// pinned red order is hand-checked against an independent Oklab
    /// computation over the built-in 221-color table: 大红 F4 (#FC283C), 正红 F2
    /// (#FC3D46), 火红 F3 (#F74941) are the three nearest reds to #FF0000.
    #[test]
    fn nearest_colors_ranks_perceptually_close_beads_first() {
        let red = nearest_colors(COLORS_221, [0xFF, 0x00, 0x00], 3);
        let codes: Vec<&str> = red.iter().map(|(_, color, _)| color.code).collect();
        assert_eq!(codes, ["F4", "F2", "F3"], "{red:?}");
        assert!(
            red.iter().all(|(_, color, _)| color.name.contains("红")),
            "{red:?}"
        );

        // #EDE3D2 is a light warm gray: 米白 H13, 暖灰 H10 and 暖白 H19 all
        // rank ahead of 冷灰 H17, 青灰 H14 and 蓝灰 H11, in that order.
        let ranked = nearest_colors(COLORS_221, [0xED, 0xE3, 0xD2], COLORS_221.len());
        let position = |code: &str| {
            ranked
                .iter()
                .position(|(_, color, _)| color.code == code)
                .unwrap_or_else(|| panic!("{code} missing from the warm-gray ranking"))
        };
        assert!(
            position("H13") < position("H10")
                && position("H10") < position("H19")
                && position("H19") < position("H17")
                && position("H17") < position("H14")
                && position("H14") < position("H11"),
            "warm and cool grays are not separated: {ranked:?}"
        );
    }

    /// #55 / #73 (T1): two candidates at exactly the same distance keep the
    /// palette's existing order — the sort key is (Δ, palette index) — and
    /// repeated calls answer with the byte-identical sequence. The synthetic
    /// three-entry table carries one bead twice; the real 221 table has no
    /// duplicate hex, so only a synthetic table produces an exactly equal
    /// distance.
    #[test]
    fn equal_deltas_keep_the_palette_order() {
        let palette = [
            Color {
                name: "甲",
                code: "T1",
                rgb: [0x10, 0x20, 0x30],
            },
            Color {
                name: "乙",
                code: "T2",
                rgb: [0xAA, 0xBB, 0xCC],
            },
            Color {
                name: "丙",
                code: "T3",
                rgb: [0x10, 0x20, 0x30],
            },
        ];
        for _ in 0..3 {
            let hits = nearest_colors(&palette, [0x10, 0x20, 0x30], 3);
            let order: Vec<(usize, &str)> = hits
                .iter()
                .map(|(index, color, _)| (*index, color.code))
                .collect();
            assert_eq!(order, [(0, "T1"), (2, "T3"), (1, "T2")], "{hits:?}");
            assert_eq!(hits[0].2, 0.0);
            assert_eq!(hits[1].2, 0.0);
        }
    }

    /// #55 / #73 (T1): the 24 / 144 / 221 tables never leak into each other —
    /// 纯白 H1 is 221-only, so `#FDFBFF` matches H1 at Δ=0 in the 221 table
    /// while the 24 and 144 answers stay inside their own table and lead with
    /// 雪白 H2.
    #[test]
    fn nearest_colors_stays_inside_the_subset_palette() {
        let target = [0xFD, 0xFB, 0xFF];
        let full = nearest_colors(COLORS_221, target, 3);
        assert_eq!(full[0].1.code, "H1");
        assert_eq!(full[0].2, 0.0);
        for subset in [COLORS_24, COLORS_144] {
            let hits = nearest_colors(subset, target, 3);
            assert_eq!(hits[0].1.code, "H2", "{:?}", subset);
            for (index, color, _) in &hits {
                assert_eq!(
                    subset[*index].code, color.code,
                    "{:?} answered a bead outside the subset",
                    subset
                );
                assert_ne!(color.code, "H1", "{:?} leaked H1", subset);
            }
        }
    }

    /// #55 / #73 (T1): `top_k` above the palette length truncates to the
    /// palette length — the tool's 1..=10 range can never exceed the 24 table,
    /// so the clamp is observable on a short table.
    #[test]
    fn nearest_colors_clamps_top_k_to_the_palette_length() {
        let palette = [
            Color {
                name: "甲",
                code: "T1",
                rgb: [0, 0, 0],
            },
            Color {
                name: "乙",
                code: "T2",
                rgb: [1, 2, 3],
            },
        ];
        assert_eq!(nearest_colors(&palette, [0, 0, 0], 10).len(), 2);
        assert_eq!(nearest_colors(COLORS_24, [0, 0, 0], 10).len(), 10);
    }

    /// #78 (T1): the external pack JSON is the single source of truth for the
    /// pack identity (`pack_id` / `name` / `version`) and every color row's
    /// frozen 1-based pack index, canonical code, Chinese name and `#RRGGBB`.
    /// The hand-checked rows come from independent sources: the spec's frozen
    /// index mapping (`A1 = 1`, `H2 = 185`, `M15 = 221`) and the published
    /// MARD chart values pinned since spec #18 (`雪白 H2 #FEFFFF`).
    #[test]
    fn pack_json_parses_the_frozen_identity_and_colors() {
        let table = parse_pack_json(MARD_221_JSON).expect("assets/mard-221.json must parse");
        assert_eq!(table.pack_id, 1);
        assert_eq!(table.name, "mard-221");
        assert_eq!(table.version, "1.0.0");
        assert_eq!(table.colors.len(), 221);
        let first = &table.colors[0];
        assert_eq!(
            (first.idx, first.code.as_str(), first.name_zh.as_str(), first.rgb),
            (1, "A1", "淡鹅黄", [0xFA, 0xF4, 0xC8])
        );
        let white = &table.colors[184];
        assert_eq!(
            (white.idx, white.code.as_str(), white.name_zh.as_str(), white.rgb),
            (185, "H2", "雪白", [0xFE, 0xFF, 0xFF])
        );
        let last = &table.colors[220];
        assert_eq!(
            (last.idx, last.code.as_str(), last.name_zh.as_str()),
            (221, "M15", "莫兰迪中灰")
        );
    }

    /// #78 (T1): a broken pack is refused with a clear reason naming what is
    /// wrong — unparseable JSON, an unknown or missing field, an out-of-range
    /// `pack_id`, a wrong color count, a non-continuous index run, a duplicate
    /// code, a duplicate Chinese name, an empty code and a malformed
    /// `#RRGGBB` each report their own clause, so a corrupted pack can never
    /// load with silently shifted colors.
    #[test]
    fn pack_json_rejects_broken_input_with_a_clear_reason() {
        let broken: Vec<(String, &str)> = vec![
            ("{ 不是 JSON".to_string(), "解析失败"),
            (
                MARD_221_JSON.replace(", \"hex\": \"#FEFFFF\" }", " }"),
                "缺少字段 hex",
            ),
            (
                MARD_221_JSON.replace("\"pack_id\": 1", "\"pack_id\": 70000"),
                "pack_id",
            ),
            (
                MARD_221_JSON.replace("\"version\": \"1.0.0\"", "\"extra\": 1"),
                "未知字段",
            ),
            (
                r#"{"pack_id":1,"name":"mard-221","version":"1.0.0","colors":[]}"#.to_string(),
                "条数",
            ),
            (
                MARD_221_JSON.replace("\"idx\": 185", "\"idx\": 186"),
                "连续",
            ),
            (
                MARD_221_JSON.replace("\"code\": \"H3\"", "\"code\": \"H2\""),
                "色号重复",
            ),
            (
                MARD_221_JSON.replace("\"name_zh\": \"浅灰\"", "\"name_zh\": \"雪白\""),
                "中文名重复",
            ),
            (
                MARD_221_JSON.replace("\"code\": \"H2\"", "\"code\": \"\""),
                "色号不能为空",
            ),
            (
                MARD_221_JSON.replace("\"hex\": \"#FEFFFF\"", "\"hex\": \"#FEFFF\""),
                "HEX",
            ),
            (
                MARD_221_JSON.replace("\"hex\": \"#FEFFFF\"", "\"hex\": \"FEFFFF\""),
                "HEX",
            ),
        ];
        for (text, reason) in broken {
            let err = parse_pack_json(&text).unwrap_err();
            assert!(err.contains(reason), "{reason} missing from: {err}");
        }
    }

    /// #78 (T1): a pack only becomes the built-in `mard-221` when it meets
    /// the frozen contract — `pack_id = 1`, name `mard-221` and exactly 221
    /// colors — and a table that breaks any of the three is refused with a
    /// clear reason before it can be locked onto a canvas.
    #[test]
    fn pack_load_rejects_a_table_breaking_the_mard_221_contract() {
        let good = parse_pack_json(MARD_221_JSON).unwrap();
        assert!(good.check_mard_221_frozen().is_ok());
        let mut wrong_id = good.clone();
        wrong_id.pack_id = 2;
        assert!(wrong_id.check_mard_221_frozen().unwrap_err().contains("pack_id"));
        let mut wrong_name = good.clone();
        wrong_name.name = "mard-24".to_string();
        assert!(
            wrong_name
                .check_mard_221_frozen()
                .unwrap_err()
                .contains("mard-221")
        );
        let mut short = good.clone();
        short.colors.pop();
        let err = short.check_mard_221_frozen().unwrap_err();
        assert!(err.contains("221"), "{err}");
    }

    /// #78 (T1): `mard_221()` is the one built-in pack (`mard-221`,
    /// `pack_id = 1`) and every canonical code sits at its permanently frozen
    /// 1-based pack index — `A1..A26 → 1..26`、`B1..B32 → 27..58`、
    /// `C1..C29 → 59..87`、`D1..D26 → 88..113`、`E1..E24 → 114..137`、
    /// `F1..F25 → 138..162`、`G1..G21 → 163..183`、`H1..H23 → 184..206`
    /// (`H2 = 185`)、`M1..M15 → 207..221`. The expectation is computed from
    /// the frozen rule itself, so every one of the 221 rows is checked
    /// against the spec's mapping and read back through `color_at`.
    #[test]
    fn mard_221_freezes_every_code_to_its_pack_index() {
        let pack = mard_221();
        assert_eq!(
            (pack.pack_id, pack.name, pack.version),
            (1, "mard-221", "1.0.0")
        );
        assert_eq!(pack.colors().len(), 221);
        for color in pack.colors() {
            let (series, number) = color.code.split_at(1);
            let base = match series {
                "A" => 0u8,
                "B" => 26,
                "C" => 58,
                "D" => 87,
                "E" => 113,
                "F" => 137,
                "G" => 162,
                "H" => 183,
                "M" => 206,
                other => panic!("unexpected MARD series {other}"),
            };
            let expected = base + number.parse::<u8>().unwrap();
            assert_eq!(
                pack.resolve(color.code).map(|(idx, _)| idx),
                Some(expected),
                "{} must sit at its frozen index",
                color.code
            );
            assert_eq!(
                pack.color_at(expected).map(|found| found.code),
                Some(color.code)
            );
        }
        assert_eq!(pack.resolve("H2").map(|(idx, _)| idx), Some(185));
        assert_eq!(pack.resolve(" 雪白 ").map(|(idx, _)| idx), Some(185));
        assert_eq!(pack.color_at(0), None, "color_idx 0 is reserved for 空格");
    }

    /// 一次性迁移核对（随旧内联表一起删除）：外置 JSON 加载出的 221 条与
    /// `COLORS_221` 旧主表逐条 1:1（顺序、code、中文名、RGB 全等）。
    #[test]
    fn migration_cross_check_against_the_retired_inline_table() {
        let pack = mard_221();
        assert_eq!(pack.colors().len(), COLORS_221.len());
        for (position, (fresh, retired)) in
            pack.colors().iter().zip(COLORS_221.iter()).enumerate()
        {
            assert_eq!(
                (fresh.name, fresh.code, fresh.rgb),
                (retired.name, retired.code, retired.rgb),
                "row {} diverges",
                position + 1
            );
        }
    }

    /// #78 (T1): `palette_sha256` is the SHA-256 over the pack JSON's UTF-8
    /// bytes normalized to LF line endings (no BOM), rendered as 64 lowercase
    /// hex digits. The pinned digest was computed independently over the
    /// checked-in `assets/mard-221.json`, and the very same digest comes out
    /// of a CRLF or lone-CR rendering of the same text — so a Windows
    /// checkout (`core.autocrlf=true`) can never drift from a Linux one.
    #[test]
    fn palette_sha256_is_stable_across_line_endings() {
        const PINNED: &str = "a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a";
        assert_eq!(palette_sha256(MARD_221_JSON), PINNED);
        assert_eq!(
            palette_sha256(&MARD_221_JSON.replace('\n', "\r\n")),
            PINNED,
            "CRLF must normalize to the same bytes"
        );
        assert_eq!(
            palette_sha256(&MARD_221_JSON.replace('\n', "\r")),
            PINNED,
            "lone CR must normalize to the same bytes"
        );
        assert_eq!(mard_221().sha256(), PINNED);
    }

    /// #78 (T1): a bead's stable identity is the `(pack_id, color_idx)` pair,
    /// with `(0, 0)` permanently reserved for 空格 and never allocated to a
    /// color. In the one built-in pack `雪白 H2` is `(1, 185)`; every canvas
    /// cell and every later artifact (`.bfp`, logs) speaks this pair instead
    /// of a palette slot, so a second pack needs no re-mapping of old data.
    #[test]
    fn bead_identity_is_the_pack_index_pair() {
        let pack = mard_221();
        assert_eq!(
            BeadId::EMPTY,
            BeadId {
                pack_id: 0,
                color_idx: 0
            }
        );
        let (idx, _) = pack.resolve("H2").unwrap();
        assert_eq!(
            pack.bead_id(idx),
            BeadId {
                pack_id: 1,
                color_idx: 185
            }
        );
        assert_eq!(pack.bead_id(0), BeadId::EMPTY, "color_idx 0 is 空格");
    }
}
