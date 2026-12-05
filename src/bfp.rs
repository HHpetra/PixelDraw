//! `BFP1` (`.bfp`) 编解码与 `canvas_sha256`：#79 (T2) 的纯函数边界。
//!
//! 这里只做「最终豆子矩阵 ↔ `.bfp` 字节」与「最终豆子矩阵 →
//! `canvas_sha256`」两件纯计算，不碰文件 I/O、不接 `save_image`、不压缩。
//! 格子矩阵用 T78 的稳定标识 [`BeadId`]（`(pack_id, color_idx)`，`(0, 0)`
//! 保留给空格）表达；文件内的 `pack_slot` 只是局部下标，编码时按规范化
//! 规则生成、解码时还原回 `pack_id`。

use std::fmt::Write as _;

use crate::palette::BeadId;

/// The 4-byte ASCII magic every `.bfp` buffer starts with: `BFP1`.
const MAGIC: &[u8; 4] = b"BFP1";
/// The only `BFP1` format version this codec speaks.
const VERSION: u8 = 1;

/// `flags` bits `0..=1`: the payload codec (`0` = raw, `1` = PackBits RLE).
const FLAG_CODEC: u8 = 0b0000_0011;
/// `flags` bit `2`: single-pack compact entries (1-byte `color_idx`).
const FLAG_COMPACT_SINGLE_PACK: u8 = 0b0000_0100;
/// `flags` bit `3`: 2-byte cell indices (`K > 255`).
const FLAG_WIDE_CELL_INDEX: u8 = 0b0000_1000;
/// `flags` bit `4`: a `background_color` entry follows the `pack_ids`.
const FLAG_HAS_BACKGROUND: u8 = 0b0001_0000;

/// Largest `used_color_count` the format allows: 8 packs × 255 colors.
const MAX_USED_COLORS: usize = 2040;

/// Largest cell count one decode may materialize: 4 Mi cells.
///
/// `width` / `height` are `u16`, so a 14-byte header can claim 65535×65535
/// cells (~4.29e9 [`BeadId`]s, ~17 GiB). The limit is checked right after the
/// dimensions are read — before any cell vector is allocated — so a hostile
/// header is answered with a clear error instead of an enormous allocation.
const MAX_DECODE_CELLS: usize = 4 * 1024 * 1024;

/// One decoded `.bfp` buffer: the final bead matrix plus the remembered
/// background color, if the file carried one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedBfp {
    pub width: u16,
    pub height: u16,
    /// Row-major, `width * height` entries; [`BeadId::EMPTY`] is 空格.
    pub cells: Vec<BeadId>,
    /// `has_background = 1` 时头部记录的背景色；否则 `None`。
    pub background: Option<BeadId>,
}

