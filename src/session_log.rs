//! 会话作画日志：随当前画布保存、只追加、永不截断的 JSONL 过程记录。
//!
//! 内存里保存在当前画布旁边，与 `undo` 的 16 步上限完全解耦：撤回只影响画布
//! 与撤回栈，日志行只增不改。导出快照时才把 `finalize` 行追加到输出副本，
//! 内存日志保持原样（后续 `draw_batch` 的新快照仍带全部历史）。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::bfp;
use crate::canvas::CanvasFrame;
use crate::palette::PalettePack;
use crate::schema::{Background, DrawOp, parse_pixels};
use crate::shapes::SpriteDef;

pub(crate) use crate::palette::hex_sha256;

/// 一条日志行：`header` / `op` / `finalize` 三类，UTF-8 + LF 的 JSONL。
///
/// `Serialize` 与 `Deserialize` 双向：写出的就是 `verify-log` 用同一套
/// 类型读回的字节契约，字段名固定为票面英文名、字段顺序固定为票面列出的顺序。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum LogLine {
    Header(HeaderLine),
    Op(OpLine),
    Finalize(FinalizeLine),
}

/// 一个色卡包在 `header.palette_packs` 里的四元组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PalettePackLine {
    pub(crate) pack_id: u16,
    pub(crate) name: String,
    pub(crate) version: String,
    /// `palette_sha256`（LF 归一后的色卡包 JSON 字节）。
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

/// `op` 行记录的工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LogTool {
    CreateCanvas,
    DrawBatch,
    Undo,
}

/// `op` 行：一次有效调用一行。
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

/// `op` 行的规范化参数。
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
    /// 内联的模板。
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

    /// `draw_batch` 行的规范化参数。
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

    /// `undo` 行的参数：实际生效的撤回步数。
    pub(crate) fn for_undo(steps: u64) -> Self {
        Self::Undo(UndoArgs { steps })
    }
}

/// 把一个工具颜色归一为规范化色号或 `"-"`。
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

/// 归一一个操作的所有颜色字段。
///
/// 18 种操作逐一分支，因为「哪些字段是颜色」是每个操作自己的参数知识；执行
/// 与序列化仍复用统一的 `DrawOp` 入口，新原语在这儿少一个分支就编译不过，会
/// 被迫补齐。`pixels` 的 `x y 颜色` 三元组文本重新渲染为规范化写法（单空格
/// 分隔），使整行 `args` 不携带任何调用侧拼写。
fn normalized_op(op: &DrawOp, pack: &PalettePack) -> Result<DrawOp, String> {
    let mut op = op.clone();
    let normalize_color = |color: &mut String| -> Result<(), String> {
        *color = canonical_color(pack, color)?;
        Ok(())
    };
    match &mut op {
        DrawOp::Line(req) => normalize_color(&mut req.color)?,
        DrawOp::Rect(req) => normalize_color(&mut req.color)?,
        DrawOp::Triangle(req) => normalize_color(&mut req.color)?,
        DrawOp::Circle(req) => normalize_color(&mut req.color)?,
        DrawOp::Ellipse(req) => normalize_color(&mut req.color)?,
        DrawOp::Diamond(req) => normalize_color(&mut req.color)?,
        DrawOp::Curve(req) => normalize_color(&mut req.color)?,
        DrawOp::Grid(req) => req.legend = normalized_legend(&req.legend, pack)?,
        DrawOp::Sprite(req) => req.legend = normalized_legend(&req.legend, pack)?,
        DrawOp::Polygon(req) => normalize_color(&mut req.color)?,
        DrawOp::RoundedRect(req) => normalize_color(&mut req.color)?,
        DrawOp::FloodFill(req) => normalize_color(&mut req.color)?,
        DrawOp::ReplaceColor(req) => {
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
        }
        DrawOp::Outline(req) => {
            normalize_color(&mut req.color)?;
            req.background = req
                .background
                .as_deref()
                .map(|color| canonical_color(pack, color))
                .transpose()?;
        }
        DrawOp::Symmetry(req) => req.ops = normalized_ops(&req.ops, pack)?,
        DrawOp::CopyRegion(_) | DrawOp::Mirror(_) => {}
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
            req.pixels = rendered;
        }
    }
    Ok(op)
}

