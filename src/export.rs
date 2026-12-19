use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use image::{RgbImage, RgbaImage};
use tempfile::NamedTempFile;

pub(crate) use crate::schema::ExportOutput;

const MAX_SAVE_SUFFIX: usize = 100;

/// How the server's default export directory was configured at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutputDirConfig {
    /// Explicit CLI `--output-dir PATH`: highest-priority default export
    /// directory and relative base for `save_image.dir`; MCP client `roots`
    /// are not consulted.
    Explicit(PathBuf),
    /// Default fallback `<cwd>/output` when `--output-dir` was omitted:
    /// MCP client `roots` (when available) supply `<root>/output` as the
    /// default export directory and `<root>` as the relative base for
    /// `save_image.dir`; otherwise falls back to this `<cwd>/output` path.
    Default(PathBuf),
}

impl OutputDirConfig {
    /// `true` when `--output-dir` was omitted and MCP `roots` may supply the
    /// workspace root.
    pub(crate) fn consults_workspace_roots(&self) -> bool {
        matches!(self, Self::Default(_))
    }
}

/// Validate a raw `save_image.dir` argument before any `roots/list` round-trip
/// or filesystem access. Returns `Ok(true)` when `raw` is an absolute path,
/// `Ok(false)` when it is a relative path, and `Err` on blank strings, NUL
/// bytes, or malformed Windows rooted forms (`C:foo` or drive-less `/foo`).
pub(crate) fn validate_dir_arg(raw: &str) -> Result<bool, String> {
    if raw.trim().is_empty() {
        return Err("保存目录 dir 不能为空。".into());
    }
    if raw.contains('\0') {
        return Err("保存目录 dir 不能包含空字符（NUL）。".into());
    }
    let path = Path::new(raw);
    #[cfg(windows)]
    match path.components().next() {
        Some(Component::Prefix(_)) if !path.is_absolute() => {
            return Err(
                "保存目录 dir 无效：Windows 盘符路径必须包含根目录分隔符（例如 C:\\beads）。"
                    .into(),
            );
        }
        Some(Component::RootDir) => {
            return Err(
                "保存目录 dir 无效：Windows 绝对路径请包含盘符（例如 C:\\beads）；相对路径不要以 `/` 或 `\\` 开头。"
                    .into(),
            );
        }
        _ => {}
    }
    Ok(path.is_absolute())
}

/// Lexically collapse `.` and resolvable `..` segments without touching the
/// filesystem, so paths joined onto a not-yet-created base (such as
/// `<root>/output` or `<cwd>/output`) stay clean and avoid OS errors on
/// `nonexistent/../sibling`.
pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    parts.pop();
                }
                Some(Component::RootDir) => {}
                _ => parts.push(Component::ParentDir),
            },
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return PathBuf::from(".");
    }
    let mut out = PathBuf::new();
    for part in parts {
        out.push(part.as_os_str());
    }
    out
}

/// Resolve the target directory for one `save_image` call:
/// - `dir` omitted: `--output-dir` → `<workspace_root>/output` → `<cwd>/output`
/// - `dir` absolute: `dir` directly (no server-side workspace block)
/// - `dir` relative: resolved against `--output-dir` → `<workspace_root>` →
///   `<cwd>/output`
pub(crate) fn resolve_export_dir(
    config: &OutputDirConfig,
    workspace_root: Option<&Path>,
    dir: Option<&str>,
) -> Result<PathBuf, String> {
    let Some(raw) = dir else {
        return Ok(match config {
            OutputDirConfig::Explicit(path) => path.clone(),
            OutputDirConfig::Default(fallback) => match workspace_root {
                Some(root) => root.join("output"),
                None => fallback.clone(),
            },
        });
    };
    let is_absolute = validate_dir_arg(raw)?;
    let requested = Path::new(raw);
    if is_absolute {
        return Ok(normalize_lexical(requested));
    }
    let base = match config {
        OutputDirConfig::Explicit(path) => path.as_path(),
        OutputDirConfig::Default(fallback) => workspace_root.unwrap_or(fallback.as_path()),
    };
    Ok(normalize_lexical(&base.join(requested)))
}

/// Decode a UTF-8 percent-encoded URI component, rejecting malformed `%XX`
/// sequences, invalid UTF-8 and NUL bytes.
fn percent_decode_uri(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[index + 1] as char).to_digit(16)?;
            let lo = (bytes[index + 2] as char).to_digit(16)?;
            let byte = ((hi << 4) | lo) as u8;
            if byte == 0 {
                return None;
            }
            out.push(byte);
            index += 3;
        } else {
            if bytes[index] == 0 {
                return None;
            }
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Split a `file://` URI into `(authority, raw_path)` after rejecting other
/// schemes, queries (`?`) and fragments (`#`).
fn split_file_uri(uri: &str) -> Option<(&str, &str)> {
    if !uri
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        return None;
    }
    let body = &uri[7..];
    if body.contains('?') || body.contains('#') {
        return None;
    }
    if body.starts_with('/') {
        Some(("", body))
    } else {
        let slash = body.find('/')?;
        Some((&body[..slash], &body[slash..]))
    }
}