/// Encode one final bead matrix into its canonical `.bfp` bytes.
///
/// The output is deterministic: the same matrix always produces the same
/// bytes, whatever order the caller painted it in. `pack_ids` and the local
/// palette are derived from the matrix itself — packs and colors in strict
/// `(pack_id, color_idx)` order, never in encounter order — the payload is
/// row-major local indices and the codec only ever upgrades to PackBits RLE
/// when it is strictly smaller than raw. `background` is the remembered
/// background color of `has_background = 1`; pass `None` for 空格背景。
pub fn encode_bfp(
    width: u16,
    height: u16,
    cells: &[BeadId],
    background: Option<BeadId>,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err(format!(
            "BFP1 尺寸非法：width 与 height 必须在 1..=65535，实际 {width}x{height}。"
        ));
    }
    let expected = usize::from(width)
        .checked_mul(usize::from(height))
        .ok_or_else(|| format!("BFP1 尺寸计算溢出：{width}×{height} 超出 usize 范围。"))?;
    if cells.len() != expected {
        return Err(format!(
            "BFP1 编码输入非法：格子数 {} 与 width*height={expected} 不符。",
            cells.len()
        ));
    }
    for (position, cell) in cells.iter().enumerate() {
        if !is_valid_bead(*cell) {
            return Err(format!(
                "BFP1 编码输入非法：第 {} 格的豆子标识 ({},{}) 非法：空格是 (0,0)，颜色必须 pack_id 1..=65535 且 color_idx 1..=255。",
                position + 1,
                cell.pack_id,
                cell.color_idx
            ));
        }
    }
    if let Some(background) = background {
        if background == BeadId::EMPTY {
            return Err(
                "BFP1 背景色非法：has_background 的背景色必须是实际颜色（空格背景请不带背景色）。"
                    .to_string(),
            );
        }
        if !is_valid_bead(background) {
            return Err(format!(
                "BFP1 编码输入非法：背景色的豆子标识 ({},{}) 非法：颜色必须 pack_id 1..=65535 且 color_idx 1..=255。",
                background.pack_id, background.color_idx
            ));
        }
    }

    // 局部色表只收格子实际出现的颜色，按 (pack_id, color_idx) 升序去重。
    let mut palette: Vec<BeadId> = cells
        .iter()
        .copied()
        .filter(|cell| *cell != BeadId::EMPTY)
        .collect();
    palette.sort_unstable();
    palette.dedup();
    let k = palette.len();
    let wide = k > 255;

    let mut packs: Vec<u16> = palette.iter().map(|cell| cell.pack_id).collect();
    if let Some(background) = background {
        // 背景色不进 local_palette，但它所属的色卡包要进 pack_ids——即使
        // 背景色被前景完全覆盖。
        packs.push(background.pack_id);
    }
    packs.sort_unstable();
    packs.dedup();
    let mut pack_ids = packs;
    if pack_ids.is_empty() {
        // 全空格且无背景的规范化特例：pack_count = 1、pack_ids = [1]。
        pack_ids.push(1);
    }
    if pack_ids.len() > 8 {
        return Err(format!(
            "BFP1 编码输入非法：色卡包数 {} 超出上限，单张图纸最多组合 8 个色卡包。",
            pack_ids.len()
        ));
    }
    let compact = pack_ids.len() == 1;

    // payload 先算好：codec 只在 PackBits RLE 严格小于 raw 时升级为 1，
    // 相等也回退 raw；K = 0（全空格）时 payload 固定 0 字节。
    let mut flags = 0u8;
    let payload = if k == 0 {
        Vec::new()
    } else {
        let symbols: Vec<u16> = cells
            .iter()
            .map(|cell| {
                if *cell == BeadId::EMPTY {
                    0
                } else {
                    palette
                        .binary_search(cell)
                        .expect("cell beads are always in the palette") as u16
                        + 1
                }
            })
            .collect();
        let raw = serialize_symbols(&symbols, wide);
        let rle = pack_bits(&symbols, wide);
        if rle.len() < raw.len() {
            flags |= 0x01;
            rle
        } else {
            raw
        }
    };
    if compact {
        flags |= FLAG_COMPACT_SINGLE_PACK;
    }
    if wide {
        flags |= FLAG_WIDE_CELL_INDEX;
    }
    if background.is_some() {
        flags |= FLAG_HAS_BACKGROUND;
    }

    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.push(flags);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(pack_ids.len() as u8);
    for pack_id in &pack_ids {
        out.extend_from_slice(&pack_id.to_le_bytes());
    }
    if let Some(background) = background {
        write_bead_entry(&mut out, background, compact, &pack_ids);
    }
    if wide {
        out.extend_from_slice(&(k as u16).to_le_bytes());
    } else {
        out.push(k as u8);
    }
    for bead in &palette {
        write_bead_entry(&mut out, *bead, compact, &pack_ids);
    }
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decode one `.bfp` buffer back into its final bead matrix.
///
/// Strict on purpose: anything the format contract rejects is answered with a
/// clear reason naming the violation — never a panic, never an out-of-bounds
/// read and never a silently corrected matrix.
pub fn decode_bfp(bytes: &[u8]) -> Result<DecodedBfp, String> {
    let mut reader = Reader::new(bytes);
    let magic = reader.take(MAGIC.len(), "magic")?;
    if magic != MAGIC {
        return Err(format!(
            "BFP1 magic 非法：必须是 ASCII \"BFP1\"，实际 {magic:02X?}。"
        ));
    }
    let version = reader.take_u8("version")?;
    if version != VERSION {
        return Err(format!("BFP1 version 非法：必须是 1，实际 {version}。"));
    }
    let flags = reader.take_u8("flags")?;
    let reserved = flags & 0b1110_0000;
    if reserved != 0 {
        return Err(format!(
            "BFP1 flags 保留位非零：0x{flags:02X}（bits 5..=7 必须为 0）。"
        ));
    }
    let codec = flags & FLAG_CODEC;
    match codec {
        0 | 1 => {}
        _ => {
            return Err(format!(
                "BFP1 codec 保留值 {codec}：只支持 0（raw）与 1（PackBits RLE）。"
            ));
        }
    }
    let compact = flags & FLAG_COMPACT_SINGLE_PACK != 0;
    let wide = flags & FLAG_WIDE_CELL_INDEX != 0;
    let width = reader.take_u16("width")?;
    let height = reader.take_u16("height")?;
    if width == 0 || height == 0 {
        return Err(format!(
            "BFP1 尺寸非法：width 与 height 必须在 1..=65535，实际 {width}x{height}。"
        ));
    }
    // 尺寸一读出来就查上限：格子向量、`symbols` 与 payload 长度全都按
    // `width * height` 展开，恶意头部不该先吃掉一大块内存。
    let total = usize::from(width)
        .checked_mul(usize::from(height))
        .ok_or_else(|| format!("BFP1 尺寸计算溢出：{width}×{height} 超出 usize 范围。"))?;
    if total > MAX_DECODE_CELLS {
        return Err(format!(
            "BFP1 尺寸超出解码上限：{width}×{height}={total} 格 > 解码上限 {MAX_DECODE_CELLS} 格，拒绝超大分配。"
        ));
    }
    let pack_count = reader.take_u8("pack_count")?;
    if pack_count == 0 || pack_count > 8 {
        return Err(format!(
            "BFP1 pack_count 非法：{pack_count}（必须在 1..=8）。"
        ));
    }
    if compact && pack_count != 1 {
        return Err(format!(
            "BFP1 compact_single_pack=1 但 pack_count={pack_count}：单包紧凑模式仅 pack_count==1 可用。"
        ));
    }
    let mut pack_ids = Vec::with_capacity(usize::from(pack_count));
    for position in 0..pack_count {
        let pack_id = reader.take_u16("pack_ids 项")?;
        let entry = usize::from(position) + 1;
        if pack_id == 0 {
            return Err(format!(
                "BFP1 pack_ids 含保留值 0：第 {entry} 项（0 保留给空格）。"
            ));
        }
        if let Some(&previous) = pack_ids.last() {
            if pack_id == previous {
                return Err(format!("BFP1 pack_ids 含重复：第 {entry} 项 {pack_id}。"));
            }
            if pack_id < previous {
                return Err(format!(
                    "BFP1 pack_ids 未严格升序：第 {entry} 项 {pack_id} 小于前一项 {previous}。"
                ));
            }
        }
        pack_ids.push(pack_id);
    }
    let background = if flags & FLAG_HAS_BACKGROUND != 0 {
        Some(read_bead_entry(
            &mut reader,
            compact,
            &pack_ids,
            pack_count,
        )?)
    } else {
        None
    };
    let k = if wide {
        let k = usize::from(reader.take_u16("used_color_count")?);
        if k > MAX_USED_COLORS {
            return Err(format!(
                "BFP1 used_color_count 超出上限：{k} > {MAX_USED_COLORS}。"
            ));
        }
        if k <= 255 {
            return Err(format!(
                "BFP1 wide_cell_index=1 但 used_color_count={k}（≤ 255）：规范形式要求 K ≤ 255 时用窄索引（wide_cell_index=0）。"
            ));
        }
        k
    } else {
        usize::from(reader.take_u8("used_color_count")?)
    };
    let mut palette = Vec::new();
    for index in 0..k {
        let bead = read_bead_entry(&mut reader, compact, &pack_ids, pack_count)?;
        if let Some(&previous) = palette.last()
            && bead <= previous
        {
            return Err(format!(
                "BFP1 local_palette 未按 (pack_id, color_idx) 严格升序：第 {} 项 ({},{}) 不大于前一项 ({},{})。",
                index + 1,
                bead.pack_id,
                bead.color_idx,
                previous.pack_id,
                previous.color_idx
            ));
        }
        palette.push(bead);
    }
    if k == 0 {
        // K = 0 ⟺ 全空格画布：矩阵隐式全空格，payload 必须是 0 字节。
        if codec == 1 {
            return Err(
                "BFP1 K=0 却用 codec=1（PackBits RLE）：K=0 没有 payload 可压缩，规范形式必须 codec=0（raw）。"
                    .to_string(),
            );
        }
        let rest = reader.rest().len();
        if rest != 0 {
            return Err(format!(
                "BFP1 payload 长度与 K / codec 不自洽：K=0 时 payload 必须为 0 字节，实际多出 {rest} 字节。"
            ));
        }
        return Ok(DecodedBfp {
            width,
            height,
            cells: vec![BeadId::EMPTY; total],
            background,
        });
    }
    let symbols: Vec<u16> = if codec == 0 {
        // raw：整个尾部就是 payload，长度必须恰好是 width*height 个符号。
        let symbol_bytes = symbol_size(wide);
        let expected = total.checked_mul(symbol_bytes).ok_or_else(|| {
            format!(
                "BFP1 payload 长度计算溢出：{total} 格 × {symbol_bytes} 字节/符号 超出 usize 范围。"
            )
        })?;
        let raw = reader.take(reader.rest().len(), "payload")?;
        if raw.len() != expected {
            return Err(format!(
                "BFP1 payload 长度与 K / codec 不自洽：raw 应为 {expected} 字节，实际 {} 字节。",
                raw.len()
            ));
        }
        if wide {
            raw.as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect()
        } else {
            raw.iter().map(|byte| u16::from(*byte)).collect()
        }
    } else {
        unpack_bits(&mut reader, wide, total)?
    };
    if symbols.len() != total {
        return Err(format!(
            "BFP1 解码格数不等于 width * height：解码 {} 格，应为 width*height={total} 格。",
            symbols.len()
        ));
    }
    let trailing = reader.rest().len();
    if trailing != 0 {
        return Err(format!("BFP1 尾部存在多余字节：{trailing} 字节。"));
    }
    let mut cells = Vec::new();
    for (position, symbol) in symbols.iter().enumerate() {
        cells.push(if *symbol == 0 {
            BeadId::EMPTY
        } else {
            palette
                .get(usize::from(*symbol) - 1)
                .copied()
                .ok_or_else(|| {
                    format!(
                        "BFP1 格子索引越界：{symbol} > used_color_count {k}（第 {} 格）。",
                        position + 1
                    )
                })?
        });
    }
    Ok(DecodedBfp {
        width,
        height,
        cells,
        background,
    })
}

/// Bounds-checked cursor over one input buffer: every field read is explicit
/// about what it needed, so a truncated file names the missing field instead
/// of ever reading past the end.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, count: usize, what: &str) -> Result<&'a [u8], String> {
        let rest = self.bytes.len() - self.at;
        if count > rest {
            return Err(format!(
                "BFP1 数据截断：读取{what}需要 {count} 字节，只剩 {rest} 字节。"
            ));
        }
        let taken = &self.bytes[self.at..self.at + count];
        self.at += count;
        Ok(taken)
    }

    fn take_u8(&mut self, what: &str) -> Result<u8, String> {
        Ok(self.take(1, what)?[0])
    }

    fn take_u16(&mut self, what: &str) -> Result<u16, String> {
        let bytes = self.take(2, what)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn rest(&self) -> &'a [u8] {
        &self.bytes[self.at..]
    }
}

/// One cell's stable identity is either 空格 [`BeadId::EMPTY`] `(0, 0)` or a
/// real bead with both halves allocated (`pack_id` `1..=65535`, `color_idx`
/// `1..=255`).
fn is_valid_bead(bead: BeadId) -> bool {
    bead == BeadId::EMPTY || (bead.pack_id != 0 && bead.color_idx != 0)
}

/// Serialize local indices in the payload symbol width (`wide = 0`: one byte
/// per symbol, `wide = 1`: two bytes little-endian).
fn serialize_symbols(symbols: &[u16], wide: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(symbols.len() * symbol_size(wide));
    for symbol in symbols {
        push_symbol(&mut out, *symbol, wide);
    }
    out
}

fn symbol_size(wide: bool) -> usize {
    if wide { 2 } else { 1 }
}

