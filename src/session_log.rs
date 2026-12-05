//! 会话作画日志（#80 (T3)）：随当前画布保存、只追加、永不截断的 JSONL 过程记录。
//!
//! 内存里保存在当前画布旁边，与 `undo` 的 16 步上限完全解耦：撤回只影响画布
//! 与撤回栈，日志行只增不改。导出快照时才把 `finalize` 行追加到输出副本，
//! 内存日志保持原样（后续 `draw_batch` 的新快照仍带全部历史）。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::bfp;
use crate::canvas::CanvasFrame;
use crate::palette::{BeadId, PalettePack};
use crate::schema::{Background, DrawOp, DrawPixelsRequest, parse_pixels};
use crate::shapes::SpriteDef;

/// 一条日志行：`header` / `op` / `finalize` 三类，UTF-8 + LF 的 JSONL。
///
/// `Serialize` 与 `Deserialize` 双向：写出的就是 T82 `verify-log` 用同一套
/// 类型读回的字节契约，字段名固定为票面英文名、字段顺序固定为票面列出的顺序。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum LogLine {
    Header(HeaderLine),
    Op(OpLine),
    Finalize(FinalizeLine),
}

/// 一个色卡包在 `header.palette_packs` 里的四元组（#80 (T3)）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PalettePackLine {
    pub(crate) pack_id: u16,
    pub(crate) name: String,
    pub(crate) version: String,
    /// T78 口径的 `palette_sha256`（LF 归一后的色卡包 JSON 字节）。
    pub(crate) sha256: String,
}

/// `header` 行：一份会话日志的第一行，锁定可复现所需的版本与色卡定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HeaderLine {
    pub(crate) schema_version: u32,
    pub(crate) session_id: String,
    pub(crate) pixeldraw_version: String,
    /// 构建期注入的 git 提交；无 git 环境时为 `"unknown"`。
    pub(crate) git_commit: String,
    pub(crate) palette_packs: Vec<PalettePackLine>,
    pub(crate) created_at_utc: String,
    /// 可选的私有创作上下文（如 `model` / `prompt` / `note`）：键是字符串、值
    /// 可以是任意 JSON（字符串、数字、布尔、数组、对象）；不传时整行不多出任何
    /// 字段。只写进 header，不参与绘制与重放。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) context: Option<BTreeMap<String, serde_json::Value>>,
}

/// `op` 行记录的工具（#80 (T3)）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LogTool {
    CreateCanvas,
    DrawBatch,
    Undo,
}

/// `op` 行：一次有效调用一行（#80 (T3)）。
///
/// `seq` 从 1 单调递增；`ts_ms` 为 Unix 毫秒；`args` 是自足的规范化参数；
/// `changed_cells` 从画布写入路径统计；`after_sha256` 是本步完成后的
/// `canvas_sha256`。报错、整批预校验拒绝与 0 写入调用不产生 `op` 行。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct OpLine {
    pub(crate) seq: u64,
    pub(crate) ts_ms: u64,
    pub(crate) tool: LogTool,
    pub(crate) args: LogArgs,
    pub(crate) changed_cells: u64,
    pub(crate) after_sha256: String,
}

/// `op` 行的规范化参数（#80 (T3)）。
///
/// 只凭单行 `args` 就能逐格复现：`ops` 直接复用 `DrawOp` 的序列化定义（18 种
/// 操作全覆盖、`symmetry` 子操作保持原嵌套结构），`sprite` 引用的请求级模板
/// 随行内联，所有颜色字段都是规范化色号或 `"-"`。三个变体的必填字段互不相
/// 交，`OpLine::tool` 由 [`LogArgs::tool`] 派生，写出侧不可能不一致。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum LogArgs {
    CreateCanvas(CreateCanvasArgs),
    DrawBatch(DrawBatchArgs),
    Undo(UndoArgs),
}

impl LogArgs {
    /// 这组参数对应的工具名，即 `op` 行的 `tool` 字段。
    pub(crate) fn tool(&self) -> LogTool {
        match self {
            Self::CreateCanvas(_) => LogTool::CreateCanvas,
            Self::DrawBatch(_) => LogTool::DrawBatch,
            Self::Undo(_) => LogTool::Undo,
        }
    }

    /// `create_canvas` 行的规范化参数：尺寸、初始铺色、初始 `ops` 与随行
    /// 内联的模板（#80 (T3)）。
    pub(crate) fn for_create_canvas(
        width: u32,
        height: u32,
        background: Background,
        background_color: Option<&str>,
        ops: Option<&[DrawOp]>,
        sprites: &BTreeMap<String, SpriteDef>,
        pack: &'static PalettePack,
    ) -> Result<Self, String> {
        Ok(Self::CreateCanvas(CreateCanvasArgs {
            width,
            height,
            background,
            background_color: background_color
                .map(|color| canonical_color(pack, color))
                .transpose()?,
            ops: ops.map(|ops| normalized_ops(ops, pack)).transpose()?,
            sprites: normalized_sprites(sprites, pack)?,
        }))
    }

    /// `draw_batch` 行的规范化参数（#80 (T3)）。
    pub(crate) fn for_draw_batch(
        ops: &[DrawOp],
        sprites: &BTreeMap<String, SpriteDef>,
        pack: &'static PalettePack,
    ) -> Result<Self, String> {
        Ok(Self::DrawBatch(DrawBatchArgs {
            ops: normalized_ops(ops, pack)?,
            sprites: normalized_sprites(sprites, pack)?,
        }))
    }

    /// `undo` 行的参数：实际生效的撤回步数（#80 (T3)）。
    pub(crate) fn for_undo(steps: u64) -> Self {
        Self::Undo(UndoArgs { steps })
    }
}

/// 把一个工具颜色归一为规范化色号或 `"-"`（#80 (T3)）。
///
/// 中文名与大小写混写的 MARD 色号都落成色卡包里的规范写法，日志因此不受
/// 中文别名调整影响；`-`（清为空格）保留原义。只对已成功执行的调用使用：
/// 颜色在那次执行里必然已按同一个色卡包解析成功。
fn canonical_color(pack: &PalettePack, input: &str) -> Result<String, String> {
    if input.trim() == "-" {
        return Ok("-".into());
    }
    pack.resolve(input)
        .map(|(_, color)| color.code.to_string())
        .ok_or_else(|| {
            format!(
                "颜色「{input}」无法归一为规范化色号（色卡包 {}）。",
                pack.name
            )
        })
}

/// 归一 `grid` / `sprite` 的图例值（键是单字符、原样保留）。
fn normalized_legend(
    legend: &BTreeMap<String, String>,
    pack: &PalettePack,
) -> Result<BTreeMap<String, String>, String> {
    let mut normalized = BTreeMap::new();
    for (key, value) in legend {
        normalized.insert(key.clone(), canonical_color(pack, value)?);
    }
    Ok(normalized)
}

/// 归一并内联请求级模板：未被引用的模板一并保留，重放器不需要跨行上下文。
fn normalized_sprites(
    sprites: &BTreeMap<String, SpriteDef>,
    pack: &PalettePack,
) -> Result<Option<BTreeMap<String, SpriteDef>>, String> {
    if sprites.is_empty() {
        return Ok(None);
    }
    let mut normalized = BTreeMap::new();
    for (name, def) in sprites {
        normalized.insert(
            name.clone(),
            SpriteDef {
                legend: normalized_legend(&def.legend, pack)?,
                rows: def.rows.clone(),
            },
        );
    }
    Ok(Some(normalized))
}