/// Trim trailing backslashes from a Windows drive path while preserving drive
/// roots (`C:\` never shrinks to drive-relative `C:`).
#[cfg_attr(not(windows), allow(dead_code))]
fn trim_windows_drive_trailing(win: String) -> String {
    let trimmed = win.trim_end_matches('\\');
    if trimmed.len() == 2 {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

/// Parse a `file://` URI into a Windows local/UNC path string. Kept
/// platform-independent so unit tests exercise Windows URI edge cases (such as
/// VS Code's `file:///c%3A/...`) on every CI target.
#[cfg_attr(not(windows), allow(dead_code))]
fn file_uri_to_windows_path(uri: &str) -> Option<String> {
    let (authority, raw_path) = split_file_uri(uri)?;
    let decoded_path = percent_decode_uri(raw_path)?;
    if authority.is_empty() || authority.eq_ignore_ascii_case("localhost") {
        // RFC 8089 four-slash UNC form: `file:////server/share/dir`.
        if let Some(unc) = decoded_path.strip_prefix("//") {
            let trimmed = unc.trim_end_matches('/');
            if trimmed.is_empty() || !trimmed.contains('/') {
                return None;
            }
            return Some(format!("\\\\{}", trimmed.replace('/', "\\")));
        }
        let without_leading = decoded_path.strip_prefix('/')?;
        let bytes = without_leading.as_bytes();
        if bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'/')
        {
            if bytes.len() == 2 {
                return Some(format!("{}\\", without_leading));
            }
            return Some(trim_windows_drive_trailing(
                without_leading.replace('/', "\\"),
            ));
        }
        return None;
    }
    let decoded_authority = percent_decode_uri(authority)?;
    // Tolerate two-slash drive URIs such as `file://C:/Users/foo`.
    let auth_bytes = decoded_authority.as_bytes();
    if auth_bytes.len() == 2 && auth_bytes[0].is_ascii_alphabetic() && auth_bytes[1] == b':' {
        let win = format!("{}{}", decoded_authority, decoded_path.replace('/', "\\"));
        return Some(trim_windows_drive_trailing(win));
    }
    // Standard UNC form: `file://server/share/dir`.
    let trimmed_path = decoded_path.trim_end_matches('/');
    if trimmed_path.is_empty() || trimmed_path == "/" {
        return None;
    }
    Some(format!(
        "\\\\{}{}",
        decoded_authority,
        trimmed_path.replace('/', "\\")
    ))
}

/// Parse a `file://` URI into a POSIX local path string.
#[cfg_attr(windows, allow(dead_code))]
fn file_uri_to_unix_path(uri: &str) -> Option<String> {
    let (authority, raw_path) = split_file_uri(uri)?;
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let decoded = percent_decode_uri(raw_path)?;
    if !decoded.starts_with('/') {
        return None;
    }
    if decoded.len() > 1 {
        let trimmed = decoded.trim_end_matches('/');
        if trimmed.is_empty() {
            return Some("/".into());
        }
        return Some(trimmed.to_string());
    }
    Some(decoded)
}

/// Convert an MCP `Root.uri` (`file://...`) into a local filesystem path for
/// the current OS, returning `None` for non-file or malformed URIs.
pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        file_uri_to_windows_path(uri).map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        file_uri_to_unix_path(uri).map(PathBuf::from)
    }
}

/// Smallest PNG-legal indexed bit depth that can address `color_count` entries
/// (`1..=256`).
fn indexed_bit_depth(color_count: usize) -> png::BitDepth {
    match color_count {
        0..=2 => png::BitDepth::One,
        3..=4 => png::BitDepth::Two,
        5..=16 => png::BitDepth::Four,
        _ => png::BitDepth::Eight,
    }
}

/// Pack row-major palette indices into byte-aligned PNG scanlines (MSB-first,
/// trailing bits zero-padded on each row).
fn pack_indexed_rows(
    indices: &[u8],
    width: usize,
    height: usize,
    depth: png::BitDepth,
) -> Cow<'_, [u8]> {
    let bpp = depth as usize;
    if bpp == 8 {
        return Cow::Borrowed(indices);
    }
    let px_per_byte = 8 / bpp;
    let row_bytes = width.div_ceil(px_per_byte);
    let mut out = vec![0u8; row_bytes * height];
    for y in 0..height {
        let src_row = &indices[y * width..(y + 1) * width];
        let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
        for (x, &idx) in src_row.iter().enumerate() {
            let shift = 8 - bpp - (x % px_per_byte) * bpp;
            dst_row[x / px_per_byte] |= idx << shift;
        }
    }
    Cow::Owned(out)
}