/// Write one `local_palette` / `background_color` entry: the compact form is
/// a single `color_idx` byte, otherwise `[pack_slot, color_idx]`.
fn write_bead_entry(out: &mut Vec<u8>, bead: BeadId, compact: bool, pack_ids: &[u16]) {
    if compact {
        out.push(bead.color_idx);
    } else {
        let slot = pack_ids
            .iter()
            .position(|pack_id| *pack_id == bead.pack_id)
            .expect("entry beads always belong to a listed pack") as u8;
        out.push(slot);
        out.push(bead.color_idx);
    }
}

/// Read one `local_palette` / `background_color` entry and restore its stable
/// identity: the `pack_slot` indexes `pack_ids`, so the file-local slot turns
/// back into the real `pack_id`.
fn read_bead_entry(
    reader: &mut Reader<'_>,
    compact: bool,
    pack_ids: &[u16],
    pack_count: u8,
) -> Result<BeadId, String> {
    let color_index = |reader: &mut Reader<'_>| -> Result<u8, String> {
        let color_idx = reader.take_u8("色表项")?;
        if color_idx == 0 {
            return Err("BFP1 color_idx 为保留值 0（0 保留给空格，不是色表颜色）。".to_string());
        }
        Ok(color_idx)
    };
    if compact {
        Ok(BeadId {
            pack_id: pack_ids.first().copied().unwrap_or(0),
            color_idx: color_index(reader)?,
        })
    } else {
        let slot = reader.take_u8("色表项")?;
        if slot & 0b1111_1000 != 0 {
            return Err(format!(
                "BFP1 pack_slot 高 5 位非零：0x{slot:02X}（pack_slot 只允许 0..=7）。"
            ));
        }
        let pack_id = *pack_ids
            .get(usize::from(slot))
            .ok_or_else(|| format!("BFP1 pack_slot 越界：{slot}（pack_count={pack_count}）。"))?;
        Ok(BeadId {
            pack_id,
            color_idx: color_index(reader)?,
        })
    }
}

fn push_symbol(out: &mut Vec<u8>, symbol: u16, wide: bool) {
    if wide {
        out.extend_from_slice(&symbol.to_le_bytes());
    } else {
        out.push(symbol as u8);
    }
}

/// PackBits RLE over local indices: a literal chunk (control `0..=127`, then
/// `n + 1` symbols verbatim) or a repeat chunk (control `128..=255`, then one
/// symbol repeated `257 - n` times).
///
/// The segmentation is deterministic: scan left to right, take a repeat chunk
/// whenever the run is long enough to be strictly smaller than the same run as
/// literals (`1 + symbol < run * symbol`, i.e. a run of 3 for 1-byte symbols
/// and a run of 2 for 2-byte symbols), capped at 129 repeats / 128 literals.
/// The encoder only keeps the stream when it is strictly smaller than raw, so
/// this choice can never bloat a file.
fn pack_bits(symbols: &[u16], wide: bool) -> Vec<u8> {
    let symbol_bytes = symbol_size(wide);
    let mut out = Vec::new();
    let mut literal: Vec<u16> = Vec::new();
    let mut at = 0;
    while at < symbols.len() {
        let symbol = symbols[at];
        let mut run = 1;
        while at + run < symbols.len() && symbols[at + run] == symbol && run < 129 {
            run += 1;
        }
        let repeat_wins = run >= 2 && 1 + symbol_bytes < run * symbol_bytes;
        if repeat_wins {
            if !literal.is_empty() {
                flush_literals(&mut out, &mut literal, wide);
            }
            out.push((257 - run) as u8);
            push_symbol(&mut out, symbol, wide);
            at += run;
        } else {
            literal.push(symbol);
            at += 1;
            if literal.len() == 128 {
                flush_literals(&mut out, &mut literal, wide);
            }
        }
    }
    flush_literals(&mut out, &mut literal, wide);
    out
}

fn flush_literals(out: &mut Vec<u8>, literal: &mut Vec<u16>, wide: bool) {
    if literal.is_empty() {
        return;
    }
    out.push((literal.len() - 1) as u8);
    for symbol in literal.drain(..) {
        push_symbol(out, symbol, wide);
    }
}

/// Expand one PackBits RLE payload into at most `total` local indices.
///
/// The stream is read chunk by chunk and stops as soon as `total` symbols are
/// out (anything beyond that is a cell-count violation the caller reports). A
/// control chunk that promises more bytes than the stream holds is its own
/// error: the control symbol ran the stream dry. A stream that simply ends at
/// a chunk boundary before `total` symbols is left to the caller's count
/// check.
fn unpack_bits(reader: &mut Reader<'_>, wide: bool, total: usize) -> Result<Vec<u16>, String> {
    // 不按 total 预分配：total 来自文件头，恶意头部不该先吃掉一大块内存。
    let mut symbols: Vec<u16> = Vec::new();
    while symbols.len() < total {
        if reader.rest().is_empty() {
            break;
        }
        let control = reader.take_u8("RLE 控制字节")?;
        if control <= 127 {
            let count = usize::from(control) + 1;
            for _ in 0..count {
                symbols.push(read_symbol(reader, wide, control)?);
            }
        } else {
            let count = 257 - usize::from(control);
            let symbol = read_symbol(reader, wide, control)?;
            symbols.extend(std::iter::repeat_n(symbol, count));
        }
        if symbols.len() > total {
            break;
        }
    }
    Ok(symbols)
}

fn read_symbol(reader: &mut Reader<'_>, wide: bool, control: u8) -> Result<u16, String> {
    let need = symbol_size(wide);
    let rest = reader.rest().len();
    if need > rest {
        return Err(format!(
            "BFP1 RLE 控制符把流读穿：控制字节 0x{control:02X} 还需要 {need} 字节符号，只剩 {rest} 字节。"
        ));
    }
    if wide {
        reader.take_u16("RLE 符号")
    } else {
        Ok(u16::from(reader.take_u8("RLE 符号")?))
    }
}

/// The 13-byte ASCII domain prefix of [`canvas_sha256`]: `BFP-CANON-V1\0`.
const CANVAS_HASH_PREFIX: &[u8; 13] = b"BFP-CANON-V1\0";