/// 归一一组操作（`symmetry` 子操作按原嵌套结构递归）。
fn normalized_ops(ops: &[DrawOp], pack: &PalettePack) -> Result<Vec<DrawOp>, String> {
    ops.iter().map(|op| normalized_op(op, pack)).collect()
}

/// 归一一个操作的所有颜色字段（#80 (T3)）。
///
/// 18 种操作逐一分支，因为「哪些字段是颜色」是每个操作自己的参数知识；执行
/// 与序列化仍复用统一的 `DrawOp` 入口，新原语在这儿少一个分支就编译不过，会
/// 被迫补齐。`pixels` 的 `x y 颜色` 三元组文本重新渲染为规范化写法（单空格
/// 分隔），使整行 `args` 不携带任何调用侧拼写。
fn normalized_op(op: &DrawOp, pack: &PalettePack) -> Result<DrawOp, String> {
    match op {
        DrawOp::Line(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Line(req))
        }
        DrawOp::Rect(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Rect(req))
        }
        DrawOp::Triangle(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Triangle(req))
        }
        DrawOp::Circle(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Circle(req))
        }
        DrawOp::Ellipse(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Ellipse(req))
        }
        DrawOp::Diamond(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Diamond(req))
        }
        DrawOp::Curve(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Curve(req))
        }
        DrawOp::Grid(req) => {
            let mut req = req.clone();
            req.legend = normalized_legend(&req.legend, pack)?;
            Ok(DrawOp::Grid(req))
        }
        DrawOp::Sprite(req) => {
            let mut req = req.clone();
            req.legend = normalized_legend(&req.legend, pack)?;
            Ok(DrawOp::Sprite(req))
        }
        DrawOp::Polygon(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::Polygon(req))
        }
        DrawOp::RoundedRect(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::RoundedRect(req))
        }
        DrawOp::FloodFill(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            Ok(DrawOp::FloodFill(req))
        }
        DrawOp::ReplaceColor(req) => {
            let mut req = req.clone();
            req.from = req
                .from
                .as_deref()
                .map(|color| canonical_color(pack, color))
                .transpose()?;
            req.to = req
                .to
                .as_deref()
                .map(|color| canonical_color(pack, color))
                .transpose()?;
            if let Some(map) = &req.map {
                let mut normalized = BTreeMap::new();
                for (from, to) in map {
                    let key = canonical_color(pack, from)?;
                    let value = canonical_color(pack, to)?;
                    match normalized.insert(key.clone(), value.clone()) {
                        Some(previous) if previous != value => {
                            return Err(format!(
                                "换色映射冲突：源色「{key}」同时映射到「{previous}」与「{value}」。"
                            ));
                        }
                        _ => {}
                    }
                }
                req.map = Some(normalized);
            }
            Ok(DrawOp::ReplaceColor(req))
        }
        DrawOp::CopyRegion(req) => Ok(DrawOp::CopyRegion(req.clone())),
        DrawOp::Mirror(req) => Ok(DrawOp::Mirror(req.clone())),
        DrawOp::Outline(req) => {
            let mut req = req.clone();
            req.color = canonical_color(pack, &req.color)?;
            req.background = req
                .background
                .as_deref()
                .map(|color| canonical_color(pack, color))
                .transpose()?;
            Ok(DrawOp::Outline(req))
        }
        DrawOp::Symmetry(req) => {
            let mut req = req.clone();
            req.ops = normalized_ops(&req.ops, pack)?;
            Ok(DrawOp::Symmetry(req))
        }
        DrawOp::Pixels(req) => {
            let updates = parse_pixels(&req.pixels)?;
            let mut rendered = String::new();
            for update in &updates {
                if !rendered.is_empty() {
                    rendered.push(' ');
                }
                let _ = write!(
                    rendered,
                    "{} {} {}",
                    update.x,
                    update.y,
                    canonical_color(pack, &update.color)?
                );
            }
            Ok(DrawOp::Pixels(DrawPixelsRequest {
                pixels: rendered,
                brush: req.brush,
            }))
        }
    }
}

/// `create_canvas` 行的规范化参数：尺寸、初始铺色、初始 `ops` 与随行内联的
/// `sprites` 模板（#80 (T3)）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateCanvasArgs {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// 初始铺色：`white`（H2 白豆）或 `empty`（空格）。
    pub(crate) background: Background,
    /// `background_color` 指定的铺色，规范化色号。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) background_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ops: Option<Vec<DrawOp>>,
    /// 请求级模板随行内联，重放器不需要任何跨行上下文。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sprites: Option<BTreeMap<String, SpriteDef>>,
}

/// `draw_batch` 行的规范化参数（#80 (T3)）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawBatchArgs {
    pub(crate) ops: Vec<DrawOp>,
    /// 请求级模板随行内联（未被引用的模板一并保留）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sprites: Option<BTreeMap<String, SpriteDef>>,
}

/// `undo` 行的参数（#80 (T3)）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UndoArgs {
    /// 实际生效的撤回步数（`min(请求步数, 可撤回步数)`）：离线重放器按它从
    /// 自己的撤回栈尾回退，即使重放栈不截断到 16 步也能逐格复现。
    pub(crate) steps: u64,
}

/// `finalize` / `manifest` 的豆子计数（跨仓契约）：一个**保序**的 JSON 对象
/// `{"A1":4,"F2":1,...}`，键序就是冻结的色卡包顺序。
///
/// 不用 `BTreeMap`：它按字典序重排键，会丢掉色卡包顺序（`H2` 会跑到 `F2`
/// 前面）。这里的 `Serialize` 按向量顺序 `serialize_map`，`Deserialize` 用
/// `visit_map` 按文档顺序收集，于是「对象形态」与「冻结顺序」同时成立。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct BeadCounts(pub(crate) Vec<(String, u64)>);

impl BeadCounts {
    /// 按色卡包顺序的 `(code, count)` 对。
    pub(crate) fn pairs(&self) -> &[(String, u64)] {
        &self.0
    }

    /// `{code: count, ...}` 的单行渲染（错误信息用，保留顺序）。
    pub(crate) fn render(&self) -> String {
        self.0
            .iter()
            .map(|(code, count)| format!("{code}:{count}"))
            .collect::<Vec<_>>()
            .join("、")
    }
}

impl From<Vec<(String, u64)>> for BeadCounts {
    fn from(pairs: Vec<(String, u64)>) -> Self {
        Self(pairs)
    }
}

impl Serialize for BeadCounts {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (code, count) in &self.0 {
            map.serialize_entry(code, count)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for BeadCounts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{MapAccess, Visitor};
        use std::fmt;

        struct CountsVisitor;

        impl<'de> Visitor<'de> for CountsVisitor {
            type Value = BeadCounts;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("豆子计数的 JSON 对象 {色号: 数量}")
            }

            fn visit_map<A>(self, mut map: A) -> Result<BeadCounts, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut pairs = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((code, count)) = map.next_entry::<String, u64>()? {
                    pairs.push((code, count));
                }
                Ok(BeadCounts(pairs))
            }
        }

        deserializer.deserialize_map(CountsVisitor)
    }
}

/// `finalize` 行：只在导出快照里追加到输出副本（#80 (T3)），内存日志不动。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct FinalizeLine {
    pub(crate) exported_at_utc: String,
    pub(crate) canvas_sha256: String,
    /// 成品 `.bfp` 字节的 SHA-256，由调用方传入。
    pub(crate) bfp_sha256: String,
    /// `finalize` 之前所有 UTF-8 行（含每行 `\n`）的 SHA-256。
    pub(crate) log_body_sha256: String,
    /// 日志里的 `op` 行数。
    pub(crate) effective_ops: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) used_colors: u64,
    pub(crate) total_beads: u64,
    /// `{"code": count}` 对象，按色卡包顺序（保序，见 [`BeadCounts`]）。
    pub(crate) counts: BeadCounts,
}