fn write_png(
    width: u32,
    height: u32,
    color: png::ColorType,
    depth: png::BitDepth,
    palette: Option<&[u8]>,
    trns: Option<&[u8]>,
    data: &[u8],
) -> Result<Vec<u8>, png::EncodingError> {
    let mut buf = Vec::new();
    let mut encoder = png::Encoder::new(&mut buf, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    // `set_compression` also resets the row filter, so `set_filter(Filter::Up)`
    // must follow it. Bead sheets and nearest-neighbor pixel art repeat many
    // consecutive scanlines verbatim, so `Up` turns those runs into zero bytes.
    encoder.set_compression(png::Compression::High);
    encoder.set_filter(png::Filter::Up);
    if let Some(plte) = palette {
        encoder.set_palette(plte);
    }
    if let Some(alpha) = trns {
        encoder.set_trns(alpha);
    }
    let mut writer = encoder.write_header()?;
    writer.write_image_data(data)?;
    writer.finish()?;
    Ok(buf)
}

/// Losslessly encode an `RgbImage` as a compact PNG.
///
/// Uses an indexed palette (`PLTE`) at the smallest PNG-legal bit depth
/// (1 / 2 / 4 / 8-bit) whenever the image has at most 256 unique colors, and
/// falls back transparently to 24-bit RGB8 otherwise. Output is deterministic
/// because palette entries keep first-seen scan order.
pub(crate) fn encode_rgb_png(image: &RgbImage) -> Result<Vec<u8>, png::EncodingError> {
    let (w, h) = image.dimensions();
    let raw = image.as_raw();
    let px_count = (w as usize) * (h as usize);
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut lookup: HashMap<[u8; 3], u8> = HashMap::new();
    let mut indices = Vec::with_capacity(px_count);
    let mut overflow = false;
    for &rgb in raw.as_chunks::<3>().0 {
        if let Some(&idx) = lookup.get(&rgb) {
            indices.push(idx);
        } else if palette.len() < 256 {
            let idx = palette.len() as u8;
            palette.push(rgb);
            lookup.insert(rgb, idx);
            indices.push(idx);
        } else {
            overflow = true;
            break;
        }
    }
    if overflow {
        return write_png(
            w,
            h,
            png::ColorType::Rgb,
            png::BitDepth::Eight,
            None,
            None,
            raw,
        );
    }
    if palette.is_empty() {
        palette.push([0, 0, 0]);
    }
    let depth = indexed_bit_depth(palette.len());
    let plte: Vec<u8> = palette.into_iter().flatten().collect();
    let packed = pack_indexed_rows(&indices, w as usize, h as usize, depth);
    write_png(
        w,
        h,
        png::ColorType::Indexed,
        depth,
        Some(&plte),
        None,
        &packed,
    )
}

/// Losslessly encode an `RgbaImage` as a compact PNG.
///
/// Uses an indexed palette (`PLTE`, plus a minimal trimmed `tRNS` chunk only
/// when non-opaque pixels are present) at 1 / 2 / 4 / 8-bit whenever the image
/// has at most 256 unique RGBA entries, falling back to 32-bit RGBA8 otherwise.
pub(crate) fn encode_rgba_png(image: &RgbaImage) -> Result<Vec<u8>, png::EncodingError> {
    let (w, h) = image.dimensions();
    let raw = image.as_raw();
    let px_count = (w as usize) * (h as usize);
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut lookup: HashMap<[u8; 4], u8> = HashMap::new();
    let mut indices = Vec::with_capacity(px_count);
    let mut overflow = false;
    for &rgba in raw.as_chunks::<4>().0 {
        if let Some(&idx) = lookup.get(&rgba) {
            indices.push(idx);
        } else if palette.len() < 256 {
            let idx = palette.len() as u8;
            palette.push(rgba);
            lookup.insert(rgba, idx);
            indices.push(idx);
        } else {
            overflow = true;
            break;
        }
    }
    if overflow {
        return write_png(
            w,
            h,
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            None,
            None,
            raw,
        );
    }
    if palette.is_empty() {
        palette.push([0, 0, 0, 255]);
    }
    // Move translucent entries to the front so trailing opaque `0xFF` bytes can
    // be omitted from `tRNS` (for empty-cell pixel art, `tRNS` is a single 0).
    let has_alpha = palette.iter().any(|c| c[3] < 255);
    let (ordered_palette, trns) = if has_alpha {
        let mut order: Vec<usize> = (0..palette.len())
            .filter(|&i| palette[i][3] < 255)
            .collect();
        let non_opaque = order.len();
        order.extend((0..palette.len()).filter(|&i| palette[i][3] == 255));
        let mut remap = [0u8; 256];
        let mut sorted = Vec::with_capacity(palette.len());
        for (new_idx, old_idx) in order.into_iter().enumerate() {
            remap[old_idx] = new_idx as u8;
            sorted.push(palette[old_idx]);
        }
        for slot in &mut indices {
            *slot = remap[usize::from(*slot)];
        }
        let alpha: Vec<u8> = sorted[..non_opaque].iter().map(|c| c[3]).collect();
        (sorted, Some(alpha))
    } else {
        (palette, None)
    };
    let depth = indexed_bit_depth(ordered_palette.len());
    let plte: Vec<u8> = ordered_palette
        .into_iter()
        .flat_map(|[r, g, b, _]| [r, g, b])
        .collect();
    let packed = pack_indexed_rows(&indices, w as usize, h as usize, depth);
    write_png(
        w,
        h,
        png::ColorType::Indexed,
        depth,
        Some(&plte),
        trns.as_deref(),
        &packed,
    )
}

/// Static name rules every save target must pass — the user's `filename` and
/// every derived file name of a set: ASCII letters / digits / `.` / `_` / `-`
/// only, no empty name, no tail dot, no `.` / `-` prefix, no Windows device
/// names and at most 200 bytes. `completion` is the extension the caller
/// completes the name with (`.png`, `.bfp`, …) when it carries none.
pub(crate) fn sanitize_filename(raw: &str, completion: &str) -> Result<String, String> {
    let name = raw;
    if name.is_empty() || name.ends_with('.') {
        return Err("文件名无效".into());
    }
    if name.len() > 200 {
        return Err("文件名不能超过 200 字节".into());
    }
    if name.starts_with('.') {
        return Err("文件名不能以点开头".into());
    }
    if name.starts_with('-') {
        return Err("文件名不能以连字符开头".into());
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err("文件名只能包含字母、数字、点、下划线和连字符".into());
    }
    // The stem is the part before the first dot — the same split the device
    // name check below uses. An empty stem (`.png`, `..png`, `.a.png`) always
    // means the name starts with a `.`, which is rejected above, so there is no
    // separate empty-stem branch to reach.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        return Err("文件名不能使用 Windows 设备名".into());
    }
    let name = if has_extension(name, completion) {
        name.to_string()
    } else {
        format!("{name}{completion}")
    };
    if name.len() > 200 {
        return Err(format!("文件名补全 {completion} 后不能超过 200 字节"));
    }
    Ok(name)
}

/// The trailing extension tokens `save_image` recognizes as file-name
/// extensions (case-insensitive, longest match wins over shorter ones such as
/// `.bfp` inside `.bflog.jsonl.zst`). Anything else — `cat.jpg`, `cat.json` —
/// stays part of the stem and is completed like a bare name, exactly as the
/// pixel-art modes have always done.
const KNOWN_EXTENSIONS: [&str; 4] = [".bflog.jsonl.zst", ".manifest.json", ".bfp", ".png"];

/// `true` when `name` ends with `extension`, ignoring ASCII case.
fn has_extension(name: &str, extension: &str) -> bool {
    name.len() >= extension.len()
        && name
            .get(name.len() - extension.len()..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(extension))
}

/// Split `cat.PNG` into `("cat", ".PNG")`; a name without a recognized
/// extension splits into `(name, "")`. The longest recognized extension wins,
/// so `cat.bflog.jsonl.zst` splits at `.bflog.jsonl.zst`, not at `.zst`.
fn split_extension(name: &str) -> (&str, &str) {
    for extension in KNOWN_EXTENSIONS {
        if name.len() > extension.len() && has_extension(name, extension) {
            return name.split_at(name.len() - extension.len());
        }
    }
    (name, "")
}

