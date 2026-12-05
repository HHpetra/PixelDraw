//! `BFP1` (`.bfp`) 编解码与 `canvas_sha256`：#79 (T2) 的纯函数边界。
//!
//! 这里只做「最终豆子矩阵 ↔ `.bfp` 字节」与「最终豆子矩阵 →
//! `canvas_sha256`」两件纯计算，不碰文件 I/O、不接 `save_image`、不压缩。
//! 格子矩阵用 T78 的稳定标识 [`BeadId`]（`(pack_id, color_idx)`，`(0, 0)`
//! 保留给空格）表达；文件内的 `pack_slot` 只是局部下标，编码时按规范化
//! 规则生成、解码时还原回 `pack_id`。

use std::fmt::Write as _;

use crate::palette::BeadId;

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
            canvas_sha256(2, 1, &[BeadId { pack_id: 1, color_idx: 5 }, BeadId::EMPTY]).unwrap(),
            "e725f27339e61bbd5c3384dd5ba32c3ecfed02adc5eba54cc3dd31f2ebd56aaa"
        );
        // 1×1 H2 雪白豆 (1, 185)：空格与 H2 白豆是两件事，哈希也不同。
        assert_eq!(
            canvas_sha256(1, 1, &[BeadId { pack_id: 1, color_idx: 185 }]).unwrap(),
            "43c3c505ce60fc9dfcc3f42935a01f2b1d7fe38c1975af3d90fbbb4c0b3aff89"
        );
    }
}