/// `create_canvas` 行的规范化参数：尺寸、初始铺色、初始 `ops` 与随行内联的
/// `sprites` 模板。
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

/// `draw_batch` 行的规范化参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawBatchArgs {
    pub(crate) ops: Vec<DrawOp>,
    /// 请求级模板随行内联（未被引用的模板一并保留）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sprites: Option<BTreeMap<String, SpriteDef>>,
}

/// `undo` 行的参数。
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

/// `finalize` 行：只在导出快照里追加到输出副本，内存日志不动。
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

/// 构建期版本信息：`header` 锁定它，数年后仍能定位完全一致的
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

/// 开一份新会话日志的输入：成功的 `create_canvas` 安装新画布时
/// 用它开新日志，`seq` 随之从 1 重新开始。
#[derive(Debug, Clone)]
pub(crate) struct StartSession {
    /// 唯一会话标识（[`new_session_id`] 构造；同进程内绝不重复）。
    pub(crate) session_id: String,
    pub(crate) created_ts_ms: u64,
    pub(crate) stamp: BuildStamp,
    /// 当前画布锁定的色卡包，进 `header.palette_packs`（
    /// `palette_sha256` 口径）。
    pub(crate) pack: &'static PalettePack,
    /// `create_canvas` 传入的私有 `context`，只写入 `header`、不参与重放。
    pub(crate) context: Option<BTreeMap<String, serde_json::Value>>,
}

/// `finalize` 行的调用方输入：`log_body_sha256` 与 `effective_ops`
/// 由日志自己算出，其余来自导出那一刻的画布与 `.bfp` 快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FinalizeInput {
    pub(crate) exported_ts_ms: u64,
    pub(crate) canvas_sha256: String,
    /// 成品 `.bfp` 字节的 SHA-256，由调用方传入。
    pub(crate) bfp_sha256: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) used_colors: u64,
    pub(crate) total_beads: u64,
    /// `(code, count)` 对，按色卡包顺序；写进 `finalize` 时转成保序的
    /// [`BeadCounts`] JSON 对象。
    pub(crate) counts: Vec<(String, u64)>,
}

/// 一份会话的只追加作画日志。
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

    /// 画布创建时间（`header.created_at_utc`，manifest 口径）。
    pub(crate) fn created_at_utc(&self) -> &str {
        &self.header.created_at_utc
    }

    /// 导出快照：完整 JSONL（正文 + 新追加的 `finalize` 行）。
    ///
    /// 只读内存日志：`finalize` 仅进入输出副本，二次导出仍得到同一正文，
    /// 后续绘制的新快照继续带着全部历史。序列化在调用方的阻塞线程里执行。
    pub(crate) fn export_jsonl(&self, finalize: FinalizeInput) -> Result<Vec<u8>, String> {
        let mut body: Vec<u8> = Vec::new();
        push_line(&mut body, &LogLineRef::Header(&self.header))?;
        for op in &self.ops {
            push_line(&mut body, &LogLineRef::Op(op))?;
        }
        let line = FinalizeLine {
            exported_at_utc: format_utc(finalize.exported_ts_ms),
            canvas_sha256: finalize.canvas_sha256,
            bfp_sha256: finalize.bfp_sha256,
            log_body_sha256: hex_sha256(&body),
            effective_ops: self.ops.len() as u64,
            width: finalize.width,
            height: finalize.height,
            used_colors: finalize.used_colors,
            total_beads: finalize.total_beads,
            counts: finalize.counts.into(),
        };
        push_line(&mut body, &LogLineRef::Finalize(&line))?;
        Ok(body)
    }
}

