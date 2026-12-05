//! 离线校验会话作画日志（#82 (T5)）：`verify-log` 子命令背后的纯入口。
//!
//! 只读取给定文件：不写盘、不建监听、不联网。校验顺序固定 —— 读入与解压、
//! 结构（行类型、`seq` 连续、`finalize` 唯一且在末尾、正文哈希）、色卡包、
//! 版本警告、逐行重放核对 `after_sha256`、最终 `canvas_sha256`，最后按需
//! 交叉核对成品 `.bfp`。重放复用与 MCP 服务端完全相同的 `DrawOp` 执行入口。

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;

use crate::canvas::Canvas;
use crate::palette::PalettePack;
use crate::schema::Background;
use crate::session_log::{BeadCounts, FinalizeLine, HeaderLine, LogArgs, LogLine, OpLine};
use crate::shapes::SpriteDef;

/// 一次校验通过后的报告（#82 (T5)）：版本警告（若有）、重放的 `op` 行数、
/// 最终画布哈希与是否做过 `.bfp` 交叉核对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifyReport {
    /// 版本 / git 提交不一致时的警告行（不阻塞重放）。
    pub(crate) warnings: Vec<String>,
    /// 日志里重放的 `op` 行数（= 最大 `seq`）。
    pub(crate) op_count: u64,
    /// 重放到的最终 `canvas_sha256`。
    pub(crate) canvas_sha256: String,
    /// 是否做过 `--bfp` 交叉核对。
    pub(crate) bfp_checked: bool,
}

/// 校验失败的原因分类（#82 (T5)）：每一类都给清晰的中文原因，
/// 哈希类错误附期望值与实际值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VerifyError {
    /// 日志缺失或不可读。
    LogUnreadable { path: String, reason: String },
    /// 日志不是合法的 UTF-8 文本。
    NotUtf8 { reason: String },
    /// zstd 解压失败（带 zstd 魔数但不是合法的压缩流）。
    Decompress { reason: String },
    /// 日志（解压后）体积超过上限：拒绝解压炸弹。`limit` 是拒绝阈值。
    TooLarge { limit: u64 },
    /// 结构错误：行类型 / 必需字段 / 行序 / `seq` 连续性 / `finalize` 形态。
    /// `line` 为 1 基行号；整份日志级的问题（如缺少 `finalize`）为 `None`。
    Structure { line: Option<usize>, reason: String },
    /// 正文哈希不符（`finalize` 之前的行被改动过）。
    BodyHash { expected: String, actual: String },
    /// 日志锁定的色卡包与当前唯一的 mard-221 色卡包不一致（重放不可信）。
    PalettePack { reason: String },
    /// 重放中某一步执行失败（该行自称有效调用，重放却做不出来）。
    Replay { seq: u64, reason: String },
    /// 某一步重放结果与记录的 `after_sha256` 不符（首个分叉）。
    StepHash {
        seq: u64,
        expected: String,
        actual: String,
    },
    /// 最终画布哈希与 `finalize.canvas_sha256` 不符（成品不一致）。
    FinalHash { expected: String, actual: String },
    /// `finalize` 的统计摘要与重放画面不一致 —— `finalize` 不在
    /// `log_body_sha256` 的覆盖范围内，篡改它只能靠这一关拦住。
    FinalizeSummary {
        field: &'static str,
        expected: String,
        actual: String,
    },
    /// `--bfp` 指定的 `.bfp` 文件缺失或不可读。
    BfpUnreadable { path: String, reason: String },
    /// `.bfp` 文件字节哈希与 `finalize.bfp_sha256` 不符。
    BfpHash { expected: String, actual: String },
    /// `.bfp` 文件不是合法的 BFP1 数据（解码失败）。
    BfpDecode { reason: String },
    /// `.bfp` 解码矩阵的 `canvas_sha256` 与最终画布不一致。
    BfpCanvas { expected: String, actual: String },
}

impl VerifyError {
    /// 面向 CLI 的一行（或多行）中文原因。
    pub(crate) fn message(&self) -> String {
        match self {
            Self::LogUnreadable { path, reason } => {
                format!("无法读取日志文件「{path}」：{reason}")
            }
            Self::NotUtf8 { reason } => format!("日志不是合法的 UTF-8 文本：{reason}"),
            Self::Decompress { reason } => format!("日志解压失败（zstd）：{reason}"),
            Self::TooLarge { limit } => format!(
                "日志体积超过上限：读取到超过 {limit} 字节（解压后同样按此上限计算），拒绝解压炸弹。"
            ),
            Self::Structure {
                line: Some(line),
                reason,
            } => {
                format!("日志结构错误（第 {line} 行）：{reason}")
            }
            Self::Structure { line: None, reason } => format!("日志结构错误：{reason}"),
            Self::BodyHash { expected, actual } => format!(
                "日志正文哈希不符（finalize.log_body_sha256）：期望 {expected}，实际 {actual}，finalize 之前的行被改动过。"
            ),
            Self::PalettePack { reason } => {
                format!("色卡包与当前唯一的 mard-221 色卡包不一致，重放不可信：{reason}")
            }
            Self::Replay { seq, reason } => format!("seq={seq} 重放失败：{reason}"),
            Self::StepHash {
                seq,
                expected,
                actual,
            } => format!("首个分叉出现在 seq={seq}：after_sha256 期望 {expected}，实际 {actual}。"),
            Self::FinalHash { expected, actual } => format!(
                "最终画布哈希不符（finalize.canvas_sha256）：期望 {expected}，实际 {actual}。"
            ),
            Self::FinalizeSummary {
                field,
                expected,
                actual,
            } => format!(
                "finalize 摘要与重放画面不一致（{field}）：期望 {expected}，实际 {actual}。"
            ),
            Self::BfpUnreadable { path, reason } => {
                format!("无法读取 .bfp 文件「{path}」：{reason}")
            }
            Self::BfpHash { expected, actual } => format!(
                ".bfp 字节哈希不符（finalize.bfp_sha256）：期望 {expected}，实际 {actual}。"
            ),
            Self::BfpDecode { reason } => format!(".bfp 解码失败：{reason}"),
            Self::BfpCanvas { expected, actual } => format!(
                ".bfp 解码矩阵与最终画布不一致：canvas_sha256 期望 {expected}，实际 {actual}。"
            ),
        }
    }
}

/// 一次校验失败：失败原因 + 失败前已经算出的版本警告。
///
/// 版本警告属于「日志事实」而不是「校验结论」：版本不一致的旧日志即使随后
/// 因正文哈希 / 重放 / `.bfp` 核对失败，CLI 也仍要把它打印出来，所以失败必须
/// 带着警告一起返回，不能随错误丢弃。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifyFailure {
    pub(crate) error: VerifyError,
    /// `pixeldraw_version` / `git_commit` 不一致的警告行（结构校验之后才有）。
    pub(crate) warnings: Vec<String>,
}

impl VerifyFailure {
    /// 结构校验之前的失败：此时还不知道 header，没有版本警告可言。
    fn bare(error: VerifyError) -> Self {
        Self {
            error,
            warnings: Vec::new(),
        }
    }

    /// 面向 CLI 的失败文本（不含版本警告，警告由调用方单独打印）。
    pub(crate) fn message(&self) -> String {
        self.error.message()
    }
}

/// 解析后的一行日志：1 基行号、该行在解压后字节里的起始偏移与反序列化出的
/// 行对象。
struct Row {
    number: usize,
    start: usize,
    line: LogLine,
}

/// 结构校验通过后的三段日志：`header`、`op` 行（带行号）与唯一的 `finalize`
/// （带行号与起始偏移，正文哈希按它切分）。
struct Shape {
    header: HeaderLine,
    ops: Vec<(usize, OpLine)>,
    finalize: (usize, usize, FinalizeLine),
}

/// 逐行解析 JSONL（#82 (T5)）：一行一个 `LogLine`，任何一行解析失败都报出
/// 它的行号。行文本保留原字节（正文哈希按原字节算）。
fn parse_rows(text: &str) -> Result<Vec<Row>, VerifyError> {
    if text.is_empty() {
        return Err(VerifyError::Structure {
            line: None,
            reason: "日志为空。".into(),
        });
    }
    let mut rows = Vec::new();
    let mut start = 0usize;
    for (index, chunk) in text.split_inclusive('\n').enumerate() {
        let content = chunk.strip_suffix('\n').unwrap_or(chunk);
        let line =
            serde_json::from_str::<LogLine>(content).map_err(|err| VerifyError::Structure {
                line: Some(index + 1),
                reason: format!("不是合法的日志行（JSON 解析失败：{err}）"),
            })?;
        rows.push(Row {
            number: index + 1,
            start,
            line,
        });
        start += chunk.len();
    }
    Ok(rows)
}

/// 结构校验（#82 (T5)）：`header` 在第 1 行且唯一、`finalize` 恰好一行且在
/// 末尾、至少一行 `op`、`seq` 从 1 连续递增、`tool` 与 `args` 形状一致。
fn validate_shape(rows: &[Row]) -> Result<Shape, VerifyError> {
    let first = rows.first().ok_or(VerifyError::Structure {
        line: None,
        reason: "日志为空。".into(),
    })?;
    let LogLine::Header(header) = &first.line else {
        return Err(VerifyError::Structure {
            line: Some(1),
            reason: "第 1 行必须是 header。".into(),
        });
    };
    // 目前只有格式版本 1；别的版本的行语义没有契约，重放不可信。
    if header.schema_version != 1 {
        return Err(VerifyError::Structure {
            line: Some(1),
            reason: format!(
                "header.schema_version 必须是 1（唯一的日志格式版本），实际 {}。",
                header.schema_version
            ),
        });
    }
    let finalize_index = rows
        .iter()
        .position(|row| matches!(row.line, LogLine::Finalize(_)));
    let Some(finalize_index) = finalize_index else {
        return Err(VerifyError::Structure {
            line: None,
            reason: "缺少 finalize 行。".into(),
        });
    };
    if let Some(extra) = rows.get(finalize_index + 1) {
        return Err(VerifyError::Structure {
            line: Some(extra.number),
            reason: "finalize 必须恰好一行且在末尾。".into(),
        });
    }
    let mut ops = Vec::new();
    for row in &rows[1..finalize_index] {
        match &row.line {
            LogLine::Header(_) => {
                return Err(VerifyError::Structure {
                    line: Some(row.number),
                    reason: "header 只能有一行且必须在第 1 行。".into(),
                });
            }
            LogLine::Op(op) => {
                let expected = ops.len() as u64 + 1;
                if op.seq != expected {
                    return Err(VerifyError::Structure {
                        line: Some(row.number),
                        reason: format!(
                            "seq 必须从 1 连续递增，期望 {expected}，实际 {}。",
                            op.seq
                        ),
                    });
                }
                if op.tool != op.args.tool() {
                    return Err(VerifyError::Structure {
                        line: Some(row.number),
                        reason: format!(
                            "tool 与 args 的形状不一致（tool 记的是 {:?}，args 是别的调用）。",
                            op.tool
                        ),
                    });
                }
                ops.push((row.number, op.clone()));
            }
            LogLine::Finalize(_) => unreachable!("finalize 只在末尾一行"),
        }
    }
    if ops.is_empty() {
        return Err(VerifyError::Structure {
            line: None,
            reason: "日志没有任何 op 行，无法重放。".into(),
        });
    }
    let finalize = &rows[finalize_index];
    let LogLine::Finalize(finalize_line) = &finalize.line else {
        unreachable!("按下标取到的就是 finalize 行");
    };
    Ok(Shape {
        header: header.clone(),
        ops,
        finalize: (finalize.number, finalize.start, finalize_line.clone()),
    })
}