pub(crate) fn timestamp_stem() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("pixeldraw-{secs}")
}

/// Which file of a `save_image` export set a role writes: the three-file data
/// trio of `output=bfp` or the two PNG images of the pixel-art
/// modes. Role order is also file order — the trio first, then the images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportRole {
    Bfp,
    Log,
    Manifest,
    Pixel,
    Pattern,
}

impl ExportRole {
    /// The canonical extension this role's file carries.
    pub(crate) fn extension(self) -> &'static str {
        match self {
            ExportRole::Bfp => ".bfp",
            ExportRole::Log => ".bflog.jsonl.zst",
            ExportRole::Manifest => ".manifest.json",
            ExportRole::Pixel | ExportRole::Pattern => ".png",
        }
    }
}

/// The role set one `save_image` `output` writes, in encode/file order: the
/// three-file data trio first, then the images.
impl ExportOutput {
    pub(crate) fn roles(self) -> &'static [ExportRole] {
        match self {
            ExportOutput::Bfp => &[ExportRole::Bfp, ExportRole::Log, ExportRole::Manifest],
            ExportOutput::Pixel => &[ExportRole::Pixel],
            ExportOutput::Pattern => &[ExportRole::Pattern],
            ExportOutput::Both => &[ExportRole::Pixel, ExportRole::Pattern],
            ExportOutput::All => &[
                ExportRole::Bfp,
                ExportRole::Log,
                ExportRole::Manifest,
                ExportRole::Pixel,
                ExportRole::Pattern,
            ],
        }
    }
}

/// The complete name of one export in the set derived from `base` on
/// auto-naming retry `retry` (0 = first attempt). Every role writes
/// `{stem}[-<k>]{role suffix}{extension}`: the data trio keeps bare stem names
/// (`cat.bfp` + `cat.bflog.jsonl.zst` + `cat.manifest.json`), the pixel file
/// keeps the base name and the `both` / `all` companion is
/// `{stem}-pattern.png`, never a bare `{stem}.png`. A retry `k >= 1` inserts
/// `-<k>` after the stem and before every derived suffix:
/// `B-<k>.bfp` / `B-<k>.bflog.jsonl.zst` / `B-<k>.manifest.json` / `B-<k>.png` /
/// `B-<k>-pattern.png`, never `B-pattern-<k>.png`. The user's extension
/// spelling survives on the one role that matches it (`cat.PNG` stays
/// `cat.PNG`), and an extension the chosen `output` never writes is a clear
/// rejection. Every generated name is re-validated, so a suffix that pushes a
/// name past the 200-byte cap errors out instead of being truncated or failing
/// at write time.
fn export_names(base: &str, output: ExportOutput, retry: usize) -> Result<Vec<String>, String> {
    sanitize_filename(base, "")?;
    let roles = output.roles();
    let (stem, ext) = split_extension(base);
    let primary = roles
        .iter()
        .position(|role| !ext.is_empty() && has_extension(ext, role.extension()));
    if !ext.is_empty() && primary.is_none() {
        // Several roles may share one extension (`both` writes two `.png`
        // files); the allowed list names each extension once.
        let mut allowed: Vec<&str> = Vec::new();
        for role in roles {
            let extension = role.extension();
            if !allowed.contains(&extension) {
                allowed.push(extension);
            }
        }
        return Err(format!(
            "文件名扩展名「{ext}」与 output={} 不匹配：请省略扩展名或使用 {}。",
            output.as_str(),
            allowed.join("、")
        ));
    }
    let paired = roles.contains(&ExportRole::Pixel) && roles.contains(&ExportRole::Pattern);
    roles
        .iter()
        .enumerate()
        .map(|(index, role)| {
            let spelled = if primary == Some(index) {
                ext
            } else {
                role.extension()
            };
            let raw = match (retry, *role) {
                (0, ExportRole::Pattern) if paired => {
                    format!("{stem}-pattern{}", ExportRole::Pattern.extension())
                }
                (k, ExportRole::Pattern) if paired => {
                    format!("{stem}-{k}-pattern{}", ExportRole::Pattern.extension())
                }
                (0, _) => format!("{stem}{spelled}"),
                (k, _) => format!("{stem}-{k}{spelled}"),
            };
            sanitize_filename(&raw, role.extension())
        })
        .collect()
}

const EXISTS_MESSAGE: &str = "保存失败：至少一个输出文件已存在；未写入任何文件";

/// A resolved `save_image` export set: the sanitized base name, the roles in
/// encode order, and the retry index planning settled on (0 for the first
/// attempt). Writing starts at `start` and advances by regenerating the whole
/// name set from the **unsuffixed** base, so a concurrent writer can never
/// produce a doubled suffix such as `pixeldraw-<ts>-1-1.png`. Name generation
/// has exactly one owner ([`export_names`]) and it is always driven by the base.
#[derive(Debug)]
pub(crate) struct ExportPlan {
    base: String,
    output: ExportOutput,
    autogenerated: bool,
    start: usize,
}

impl ExportPlan {
    /// Which halves of the set to encode, in the order their names were planned.
    pub(crate) fn roles(&self) -> &'static [ExportRole] {
        self.output.roles()
    }
}