/// The background-independent `canvas_sha256` of one final bead matrix.
///
/// This is the single public entry every later hash consumer reuses (T80's
/// per-step `after_sha256`, T81's manifest, T82's replay cross-check): give it
/// the canvas size and the row-major cell sequence and it answers the 64
/// lowercase hex digits of
///
/// ```text
/// SHA-256( ASCII "BFP-CANON-V1\0" (13B)
///       || width  (u16 LE)
///       || height (u16 LE)
///       || for each cell in row-major order:
///            pack_id (u16 LE) || color_idx (u8) )
/// ```
///
/// 空格写 `0x0000`/`0x00`（即 [`BeadId::EMPTY`] 的两个字段），H2 白豆是
/// `(1, 185)`——两者哈希不同。`background_color`、`codec` 与 `pack_slot`
/// 都不进前像：同一格子矩阵只看 `(pack_id, color_idx)` 本身。
pub fn canvas_sha256(width: u16, height: u16, cells: &[BeadId]) -> Result<String, String> {
    let expected = usize::from(width) * usize::from(height);
    if cells.len() != expected {
        return Err(format!(
            "canvas_sha256 输入非法：格子数 {} 与 width*height={expected} 不符。",
            cells.len()
        ));
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(CANVAS_HASH_PREFIX);
    hasher.update(width.to_le_bytes());
    hasher.update(height.to_le_bytes());
    for cell in cells {
        hasher.update(cell.pack_id.to_le_bytes());
        hasher.update([cell.color_idx]);
    }
    let mut out = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #79 (T2)：`canvas_sha256` 对着手工推导的已知答案逐字钉死。
    ///
    /// 期望值的真源是格式契约的哈希公式（ASCII `BFP-CANON-V1\0` 13 字节 ||
    /// `width` u16 LE || `height` u16 LE || 行优先逐格 `pack_id` u16 LE +
    /// `color_idx` u8，空格为 `0x0000`/`0x00`）：先按公式手工推出前像字节
    /// 向量，再用独立实现（.NET 的 SHA-256，与 `sha2` crate 无关）算出字面
    /// 哈希钉在这里。三个向量分别钉住「全空格」「多格行优先 + 空格」「非零
    /// `pack_id`/`color_idx`（H2 雪白 = mard-221 序号 185）」。
    #[test]
    fn canvas_sha256_matches_hand_derived_known_answer_vectors() {
        // 1×1 全空格：前像 20 字节 = 42 46 50 2D 43 41 4E 4F 4E 2D 56 31 00
        // || 01 00 || 01 00 || 00 00 00
        assert_eq!(
            canvas_sha256(1, 1, &[BeadId::EMPTY]).unwrap(),
            "4498c62f8b7ee5d8c7d81a6398c97e153e81aba61d136a8c51e891c92c4cecba"
        );
        // 2×1「(1,5) 豆 + 空格」：行优先即 (1,5) 在前。
        assert_eq!(
            canvas_sha256(
                2,
                1,
                &[
                    BeadId {
                        pack_id: 1,
                        color_idx: 5
                    },
                    BeadId::EMPTY
                ]
            )
            .unwrap(),
            "e725f27339e61bbd5c3384dd5ba32c3ecfed02adc5eba54cc3dd31f2ebd56aaa"
        );
        // 1×1 H2 雪白豆 (1, 185)：空格与 H2 白豆是两件事，哈希也不同。
        assert_eq!(
            canvas_sha256(
                1,
                1,
                &[BeadId {
                    pack_id: 1,
                    color_idx: 185
                }]
            )
            .unwrap(),
            "43c3c505ce60fc9dfcc3f42935a01f2b1d7fe38c1975af3d90fbbb4c0b3aff89"
        );
    }

    /// #79 (T2)：2×1 两颗豆的 `.bfp` 字节按格式契约手工推导逐字钉死，并能
    /// 原样解码回逐格一致的矩阵。
    ///
    /// 手工推导（全部小端）：magic `BFP1` | `version=1` | `flags=0x04`
    /// （codec=raw、`compact_single_pack=1`）| `width=2` | `height=1` |
    /// `pack_count=1` | `pack_ids=[1]` | `K=2` | 局部色表两字节 `05 09`
    /// （单包紧凑 = 各 1 字节 `color_idx`）| payload 两格 `01 02`（行优先，
    /// 第 1 格取色表第 1 项、第 2 格取第 2 项）。色表按 `(pack_id,
    /// color_idx)` 升序：`(1,5)` 在 `(1,9)` 之前。RLE 侧 2 个符号的字面段
    /// 要 3 字节、不比 raw 的 2 字节小，所以 `codec=0`。
    #[test]
    fn a_two_bead_canvas_encodes_to_the_hand_derived_bytes_and_back() {
        let expected: [u8; 18] = [
            0x42, 0x46, 0x50, 0x31, // magic "BFP1"
            0x01, // version
            0x04, // flags: codec=0 (raw), compact_single_pack=1
            0x02, 0x00, // width = 2
            0x01, 0x00, // height = 1
            0x01, // pack_count = 1
            0x01, 0x00, // pack_ids[0] = 1
            0x02, // used_color_count K = 2
            0x05, 0x09, // local_palette: (1,5) → 05, (1,9) → 09
            0x01, 0x02, // payload: 两格取色表第 1、2 项
        ];
        let cells = [
            BeadId {
                pack_id: 1,
                color_idx: 5,
            },
            BeadId {
                pack_id: 1,
                color_idx: 9,
            },
        ];
        let bytes = encode_bfp(2, 1, &cells, None).unwrap();
        assert_eq!(bytes, expected, "2×1 两颗豆的 .bfp 字节");

        let decoded = decode_bfp(&expected).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.cells, cells);
        assert_eq!(decoded.background, None);
    }

    /// #79 (T2)：全空格画布是合法 `.bfp`，规范化特例逐字钉死——`K = 0`、
    /// payload 0 字节（不是每格一个 `0`）、无背景时 `pack_count = 1`、
    /// `pack_ids = [1]`，并且照样往返。
    #[test]
    fn an_all_empty_canvas_is_a_legal_bfp_with_zero_colors_and_no_payload() {
        // 手工推导（LE）：magic | version=1 | flags=0x04 | width=1 |
        // height=1 | pack_count=1 | pack_ids=[1] | K=0 | payload 空。
        let one: [u8; 14] = [
            0x42, 0x46, 0x50, 0x31, // magic "BFP1"
            0x01, // version
            0x04, // flags: codec=0, compact_single_pack=1
            0x01, 0x00, // width = 1
            0x01, 0x00, // height = 1
            0x01, // pack_count = 1（全空格且无背景的规范化特例）
            0x01, 0x00, // pack_ids[0] = 1
            0x00, // used_color_count K = 0
        ];
        assert_eq!(encode_bfp(1, 1, &[BeadId::EMPTY], None).unwrap(), one);
        let decoded = decode_bfp(&one).unwrap();
        assert_eq!(decoded.cells, vec![BeadId::EMPTY]);
        assert_eq!(decoded.background, None);

        // 3×2 全空格：payload 依旧 0 字节，文件总长与 1×1 相同。
        let mut six = one;
        six[6] = 0x03; // width = 3
        six[8] = 0x02; // height = 2
        let empty_six = [BeadId::EMPTY; 6];
        assert_eq!(encode_bfp(3, 2, &empty_six, None).unwrap(), six);
        let decoded = decode_bfp(&six).unwrap();
        assert_eq!(decoded.cells, empty_six);
    }

    /// #79 (T2)：连续色块走 PackBits RLE，控制字节按格式契约手工推导逐字
    /// 钉死（`0..=127` 后跟 n+1 个字面符号；`128..=255` 后跟 1 个符号重复
    /// `257-n` 次），并能原样解码回来。
    #[test]
    fn a_solid_run_of_one_bead_encodes_with_packbits_rle() {
        // 手工推导（LE）：4 格同色 → 符号 [1,1,1,1] → 重复段控制字节
        // n = 257-4 = 253（0xFD）+ 符号 0x01，共 2 字节 < raw 的 4 字节，
        // 所以 codec=1（PackBits RLE），flags=0x05。
        let expected: [u8; 17] = [
            0x42, 0x46, 0x50, 0x31, // magic "BFP1"
            0x01, // version
            0x05, // flags: codec=1 (PackBits RLE), compact_single_pack=1
            0x04, 0x00, // width = 4
            0x01, 0x00, // height = 1
            0x01, // pack_count = 1
            0x01, 0x00, // pack_ids[0] = 1
            0x01, // used_color_count K = 1
            0x07, // local_palette: (1,7) → 07
            0xFD, 0x01, // payload: 重复段，符号 1 共 4 次
        ];
        let bead = BeadId {
            pack_id: 1,
            color_idx: 7,
        };
        assert_eq!(encode_bfp(4, 1, &[bead; 4], None).unwrap(), expected);

        let decoded = decode_bfp(&expected).unwrap();
        assert_eq!((decoded.width, decoded.height), (4, 1));
        assert_eq!(decoded.cells, vec![bead; 4]);
    }

    /// #79 (T2)：RLE 仅在严格小于 raw 时采用，相等也回退 `codec = 0`；
    /// 棋盘格这类抖动矩阵永远走 raw。
    #[test]
    fn rle_falls_back_to_raw_when_it_is_not_strictly_smaller() {
        // 手工推导（LE）：符号 [1,1,1,2,3] → 重复段 2 字节 + 字面段 3 字节
        // = 5 字节，与 raw 的 5 字节相等 → 回退 raw，flags=0x04、payload 原样。
        let tie: [u8; 22] = [
            0x42, 0x46, 0x50, 0x31, // magic "BFP1"
            0x01, // version
            0x04, // flags: codec=0 (raw), compact_single_pack=1
            0x05, 0x00, // width = 5
            0x01, 0x00, // height = 1
            0x01, // pack_count = 1
            0x01, 0x00, // pack_ids[0] = 1
            0x03, // used_color_count K = 3
            0x01, 0x02, 0x03, // local_palette: (1,1) (1,2) (1,3)
            0x01, 0x01, 0x01, 0x02, 0x03, // payload: raw 原样 5 个符号
        ];
        let beads = [
            BeadId {
                pack_id: 1,
                color_idx: 1,
            },
            BeadId {
                pack_id: 1,
                color_idx: 1,
            },
            BeadId {
                pack_id: 1,
                color_idx: 1,
            },
            BeadId {
                pack_id: 1,
                color_idx: 2,
            },
            BeadId {
                pack_id: 1,
                color_idx: 3,
            },
        ];
        assert_eq!(encode_bfp(5, 1, &beads, None).unwrap(), tie);
        assert_eq!(decode_bfp(&tie).unwrap().cells, beads);

        // 2×2 棋盘格：符号 [1,2,2,1] 无长重复段，RLE 反而更大 → raw。
        let checker = [
            BeadId {
                pack_id: 1,
                color_idx: 1,
            },
            BeadId {
                pack_id: 1,
                color_idx: 2,
            },
            BeadId {
                pack_id: 1,
                color_idx: 2,
            },
            BeadId {
                pack_id: 1,
                color_idx: 1,
            },
        ];
        let bytes = encode_bfp(2, 2, &checker, None).unwrap();
        assert_eq!(
            bytes[5] & FLAG_CODEC,
            0,
            "棋盘格必须回退 raw：{:02X?}",
            bytes
        );
        assert_eq!(decode_bfp(&bytes).unwrap().cells, checker);
    }

    /// #79 (T2)：模拟 `2..=8` 个色卡包与 `K > 255` 的宽索引都能往返；`K` 恰
    /// 好 255 时必须仍是窄索引（`wide_cell_index = 0`）。
    #[test]
    fn encoding_round_trips_multi_pack_canvases_and_wide_cell_indices() {
        // 2..=8 个色包：每格一个不同包的豆，pack_ids 由矩阵派生。
        for packs in 2..=8u16 {
            let cells: Vec<BeadId> = (1..=packs)
                .map(|pack_id| BeadId {
                    pack_id,
                    color_idx: pack_id as u8,
                })
                .collect();
            let bytes = encode_bfp(packs, 1, &cells, None).unwrap();
            let decoded = decode_bfp(&bytes).unwrap();
            assert_eq!(decoded.cells, cells, "{packs} 个色卡包");
        }

        // K = 255：窄索引（wide_cell_index = 0）。
        let narrow: Vec<BeadId> = (1..=255u8)
            .map(|color_idx| BeadId {
                pack_id: 1,
                color_idx,
            })
            .collect();
        let bytes = encode_bfp(255, 1, &narrow, None).unwrap();
        assert_eq!(bytes[5] & FLAG_WIDE_CELL_INDEX, 0, "K=255 必须窄索引");
        assert_eq!(decode_bfp(&bytes).unwrap().cells, narrow);

        // K = 256：宽索引（wide_cell_index = 1、used_color_count 与格子索引
        // 均为 u16 LE），照样往返。
        let mut wide = narrow.clone();
        wide.push(BeadId {
            pack_id: 2,
            color_idx: 1,
        });
        let bytes = encode_bfp(256, 1, &wide, None).unwrap();
        assert_eq!(
            bytes[5] & FLAG_WIDE_CELL_INDEX,
            FLAG_WIDE_CELL_INDEX,
            "K=256 必须宽索引：{:02X?}",
            &bytes[..16]
        );
        assert_eq!(decode_bfp(&bytes).unwrap().cells, wide);
    }

    /// #79 (T2)：`has_background = 1` 完整支持背景色——含背景色被前景完全
    /// 覆盖的场景（背景不进 `local_palette`，但其色卡包仍须出现在
    /// `pack_ids`）。这是 #53 / ADR-0002（画布不记忆背景色）与跨仓契约的
    /// 衔接点：画布导出路径将来由 T81 固定 `has_background = 0`，本测试只钉
    /// 编解码能力本身可往返、可保留背景色。
    #[test]
    fn a_background_color_round_trips_and_stays_out_of_the_local_palette() {
        // 手工推导（LE）：1 格 (1,5)，背景色 (2,7) 且被前景完全覆盖——
        // `pack_ids = [1, 2]`（背景色的包 2 只因背景色出现）、`K=1`（色表
        // 只有格子的颜色）、背景色项 `[pack_slot=1, color_idx=7]` 排在
        // `used_color_count` 之前。flags=0x10（has_background，两包故不紧
        // 凑，1 色故不宽索引，1 格 raw 故不 RLE）。
        let expected: [u8; 21] = [
            0x42, 0x46, 0x50, 0x31, // magic "BFP1"
            0x01, // version
            0x10, // flags: has_background=1
            0x01, 0x00, // width = 1
            0x01, 0x00, // height = 1
            0x02, // pack_count = 2
            0x01, 0x00, // pack_ids[0] = 1（格子的包）
            0x02, 0x00, // pack_ids[1] = 2（背景色的包）
            0x01, 0x07, // background_color = (2,7)：pack_slot 1 → pack_ids[1]
            0x01, // used_color_count K = 1（背景色不进色表）
            0x00, 0x05, // local_palette: pack_slot 0 → (1,5)
            0x01, // payload: 1 格取色表第 1 项
        ];
        let cell = BeadId {
            pack_id: 1,
            color_idx: 5,
        };
        let background = BeadId {
            pack_id: 2,
            color_idx: 7,
        };
        assert_eq!(
            encode_bfp(1, 1, &[cell], Some(background)).unwrap(),
            expected,
            "背景色被覆盖的 .bfp 字节"
        );

        let decoded = decode_bfp(&expected).unwrap();
        assert_eq!(decoded.cells, vec![cell]);
        assert_eq!(decoded.background, Some(background));
        assert!(
            !decoded.cells.contains(&background),
            "背景色被前景完全覆盖：不在格子里，只在头部"
        );
        // 解码 → 再编码：规范化字节原样稳定。
        assert_eq!(
            encode_bfp(
                decoded.width,
                decoded.height,
                &decoded.cells,
                decoded.background
            )
            .unwrap(),
            expected
        );
    }

    /// #79 (T2)：规范化确定性——同一最终矩阵不管绘制顺序、色卡包的出现顺序
    /// 如何，编码出的字节逐字节相同；重复编码结果稳定。
    #[test]
    fn the_same_final_matrix_always_encodes_to_identical_canonical_bytes() {
        // 手工推导（LE）：2×1 的 (3,2) 与 (1,4)——输入里色包 3 先于色包 1
        // 出现，但 `pack_ids` 与 `local_palette` 一律按 (pack_id, color_idx)
        // 严格升序：pack_ids=[1,3]，色表 [(1,4) → 项 1, (3,2) → 项 2]。
        let expected: [u8; 22] = [
            0x42, 0x46, 0x50, 0x31, // magic "BFP1"
            0x01, // version
            0x00, // flags: codec=0 (raw)，两包故不紧凑
            0x02, 0x00, // width = 2
            0x01, 0x00, // height = 1
            0x02, // pack_count = 2
            0x01, 0x00, // pack_ids[0] = 1
            0x03, 0x00, // pack_ids[1] = 3
            0x02, // used_color_count K = 2
            0x00, 0x04, // local_palette[1] = (1,4)：pack_slot 0
            0x01, 0x02, // local_palette[2] = (3,2)：pack_slot 1
            0x02, 0x01, // payload: 第 1 格 (3,2) → 项 2、第 2 格 (1,4) → 项 1
        ];
        let first = BeadId {
            pack_id: 3,
            color_idx: 2,
        };
        let second = BeadId {
            pack_id: 1,
            color_idx: 4,
        };
        assert_eq!(encode_bfp(2, 1, &[first, second], None).unwrap(), expected);

        // 不同绘制顺序落到同一最终矩阵 → 字节逐字节相同。
        let mut painted = vec![BeadId::EMPTY; 2];
        painted[0] = first;
        painted[1] = second;
        let mut painted_other_order = vec![BeadId::EMPTY; 2];
        painted_other_order[1] = second;
        painted_other_order[0] = first;
        assert_eq!(
            encode_bfp(2, 1, &painted, None).unwrap(),
            encode_bfp(2, 1, &painted_other_order, None).unwrap()
        );

        // 重复编码结果稳定。
        assert_eq!(
            encode_bfp(2, 1, &[first, second], None).unwrap(),
            encode_bfp(2, 1, &[first, second], None).unwrap()
        );
    }

    /// #79 (T2)：严格拒绝矩阵·文件头一侧——每一项违规都返回点名原因的明确
    /// 错误，不 panic、不越界读、不静默纠正、不做部分解码。
    #[test]
    fn decode_rejects_a_broken_header_with_its_own_reason() {
        // 1×1 全空格基础向量（14 字节，见上文手工推导）。
        let base: [u8; 14] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x00,
        ];
        let mut cases: Vec<(Vec<u8>, &str)> = Vec::new();

        let mut broken = base.to_vec();
        broken[0] = 0x41;
        cases.push((broken, "magic 非法"));
        let mut broken = base.to_vec();
        broken[4] = 2;
        cases.push((broken, "version 非法"));
        for bit in [0x20u8, 0x40, 0x80] {
            let mut broken = base.to_vec();
            broken[5] = bit;
            cases.push((broken, "flags 保留位非零"));
        }
        for codec in [0x02u8, 0x03] {
            let mut broken = base.to_vec();
            broken[5] = codec;
            cases.push((broken, "codec 保留值"));
        }
        let mut broken = base.to_vec();
        broken[6] = 0;
        cases.push((broken, "尺寸非法"));
        let mut broken = base.to_vec();
        broken[8] = 0;
        cases.push((broken, "尺寸非法"));
        for count in [0u8, 9] {
            let mut broken = base.to_vec();
            broken[10] = count;
            cases.push((broken, "pack_count 非法"));
        }
        // compact_single_pack=1 配多包（pack_count=2，两个 pack_id 齐全）。
        let mut broken = base[..11].to_vec();
        broken[10] = 2;
        broken.extend([0x01, 0x00, 0x02, 0x00]);
        cases.push((broken, "compact_single_pack=1"));
        // pack_ids 含保留值 0。
        let mut broken = base.to_vec();
        broken[11] = 0;
        broken[12] = 0;
        cases.push((broken, "pack_ids 含保留值 0"));
        // pack_ids 重复 / 未严格升序（两包故不紧凑）。
        let mut broken = base[..11].to_vec();
        broken[5] = 0x00;
        broken[10] = 2;
        broken.extend([0x01, 0x00, 0x01, 0x00]);
        cases.push((broken, "pack_ids 含重复"));
        let mut broken = base[..11].to_vec();
        broken[5] = 0x00;
        broken[10] = 2;
        broken.extend([0x02, 0x00, 0x01, 0x00]);
        cases.push((broken, "pack_ids 未严格升序"));

        for (bytes, reason) in cases {
            let err = decode_bfp(&bytes).unwrap_err();
            assert!(
                err.contains(reason),
                "{reason} 缺失于：{err}（字节 {:02X?}）",
                bytes
            );
        }
        assert!(decode_bfp(&base).is_ok(), "基础向量本身必须可解码");
    }

    /// #79 (T2)：严格拒绝矩阵·色表项一侧——`background_color` 与
    /// `local_palette` 共用同一套项格式，违规各自点名原因。
    #[test]
    fn decode_rejects_broken_palette_and_background_entries_with_its_own_reason() {
        // 21 字节背景色基础向量（手工推导见上文）：布局偏移 15-16 是背景色项
        // [pack_slot=1, color_idx=7]，18-19 是色表项 [pack_slot=0, color_idx=5]。
        let base: [u8; 21] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x10, 0x01, 0x00, 0x01, 0x00, 0x02, 0x01, 0x00, 0x02,
            0x00, 0x01, 0x07, 0x01, 0x00, 0x05, 0x01,
        ];
        let mut cases: Vec<(Vec<u8>, &str)> = Vec::new();

        // 背景色项：pack_slot 越界 / 高 5 位非零 / color_idx 为 0。
        let mut broken = base.to_vec();
        broken[15] = 0x03;
        cases.push((broken, "pack_slot 越界"));
        let mut broken = base.to_vec();
        broken[15] = 0x20;
        cases.push((broken, "pack_slot 高 5 位非零"));
        let mut broken = base.to_vec();
        broken[16] = 0x00;
        cases.push((broken, "color_idx 为保留值 0"));
        // 色表项：同样三项。
        let mut broken = base.to_vec();
        broken[18] = 0x05;
        cases.push((broken, "pack_slot 越界"));
        let mut broken = base.to_vec();
        broken[18] = 0x40;
        cases.push((broken, "pack_slot 高 5 位非零"));
        let mut broken = base.to_vec();
        broken[19] = 0x00;
        cases.push((broken, "color_idx 为保留值 0"));

        // local_palette 必须按 (pack_id, color_idx) 严格升序：重复、逆序（同
        // 包反色序）与跨包逆序都被拒。
        for entries in [
            [0x00, 0x05, 0x00, 0x05], // (1,5) 重复
            [0x00, 0x05, 0x00, 0x04], // (1,5) → (1,4) 同包逆序
            [0x01, 0x01, 0x00, 0x02], // (2,1) → (1,2) 跨包逆序
        ] {
            let mut unordered: Vec<u8> = base[..15].to_vec();
            unordered[5] = 0x00; // 无背景
            unordered[6] = 0x02; // width = 2
            unordered.push(0x02); // K = 2
            unordered.extend(entries);
            unordered.extend([0x01, 0x02]); // payload 2 格
            cases.push((
                unordered,
                "local_palette 未按 (pack_id, color_idx) 严格升序",
            ));
        }

        for (bytes, reason) in cases {
            let err = decode_bfp(&bytes).unwrap_err();
            assert!(
                err.contains(reason),
                "{reason} 缺失于：{err}（字节 {:02X?}）",
                bytes
            );
        }
        assert!(decode_bfp(&base).is_ok(), "基础向量本身必须可解码");
    }

    /// #79 (T2)：严格拒绝矩阵·payload 与流一侧——格子索引越界、RLE 读穿、
    /// 格数不等于 `width * height`、尾部多余字节、长度不自洽、数据截断与
    /// `used_color_count` 超限，每项点名原因。
    #[test]
    fn decode_rejects_a_broken_payload_or_stream_with_its_own_reason() {
        // 2×1 两颗豆的 raw 基础向量（18 字节）与 4×1 RLE 基础向量（17 字节）。
        let raw_base: [u8; 18] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x02,
            0x05, 0x09, 0x01, 0x02,
        ];
        let rle_base: [u8; 17] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x05, 0x04, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01,
            0x07, 0xFD, 0x01,
        ];
        let mut cases: Vec<(Vec<u8>, &str)> = Vec::new();

        // 格子索引 > K（第 2 格取色表第 3 项，K 只有 2）。
        let mut broken = raw_base.to_vec();
        broken[17] = 0x03;
        cases.push((broken, "格子索引越界"));
        // RLE 控制符把流读穿：0xFD 承诺 1 个符号却没了，字面段同理。
        let broken = rle_base[..16].to_vec();
        cases.push((broken, "RLE 控制符把流读穿"));
        let mut broken = rle_base[..15].to_vec();
        broken.extend([0x05, 0x01, 0x01]); // 字面段要 6 个符号，只给 2 个
        cases.push((broken, "RLE 控制符把流读穿"));
        // 解码格数不等于 width*height：展开不足（width=5 只解出 4 格）与溢出
        // （重复段 129 次 > 4 格）。
        let mut broken = rle_base.to_vec();
        broken[6] = 0x05;
        cases.push((broken, "解码格数不等于 width * height"));
        let mut broken = rle_base.to_vec();
        broken[15] = 0x80; // 257-128 = 129 次重复
        cases.push((broken, "解码格数不等于 width * height"));
        // 尾部多余字节：RLE 恰好展开 4 格后再多 1 字节。
        let mut broken = rle_base.to_vec();
        broken.push(0x00);
        cases.push((broken, "尾部存在多余字节"));
        // payload 长度与 K / codec 不自洽：raw 多 1 字节、raw 少 1 字节、
        // K=0 却有 payload。
        let mut broken = raw_base.to_vec();
        broken.push(0x00);
        cases.push((broken, "payload 长度与 K / codec 不自洽"));
        let broken = raw_base[..17].to_vec();
        cases.push((broken, "payload 长度与 K / codec 不自洽"));
        let mut broken: Vec<u8> = raw_base[..14].to_vec();
        broken[5] = 0x04;
        broken[6] = 0x01;
        broken[10] = 0x01;
        broken.splice(11..14, [0x01, 0x00, 0x00]);
        broken.push(0x00);
        cases.push((broken, "payload 长度与 K / codec 不自洽"));
        // 数据截断：头部读到一半。
        cases.push((raw_base[..10].to_vec(), "数据截断"));
        // used_color_count 超出上限：宽索引 K=2041 > 2040。
        let mut broken: Vec<u8> = raw_base[..13].to_vec();
        broken[5] = 0x08; // wide_cell_index=1
        broken[6] = 0x01;
        broken[10] = 0x01;
        broken.splice(11..13, [0x01, 0x00]);
        broken.extend([0xF9, 0x07]); // K = 2041（0x07F9）> 2040
        cases.push((broken, "used_color_count 超出上限"));

        for (bytes, reason) in cases {
            let err = decode_bfp(&bytes).unwrap_err();
            assert!(
                err.contains(reason),
                "{reason} 缺失于：{err}（字节 {:02X?}）",
                bytes
            );
        }
        assert!(decode_bfp(&raw_base).is_ok(), "raw 基础向量必须可解码");
        assert!(decode_bfp(&rle_base).is_ok(), "RLE 基础向量必须可解码");
    }

    /// #79 (T2)：编码侧同样严格——非法尺寸、格子数不符、非法豆子标识、非法
    /// 背景色与超过 8 个色卡包都返回点名原因的错误，绝不产出畸形字节。
    #[test]
    fn encode_rejects_illegal_matrices_with_its_own_reason() {
        let bead = BeadId {
            pack_id: 1,
            color_idx: 5,
        };
        let cases = vec![
            (0, 1, vec![], None, "尺寸非法"),
            (1, 0, vec![], None, "尺寸非法"),
            (1, 1, vec![], None, "格子数"),
            (2, 1, vec![bead], None, "格子数"),
            // 空格是 (0,0)：两个分量一个 0 一个非 0 的标识都非法。
            (
                1,
                1,
                vec![BeadId {
                    pack_id: 0,
                    color_idx: 5,
                }],
                None,
                "豆子标识",
            ),
            (
                1,
                1,
                vec![BeadId {
                    pack_id: 9,
                    color_idx: 0,
                }],
                None,
                "豆子标识",
            ),
            (1, 1, vec![BeadId::EMPTY], Some(BeadId::EMPTY), "背景色非法"),
            (
                1,
                1,
                vec![BeadId::EMPTY],
                Some(BeadId {
                    pack_id: 0,
                    color_idx: 3,
                }),
                "豆子标识",
            ),
        ];
        for (width, height, cells, background, reason) in cases {
            let err = match encode_bfp(width, height, &cells, background) {
                Ok(bytes) => panic!("应当拒绝却编码出 {bytes:02X?}"),
                Err(err) => err,
            };
            assert!(err.contains(reason), "{reason} 缺失于：{err}");
        }

        // 9 个色卡包超出单张图纸上限 8。
        let nine_packs: Vec<BeadId> = (1..=9u16)
            .map(|pack_id| BeadId {
                pack_id,
                color_idx: 1,
            })
            .collect();
        let err = encode_bfp(9, 1, &nine_packs, None).unwrap_err();
        assert!(err.contains("8 个色卡包"), "{err}");
    }

    /// #79 (T2)：验收矩阵里的画布形状逐格往返一致——全空格、单色铺满、
    /// `128×128` 满画布（含棋盘格抖动与连续色块）。
    #[test]
    fn round_trips_cover_empty_single_color_and_full_128_canvases() {
        let single = BeadId {
            pack_id: 1,
            color_idx: 185,
        };
        let other = BeadId {
            pack_id: 1,
            color_idx: 7,
        };

        let empty: Vec<BeadId> = vec![BeadId::EMPTY; 128 * 128];
        let filled: Vec<BeadId> = vec![single; 128 * 128];
        // 128×128 满画布：连续色块（上半同一色 → RLE）+ 棋盘格（下半抖动）。
        let mut mixed: Vec<BeadId> = vec![single; 128 * 128];
        for y in 64..128 {
            for x in 0..128 {
                mixed[y * 128 + x] = if (x + y) % 2 == 0 { single } else { other };
            }
        }
        let checker: Vec<BeadId> = (0..128 * 128)
            .map(|index| {
                let (x, y) = (index % 128, index / 128);
                if (x + y) % 2 == 0 { single } else { other }
            })
            .collect();

        for (name, cells) in [
            ("全空格 128×128", empty),
            ("单色铺满 128×128", filled),
            ("连续色块 + 棋盘格 128×128", mixed),
            ("棋盘格 128×128", checker),
        ] {
            let bytes = encode_bfp(128, 128, &cells, None).unwrap();
            let decoded = decode_bfp(&bytes).unwrap();
            assert_eq!(decoded.cells, cells, "{name}：解码矩阵必须与编码前逐格一致");
        }
    }

    /// #79 (T2)：`canvas_sha256` 只看最终格子矩阵——同一矩阵配不同的
    /// `background_color`、`codec` 或 `pack_slot` 下标得到完全相同的哈希，
    /// 而空格与 H2 白豆得到不同哈希；输出恒为 64 位小写十六进制。
    #[test]
    fn canvas_sha256_ignores_background_codec_and_pack_slot_differences() {
        let hash_of = |bytes: &[u8]| {
            let decoded = decode_bfp(bytes).unwrap();
            canvas_sha256(decoded.width, decoded.height, &decoded.cells).unwrap()
        };

        // 背景差异：无背景、两个不同背景色、背景即前景色（被完全覆盖）→ 同哈希。
        let cell = BeadId {
            pack_id: 1,
            color_idx: 5,
        };
        let hashes: Vec<String> = [
            None,
            Some(BeadId {
                pack_id: 2,
                color_idx: 7,
            }),
            Some(BeadId {
                pack_id: 2,
                color_idx: 9,
            }),
            Some(cell),
        ]
        .into_iter()
        .map(|background| hash_of(&encode_bfp(1, 1, &[cell], background).unwrap()))
        .collect();
        assert!(
            hashes.windows(2).all(|pair| pair[0] == pair[1]),
            "{hashes:?}"
        );

        // codec 差异：同一 4×1 同色矩阵，RLE 文件（FD 01）与 raw 文件 → 同哈希。
        let rle: [u8; 17] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x05, 0x04, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01,
            0x07, 0xFD, 0x01,
        ];
        let raw: [u8; 19] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x04, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01,
            0x07, 0x01, 0x01, 0x01, 0x01,
        ];
        assert_eq!(hash_of(&rle), hash_of(&raw), "codec 不进 canvas_sha256");

        // pack_slot 差异：pack_ids 中插入未使用的色包 2，色表项的 pack_slot
        // 平移（1 → 2），矩阵完全相同 → 同哈希。
        let slots_shifted: ([u8; 22], [u8; 24]) = (
            [
                0x42, 0x46, 0x50, 0x31, 0x01, 0x00, 0x02, 0x00, 0x01, 0x00, 0x02, 0x01, 0x00, 0x03,
                0x00, 0x02, 0x00, 0x05, 0x01, 0x02, 0x01, 0x02,
            ],
            [
                0x42, 0x46, 0x50, 0x31, 0x01, 0x00, 0x02, 0x00, 0x01, 0x00, 0x03, 0x01, 0x00, 0x02,
                0x00, 0x03, 0x00, 0x02, 0x00, 0x05, 0x02, 0x02, 0x01, 0x02,
            ],
        );
        assert_eq!(
            hash_of(&slots_shifted.0),
            hash_of(&slots_shifted.1),
            "pack_slot 不进 canvas_sha256"
        );

        // 空格与 H2 白豆是两件事：哈希不同；输出恒为 64 位小写十六进制。
        let empty_hash = canvas_sha256(1, 1, &[BeadId::EMPTY]).unwrap();
        let white_hash = canvas_sha256(
            1,
            1,
            &[BeadId {
                pack_id: 1,
                color_idx: 185,
            }],
        )
        .unwrap();
        assert_ne!(empty_hash, white_hash);
        for hash in [&empty_hash, &white_hash, &hashes[0]] {
            assert_eq!(hash.len(), 64, "{hash}");
            assert!(
                hash.chars()
                    .all(|digit| digit.is_ascii_digit() || ('a'..='f').contains(&digit)),
                "{hash} 必须是小写十六进制"
            );
        }
    }

    /// #79 (T2)：解码绝不 panic、绝不越界读——任意截断、任意伪随机字节都
    /// 只能得到矩阵或点名原因的错误。
    #[test]
    fn decoding_never_panics_on_arbitrary_or_truncated_bytes() {
        let vectors: [&[u8]; 5] = [
            &[
                0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x00,
            ],
            &[
                0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x02,
                0x05, 0x09, 0x01, 0x02,
            ],
            &[
                0x42, 0x46, 0x50, 0x31, 0x01, 0x05, 0x04, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01,
                0x07, 0xFD, 0x01,
            ],
            &[
                0x42, 0x46, 0x50, 0x31, 0x01, 0x10, 0x01, 0x00, 0x01, 0x00, 0x02, 0x01, 0x00, 0x02,
                0x00, 0x01, 0x07, 0x01, 0x00, 0x05, 0x01,
            ],
            &[
                0x42, 0x46, 0x50, 0x31, 0x01, 0x00, 0x02, 0x00, 0x01, 0x00, 0x02, 0x01, 0x00, 0x03,
                0x00, 0x02, 0x00, 0x05, 0x01, 0x02, 0x01, 0x02,
            ],
        ];
        for vector in vectors {
            for end in 0..=vector.len() {
                let _ = decode_bfp(&vector[..end]);
            }
            // 单字节扰动（0x00 / 0xFF 翻转）也只允许 Ok 或 Err。
            for at in 0..vector.len() {
                for flip in [0x00, 0xFF] {
                    let mut broken = vector.to_vec();
                    broken[at] = flip;
                    let _ = decode_bfp(&broken);
                }
            }
        }
        // 固定种子 LCG 的伪随机字节（可复现）。
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for length in 0..=64usize {
            for _ in 0..32 {
                let bytes: Vec<u8> = (0..length)
                    .map(|_| {
                        state = state
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        (state >> 33) as u8
                    })
                    .collect();
                let _ = decode_bfp(&bytes);
            }
        }
    }

    /// #78/#79 回归：`pack_slot` 只允许 `0..=7`，高 5 位（bits 3..=7）必须全零
    /// —— `0x08` / `0x10` 这类「低 3 位看着像合法 slot」的高位脏位不能被当成
    /// 合法下标再落到「pack_slot 越界」那条错误上，必须点名高 5 位非零。
    #[test]
    fn decode_rejects_pack_slots_with_any_of_the_high_five_bits_set() {
        // 21 字节背景色向量（布局见下文手工推导）：偏移 15 是背景色项的
        // pack_slot，偏移 18 是 local_palette 首项的 pack_slot。
        let base: [u8; 21] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x10, 0x01, 0x00, 0x01, 0x00, 0x02, 0x01, 0x00, 0x02,
            0x00, 0x01, 0x07, 0x01, 0x00, 0x05, 0x01,
        ];
        assert!(decode_bfp(&base).is_ok(), "基础向量本身必须可解码");
        for slot in [0x08u8, 0x10, 0x18, 0x20, 0x80, 0xF8] {
            for at in [15usize, 18] {
                let mut broken = base.to_vec();
                broken[at] = slot;
                let err = decode_bfp(&broken).unwrap_err();
                assert!(
                    err.contains("pack_slot 高 5 位非零"),
                    "slot=0x{slot:02X}（偏移 {at}）必须点名高 5 位非零：{err}"
                );
                assert!(
                    !err.contains("pack_slot 越界"),
                    "slot=0x{slot:02X}（偏移 {at}）不能被当成越界的合法下标：{err}"
                );
            }
        }
    }

    /// #78/#79：解码侧同样只接受规范化形式 —— `wide_cell_index = 1` 却
    /// `K ≤ 255`（规范形式要求窄索引）与 `K = 0` 却 `codec = 1`（没有 payload
    /// 可 RLE）都是被编码器排除、只可能来自手工伪造的非规范组合。
    #[test]
    fn decode_rejects_non_canonical_flag_and_payload_combinations() {
        // 1×1、wide_cell_index=1（flags 0x08，非紧凑）却只有 K=1 个颜色：宽索引
        // 只允许 K > 255。
        let wide_but_narrow_k: [u8; 19] = [
            0x42, 0x46, 0x50, 0x31, // magic "BFP1"
            0x01, // version
            0x08, // flags: wide_cell_index=1、codec=0、非紧凑
            0x01, 0x00, // width = 1
            0x01, 0x00, // height = 1
            0x01, // pack_count = 1
            0x01, 0x00, // pack_ids[0] = 1
            0x01, 0x00, // used_color_count（u16）= 1
            0x00, 0x05, // local_palette[0] = 项格式 [pack_slot=0, color_idx=5]
            0x01, 0x00, // payload：1 个宽符号（取色表第 1 项）
        ];
        let err = decode_bfp(&wide_but_narrow_k).unwrap_err();
        assert!(err.contains("wide_cell_index"), "{err}");
        assert!(err.contains("255"), "{err}");

        // 1×1 全空格头部（14 字节）但 codec=1（flags 0x05：紧凑 + RLE）：K=0
        // 没有 payload 可压，编码器绝不会产出这种组合。
        let mut k_zero_rle: [u8; 14] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x00,
        ];
        assert!(decode_bfp(&k_zero_rle).is_ok(), "codec=0 的同一向量合法");
        k_zero_rle[5] = 0x05;
        let err = decode_bfp(&k_zero_rle).unwrap_err();
        assert!(err.contains("K=0"), "{err}");
        assert!(err.contains("codec=1"), "{err}");
    }

    /// #78/#79：解码上限 —— 14 字节的 65535×65535 头部若照 `width*height`
    /// 分配格子向量，`K = 0` 早退路径要吃掉约 17 GiB。上限必须在任何分配之前
    /// 拒绝，K = 0 与带 payload 的两条路径都一样。
    #[test]
    fn decode_rejects_absurd_dimensions_before_allocating_any_cells() {
        // 全空格头部：magic | version | flags=0x04 | width=65535 | height=65535
        // | pack_count=1 | pack_ids=[1] | K=0。
        let huge: [u8; 14] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0x01, 0x00, 0x00,
        ];
        let err = decode_bfp(&huge).unwrap_err();
        assert!(err.contains("解码上限"), "{err}");
        assert!(err.contains(&MAX_DECODE_CELLS.to_string()), "{err}");

        // RLE payload 路径：同一超大头部 + K=1 的紧凑色表项 + 一个重复段
        // 控制字节，仍未分配任何格子向量就报同一个上限错误。
        let mut huge_rle = huge.to_vec();
        huge_rle[13] = 0x01; // K = 1
        huge_rle.extend([0x05, 0xFF, 0x01]); // 色表项 (1,5) + 重复 1 次
        let err = decode_bfp(&huge_rle).unwrap_err();
        assert!(err.contains("解码上限"), "{err}");

        // raw payload 路径：K=1 + 1 字节 payload 也一样。
        let mut huge_raw = huge.to_vec();
        huge_raw[5] = 0x04; // codec=0
        huge_raw[13] = 0x01;
        huge_raw.extend([0x05, 0x01]);
        let err = decode_bfp(&huge_raw).unwrap_err();
        assert!(err.contains("解码上限"), "{err}");

        // 上限之内（4 Mi 格 = 2048×2048）仍然合法：全空格画布可解码。
        let wide_header: [u8; 14] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00,
        ];
        let decoded = decode_bfp(&wide_header).expect("2048×2048 = 4 Mi 格恰好在上限内");
        assert_eq!(decoded.cells.len(), 2048 * 2048);
    }

    /// #79 (T2)：标志位与长度的规范化规则——单包必 `compact_single_pack = 1`、
    /// 多包必为 0；`K ≤ 255` 必 `wide_cell_index = 0`（`K > 255` 才开）；全空格
    /// `K = 0` 且 payload 0 字节。
    #[test]
    fn flags_and_lengths_follow_the_canonical_rules() {
        // 单包 1..=255 色：必紧凑、必窄索引。
        for colors in [1usize, 2, 30, 255] {
            let cells: Vec<BeadId> = (0..colors)
                .map(|index| BeadId {
                    pack_id: 1,
                    color_idx: index as u8 + 1,
                })
                .collect();
            let bytes = encode_bfp(colors as u16, 1, &cells, None).unwrap();
            assert_eq!(
                bytes[5] & FLAG_COMPACT_SINGLE_PACK,
                FLAG_COMPACT_SINGLE_PACK,
                "单包必紧凑（{colors} 色）：{:02X?}",
                &bytes[..16]
            );
            assert_eq!(
                bytes[5] & FLAG_WIDE_CELL_INDEX,
                0,
                "K ≤ 255 必窄索引（{colors} 色）"
            );
        }
        // 多包：必不紧凑。
        let two_packs = [
            BeadId {
                pack_id: 1,
                color_idx: 1,
            },
            BeadId {
                pack_id: 2,
                color_idx: 1,
            },
        ];
        let bytes = encode_bfp(2, 1, &two_packs, None).unwrap();
        assert_eq!(bytes[5] & FLAG_COMPACT_SINGLE_PACK, 0, "多包不得紧凑");

        // 全空格：K = 0、payload 0 字节（整个文件恰是 14 字节的头部）。
        let empty = vec![BeadId::EMPTY; 7 * 9];
        let bytes = encode_bfp(7, 9, &empty, None).unwrap();
        assert_eq!(
            bytes.len(),
            14,
            "K=0 的 payload 必须是 0 字节：{bytes:02X?}"
        );
        assert_eq!(bytes[13], 0x00, "K=0：{bytes:02X?}");
    }
}
