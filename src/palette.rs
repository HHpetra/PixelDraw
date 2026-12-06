use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::OnceLock;

/// Lowercase hex digits of one digest — the one hex spelling every artifact
/// hash (`palette_sha256`, `canvas_sha256`, `bfp_sha256`, `log_sha256`,
/// `log_body_sha256`) shares.
pub fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest.as_ref() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// SHA-256 over raw bytes as 64 lowercase hex digits.
pub fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex_digest(Sha256::digest(bytes))
}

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
        let name_zh = row
            .get("name_zh")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("色卡包第 {entry} 条颜色缺少字段 name_zh（或不是字符串）。"))?;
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
    ///
    /// The session log's `palette_packs[].sha256` and the manifest print it; the
    /// value itself is pinned by tests.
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
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    hex_sha256(normalized.as_bytes())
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

/// Parse the tools' `palette` argument into the requested color-card pack.
///
/// Missing, empty and whitespace-only input default to `mard-221`, and `"221"`
/// names it explicitly. Anything else — the removed `"24"` / `"144"` MARD
/// tables included — is a clear tool-level error naming `mard-221`
/// (`pack_id = 1`) as the only supported pack: an illegal value is never
/// silently ignored and never falls back to the default.
pub fn parse_pack_choice(input: Option<&str>) -> Result<&'static PalettePack, String> {
    match input.map(str::trim).filter(|value| !value.is_empty()) {
        None | Some("221") => Ok(mard_221()),
        Some(other) => Err(format!(
            "色卡包参数无效：「{other}」。MARD 24 / 144 色表模式已移除，当前仅支持唯一的 mard-221 色卡包（pack_id=1）：请省略 palette 参数或传 \"221\"。"
        )),
    }
}

#[cfg(test)]
impl PalettePack {
    /// Resolve a Chinese name or MARD code to its RGB against the locked pack.
    ///
    /// Kept for tests: production reads RGB from the stored pack entry of a
    /// cell instead of converting a bead code back to a color.
    pub fn resolve_rgb(&self, input: &str) -> Option<[u8; 3]> {
        self.resolve(input).map(|(_, color)| color.rgb)
    }

    /// Resolve identity as well as RGB; different bead codes may share an RGB
    /// value. Kept for tests: production resolves a color once into a stored
    /// cell and reads its entry back.
    pub fn resolve_color(&self, input: &str) -> Option<&'static Color> {
        self.resolve(input).map(|(_, color)| color)
    }
}

/// Lower bound on one [`suggest_colors`] answer: a thin match list is padded
/// with the closest edit-distance colors.
pub(crate) const MIN_SUGGESTIONS: usize = 3;
/// Upper bound on one [`suggest_colors`] answer.
pub(crate) const MAX_SUGGESTIONS: usize = 5;