/// `true` when any name of the set already exists in `output_dir`.
fn names_taken(output_dir: &Path, names: &[String]) -> Result<bool, String> {
    for name in names {
        if output_dir
            .join(name)
            .try_exists()
            .map_err(|err| err.to_string())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Resolve the final export file names before any PNG is encoded: derive the
/// pairing from `base`, validate every generated name (legality and the 200-byte
/// cap, including the `both` companion), and walk auto-naming retries (bounded
/// by [`MAX_SAVE_SUFFIX`]) past existing files. An explicit base never retries
/// and fails fast with the all-or-nothing message when any target of the set
/// already exists. The atomic `persist_noclobber` write still guards against
/// races — this preflight is only the fast failure.
///
/// The walk probes the directory up to [`MAX_SAVE_SUFFIX`] + 1 times, so
/// `save_image` runs it inside `spawn_blocking` rather than on an async worker.
pub(crate) fn plan_exports(
    output_dir: &Path,
    base: &str,
    output: ExportOutput,
    autogenerated: bool,
) -> Result<ExportPlan, String> {
    match fs::metadata(output_dir) {
        Ok(meta) if !meta.is_dir() => {
            return Err(format!(
                "保存目录无效：{} 已存在且不是目录。",
                output_dir.display()
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!("无法访问保存目录 {}: {err}", output_dir.display()));
        }
    }
    let attempts = if autogenerated { MAX_SAVE_SUFFIX } else { 0 };
    for start in 0..=attempts {
        if !names_taken(output_dir, &export_names(base, output, start)?)? {
            return Ok(ExportPlan {
                base: base.to_string(),
                output,
                autogenerated,
                start,
            });
        }
    }
    Err(EXISTS_MESSAGE.into())
}

/// Why one planned write attempt did not land.
#[derive(Debug)]
enum PersistFailure {
    /// A concurrent writer holds a target name; nothing of this attempt was
    /// written, so an auto-naming plan is free to advance to the next suffix.
    Taken,
    /// A real write failure. The message already names any files that landed.
    Failed(String),
}

/// Build the payload bytes of one write attempt from that attempt's final
/// file names. Most payloads are fixed bytes, but the `manifest` of the data
/// trio names the `.bfp` and log files of its own set — so a set's bytes are
/// assembled per attempt and the manifest can never name a suffix the set did
/// not land on.
pub(crate) type ExportBuilder = dyn Fn(&[String]) -> Result<Vec<Vec<u8>>, String> + Send;

/// Write a planned export set. Names are generated per attempt from the plan's
/// unsuffixed base, so an auto-naming retry yields `<base>-<k>.png` (plus
/// `<base>-<k>-pattern.png` for `both`) instead of appending a second suffix to
/// a name that already carries one. Every attempt revalidates each generated
/// name — a suffix alone can cross the 200-byte cap — preflights the whole set
/// and rebuilds its payloads through `build` before writing it. Each file is
/// atomic, but a set is not a filesystem transaction: a set that loses a target
/// to a concurrent writer mid-way reports the files that did land.
pub(crate) fn persist_exports(
    output_dir: &Path,
    plan: &ExportPlan,
    build: &ExportBuilder,
) -> Result<Vec<PathBuf>, String> {
    let attempts = if plan.autogenerated {
        MAX_SAVE_SUFFIX
    } else {
        plan.start
    };
    for retry in plan.start..=attempts {
        let names = export_names(&plan.base, plan.output, retry)?;
        match persist_named_set(output_dir, &names, build) {
            Ok(paths) => return Ok(paths),
            Err(PersistFailure::Taken) if plan.autogenerated && retry < attempts => {}
            Err(PersistFailure::Taken) => return Err(EXISTS_MESSAGE.into()),
            Err(PersistFailure::Failed(message)) => return Err(message),
        }
    }
    Err(EXISTS_MESSAGE.into())
}

/// Write one set of already-generated names: preflight the complete set,
/// assemble its payloads and persist each file atomically without clobbering.
fn persist_named_set(
    output_dir: &Path,
    names: &[String],
    build: &ExportBuilder,
) -> Result<Vec<PathBuf>, PersistFailure> {
    if names_taken(output_dir, names).map_err(PersistFailure::Failed)? {
        return Err(PersistFailure::Taken);
    }
    let exports = build(names).map_err(PersistFailure::Failed)?;
    debug_assert_eq!(names.len(), exports.len());
    let mut paths = Vec::new();
    for (name, bytes) in names.iter().zip(&exports) {
        match persist_file(output_dir, name, bytes) {
            Ok(path) => paths.push(path),
            Err(WriteError::Taken) if paths.is_empty() => return Err(PersistFailure::Taken),
            Err(WriteError::Taken) => {
                return Err(PersistFailure::Failed(format!(
                    "保存失败：至少一个输出文件已存在；本次已保存：{paths:?}"
                )));
            }
            Err(WriteError::Other(message)) => {
                return Err(PersistFailure::Failed(format!(
                    "{message}；本次已保存：{paths:?}"
                )));
            }
        }
    }
    Ok(paths)
}

/// Why one file did not land.
enum WriteError {
    /// The atomic no-clobber guard found the target name already taken.
    Taken,
    Other(String),
}

/// Land one export file atomically: same-directory temp file, then an atomic
/// rename that never clobbers an existing target.
fn persist_file(output_dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, WriteError> {
    fs::create_dir_all(output_dir).map_err(|err| {
        WriteError::Other(format!("无法创建目录 {}: {err}", output_dir.display()))
    })?;
    let mut temp = NamedTempFile::new_in(output_dir).map_err(|err| {
        WriteError::Other(format!("无法创建临时文件 {}: {err}", output_dir.display()))
    })?;
    temp.write_all(bytes)
        .map_err(|err| WriteError::Other(format!("写入导出文件失败: {err}")))?;
    let path = output_dir.join(name);
    match temp.persist_noclobber(&path) {
        Ok(_) => Ok(path),
        Err(err) if err.error.kind() == ErrorKind::AlreadyExists => Err(WriteError::Taken),
        Err(err) => Err(WriteError::Other(format!(
            "保存失败 {}: {}",
            path.display(),
            err.error
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_set_retries_names_and_reports_late_failures() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a-pattern.png"), b"keep").unwrap();
        // The auto-naming retry suffix is inserted before `-pattern`, so the
        // pair stays matched: `a-1.png` + `a-1-pattern.png`, never
        // `a-pattern-1.png`. The names are resolved before any PNG is encoded.
        let plan = plan_exports(dir.path(), "a.png", ExportOutput::Both, true).unwrap();
        let paths = persist_exports(dir.path(), &plan, &|_| Ok(vec![vec![1], vec![2]])).unwrap();
        assert_eq!(
            paths,
            vec![
                dir.path().join("a-1.png"),
                dir.path().join("a-1-pattern.png")
            ]
        );
        assert_eq!(fs::read(dir.path().join("a-pattern.png")).unwrap(), b"keep");
        assert!(!dir.path().join("a.png").exists());
        // A nested invalid target simulates an I/O failure after the first persist.
        let names = ["first.png".to_string(), "missing/second.png".to_string()];
        let failure =
            persist_named_set(dir.path(), &names, &|_| Ok(vec![vec![1], vec![2]])).unwrap_err();
        let PersistFailure::Failed(message) = failure else {
            panic!("expected a late write failure, got {failure:?}");
        };
        assert!(message.contains("first.png"));
        assert_eq!(fs::read(dir.path().join("first.png")).unwrap(), vec![1]);
    }

    #[test]
    fn validates_filename_without_stripping_paths() {
        assert_eq!(sanitize_filename("cat.png", ".png").unwrap(), "cat.png");
        assert_eq!(sanitize_filename("cat", ".png").unwrap(), "cat.png");
        assert_eq!(sanitize_filename("cat.PNG", ".png").unwrap(), "cat.PNG");
        for name in [
            "",
            " ",
            ".",
            "..",
            "cat.",
            "a b.png",
            " cat.png",
            "cat.png ",
            "../evil.png",
            r"..\evil.png",
            "/cat.png",
            r"C:\cat.png",
            "猫.png",
            "con",
            "PrN.png",
            "aux.tar.png",
            "NUL",
            "COM1.png",
            "lpt9.PNG",
            ".png",
            "..png",
            ".a.png",
            ".hidden.png",
            "-a.png",
            "-foo.png",
        ] {
            assert!(sanitize_filename(name, ".png").is_err(), "{name:?}");
        }
        for prefix in ["COM", "LPT"] {
            for digit in 1..=9 {
                assert!(sanitize_filename(&format!("{prefix}{digit}.png"), ".png").is_err());
            }
        }
        assert!(sanitize_filename("COM0.png", ".png").is_ok());
        assert!(sanitize_filename("LPT10.png", ".png").is_ok());
        assert!(sanitize_filename(&"a".repeat(196), ".png").is_ok());
        assert!(sanitize_filename(&"a".repeat(197), ".png").is_err());
        assert!(sanitize_filename(&format!("{}.png", "a".repeat(197)), ".png").is_err());
    }

    #[test]
    fn auto_collision_retries_and_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let stem = timestamp_stem();
        fs::write(dir.path().join(format!("{stem}.png")), b"original").unwrap();
        // The retry is resolved before encoding: `B-<k>.png`.
        let plan = plan_exports(dir.path(), &stem, ExportOutput::Pixel, true).unwrap();
        let paths =
            persist_exports(dir.path(), &plan, &|_| Ok(vec![b"snapshot".to_vec()])).unwrap();
        assert_eq!(paths, vec![dir.path().join(format!("{stem}-1.png"))]);
        assert_eq!(fs::read(&paths[0]).unwrap(), b"snapshot");
        assert_eq!(
            fs::read(dir.path().join(format!("{stem}.png"))).unwrap(),
            b"original"
        );
        for suffix in 2..=MAX_SAVE_SUFFIX {
            fs::write(dir.path().join(format!("{stem}-{suffix}.png")), b"original").unwrap();
        }
        assert!(plan_exports(dir.path(), &stem, ExportOutput::Pixel, true).is_err());
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            MAX_SAVE_SUFFIX + 1
        );
        assert_eq!(fs::read(&paths[0]).unwrap(), b"snapshot");
    }

    #[test]
    fn rejects_empty_stems_and_dot_or_dash_prefixes() {
        for name in [
            ".png",
            "..png",
            ".a.png",
            "-a.png",
            ".hidden.png",
            "-foo.png",
        ] {
            assert!(sanitize_filename(name, ".png").is_err(), "{name:?}");
        }
        for name in ["cat", "cat.png", "cat.PNG", "COM0.png", "LPT10.png"] {
            assert!(sanitize_filename(name, ".png").is_ok(), "{name:?}");
        }
        // `.`, `_` and `-` in the middle stay allowed.
        assert_eq!(
            sanitize_filename("my-cat_v2.PNG", ".png").unwrap(),
            "my-cat_v2.PNG"
        );
    }

    #[test]
    fn paired_retry_names_insert_the_suffix_before_pattern() {
        let names = export_names("cat", ExportOutput::Both, 0).unwrap();
        assert_eq!(names, vec!["cat.png", "cat-pattern.png"]);
        let names = export_names("cat", ExportOutput::Both, 1).unwrap();
        assert_eq!(names, vec!["cat-1.png", "cat-1-pattern.png"]);
    }

    #[test]
    fn appended_retry_suffix_rechecks_the_name_cap() {
        // 187 + len("-pattern.png") = 199 bytes fits, but the `-1` retry suffix
        // of the companion reaches 201 bytes and must error out, not be written.
        let base = format!("{}.png", "a".repeat(187));
        let names = export_names(&base, ExportOutput::Both, 0).unwrap();
        assert_eq!(names[1].len(), 199);
        let err = export_names(&base, ExportOutput::Both, 1).unwrap_err();
        assert!(err.contains("200"), "{err}");
    }

    /// #202: a concurrent writer that takes the planned name between planning
    /// and writing must push the set to the next suffix, not stack a second
    /// suffix onto the name planning already resolved (`cat-1-1.png`).
    #[test]
    fn a_concurrent_take_advances_the_suffix_without_doubling_it() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_exports(dir.path(), "cat.png", ExportOutput::Pixel, true).unwrap();
        // A concurrent writer lands `cat.png` after planning, before writing.
        fs::write(dir.path().join("cat.png"), b"raced").unwrap();
        let paths = persist_exports(dir.path(), &plan, &|_| Ok(vec![b"mine".to_vec()])).unwrap();
        assert_eq!(paths, vec![dir.path().join("cat-1.png")]);
        assert_eq!(fs::read(dir.path().join("cat-1.png")).unwrap(), b"mine");
        assert_eq!(fs::read(dir.path().join("cat.png")).unwrap(), b"raced");
        assert!(!dir.path().join("cat-1-1.png").exists());
    }

    /// #202: the same advance for a `both` pair, which must move as one unit —
    /// `cat-1.png` + `cat-1-pattern.png`, never a mismatched half.
    #[test]
    fn a_concurrent_take_advances_a_both_pair_together() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_exports(dir.path(), "cat.png", ExportOutput::Both, true).unwrap();
        fs::write(dir.path().join("cat.png"), b"raced").unwrap();
        fs::write(dir.path().join("cat-pattern.png"), b"raced").unwrap();
        let paths = persist_exports(dir.path(), &plan, &|_| Ok(vec![vec![1], vec![2]])).unwrap();
        assert_eq!(
            paths,
            vec![
                dir.path().join("cat-1.png"),
                dir.path().join("cat-1-pattern.png")
            ]
        );
        assert!(!dir.path().join("cat-pattern-1.png").exists());
        assert!(!dir.path().join("cat-1-1.png").exists());
        assert_eq!(fs::read(dir.path().join("cat.png")).unwrap(), b"raced");
        assert_eq!(
            fs::read(dir.path().join("cat-pattern.png")).unwrap(),
            b"raced"
        );
    }

    /// The mismatched-extension error names each allowed extension once, even
    /// when two roles share one (`both` / `all` write two `.png` files).
    #[test]
    fn extension_error_dedupes_shared_extensions() {
        let err = export_names("cat.bfp", ExportOutput::Both, 0).unwrap_err();
        assert_eq!(err.matches(".png").count(), 1, "{err}");
        assert!(err.contains("output=both"), "{err}");
        let err = export_names("cat.png", ExportOutput::Bfp, 0).unwrap_err();
        assert!(
            err.contains(".bfp") && err.contains(".bflog.jsonl.zst"),
            "{err}"
        );
    }

    fn png_ihdr(bytes: &[u8]) -> (u8, u8) {
        // IHDR: bytes 24 = bit depth, 25 = color type (2=RGB, 3=Indexed, 6=RGBA).
        (bytes[24], bytes[25])
    }

    #[test]
    fn encode_rgb_png_picks_minimal_indexed_depth_and_falls_back_losslessly() {
        for (color_count, expected_depth, expected_color_type) in [
            (1usize, 1u8, 3u8),
            (2, 1, 3),
            (3, 2, 3),
            (4, 2, 3),
            (5, 4, 3),
            (16, 4, 3),
            (17, 8, 3),
            (256, 8, 3),
            (257, 8, 2),
        ] {
            // Prime width exercises non-byte-aligned row padding for 1/2/4-bit depths.
            let w = 13u32;
            let h = (color_count as u32).div_ceil(w).max(2);
            let src = RgbImage::from_fn(w, h, |x, y| {
                let i = ((y * w + x) as usize) % color_count;
                image::Rgb([(i & 0xFF) as u8, ((i >> 8) * 97) as u8, (i * 31) as u8])
            });
            let encoded = encode_rgb_png(&src).unwrap();
            assert_eq!(
                png_ihdr(&encoded),
                (expected_depth, expected_color_type),
                "color_count={color_count}"
            );
            assert_eq!(
                encode_rgb_png(&src).unwrap(),
                encoded,
                "deterministic bytes"
            );
            let decoded = image::load_from_memory(&encoded).unwrap().to_rgb8();
            assert_eq!(decoded.as_raw(), src.as_raw(), "lossless {color_count}");
        }
    }

    #[test]
    fn encode_rgba_png_trims_trns_and_falls_back_above_256() {
        let opaque = RgbaImage::from_fn(7, 3, |x, _| image::Rgba([(x * 30) as u8, 100, 200, 255]));
        let opaque_png = encode_rgba_png(&opaque).unwrap();
        assert_eq!(png_ihdr(&opaque_png), (4, 3));
        assert!(
            !opaque_png.windows(4).any(|w| w == b"tRNS"),
            "fully opaque indexed PNG omits tRNS"
        );
        assert_eq!(
            image::load_from_memory(&opaque_png)
                .unwrap()
                .to_rgba8()
                .as_raw(),
            opaque.as_raw()
        );

        let translucent = RgbaImage::from_fn(5, 3, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([0xFC, 0x3D, 0x46, 255])
            }
        });
        let trans_png = encode_rgba_png(&translucent).unwrap();
        assert_eq!(png_ihdr(&trans_png), (1, 3));
        let trns_pos = trans_png
            .windows(4)
            .position(|w| w == b"tRNS")
            .expect("tRNS chunk present");
        let trns_len = u32::from_be_bytes(trans_png[trns_pos - 4..trns_pos].try_into().unwrap());
        assert_eq!(
            trns_len, 1,
            "trailing opaque entries trimmed from tRNS chunk"
        );
        assert_eq!(
            image::load_from_memory(&trans_png)
                .unwrap()
                .to_rgba8()
                .as_raw(),
            translucent.as_raw()
        );

        let wide = RgbaImage::from_fn(17, 16, |x, y| {
            let i = y * 17 + x;
            image::Rgba([(i & 0xFF) as u8, (i >> 8) as u8, 50, 255])
        });
        let wide_png = encode_rgba_png(&wide).unwrap();
        assert_eq!(png_ihdr(&wide_png), (8, 6));
        assert_eq!(
            image::load_from_memory(&wide_png)
                .unwrap()
                .to_rgba8()
                .as_raw(),
            wide.as_raw()
        );
    }

    #[test]
    fn file_uri_parses_windows_and_unix_roots_including_encoded_paths() {
        // Windows forms (exercised on every CI OS).
        assert_eq!(
            file_uri_to_windows_path("file:///C:/Agent/PixelDraw").as_deref(),
            Some(r"C:\Agent\PixelDraw")
        );
        assert_eq!(
            file_uri_to_windows_path("FILE:///c%3A/My%20Work/%E6%8B%BC%E8%B1%86/").as_deref(),
            Some(r"c:\My Work\拼豆")
        );
        assert_eq!(
            file_uri_to_windows_path("file:///C:/").as_deref(),
            Some(r"C:\")
        );
        assert_eq!(
            file_uri_to_windows_path("file:///C:").as_deref(),
            Some(r"C:\")
        );
        assert_eq!(
            file_uri_to_windows_path("file:///C:///").as_deref(),
            Some(r"C:\")
        );
        assert_eq!(
            file_uri_to_windows_path("file://localhost/D:/proj/sub/").as_deref(),
            Some(r"D:\proj\sub")
        );
        assert_eq!(
            file_uri_to_windows_path("file://C:/proj/sub/").as_deref(),
            Some(r"C:\proj\sub")
        );
        assert_eq!(
            file_uri_to_windows_path("file://server/share/beads/").as_deref(),
            Some(r"\\server\share\beads")
        );
        assert_eq!(
            file_uri_to_windows_path("file:////server/share/beads").as_deref(),
            Some(r"\\server\share\beads")
        );
        for bad in [
            "https://example.com/a",
            "file:///tmp/unix-only",
            "file:///C:/bad%ZZ",
            "file:///C:/bad%00null",
            "file:///C:/a?q=1",
            "file:///C:/a#frag",
            "file://server/",
            "file:////only-host",
            "",
        ] {
            assert_eq!(file_uri_to_windows_path(bad), None, "windows reject {bad}");
        }

        // POSIX forms (exercised on every CI OS).
        assert_eq!(
            file_uri_to_unix_path("file:///home/user/proj").as_deref(),
            Some("/home/user/proj")
        );
        assert_eq!(
            file_uri_to_unix_path("file:///Users/a/My%20App/%E4%B8%AD%E6%96%87/").as_deref(),
            Some("/Users/a/My App/中文")
        );
        assert_eq!(
            file_uri_to_unix_path("file://localhost/tmp/work/").as_deref(),
            Some("/tmp/work")
        );
        assert_eq!(file_uri_to_unix_path("file:///").as_deref(), Some("/"));
        assert_eq!(file_uri_to_unix_path("file://///").as_deref(), Some("/"));
        for bad in [
            "file://remote-host/share",
            "http:///tmp/a",
            "file:///bad%2",
            "file:///a%00b",
            "file:///tmp/a?x=1",
            "file:///tmp/a#h",
        ] {
            assert_eq!(file_uri_to_unix_path(bad), None, "unix reject {bad}");
        }
    }

    #[test]
    fn resolve_export_dir_follows_explicit_roots_and_fallback_precedence() {
        let base = tempfile::tempdir().unwrap();
        let explicit_dir = base.path().join("cli-out");
        let workspace_dir = base.path().join("workspace");
        let fallback_dir = base.path().join("cwd").join("output");
        let absolute_dir = base.path().join("anywhere");
        let abs_str = absolute_dir.to_str().unwrap();

        let explicit = OutputDirConfig::Explicit(explicit_dir.clone());
        assert_eq!(
            resolve_export_dir(&explicit, Some(&workspace_dir), None).unwrap(),
            explicit_dir
        );
        assert_eq!(
            resolve_export_dir(&explicit, Some(&workspace_dir), Some("cats/v2")).unwrap(),
            explicit_dir.join("cats").join("v2")
        );
        assert_eq!(
            resolve_export_dir(&explicit, Some(&workspace_dir), Some(".")).unwrap(),
            explicit_dir
        );
        assert_eq!(
            resolve_export_dir(&explicit, Some(&workspace_dir), Some(abs_str)).unwrap(),
            absolute_dir
        );

        let default = OutputDirConfig::Default(fallback_dir.clone());
        // With MCP workspace root: omitted dir -> <root>/output; relative -> <root>/<dir>.
        assert_eq!(
            resolve_export_dir(&default, Some(&workspace_dir), None).unwrap(),
            workspace_dir.join("output")
        );
        assert_eq!(
            resolve_export_dir(&default, Some(&workspace_dir), Some("assets/beads")).unwrap(),
            workspace_dir.join("assets").join("beads")
        );
        assert_eq!(
            resolve_export_dir(&default, Some(&workspace_dir), Some(".")).unwrap(),
            workspace_dir
        );
        assert_eq!(
            resolve_export_dir(&default, Some(&workspace_dir), Some(abs_str)).unwrap(),
            absolute_dir
        );

        // Without MCP workspace root: omitted dir -> <cwd>/output; relative -> <cwd>/output/<dir>.
        assert_eq!(
            resolve_export_dir(&default, None, None).unwrap(),
            fallback_dir
        );
        assert_eq!(
            resolve_export_dir(&default, None, Some("cats")).unwrap(),
            fallback_dir.join("cats")
        );
        assert_eq!(
            resolve_export_dir(&default, None, Some("../sibling")).unwrap(),
            base.path().join("cwd").join("sibling")
        );
        assert_eq!(
            resolve_export_dir(&default, None, Some(abs_str)).unwrap(),
            absolute_dir
        );

        // Invalid dir arguments fail cleanly.
        assert!(resolve_export_dir(&default, None, Some("")).is_err());
        assert!(resolve_export_dir(&default, None, Some("   ")).is_err());
        assert!(resolve_export_dir(&default, None, Some("a\0b")).is_err());
        #[cfg(windows)]
        {
            assert!(resolve_export_dir(&default, None, Some("C:rel")).is_err());
            assert!(resolve_export_dir(&default, None, Some("/no-drive")).is_err());
            assert!(resolve_export_dir(&default, None, Some(r"\no-drive")).is_err());
        }
    }

    #[test]
    fn plan_exports_rejects_an_existing_file_as_output_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("not-a-dir");
        fs::write(&file, b"hello").unwrap();
        let err = plan_exports(&file, "cat", ExportOutput::Pixel, false).unwrap_err();
        assert!(err.contains("不是目录"), "{err}");
    }
}