/// 色卡包门禁（#82 (T5)）：`header.palette_packs` 的 `pack_id` / `name` /
/// `version` / `sha256` 必须与当前唯一的 mard-221 色卡包一致，否则整次校验
/// 直接失败、不进入重放 —— 色号语义变了的重放结果不可信。
fn check_palette_pack(header: &HeaderLine) -> Result<&'static PalettePack, VerifyError> {
    let pack = crate::palette::load_mard_221().map_err(|reason| VerifyError::PalettePack {
        reason: format!("内置色卡包加载失败：{reason}"),
    })?;
    let entries = &header.palette_packs;
    let matched = entries.len() == 1
        && entries[0].pack_id == pack.pack_id
        && entries[0].name == pack.name
        && entries[0].version == pack.version
        && entries[0].sha256 == pack.sha256();
    if !matched {
        let logged = entries
            .iter()
            .map(|entry| {
                format!(
                    "{{pack_id:{}, name:{}, version:{}, sha256:{}}}",
                    entry.pack_id, entry.name, entry.version, entry.sha256
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(VerifyError::PalettePack {
            reason: format!(
                "日志 palette_packs 为 [{logged}]，当前唯一色卡包为 {{pack_id:{}, name:{}, version:{}, sha256:{}}}。",
                pack.pack_id,
                pack.name,
                pack.version,
                pack.sha256()
            ),
        });
    }
    Ok(pack)
}

/// zstd 帧魔数（RFC 8478：`0x28 B5 2F FD`）。
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// 一份日志（解压后）允许的体积上限：256 MiB。
///
/// 校验只读本地文件，但一份几 KB 的 zstd 流可以解出任意大的数据（解压炸弹）。
/// 解压走流式 [`zstd::stream::read::Decoder`] + [`std::io::Read::take`]，读到
/// `MAX_LOG_BYTES + 1` 就停，超限直接报错，绝不把整个炸弹读进内存。
const MAX_LOG_BYTES: u64 = 256 * 1024 * 1024;

/// 输入形态识别（#82 (T5)）：按 zstd 魔数嗅探、与文件扩展名无关 —— 同一内容
/// 的 `.bflog.jsonl` 与 `.bflog.jsonl.zst` 两种形态解出同一条正文；带魔数却
/// 解不开的坏流单独报解压失败，不会被当成 JSONL 硬读。两条路径共用同一个
/// 体积上限（未压缩形态也照样封顶）。
fn decode_log_bytes(raw: &[u8]) -> Result<Vec<u8>, VerifyError> {
    decode_log_bytes_with_limit(raw, MAX_LOG_BYTES)
}

/// [`decode_log_bytes`] 的可测版本：上限由调用方给出，测试用一个很小的值就能
/// 在毫秒级锁住解压炸弹防护。
fn decode_log_bytes_with_limit(raw: &[u8], limit: u64) -> Result<Vec<u8>, VerifyError> {
    if raw.starts_with(&ZSTD_MAGIC) {
        let decoder =
            zstd::stream::read::Decoder::new(raw).map_err(|err| VerifyError::Decompress {
                reason: err.to_string(),
            })?;
        read_capped(decoder, limit)
    } else {
        read_capped(raw, limit)
    }
}

/// 最多读 `limit` 字节；读满 `limit + 1` 字节即判超限。
fn read_capped<R: std::io::Read>(reader: R, limit: u64) -> Result<Vec<u8>, VerifyError> {
    let mut capped = reader.take(limit.saturating_add(1));
    let mut out = Vec::new();
    capped
        .read_to_end(&mut out)
        .map_err(|err| VerifyError::Decompress {
            reason: err.to_string(),
        })?;
    if out.len() as u64 > limit {
        return Err(VerifyError::TooLarge { limit });
    }
    Ok(out)
}

/// 版本核对（#82 (T5)）：`pixeldraw_version` / `git_commit` 与当前构建不一致只
/// 产出版本警告、**继续**像素重放（数年前的日志照样能验像素），绝不失败。
fn version_warnings(header: &HeaderLine) -> Vec<String> {
    let stamp = crate::session_log::BuildStamp::current();
    let mut warnings = Vec::new();
    if header.pixeldraw_version != stamp.pixeldraw_version {
        warnings.push(format!(
            "版本警告：日志记录的 pixeldraw_version 为「{}」，当前构建为「{}」，继续像素重放。",
            header.pixeldraw_version, stamp.pixeldraw_version
        ));
    }
    if header.git_commit != stamp.git_commit {
        warnings.push(format!(
            "版本警告：日志记录的 git_commit 为「{}」，当前构建为「{}」，继续像素重放。",
            header.git_commit, stamp.git_commit
        ));
    }
    warnings
}

/// `.bfp` 交叉核对（#82 (T5)）：先对文件字节复算 `bfp_sha256` 对
/// `finalize.bfp_sha256`，再解码核对解码矩阵的 `canvas_sha256`。
fn check_bfp(
    bfp_path: &Path,
    finalize: &FinalizeLine,
    canvas_sha256: &str,
) -> Result<(), VerifyError> {
    let bytes = std::fs::read(bfp_path).map_err(|err| VerifyError::BfpUnreadable {
        path: bfp_path.display().to_string(),
        reason: err.to_string(),
    })?;
    let actual = crate::session_log::hex_sha256(&bytes);
    if actual != finalize.bfp_sha256 {
        return Err(VerifyError::BfpHash {
            expected: finalize.bfp_sha256.clone(),
            actual,
        });
    }
    // `bfp::decode_bfp` 的第一个生产调用方（#82 (T5)）：解码出的格子矩阵按
    // T79 公式算 `canvas_sha256`，与最终画布（已对上 `finalize`）逐比特对账。
    let decoded =
        crate::bfp::decode_bfp(&bytes).map_err(|reason| VerifyError::BfpDecode { reason })?;
    let decoded_sha = crate::bfp::canvas_sha256(decoded.width, decoded.height, &decoded.cells)
        .map_err(|reason| VerifyError::BfpDecode { reason })?;
    if decoded_sha != canvas_sha256 {
        return Err(VerifyError::BfpCanvas {
            expected: canvas_sha256.to_string(),
            actual: decoded_sha,
        });
    }
    Ok(())
}

/// 离线校验一份会话日志（可选交叉核对成品 `.bfp`）（#82 (T5)）。
///
/// 失败时返回 [`VerifyFailure`]：除了失败原因，还带上结构校验之后立刻算出的
/// 版本警告 —— 版本不一致的旧日志即使校验失败，CLI 也仍要提示版本。
pub(crate) fn verify_log(
    log_path: &Path,
    bfp: Option<&Path>,
) -> Result<VerifyReport, VerifyFailure> {
    let raw = std::fs::read(log_path).map_err(|err| {
        VerifyFailure::bare(VerifyError::LogUnreadable {
            path: log_path.display().to_string(),
            reason: err.to_string(),
        })
    })?;
    let raw = decode_log_bytes(&raw).map_err(VerifyFailure::bare)?;
    let text = std::str::from_utf8(&raw).map_err(|err| {
        VerifyFailure::bare(VerifyError::NotUtf8 {
            reason: err.to_string(),
        })
    })?;
    let rows = parse_rows(text).map_err(VerifyFailure::bare)?;
    let shape = validate_shape(&rows).map_err(VerifyFailure::bare)?;
    // 版本警告在结构校验之后立刻算出：无论后面哪一步失败，它都随错误返回。
    let warnings = version_warnings(&shape.header);
    match verify_validated(&raw, &shape, bfp) {
        Ok(mut report) => {
            report.warnings = warnings;
            Ok(report)
        }
        Err(error) => Err(VerifyFailure { error, warnings }),
    }
}

/// 结构校验之后的全部检查：正文哈希 → 色卡包 → 逐行重放 → 最终画布哈希 →
/// `finalize` 全量摘要 → 可选的 `.bfp` 交叉核对（#82 (T5)）。
fn verify_validated(
    raw: &[u8],
    shape: &Shape,
    bfp: Option<&Path>,
) -> Result<VerifyReport, VerifyError> {
    // 正文 = `finalize` 之前的所有字节（每个 UTF-8 行都含自己的 `\n`）。
    // `text` 借自 `raw` 的同一段 UTF-8 字节，行偏移直接就是字节偏移。
    let actual = crate::session_log::hex_sha256(&raw[..shape.finalize.1]);
    if actual != shape.finalize.2.log_body_sha256 {
        return Err(VerifyError::BodyHash {
            expected: shape.finalize.2.log_body_sha256.clone(),
            actual,
        });
    }
    let pack = check_palette_pack(&shape.header)?;
    let summary = replay_rows(&shape.ops, pack)?;
    if summary.canvas_sha256 != shape.finalize.2.canvas_sha256 {
        return Err(VerifyError::FinalHash {
            expected: shape.finalize.2.canvas_sha256.clone(),
            actual: summary.canvas_sha256,
        });
    }
    check_finalize_summary(&shape.finalize.2, &summary)?;
    let mut report = VerifyReport {
        warnings: Vec::new(),
        op_count: summary.op_count,
        canvas_sha256: summary.canvas_sha256,
        bfp_checked: false,
    };
    if let Some(bfp_path) = bfp {
        check_bfp(bfp_path, &shape.finalize.2, &report.canvas_sha256)?;
        report.bfp_checked = true;
    }
    Ok(report)
}

/// 重放终局的全量摘要：`finalize` 的每一个统计字段都要与它逐一对上。
struct ReplaySummary {
    op_count: u64,
    canvas_sha256: String,
    width: u32,
    height: u32,
    used_colors: u64,
    total_beads: u64,
    counts: Vec<(String, u64)>,
}

/// 核对 `finalize` 的全部统计摘要（#82 (T5)）：`effective_ops` / `width` /
/// `height` / `used_colors` / `total_beads` / `counts`（键、值与顺序）。
///
/// `finalize` 是 `log_body_sha256` 之后追加的一行，不在正文哈希的覆盖范围内；
/// 只对 `canvas_sha256` 的话，改这几项就能逃过校验。`counts` 的顺序即冻结的
/// 色卡包顺序，必须与重放画布逐个位置一致（既不是字典序，也不是集合比较）。
fn check_finalize_summary(
    finalize: &FinalizeLine,
    summary: &ReplaySummary,
) -> Result<(), VerifyError> {
    let mismatch =
        |field: &'static str, expected: String, actual: String| VerifyError::FinalizeSummary {
            field,
            expected,
            actual,
        };
    if finalize.effective_ops != summary.op_count {
        return Err(mismatch(
            "effective_ops",
            summary.op_count.to_string(),
            finalize.effective_ops.to_string(),
        ));
    }
    if finalize.width != summary.width {
        return Err(mismatch(
            "width",
            summary.width.to_string(),
            finalize.width.to_string(),
        ));
    }
    if finalize.height != summary.height {
        return Err(mismatch(
            "height",
            summary.height.to_string(),
            finalize.height.to_string(),
        ));
    }
    if finalize.used_colors != summary.used_colors {
        return Err(mismatch(
            "used_colors",
            summary.used_colors.to_string(),
            finalize.used_colors.to_string(),
        ));
    }
    if finalize.total_beads != summary.total_beads {
        return Err(mismatch(
            "total_beads",
            summary.total_beads.to_string(),
            finalize.total_beads.to_string(),
        ));
    }
    let expected = BeadCounts::from(summary.counts.clone());
    if finalize.counts.pairs() != expected.pairs() {
        return Err(mismatch(
            "counts",
            expected.render(),
            finalize.counts.render(),
        ));
    }
    Ok(())
}

/// 从空画布逐行重放并逐步核对 `after_sha256`（#82 (T5)）。
///
/// 撤销语义与服务端完全一致：`create_canvas` 行换新画布、重放初始 `ops`（初
/// 始 ops 不计撤回步、重置快照栈）；每条 `draw_batch` 行走与 MCP 服务端完全
/// 相同的 [`crate::server::apply_ops`]，恰好压 1 个撤回快照；`undo` 行按日志
/// 记录的**实际生效步数**从栈尾回退。每步完成后的画布哈希与行内
/// `after_sha256` 逐一对账，报告首个分叉的 `seq` 与期望 / 实际哈希。
///
/// 服务端不可能记录下来的调用（`create_canvas` 不在第 1 步、`background:
/// empty` 与 `background_color` 同时出现、`undo` 的 `steps = 0`）在重放前就
/// 单独拒绝：它们不是「重放不出来」，而是日志被伪造。
fn replay_rows(
    ops: &[(usize, OpLine)],
    pack: &'static PalettePack,
) -> Result<ReplaySummary, VerifyError> {
    let mut canvas: Option<Canvas> = None;
    for (line_no, op) in ops {
        let seq = op.seq;
        let step = |reason: String| VerifyError::Replay { seq, reason };
        match &op.args {
            LogArgs::CreateCanvas(args) => {
                // 服务端规则：`create_canvas` 是会话的第一步，之后的覆盖只能是
                // 新调用（新日志从 seq=1 重开），旧日志里不会再出现第二条。
                if seq != 1 {
                    return Err(step(format!(
                        "create_canvas 只能作为日志的第 1 步（seq=1），实际 seq={seq}（日志第 {line_no} 行）。"
                    )));
                }
                if matches!(args.background, Background::Empty) && args.background_color.is_some() {
                    return Err(step(
                        "create_canvas 的 background=empty 与 background_color 互斥，服务端绝不会记录这种调用。"
                            .into(),
                    ));
                }
                let mut fresh = match (&args.background_color, &args.background) {
                    (Some(color), _) => {
                        Canvas::new_with_color(args.width, args.height, pack, color)
                    }
                    (None, Background::White) => Canvas::new(args.width, args.height, pack),
                    (None, Background::Empty) => Canvas::new_empty(args.width, args.height, pack),
                }
                .map_err(|err| {
                    step(format!(
                        "create_canvas 重放失败（日志第 {line_no} 行）：{err}"
                    ))
                })?;
                if let Some(initial) = &args.ops {
                    let sprites: BTreeMap<String, SpriteDef> =
                        args.sprites.clone().unwrap_or_default();
                    let prepared = crate::server::prepare_ops(initial, &sprites, Some(pack))
                        .map_err(|reason| step(format!("初始 ops 预校验未通过：{reason}")))?;
                    crate::server::apply_ops(&mut fresh, initial, &prepared, &sprites)
                        .map_err(|reason| step(format!("初始 ops 执行失败：{reason}")))?;
                    // 初始 ops 是新画布的初始画面，`undo` 从 0 步开始。
                    fresh.clear_history();
                }
                canvas = Some(fresh);
            }
            LogArgs::DrawBatch(args) => {
                let canvas = canvas
                    .as_mut()
                    .ok_or_else(|| step("该步之前没有 create_canvas 行。".into()))?;
                let sprites: BTreeMap<String, SpriteDef> = args.sprites.clone().unwrap_or_default();
                let prepared = crate::server::prepare_ops(&args.ops, &sprites, Some(pack))
                    .map_err(|reason| step(format!("批量预校验未通过：{reason}")))?;
                crate::server::apply_ops(canvas, &args.ops, &prepared, &sprites)
                    .map_err(|reason| step(format!("批量执行失败：{reason}")))?;
            }
            LogArgs::Undo(args) => {
                if args.steps == 0 {
                    return Err(step(
                        "undo 的 steps 必须 ≥ 1，服务端拒绝 0 步、也不会记录这种调用。".into(),
                    ));
                }
                let canvas = canvas
                    .as_mut()
                    .ok_or_else(|| step("该步之前没有 create_canvas 行。".into()))?;
                canvas
                    .undo(args.steps as usize)
                    .map_err(|err| step(format!("撤回失败：{err}")))?;
            }
        }
        let canvas = canvas.as_ref().expect("每条 op 行之后画布已就绪");
        let actual = crate::session_log::frame_sha256(&canvas.frame())
            .map_err(|reason| step(format!("画布哈希计算失败：{reason}")))?;
        if actual != op.after_sha256 {
            return Err(VerifyError::StepHash {
                seq,
                expected: op.after_sha256.clone(),
                actual,
            });
        }
    }
    let canvas = canvas.as_ref().expect("至少一行 create_canvas 的 op 行");
    let last_seq = ops.last().expect("至少一行 op").1.seq;
    let canvas_sha256 = crate::session_log::frame_sha256(&canvas.frame()).map_err(|reason| {
        VerifyError::Replay {
            seq: last_seq,
            reason: format!("画布哈希计算失败：{reason}"),
        }
    })?;
    let outcome = canvas
        .inspect(None, None, None, None)
        .map_err(|err| VerifyError::Replay {
            seq: last_seq,
            reason: format!("画布摘要计算失败：{err}"),
        })?;
    Ok(ReplaySummary {
        op_count: ops.len() as u64,
        canvas_sha256,
        width: outcome.width,
        height: outcome.height,
        used_colors: outcome.used_colors as u64,
        total_beads: outcome.total_beads as u64,
        counts: outcome
            .counts
            .iter()
            .map(|(code, count)| ((*code).to_string(), *count as u64))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `finalize` 行的字面构造器（各哈希字段随夹具变化，其余字段固定）。
    fn finalize_line(log_body_sha256: &str, canvas_sha256: &str, bfp_sha256: &str) -> String {
        format!(
            "{{\"type\":\"finalize\",\"exported_at_utc\":\"2025-12-29T09:20:01Z\",\
             \"canvas_sha256\":\"{canvas_sha256}\",\"bfp_sha256\":\"{bfp_sha256}\",\
             \"log_body_sha256\":\"{log_body_sha256}\",\"effective_ops\":4,\
             \"width\":2,\"height\":2,\"used_colors\":2,\"total_beads\":4,\
             \"counts\":{{\"F2\":1,\"H2\":3}}}}"
        )
    }

    /// 每行补 `\n` 拼出正文（正文哈希覆盖每行的换行符）。
    fn body_of(lines: &[&str]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    /// 夹具 A 的完整日志（正文 + `finalize`），正文哈希是独立实现钉死的
    /// [`BODY_A_SHA`]。
    fn fixture_a() -> String {
        format!(
            "{}{}",
            body_of(&[
                HEADER_LINE,
                OP_CREATE,
                OP_DRAW_F2,
                OP_UNDO,
                OP_DRAW_F2_AGAIN
            ]),
            finalize_line(BODY_A_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        )
    }

    /// T81 决策笔记钉死的 20 字节 `.bfp`（BFP1 格式契约手推字节）：2×2、
    /// 色表 [F2=139, H2=185]、raw 编码，格子符号 `01 02 02 02` 即 (0,0) 是
    /// F2、其余 H2 —— 对应 `canvas_sha256` = [`F2_AT0_SHA`]、字节哈希 =
    /// [`TRIO_BFP_SHA`]。替换一格豆子（(0,0) 的 F2 换成 H2）得到
    /// [`TAMPERED_BFP`]：解码矩阵是 2×2 全 H2（[`H2_ALL_SHA`]），字节哈希是
    /// 独立实现算出的 [`BFPT_SHA`]。
    const TRIO_BFP: [u8; 20] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x02, 0x00, 0x01, 0x01, 0x00, 0x02, 0x8B,
        0xB9, 0x01, 0x02, 0x02, 0x02,
    ];
    const TAMPERED_BFP: [u8; 20] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x02, 0x00, 0x01, 0x01, 0x00, 0x02, 0x8B,
        0xB9, 0x02, 0x02, 0x02, 0x02,
    ];
    const BFPT_SHA: &str = "28c83813d028668a7b9a74244a750d800e24cd22816bc9d98e8dcb6a56d3558a";

    /// 工具结果的文本块拼接（断言回显用）。
    fn tool_text(result: &rmcp::model::CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|block| block.as_text())
            .map(|text| text.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// #82 (T5) 验收：2000 步级长日志 —— 49 次历史 `undo`（每次都在日志深度
    /// 远超 16 步处按 16 步上限生效）+ 末尾超量撤回，每一步 `after_sha256` 逐格
    /// 逐比特复现，最终 `canvas_sha256` 与 `.bfp` 交叉核对一致（长日志验证证据）。
    #[tokio::test]
    async fn verify_log_replays_a_two_thousand_step_log_with_historical_undos() {
        let dir = tempfile::tempdir().unwrap();
        let (zst, bfp) = record_long_session(dir.path(), 2000).await;
        let plain_bytes = zstd::decode_all(std::fs::read(&zst).unwrap().as_slice()).unwrap();
        let text = std::str::from_utf8(&plain_bytes).unwrap();
        let rows = parse_rows(text).unwrap();
        let op_rows = rows
            .iter()
            .filter(|row| matches!(row.line, LogLine::Op(_)))
            .count() as u64;
        // 1 行 create + 2000 行 draw_batch + 49 行历史 undo + 1 行末尾超量 undo。
        assert_eq!(op_rows, 2051, "长日志行数");

        let report = verify_log(&zst, Some(&bfp)).expect("2000 步级长日志校验通过");
        assert_eq!(report.op_count, op_rows);
        assert!(report.bfp_checked);
    }

    /// 驱动一场长会话并落盘 bfp 三件套（真实 MCP 工具链记录）：`create_canvas`、
    /// `draws` 步 `draw_batch`（中文颜色名轮换，每 40 步撤 16 步做**历史 undo**）
    /// 与末尾一次超量撤回（按 16 步上限的实际生效步数记录）。
    async fn record_long_session(
        dir: &std::path::Path,
        draws: usize,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        use rmcp::handler::server::wrapper::Parameters;

        use crate::schema::{
            CreateCanvasRequest, DrawBatchRequest, DrawOp, DrawPixelsRequest, ExportOutput,
            PreviewMode, ReturnPreview, SaveImageRequest, UndoRequest,
        };
        use crate::server::PixelDraw;

        let server = PixelDraw::new(dir.to_path_buf());
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 16,
                height: 16,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: None,
                sprites: None,
                preview: Some(PreviewMode::None),
                context: None,
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true), "{}", tool_text(&created));

        // 只用三种中文颜色名（F2 正红留作篡改测试的「不可能值」）。
        let colors = ["纯黑", "雪白", "明黄"];
        for index in 0..draws {
            let drawn = server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: Some(PreviewMode::None),
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                        pixels: format!(
                            "{} {} {}",
                            index % 16,
                            (index / 16) % 16,
                            colors[index % colors.len()]
                        ),
                        brush: None,
                    })],
                }))
                .await
                .unwrap();
            assert_ne!(drawn.is_error, Some(true), "第 {} 笔", index + 1);
            // 历史 undo：此时日志深度远超 16 步上限；最后 40 笔窗口内不再
            // 中途撤回，给末尾的超量撤回留出可撤步骤。
            if index % 40 == 39 && index + 40 < draws {
                let undone = server
                    .undo(Parameters(UndoRequest { steps: Some(16) }))
                    .await
                    .unwrap();
                assert_ne!(undone.is_error, Some(true), "{}", tool_text(&undone));
            }
        }
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(20) }))
            .await
            .unwrap();
        assert_ne!(undone.is_error, Some(true), "{}", tool_text(&undone));

        let saved = server
            .save_image(Parameters(SaveImageRequest {
                filename: Some("long".into()),
                output: ExportOutput::Bfp,
                return_preview: Some(ReturnPreview::None),
            }))
            .await
            .unwrap();
        assert_ne!(saved.is_error, Some(true), "{}", tool_text(&saved));
        (dir.join("long.bflog.jsonl.zst"), dir.join("long.bfp"))
    }

    /// #82 (T5) 验收：200 步级长日志 —— 每 40 步的历史 `undo`（日志深度远超
    /// 16 步上限）与末尾超量撤回全部逐格精确复现（每步 `after_sha256` 全对）。
    /// 再把日志深处（seq=100）某步的 `args` 篡改成会话里不可能出现的 F2 正红
    /// 并重算正文哈希，`verify_log` 必须把**首个分叉**定位到那一步，期望哈希
    /// 就是原日志记录的 `after_sha256`（记录侧独立产出），实际值对不上。
    #[tokio::test]
    async fn verify_log_replays_a_two_hundred_step_log_and_reports_the_first_deep_divergence() {
        let dir = tempfile::tempdir().unwrap();
        let (zst, bfp) = record_long_session(dir.path(), 210).await;
        let plain_bytes = zstd::decode_all(std::fs::read(&zst).unwrap().as_slice()).unwrap();
        let text = String::from_utf8(plain_bytes.clone()).unwrap();

        // 干净日志：200 步级、带历史 undo，全部对上。
        let clean = verify_log(&zst, Some(&bfp)).expect("200 步级长日志校验通过");
        assert!(clean.bfp_checked);
        let rows = parse_rows(&text).unwrap();
        let op_rows = rows
            .iter()
            .filter(|row| matches!(row.line, LogLine::Op(_)))
            .count() as u64;
        assert_eq!(clean.op_count, op_rows);
        assert!(op_rows >= 200, "应达到 200 步级：{op_rows}");

        // 篡改 seq=100 的 args（正文哈希同步重算，冲过正文关）：首个分叉必须
        // 正好落在 seq=100。
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let mut target: usize = 0;
        let mut original_after = String::new();
        for (index, line) in lines.iter().enumerate() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["type"] == "op" && value["seq"] == 100 {
                assert_eq!(value["tool"], "draw_batch", "{line}");
                original_after = value["after_sha256"].as_str().unwrap().to_string();
                let mut tampered = value.clone();
                tampered["args"]["ops"][0]["pixels"] = "0 0 正红".into();
                lines[index] = serde_json::to_string(&tampered).unwrap();
                target = index;
                break;
            }
        }
        assert!(lines[target].contains("正红"), "篡改必须落到目标行");
        let body: String = lines[..lines.len() - 1]
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        let body_sha = crate::session_log::hex_sha256(body.as_bytes());
        let mut finalize: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        finalize["log_body_sha256"] = body_sha.into();
        *lines.last_mut().unwrap() = serde_json::to_string(&finalize).unwrap();
        let tampered_path = dir.path().join("tampered.bflog.jsonl");
        std::fs::write(&tampered_path, lines.join("\n").as_bytes()).unwrap();

        let err = verify_log(&tampered_path, Some(&bfp)).unwrap_err().error;
        let VerifyError::StepHash {
            seq,
            expected,
            actual,
        } = &err
        else {
            panic!("必须定位到某步哈希分叉：{err:?}");
        };
        assert_eq!(*seq, 100, "{err:?}");
        assert_eq!(
            expected, &original_after,
            "期望值 = 原日志记录的 after_sha256"
        );
        assert_ne!(actual, expected);
    }

    /// #82 (T5) 验收：完整会话 —— `create_canvas(ops)`（中文颜色名 + `context`）
    /// + 30 步以上 `draw_batch` + 多次 `undo`（含超过 16 步历史后的钳位撤回、
    /// 撤空后再撤的报错）+ 再绘制 + 中文颜色名归一 + **失败与 0 写入调用夹杂**，
    /// 全程走真实 MCP 工具记录链路，`save_image` 默认三件套落盘后
    /// `verify_log(--bfp)` 退出口径为通过：逐行 `after_sha256` 全对、最终
    /// `canvas_sha256` 与 manifest 对账、`.bfp` 字节哈希与解码矩阵交叉核对一致。
    /// 未压缩与 zstd 两种输入形态的结果逐字段一致。
    #[tokio::test]
    async fn verify_log_replays_an_acceptance_session_with_failed_and_zero_write_calls_mixed_in() {
        use rmcp::handler::server::wrapper::Parameters;

        use crate::schema::{
            CreateCanvasRequest, DrawBatchRequest, DrawOp, DrawPixelsRequest, GridRequest,
            PreviewMode, ReplaceColorRequest, ReturnPreview, SaveImageRequest, SpriteRequest,
            UndoRequest,
        };
        use crate::server::PixelDraw;
        use crate::shapes::SpriteDef;

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());

        // create_canvas：初始 ops（中文颜色名、`-` 清空）+ 私有 context。
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: Some(vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 正红 1 1 纯黑 2 2 -".into(),
                        brush: None,
                    }),
                    DrawOp::Grid(GridRequest {
                        x: 0,
                        y: 3,
                        legend: BTreeMap::from([("a".to_string(), "明黄".to_string())]),
                        rows: vec!["aa".to_string()],
                        scale: None,
                        flip_x: false,
                        flip_y: false,
                    }),
                ]),
                sprites: None,
                preview: Some(PreviewMode::None),
                context: Some(BTreeMap::from([
                    ("model".to_string(), serde_json::json!("m1")),
                    ("prompt".to_string(), serde_json::json!("画一只猫")),
                ])),
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true), "{}", tool_text(&created));

        // 32 步 draw_batch，夹杂失败 / 预校验拒绝 / 0 写入 / 模板摆放 / 中途 undo。
        let strokes = ["正红", "纯黑", "明黄", "雪白", "-", "中国红"];
        for index in 0..32usize {
            match index {
                5 => {
                    let bad = server
                        .draw_batch(Parameters(DrawBatchRequest {
                            sprites: None,
                            preview: Some(PreviewMode::None),
                            ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                                pixels: "0 0 彩虹".into(),
                                brush: None,
                            })],
                        }))
                        .await
                        .unwrap();
                    assert_eq!(bad.is_error, Some(true), "{}", tool_text(&bad));
                }
                10 => {
                    let rejected = server
                        .draw_batch(Parameters(DrawBatchRequest {
                            sprites: None,
                            preview: Some(PreviewMode::None),
                            ops: vec![],
                        }))
                        .await
                        .unwrap();
                    assert_eq!(rejected.is_error, Some(true), "{}", tool_text(&rejected));
                }
                15 => {
                    let quiet = server
                        .draw_batch(Parameters(DrawBatchRequest {
                            sprites: None,
                            preview: Some(PreviewMode::None),
                            ops: vec![DrawOp::ReplaceColor(ReplaceColorRequest {
                                from: Some("明黄".into()),
                                to: Some("明黄".into()),
                                map: None,
                                x0: None,
                                y0: None,
                                x1: None,
                                y1: None,
                            })],
                        }))
                        .await
                        .unwrap();
                    assert_ne!(quiet.is_error, Some(true), "{}", tool_text(&quiet));
                    assert!(
                        tool_text(&quiet).contains("共绘制 0 个格"),
                        "{}",
                        tool_text(&quiet)
                    );
                }
                20 => {
                    // 请求级模板（中文模板名）随行内联，重放器不靠跨行上下文。
                    let mut sprites = BTreeMap::new();
                    sprites.insert(
                        "心".to_string(),
                        SpriteDef {
                            legend: BTreeMap::from([("a".to_string(), "正红".to_string())]),
                            rows: vec!["aa".to_string(), "aa".to_string()],
                        },
                    );
                    let placed = server
                        .draw_batch(Parameters(DrawBatchRequest {
                            sprites: Some(sprites),
                            preview: Some(PreviewMode::None),
                            ops: vec![DrawOp::Sprite(SpriteRequest {
                                name: "心".into(),
                                x: 6,
                                y: 6,
                                scale: None,
                                rotate: None,
                                flip_x: false,
                                flip_y: false,
                                legend: BTreeMap::new(),
                            })],
                        }))
                        .await
                        .unwrap();
                    assert_ne!(placed.is_error, Some(true), "{}", tool_text(&placed));
                }
                25 => {
                    // 中途撤回：此时日志已超过 16 步历史。
                    let undone = server
                        .undo(Parameters(UndoRequest { steps: Some(2) }))
                        .await
                        .unwrap();
                    assert_ne!(undone.is_error, Some(true), "{}", tool_text(&undone));
                }
                _ => {}
            }
            let drawn = server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: Some(PreviewMode::None),
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                        pixels: format!(
                            "{} {} {}",
                            index % 8,
                            (index / 8) % 8,
                            strokes[index % strokes.len()]
                        ),
                        brush: None,
                    })],
                }))
                .await
                .unwrap();
            assert_ne!(drawn.is_error, Some(true), "第 {} 笔", index + 1);
        }

        // 多次 undo：先撤 3 步，再超量撤（按 16 步上限的实际生效步数记录），
        // 撤空后再撤报错、不记行。
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(3) }))
            .await
            .unwrap();
        assert_ne!(undone.is_error, Some(true), "{}", tool_text(&undone));
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(20) }))
            .await
            .unwrap();
        assert_ne!(undone.is_error, Some(true), "{}", tool_text(&undone));
        let empty = server.undo(Parameters(UndoRequest { steps: None })).await;
        assert_eq!(empty.unwrap().is_error, Some(true));

        // 再绘制 + 撤回一步。
        for color in ["正红", "纯黑"] {
            let redrawn = server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: Some(PreviewMode::None),
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                        pixels: format!("7 7 {color}"),
                        brush: None,
                    })],
                }))
                .await
                .unwrap();
            assert_ne!(redrawn.is_error, Some(true), "{}", tool_text(&redrawn));
        }
        let undone = server.undo(Parameters(UndoRequest { steps: None })).await;
        assert_ne!(undone.unwrap().is_error, Some(true));

        // save_image 导出 bfp 三件套（`.bfp` + `.bflog.jsonl.zst` + manifest）。
        let saved = server
            .save_image(Parameters(SaveImageRequest {
                filename: Some("session".into()),
                output: crate::schema::ExportOutput::Bfp,
                return_preview: Some(ReturnPreview::None),
            }))
            .await
            .unwrap();
        assert_ne!(saved.is_error, Some(true), "{}", tool_text(&saved));

        // 两种输入形态 + `--bfp` 交叉核对全部通过，且逐字段一致。
        let zst = dir.path().join("session.bflog.jsonl.zst");
        let bfp = dir.path().join("session.bfp");
        let plain_bytes = zstd::decode_all(std::fs::read(&zst).unwrap().as_slice()).unwrap();
        let plain = dir.path().join("session.bflog.jsonl");
        std::fs::write(&plain, &plain_bytes).unwrap();
        let from_compressed = verify_log(&zst, Some(&bfp)).expect("zstd 形态 + --bfp 校验通过");
        let from_plain = verify_log(&plain, Some(&bfp)).expect("未压缩形态 + --bfp 校验通过");
        assert_eq!(from_compressed, from_plain, "两种输入形态结果必须一致");
        assert!(from_compressed.bfp_checked);

        // 重放步数 = 日志里的 op 行数（长会话远超 16 步上限，无截断）。
        let text = std::str::from_utf8(&plain_bytes).unwrap();
        let rows = parse_rows(text).unwrap();
        let op_rows = rows
            .iter()
            .filter(|row| matches!(row.line, LogLine::Op(_)))
            .count() as u64;
        assert_eq!(from_compressed.op_count, op_rows, "{from_compressed:?}");
        assert!(op_rows > 36, "长会话应有 37 行以上 op：{op_rows}");

        // 最终画布哈希与 manifest 的 canvas_sha256 对账（导出侧的第三个独立点）。
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("session.manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            manifest["canvas_sha256"].as_str().unwrap(),
            from_compressed.canvas_sha256
        );
    }

    /// #82 (T5)：`--bfp` 全对 —— T81 钉死的 20 字节 `.bfp`（字节哈希
    /// [`TRIO_BFP_SHA`]）与重放终局（2×2 (0,0)=F2）逐比特一致时校验通过，
    /// 报告标记已做交叉核对（对 T13/T14 已落地的通过路径的契约确认）。
    #[test]
    fn verify_log_accepts_a_bfp_whose_bytes_and_decoded_matrix_both_match() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("pinned.bflog.jsonl");
        std::fs::write(&log, fixture_a().as_bytes()).unwrap();
        let bfp = dir.path().join("pinned.bfp");
        std::fs::write(&bfp, TRIO_BFP).unwrap();

        let report = verify_log(&log, Some(&bfp)).expect("字节哈希与解码矩阵都对得上");
        assert!(report.bfp_checked, "{report:?}");
        assert_eq!(report.op_count, 4);
        assert_eq!(report.canvas_sha256, F2_AT0_SHA);

        // 不带 `--bfp` 的同一份日志也通过，只是不做交叉核对。
        let without = verify_log(&log, None).expect("不带 --bfp 同样通过");
        assert!(!without.bfp_checked, "{without:?}");
    }

    /// #82 (T5)：字节哈希对上之后，还要 `bfp::decode_bfp` 解码核对解码矩阵的
    /// `canvas_sha256` —— 夹具的 `finalize.bfp_sha256` 就是篡改后 `.bfp` 的真实
    /// 字节哈希（[`BFPT_SHA`]），字节关通过后：解码矩阵是 2×2 全 H2
    /// （[`H2_ALL_SHA`]），`finalize.canvas_sha256` 却声称 2×2 (0,0)=F2
    /// （[`F2_AT0_SHA`]），必须报期望 / 实际。
    #[test]
    fn verify_log_cross_checks_the_decoded_bfp_matrix_against_the_final_canvas() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("replaced-bead.bflog.jsonl");
        let text = format!(
            "{}{}",
            body_of(&[
                HEADER_LINE,
                OP_CREATE,
                OP_DRAW_F2,
                OP_UNDO,
                OP_DRAW_F2_AGAIN
            ]),
            finalize_line(BODY_A_SHA, F2_AT0_SHA, BFPT_SHA)
        );
        std::fs::write(&log, text.as_bytes()).unwrap();
        let tampered = dir.path().join("tampered.bfp");
        std::fs::write(&tampered, TAMPERED_BFP).unwrap();

        let err = verify_log(&log, Some(&tampered)).unwrap_err().error;
        assert!(
            matches!(
                &err,
                VerifyError::BfpCanvas { expected, actual }
                    if expected == F2_AT0_SHA && actual == H2_ALL_SHA
            ),
            "解码矩阵必须报期望 / 实际 canvas_sha256：{err:?}"
        );
        let message = err.message();
        assert!(message.contains(F2_AT0_SHA), "{message}");
        assert!(message.contains(H2_ALL_SHA), "{message}");
    }

    /// #82 (T5)：`--bfp` 先对文件字节复算 `bfp_sha256` 对 `finalize.bfp_sha256`
    /// —— 缺失 / 不可读单独报路径与原因；替换一格豆子的 `.bfp`（字节哈希 =
    /// 独立实现钉死的 [`BFPT_SHA`]）报期望 / 实际哈希。
    #[test]
    fn verify_log_rejects_a_bfp_with_a_read_failure_or_the_wrong_byte_hash() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("pinned.bflog.jsonl");
        std::fs::write(&log, fixture_a().as_bytes()).unwrap();

        let missing = dir.path().join("missing.bfp");
        let err = verify_log(&log, Some(&missing)).unwrap_err().error;
        assert!(
            matches!(&err, VerifyError::BfpUnreadable { .. }),
            ".bfp 缺失必须单独归类：{err:?}"
        );
        assert!(err.message().contains("missing.bfp"), "{}", err.message());

        let tampered = dir.path().join("tampered.bfp");
        std::fs::write(&tampered, TAMPERED_BFP).unwrap();
        let err = verify_log(&log, Some(&tampered)).unwrap_err().error;
        assert!(
            matches!(
                &err,
                VerifyError::BfpHash { expected, actual }
                    if expected == TRIO_BFP_SHA && actual == BFPT_SHA
            ),
            "字节哈希必须报期望 / 实际：{err:?}"
        );
        let message = err.message();
        assert!(message.contains(TRIO_BFP_SHA), "{message}");
        assert!(message.contains(BFPT_SHA), "{message}");
    }

    /// #82 (T5)：`pixeldraw_version` / `git_commit` 不一致只输出版本警告、**继续**
    /// 像素重放 —— 夹具把版本改成 `9.9.9`（正文哈希按新正文修正），报告里出现
    /// 该版本号的警告行，重放 4 步照常全对；版本完全一致的钉死会话则一条版本
    /// 警告都没有。
    #[test]
    fn verify_log_warns_on_version_mismatches_and_still_replays() {
        let foreign_version = format!(
            "{}{}",
            body_of(&[HEADER_V9, OP_CREATE, OP_DRAW_F2, OP_UNDO, OP_DRAW_F2_AGAIN]),
            finalize_line(BODY_C_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old-version.bflog.jsonl");
        std::fs::write(&path, foreign_version.as_bytes()).unwrap();
        let report = verify_log(&path, None).expect("版本不一致只警告、不失败");
        assert_eq!(report.op_count, 4, "重放必须继续到底：{report:?}");
        assert_eq!(report.canvas_sha256, F2_AT0_SHA);
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("pixeldraw_version") && warning.contains("9.9.9")),
            "必须点名不一致的版本：{:?}",
            report.warnings
        );

        // 版本完全一致的钉死会话：一条版本警告都不该有（git 提交的警告不受
        // 本断言约束，取决于构建环境是否注入了真实提交号）。
        let pinned = dir.path().join("pinned.bflog.jsonl");
        std::fs::write(&pinned, fixture_a().as_bytes()).unwrap();
        let clean = verify_log(&pinned, None).expect("钉死会话校验通过");
        assert!(
            clean
                .warnings
                .iter()
                .all(|w| !w.contains("pixeldraw_version")),
            "版本一致不该有版本警告：{:?}",
            clean.warnings
        );
    }

    /// #82 (T5)：钉死会话（4 步：create + 画 F2 + undo + 再画）在未压缩
    /// `.bflog.jsonl` 与 zstd `.bflog.jsonl.zst` 两种输入形态下校验结果逐字段
    /// 一致；每步 `after_sha256` 对上独立字面向量，报告重放步数与最终画布
    /// 哈希。输入形态按 zstd 魔数识别，与扩展名无关；坏的 zstd 流单独报解压
    /// 失败。
    #[test]
    fn verify_log_replays_a_pinned_session_identically_in_plain_and_compressed_forms() {
        let dir = tempfile::tempdir().unwrap();
        let text = fixture_a();
        let plain = dir.path().join("pinned.bflog.jsonl");
        std::fs::write(&plain, text.as_bytes()).unwrap();
        let compressed = dir.path().join("pinned.bflog.jsonl.zst");
        std::fs::write(&compressed, zstd::encode_all(text.as_bytes(), 3).unwrap()).unwrap();
        // 扩展名互换也不影响识别（魔数优先）。
        let swapped = dir.path().join("swapped.jsonl");
        std::fs::write(&swapped, zstd::encode_all(text.as_bytes(), 3).unwrap()).unwrap();

        let from_plain = verify_log(&plain, None).expect("未压缩形态校验通过");
        let from_compressed = verify_log(&compressed, None).expect("压缩形态校验通过");
        let from_swapped = verify_log(&swapped, None).expect("魔数识别不受扩展名影响");
        assert_eq!(from_plain, from_compressed, "两种输入形态的结果必须一致");
        assert_eq!(from_plain, from_swapped, "形态识别只看 zstd 魔数");
        assert_eq!(from_plain.op_count, 4, "{from_plain:?}");
        assert_eq!(from_plain.canvas_sha256, F2_AT0_SHA);
        assert!(!from_plain.bfp_checked);

        // 带 zstd 魔数但内容坏掉的文件：清晰的解压失败，不装作 JSONL。
        let corrupt = dir.path().join("corrupt.bflog.jsonl.zst");
        std::fs::write(&corrupt, [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x01]).unwrap();
        let err = verify_log(&corrupt, None).unwrap_err().error;
        assert!(
            matches!(&err, VerifyError::Decompress { .. }),
            "坏 zstd 必须报解压失败：{err:?}"
        );
        assert!(err.message().contains("解压"), "{}", err.message());
    }

    /// #82 (T5)：收尾核对 —— 重放到的最终 `canvas_sha256` 必须等于
    /// `finalize.canvas_sha256`；整份日志逐行一致、只有 `finalize` 声称的成品
    /// 哈希被改成 2×2 全 H2 的钉死值时，报期望 / 实际两个独立字面向量。
    #[test]
    fn verify_log_rejects_a_final_canvas_hash_that_disagrees_with_the_replay() {
        let lying = format!(
            "{}{}",
            body_of(&[
                HEADER_LINE,
                OP_CREATE,
                OP_DRAW_F2,
                OP_UNDO,
                OP_DRAW_F2_AGAIN
            ]),
            finalize_line(BODY_A_SHA, H2_ALL_SHA, TRIO_BFP_SHA)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lying-finalize.bflog.jsonl");
        std::fs::write(&path, lying.as_bytes()).unwrap();
        let err = verify_log(&path, None).unwrap_err().error;
        assert!(
            matches!(
                &err,
                VerifyError::FinalHash { expected, actual }
                    if expected == H2_ALL_SHA && actual == F2_AT0_SHA
            ),
            "最终画布哈希必须报期望 / 实际：{err:?}"
        );
        let message = err.message();
        assert!(message.contains(H2_ALL_SHA), "{message}");
        assert!(message.contains(F2_AT0_SHA), "{message}");
    }

    /// #82 (T5)：逐行重放核对 —— 被篡改的 `args`（第 2 步的画笔从 F2 改成 H7，
    /// 正文哈希已按新正文修正）让重放在**首个分叉**报出 `seq` 与期望 / 实际
    /// 哈希；两个哈希都是 T3 决策笔记里独立钉死的字面向量。
    #[test]
    fn verify_log_reports_the_first_diverging_seq_with_expected_and_actual_hashes() {
        let tampered = format!(
            "{}{}",
            body_of(&[
                HEADER_LINE,
                OP_CREATE,
                OP_DRAW_H7,
                OP_UNDO,
                OP_DRAW_F2_AGAIN
            ]),
            finalize_line(BODY_B_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("diverged.bflog.jsonl");
        std::fs::write(&path, tampered.as_bytes()).unwrap();
        let err = verify_log(&path, None).unwrap_err().error;
        assert!(
            matches!(
                &err,
                VerifyError::StepHash { seq, expected, actual }
                    if *seq == 2 && expected == F2_AT0_SHA && actual == H7_AT0_SHA
            ),
            "必须报首个分叉 seq=2 与期望 / 实际哈希：{err:?}"
        );
        let message = err.message();
        assert!(message.contains("seq=2"), "{message}");
        assert!(message.contains(F2_AT0_SHA), "{message}");
        assert!(message.contains(H7_AT0_SHA), "{message}");
    }

    /// #82 (T5)：`palette_packs` 的 `pack_id` / `version` / `sha256` 与当前唯一
    /// 的 mard-221 色卡包不一致时**直接失败、不进入重放** —— 夹具同时把第 2
    /// 步改成必然分叉的画笔（重放会先报 `seq=2` 哈希不符），断言却只允许报
    /// 色卡包错误，正是钉住这个校验顺序。
    #[test]
    fn verify_log_fails_on_a_foreign_palette_pack_before_replaying_anything() {
        const HEADER_BAD_PALETTE: &str = concat!(
            "{\"type\":\"header\",\"schema_version\":1,",
            "\"session_id\":\"1767000000123-7-1\",",
            "\"pixeldraw_version\":\"0.3.0\",\"git_commit\":\"unknown\",",
            "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
            "\"sha256\":\"0000000000000000000000000000000000000000000000000000000000000000\"}],",
            "\"created_at_utc\":\"2025-12-29T09:20:00Z\"}"
        );
        let foreign = format!(
            "{}{}",
            body_of(&[
                HEADER_BAD_PALETTE,
                OP_CREATE,
                OP_DRAW_H7,
                OP_UNDO,
                OP_DRAW_F2_AGAIN
            ]),
            finalize_line(BODY_D_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foreign-pack.bflog.jsonl");
        std::fs::write(&path, foreign.as_bytes()).unwrap();
        let err = verify_log(&path, None).unwrap_err().error;
        assert!(
            matches!(&err, VerifyError::PalettePack { .. }),
            "色卡包不一致必须在重放之前失败（重放会先报 seq=2 分叉）：{err:?}"
        );
        let message = err.message();
        assert!(message.contains("色卡包"), "{message}");
        assert!(message.contains("mard-221"), "{message}");
    }

    /// #82 (T5)：正文哈希 —— `finalize` 之前全部 UTF-8 行（含每行 `\n`）的
    /// 字节哈希必须等于 `finalize.log_body_sha256`。改一个字节（这里只动
    /// `session_id` 的末位）就报期望 / 实际哈希；两者都是独立实现（.NET
    /// SHA256）对字面正文算出的钉死值。
    #[test]
    fn verify_log_rejects_a_tampered_body_via_the_finalize_hash() {
        const HEADER_TAMPERED: &str = concat!(
            "{\"type\":\"header\",\"schema_version\":1,",
            "\"session_id\":\"1767000000123-7-2\",",
            "\"pixeldraw_version\":\"0.3.0\",\"git_commit\":\"unknown\",",
            "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
            "\"sha256\":\"a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a\"}],",
            "\"created_at_utc\":\"2025-12-29T09:20:00Z\"}"
        );
        let tampered = format!(
            "{}{}",
            body_of(&[
                HEADER_TAMPERED,
                OP_CREATE,
                OP_DRAW_F2,
                OP_UNDO,
                OP_DRAW_F2_AGAIN
            ]),
            // 正文被改过，`finalize` 仍声称是未改动正文的哈希。
            finalize_line(BODY_A_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tampered.bflog.jsonl");
        std::fs::write(&path, tampered.as_bytes()).unwrap();
        let err = verify_log(&path, None).unwrap_err().error;
        assert!(
            matches!(
                &err,
                VerifyError::BodyHash { expected, actual }
                    if expected == BODY_A_SHA && actual == BODY_E_SHA
            ),
            "正文哈希必须报期望 / 实际：{err:?}"
        );
        let message = err.message();
        assert!(message.contains(BODY_A_SHA), "{message}");
        assert!(message.contains(BODY_E_SHA), "{message}");
    }

    /// #82 (T5)：结构校验的字面夹具 —— 行文本与 T3/T4 决策笔记里由独立实现
    /// （.NET SHA256）钉死的哈希字面量配套，不是由被测实现回算的。
    /// 独立实现（.NET SHA256）对字面正文算出的钉死哈希（含每行 `\n`）。
    /// #83 (T6)：夹具里 `pixeldraw_version` 随包版本升到 0.3.0 后，覆盖正文
    /// 哈希的 BODY_A / BODY_B / BODY_D / BODY_E 由同一独立实现重算钉死
    /// （BODY_C 的正文含 `9.9.9` 版本夹具，不受版本升级影响、原值保留）。
    const BODY_A_SHA: &str = "5c45e5176bb1e75866801229f7711c67b45b244846f1717831404a3b4b70c91e";
    const BODY_B_SHA: &str = "03e254cbdaabc10732bd9aa07f3dec8e3d4439f036cfe7ef3e7bacbb0311dd6c";
    const BODY_C_SHA: &str = "087fc61bf64c56a7e9c5bd3dcc4fd6f7744211496ebf581840214e46583c2f9f";
    const BODY_D_SHA: &str = "b7cf7fca12a6b7201facd470efc08cdb8cf7ea216d5e11fcc5785e8e6c18ea4a";
    const BODY_E_SHA: &str = "2e0f1f061d6203a34e18c9301b7e00f52b20a5f9f025febd07063f1d820f0f0c";
    /// 独立字面向量：2×2 全 H2、2×2 (0,0)=F2（T3 决策笔记的 canvas_sha256 表）
    /// 与 T81 钉死的 20 字节 `.bfp` 的字节哈希。
    const H2_ALL_SHA: &str = "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61";
    const F2_AT0_SHA: &str = "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30";
    const H7_AT0_SHA: &str = "f256a242593665346a95de9db9aa78bf8d7b4d5d817e28b42ba65cdc2298a932";
    const TRIO_BFP_SHA: &str = "8829b4d3db7904487d29154c26b203571666e78ca6518c05f7df0f958727cc07";

    const HEADER_LINE: &str = concat!(
        "{\"type\":\"header\",\"schema_version\":1,",
        "\"session_id\":\"1767000000123-7-1\",",
        "\"pixeldraw_version\":\"0.3.0\",\"git_commit\":\"unknown\",",
        "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
        "\"sha256\":\"a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a\"}],",
        "\"created_at_utc\":\"2025-12-29T09:20:00Z\"}"
    );
    /// 同一个 header，只把 `pixeldraw_version` 换成 `9.9.9`：版本警告夹具。
    const HEADER_V9: &str = concat!(
        "{\"type\":\"header\",\"schema_version\":1,",
        "\"session_id\":\"1767000000123-7-1\",",
        "\"pixeldraw_version\":\"9.9.9\",\"git_commit\":\"unknown\",",
        "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
        "\"sha256\":\"a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a\"}],",
        "\"created_at_utc\":\"2025-12-29T09:20:00Z\"}"
    );
    const OP_CREATE: &str = concat!(
        "{\"type\":\"op\",\"seq\":1,\"ts_ms\":1767000000123,\"tool\":\"create_canvas\",",
        "\"args\":{\"width\":2,\"height\":2,\"background\":\"white\"},\"changed_cells\":4,",
        "\"after_sha256\":\"a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61\"}"
    );
    const OP_DRAW_H7: &str = concat!(
        "{\"type\":\"op\",\"seq\":2,\"ts_ms\":1767000000456,\"tool\":\"draw_batch\",",
        "\"args\":{\"ops\":[{\"type\":\"pixels\",\"pixels\":\"0 0 H7\"}]},\"changed_cells\":1,",
        "\"after_sha256\":\"7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30\"}"
    );
    const OP_DRAW_F2: &str = concat!(
        "{\"type\":\"op\",\"seq\":2,\"ts_ms\":1767000000456,\"tool\":\"draw_batch\",",
        "\"args\":{\"ops\":[{\"type\":\"pixels\",\"pixels\":\"0 0 F2\"}]},\"changed_cells\":1,",
        "\"after_sha256\":\"7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30\"}"
    );
    const OP_UNDO: &str = concat!(
        "{\"type\":\"op\",\"seq\":3,\"ts_ms\":1767000000789,\"tool\":\"undo\",",
        "\"args\":{\"steps\":1},\"changed_cells\":1,",
        "\"after_sha256\":\"a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61\"}"
    );
    const OP_DRAW_F2_AGAIN: &str = concat!(
        "{\"type\":\"op\",\"seq\":4,\"ts_ms\":1767000001000,\"tool\":\"draw_batch\",",
        "\"args\":{\"ops\":[{\"type\":\"pixels\",\"pixels\":\"0 0 F2\"}]},\"changed_cells\":1,",
        "\"after_sha256\":\"7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30\"}"
    );

    /// #82 (T5)：结构校验 —— 行类型与必需字段、首行必须是 `header`、`header`
    /// 唯一、`finalize` 恰好一行且在末尾、至少一行 `op`、`seq` 从 1 连续、
    /// `tool` 与 `args` 形状一致；每种畸形都报出失败行号与清晰原因，非 UTF-8
    /// 字节流归入同一类。期望的行号与原因是票面规则，不是实现回算值。
    #[test]
    fn verify_log_rejects_malformed_structures_with_the_failing_line_and_reason() {
        let gap = "{\"type\":\"op\",\"seq\":3,\"ts_ms\":1,\"tool\":\"draw_batch\",\
                   \"args\":{\"ops\":[{\"type\":\"pixels\",\"pixels\":\"0 0 F2\"}]},\
                   \"changed_cells\":1,\"after_sha256\":\"aa\"}";
        let mismatch = "{\"type\":\"op\",\"seq\":1,\"ts_ms\":1,\"tool\":\"undo\",\
                        \"args\":{\"width\":2,\"height\":2,\"background\":\"white\"},\
                        \"changed_cells\":1,\"after_sha256\":\"aa\"}";
        let finalize = "{\"type\":\"finalize\",\"exported_at_utc\":\"2025-12-29T09:20:01Z\",\
                        \"canvas_sha256\":\"aa\",\"bfp_sha256\":\"bb\",\"log_body_sha256\":\"cc\",\
                        \"effective_ops\":1,\"width\":2,\"height\":2,\"used_colors\":1,\
                        \"total_beads\":4,\"counts\":{\"H2\":4}}";
        let cases: Vec<(String, Option<usize>, &str)> = vec![
            (
                format!("{HEADER_LINE}\nnot json\n"),
                Some(2),
                "不是合法的日志行",
            ),
            (
                format!("{HEADER_LINE}\n{{\"type\":\"bogus\"}}\n"),
                Some(2),
                "不是合法的日志行",
            ),
            (
                format!("{OP_CREATE}\n{finalize}\n"),
                Some(1),
                "第 1 行必须是 header",
            ),
            (
                format!("{HEADER_LINE}\n{HEADER_LINE}\n{OP_CREATE}\n{finalize}\n"),
                Some(2),
                "header 只能有一行",
            ),
            (
                format!("{HEADER_LINE}\n{OP_CREATE}\n"),
                None,
                "缺少 finalize 行",
            ),
            (
                format!("{HEADER_LINE}\n{OP_CREATE}\n{finalize}\n{OP_CREATE}\n"),
                Some(4),
                "finalize 必须恰好一行且在末尾",
            ),
            (
                format!("{HEADER_LINE}\n{OP_CREATE}\n{gap}\n{finalize}\n"),
                Some(3),
                "seq 必须从 1 连续递增",
            ),
            (
                format!("{HEADER_LINE}\n{mismatch}\n{finalize}\n"),
                Some(2),
                "与 args",
            ),
            (
                format!("{HEADER_LINE}\n{finalize}\n"),
                None,
                "没有任何 op 行",
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (index, (text, line, reason)) in cases.into_iter().enumerate() {
            let path = dir.path().join(format!("case-{index}.bflog.jsonl"));
            std::fs::write(&path, text.as_bytes()).unwrap();
            let err = verify_log(&path, None).unwrap_err().error;
            let VerifyError::Structure {
                line: got_line,
                reason: got_reason,
            } = &err
            else {
                panic!("必须归到结构错误：{err:?}");
            };
            assert_eq!(*got_line, line, "第 {index} 例的失败行号：{got_reason}");
            assert!(
                got_reason.contains(reason),
                "第 {index} 例的原因应含「{reason}」：{got_reason}"
            );
        }

        // 非 UTF-8 字节流：不是合法的日志文本，同样清晰报错。
        let path = dir.path().join("bad-utf8.bflog.jsonl");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let err = verify_log(&path, None).unwrap_err().error;
        assert!(
            err.message().contains("UTF-8"),
            "非 UTF-8 应点名编码问题：{}",
            err.message()
        );
    }

    /// #82 (T5)：日志缺失 / 不可读是独立的失败类别 —— 文案点名文件路径与
    /// 底层原因，不吞掉 `std::io` 的错误信息。
    #[test]
    fn verify_log_reports_a_missing_log_file_with_its_path_and_reason() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.bflog.jsonl");
        let err = verify_log(&missing, None).unwrap_err().error;
        assert!(
            matches!(err, VerifyError::LogUnreadable { .. }),
            "缺失日志必须归到 LogUnreadable：{err:?}"
        );
        let message = err.message();
        assert!(message.contains("无法读取日志文件"), "{message}");
        assert!(message.contains("nope.bflog.jsonl"), "{message}");
    }

    /// 把最后一个 `finalize` 行里的一处字面替换掉；正文与正文哈希原样保留
    /// （`finalize` 不在 `log_body_sha256` 的覆盖范围内）。
    fn tamper_finalize(text: &str, from: &str, to: &str) -> String {
        let (body, finalize) = text.rsplit_once('\n').expect("正文 + finalize 行");
        assert!(
            finalize.contains(from),
            "finalize 里没有「{from}」：{finalize}"
        );
        format!("{body}\n{}", finalize.replacen(from, to, 1))
    }

    /// 用给定 `header` + `op` 行拼一份日志，正文哈希按实际字节算好填进
    /// `finalize`（只用于「结构之后、重放之前」的拒绝路径夹具）。
    fn log_with_valid_body_hash(header: &str, ops: &[&str]) -> String {
        let mut lines: Vec<String> = vec![header.to_string()];
        lines.extend(ops.iter().map(|line| line.to_string()));
        let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let body_sha = crate::session_log::hex_sha256(body.as_bytes());
        format!(
            "{body}{}",
            finalize_line(&body_sha, F2_AT0_SHA, TRIO_BFP_SHA)
        )
    }

    /// #82 (T5)：解压上限 —— 流式解码 + `take(limit + 1)` 让一份几 KB 的 zstd
    /// 炸弹在超限处立刻失败；未压缩形态同样封顶。测试用很小的上限，毫秒级。
    #[test]
    fn decode_log_bytes_bounds_the_decompressed_size() {
        let text = vec![b'a'; 64 * 1024];
        let compressed = zstd::encode_all(text.as_slice(), 3).unwrap();
        assert!(
            compressed.len() < 1024,
            "夹具本身要足够小：{} 字节",
            compressed.len()
        );

        let err = decode_log_bytes_with_limit(&compressed, 1024).unwrap_err();
        assert!(
            matches!(err, VerifyError::TooLarge { limit } if limit == 1024),
            "压缩炸弹必须在超限处失败：{err:?}"
        );
        assert!(err.message().contains("256") || err.message().contains("上限"));

        // 上限足够：原样解出全部内容（恰好等于上限也合法）。
        assert_eq!(
            decode_log_bytes_with_limit(&compressed, 64 * 1024).unwrap(),
            text
        );
        // 未压缩形态同样封顶。
        let err = decode_log_bytes_with_limit(&text, 1024).unwrap_err();
        assert!(
            matches!(err, VerifyError::TooLarge { .. }),
            "未压缩形态也要封顶：{err:?}"
        );
        assert_eq!(
            decode_log_bytes_with_limit(&text, 64 * 1024).unwrap().len(),
            64 * 1024
        );
        // 生产入口的上限常量是 256 MiB。
        assert_eq!(MAX_LOG_BYTES, 256 * 1024 * 1024);
    }

    /// #82 (T5)：`header.schema_version` 只接受 1 —— 别的版本的行语义没有
    /// 契约，在正文哈希与重放之前就按结构错误拒绝。
    #[test]
    fn verify_log_rejects_a_foreign_schema_version() {
        let text = fixture_a().replacen("\"schema_version\":1,", "\"schema_version\":2,", 1);
        assert!(text.contains("\"schema_version\":2"), "{text}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schema-v2.bflog.jsonl");
        std::fs::write(&path, text.as_bytes()).unwrap();
        let err = verify_log(&path, None).unwrap_err().error;
        let VerifyError::Structure {
            line: Some(1),
            reason,
        } = &err
        else {
            panic!("schema_version 必须归到第 1 行的结构错误：{err:?}");
        };
        assert!(reason.contains("schema_version"), "{reason}");
        assert!(reason.contains("实际 2"), "{reason}");
    }

    /// #82 (T5)：`palette_packs[0].name` 也是色卡包门禁的一部分 —— 四元组里
    /// 的 `name` 被改成 `mard-220`（`pack_id` / `version` / `sha256` 全对）也
    /// 必须在重放之前失败。
    #[test]
    fn verify_log_rejects_a_palette_pack_whose_name_disagrees() {
        let header = HEADER_LINE.replace("\"name\":\"mard-221\"", "\"name\":\"mard-220\"");
        assert!(header.contains("mard-220"), "{header}");
        let text =
            log_with_valid_body_hash(&header, &[OP_CREATE, OP_DRAW_F2, OP_UNDO, OP_DRAW_F2_AGAIN]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrong-name.bflog.jsonl");
        std::fs::write(&path, text.as_bytes()).unwrap();
        let err = verify_log(&path, None).unwrap_err().error;
        assert!(
            matches!(&err, VerifyError::PalettePack { .. }),
            "色卡包 name 不一致必须单独归类：{err:?}"
        );
        let message = err.message();
        assert!(message.contains("mard-220"), "{message}");
        assert!(message.contains("mard-221"), "{message}");
    }

    /// #82 (T5)：`finalize` 的每一项统计摘要都对照重放画面 —— `effective_ops` /
    /// `width` / `height` / `used_colors` / `total_beads` / `counts`（值 + 顺序）。
    /// 正文与正文哈希原样保留，只有 `finalize` 被改，全部必须报期望 / 实际。
    #[test]
    fn verify_log_rejects_tampering_with_every_finalize_summary_field() {
        // (篡改前, 篡改后, 字段名, 期望片段, 实际片段)
        let cases: [(&str, &str, &str, &str, &str); 7] = [
            (
                "\"effective_ops\":4",
                "\"effective_ops\":3",
                "effective_ops",
                "4",
                "3",
            ),
            ("\"width\":2", "\"width\":3", "width", "2", "3"),
            ("\"height\":2", "\"height\":1", "height", "2", "1"),
            (
                "\"used_colors\":2",
                "\"used_colors\":3",
                "used_colors",
                "2",
                "3",
            ),
            (
                "\"total_beads\":4",
                "\"total_beads\":5",
                "total_beads",
                "4",
                "5",
            ),
            // 值被改：同一个键序、不同的数量。
            (
                "\"counts\":{\"F2\":1,\"H2\":3}",
                "\"counts\":{\"F2\":2,\"H2\":2}",
                "counts",
                "F2:1、H2:3",
                "F2:2、H2:2",
            ),
            // 只是顺序被改（键值全都一样）：冻结的色卡包顺序也必须逐位一致。
            (
                "\"counts\":{\"F2\":1,\"H2\":3}",
                "\"counts\":{\"H2\":3,\"F2\":1}",
                "counts",
                "F2:1、H2:3",
                "H2:3、F2:1",
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (index, (from, to, field, expected, actual)) in cases.into_iter().enumerate() {
            let text = tamper_finalize(&fixture_a(), from, to);
            let path = dir.path().join(format!("finalize-{index}.bflog.jsonl"));
            std::fs::write(&path, text.as_bytes()).unwrap();
            let err = verify_log(&path, None).unwrap_err().error;
            let VerifyError::FinalizeSummary {
                field: got_field,
                expected: got_expected,
                actual: got_actual,
            } = &err
            else {
                panic!("{field} 篡改必须报 FinalizeSummary：{err:?}");
            };
            assert_eq!(*got_field, field);
            assert_eq!(got_expected, expected, "{field}");
            assert_eq!(got_actual, actual, "{field}");
            let message = err.message();
            assert!(message.contains(field), "{message}");
            assert!(message.contains(expected), "{message}");
            assert!(message.contains(actual), "{message}");
        }

        // 未篡改的夹具本身仍然通过（保证上面的失败都来自那一处改动）。
        let clean = dir.path().join("clean.bflog.jsonl");
        std::fs::write(&clean, fixture_a().as_bytes()).unwrap();
        verify_log(&clean, None).expect("未篡改的夹具必须通过");
    }

    /// #82 (T5)：服务端不可能记录下来的调用在重放前单独拒绝 —— `create_canvas`
    /// 不在第 1 步、`background: empty` 与 `background_color` 同时出现、
    /// `undo` 的 `steps = 0`。
    #[test]
    fn verify_log_rejects_server_illegal_operations_before_replaying_them() {
        let second_create = OP_CREATE.replacen("\"seq\":1", "\"seq\":2", 1);
        let conflict = concat!(
            "{\"type\":\"op\",\"seq\":1,\"ts_ms\":1767000000123,\"tool\":\"create_canvas\",",
            "\"args\":{\"width\":2,\"height\":2,\"background\":\"empty\",",
            "\"background_color\":\"F2\"},\"changed_cells\":0,\"after_sha256\":\"aa\"}"
        );
        let zero_undo = concat!(
            "{\"type\":\"op\",\"seq\":2,\"ts_ms\":1767000000789,\"tool\":\"undo\",",
            "\"args\":{\"steps\":0},\"changed_cells\":0,\"after_sha256\":\"aa\"}"
        );

        let cases: [(&str, &[&str], u64, &str); 3] = [
            (
                "create-not-first",
                &[OP_CREATE, &second_create],
                2,
                "第 1 步",
            ),
            (
                "empty-with-background-color",
                &[conflict],
                1,
                "background_color",
            ),
            ("zero-step-undo", &[OP_CREATE, zero_undo], 2, "steps"),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (name, ops, expected_seq, expected_reason) in cases {
            let text = log_with_valid_body_hash(HEADER_LINE, ops);
            let path = dir.path().join(format!("{name}.bflog.jsonl"));
            std::fs::write(&path, text.as_bytes()).unwrap();
            let err = verify_log(&path, None).unwrap_err().error;
            let VerifyError::Replay { seq, reason } = &err else {
                panic!("{name} 必须在重放阶段被拒绝：{err:?}");
            };
            assert_eq!(*seq, expected_seq, "{name}");
            assert!(
                reason.contains(expected_reason),
                "{name} 应点名「{expected_reason}」：{reason}"
            );
        }
    }

    /// #82 (T5)：版本警告与失败共存 —— 结构校验通过后就算出版本警告；后续
    /// 正文哈希 / 重放失败时，失败对象仍带着警告，CLI 因此不会丢掉它。
    #[test]
    fn a_failed_verification_still_reports_the_version_warnings() {
        let dir = tempfile::tempdir().unwrap();

        // 正文哈希不符。
        let stale = format!(
            "{}{}",
            body_of(&[HEADER_V9, OP_CREATE, OP_DRAW_F2, OP_UNDO, OP_DRAW_F2_AGAIN]),
            finalize_line(BODY_A_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let path = dir.path().join("body-hash.bflog.jsonl");
        std::fs::write(&path, stale.as_bytes()).unwrap();
        let failure = verify_log(&path, None).unwrap_err();
        assert!(
            matches!(&failure.error, VerifyError::BodyHash { .. }),
            "{failure:?}"
        );
        assert!(
            failure
                .warnings
                .iter()
                .any(|warning| warning.contains("9.9.9")),
            "失败也必须带出版本警告：{:?}",
            failure.warnings
        );

        // 重放失败（篡改 args 并重算正文哈希，冲过正文关后死在 seq=2）。
        let tampered = log_with_valid_body_hash(
            HEADER_V9,
            &[OP_CREATE, OP_DRAW_H7, OP_UNDO, OP_DRAW_F2_AGAIN],
        );
        let path = dir.path().join("replay.bflog.jsonl");
        std::fs::write(&path, tampered.as_bytes()).unwrap();
        let failure = verify_log(&path, None).unwrap_err();
        assert!(
            matches!(&failure.error, VerifyError::StepHash { seq: 2, .. }),
            "{failure:?}"
        );
        assert!(
            failure
                .warnings
                .iter()
                .any(|warning| warning.contains("9.9.9")),
            "重放失败也必须带出版本警告：{:?}",
            failure.warnings
        );
        assert!(failure.message().contains("seq=2"), "{}", failure.message());
    }
}