/// Closest locked-palette candidates for an unknown color input, each formatted
/// `中文名(色号)`.
///
/// The lookup never leaves `pack.colors()`: a candidate is always a color of
/// the palette locked at canvas creation time. Matching runs in priority
/// order — an ASCII-case-insensitive MARD code prefix first, then the input as
/// a substring of the Chinese name, then a simple edit distance against the
/// name and the code — and the matches of the first tier that hit keep palette
/// order (the distance tier keeps it on ties), so the suggestion list is
/// stable across calls and carries between [`MIN_SUGGESTIONS`] and
/// [`MAX_SUGGESTIONS`] entries. A blank input carries no signal at all and
/// answers with no candidates.
pub fn suggest_colors(pack: &PalettePack, input: &str) -> Vec<String> {
    let input = input.trim();
    if input.is_empty() {
        return Vec::new();
    }
    let upper = input.to_ascii_uppercase();
    let prefix: Vec<&Color> = pack
        .colors()
        .iter()
        .filter(|color| color.code.to_ascii_uppercase().starts_with(&upper))
        .collect();
    let substring: Vec<&Color> = pack
        .colors()
        .iter()
        .filter(|color| color.name.contains(input))
        .collect();
    let mut distant: Vec<(usize, &Color)> = pack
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

/// The `list_colors` answer over one locked color-card pack: a single-pack
/// header naming `mard-221（pack_id=1）`, then one `中文名 色号 #RRGGBB` line
/// per color in pack order — optionally narrowed to one MARD series. The line
/// format and the `series` filter are unchanged from the retired table days.
pub fn format_list(pack: &PalettePack, series: Option<&str>) -> Result<String, String> {
    let series = parse_series(series)?;
    let colors: Vec<&Color> = pack
        .colors()
        .iter()
        .filter(|color| series.is_none_or(|series| color.code.starts_with(series)))
        .collect();
    let mut out = match series {
        Some(series) => format!(
            "色卡包 {}（pack_id={}），色系 {series}，共 {} 色。请使用下列中文名或 MARD 色号（色号大小写不敏感）：\n",
            pack.name,
            pack.pack_id,
            colors.len()
        ),
        None => format!(
            "色卡包 {}（pack_id={}），共 {} 色。请使用下列中文名或 MARD 色号（色号大小写不敏感）：\n",
            pack.name,
            pack.pack_id,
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
    use std::collections::HashSet;

    const PINNED_SHA: &str = "a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a";

    #[test]
    fn pack_identity_and_frozen_indices() {
        let table = parse_pack_json(MARD_221_JSON).expect("assets/mard-221.json must parse");
        assert_eq!(
            (table.pack_id, table.name.as_str(), table.version.as_str()),
            (1, "mard-221", "1.0.0")
        );
        assert_eq!(table.colors.len(), 221);
        assert_eq!(
            (
                table.colors[0].idx,
                table.colors[0].code.as_str(),
                table.colors[0].name_zh.as_str(),
                table.colors[0].rgb
            ),
            (1, "A1", "淡鹅黄", [0xFA, 0xF4, 0xC8])
        );
        assert_eq!(
            (
                table.colors[184].idx,
                table.colors[184].code.as_str(),
                table.colors[184].rgb
            ),
            (185, "H2", [0xFE, 0xFF, 0xFF])
        );
        assert_eq!(
            (table.colors[220].idx, table.colors[220].code.as_str()),
            (221, "M15")
        );
        let good = table;
        assert!(good.check_mard_221_frozen().is_ok());
        let mut wrong_id = good.clone();
        wrong_id.pack_id = 2;
        assert!(
            wrong_id
                .check_mard_221_frozen()
                .unwrap_err()
                .contains("pack_id")
        );
        let mut wrong_name = good.clone();
        wrong_name.name = "mard-24".into();
        assert!(
            wrong_name
                .check_mard_221_frozen()
                .unwrap_err()
                .contains("mard-221")
        );
        let mut short = good;
        short.colors.pop();
        assert!(short.check_mard_221_frozen().unwrap_err().contains("221"));

        // Every canonical code sits at its permanently frozen 1-based index.
        let pack = mard_221();
        let bases = [
            ("A", 0u8, 26usize),
            ("B", 26, 32),
            ("C", 58, 29),
            ("D", 87, 26),
            ("E", 113, 24),
            ("F", 137, 25),
            ("G", 162, 21),
            ("H", 183, 23),
            ("M", 206, 15),
        ];
        let mut seen: HashSet<&str> = HashSet::new();
        for color in pack.colors() {
            assert!(seen.insert(color.code) && seen.insert(color.name));
            let (series, number) = color.code.split_at(1);
            let base = bases.iter().find(|(s, _, _)| *s == series).unwrap().1;
            let expected = base + number.parse::<u8>().unwrap();
            assert_eq!(pack.resolve(color.code).map(|(idx, _)| idx), Some(expected));
            assert_eq!(
                pack.color_at(expected).map(|found| found.code),
                Some(color.code)
            );
        }
        assert_eq!(pack.color_at(0), None, "color_idx 0 is reserved for 空格");
        for (series, base, count) in bases {
            let listed = pack
                .colors()
                .iter()
                .filter(|c| c.code.starts_with(series))
                .count();
            assert_eq!(listed, count, "series {series} starts at {base}");
        }
    }

    #[test]
    fn resolves_names_codes_and_rejects_unknowns() {
        assert_eq!(mard_221().resolve_rgb("中国红"), Some([0xE7, 0x00, 0x2F]));
        assert_eq!(mard_221().resolve_rgb(" 雪白 "), Some([0xFE, 0xFF, 0xFF]));
        assert_eq!(mard_221().resolve_rgb("正红"), Some([0xFC, 0x3D, 0x46]));
        assert_eq!(mard_221().resolve_rgb("h2"), Some([0xFE, 0xFF, 0xFF]));
        assert_eq!(mard_221().resolve_rgb("H1"), Some([0xFD, 0xFB, 0xFF]));
        assert_eq!(mard_221().resolve("h2").map(|(idx, _)| idx), Some(185));
        for unknown in ["彩虹", "", "#FF0000"] {
            assert_eq!(mard_221().resolve_rgb(unknown), None);
        }
    }

    #[test]
    fn format_list_lines_and_series_filter() {
        let pack = mard_221();
        let text = format_list(pack, None).unwrap();
        assert!(text.starts_with("色卡包 mard-221（pack_id=1），共 221 色。"));
        assert!(!text.contains("色模式"));
        for color in pack.colors() {
            let prefix = format!("{} {}", color.name, color.code);
            let line = text.lines().find(|line| line.starts_with(&prefix)).unwrap();
            let mut fields = line.split_whitespace();
            assert_eq!(fields.next(), Some(color.name));
            assert_eq!(fields.next(), Some(color.code));
            let hex = fields.next().unwrap();
            assert_eq!(fields.next(), None);
            assert_eq!(hex.len(), 7);
            assert!(
                hex[1..]
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))
            );
            let value = u32::from_str_radix(&hex[1..], 16).unwrap();
            assert_eq!(
                [(value >> 16) as u8, (value >> 8) as u8, value as u8],
                color.rgb
            );
        }
        for literal in [
            "雪白 H2 #FEFFFF",
            "纯白 H1 #FDFBFF",
            "中国红 F5 #E7002F",
            "纯黑 H7 #000000",
        ] {
            assert!(text.contains(literal), "{literal}");
        }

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
            let filtered = format_list(pack, Some(series)).unwrap();
            let mut codes = Vec::new();
            for line in filtered.lines().skip(1) {
                let mut fields = line.split_whitespace();
                fields.next();
                let code = fields.next().unwrap();
                fields.next();
                assert_eq!(fields.next(), None, "{line}");
                assert!(code.starts_with(series), "{line}");
                codes.push(code.to_string());
            }
            assert_eq!(codes.len(), count, "series {series}");
            assert!(filtered.contains(first) && filtered.contains(last));
            if series != "F" {
                assert!(!filtered.contains("正红 F2"));
            }
        }
        let expected = format_list(pack, Some("H")).unwrap();
        for input in ["h", " H ", "\tH\r\n"] {
            assert_eq!(format_list(pack, Some(input)).unwrap(), expected);
        }
        for input in ["Z", "", "   ", "\t", "AA", "A1", "1", "-"] {
            let err = format_list(pack, Some(input)).unwrap_err();
            assert!(
                err.contains("A、B、C、D、E、F、G、H、M"),
                "{input:?}: {err}"
            );
        }
    }

    #[test]
    fn suggest_colors_exact_tiers() {
        let pack = mard_221();
        for prefix in ["f", "F"] {
            assert_eq!(
                suggest_colors(pack, prefix).join("、"),
                "珊瑚红(F1)、正红(F2)、火红(F3)、大红(F4)、中国红(F5)"
            );
        }
        assert_eq!(
            suggest_colors(pack, "红").join("、"),
            "朱红(A14)、品红(D13)、紫红(D21)、粉红(E2)、洋红(E5)"
        );
        assert_eq!(
            suggest_colors(pack, "莫兰迪").join("、"),
            "莫兰迪绿(M1)、莫兰迪灰绿(M2)、莫兰迪米(M4)、莫兰迪灰棕(M9)、莫兰迪灰紫(M10)"
        );
        for input in ["正缸", "正"] {
            let suggestions = suggest_colors(pack, input);
            assert_eq!(
                suggestions.first().map(String::as_str),
                Some("正红(F2)"),
                "{input}"
            );
            assert!((3..=MAX_SUGGESTIONS).contains(&suggestions.len()));
        }
        let noisy = suggest_colors(pack, "！！！");
        assert_eq!(noisy, suggest_colors(pack, "！！！"));
        assert!((3..=MAX_SUGGESTIONS).contains(&noisy.len()));
        for entry in &noisy {
            let (name, code) = entry.split_once('(').unwrap();
            let code = code.strip_suffix(')').unwrap();
            assert!(
                pack.colors()
                    .iter()
                    .any(|c| c.name == name && c.code == code)
            );
        }
        for blank in ["", "   "] {
            assert!(suggest_colors(pack, blank).is_empty());
        }
    }

    #[test]
    fn hex_color_parsing_accepts_and_rejects() {
        for (input, expected) in [
            ("#FEFFFF", [0xFE, 0xFF, 0xFF]),
            ("feffff", [0xFE, 0xFF, 0xFF]),
            (" #fF8800 ", [0xFF, 0x88, 0x00]),
            ("\tFF8800\r\n", [0xFF, 0x88, 0x00]),
            ("000000", [0, 0, 0]),
        ] {
            assert_eq!(parse_hex_color(input), Ok(expected));
        }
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

    #[test]
    fn nearest_colors_ranking_contract() {
        let pack = mard_221();
        let white = nearest_colors(pack.colors(), [0xFE, 0xFF, 0xFF], 3);
        assert_eq!(
            (white[0].1.name, white[0].1.code, white[0].2),
            ("雪白", "H2", 0.0)
        );
        let black = nearest_colors(pack.colors(), [0, 0, 0], 3);
        assert_eq!(
            (black[0].1.name, black[0].1.code, black[0].2),
            ("纯黑", "H7", 0.0)
        );
        let red = nearest_colors(pack.colors(), [0xFF, 0x00, 0x00], 3);
        assert_eq!(
            red.iter()
                .map(|(_, color, _)| color.code)
                .collect::<Vec<_>>(),
            ["F4", "F2", "F3"]
        );

        let ranked = nearest_colors(pack.colors(), [0xED, 0xE3, 0xD2], pack.colors().len());
        let position = |code: &str| ranked.iter().position(|(_, c, _)| c.code == code).unwrap();
        let order = ["H13", "H10", "H19", "H17", "H14", "H11"];
        for pair in order.windows(2) {
            assert!(position(pair[0]) < position(pair[1]), "{pair:?}");
        }

        let ties = [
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
            let hits = nearest_colors(&ties, [0x10, 0x20, 0x30], 3);
            let order: Vec<(usize, &str)> = hits
                .iter()
                .map(|(index, color, _)| (*index, color.code))
                .collect();
            assert_eq!(order, [(0, "T1"), (2, "T3"), (1, "T2")]);
            assert_eq!(hits[0].2, 0.0);
            assert_eq!(hits[1].2, 0.0);
        }

        let near = nearest_colors(pack.colors(), [0xFD, 0xFB, 0xFF], 3);
        assert_eq!((near[0].1.code, near[0].2), ("H1", 0.0));
        assert!(
            near.iter()
                .position(|(_, c, _)| c.code == "H2")
                .is_some_and(|i| i > 0)
        );

        let short = [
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
        assert_eq!(nearest_colors(&short, [0, 0, 0], 10).len(), 2);
        assert_eq!(nearest_colors(pack.colors(), [0, 0, 0], 10).len(), 10);
    }

    #[test]
    fn pack_json_rejects_broken_input() {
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

    #[test]
    fn palette_sha256_is_stable_across_line_endings() {
        assert_eq!(palette_sha256(MARD_221_JSON), PINNED_SHA);
        for variants in [
            MARD_221_JSON.replace('\n', "\r\n"),
            MARD_221_JSON.replace('\n', "\r"),
        ] {
            assert_eq!(palette_sha256(&variants), PINNED_SHA);
        }
        assert_eq!(mard_221().sha256(), PINNED_SHA);
    }

    #[test]
    fn bead_identity_and_pack_choice() {
        assert_eq!(
            BeadId::EMPTY,
            BeadId {
                pack_id: 0,
                color_idx: 0
            }
        );
        let (idx, _) = mard_221().resolve("H2").unwrap();
        assert_eq!(
            mard_221().bead_id(idx),
            BeadId {
                pack_id: 1,
                color_idx: 185
            }
        );
        assert_eq!(mard_221().bead_id(0), BeadId::EMPTY);

        for input in [None, Some(""), Some("   "), Some("221"), Some(" 221 ")] {
            let pack = parse_pack_choice(input).unwrap_or_else(|err| panic!("{input:?}: {err}"));
            assert_eq!((pack.name, pack.pack_id), ("mard-221", 1));
        }
        for input in ["24", "144", "144 ", "abc"] {
            let err = parse_pack_choice(Some(input)).unwrap_err();
            assert!(
                err.contains("mard-221") && err.contains("144"),
                "{input:?}: {err}"
            );
        }
    }

    #[test]
    fn color_hex_is_uppercase() {
        let color = Color {
            name: "x",
            code: "X1",
            rgb: [0x0a, 0xBC, 0xde],
        };
        assert_eq!(color.hex(), "#0ABCDE");
    }
}
