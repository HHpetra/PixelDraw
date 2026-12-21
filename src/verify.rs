//! 离线校验会话作画日志：`verify-log` 子命令背后的纯入口。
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
use crate::session_log::{BeadCounts, FinalizeLine, HeaderLine, LogArgs, LogLine, OpLine};
use crate::shapes::SpriteDef;

/// 一次校验通过后的报告：版本警告（若有）、重放的 `op` 行数、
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

/// 校验失败的原因分类：每一类都给清晰的中文原因，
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

/// 逐行解析 JSONL：一行一个 `LogLine`，任何一行解析失败都报出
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

/// 结构校验：`header` 在第 1 行且唯一、`finalize` 恰好一行且在
/// 末尾、至少一行 `op`、`seq` 从 1 连续递增、`tool` 与 `args` 形状一致。
fn validate_shape(rows: Vec<Row>) -> Result<Shape, VerifyError> {
    let first = rows.first().ok_or(VerifyError::Structure {
        line: None,
        reason: "日志为空。".into(),
    })?;
    let LogLine::Header(first_header) = &first.line else {
        return Err(VerifyError::Structure {
            line: Some(1),
            reason: "第 1 行必须是 header。".into(),
        });
    };
    // 目前只有格式版本 1；别的版本的行语义没有契约，重放不可信。
    if first_header.schema_version != 1 {
        return Err(VerifyError::Structure {
            line: Some(1),
            reason: format!(
                "header.schema_version 必须是 1（唯一的日志格式版本），实际 {}。",
                first_header.schema_version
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
    // 按值消费解析出的行：`OpLine` 直接搬进 `Shape`，不再整表克隆一次。
    let mut header = None;
    let mut ops = Vec::with_capacity(finalize_index.saturating_sub(1));
    let mut finalize = None;
    for Row {
        number,
        start,
        line,
    } in rows
    {
        match line {
            LogLine::Header(line) => {
                if number != 1 {
                    return Err(VerifyError::Structure {
                        line: Some(number),
                        reason: "header 只能有一行且必须在第 1 行。".into(),
                    });
                }
                header = Some(line);
            }
            LogLine::Op(op) => {
                let expected = ops.len() as u64 + 1;
                if op.seq != expected {
                    return Err(VerifyError::Structure {
                        line: Some(number),
                        reason: format!(
                            "seq 必须从 1 连续递增，期望 {expected}，实际 {}。",
                            op.seq
                        ),
                    });
                }
                if op.tool != op.args.tool() {
                    return Err(VerifyError::Structure {
                        line: Some(number),
                        reason: format!(
                            "tool 与 args 的形状不一致（tool 记的是 {:?}，args 是别的调用）。",
                            op.tool
                        ),
                    });
                }
                ops.push((number, op));
            }
            LogLine::Finalize(line) => finalize = Some((number, start, line)),
        }
    }
    if ops.is_empty() {
        return Err(VerifyError::Structure {
            line: None,
            reason: "日志没有任何 op 行，无法重放。".into(),
        });
    }
    Ok(Shape {
        header: header.expect("第 1 行已校验为 header"),
        ops,
        finalize: finalize.expect("finalize 行已校验存在"),
    })
}

/// 色卡包门禁：`header.palette_packs` 的 `pack_id` / `name` /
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
/// 两条读取路径都走流式 [`std::io::Read::take`]，读到 `limit + 1` 就停，超限
/// 直接报错，绝不把整个炸弹（或一份巨大的未压缩日志）读进内存。
const MAX_LOG_BYTES: u64 = 256 * 1024 * 1024;

/// 打开一份日志文件，按前 4 字节的 zstd 魔数嗅探形态（与扩展名无关），再流式
/// 读到 `limit` 上限为止。未压缩文件的普通 I/O 错误报 [`VerifyError::LogUnreadable`]，
/// 带魔数却解不开的 zstd 流报 [`VerifyError::Decompress`] —— 两条路径都不会
/// 先整文件读入再判断体积。
fn read_log_file(path: &Path, limit: u64) -> Result<Vec<u8>, VerifyError> {
    let unreadable = |err: std::io::Error| VerifyError::LogUnreadable {
        path: path.display().to_string(),
        reason: err.to_string(),
    };
    let mut file = std::fs::File::open(path).map_err(unreadable)?;
    let mut magic = [0u8; 4];
    let mut filled = 0;
    while filled < magic.len() {
        match file.read(&mut magic[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(err) => return Err(unreadable(err)),
        }
    }
    let reader = (&magic[..filled]).chain(file);
    if filled == magic.len() && magic == ZSTD_MAGIC {
        let decoder =
            zstd::stream::read::Decoder::new(reader).map_err(|err| VerifyError::Decompress {
                reason: err.to_string(),
            })?;
        read_capped(decoder, limit, |err| VerifyError::Decompress {
            reason: err.to_string(),
        })
    } else {
        read_capped(reader, limit, unreadable)
    }
}

/// 最多读 `limit` 字节；读满 `limit + 1` 字节即判超限。读错误交由调用方的
/// `map` 归类（普通文件 I/O 与 zstd 解压各报各的）。
fn read_capped<R: std::io::Read>(
    reader: R,
    limit: u64,
    map: impl Fn(std::io::Error) -> VerifyError,
) -> Result<Vec<u8>, VerifyError> {
    let mut capped = reader.take(limit.saturating_add(1));
    let mut out = Vec::new();
    capped.read_to_end(&mut out).map_err(map)?;
    if out.len() as u64 > limit {
        return Err(VerifyError::TooLarge { limit });
    }
    Ok(out)
}

/// 版本核对：`pixeldraw_version` / `git_commit` 与当前构建不一致只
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

/// `.bfp` 交叉核对：先对文件字节复算 `bfp_sha256` 对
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
    // `bfp::decode_bfp` 的第一个生产调用方：解码出的格子矩阵按
    // 规范化公式算 `canvas_sha256`，与最终画布（已对上 `finalize`）逐比特对账。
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

/// 离线校验一份会话日志（可选交叉核对成品 `.bfp`）。
///
/// 失败时返回 [`VerifyFailure`]：除了失败原因，还带上结构校验之后立刻算出的
/// 版本警告 —— 版本不一致的旧日志即使校验失败，CLI 也仍要提示版本。
pub(crate) fn verify_log(
    log_path: &Path,
    bfp: Option<&Path>,
) -> Result<VerifyReport, VerifyFailure> {
    let raw = read_log_file(log_path, MAX_LOG_BYTES).map_err(VerifyFailure::bare)?;
    let text = std::str::from_utf8(&raw).map_err(|err| {
        VerifyFailure::bare(VerifyError::NotUtf8 {
            reason: err.to_string(),
        })
    })?;
    let rows = parse_rows(text).map_err(VerifyFailure::bare)?;
    let shape = validate_shape(rows).map_err(VerifyFailure::bare)?;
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
/// `finalize` 全量摘要 → 可选的 `.bfp` 交叉核对。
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

/// 核对 `finalize` 的全部统计摘要：`effective_ops` / `width` /
/// `height` / `used_colors` / `total_beads` / `counts`（键、值与顺序）。
///
/// `finalize` 是 `log_body_sha256` 之后追加的一行，不在正文哈希的覆盖范围内；
/// 只对 `canvas_sha256` 的话，改这几项就能逃过校验。`counts` 的顺序即冻结的
/// 色卡包顺序，必须与重放画布逐个位置一致（既不是字典序，也不是集合比较）。
fn check_finalize_summary(
    finalize: &FinalizeLine,
    summary: &ReplaySummary,
) -> Result<(), VerifyError> {
    check_summary_field("effective_ops", summary.op_count, finalize.effective_ops)?;
    check_summary_field("width", u64::from(summary.width), u64::from(finalize.width))?;
    check_summary_field(
        "height",
        u64::from(summary.height),
        u64::from(finalize.height),
    )?;
    check_summary_field("used_colors", summary.used_colors, finalize.used_colors)?;
    check_summary_field("total_beads", summary.total_beads, finalize.total_beads)?;
    let expected = BeadCounts::from(summary.counts.clone());
    if finalize.counts.pairs() != expected.pairs() {
        return Err(VerifyError::FinalizeSummary {
            field: "counts",
            expected: expected.render(),
            actual: finalize.counts.render(),
        });
    }
    Ok(())
}

/// One `finalize` statistic against the replayed value.
fn check_summary_field(field: &'static str, expected: u64, actual: u64) -> Result<(), VerifyError> {
    if expected == actual {
        Ok(())
    } else {
        Err(VerifyError::FinalizeSummary {
            field,
            expected: expected.to_string(),
            actual: actual.to_string(),
        })
    }
}

/// 从空画布逐行重放并逐步核对 `after_sha256`。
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
    let mut last_sha256 = String::new();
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
                let mut fresh = crate::server::PixelDraw::build_canvas(
                    args.width,
                    args.height,
                    pack,
                    args.background,
                    args.background_color.as_deref(),
                )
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
                let steps = usize::try_from(args.steps).map_err(|_| {
                    step(format!(
                        "undo 的 steps={} 超出当前平台的 usize 范围。",
                        args.steps
                    ))
                })?;
                canvas
                    .undo(steps)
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
        // The last step's verified hash is the final canvas hash: no second
        // whole-grid hash is needed below.
        last_sha256 = actual;
    }
    let canvas = canvas.as_ref().expect("至少一行 create_canvas 的 op 行");
    let summary = canvas.summary();
    Ok(ReplaySummary {
        op_count: ops.len() as u64,
        canvas_sha256: last_sha256,
        width: summary.width,
        height: summary.height,
        used_colors: summary.used_colors as u64,
        total_beads: summary.total_beads as u64,
        counts: summary
            .counts
            .iter()
            .map(|(code, count)| ((*code).to_string(), *count as u64))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Background;

    const BODY_A_SHA: &str = "5c45e5176bb1e75866801229f7711c67b45b244846f1717831404a3b4b70c91e";
    const BODY_B_SHA: &str = "03e254cbdaabc10732bd9aa07f3dec8e3d4439f036cfe7ef3e7bacbb0311dd6c";
    const BODY_C_SHA: &str = "087fc61bf64c56a7e9c5bd3dcc4fd6f7744211496ebf581840214e46583c2f9f";
    const BODY_D_SHA: &str = "b7cf7fca12a6b7201facd470efc08cdb8cf7ea216d5e11fcc5785e8e6c18ea4a";
    const BODY_E_SHA: &str = "2e0f1f061d6203a34e18c9301b7e00f52b20a5f9f025febd07063f1d820f0f0c";
    const H2_ALL_SHA: &str = "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61";
    const F2_AT0_SHA: &str = "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30";
    const H7_AT0_SHA: &str = "f256a242593665346a95de9db9aa78bf8d7b4d5d817e28b42ba65cdc2298a932";
    const TRIO_BFP_SHA: &str = "8829b4d3db7904487d29154c26b203571666e78ca6518c05f7df0f958727cc07";
    const BFPT_SHA: &str = "28c83813d028668a7b9a74244a750d800e24cd22816bc9d98e8dcb6a56d3558a";

    const TRIO_BFP: [u8; 20] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x02, 0x00, 0x01, 0x01, 0x00, 0x02, 0x8B,
        0xB9, 0x01, 0x02, 0x02, 0x02,
    ];
    const TAMPERED_BFP: [u8; 20] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x02, 0x00, 0x01, 0x01, 0x00, 0x02, 0x8B,
        0xB9, 0x02, 0x02, 0x02, 0x02,
    ];

    const HEADER_LINE: &str = concat!(
        "{\"type\":\"header\",\"schema_version\":1,",
        "\"session_id\":\"1767000000123-7-1\",",
        "\"pixeldraw_version\":\"0.3.0\",\"git_commit\":\"unknown\",",
        "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
        "\"sha256\":\"a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a\"}],",
        "\"created_at_utc\":\"2025-12-29T09:20:00Z\"}"
    );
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

    fn finalize_line(log_body_sha256: &str, canvas_sha256: &str, bfp_sha256: &str) -> String {
        format!(
            "{{\"type\":\"finalize\",\"exported_at_utc\":\"2025-12-29T09:20:01Z\",\
             \"canvas_sha256\":\"{canvas_sha256}\",\"bfp_sha256\":\"{bfp_sha256}\",\
             \"log_body_sha256\":\"{log_body_sha256}\",\"effective_ops\":4,\
             \"width\":2,\"height\":2,\"used_colors\":2,\"total_beads\":4,\
             \"counts\":{{\"F2\":1,\"H2\":3}}}}"
        )
    }

    fn body_of(lines: &[&str]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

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

    fn tamper_finalize(text: &str, from: &str, to: &str) -> String {
        let (body, finalize) = text.rsplit_once('\n').expect("body + finalize");
        assert!(finalize.contains(from), "no {from} in {finalize}");
        format!("{body}\n{}", finalize.replacen(from, to, 1))
    }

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

    fn write(dir: &std::path::Path, name: &str, text: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text.as_bytes()).unwrap();
        path
    }

    fn tool_text(result: &rmcp::model::CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|block| block.as_text())
            .map(|text| text.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn pinned_session_replays_identically_in_plain_and_compressed_forms() {
        let dir = tempfile::tempdir().unwrap();
        let text = fixture_a();
        let plain = write(dir.path(), "pinned.bflog.jsonl", &text);
        let compressed = dir.path().join("pinned.bflog.jsonl.zst");
        std::fs::write(&compressed, zstd::encode_all(text.as_bytes(), 3).unwrap()).unwrap();
        let swapped = dir.path().join("swapped.jsonl");
        std::fs::write(&swapped, zstd::encode_all(text.as_bytes(), 3).unwrap()).unwrap();

        let from_plain = verify_log(&plain, None).expect("plain verifies");
        let from_compressed = verify_log(&compressed, None).expect("zstd verifies");
        let from_swapped = verify_log(&swapped, None).expect("magic beats extension");
        assert_eq!(from_plain, from_compressed);
        assert_eq!(from_plain, from_swapped);
        assert_eq!(from_plain.op_count, 4);
        assert_eq!(from_plain.canvas_sha256, F2_AT0_SHA);
        assert!(!from_plain.bfp_checked);

        let corrupt = dir.path().join("corrupt.bflog.jsonl.zst");
        std::fs::write(&corrupt, [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x01]).unwrap();
        let err = verify_log(&corrupt, None).unwrap_err().error;
        assert!(matches!(&err, VerifyError::Decompress { .. }), "{err:?}");
        assert!(err.message().contains("解压"), "{}", err.message());
    }

    #[test]
    fn pinned_session_checks_every_hash_gate() {
        let dir = tempfile::tempdir().unwrap();
        let text = fixture_a();

        let diverged = format!(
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
        let err = verify_log(&write(dir.path(), "diverged.jsonl", &diverged), None)
            .unwrap_err()
            .error;
        assert!(
            matches!(&err, VerifyError::StepHash { seq, expected, actual }
                if *seq == 2 && expected == F2_AT0_SHA && actual == H7_AT0_SHA),
            "{err:?}"
        );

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
        let err = verify_log(&write(dir.path(), "lying.jsonl", &lying), None)
            .unwrap_err()
            .error;
        assert!(
            matches!(&err, VerifyError::FinalHash { expected, actual }
                if expected == H2_ALL_SHA && actual == F2_AT0_SHA),
            "{err:?}"
        );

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
            finalize_line(BODY_A_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let err = verify_log(&write(dir.path(), "body.jsonl", &tampered), None)
            .unwrap_err()
            .error;
        assert!(
            matches!(&err, VerifyError::BodyHash { expected, actual }
                if expected == BODY_A_SHA && actual == BODY_E_SHA),
            "{err:?}"
        );
        assert!(text.contains(HEADER_LINE));
    }

    #[test]
    fn version_mismatches_warn_and_still_replay() {
        let dir = tempfile::tempdir().unwrap();
        let foreign = format!(
            "{}{}",
            body_of(&[HEADER_V9, OP_CREATE, OP_DRAW_F2, OP_UNDO, OP_DRAW_F2_AGAIN]),
            finalize_line(BODY_C_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let report = verify_log(&write(dir.path(), "old.jsonl", &foreign), None)
            .expect("version mismatch only warns");
        assert_eq!(report.op_count, 4);
        assert_eq!(report.canvas_sha256, F2_AT0_SHA);
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("pixeldraw_version") && w.contains("9.9.9")),
            "{:?}",
            report.warnings
        );
        let current_header = HEADER_LINE.replace(
            "\"pixeldraw_version\":\"0.3.0\"",
            &format!("\"pixeldraw_version\":\"{}\"", env!("CARGO_PKG_VERSION")),
        );
        let current_log = log_with_valid_body_hash(
            &current_header,
            &[OP_CREATE, OP_DRAW_F2, OP_UNDO, OP_DRAW_F2_AGAIN],
        );
        let clean = verify_log(&write(dir.path(), "current.jsonl", &current_log), None).unwrap();
        assert!(
            clean
                .warnings
                .iter()
                .all(|w| !w.contains("pixeldraw_version")),
            "{:?}",
            clean.warnings
        );
    }

    #[test]
    fn finalize_summary_tampering_is_rejected_field_by_field() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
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
            (
                "\"counts\":{\"F2\":1,\"H2\":3}",
                "\"counts\":{\"F2\":2,\"H2\":2}",
                "counts",
                "F2:1、H2:3",
                "F2:2、H2:2",
            ),
            (
                "\"counts\":{\"F2\":1,\"H2\":3}",
                "\"counts\":{\"H2\":3,\"F2\":1}",
                "counts",
                "F2:1、H2:3",
                "H2:3、F2:1",
            ),
        ];
        for (index, (from, to, field, expected, actual)) in cases.into_iter().enumerate() {
            let text = tamper_finalize(&fixture_a(), from, to);
            let err = verify_log(
                &write(dir.path(), &format!("finalize-{index}.jsonl"), &text),
                None,
            )
            .unwrap_err()
            .error;
            let VerifyError::FinalizeSummary {
                field: got_field,
                expected: got_expected,
                actual: got_actual,
            } = &err
            else {
                panic!("{field}: {err:?}");
            };
            assert_eq!(
                (*got_field, got_expected.as_str(), got_actual.as_str()),
                (field, expected, actual)
            );
        }
        verify_log(&write(dir.path(), "clean.jsonl", &fixture_a()), None).unwrap();
    }

    #[test]
    fn structure_errors_name_the_line_and_reason() {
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
            let path = write(dir.path(), &format!("case-{index}.jsonl"), &text);
            let err = verify_log(&path, None).unwrap_err().error;
            let VerifyError::Structure {
                line: got_line,
                reason: got_reason,
            } = &err
            else {
                panic!("{err:?}");
            };
            assert_eq!(*got_line, line, "{reason}");
            assert!(got_reason.contains(reason), "{got_reason}");
        }

        let path = dir.path().join("bad-utf8.jsonl");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(
            verify_log(&path, None)
                .unwrap_err()
                .error
                .message()
                .contains("UTF-8")
        );

        let schema_v2 = fixture_a().replacen("\"schema_version\":1,", "\"schema_version\":2,", 1);
        let err = verify_log(&write(dir.path(), "v2.jsonl", &schema_v2), None)
            .unwrap_err()
            .error;
        assert!(
            matches!(&err, VerifyError::Structure { line: Some(1), reason } if reason.contains("schema_version")),
            "{err:?}"
        );
    }

    #[test]
    fn missing_log_is_log_unreadable_with_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.bflog.jsonl");
        let err = verify_log(&missing, None).unwrap_err().error;
        assert!(matches!(&err, VerifyError::LogUnreadable { .. }), "{err:?}");
        assert!(err.message().contains("nope.bflog.jsonl"));
    }

    #[test]
    fn server_illegal_operations_are_rejected_before_replay() {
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
            ("empty-with-color", &[conflict], 1, "background_color"),
            ("zero-undo", &[OP_CREATE, zero_undo], 2, "steps"),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (name, ops, expected_seq, expected_reason) in cases {
            let text = log_with_valid_body_hash(HEADER_LINE, ops);
            let err = verify_log(&write(dir.path(), &format!("{name}.jsonl"), &text), None)
                .unwrap_err()
                .error;
            let VerifyError::Replay { seq, reason } = &err else {
                panic!("{name}: {err:?}");
            };
            assert_eq!(*seq, expected_seq, "{name}");
            assert!(reason.contains(expected_reason), "{reason}");
        }
    }

    #[test]
    fn palette_pack_gate_runs_before_replay() {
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
        let err = verify_log(&write(dir.path(), "foreign.jsonl", &foreign), None)
            .unwrap_err()
            .error;
        assert!(matches!(&err, VerifyError::PalettePack { .. }), "{err:?}");

        let header = HEADER_LINE.replace("\"name\":\"mard-221\"", "\"name\":\"mard-220\"");
        let text =
            log_with_valid_body_hash(&header, &[OP_CREATE, OP_DRAW_F2, OP_UNDO, OP_DRAW_F2_AGAIN]);
        let err = verify_log(&write(dir.path(), "wrong-name.jsonl", &text), None)
            .unwrap_err()
            .error;
        assert!(matches!(&err, VerifyError::PalettePack { .. }), "{err:?}");
        assert!(err.message().contains("mard-220") && err.message().contains("mard-221"));
    }

    #[test]
    fn bfp_cross_checks_bytes_and_decoded_matrix() {
        let dir = tempfile::tempdir().unwrap();
        let log = write(dir.path(), "pinned.jsonl", &fixture_a());
        let bfp = dir.path().join("pinned.bfp");
        std::fs::write(&bfp, TRIO_BFP).unwrap();
        let report = verify_log(&log, Some(&bfp)).expect("byte hash and matrix match");
        assert!(report.bfp_checked);
        assert_eq!(report.op_count, 4);
        assert!(!verify_log(&log, None).unwrap().bfp_checked);

        let missing = dir.path().join("missing.bfp");
        let err = verify_log(&log, Some(&missing)).unwrap_err().error;
        assert!(matches!(&err, VerifyError::BfpUnreadable { .. }), "{err:?}");

        let tampered = dir.path().join("tampered.bfp");
        std::fs::write(&tampered, TAMPERED_BFP).unwrap();
        let err = verify_log(&log, Some(&tampered)).unwrap_err().error;
        assert!(
            matches!(&err, VerifyError::BfpHash { expected, actual }
                if expected == TRIO_BFP_SHA && actual == BFPT_SHA),
            "{err:?}"
        );

        let lying = format!(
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
        let err = verify_log(&write(dir.path(), "matrix.jsonl", &lying), Some(&tampered))
            .unwrap_err()
            .error;
        assert!(
            matches!(&err, VerifyError::BfpCanvas { expected, actual }
                if expected == F2_AT0_SHA && actual == H2_ALL_SHA),
            "{err:?}"
        );
    }

    #[test]
    fn a_failed_verification_still_reports_version_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let stale = format!(
            "{}{}",
            body_of(&[HEADER_V9, OP_CREATE, OP_DRAW_F2, OP_UNDO, OP_DRAW_F2_AGAIN]),
            finalize_line(BODY_A_SHA, F2_AT0_SHA, TRIO_BFP_SHA)
        );
        let failure = verify_log(&write(dir.path(), "body.jsonl", &stale), None).unwrap_err();
        assert!(matches!(&failure.error, VerifyError::BodyHash { .. }));
        assert!(failure.warnings.iter().any(|w| w.contains("9.9.9")));

        let tampered = log_with_valid_body_hash(
            HEADER_V9,
            &[OP_CREATE, OP_DRAW_H7, OP_UNDO, OP_DRAW_F2_AGAIN],
        );
        let failure = verify_log(&write(dir.path(), "replay.jsonl", &tampered), None).unwrap_err();
        assert!(matches!(
            &failure.error,
            VerifyError::StepHash { seq: 2, .. }
        ));
        assert!(failure.warnings.iter().any(|w| w.contains("9.9.9")));
        assert!(failure.message().contains("seq=2"));
    }

    #[test]
    fn log_size_is_capped_for_compressed_and_plain_files() {
        let dir = tempfile::tempdir().unwrap();
        let text = vec![b'a'; 64 * 1024];
        let compressed = dir.path().join("bomb.zst");
        std::fs::write(&compressed, zstd::encode_all(text.as_slice(), 3).unwrap()).unwrap();
        let err = read_log_file(&compressed, 1024).unwrap_err();
        assert!(matches!(err, VerifyError::TooLarge { limit } if limit == 1024));
        assert_eq!(read_log_file(&compressed, 64 * 1024).unwrap(), text);

        // A huge *uncompressed* log is streamed through the same cap instead of
        // being read whole first.
        let plain = dir.path().join("huge.jsonl");
        std::fs::write(&plain, &text).unwrap();
        let err = read_log_file(&plain, 1024).unwrap_err();
        assert!(matches!(err, VerifyError::TooLarge { limit } if limit == 1024));
        assert_eq!(read_log_file(&plain, 64 * 1024).unwrap().len(), 64 * 1024);
        assert_eq!(MAX_LOG_BYTES, 256 * 1024 * 1024);
    }

    #[tokio::test]
    async fn replay_a_long_session_with_historical_undos_and_deep_divergence() {
        use rmcp::handler::server::wrapper::Parameters;

        use crate::schema::{
            CreateCanvasRequest, DrawBatchRequest, DrawOp, DrawPixelsRequest, ExportOutput,
            PreviewMode, ReturnPreview, SaveImageRequest, UndoRequest,
        };
        use crate::server::PixelDraw;

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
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

        let draws = 210usize;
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
            .save_image_with_root(
                SaveImageRequest {
                    dir: ".".into(),
                    filename: Some("long".into()),
                    output: ExportOutput::Bfp,
                    return_preview: Some(ReturnPreview::None),
                    show_brand: true,
                },
                None,
            )
            .await
            .unwrap();
        assert_ne!(saved.is_error, Some(true), "{}", tool_text(&saved));
        let zst = dir.path().join("long.bflog.jsonl.zst");
        let bfp = dir.path().join("long.bfp");

        let plain_bytes = zstd::decode_all(std::fs::read(&zst).unwrap().as_slice()).unwrap();
        let text = String::from_utf8(plain_bytes).unwrap();
        let clean = verify_log(&zst, Some(&bfp)).expect("long session verifies");
        assert!(clean.bfp_checked);
        let op_rows = parse_rows(&text)
            .unwrap()
            .iter()
            .filter(|row| matches!(row.line, LogLine::Op(_)))
            .count() as u64;
        assert_eq!(clean.op_count, op_rows);
        assert!(op_rows >= 200, "{op_rows}");

        // Tamper seq=100's args, recompute the body hash, and require the first
        // divergence at exactly seq=100 with the original after_sha256.
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let mut target = None;
        let mut original_after = String::new();
        for (index, line) in lines.iter().enumerate() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["type"] == "op" && value["seq"] == 100 {
                original_after = value["after_sha256"].as_str().unwrap().to_string();
                let mut tampered = value.clone();
                tampered["args"]["ops"][0]["pixels"] = "0 0 正红".into();
                lines[index] = serde_json::to_string(&tampered).unwrap();
                target = Some(index);
                break;
            }
        }
        let target = target.expect("seq=100 must exist");
        assert!(lines[target].contains("正红"));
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
            panic!("{err:?}");
        };
        assert_eq!(*seq, 100);
        assert_eq!(expected, &original_after);
        assert_ne!(actual, expected);
    }
}