/// Borrowing view of one log line for serialization: the export path only
/// reads the in-memory log, so no [`LogLine`] (and no [`OpLine`]) is cloned
/// while a long session is written out.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum LogLineRef<'a> {
    Header(&'a HeaderLine),
    Op(&'a OpLine),
    Finalize(&'a FinalizeLine),
}

/// Append one JSONL line (its JSON text plus the trailing LF) to `out`.
fn push_line(out: &mut Vec<u8>, line: &LogLineRef<'_>) -> Result<(), String> {
    serde_json::to_writer(&mut *out, line).map_err(|err| format!("日志行序列化失败：{err}"))?;
    out.push(b'\n');
    Ok(())
}

/// 画布快照 → `canvas_sha256`。
///
/// 复用 [`bfp::canvas_sha256`] 的公共入口：`op` 行的 `after_sha256` 与
/// `finalize` 行的 `canvas_sha256` 都从这里取，格子矩阵由快照的稳定豆子身份
/// 逐格拼出。
pub(crate) fn frame_sha256(frame: &CanvasFrame) -> Result<String, String> {
    let cells = frame.bead_cells();
    bfp::canvas_sha256(frame.width() as u16, frame.height() as u16, &cells)
}

/// 撤回前后逐格对比实际变化的格子数—— `undo` 行的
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
    before
        .bead_cells()
        .into_iter()
        .zip(after.bead_cells())
        .filter(|(old, new)| old != new)
        .count()
}

/// 当前 Unix 毫秒（[`SystemTime`]，无第三方时间库）。
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// 一份新会话的唯一标识（只用 std 能力）：`<unix 毫秒>-<进程号>-<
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
    use super::*;

    use crate::schema::{
        DrawDiamondRequest, DrawPixelsRequest, DrawRectRequest, GridRequest, ReplaceColorRequest,
    };
    use crate::shapes::SpriteDef;

    fn stamp(x: i32, y: i32, color: &str) -> crate::canvas::PixelUpdate {
        crate::canvas::PixelUpdate {
            x,
            y,
            color: color.into(),
        }
    }

    fn start() -> StartSession {
        StartSession {
            session_id: "s1".into(),
            created_ts_ms: 1_767_000_000_000,
            stamp: BuildStamp {
                pixeldraw_version: "0.3.0".into(),
                git_commit: "abc".into(),
            },
            pack: crate::palette::mard_221(),
            context: None,
        }
    }

    fn finalize() -> FinalizeInput {
        FinalizeInput {
            exported_ts_ms: 1_767_000_060_000,
            canvas_sha256: "canvas".into(),
            bfp_sha256: "bfp".into(),
            width: 2,
            height: 2,
            used_colors: 1,
            total_beads: 4,
            counts: vec![("H2".into(), 4)],
        }
    }

    fn body_only(export: &[u8]) -> Vec<u8> {
        let without_trailing = &export[..export.len() - 1];
        let split = without_trailing
            .iter()
            .rposition(|byte| *byte == b'\n')
            .expect("header and op lines end in newlines");
        export[..=split].to_vec()
    }

    fn lines(export: &[u8]) -> Vec<serde_json::Value> {
        std::str::from_utf8(export)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn header_locks_the_schema_versions_and_pack() {
        let log = SessionLog::start(start());
        let export = log.export_jsonl(finalize()).unwrap();
        let text = std::str::from_utf8(&export).unwrap();
        let first = text.lines().next().unwrap();
        let header: serde_json::Value = serde_json::from_str(first).unwrap();
        assert_eq!(header["type"], "header");
        assert_eq!(header["schema_version"], 1);
        assert_eq!(header["session_id"], "s1");
        assert_eq!(header["pixeldraw_version"], "0.3.0");
        assert_eq!(header["git_commit"], "abc");
        assert_eq!(header["created_at_utc"], "2025-12-29T09:20:00Z");
        assert!(header.get("context").is_none(), "no context means no field");
        let pack = &header["palette_packs"][0];
        assert_eq!(pack["pack_id"], 1);
        assert_eq!(pack["name"], "mard-221");
        assert_eq!(pack["version"], "1.0.0");
        assert_eq!(pack["sha256"], crate::palette::mard_221().sha256());
        // Field order is part of the wire contract.
        let order = [
            "schema_version",
            "session_id",
            "pixeldraw_version",
            "git_commit",
            "palette_packs",
            "created_at_utc",
        ];
        let mut last = 0;
        for key in order {
            let at = first.find(&format!("\"{key}\":")).expect(key);
            assert!(at > last, "{key} out of order: {first}");
            last = at;
        }
    }

    #[test]
    fn context_is_written_only_into_the_header() {
        let mut session = start();
        session.context = Some(BTreeMap::from([
            ("model".to_string(), serde_json::json!("m1")),
            ("prompt".to_string(), serde_json::json!("画一只猫")),
            ("nested".to_string(), serde_json::json!({"a": [1, 2]})),
        ]));
        let export = SessionLog::start(session).export_jsonl(finalize()).unwrap();
        let header: serde_json::Value = serde_json::from_str(
            std::str::from_utf8(&export)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(header["context"]["model"], "m1");
        assert_eq!(header["context"]["nested"]["a"], serde_json::json!([1, 2]));
    }

    #[test]
    fn op_lines_record_sequence_tool_and_normalized_args() {
        let mut log = SessionLog::start(start());
        log.record(
            1,
            LogArgs::CreateCanvas(CreateCanvasArgs {
                width: 2,
                height: 2,
                background: Background::White,
                background_color: None,
                ops: None,
                sprites: None,
            }),
            4,
            "sha1".into(),
        );
        log.record(
            2,
            LogArgs::for_draw_batch(
                &[DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 正红 1 1 f2".into(),
                    brush: None,
                })],
                &BTreeMap::new(),
                crate::palette::mard_221(),
            )
            .unwrap(),
            2,
            "sha2".into(),
        );
        log.record(3, LogArgs::for_undo(2), 1, "sha3".into());
        let export = log.export_jsonl(finalize()).unwrap();
        let rows = lines(&export);
        assert_eq!(rows[1]["type"], "op");
        assert_eq!(rows[1]["seq"], 1);
        assert_eq!(rows[1]["tool"], "create_canvas");
        assert_eq!(rows[1]["ts_ms"], 1);
        assert_eq!(rows[1]["changed_cells"], 4);
        assert_eq!(rows[1]["after_sha256"], "sha1");
        assert_eq!(rows[1]["args"]["width"], 2);
        assert_eq!(rows[1]["args"]["background"], "white");
        assert_eq!(rows[2]["tool"], "draw_batch");
        assert_eq!(rows[2]["args"]["ops"][0]["pixels"], "0 0 F2 1 1 F2");
        assert_eq!(rows[3]["tool"], "undo");
        assert_eq!(rows[3]["args"]["steps"], 2);
    }

    #[test]
    fn args_normalization_rewrites_every_colour_field() {
        let pack = crate::palette::mard_221();
        let mut sprites = BTreeMap::new();
        sprites.insert(
            "t".to_string(),
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "雪白".to_string())]),
                rows: vec!["aa".to_string()],
            },
        );
        let ops = vec![
            DrawOp::Diamond(DrawDiamondRequest {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
                color: "正红".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::Rect(DrawRectRequest {
                x0: 0,
                y0: 0,
                x1: 1,
                y1: 1,
                color: "-".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::from([("a".to_string(), "h2".to_string())]),
                rows: vec!["a".to_string()],
                scale: None,
                flip_x: false,
                flip_y: false,
            }),
            DrawOp::ReplaceColor(ReplaceColorRequest {
                from: Some("纯黑".into()),
                to: Some("H2".into()),
                map: None,
                x0: None,
                y0: None,
                x1: None,
                y1: None,
            }),
        ];
        let args = LogArgs::for_draw_batch(&ops, &sprites, pack).unwrap();
        let LogArgs::DrawBatch(args) = &args else {
            panic!("expected draw_batch");
        };
        assert_eq!(
            args.ops[0],
            DrawOp::Diamond(DrawDiamondRequest {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
                color: "F2".into(),
                fill: true,
                brush: None,
            })
        );
        assert_eq!(
            args.ops[1],
            DrawOp::Rect(DrawRectRequest {
                x0: 0,
                y0: 0,
                x1: 1,
                y1: 1,
                color: "-".into(),
                fill: true,
                brush: None,
            })
        );
        let t = args.sprites.as_ref().unwrap().get("t").unwrap();
        assert_eq!(t.legend["a"], "H2");
        let LogArgs::DrawBatch(grid) =
            LogArgs::for_draw_batch(&ops[2..3], &BTreeMap::new(), pack).unwrap()
        else {
            panic!();
        };
        let DrawOp::Grid(grid) = &grid.ops[0] else {
            panic!();
        };
        assert_eq!(grid.legend["a"], "H2");
        assert_eq!(t.rows, ["aa"]);
        let DrawOp::ReplaceColor(replace) = &args.ops[3] else {
            panic!();
        };
        assert_eq!(replace.from.as_deref(), Some("H7"));
        assert_eq!(replace.to.as_deref(), Some("H2"));
    }

    #[test]
    fn replace_color_map_conflicts_are_rejected() {
        let pack = crate::palette::mard_221();
        let map = BTreeMap::from([
            ("正红".to_string(), "纯黑".to_string()),
            ("F2".to_string(), "雪白".to_string()),
        ]);
        let err = LogArgs::for_draw_batch(
            &[DrawOp::ReplaceColor(ReplaceColorRequest {
                from: None,
                to: None,
                map: Some(map),
                x0: None,
                y0: None,
                x1: None,
                y1: None,
            })],
            &BTreeMap::new(),
            pack,
        )
        .unwrap_err();
        assert!(err.contains("冲突"), "{err}");
    }

    #[test]
    fn finalize_line_appends_body_hash_summary_and_ordered_counts() {
        let mut log = SessionLog::start(start());
        log.record(
            1,
            LogArgs::CreateCanvas(CreateCanvasArgs {
                width: 2,
                height: 2,
                background: Background::White,
                background_color: None,
                ops: None,
                sprites: None,
            }),
            4,
            "sha1".into(),
        );
        let mut input = finalize();
        input.counts = vec![("F2".into(), 1), ("H2".into(), 3)];
        let export = log.export_jsonl(input).unwrap();
        let body = body_only(&export);
        let rows = lines(&export);
        let finalize = rows.last().unwrap();
        assert_eq!(finalize["type"], "finalize");
        assert_eq!(finalize["exported_at_utc"], "2025-12-29T09:21:00Z");
        assert_eq!(finalize["canvas_sha256"], "canvas");
        assert_eq!(finalize["bfp_sha256"], "bfp");
        assert_eq!(finalize["log_body_sha256"], hex_sha256(&body));
        assert_eq!(finalize["effective_ops"], 1);
        assert_eq!(finalize["width"], 2);
        assert_eq!(finalize["height"], 2);
        assert_eq!(finalize["used_colors"], 1);
        assert_eq!(finalize["total_beads"], 4);
        // The counts object keeps the frozen palette order, not sorted keys.
        let counts = std::str::from_utf8(&export)
            .unwrap()
            .lines()
            .last()
            .unwrap();
        assert!(counts.contains("{\"F2\":1,\"H2\":3}"), "{counts}");
    }

    #[test]
    fn exporting_never_mutates_the_in_memory_log() {
        let mut log = SessionLog::start(start());
        log.record(
            1,
            LogArgs::CreateCanvas(CreateCanvasArgs {
                width: 1,
                height: 1,
                background: Background::Empty,
                background_color: None,
                ops: None,
                sprites: None,
            }),
            0,
            "sha1".into(),
        );
        let first = log.export_jsonl(finalize()).unwrap();
        let second = log.export_jsonl(finalize()).unwrap();
        assert_eq!(first, second, "a second export sees the same body");
        assert_eq!(
            lines(&first).len(),
            3,
            "header + one op + one finalize, exported without mutating"
        );
        assert_eq!(log.ops.len(), 1);
    }

    #[test]
    fn bead_counts_serialize_in_vector_order_and_parse_back() {
        let counts = BeadCounts::from(vec![
            ("F2".to_string(), 1),
            ("H2".to_string(), 3),
            ("H7".to_string(), 2),
        ]);
        let json = serde_json::to_string(&counts).unwrap();
        assert_eq!(json, "{\"F2\":1,\"H2\":3,\"H7\":2}");
        let parsed: BeadCounts = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.pairs(), counts.pairs());
        assert_eq!(counts.render(), "F2:1、H2:3、H7:2");
    }

    #[test]
    fn log_lines_round_trip_through_serde() {
        let header = HeaderLine {
            schema_version: 1,
            session_id: "s".into(),
            pixeldraw_version: "0.3.0".into(),
            git_commit: "abc".into(),
            palette_packs: vec![PalettePackLine {
                pack_id: 1,
                name: "mard-221".into(),
                version: "1.0.0".into(),
                sha256: "x".into(),
            }],
            created_at_utc: "2025-12-29T09:20:00Z".into(),
            context: Some(BTreeMap::from([("k".to_string(), serde_json::json!(1))])),
        };
        let op = OpLine {
            seq: 1,
            ts_ms: 5,
            tool: LogTool::Undo,
            args: LogArgs::for_undo(1),
            changed_cells: 0,
            after_sha256: "y".into(),
        };
        let finalize = FinalizeLine {
            exported_at_utc: "z".into(),
            canvas_sha256: "c".into(),
            bfp_sha256: "b".into(),
            log_body_sha256: "l".into(),
            effective_ops: 1,
            width: 1,
            height: 1,
            used_colors: 0,
            total_beads: 0,
            counts: BeadCounts::default(),
        };
        for line in [
            LogLine::Header(header),
            LogLine::Op(op),
            LogLine::Finalize(finalize),
        ] {
            let json = serde_json::to_string(&line).unwrap();
            assert_eq!(serde_json::from_str::<LogLine>(&json).unwrap(), line);
        }
    }

    #[test]
    fn frame_hash_and_diff_follow_the_canvas_snapshot() {
        let mut canvas = crate::canvas::Canvas::new(2, 2, crate::palette::mard_221()).unwrap();
        let before = canvas.frame();
        canvas
            .paint(&[stamp(0, 0, "正红")], crate::canvas::BrushSize::One)
            .unwrap();
        let after = canvas.frame();
        assert_eq!(frame_diff_cells(&before, &after), 1);
        let expected = crate::bfp::canvas_sha256(2, 2, &after.bead_cells()).unwrap();
        assert_eq!(frame_sha256(&after).unwrap(), expected);
    }

    #[test]
    fn time_and_session_identifiers_are_std_only() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_767_000_000_000), "2025-12-29T09:20:00Z");
        assert_eq!(format_utc(1_709_164_800_000), "2024-02-29T00:00:00Z");
        let first = new_session_id(1);
        let second = new_session_id(1);
        assert_ne!(first, second);
        assert!(first.starts_with("1-"));
        assert!(now_ms() > 0);
    }

    #[test]
    fn hex_sha256_matches_the_known_digest() {
        assert_eq!(
            hex_sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