/// 构建期版本信息（#80 (T3)）：`header` 锁定它，数年后仍能定位完全一致的
/// 二进制版本与提交。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BuildStamp {
    pub(crate) pixeldraw_version: String,
    /// `build.rs` 注入的 git 提交号，无 git 环境时为 `"unknown"`。
    pub(crate) git_commit: String,
}

impl BuildStamp {
    /// 当前构建的版本与 git 提交（[`crate`] 版本 + `build.rs` 注入值）。
    pub(crate) fn current() -> Self {
        Self {
            pixeldraw_version: env!("CARGO_PKG_VERSION").into(),
            git_commit: env!("PIXELDRAW_GIT_COMMIT").into(),
        }
    }
}

/// 开一份新会话日志的输入（#80 (T3)）：成功的 `create_canvas` 安装新画布时
/// 用它开新日志，`seq` 随之从 1 重新开始。
#[derive(Debug, Clone)]
pub(crate) struct StartSession {
    /// 唯一会话标识（[`new_session_id`] 构造；同进程内绝不重复）。
    pub(crate) session_id: String,
    pub(crate) created_ts_ms: u64,
    pub(crate) stamp: BuildStamp,
    /// 当前画布锁定的色卡包，进 `header.palette_packs`（T78 的
    /// `palette_sha256` 口径）。
    pub(crate) pack: &'static PalettePack,
    /// `create_canvas` 传入的私有 `context`，只写入 `header`、不参与重放。
    pub(crate) context: Option<BTreeMap<String, serde_json::Value>>,
}

/// `finalize` 行的调用方输入（#80 (T3)）：`log_body_sha256` 与 `effective_ops`
/// 由日志自己算出，其余来自导出那一刻的画布与 `.bfp` 快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FinalizeInput {
    pub(crate) exported_ts_ms: u64,
    pub(crate) canvas_sha256: String,
    /// 成品 `.bfp` 字节的 SHA-256，由调用方传入（本票只定义行结构）。
    pub(crate) bfp_sha256: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) used_colors: u64,
    pub(crate) total_beads: u64,
    /// `(code, count)` 对，按色卡包顺序；写进 `finalize` 时转成保序的
    /// [`BeadCounts`] JSON 对象。
    pub(crate) counts: Vec<(String, u64)>,
}

/// 导出快照的产物（#80 (T3)）：完整 JSONL 字节（正文 + 新追加的 `finalize`
/// 行）与正文哈希。压缩与落盘是 T4 的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogExport {
    /// UTF-8 + LF 的完整 JSONL，末行是 `finalize`。
    pub(crate) jsonl: Vec<u8>,
    /// `finalize` 之前所有行（含 `\n`）的 SHA-256，64 位小写十六进制。
    ///
    /// 生产侧（#81 (T4) 的三件套）只用 `jsonl`，正文哈希由 `finalize` 行自己
    /// 携带；这个字段只被测试与诊断读取。
    #[allow(dead_code)]
    pub(crate) log_body_sha256: String,
}

/// 一份会话的只追加作画日志（#80 (T3)）。
///
/// 随当前画布保存、只追加、永不截断：`undo` 的 16 步上限与它完全解耦，被
/// 撤回的绘制行保留在日志里。导出快照只在输出副本上追加 `finalize`，不动
/// 内存日志。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionLog {
    header: HeaderLine,
    ops: Vec<OpLine>,
}

impl SessionLog {
    /// 开一份新日志（header 一行 + 空操作序列）。
    pub(crate) fn start(session: StartSession) -> Self {
        Self {
            header: HeaderLine {
                schema_version: 1,
                session_id: session.session_id,
                pixeldraw_version: session.stamp.pixeldraw_version,
                git_commit: session.stamp.git_commit,
                palette_packs: vec![PalettePackLine {
                    pack_id: session.pack.pack_id,
                    name: session.pack.name.to_string(),
                    version: session.pack.version.to_string(),
                    sha256: session.pack.sha256().to_string(),
                }],
                created_at_utc: format_utc(session.created_ts_ms),
                context: session.context,
            },
            ops: Vec::new(),
        }
    }

    /// 追加一行有效操作：`seq` 从 1 单调递增，`tool` 由 `args` 派生（两者不
    /// 可能不一致）。报错、整批预校验拒绝与 0 写入调用不调用本方法。
    pub(crate) fn record(
        &mut self,
        ts_ms: u64,
        args: LogArgs,
        changed_cells: u64,
        after_sha256: String,
    ) {
        let seq = self.ops.len() as u64 + 1;
        let tool = args.tool();
        self.ops.push(OpLine {
            seq,
            ts_ms,
            tool,
            args,
            changed_cells,
            after_sha256,
        });
    }

    /// 画布创建时间（`header.created_at_utc`，#81 (T4) 的 manifest 口径）。
    pub(crate) fn created_at_utc(&self) -> &str {
        &self.header.created_at_utc
    }

    /// 导出快照：完整 JSONL（正文 + 新追加的 `finalize` 行）与正文哈希。
    ///
    /// 只读内存日志：`finalize` 仅进入输出副本，二次导出仍得到同一正文，
    /// 后续绘制的新快照继续带着全部历史。序列化在调用方的阻塞线程里执行。
    pub(crate) fn export_jsonl(&self, finalize: FinalizeInput) -> Result<LogExport, String> {
        let mut body: Vec<u8> = Vec::new();
        push_line(&mut body, &LogLine::Header(self.header.clone()))?;
        for op in &self.ops {
            push_line(&mut body, &LogLine::Op(op.clone()))?;
        }
        let log_body_sha256 = hex_sha256(&body);
        let line = LogLine::Finalize(FinalizeLine {
            exported_at_utc: format_utc(finalize.exported_ts_ms),
            canvas_sha256: finalize.canvas_sha256,
            bfp_sha256: finalize.bfp_sha256,
            log_body_sha256: log_body_sha256.clone(),
            effective_ops: self.ops.len() as u64,
            width: finalize.width,
            height: finalize.height,
            used_colors: finalize.used_colors,
            total_beads: finalize.total_beads,
            counts: finalize.counts.into(),
        });
        push_line(&mut body, &line)?;
        Ok(LogExport {
            jsonl: body,
            log_body_sha256,
        })
    }
}

/// Append one JSONL line (its JSON text plus the trailing LF) to `out`.
fn push_line(out: &mut Vec<u8>, line: &LogLine) -> Result<(), String> {
    serde_json::to_writer(&mut *out, line).map_err(|err| format!("日志行序列化失败：{err}"))?;
    out.push(b'\n');
    Ok(())
}

/// SHA-256 over raw bytes, 64 lowercase hex digits（#81 (T4) 的
/// `bfp_sha256` / `log_sha256` 口径）。
pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 画布快照 → `canvas_sha256`（#80 (T3)）。
///
/// 复用 T79 的公共入口 [`bfp::canvas_sha256`]：`op` 行的 `after_sha256` 与
/// `finalize` 行的 `canvas_sha256` 都从这里取，格子矩阵由快照的稳定豆子身份
/// （`width × height` 个 [`BeadId`]）逐格拼出。
pub(crate) fn frame_sha256(frame: &CanvasFrame) -> Result<String, String> {
    let cells: Vec<BeadId> = (0..frame.width() as usize * frame.height() as usize)
        .map(|index| {
            frame
                .bead_at(index)
                .expect("下标在画布快照的 width×height 范围内")
        })
        .collect();
    bfp::canvas_sha256(frame.width() as u16, frame.height() as u16, &cells)
}

