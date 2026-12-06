//! `BFP1` (`.bfp`) 编解码与 `canvas_sha256`：纯函数边界。
//!
//! 这里只做「最终豆子矩阵 ↔ `.bfp` 字节」与「最终豆子矩阵 →
//! `canvas_sha256`」两件纯计算，不碰文件 I/O、不接 `save_image`、不压缩。
//! 格子矩阵用稳定标识 [`BeadId`]（`(pack_id, color_idx)`，`(0, 0)`
//! 保留给空格）表达；文件内的 `pack_slot` 只是局部下标，编码时按规范化
//! 规则生成、解码时还原回 `pack_id`。

use crate::palette::{BeadId, hex_digest};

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
    let mut palette = Vec::with_capacity(k.min(reader.rest().len()));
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
    let mut cells = Vec::with_capacity(total);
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
        // The decoder rejects `compact_single_pack=1` with any other
        // `pack_count`, so the pack list always holds exactly this one entry.
        Ok(BeadId {
            pack_id: pack_ids[0],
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
    // A repeat chunk costs one control byte plus one symbol; it only wins when
    // strictly smaller than the same run as literals.
    let min_repeat = if wide { 2 } else { 3 };
    let mut out = Vec::new();
    let mut literal: Vec<u16> = Vec::new();
    let mut at = 0;
    while at < symbols.len() {
        let symbol = symbols[at];
        let mut run = 1;
        while at + run < symbols.len() && symbols[at + run] == symbol && run < 129 {
            run += 1;
        }
        let repeat_wins = run >= min_repeat;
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
/// This is the single public entry every later hash consumer reuses (the
/// session log's per-step `after_sha256`, the manifest, the replay
/// cross-check): give it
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
    Ok(hex_digest(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY_14: [u8; 14] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x00,
    ];
    const RAW_18: [u8; 18] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x02, 0x05,
        0x09, 0x01, 0x02,
    ];
    const RLE_17: [u8; 17] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x05, 0x04, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01, 0x07,
        0xFD, 0x01,
    ];
    const BACKGROUND_21: [u8; 21] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x10, 0x01, 0x00, 0x01, 0x00, 0x02, 0x01, 0x00, 0x02, 0x00,
        0x01, 0x07, 0x01, 0x00, 0x05, 0x01,
    ];

    fn bead(pack_id: u16, color_idx: u8) -> BeadId {
        BeadId { pack_id, color_idx }
    }

    #[test]
    fn canvas_sha256_known_answers() {
        assert_eq!(
            canvas_sha256(1, 1, &[BeadId::EMPTY]).unwrap(),
            "4498c62f8b7ee5d8c7d81a6398c97e153e81aba61d136a8c51e891c92c4cecba"
        );
        assert_eq!(
            canvas_sha256(2, 1, &[bead(1, 5), BeadId::EMPTY]).unwrap(),
            "e725f27339e61bbd5c3384dd5ba32c3ecfed02adc5eba54cc3dd31f2ebd56aaa"
        );
        assert_eq!(
            canvas_sha256(1, 1, &[bead(1, 185)]).unwrap(),
            "43c3c505ce60fc9dfcc3f42935a01f2b1d7fe38c1975af3d90fbbb4c0b3aff89"
        );
        assert!(canvas_sha256(2, 1, &[BeadId::EMPTY]).is_err());
    }

    #[test]
    fn canonical_bytes_round_trip() {
        let cells = [bead(1, 5), bead(1, 9)];
        assert_eq!(encode_bfp(2, 1, &cells, None).unwrap(), RAW_18);
        let decoded = decode_bfp(&RAW_18).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.cells, cells);
        assert_eq!(decoded.background, None);

        assert_eq!(encode_bfp(1, 1, &[BeadId::EMPTY], None).unwrap(), EMPTY_14);
        let mut six = EMPTY_14;
        six[6] = 3;
        six[8] = 2;
        assert_eq!(encode_bfp(3, 2, &[BeadId::EMPTY; 6], None).unwrap(), six);
        assert_eq!(decode_bfp(&six).unwrap().cells, [BeadId::EMPTY; 6]);

        let solid = [bead(1, 7); 4];
        assert_eq!(encode_bfp(4, 1, &solid, None).unwrap(), RLE_17);
        assert_eq!(decode_bfp(&RLE_17).unwrap().cells, solid);

        // A RLE tie falls back to raw, and a checkerboard never compresses.
        let tie = [bead(1, 1), bead(1, 1), bead(1, 1), bead(1, 2), bead(1, 3)];
        let tie_bytes = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x05, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x03,
            0x01, 0x02, 0x03, 0x01, 0x01, 0x01, 0x02, 0x03,
        ];
        assert_eq!(encode_bfp(5, 1, &tie, None).unwrap(), tie_bytes);
        assert_eq!(decode_bfp(&tie_bytes).unwrap().cells, tie);
        let checker = [bead(1, 1), bead(1, 2), bead(1, 2), bead(1, 1)];
        let bytes = encode_bfp(2, 2, &checker, None).unwrap();
        assert_eq!(bytes[5] & FLAG_CODEC, 0);
        assert_eq!(decode_bfp(&bytes).unwrap().cells, checker);
    }

    #[test]
    fn multi_pack_wide_and_background_round_trip() {
        for packs in 2..=8u16 {
            let cells: Vec<BeadId> = (1..=packs).map(|p| bead(p, p as u8)).collect();
            let bytes = encode_bfp(packs, 1, &cells, None).unwrap();
            assert_eq!(decode_bfp(&bytes).unwrap().cells, cells);
        }
        let narrow: Vec<BeadId> = (1..=255u8).map(|idx| bead(1, idx)).collect();
        let bytes = encode_bfp(255, 1, &narrow, None).unwrap();
        assert_eq!(bytes[5] & FLAG_WIDE_CELL_INDEX, 0);
        assert_eq!(decode_bfp(&bytes).unwrap().cells, narrow);
        let mut wide = narrow;
        wide.push(bead(2, 1));
        let bytes = encode_bfp(256, 1, &wide, None).unwrap();
        assert_eq!(bytes[5] & FLAG_WIDE_CELL_INDEX, FLAG_WIDE_CELL_INDEX);
        assert_eq!(decode_bfp(&bytes).unwrap().cells, wide);

        let cell = bead(1, 5);
        let background = bead(2, 7);
        assert_eq!(
            encode_bfp(1, 1, &[cell], Some(background)).unwrap(),
            BACKGROUND_21
        );
        let decoded = decode_bfp(&BACKGROUND_21).unwrap();
        assert_eq!(decoded.cells, [cell]);
        assert_eq!(decoded.background, Some(background));
        assert_eq!(
            encode_bfp(
                decoded.width,
                decoded.height,
                &decoded.cells,
                decoded.background
            )
            .unwrap(),
            BACKGROUND_21
        );
    }

    #[test]
    fn encoding_is_canonical_and_order_independent() {
        let first = bead(3, 2);
        let second = bead(1, 4);
        let expected = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x00, 0x02, 0x00, 0x01, 0x00, 0x02, 0x01, 0x00, 0x03,
            0x00, 0x02, 0x00, 0x04, 0x01, 0x02, 0x02, 0x01,
        ];
        assert_eq!(encode_bfp(2, 1, &[first, second], None).unwrap(), expected);
        // The same final matrix always encodes to the same canonical bytes.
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
    }

    #[test]
    fn decode_rejects_broken_header_palette_and_payload() {
        let mut cases: Vec<(Vec<u8>, &str)> = Vec::new();
        let mut broken = EMPTY_14.to_vec();
        broken[0] = 0x41;
        cases.push((broken, "magic 非法"));
        for (index, value, reason) in [
            (4, 2, "version 非法"),
            (6, 0, "尺寸非法"),
            (8, 0, "尺寸非法"),
        ] {
            let mut broken = EMPTY_14.to_vec();
            broken[index] = value;
            cases.push((broken, reason));
        }
        for bit in [0x20u8, 0x40, 0x80] {
            let mut broken = EMPTY_14.to_vec();
            broken[5] = bit;
            cases.push((broken, "flags 保留位非零"));
        }
        for codec in [0x02u8, 0x03] {
            let mut broken = EMPTY_14.to_vec();
            broken[5] = codec;
            cases.push((broken, "codec 保留值"));
        }
        for count in [0u8, 9] {
            let mut broken = EMPTY_14.to_vec();
            broken[10] = count;
            cases.push((broken, "pack_count 非法"));
        }
        let mut compact_two = EMPTY_14[..11].to_vec();
        compact_two[10] = 2;
        compact_two.extend([0x01, 0x00, 0x02, 0x00]);
        cases.push((compact_two, "compact_single_pack=1"));
        let mut zero_pack = EMPTY_14.to_vec();
        zero_pack[11] = 0;
        zero_pack[12] = 0;
        cases.push((zero_pack, "pack_ids 含保留值 0"));
        for entries in [[0x01, 0x00, 0x01, 0x00], [0x02, 0x00, 0x01, 0x00]] {
            let mut broken = EMPTY_14[..11].to_vec();
            broken[5] = 0x00;
            broken[10] = 2;
            broken.extend(entries);
            cases.push((broken, "pack_ids"));
        }

        // Palette / background entry violations on the 21-byte vector.
        for (offset, value, reason) in [
            (15, 0x03, "pack_slot 越界"),
            (15, 0x20, "pack_slot 高 5 位非零"),
            (16, 0x00, "color_idx 为保留值 0"),
            (18, 0x05, "pack_slot 越界"),
            (18, 0x40, "pack_slot 高 5 位非零"),
            (19, 0x00, "color_idx 为保留值 0"),
        ] {
            let mut broken = BACKGROUND_21.to_vec();
            broken[offset] = value;
            cases.push((broken, reason));
        }
        for entries in [
            [0x00, 0x05, 0x00, 0x05],
            [0x00, 0x05, 0x00, 0x04],
            [0x01, 0x01, 0x00, 0x02],
        ] {
            let mut unordered = BACKGROUND_21[..15].to_vec();
            unordered[5] = 0x00;
            unordered[6] = 0x02;
            unordered.push(0x02);
            unordered.extend(entries);
            unordered.extend([0x01, 0x02]);
            cases.push((unordered, "严格升序"));
        }

        // Payload / stream violations.
        let mut broken = RAW_18.to_vec();
        broken[17] = 0x03;
        cases.push((broken, "格子索引越界"));
        cases.push((RLE_17[..16].to_vec(), "RLE 控制符把流读穿"));
        let mut short_literal = RLE_17[..15].to_vec();
        short_literal.extend([0x05, 0x01, 0x01]);
        cases.push((short_literal, "RLE 控制符把流读穿"));
        let mut short_cells = RLE_17.to_vec();
        short_cells[6] = 0x05;
        cases.push((short_cells, "解码格数不等于 width * height"));
        let mut long_cells = RLE_17.to_vec();
        long_cells[15] = 0x80;
        cases.push((long_cells, "解码格数不等于 width * height"));
        let mut trailing = RLE_17.to_vec();
        trailing.push(0x00);
        cases.push((trailing, "尾部存在多余字节"));
        let mut extra_raw = RAW_18.to_vec();
        extra_raw.push(0x00);
        cases.push((extra_raw, "payload 长度与 K / codec 不自洽"));
        cases.push((RAW_18[..17].to_vec(), "payload 长度与 K / codec 不自洽"));
        cases.push((RAW_18[..10].to_vec(), "数据截断"));
        let mut too_many = RAW_18[..13].to_vec();
        too_many[5] = 0x08;
        too_many.extend([0xF9, 0x07]);
        cases.push((too_many, "used_color_count 超出上限"));

        for (bytes, reason) in cases {
            let err = decode_bfp(&bytes).unwrap_err();
            assert!(err.contains(reason), "{reason} missing from: {err}");
        }
        for good in [&EMPTY_14[..], &RAW_18[..], &RLE_17[..], &BACKGROUND_21[..]] {
            assert!(decode_bfp(good).is_ok());
        }
    }

    #[test]
    fn decode_rejects_non_canonical_forms_and_absurd_sizes() {
        let high_bits = BACKGROUND_21;
        for slot in [0x08u8, 0x10, 0x18, 0x20, 0x80, 0xF8] {
            for at in [15usize, 18] {
                let mut broken = high_bits.to_vec();
                broken[at] = slot;
                let err = decode_bfp(&broken).unwrap_err();
                assert!(err.contains("pack_slot 高 5 位非零"), "{err}");
                assert!(!err.contains("pack_slot 越界"), "{err}");
            }
        }

        let wide_but_narrow_k: [u8; 19] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x08, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01,
            0x00, 0x00, 0x05, 0x01, 0x00,
        ];
        let err = decode_bfp(&wide_but_narrow_k).unwrap_err();
        assert!(
            err.contains("wide_cell_index") && err.contains("255"),
            "{err}"
        );

        let mut k_zero_rle = EMPTY_14;
        k_zero_rle[5] = 0x05;
        let err = decode_bfp(&k_zero_rle).unwrap_err();
        assert!(err.contains("K=0") && err.contains("codec=1"), "{err}");

        let huge: [u8; 14] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0x01, 0x00, 0x00,
        ];
        let err = decode_bfp(&huge).unwrap_err();
        assert!(err.contains("解码上限"), "{err}");
        let mut huge_rle = huge.to_vec();
        huge_rle[13] = 0x01;
        huge_rle.extend([0x05, 0xFF, 0x01]);
        assert!(decode_bfp(&huge_rle).unwrap_err().contains("解码上限"));
        let mut huge_raw = huge.to_vec();
        huge_raw[13] = 0x01;
        huge_raw.extend([0x05, 0x01]);
        assert!(decode_bfp(&huge_raw).unwrap_err().contains("解码上限"));

        let in_limit: [u8; 14] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00,
        ];
        assert_eq!(decode_bfp(&in_limit).unwrap().cells.len(), 2048 * 2048);
    }

    #[test]
    fn encode_rejects_illegal_matrices() {
        let cases = [
            (0, 1, vec![], None, "尺寸非法"),
            (1, 0, vec![], None, "尺寸非法"),
            (1, 1, vec![], None, "格子数"),
            (2, 1, vec![bead(1, 5)], None, "格子数"),
            (1, 1, vec![bead(0, 5)], None, "豆子标识"),
            (1, 1, vec![bead(9, 0)], None, "豆子标识"),
            (1, 1, vec![BeadId::EMPTY], Some(BeadId::EMPTY), "背景色非法"),
            (1, 1, vec![BeadId::EMPTY], Some(bead(0, 3)), "豆子标识"),
        ];
        for (width, height, cells, background, reason) in cases {
            let err = encode_bfp(width, height, &cells, background).unwrap_err();
            assert!(err.contains(reason), "{reason} missing from: {err}");
        }
        let nine: Vec<BeadId> = (1..=9u16).map(|pack_id| bead(pack_id, 1)).collect();
        assert!(
            encode_bfp(9, 1, &nine, None)
                .unwrap_err()
                .contains("8 个色卡包")
        );
    }

    #[test]
    fn round_trips_and_sha256_properties() {
        let single = bead(1, 185);
        let other = bead(1, 7);
        let empty = vec![BeadId::EMPTY; 128 * 128];
        let filled = vec![single; 128 * 128];
        let checker: Vec<BeadId> = (0..128 * 128)
            .map(|index| {
                if (index % 128 + index / 128) % 2 == 0 {
                    single
                } else {
                    other
                }
            })
            .collect();
        for cells in [empty, filled, checker] {
            let bytes = encode_bfp(128, 128, &cells, None).unwrap();
            assert_eq!(decode_bfp(&bytes).unwrap().cells, cells);
        }

        let cell = bead(1, 5);
        let hash_of = |bytes: &[u8]| {
            let decoded = decode_bfp(bytes).unwrap();
            canvas_sha256(decoded.width, decoded.height, &decoded.cells).unwrap()
        };
        let hashes: Vec<String> = [None, Some(bead(2, 7)), Some(bead(2, 9)), Some(cell)]
            .into_iter()
            .map(|background| hash_of(&encode_bfp(1, 1, &[cell], background).unwrap()))
            .collect();
        assert!(hashes.windows(2).all(|pair| pair[0] == pair[1]));

        let raw: [u8; 19] = [
            0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x04, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01,
            0x07, 0x01, 0x01, 0x01, 0x01,
        ];
        assert_eq!(hash_of(&RLE_17), hash_of(&raw));

        let empty_hash = canvas_sha256(1, 1, &[BeadId::EMPTY]).unwrap();
        let white_hash = canvas_sha256(1, 1, &[single]).unwrap();
        assert_ne!(empty_hash, white_hash);
        for hash in [&empty_hash, &white_hash, &hashes[0]] {
            assert_eq!(hash.len(), 64);
            assert!(
                hash.chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
            );
        }
    }

    #[test]
    fn decoding_never_panics_on_arbitrary_bytes() {
        let vectors: [&[u8]; 4] = [&EMPTY_14, &RAW_18, &RLE_17, &BACKGROUND_21];
        for vector in vectors {
            for end in 0..=vector.len() {
                let _ = decode_bfp(&vector[..end]);
            }
            for at in 0..vector.len() {
                for flip in [0x00, 0xFF] {
                    let mut broken = vector.to_vec();
                    broken[at] = flip;
                    let _ = decode_bfp(&broken);
                }
            }
        }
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

    #[test]
    fn flags_and_lengths_follow_canonical_rules() {
        for colors in [1usize, 2, 30, 255] {
            let cells: Vec<BeadId> = (0..colors).map(|i| bead(1, i as u8 + 1)).collect();
            let bytes = encode_bfp(colors as u16, 1, &cells, None).unwrap();
            assert_eq!(
                bytes[5] & FLAG_COMPACT_SINGLE_PACK,
                FLAG_COMPACT_SINGLE_PACK
            );
            assert_eq!(bytes[5] & FLAG_WIDE_CELL_INDEX, 0);
        }
        let two_packs = [bead(1, 1), bead(2, 1)];
        assert_eq!(
            encode_bfp(2, 1, &two_packs, None).unwrap()[5] & FLAG_COMPACT_SINGLE_PACK,
            0
        );
        let empty = vec![BeadId::EMPTY; 7 * 9];
        let bytes = encode_bfp(7, 9, &empty, None).unwrap();
        assert_eq!((bytes.len(), bytes[13]), (14, 0));
    }
}