/// 撤回前后逐格对比实际变化的格子数（#80 (T3)）—— `undo` 行的
/// `changed_cells`。
///
/// 撤回走整图快照回退、不经过画布写入路径，因此按值差异计；被撤回的步若没
/// 改变任何格值，这里就是 0。
pub(crate) fn frame_diff_cells(before: &CanvasFrame, after: &CanvasFrame) -> usize {
    debug_assert_eq!(
        (before.width(), before.height()),
        (after.width(), after.height()),
        "撤回前后是同一张画布"
    );
    (0..before.width() as usize * before.height() as usize)
        .filter(|&index| before.bead_at(index) != after.bead_at(index))
        .count()
}

/// 当前 Unix 毫秒（[`SystemTime`]，无第三方时间库）。
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// 一份新会话的唯一标识（#80 (T3)，只用 std 能力）：`<unix 毫秒>-<进程号>-<
/// 进程内计数>`。进程内计数单调递增，同进程绝不重复；跨进程再叠加毫秒时间
/// 与进程号。
pub(crate) fn new_session_id(ts_ms: u64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);
    let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{ts_ms}-{}-{counter}", std::process::id())
}

/// Unix 毫秒 → UTC ISO-8601（秒精度、恒以 `Z` 结尾），如
/// `2025-12-29T09:20:00Z`。纯 std 的民用历换算。
pub(crate) fn format_utc(ts_ms: u64) -> String {
    let secs = ts_ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil_from_days（Howard Hinnant 的历法换算）。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::schema::{
        DrawCircleRequest, DrawCurveRequest, DrawDiamondRequest, DrawEllipseRequest,
        DrawLineRequest, DrawPixelsRequest, DrawRectRequest, DrawTriangleRequest, FloodFillRequest,
        GridRequest, MirrorRequest, OutlineRequest, PolygonRequest, RegionRequest,
        ReplaceColorRequest, RoundedRectRequest, SpriteRequest, SymmetryRequest,
    };
    use serde_json::json;

    /// #80 (T3)：`header` 行是冻结的 JSONL 契约 —— 字段名、字段顺序与可选
    /// `context` 的出现时机逐字节固定（T82 的 verify-log 按同一套类型解析）。
    /// 期望值是字面契约文本，不是由实现回算的序列化结果。
    #[test]
    fn header_lines_serialize_to_the_frozen_jsonl_contract() {
        let header = HeaderLine {
            schema_version: 1,
            session_id: "1767000000123-7-1".into(),
            pixeldraw_version: "0.3.0".into(),
            git_commit: "unknown".into(),
            palette_packs: vec![PalettePackLine {
                pack_id: 1,
                name: "mard-221".into(),
                version: "1.0.0".into(),
                sha256: "a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a".into(),
            }],
            created_at_utc: "2025-12-29T09:20:00Z".into(),
            context: None,
        };
        assert_eq!(
            serde_json::to_string(&LogLine::Header(header.clone())).unwrap(),
            concat!(
                "{\"type\":\"header\",\"schema_version\":1,",
                "\"session_id\":\"1767000000123-7-1\",",
                "\"pixeldraw_version\":\"0.3.0\",",
                "\"git_commit\":\"unknown\",",
                "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
                "\"sha256\":\"a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a\"}],",
                "\"created_at_utc\":\"2025-12-29T09:20:00Z\"}"
            )
        );

        // 传入 context 时整行末尾多出 `context` 对象（键按字典序）；不传时
        // 一个字段都不多。
        let mut context = BTreeMap::new();
        context.insert("model".to_string(), json!("m1"));
        context.insert("prompt".to_string(), json!("画一只猫"));
        let with_context = HeaderLine {
            context: Some(context),
            ..header
        };
        assert_eq!(
            serde_json::to_string(&LogLine::Header(with_context)).unwrap(),
            concat!(
                "{\"type\":\"header\",\"schema_version\":1,",
                "\"session_id\":\"1767000000123-7-1\",",
                "\"pixeldraw_version\":\"0.3.0\",",
                "\"git_commit\":\"unknown\",",
                "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
                "\"sha256\":\"a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a\"}],",
                "\"created_at_utc\":\"2025-12-29T09:20:00Z\",",
                "\"context\":{\"model\":\"m1\",\"prompt\":\"画一只猫\"}}"
            )
        );
    }

    /// #80/#83：`context` 的值是任意 JSON —— 数字、布尔、数组都原样写进
    /// header、原样读回；「键与值都是字符串」的旧假设不再成立。
    #[test]
    fn context_accepts_numbers_booleans_and_arrays() {
        let header = HeaderLine {
            schema_version: 1,
            session_id: "1767000000123-7-1".into(),
            pixeldraw_version: "0.3.0".into(),
            git_commit: "unknown".into(),
            palette_packs: vec![PalettePackLine {
                pack_id: 1,
                name: "mard-221".into(),
                version: "1.0.0".into(),
                sha256: "a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a".into(),
            }],
            created_at_utc: "2025-12-29T09:20:00Z".into(),
            context: Some(BTreeMap::from([
                ("seed".to_string(), json!(42)),
                ("draft".to_string(), json!(true)),
                ("tags".to_string(), json!(["猫", "像素"])),
                ("model".to_string(), json!("m1")),
            ])),
        };
        let text = serde_json::to_string(&LogLine::Header(header.clone())).unwrap();
        assert!(
            text.ends_with(
                "\"context\":{\"draft\":true,\"model\":\"m1\",\"seed\":42,\"tags\":[\"猫\",\"像素\"]}}"
            ),
            "{text}"
        );
        let back: LogLine = serde_json::from_str(&text).unwrap();
        assert_eq!(back, LogLine::Header(header));
    }

    /// #80 (T3)：`op` 行同样是逐字节冻结的契约 —— `seq` / `ts_ms` / `tool` /
    /// `args` / `changed_cells` / `after_sha256` 的字段名与顺序固定，`args`
    /// 沿用 `DrawOp` 的序列化定义（`type` 判别 + 各操作字段），`sprite` 的
    /// 请求级模板随行内联，使重放器只凭单行 `args` 就能逐格复现。期望值是
    /// 字面契约文本。
    #[test]
    fn op_lines_serialize_to_the_frozen_jsonl_contract() {
        let create = OpLine {
            seq: 1,
            ts_ms: 1_767_000_000_123,
            tool: LogTool::CreateCanvas,
            args: LogArgs::CreateCanvas(CreateCanvasArgs {
                width: 2,
                height: 2,
                background: Background::White,
                background_color: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 F2".into(),
                    brush: None,
                })]),
                sprites: None,
            }),
            changed_cells: 5,
            after_sha256: "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30".into(),
        };
        assert_eq!(
            serde_json::to_string(&LogLine::Op(create)).unwrap(),
            concat!(
                "{\"type\":\"op\",\"seq\":1,\"ts_ms\":1767000000123,\"tool\":\"create_canvas\",",
                "\"args\":{\"width\":2,\"height\":2,\"background\":\"white\",",
                "\"ops\":[{\"type\":\"pixels\",\"pixels\":\"0 0 F2\"}]},",
                "\"changed_cells\":5,",
                "\"after_sha256\":\"7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30\"}"
            )
        );

        // `draw_batch` 行把本次调用的 `sprites` 模板一并内联（未引用的模板
        // 也随行保留），`symmetry` 子操作按原嵌套结构原样展开。
        let mut sprites = BTreeMap::new();
        sprites.insert(
            "心".to_string(),
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "F2".to_string())]),
                rows: vec!["a".to_string()],
            },
        );
        let draw = OpLine {
            seq: 2,
            ts_ms: 1_767_000_000_456,
            tool: LogTool::DrawBatch,
            args: LogArgs::DrawBatch(DrawBatchArgs {
                ops: vec![
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 1,
                        y1: 1,
                        color: "H7".into(),
                        brush: Some(2),
                    }),
                    DrawOp::Sprite(SpriteRequest {
                        name: "心".into(),
                        x: 0,
                        y: 0,
                        scale: None,
                        rotate: None,
                        flip_x: false,
                        flip_y: false,
                        legend: BTreeMap::new(),
                    }),
                ],
                sprites: Some(sprites),
            }),
            changed_cells: 3,
            after_sha256: "f256a242593665346a95de9db9aa78bf8d7b4d5d817e28b42ba65cdc2298a932".into(),
        };
        assert_eq!(
            serde_json::to_string(&LogLine::Op(draw)).unwrap(),
            concat!(
                "{\"type\":\"op\",\"seq\":2,\"ts_ms\":1767000000456,\"tool\":\"draw_batch\",",
                "\"args\":{\"ops\":[",
                "{\"type\":\"line\",\"x0\":0,\"y0\":0,\"x1\":1,\"y1\":1,\"color\":\"H7\",\"brush\":2},",
                "{\"type\":\"sprite\",\"name\":\"心\",\"x\":0,\"y\":0,\"flip_x\":false,\"flip_y\":false}],",
                "\"sprites\":{\"心\":{\"legend\":{\"a\":\"F2\"},\"rows\":[\"a\"]}}},",
                "\"changed_cells\":3,",
                "\"after_sha256\":\"f256a242593665346a95de9db9aa78bf8d7b4d5d817e28b42ba65cdc2298a932\"}"
            )
        );

        // `undo` 行的 `steps` 是实际生效的撤回步数（重放器按它从栈尾回退）。
        let undo = OpLine {
            seq: 3,
            ts_ms: 1_767_000_000_789,
            tool: LogTool::Undo,
            args: LogArgs::Undo(UndoArgs { steps: 2 }),
            changed_cells: 1,
            after_sha256: "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61".into(),
        };
        assert_eq!(
            serde_json::to_string(&LogLine::Op(undo)).unwrap(),
            concat!(
                "{\"type\":\"op\",\"seq\":3,\"ts_ms\":1767000000789,\"tool\":\"undo\",",
                "\"args\":{\"steps\":2},\"changed_cells\":1,",
                "\"after_sha256\":\"a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61\"}"
            )
        );
    }

    /// #80 (T3)：行类型 Serialize + Deserialize 双向 —— T82 的 verify-log 用
    /// 同一套类型读回这些行，往返必须逐字段相等：嵌套 `symmetry`（2 层）、
    /// `sprite` 的局部图例、`grid` 图例、`diamond` 的自定义反序列化、0.5 整数
    /// 倍中轴与可选字段的出现/省略都不能在往返里漂移。
    #[test]
    fn every_log_line_round_trips_through_serde() {
        let header = LogLine::Header(HeaderLine {
            schema_version: 1,
            session_id: "1767000000123-7-1".into(),
            pixeldraw_version: "0.3.0".into(),
            git_commit: "unknown".into(),
            palette_packs: vec![PalettePackLine {
                pack_id: 1,
                name: "mard-221".into(),
                version: "1.0.0".into(),
                sha256: "a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a".into(),
            }],
            created_at_utc: "2025-12-29T09:20:00Z".into(),
            context: Some(BTreeMap::from([("note".to_string(), json!("初稿"))])),
        });
        let create = LogLine::Op(OpLine {
            seq: 1,
            ts_ms: 1_767_000_000_123,
            tool: LogTool::CreateCanvas,
            args: LogArgs::CreateCanvas(CreateCanvasArgs {
                width: 2,
                height: 2,
                background: Background::Empty,
                background_color: Some("F2".into()),
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 -".into(),
                    brush: Some(1),
                })]),
                sprites: None,
            }),
            changed_cells: 5,
            after_sha256: "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30".into(),
        });
        let symmetric = LogLine::Op(OpLine {
            seq: 2,
            ts_ms: 1_767_000_001_000,
            tool: LogTool::DrawBatch,
            args: LogArgs::DrawBatch(DrawBatchArgs {
                ops: vec![
                    DrawOp::Symmetry(SymmetryRequest {
                        axis: "both".into(),
                        center_x: Some(7.5),
                        center_y: Some(5.0),
                        ops: vec![
                            DrawOp::Diamond(DrawDiamondRequest {
                                x: 0,
                                y: 0,
                                width: 3,
                                height: 3,
                                color: "F2".into(),
                                fill: true,
                                brush: None,
                            }),
                            DrawOp::Symmetry(SymmetryRequest {
                                axis: "x".into(),
                                center_x: None,
                                center_y: None,
                                ops: vec![DrawOp::Grid(GridRequest {
                                    x: 1,
                                    y: 1,
                                    legend: BTreeMap::from([("a".to_string(), "-".to_string())]),
                                    rows: vec!["a.a".to_string()],
                                    scale: Some(2),
                                    flip_x: true,
                                    flip_y: false,
                                })],
                            }),
                        ],
                    }),
                    DrawOp::Sprite(SpriteRequest {
                        name: "心".into(),
                        x: 2,
                        y: 3,
                        scale: Some(2),
                        rotate: Some(90),
                        flip_x: true,
                        flip_y: true,
                        legend: BTreeMap::from([("a".to_string(), "H7".to_string())]),
                    }),
                    DrawOp::Mirror(MirrorRequest {
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                        axis: "horizontal".into(),
                        center: Some(15.0),
                        skip_empty: Some(false),
                    }),
                ],
                sprites: Some(BTreeMap::from([(
                    "心".to_string(),
                    SpriteDef {
                        legend: BTreeMap::new(),
                        rows: vec!["a".to_string()],
                    },
                )])),
            }),
            changed_cells: 12,
            after_sha256: "0e44d1e68f9bf02d7c6ba605358f8c5d63bb99939e833eb4808a87b28134ccfe".into(),
        });
        let undo = LogLine::Op(OpLine {
            seq: 3,
            ts_ms: 1_767_000_002_000,
            tool: LogTool::Undo,
            args: LogArgs::Undo(UndoArgs { steps: 1 }),
            changed_cells: 1,
            after_sha256: "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61".into(),
        });
        for line in [header, create, symmetric, undo] {
            let text = serde_json::to_string(&line).unwrap();
            let back: LogLine = serde_json::from_str(&text).unwrap();
            assert_eq!(back, line, "{text}");
        }
    }

    /// #81/#82：`counts` 是标准 JSON 对象（`{"A1":4,"F2":1}`），键序就是冻结
    /// 的色卡包顺序 —— 不是字典序、也不是 `[code, count]` 对数组。序列化与
    /// 读回都必须保序，否则跨仓契约的「lockstep pack order」会被悄悄重排。
    #[test]
    fn bead_counts_serialize_as_an_ordered_json_object() {
        // H2（雪白）在色卡包里排在 F2（正红）之后：字典序会把 F2 放前面，
        // 保序序列化必须原样按向量顺序写出。
        let counts = BeadCounts(vec![("H2".to_string(), 3), ("F2".to_string(), 1)]);
        assert_eq!(
            serde_json::to_string(&counts).unwrap(),
            "{\"H2\":3,\"F2\":1}"
        );
        // 读回按文档顺序收集，不按字典序重排。
        let back: BeadCounts = serde_json::from_str("{\"H2\":3,\"F2\":1}").unwrap();
        assert_eq!(back, counts);
        assert_eq!(back.pairs()[0].0, "H2");
        assert_eq!(back.pairs()[1].0, "F2");
        assert_eq!(back.render(), "H2:3、F2:1");
        // 对数组是旧契约，读回必须失败（对象是唯一合法形态）。
        assert!(serde_json::from_str::<BeadCounts>(r#"[["H2",3]]"#).is_err());
    }

    /// 0.5 整数倍中轴在外部日志里可以写成整数字面量（如 `"center": 15`），
    /// 读回时必须落成同一个 `15.0`，不能因为记日志侧总写 `15.0` 就读不回
    /// 整数写法。
    #[test]
    fn integer_written_half_axis_values_parse_back() {
        let line: LogLine = serde_json::from_str(concat!(
            "{\"type\":\"op\",\"seq\":7,\"ts_ms\":1,\"tool\":\"draw_batch\",",
            "\"args\":{\"ops\":[{\"type\":\"mirror\",\"axis\":\"horizontal\",\"center\":15}]},",
            "\"changed_cells\":0,\"after_sha256\":\"aa\"}"
        ))
        .unwrap();
        assert_eq!(
            line,
            LogLine::Op(OpLine {
                seq: 7,
                ts_ms: 1,
                tool: LogTool::DrawBatch,
                args: LogArgs::DrawBatch(DrawBatchArgs {
                    ops: vec![DrawOp::Mirror(MirrorRequest {
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                        axis: "horizontal".into(),
                        center: Some(15.0),
                        skip_empty: None,
                    })],
                    sprites: None,
                }),
                changed_cells: 0,
                after_sha256: "aa".into(),
            })
        );
    }

    /// 一份固定内容的样例会话：header + 一次 `draw_batch` + 一次 `undo`，全部
    /// 取字面值，便于把整份 JSONL 钉成字面契约。
    fn sample_session() -> SessionLog {
        let mut log = SessionLog::start(StartSession {
            session_id: "1767000000123-7-1".into(),
            created_ts_ms: 1_767_000_000_123,
            stamp: BuildStamp {
                pixeldraw_version: "0.3.0".into(),
                git_commit: "unknown".into(),
            },
            pack: crate::palette::mard_221(),
            context: None,
        });
        log.record(
            1_767_000_000_456,
            LogArgs::DrawBatch(DrawBatchArgs {
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 F2".into(),
                    brush: None,
                })],
                sprites: None,
            }),
            1,
            "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30".into(),
        );
        log.record(
            1_767_000_000_789,
            LogArgs::Undo(UndoArgs { steps: 1 }),
            1,
            "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61".into(),
        );
        log
    }

    fn sample_finalize() -> FinalizeInput {
        FinalizeInput {
            exported_ts_ms: 1_767_000_001_000,
            canvas_sha256: "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61"
                .into(),
            bfp_sha256: "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0".into(),
            width: 2,
            height: 2,
            used_colors: 1,
            total_beads: 4,
            counts: vec![("H2".to_string(), 4)],
        }
    }

    /// #80 (T3)：`finalize` 行只在导出快照里追加（内存日志不动）。整份 JSONL
    /// 与 `log_body_sha256` 都是字面契约 —— 哈希期望值由独立实现（.NET
    /// SHA256）对 `finalize` 之前的三行正文（含每行 `\n`）算出，不是由实现
    /// 回算；`effective_ops` 是日志里的 `op` 行数。导出后再绘制，新快照仍带
    /// 全部历史（正文只增不改，`finalize` 每次都是新追加的一行）。
    #[test]
    fn finalize_appends_after_the_hash_of_every_earlier_line() {
        let mut log = sample_session();
        let export = log.export_jsonl(sample_finalize()).unwrap();
        // #83 (T6)：版本字面量随包版本升到 0.3.0 后，正文哈希由同一独立实现
        // （.NET SHA256）对新正文重算钉死。
        assert_eq!(
            export.log_body_sha256,
            "72973f4c75f70552713715799e20ba56c7b7f4032c7363952aa202c21120a103"
        );
        let expected = concat!(
            "{\"type\":\"header\",\"schema_version\":1,\"session_id\":\"1767000000123-7-1\",",
            "\"pixeldraw_version\":\"0.3.0\",\"git_commit\":\"unknown\",",
            "\"palette_packs\":[{\"pack_id\":1,\"name\":\"mard-221\",\"version\":\"1.0.0\",",
            "\"sha256\":\"a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a\"}],",
            "\"created_at_utc\":\"2025-12-29T09:20:00Z\"}\n",
            "{\"type\":\"op\",\"seq\":1,\"ts_ms\":1767000000456,\"tool\":\"draw_batch\",",
            "\"args\":{\"ops\":[{\"type\":\"pixels\",\"pixels\":\"0 0 F2\"}]},\"changed_cells\":1,",
            "\"after_sha256\":\"7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30\"}\n",
            "{\"type\":\"op\",\"seq\":2,\"ts_ms\":1767000000789,\"tool\":\"undo\",",
            "\"args\":{\"steps\":1},\"changed_cells\":1,",
            "\"after_sha256\":\"a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61\"}\n",
            "{\"type\":\"finalize\",\"exported_at_utc\":\"2025-12-29T09:20:01Z\",",
            "\"canvas_sha256\":\"a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61\",",
            "\"bfp_sha256\":\"0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0\",",
            "\"log_body_sha256\":\"72973f4c75f70552713715799e20ba56c7b7f4032c7363952aa202c21120a103\",",
            "\"effective_ops\":2,\"width\":2,\"height\":2,\"used_colors\":1,\"total_beads\":4,",
            "\"counts\":{\"H2\":4}}\n",
        );
        assert_eq!(String::from_utf8(export.jsonl.clone()).unwrap(), expected);

        // 导出不回写内存日志：同一会话再导出一次仍是同一正文与同一正文哈希。
        let again = log.export_jsonl(sample_finalize()).unwrap();
        assert_eq!(again.log_body_sha256, export.log_body_sha256);
        assert_eq!(again.jsonl, export.jsonl);

        // 导出快照后继续绘制：新快照仍包含全部历史，正文在末尾继续增长。
        log.record(
            1_767_000_002_000,
            LogArgs::DrawBatch(DrawBatchArgs {
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 H7".into(),
                    brush: None,
                })],
                sprites: None,
            }),
            1,
            "f256a242593665346a95de9db9aa78bf8d7b4d5d817e28b42ba65cdc2298a932".into(),
        );
        let later = log.export_jsonl(sample_finalize()).unwrap();
        let text = String::from_utf8(later.jsonl).unwrap();
        assert!(
            text.starts_with(expected.split("\"type\":\"finalize\"").next().unwrap()),
            "{text}"
        );
        assert!(text.contains("\"effective_ops\":3"), "{text}");
    }

    /// #80 (T3)：时间戳与 `session_id` 只用 std 能力。`format_utc` 的民用历
    /// 换算逐字面向量钉死（期望值由独立实现 .NET DateTime 对 Unix 秒算出，
    /// 含闰日、月末、世纪非闰年 2100 与 23:59:59 边界）；`new_session_id` 在
    /// 进程内绝不重复，且形态为 `<unix 毫秒>-<进程号>-<计数>`。
    #[test]
    fn timestamps_and_session_ids_come_from_std_time_only() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_700_000_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_utc(1_767_000_000_000), "2025-12-29T09:20:00Z");
        // 毫秒被截到秒精度。
        assert_eq!(format_utc(1_767_000_000_999), "2025-12-29T09:20:00Z");
        assert_eq!(format_utc(951_782_400_000), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(1_709_164_800_000), "2024-02-29T00:00:00Z");
        assert_eq!(format_utc(1_767_225_600_000), "2026-01-01T00:00:00Z");
        assert_eq!(format_utc(1_735_689_599_000), "2024-12-31T23:59:59Z");
        assert_eq!(format_utc(4_102_444_800_000), "2100-01-01T00:00:00Z");

        let first = new_session_id(1_767_000_000_123);
        let second = new_session_id(1_767_000_000_123);
        assert_ne!(first, second, "同一毫秒内连开两份会话也必须换 session_id");
        assert!(first.starts_with("1767000000123-"), "{first}");
        let counter = first.rsplit('-').next().unwrap();
        assert!(counter.parse::<u64>().is_ok(), "{first}");
        // now_ms() 是 Unix 毫秒量级（2023 年之后），不是秒或单调时钟。
        assert!(now_ms() > 1_700_000_000_000);
    }

    /// #80 (T3)：`header` 锁定可复现来源 —— 包版本、`build.rs` 注入的 git
    /// 提交（无 git 时 `"unknown"`）与 T78 口径的 `palette_sha256` 四元组。
    /// 版本期望值是字面值（T83 升版本时随包版本一起更新）。
    #[test]
    fn build_stamp_and_palette_quadruple_lock_the_reproducible_build() {
        let stamp = BuildStamp::current();
        assert_eq!(stamp.pixeldraw_version, "0.3.0");
        assert_eq!(stamp.git_commit, env!("PIXELDRAW_GIT_COMMIT"));
        assert!(
            stamp.git_commit == "unknown"
                || (stamp.git_commit.len() == 40
                    && stamp.git_commit.chars().all(|c| c.is_ascii_hexdigit())),
            "git_commit 必须是完整提交号或 unknown：{}",
            stamp.git_commit
        );

        let log = SessionLog::start(StartSession {
            session_id: "1767000000123-7-1".into(),
            created_ts_ms: 0,
            stamp,
            pack: crate::palette::mard_221(),
            context: None,
        });
        assert_eq!(
            log.header.palette_packs,
            vec![PalettePackLine {
                pack_id: 1,
                name: "mard-221".into(),
                version: "1.0.0".into(),
                sha256: "a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a".into(),
            }]
        );
        assert_eq!(log.header.schema_version, 1);
        assert_eq!(log.header.created_at_utc, "1970-01-01T00:00:00Z");
        assert_eq!(log.header.context, None);
    }

    /// True when `text` leaks one of the test's Chinese **color** names. Template
    /// names (`sprite.name`) and `context` keys are caller text and legitimately
    /// stay verbatim — only 颜色名 must never survive into `args`.
    fn leaks_color_names(text: &str) -> bool {
        ["正红", "纯黑", "中国红", "雪白", "明黄"]
            .iter()
            .any(|name| text.contains(name))
    }

    /// #80 (T3)：`args` 自足可重放 —— 18 种操作全覆盖，所有颜色字段（含
    /// `pixels` 载荷文本、`grid` / `sprite` 图例、`replace_color` 的 `map` 键值、
    /// `outline` 的底色与嵌套 `symmetry` 子操作）都归一为规范化色号或 `"-"`，
    /// 绝不出现中文名。期望值是逐操作手写的 `json!` 字面对象。
    #[test]
    fn recorded_args_normalize_every_draw_op_to_canonical_colors() {
        let pack = crate::palette::mard_221();
        let sprites = BTreeMap::from([(
            "心".to_string(),
            SpriteDef {
                legend: BTreeMap::from([
                    ("a".to_string(), "正红".to_string()),
                    ("b".to_string(), "纯黑".to_string()),
                ]),
                rows: vec!["ab".to_string()],
            },
        )]);
        let cases: Vec<(DrawOp, serde_json::Value)> = vec![
            (
                DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 正红 1 1 纯黑 2 2 -".into(),
                    brush: None,
                }),
                json!({"type": "pixels", "pixels": "0 0 F2 1 1 H7 2 2 -"}),
            ),
            (
                DrawOp::Line(DrawLineRequest {
                    x0: 0,
                    y0: 0,
                    x1: 2,
                    y1: 2,
                    color: "纯黑".into(),
                    brush: Some(1),
                }),
                json!({"type": "line", "x0": 0, "y0": 0, "x1": 2, "y1": 2, "color": "H7", "brush": 1}),
            ),
            (
                DrawOp::Rect(DrawRectRequest {
                    x0: 1,
                    y0: 1,
                    x1: 3,
                    y1: 3,
                    color: "正红".into(),
                    fill: true,
                    brush: None,
                }),
                json!({"type": "rect", "x0": 1, "y0": 1, "x1": 3, "y1": 3, "color": "F2", "fill": true}),
            ),
            (
                DrawOp::Triangle(DrawTriangleRequest {
                    x0: 0,
                    y0: 0,
                    x1: 2,
                    y1: 0,
                    x2: 1,
                    y2: 2,
                    color: "中国红".into(),
                    fill: false,
                    brush: Some(2),
                }),
                json!({"type": "triangle", "x0": 0, "y0": 0, "x1": 2, "y1": 0, "x2": 1, "y2": 2,
                       "color": "F5", "fill": false, "brush": 2}),
            ),
            (
                DrawOp::Circle(DrawCircleRequest {
                    x: 0,
                    y: 0,
                    diameter: 3,
                    color: "雪白".into(),
                    fill: true,
                    brush: None,
                }),
                json!({"type": "circle", "x": 0, "y": 0, "diameter": 3, "color": "H2", "fill": true}),
            ),
            (
                DrawOp::Ellipse(DrawEllipseRequest {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 2,
                    color: "明黄".into(),
                    fill: false,
                    brush: None,
                }),
                json!({"type": "ellipse", "x": 0, "y": 0, "width": 4, "height": 2,
                       "color": "A4", "fill": false}),
            ),
            (
                DrawOp::Diamond(DrawDiamondRequest {
                    x: 0,
                    y: 0,
                    width: 3,
                    height: 3,
                    color: "-".into(),
                    fill: true,
                    brush: None,
                }),
                json!({"type": "diamond", "x": 0, "y": 0, "width": 3, "height": 3,
                       "color": "-", "fill": true}),
            ),
            (
                DrawOp::Curve(DrawCurveRequest {
                    points: vec![[0, 0], [3, 3]],
                    color: "正红".into(),
                    fill: false,
                    brush: None,
                }),
                json!({"type": "curve", "points": [[0, 0], [3, 3]], "color": "F2", "fill": false}),
            ),
            (
                DrawOp::Grid(GridRequest {
                    x: 0,
                    y: 0,
                    legend: BTreeMap::from([
                        ("a".to_string(), "正红".to_string()),
                        ("b".to_string(), "-".to_string()),
                    ]),
                    rows: vec!["ab".to_string()],
                    scale: None,
                    flip_x: false,
                    flip_y: false,
                }),
                json!({"type": "grid", "x": 0, "y": 0, "legend": {"a": "F2", "b": "-"},
                       "rows": ["ab"], "flip_x": false, "flip_y": false}),
            ),
            (
                DrawOp::Sprite(SpriteRequest {
                    name: "心".into(),
                    x: 0,
                    y: 0,
                    scale: None,
                    rotate: None,
                    flip_x: false,
                    flip_y: false,
                    legend: BTreeMap::from([("b".to_string(), "明黄".to_string())]),
                }),
                json!({"type": "sprite", "name": "心", "x": 0, "y": 0,
                       "flip_x": false, "flip_y": false, "legend": {"b": "A4"}}),
            ),
            (
                DrawOp::Polygon(PolygonRequest {
                    points: vec![[0, 0], [3, 0], [0, 3]],
                    color: "纯黑".into(),
                    fill: true,
                    brush: None,
                }),
                json!({"type": "polygon", "points": [[0, 0], [3, 0], [0, 3]],
                       "color": "H7", "fill": true}),
            ),
            (
                DrawOp::RoundedRect(RoundedRectRequest {
                    x0: 0,
                    y0: 0,
                    x1: 3,
                    y1: 3,
                    radius: 1,
                    color: "中国红".into(),
                    fill: false,
                    brush: Some(4),
                }),
                json!({"type": "rounded_rect", "x0": 0, "y0": 0, "x1": 3, "y1": 3, "radius": 1,
                       "color": "F5", "fill": false, "brush": 4}),
            ),
            (
                DrawOp::FloodFill(FloodFillRequest {
                    x: 1,
                    y: 1,
                    color: "-".into(),
                }),
                json!({"type": "flood_fill", "x": 1, "y": 1, "color": "-"}),
            ),
            (
                // `map` 的键和值都归一；两个别名解析到同一源色时折叠成一项。
                DrawOp::ReplaceColor(ReplaceColorRequest {
                    from: None,
                    to: None,
                    map: Some(BTreeMap::from([
                        ("正红".to_string(), "纯黑".to_string()),
                        ("F2".to_string(), "纯黑".to_string()),
                        ("-".to_string(), "明黄".to_string()),
                    ])),
                    x0: None,
                    y0: None,
                    x1: None,
                    y1: None,
                }),
                json!({"type": "replace_color", "map": {"-": "A4", "F2": "H7"}}),
            ),
            (
                DrawOp::CopyRegion(RegionRequest {
                    x0: 0,
                    y0: 0,
                    x1: 1,
                    y1: 1,
                    dx: Some(2),
                    dy: Some(2),
                    tx: None,
                    ty: None,
                    skip_empty: false,
                }),
                json!({"type": "copy_region", "x0": 0, "y0": 0, "x1": 1, "y1": 1,
                       "dx": 2, "dy": 2, "skip_empty": false}),
            ),
            (
                DrawOp::Mirror(MirrorRequest {
                    x0: None,
                    y0: None,
                    x1: None,
                    y1: None,
                    axis: "horizontal".into(),
                    center: None,
                    skip_empty: None,
                }),
                json!({"type": "mirror", "axis": "horizontal"}),
            ),
            (
                DrawOp::Outline(OutlineRequest {
                    color: "纯黑".into(),
                    connectivity: Some(8),
                    background: Some("雪白".into()),
                    x0: None,
                    y0: None,
                    x1: None,
                    y1: None,
                }),
                json!({"type": "outline", "color": "H7", "connectivity": 8, "background": "H2"}),
            ),
            (
                // 嵌套 `symmetry` 保持原结构，子操作逐层归一。
                DrawOp::Symmetry(SymmetryRequest {
                    axis: "x".into(),
                    center_x: Some(1.5),
                    center_y: None,
                    ops: vec![
                        DrawOp::Line(DrawLineRequest {
                            x0: 0,
                            y0: 0,
                            x1: 1,
                            y1: 1,
                            color: "正红".into(),
                            brush: None,
                        }),
                        DrawOp::Symmetry(SymmetryRequest {
                            axis: "y".into(),
                            center_x: None,
                            center_y: Some(0.5),
                            ops: vec![DrawOp::FloodFill(FloodFillRequest {
                                x: 2,
                                y: 2,
                                color: "纯黑".into(),
                            })],
                        }),
                    ],
                }),
                json!({"type": "symmetry", "axis": "x", "center_x": 1.5, "ops": [
                    {"type": "line", "x0": 0, "y0": 0, "x1": 1, "y1": 1, "color": "F2"},
                    {"type": "symmetry", "axis": "y", "center_y": 0.5, "ops": [
                        {"type": "flood_fill", "x": 2, "y": 2, "color": "H7"}
                    ]}
                ]}),
            ),
        ];
        assert_eq!(cases.len(), 18, "18 种操作全覆盖");
        for (op, expected) in &cases {
            let args = LogArgs::for_draw_batch(std::slice::from_ref(op), &sprites, pack).unwrap();
            let value = serde_json::to_value(&args).unwrap();
            assert_eq!(value["ops"][0], *expected, "{op:?}");
            let text = serde_json::to_string(&args).unwrap();
            assert!(!leaks_color_names(&text), "{text}");
        }

        // `replace_color` 的成对写法同样归一；请求级模板随行内联（未被引用的
        // 模板也随行保留），图例值一并归一。
        let args = LogArgs::for_draw_batch(
            &[DrawOp::ReplaceColor(ReplaceColorRequest {
                from: Some("中国红".into()),
                to: Some("-".into()),
                map: None,
                x0: Some(0),
                y0: Some(0),
                x1: Some(1),
                y1: Some(1),
            })],
            &sprites,
            pack,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&args).unwrap(),
            json!({
                "ops": [{"type": "replace_color", "from": "F5", "to": "-",
                         "x0": 0, "y0": 0, "x1": 1, "y1": 1}],
                "sprites": {"心": {"legend": {"a": "F2", "b": "H7"}, "rows": ["ab"]}}
            })
        );
        assert!(!leaks_color_names(&serde_json::to_string(&args).unwrap()));
    }

    /// #80 (T3)：`create_canvas` 行的 `args` 记录尺寸、初始铺色（含归一后的
    /// `background_color`）、初始 `ops` 与内联模板；`undo` 行记录实际生效的
    /// 撤回步数。
    #[test]
    fn create_canvas_and_undo_args_normalize_the_initial_fill() {
        let pack = crate::palette::mard_221();
        let create = LogArgs::for_create_canvas(
            2,
            2,
            Background::White,
            Some("正红"),
            Some(&[DrawOp::Pixels(DrawPixelsRequest {
                pixels: "0 0 纯黑".into(),
                brush: None,
            })]),
            &BTreeMap::new(),
            pack,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&create).unwrap(),
            json!({
                "width": 2, "height": 2, "background": "white", "background_color": "F2",
                "ops": [{"type": "pixels", "pixels": "0 0 H7"}]
            })
        );
        assert_eq!(create.tool(), LogTool::CreateCanvas);

        let empty =
            LogArgs::for_create_canvas(1, 1, Background::Empty, None, None, &BTreeMap::new(), pack)
                .unwrap();
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            json!({"width": 1, "height": 1, "background": "empty"})
        );

        let undo = LogArgs::for_undo(3);
        assert_eq!(serde_json::to_value(&undo).unwrap(), json!({"steps": 3}));
        assert_eq!(undo.tool(), LogTool::Undo);
    }
}
