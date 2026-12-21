use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rmcp::ErrorData as McpError;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo};
use rmcp::service::{Peer, RoleServer};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use serde::Serialize;

use crate::bfp;
use crate::canvas::{BrushSize, Canvas, CanvasError, CanvasFrame, CanvasSummary};
use crate::export::{
    ExportBuilder, ExportOutput, ExportPlan, ExportRole, OutputDirConfig, file_uri_to_path,
    persist_exports, plan_exports, resolve_export_dir, timestamp_stem, validate_dir_arg,
};
use crate::palette::{self, PalettePack};
use crate::pattern;
use crate::schema::{
    Background, CreateCanvasRequest, DEFAULT_MATCH_TOP_K, DrawBatchRequest, DrawCircleRequest,
    DrawCurveRequest, DrawDiamondRequest, DrawEllipseRequest, DrawLineRequest, DrawOp,
    DrawPixelsRequest, DrawRectRequest, DrawTriangleRequest, FloodFillRequest, GridRequest,
    ListColorsRequest, MAX_BATCH_OPS, MAX_CURVE_POINTS, MAX_MATCH_COLORS, MAX_MATCH_TOP_K,
    MIN_MATCH_TOP_K, MatchColorsRequest, MirrorRequest, OutlineRequest, PolygonRequest, PreparedOp,
    PreviewMode, RegionRequest, ReplaceColorRequest, ReturnPreview, RoundedRectRequest,
    SaveImageRequest, SpriteRequest, SymmetryRequest, UndoRequest, check_grid_budget,
    check_sprites, check_symmetry_depth, expanded_op_count, parse_batch_pixels,
};
use crate::session_log::{
    self, BeadCounts, BuildStamp, FinalizeInput, LogArgs, SessionLog, StartSession,
};
use crate::shapes::{self, SpriteDef};

#[derive(Clone)]
pub struct PixelDraw {
    /// The live drawing session: canvas plus its append-only log, replaced
    /// together under this one mutex.
    session: Arc<Mutex<Option<Session>>>,
    output_dir: OutputDirConfig,
    tool_router: ToolRouter<Self>,
}

/// One live drawing session. The canvas and the log that ships with it are
/// created, replaced and read as a unit, so they share one lock and can never
/// disagree about which picture the log describes.
struct Session {
    canvas: Canvas,
    log: SessionLog,
}

#[tool_router]
impl PixelDraw {
    #[cfg(test)]
    pub fn new(output_dir: PathBuf) -> Self {
        Self::from_output_config(OutputDirConfig::Explicit(output_dir))
    }

    pub(crate) fn from_output_config(output_dir: OutputDirConfig) -> Self {
        Self {
            session: Arc::new(Mutex::new(None)),
            output_dir,
            tool_router: Self::tool_router(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_default_output_dir(output_dir: PathBuf) -> Self {
        Self::from_output_config(OutputDirConfig::Default(output_dir))
    }

    #[tool(
        description = "创建指定尺寸的像素图纸并锁定色卡包：宽和高为 1 到 128 的像素数，(0,0) 为左上角。palette 只接受 \"221\"（唯一支持的 mard-221 色卡包，pack_id=1），可省略；色卡包创建时锁定、绘制中途不可更改，要换色卡包请重新 create_canvas 覆盖当前图纸。background 可选 white（默认，H2 白豆）或 empty（空格，不放豆，像素画导出透明、不计豆数）；background_color 为当前色卡包的中文名或 MARD 色号，整张铺该色豆，与 background 为 empty 互斥；颜色非法时不创建、不覆盖已有图纸。可选 ops 携带首轮绘制、可选 sprites 传入请求级模板：与 draw_batch 的 ops/sprites 同构（含 grid、sprite、polygon、rounded_rect、curve、mirror、outline、symmetry 在内的 18 种操作，契约见 draw_batch 描述与各操作 Schema），1 到 1024 步按顺序原子执行，任一步非法整次失败、不覆盖已有图纸与历史；初始 ops 就是初始画面、undo 从 0 步开始。可选 preview 取 pixel（8 倍 PNG）/grid（带 1px 细网格线与外围 0 基坐标标注）/none（只回文本）：带 ops 时省略默认 pixel，未传 ops 且省略只回文本；带 ops 时成功文本内含画布摘要。可选 context 传私有创作上下文（任意 JSON 对象）：只写入作画日志的 header 行，不参与绘制与重放。",
        annotations(
            title = "新建像素图纸",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    /// `pub(crate)` so the acceptance tests drive the real recording
    /// pipeline (tool handlers → session log) before replaying it offline.
    pub(crate) async fn create_canvas(
        &self,
        Parameters(CreateCanvasRequest {
            width,
            height,
            palette,
            background,
            background_color,
            ops,
            sprites,
            preview,
            context,
        }): Parameters<CreateCanvasRequest>,
    ) -> Result<CallToolResult, McpError> {
        let pack = match palette::parse_pack_choice(palette.as_deref()) {
            Ok(pack) => pack,
            Err(err) => return tool_error(err),
        };
        let background_color = background_color
            .as_deref()
            .map(str::trim)
            .filter(|color| !color.is_empty());
        let mut canvas = match Self::build_canvas(width, height, pack, background, background_color)
        {
            Ok(canvas) => canvas,
            Err(err) => return tool_error(err.to_string()),
        };
        // With `ops` the initial fill and every op are built on this temporary
        // canvas first — through the same pre-checked, atomic batch path
        // `draw_batch` uses — and only a fully successful batch is installed
        // below: one illegal step fails the whole call, and the previous
        // canvas, its history and the current preview stay untouched.
        let sprites = sprites.unwrap_or_default();
        let ops_used = ops.is_some();
        let mut warnings = Vec::new();
        let mut initial_writes = 0usize;
        if let Some(ops) = &ops {
            let parsed = match prepare_ops(ops, &sprites, Some(pack)) {
                Ok(parsed) => parsed,
                Err(message) => return tool_error(message),
            };
            match apply_ops(&mut canvas, ops, &parsed, &sprites) {
                Ok((total, batch_warnings)) => {
                    initial_writes = total;
                    warnings = batch_warnings;
                }
                Err(message) => return tool_error(message),
            }
            // The initial `ops` are the new canvas's initial picture, not an
            // undoable step: `undo` starts at 0 steps.
            canvas.clear_history();
        } else if !sprites.is_empty() {
            // `sprites` without `ops` places nothing and stores nothing, but
            // every template still validates at request level — format, colors
            // and the per-template budget — so no silent error survives.
            if let Err(message) = check_grid_budget(&[], &sprites)
                .map_err(|budget| budget.message())
                .and_then(|()| check_sprites(&sprites, Some(pack)))
            {
                return tool_error(message);
            }
        }
        // The whole-canvas summary is read off the fresh canvas before the
        // install; the preview encodes from the frame snapshot afterwards.
        let summary = canvas.summary();
        let frame = canvas.frame();
        // A successful install opens a new session log (unique `session_id`):
        // the `seq=1` `op` line self-contains the size, initial fill, initial
        // `ops` (colors normalized to canonical codes) and the inline
        // templates; `changed_cells` = initial fill W×H + initial op writes.
        // Normalization runs after execution succeeded, so every color is
        // resolvable; failed calls returned above and left the old session
        // untouched.
        let ts_ms = session_log::now_ms();
        let args = LogArgs::for_create_canvas(
            width,
            height,
            background,
            background_color,
            ops.as_deref(),
            &sprites,
            pack,
        )
        .expect("成功创建的画布参数必然可归一（颜色已在同一次执行中解析成功）");
        let mut log = SessionLog::start(StartSession {
            session_id: session_log::new_session_id(ts_ms),
            created_ts_ms: ts_ms,
            stamp: BuildStamp::current(),
            pack,
            context,
        });
        log.record(
            ts_ms,
            args,
            u64::from(width) * u64::from(height) + initial_writes as u64,
            session_log::frame_sha256(&frame).expect("画布快照的格子数等于 width×height"),
        );
        // The critical section only stores the new session; the preview
        // encodes from the snapshot after the lock is gone.
        *self.lock_session() = Some(Session { canvas, log });
        let mut text = format!(
            "已创建 {width}x{height} 像素图纸，已锁定色卡包 {}（pack_id={}）。多笔绘制请用 draw_batch 一次提交（原子、顺序执行，只回最终预览），尽量用 pixels 散点落豆、大面积再用图元；需要查色时再 list_colors（可按 series 过滤色系）。画完可查看返回的预览图，再继续修改和调整；画错可用 undo 撤回。绘制中途不能切换色卡包。",
            pack.name, pack.pack_id
        );
        if ops_used {
            // The one-call build embeds the canvas summary with the batch's
            // non-blocking warning list; an empty list renders no warning
            // section.
            text.push('\n');
            text.push_str(&summary_message(&summary, &warnings));
        }
        // No `ops` and no explicit `preview` answers with the text only; with
        // `ops` the preview defaults to `pixel`, and an explicit `none` is
        // text-only in every case: no PNG is encoded at all.
        let preview = preview.unwrap_or(if ops_used {
            PreviewMode::Pixel
        } else {
            PreviewMode::None
        });
        match preview {
            PreviewMode::Pixel => image_result(text, encode_preview(frame).await?),
            PreviewMode::Grid => image_result(text, encode_grid_preview(frame).await?),
            PreviewMode::None => tool_text(text),
        }
    }

    /// Build one canvas from the `create_canvas` background arguments: the
    /// `empty` / `background_color` mutual exclusion first, then the matching
    /// constructor. Shared with the offline `verify-log` replay.
    pub(crate) fn build_canvas(
        width: u32,
        height: u32,
        pack: &'static PalettePack,
        background: Background,
        background_color: Option<&str>,
    ) -> Result<Canvas, CanvasError> {
        if matches!(background, Background::Empty) && background_color.is_some() {
            return Err(CanvasError::InvalidOp {
                message: "background 为 empty 与 background_color 互斥，不能同时传入：empty 表示不放豆（留空格）；要整张铺色豆请只传 background_color，并省略 background 或设为 white。"
                    .into(),
            });
        }
        match background_color {
            Some(color) => Canvas::new_with_color(width, height, pack, color),
            None => match background {
                Background::White => Canvas::new(width, height, pack),
                Background::Empty => Canvas::new_empty(width, height, pack),
            },
        }
    }

    #[tool(
        description = "列出可用颜色，每行为「中文名 色号 #RRGGBB」。已创建图纸时列出该图纸锁定的色卡包；未创建时可传 palette（只接受 \"221\"，即 mard-221 色卡包，可省略）。可选 series 只列出一个 MARD 色系，合法值为 A、B、C、D、E、F、G、H、M（忽略首尾空白、大小写不敏感），非法值返回工具错误并列出合法色系。",
        annotations(
            title = "查询色表",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_colors(
        &self,
        Parameters(ListColorsRequest { palette, series }): Parameters<ListColorsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (pack, locked) = match self.read_only_pack(palette.as_deref()) {
            Ok(resolved) => resolved,
            Err(err) => return tool_error(err),
        };
        let mut text = match palette::format_list(pack, series.as_deref()) {
            Ok(text) => text,
            Err(err) => return tool_error(err),
        };
        if locked {
            text = format!(
                "当前图纸已锁定色卡包 {}（pack_id={}），以下为该色卡包的颜色。\n{text}",
                pack.name, pack.pack_id
            );
        }
        tool_text(text)
    }

    #[tool(
        description = "感知色差匹配：给一批十六进制目标色，按 Oklab 感知色差 Δ 在当前色卡包中由近到远给出最接近的 MARD 色号、中文名、真实 #RRGGBB 与 Δ。colors 为 1 到 64 个十六进制色值：可带 #、忽略首尾空白、6 位 ASCII 十六进制、大小写混写；拒绝 3 位简写、8 位含透明度、非法字符与空字符串，多个非法项一次聚合报错（带 1 基序号与原值，最多列前 10 条）。每个输入色一行，Δ=0.000 为精确命中、越小越接近。可选 palette 只接受 \"221\"（即 mard-221 色卡包，可省略），未创建图纸时生效；已有图纸时忽略并按画布锁定的色卡包匹配，首行注明已锁定。可选 top_k 为每个输入色的候选数，1 到 10、默认 3，超过色卡包长度时截断，0 或超范围整次拒绝。等距候选按色卡包既有顺序稳定排序。纯只读，不改画布与 undo 历史。",
        annotations(
            title = "感知色差匹配",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn match_colors(
        &self,
        Parameters(MatchColorsRequest {
            colors,
            palette,
            top_k,
        }): Parameters<MatchColorsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let top_k = match top_k {
            None => DEFAULT_MATCH_TOP_K,
            Some(value) if (MIN_MATCH_TOP_K..=MAX_MATCH_TOP_K).contains(&value) => value as usize,
            Some(value) => {
                return tool_error(format!(
                    "top_k 必须是 {MIN_MATCH_TOP_K} 到 {MAX_MATCH_TOP_K} 的整数，当前为 {value}。"
                ));
            }
        };
        if colors.is_empty() {
            return tool_error(format!(
                "colors 不能为空：请提供 1 到 {MAX_MATCH_COLORS} 个十六进制色值。"
            ));
        }
        if colors.len() > MAX_MATCH_COLORS {
            return tool_error(format!(
                "colors 最多 {MAX_MATCH_COLORS} 个色值，当前 {} 个。",
                colors.len()
            ));
        }
        let mut parsed = Vec::with_capacity(colors.len());
        let mut invalid: Vec<(usize, &str, String)> = Vec::new();
        for (position, raw) in colors.iter().enumerate() {
            match palette::parse_hex_color(raw) {
                Ok(rgb) => parsed.push(rgb),
                Err(reason) => invalid.push((position + 1, raw.as_str(), reason)),
            }
        }
        if !invalid.is_empty() {
            return tool_error(aggregated_hex_errors(&invalid));
        }
        // The pack is the one locked at canvas creation time; without a
        // canvas the request picks the pack exactly like `list_colors` does.
        let (pack, locked) = match self.read_only_pack(palette.as_deref()) {
            Ok(resolved) => resolved,
            Err(err) => return tool_error(err),
        };
        let mut text = if locked {
            format!(
                "当前图纸已锁定色卡包 {}（pack_id={}），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：",
                pack.name, pack.pack_id
            )
        } else {
            format!(
                "色卡包 {}（pack_id={}），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：",
                pack.name, pack.pack_id
            )
        };
        for rgb in parsed {
            let candidates: Vec<String> = palette::nearest_colors(pack.colors(), rgb, top_k)
                .into_iter()
                .map(|(_, color, delta)| {
                    format!(
                        "{} {} {} (Δ={delta:.3})",
                        color.name,
                        color.code,
                        color.hex()
                    )
                })
                .collect();
            text.push_str(&format!(
                "\n#{:02X}{:02X}{:02X} -> {}",
                rgb[0],
                rgb[1],
                rgb[2],
                candidates.join(" | ")
            ));
        }
        tool_text(text)
    }

    #[tool(
        description = "撤回最近的绘制步骤：每次成功的 draw_batch 记 1 步，create_canvas 清空历史且不可撤回；undo 历史最多保留 16 步，撤回后无法再恢复。可选 steps 为一次撤回的步数，必须是大于等于 1 的整数、默认 1。返回撤回后的 8 倍预览图。",
        annotations(
            title = "撤回绘制步骤",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    /// `pub(crate)` for the acceptance tests (see [`Self::create_canvas`]).
    pub(crate) async fn undo(
        &self,
        Parameters(UndoRequest { steps }): Parameters<UndoRequest>,
    ) -> Result<CallToolResult, McpError> {
        let steps = match steps {
            None => 1usize,
            Some(0) => return tool_error("steps 必须是大于等于 1 的整数，当前为 0。"),
            Some(steps) => steps as usize,
        };
        let outcome = {
            let mut guard = self.lock_session();
            let Some(session) = guard.as_mut() else {
                return tool_error("尚未创建图纸。请先调用 create_canvas。");
            };
            let canvas = &mut session.canvas;
            if canvas.undo_len() == 0 {
                return tool_error("没有可撤回的绘制步骤。");
            }
            let available = canvas.undo_len().min(steps);
            let before = canvas.frame();
            match canvas.undo(steps) {
                Ok(remaining) => {
                    let frame = canvas.frame();
                    // A successful `undo` records one `op` line even when the
                    // undone step changed no cell: it still moved the undo
                    // stack and must replay identically. `args.steps` is the
                    // effective step count and `changed_cells` the pre/post
                    // grid diff.
                    session.log.record(
                        session_log::now_ms(),
                        LogArgs::for_undo(available as u64),
                        session_log::frame_diff_cells(&before, &frame) as u64,
                        session_log::frame_sha256(&frame)
                            .expect("画布快照的格子数等于 width×height"),
                    );
                    Ok((available, remaining, frame, canvas.width(), canvas.height()))
                }
                Err(err) => Err(err.to_string()),
            }
        };
        match outcome {
            Ok((available, remaining, frame, width, height)) => {
                let png = encode_preview(frame).await?;
                image_result(
                    format!(
                        "已撤回 {available} 步，剩余可撤回 {remaining} 步，当前图纸 {width}x{height}。"
                    ),
                    png,
                )
            }
            Err(message) => tool_error(message),
        }
    }

    #[tool(
        description = "批量绘制：多笔合并进一次提交、按顺序原子执行、只回最终结果，不要拆成多次调用、不要并行调用绘制工具。ops 每项以 type 区分 18 种操作：pixels / line / rect / triangle / circle / ellipse / diamond / curve / grid / polygon / rounded_rect / flood_fill / replace_color / copy_region / mirror / outline / sprite / symmetry（字段契约见各操作 Schema；grid 是字符点阵操作，与 preview 的 grid 网格预览互不相干）。任一步非法（含颜色非法）整批拒绝、画布不变，成功整批记 1 步 undo。执行前预校验并聚合报错：最多列前 10 条带步骤序号的错误（更多时文末注明总数），未知色号附最接近的候选。上限：最多 1024 步（symmetry 子操作按展开计数、嵌套不超过 2 层）；pixels 累计原始字节不超过 2 MiB（2097152 字节）、总落点数不超过 65536；curve 的 points 最多 1024 个路径点；单个 grid 展开前不超过 16384 格，grid 与 sprite 摆放的非跳过单元（非 . 字符，展开前、不含 scale 放大）合计不超过 65536；超出一律执行前整批拒绝。可选 preview 取 pixel（默认，8 倍 PNG）/grid（带 1px 细网格线与外围 0 基坐标标注）/none（只回文本）；成功文本内含画布摘要（宽×高、锁定色卡包、剩余可撤回步数、已用颜色数、总豆子数与 code: count 列表）。几何图元 line/rect/rounded_rect/triangle/circle/ellipse/diamond/curve/polygon（含 curve 全部路径点与 polygon 全部顶点）的坐标为有界有符号整数 -128..=256：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝、画布不变；裁剪后 0 格写入不报错，按 1 基步骤序号给非阻塞警告，整批 0 写入不记 undo。circle 用左上角 (x,y) 与直径 diameter，ellipse 用左上角 (x,y) 与宽 width、高 height（Alois Zingl 外接矩形整数中点算法，无 L 形拐角、转置与四向对称，圆为八向对称），diamond 用左上角 (x,y) 与外接矩形 width/height（顶点锚定四边，奇边 1 格/偶边 2 格尖端，四向与转置严格对称）；尺寸均为 ≥1 的整数、超过 512 按 512，fill=false 取该填充的 1 格轮廓。rounded_rect 用对角两点 (x0,y0)-(x1,y1)（含端点，反序自动归一化）与圆角半径 radius：radius 为 0 等同同坐标的 rect，超过短边一半自动钳位（不报错），四角按直径 min(2×radius+1, min(w, h)) 的 Zingl 像素圆弧裁出圆角。curve 的 points 为 [x,y] 列表：2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点向心 Catmull-Rom 过点平滑样条（自动剔除 L 形拐角、方向无关），fill=true 把采样折线首尾闭合后按整数格心奇偶规则（含边界）填充内部（至少 3 个路径点），填充忽略 brush。polygon 用 3 到 1024 个 [x,y] 顶点（顶点为格心、末点到首点闭合），fill 按整数格心奇偶规则（含边界）填充、fill=false 沿顶点连线首尾闭合描边。rect/rounded_rect/triangle/circle/ellipse/diamond/polygon/curve 用 fill=true|false 区分填充/描边（curve 默认 false）；brush=1|2|4|8 从落点向右下涂满 N×N 并裁剪、不要求网格对齐，填充与 flood_fill 忽略 brush。所有 color 可用 - 清为空格（不是 H2 白豆）。grid 的 rows 为字符矩阵、legend 把单字符映射到色号或 -，. 跳过不覆盖；每行剔除 ASCII 空白后等宽，x/y 为左上角，可选 scale 1..=8 逐格放大、flip_x/flip_y 先于 scale 翻转。flood_fill 四连通替换种子点同色号区域。replace_color 有两种互斥写法：from/to 成对，或非空 map 批量映射（单遍原子替换、不串色，同源冲突拒绝）；可选含端点区域 x0/y0/x1/y1 全给或全省略（反序自动归一化），恒等映射或 0 匹配不记 undo。copy_region 复制含端点区域（dx/dy 或 tx/ty 互斥、二选一），源区域保留；skip_empty 默认 false 为整块覆盖、true 为透明叠加（源空格不覆盖目标），目标矩形超出画布自动裁剪、全裁空给非阻塞警告。mirror 把源区域镜像复制到轴线另一侧、源区域保留：axis 为 horizontal/vertical，center 为 0.5 的整数倍中轴（省略默认几何中心），可选源区域 x0/y0/x1/y1 全给或全省略，skip_empty 默认 true。outline 自动外轮廓描边：connectivity 为 4（默认）或 8，background 指定视为外部底色的格（默认 - 空格），只改写紧邻主体的 1 格宽外圈、绝不连锁蔓延。sprite 用 name 引用 sprites 请求级模板（模板名→{legend,rows}，最多 64 个、不跨调用，未引用也校验），以 (x,y) 为左上角摆放，变换顺序固定：rotate 顺时针 0/90/180/270 → flip_x/flip_y → scale 1..=8，op 的 legend 局部覆盖、op 侧优先。symmetry 对称绘制作用域：非空子 ops 每步写入即时同步到对称位置，axis 取 x/y/both（both 为四向对称），center_x/center_y 为 0.5 的整数倍中轴（省略默认几何中心），嵌套不超过 2 层。严格拒绝未知字段。颜色用当前色表的中文名或 MARD 色号，完整色表调用 list_colors。",
        annotations(
            title = "批量有序绘制",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    /// `pub(crate)` for the acceptance tests (see [`Self::create_canvas`]).
    /// `pub(crate)` for the acceptance tests (see [`Self::create_canvas`]).
    pub(crate) async fn draw_batch(
        &self,
        Parameters(DrawBatchRequest {
            ops,
            sprites,
            preview,
        }): Parameters<DrawBatchRequest>,
    ) -> Result<CallToolResult, McpError> {
        // Pre-execution validation shared with `create_canvas`'s initial ops:
        // the step-count limits and the whole-batch `pixels` budgets run before
        // any canvas work and outside the canvas lock. The `sprites` template
        // colors resolve against the locked palette, so a request carrying
        // `sprites` reads the locked pack first — a batch without a canvas is
        // rejected before anything could draw anyway.
        let sprites = sprites.unwrap_or_default();
        let pack = if sprites.is_empty() {
            None
        } else {
            let guard = self.lock_session();
            match guard.as_ref() {
                Some(session) => Some(session.canvas.pack()),
                None => return tool_error("尚未创建图纸。请先调用 create_canvas。"),
            }
        };
        let parsed = match prepare_ops(&ops, &sprites, pack) {
            Ok(parsed) => parsed,
            Err(message) => return tool_error(message),
        };
        let (total, warnings, frame, summary, width, height) = {
            let mut guard = self.lock_session();
            let Some(session) = guard.as_mut() else {
                return tool_error("尚未创建图纸。请先调用 create_canvas。");
            };
            let (total, warnings) = match apply_ops(&mut session.canvas, &ops, &parsed, &sprites) {
                Ok(result) => result,
                Err(message) => return tool_error(message),
            };
            // The whole-canvas summary is read before the lock is released;
            // the preview encodes from the frame snapshot afterwards.
            let summary = session.canvas.summary();
            let frame = session.canvas.frame();
            // A batch that wrote at least one cell records one `op` line (the
            // same rule as the undo step: errors, pre-validation rejections and
            // zero-write calls record nothing); `changed_cells` matches the
            // success text's "共绘制 N 个格" and `after_sha256` is the canvas
            // hash after the step.
            if total > 0 {
                let args = LogArgs::for_draw_batch(&ops, &sprites, session.canvas.pack())
                    .expect("成功执行的批量参数必然可归一（颜色已在同一次执行中解析成功）");
                session.log.record(
                    session_log::now_ms(),
                    args,
                    total as u64,
                    session_log::frame_sha256(&frame).expect("画布快照的格子数等于 width×height"),
                );
            }
            (
                total,
                warnings,
                frame,
                summary,
                session.canvas.width(),
                session.canvas.height(),
            )
        };
        let steps = expanded_op_count(&ops);
        // The success text embeds the canvas summary with the batch's
        // non-blocking warning list; an empty list renders no warning section.
        let text = format!(
            "批量已执行 {steps} 步，共绘制 {total} 个格，当前图纸 {width}x{height}。\n{}",
            summary_message(&summary, &warnings)
        );
        match preview.unwrap_or(PreviewMode::Pixel) {
            PreviewMode::Pixel => image_result(text, encode_preview(frame).await?),
            PreviewMode::Grid => image_result(text, encode_grid_preview(frame).await?),
            PreviewMode::None => tool_text(text),
        }
    }

    /// The one session lock: a plain [`std::sync::Mutex`], not an async one.
    ///
    /// Every critical section is purely synchronous in-memory work ending in a
    /// [`CanvasFrame`] snapshot — no `.await`, no PNG encoding and no disk I/O
    /// — so the lock never needs to be held across a yield point and a plain
    /// mutex is exactly the right tool. A poisoned lock is recovered instead
    /// of failing the tool call.
    fn lock_session(&self) -> MutexGuard<'_, Option<Session>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The color-card pack a read-only color query works against.
    ///
    /// The request's `palette` is validated first — the removed `"24"` /
    /// `"144"` tables and any other illegal value are clear tool errors on
    /// every tool, never silently ignored. An existing canvas then pins the
    /// pack it locked at creation time (ADR-0002: the pack is a canvas
    /// property), so both `list_colors` and `match_colors` report that lock;
    /// only a canvas-less server takes the requested pack.
    fn read_only_pack(
        &self,
        palette: Option<&str>,
    ) -> Result<(&'static PalettePack, bool), String> {
        let requested = palette::parse_pack_choice(palette)?;
        let guard = self.lock_session();
        match guard.as_ref() {
            Some(session) => Ok((session.canvas.pack(), true)),
            None => Ok((requested, false)),
        }
    }

    #[tool(
        description = "导出当前快照到指定唯一目录：必须传入 dir 指定保存目录（绝对路径直接保存到该目录，相对路径以「--output-dir → 客户端工作空间根目录（MCP roots）→ ./output」为基准解析，目录不存在会自动创建，禁止空字符串或纯空白）；若用户指定了保存路径或目标文件夹，首次调用必须直接传入最终 dir，严禁先存到其他目录再重复调用 save_image 或手工复制造成两处重复落盘；需要多种产物时请单次传 output=\"both\" 或 \"all\"，不要分多次导出。output 为 bfp（默认，写出 <stem>.bfp + <stem>.bflog.jsonl.zst + <stem>.manifest.json 三件套）、pixel（按尺寸动态最近邻放大的像素画 PNG：目标长边 ≤ 1024px，整数倍 8..=32×）、pattern（四边序号、逐格 MARD 色号、居中 5/10 格计数线——每 5 格黑色 2px 线、每 10 格红色加粗线（4px，紧凑小格自动回退 2px）、外框黑色 2px 线，52 格板每侧留 1 格、104 格板每侧留 2 格/轴向共留 4 格——与色号数量图例的拼豆图纸）、both（放大像素画 + 图纸，图纸文件名在扩展名前加 -pattern）或 all（三件套 + 两张 PNG 共五份、共享主干名）。默认出图均使用放大倍率的像素图，如果不是用户明确要求，请不要自行生成或输出 1× 像素原图。空格留白不计数，H2 是白豆。每个文件原子保存且不覆盖已有文件，任一目标已存在则整次拒绝、不写任何文件；多文件并非事务、中途失败会列出已保存文件；未创建图纸时不可调用。可选 filename 仅允许 ASCII 字母、数字、点、下划线和连字符，禁止路径、空名、尾点、空主干名、以 . 或 - 开头的名字及 Windows 设备名，可省略扩展名或带与 output 匹配的扩展名（如 .bfp / .png，大小写不敏感，不匹配即拒绝），补全后最多 200 字节；省略则按时间戳命名，重名最多尝试 100 个数字后缀（-k 插在派生后缀之前，如 <base>-1.bfp / <base>-1-pattern.png）。可选 return_preview 控制回传预览：pixel（默认）只附带 1 张与落盘倍率一致的动态放大像素画 PNG（目标长边 ≤ 1024px，整数倍 8..=32×，不回传拼豆图纸）、none 只返回保存路径与统计文本（不附带任何 PNG）、all 附带本次 output 导出的全部 PNG。可选 show_brand（布尔，默认 true）控制是否在拼豆图纸右上角显示「关注」徽标与「豆图工坊」标识（仅影响 pattern / both / all）；如果不是用户明确指出来，请不要取消右上角的标识（不要设为 false）。含 .bfp 导出时成功文本附 canvas_sha256、bfp_sha256、log_sha256。保存失败返回工具错误。",
        annotations(
            title = "导出图纸与数据包",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn save_image(
        &self,
        peer: Peer<RoleServer>,
        Parameters(request): Parameters<SaveImageRequest>,
    ) -> Result<CallToolResult, McpError> {
        // Only query MCP `roots/list` when `--output-dir` was omitted, a canvas
        // exists, and `dir` is a valid relative path (not invalid or absolute).
        let has_session = self.lock_session().is_some();
        let needs_root = has_session
            && self.output_dir.consults_workspace_roots()
            && !validate_dir_arg(&request.dir).unwrap_or(true);
        let workspace_root = if needs_root {
            query_primary_workspace_root(&peer).await
        } else {
            None
        };
        self.save_image_with_root(request, workspace_root.as_deref())
            .await
    }

    /// Core `save_image` implementation decoupled from the live MCP `Peer` so
    /// unit and acceptance tests can drive both `roots` and fallback paths
    /// directly.
    pub(crate) async fn save_image_with_root(
        &self,
        SaveImageRequest {
            dir,
            filename,
            output,
            return_preview,
            show_brand,
        }: SaveImageRequest,
        workspace_root: Option<&Path>,
    ) -> Result<CallToolResult, McpError> {
        let roles = output.roles();
        let with_trio = roles.contains(&ExportRole::Bfp);
        // One critical section takes the canvas frame, its whole-canvas
        // statistics and — for the data trio — the session-log snapshot whose
        // exported copy grows its own `finalize` line. The in-memory log is
        // never cleared: a later export still carries the whole session.
        let (frame, summary, log) = {
            let guard = self.lock_session();
            let Some(session) = guard.as_ref() else {
                return tool_error("尚未创建图纸。请先调用 create_canvas。");
            };
            (
                session.canvas.frame(),
                session.canvas.summary(),
                with_trio.then(|| session.log.clone()),
            )
        };

        let target_dir = match resolve_export_dir(&self.output_dir, workspace_root, &dir) {
            Ok(dir) => dir,
            Err(err) => return tool_error(err),
        };

        let autogenerated = filename.is_none();
        let base = filename.unwrap_or_else(timestamp_stem);
        // Validate every derived name (the `all` / trio companions included) and
        // preflight collisions before any payload is encoded, so an illegal name
        // or an existing target fails fast with no file written. The preflight
        // walks up to `MAX_SAVE_SUFFIX` + 1 directory probes, so it runs on a
        // blocking thread as well rather than stalling an async worker.
        let plan = match plan_exports_on_disk(target_dir.clone(), base, output, autogenerated).await
        {
            Ok(plan) => plan,
            Err(err) => return tool_error(err),
        };
        // Each PNG encodes on a blocking thread from the frame snapshot taken
        // above: the canvas lock is long gone and the async workers stay free.
        let mut pixel_png = None;
        let mut pattern_png = None;
        for role in plan.roles() {
            match role {
                ExportRole::Pixel => pixel_png = Some(encode_pixel_export(frame.clone()).await?),
                ExportRole::Pattern => {
                    pattern_png = Some(encode_pattern(frame.clone(), show_brand).await?)
                }
                ExportRole::Bfp | ExportRole::Log | ExportRole::Manifest => {}
            }
        }
        let counts: Vec<(String, u64)> = summary
            .counts
            .iter()
            .map(|(code, count)| ((*code).to_string(), *count as u64))
            .collect();
        // The data trio encodes, hashes and compresses on one blocking thread
        // from the owned snapshots.
        let trio = if with_trio {
            Some(
                encode_data_trio(frame.clone(), log.expect("三件套必带会话日志快照"), counts)
                    .await?,
            )
        } else {
            None
        };
        let images: Vec<String> = match return_preview.unwrap_or(ReturnPreview::Pixel) {
            // Text only: the saved paths and statistics, no PNG at all.
            ReturnPreview::None => Vec::new(),
            // Every PNG this `output` exported, in export order (the data trio
            // carries no PNG: `output=bfp` attaches none).
            ReturnPreview::All => [&pixel_png, &pattern_png]
                .into_iter()
                .flatten()
                .map(|png| STANDARD.encode(png))
                .collect(),
            // Always return the dynamically upscaled pixel-art PNG (`8..=32x`,
            // long side <= 1024px) matching the disk export scale: the pattern
            // sheet never rides back into the model's context, whatever
            // `output` exported — and a trio-only export still previews the
            // upscaled picture. Reuse `pixel_png` directly whenever this call
            // already encoded it.
            ReturnPreview::Pixel => {
                let png = match &pixel_png {
                    Some(png) => png.clone(),
                    None => encode_pixel_export(frame.clone()).await?,
                };
                vec![STANDARD.encode(png)]
            }
        };
        // The write phase (directory creation, temp file, atomic no-clobber
        // persist) is heavy blocking I/O and runs on a blocking thread too. The
        // payload set is assembled per write attempt: the manifest names the
        // `.bfp` and log files of its own set, so a suffix that advances under a
        // concurrent writer is the suffix the manifest reports.
        let hashes = trio.as_ref().map(|trio| {
            (
                trio.manifest.canvas_sha256.clone(),
                trio.manifest.bfp_sha256.clone(),
                trio.manifest.log_sha256.clone(),
            )
        });
        let build = move |names: &[String]| {
            assemble_export_set(roles, &trio, &pixel_png, &pattern_png, names)
        };
        let paths = match persist_exports_on_disk(target_dir, plan, Box::new(build)).await {
            Ok(paths) => paths,
            Err(err) => return tool_error(err),
        };
        let mut text = format!(
            "已保存 {}x{}，output={}：{}\n已用颜色 {} 种、豆子共 {} 颗。",
            frame.width(),
            frame.height(),
            output.as_str(),
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            summary.used_colors,
            summary.total_beads
        );
        // A `.bfp` export additionally reports the three hashes of what
        // landed — canvas, data file and compressed log.
        if let Some((canvas_sha256, bfp_sha256, log_sha256)) = &hashes {
            text.push_str(&format!(
                "\ncanvas_sha256={canvas_sha256}\nbfp_sha256={bfp_sha256}\nlog_sha256={log_sha256}"
            ));
        }
        // The compact low-frequency reference closes the answer when some code
        // is that rare — text only, the saved files are already on disk and
        // untouched by it.
        if let Some(reference) = compact_low_frequency_reference(&summary.counts) {
            text.push('\n');
            text.push_str(&reference);
        }
        let mut content = vec![ContentBlock::text(text)];
        for image in images {
            content.push(ContentBlock::image(image, "image/png"));
        }
        Ok(CallToolResult::success(content))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for PixelDraw {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "pixeldraw",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "PixelDraw：用强约束像素指令绘图，不要直接文生图，共 6 个工具：create_canvas 建图、draw_batch 批量绘制、undo 撤回、save_image 导出、match_colors 选色、list_colors 列色。推荐单轮工作流：match_colors / list_colors 定精简色盘 → create_canvas（可带首轮 ops 与 sprites 模板）铺底与主体 → draw_batch 补色块与细节（按需 preview: \"grid\" 自查坐标）→ save_image 导出。多笔合并进一次 draw_batch 提交（原子、顺序执行、只回最终结果），禁止并行调用多个绘制工具；画错用 undo({steps?}) 撤回：最多 16 步、撤回后无法再恢复，create_canvas 清空历史。调用 save_image 时必须显式传入 dir（目标保存目录，绝对路径或相对路径，目录不存在会自动创建）：用户指定了保存路径或目标文件夹时，首次调用必须直接传入最终 dir，严禁先存到其他目录再重复调用 save_image 或手工复制文件造成重复落盘；需要多种格式请单次使用 output: \"both\" 或 \"all\"。导出像素图默认使用动态放大倍率（8..=32×，长边 ≤ 1024px），如果不是用户明确要求，请不要输出像素原图；拼豆图纸默认保留右上角标识，如果不是用户明确指出来，请不要传 show_brand: false 取消。拼豆风格：用干净的扁平色块（flat shading），克制总色数，避免抖动和无意义的零散单颗豆子；精细局部优先 grid/sprite，大块面优先 polygon/rounded_rect/curve(fill)（自动闭合填充），对称结构用 symmetry/mirror，外缘用 outline 自动包边。ops 用 type 区分 18 种操作：pixels / line / rect / triangle / circle / ellipse / diamond / curve / grid / polygon / rounded_rect / flood_fill / replace_color / copy_region / mirror / outline / sprite / symmetry。grid 是字符点阵（legend 映色），与 preview 的 grid 网格预览互不相干；symmetry 的 axis 取 x/y/both（both 为四向对称）、center_x/center_y 为 0.5 的整数倍中轴、嵌套不超过 2 层。颜色只用当前锁定色卡包的中文名或 MARD 色号，非法即整批拒绝；契约细节见各工具描述与 Schema。",
            )
    }
}

/// Pre-execution validation of one `ops` batch, shared by `draw_batch` and
/// `create_canvas`'s initial `ops`: the step-count limit over the expanded op
/// tree (`symmetry` sub-operations included), the `symmetry` nesting cap, the
/// whole-batch `pixels` budgets (raw bytes and stamps, children included), the
/// `grid` budgets (per-matrix expansion cells and the batch non-skip total
/// shared with `sprite` placements, children included) and the request-scoped
/// `sprites` template definitions are enforced before any canvas work, and
/// every `pixels` payload is parsed exactly once so execution replays the parse
/// instead of tokenizing twice.
///
/// `pack` is the locked color-card pack the `sprites` legend values resolve
/// against; it is required whenever `sprites` is non-empty and unused
/// otherwise.
/// `pub(crate)` so the offline `verify-log` replayer  pre-validates
/// logged batches through exactly this entry — one shared `DrawOp` pipeline.
pub(crate) fn prepare_ops(
    ops: &[DrawOp],
    sprites: &BTreeMap<String, SpriteDef>,
    pack: Option<&'static PalettePack>,
) -> Result<Vec<PreparedOp>, String> {
    let steps = expanded_op_count(ops);
    if steps > MAX_BATCH_OPS {
        return Err(format!(
            "批量操作不能超过 {MAX_BATCH_OPS} 步，当前 {steps} 步。"
        ));
    }
    if ops.is_empty() {
        return Err("ops 不能为空。".into());
    }
    check_symmetry_depth(ops)?;
    let parsed = parse_batch_pixels(ops).map_err(|budget| budget.message())?;
    // The `grid` budgets are a layer of their own over the `pixels` ones and
    // run before any canvas work as well.
    check_grid_budget(ops, sprites).map_err(|budget| budget.message())?;
    // Every `sprites` template definition — referenced or not — validates at
    // request level so no malformed template survives as a silent error.
    check_sprites(sprites, pack)?;
    Ok(parsed)
}

/// The clipping-prone ops, by wire name, for the fully-clipped warning list.
///
/// A step whose legal parameters clip down to zero canvas cells is not an
/// error: it writes nothing and the batch result warns about it. The
/// non-clipping ops keep their own no-change semantics (flood_fill /
/// replace_color / outline record nothing when nothing matches).
fn clip_warned_op_name(op: &DrawOp) -> Option<&'static str> {
    match op {
        DrawOp::FloodFill(_) | DrawOp::ReplaceColor(_) | DrawOp::Outline(_) => None,
        _ => Some(op_name(op)),
    }
}

/// Whether a filled `polygon` that wrote nothing was actually clipped away.
///
/// A collinear ring inside the canvas has an empty fill set before any
/// clipping, so it is a legal zero-change step and must stay quiet. A fill that
/// exists unclipped but misses every canvas cell was clipped away and warns;
/// so does a degenerate empty fill whose whole vertex bounding box lies outside
/// the canvas.
fn polygon_fill_was_clipped_away(canvas: &Canvas, vertices: &[(i32, i32)]) -> bool {
    if !shapes::polygon_fill_points(vertices).is_empty() {
        return true;
    }
    let left = vertices.iter().map(|&(x, _)| x).min().unwrap_or(0);
    let top = vertices.iter().map(|&(_, y)| y).min().unwrap_or(0);
    let right = vertices.iter().map(|&(x, _)| x).max().unwrap_or(0);
    let bottom = vertices.iter().map(|&(_, y)| y).max().unwrap_or(0);
    right < 0 || bottom < 0 || left >= canvas.width() as i32 || top >= canvas.height() as i32
}

/// Wire name of one `ops` step, for the aggregated pre-validation error lines.
fn op_name(op: &DrawOp) -> &'static str {
    match op {
        DrawOp::Line(_) => "line",
        DrawOp::Rect(_) => "rect",
        DrawOp::Triangle(_) => "triangle",
        DrawOp::Circle(_) => "circle",
        DrawOp::Ellipse(_) => "ellipse",
        DrawOp::Diamond(_) => "diamond",
        DrawOp::Curve(_) => "curve",
        DrawOp::Grid(_) => "grid",
        DrawOp::Sprite(_) => "sprite",
        DrawOp::Polygon(_) => "polygon",
        DrawOp::RoundedRect(_) => "rounded_rect",
        DrawOp::FloodFill(_) => "flood_fill",
        DrawOp::ReplaceColor(_) => "replace_color",
        DrawOp::CopyRegion(_) => "copy_region",
        DrawOp::Mirror(_) => "mirror",
        DrawOp::Outline(_) => "outline",
        DrawOp::Symmetry(_) => "symmetry",
        DrawOp::Pixels(_) => "pixels",
    }
}

/// How many step errors one aggregated answer lists at most. A batch may be
/// all wrong; the caller still gets the first ten with their step numbers and
/// the total count instead of one error per round trip.
const MAX_REPORTED_ERRORS: usize = 10;

/// The aggregated pre-validation answer for a rejected batch: one `- 第 n 步
/// （op）：原因` line per illegal step, in ascending step order, at most
/// [`MAX_REPORTED_ERRORS`] of them, and — only when more errors were found — a
/// closing note carrying the total and the truncation.
fn aggregated_error_message(errors: &[(usize, &'static str, String)]) -> String {
    let mut text = String::from("批量预校验未通过，整批已拒绝，画布与 undo 历史不变：");
    for (step, op, reason) in errors.iter().take(MAX_REPORTED_ERRORS) {
        text.push_str(&format!("\n- 第 {step} 步（{op}）：{reason}"));
    }
    if errors.len() > MAX_REPORTED_ERRORS {
        text.push_str(&format!(
            "\n（共 {} 条错误，仅显示前 {MAX_REPORTED_ERRORS} 条。）",
            errors.len()
        ));
    }
    text
}

/// What one applied op step did: how many cells it wrote, whether the step
/// clipped down to zero canvas cells and deserves the non-blocking warning,
/// and the clip notes of a `symmetry` scope's children — already in the nested
/// `子操作第 k 步（op）…` wording relative to this step.
struct StepOutcome {
    written: usize,
    clipped_empty: bool,
    clip_notes: Vec<String>,
}

impl StepOutcome {
    /// A stamping step (geometry and `pixels`): it always means to write, so
    /// zero written cells are exactly its clipped-away footprint.
    fn stamped(written: usize) -> Self {
        Self {
            written,
            clipped_empty: written == 0,
            clip_notes: Vec::new(),
        }
    }

    /// A step with its own no-change semantics (flood_fill / replace_color):
    /// zero matches are not a clipping warning.
    fn quiet(written: usize) -> Self {
        Self {
            written,
            clipped_empty: false,
            clip_notes: Vec::new(),
        }
    }
}

/// One applied step's failure: the step itself, or the named child steps of a
/// `symmetry` scope. Child failures are kept separate so each one joins the
/// aggregated batch answer as its own `- 第 n 步（symmetry）：子操作第 k 步（op）：
/// 原因` line at every nesting level.
enum ApplyError {
    /// The step itself failed with this reason.
    Step(CanvasError),
    /// One or more `symmetry` sub-operations failed: 1-based child step, child
    /// wire name, reason (already nested for deeper scopes).
    Children(Vec<(usize, &'static str, String)>),
}

impl From<CanvasError> for ApplyError {
    fn from(err: CanvasError) -> Self {
        Self::Step(err)
    }
}

/// Run one prepared `ops` batch on `canvas` as a single atomic drawing step.
///
/// The batch runs in one speculative pass inside [`Canvas::begin_batch`] /
/// [`Canvas::end_batch`]: every step is applied in order and every failing
/// step is collected instead of failing fast, so one rejected batch reports
/// all of its bad steps at once. If any step failed, [`Canvas::abort_batch`]
/// restores the pre-batch cells and leaves the undo history untouched — no
/// legal step can leak into the canvas — and the aggregated
/// [`aggregated_error_message`] is returned. Only a fully legal batch reaches
/// [`Canvas::end_batch`], which records exactly one undo step when it wrote at
/// least one cell. A step that clips down to zero cells contributes a
/// non-blocking warning naming its 1-based step instead of failing.
/// `pub(crate)` so the offline `verify-log` replayer  replays logged
/// batches through exactly this execution throat — one shared `DrawOp`
/// pipeline, identical undo-step semantics.
pub(crate) fn apply_ops(
    canvas: &mut Canvas,
    ops: &[DrawOp],
    prepared: &[PreparedOp],
    sprites: &BTreeMap<String, SpriteDef>,
) -> Result<(usize, Vec<String>), String> {
    canvas.begin_batch();
    let mut total = 0usize;
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        match apply_draw_op(canvas, op, &prepared[index], sprites) {
            Ok(step) => {
                // A `symmetry` scope's clipped children warn in the nested
                // `子操作第 k 步（op）` wording before the scope's own stamped
                // warning.
                for note in &step.clip_notes {
                    warnings.push(format!("第 {} 步（{}）：{note}", index + 1, op_name(op)));
                }
                if step.clipped_empty
                    && let Some(name) = clip_warned_op_name(op)
                {
                    warnings.push(format!(
                        "第 {} 步（{name}）参数合法，但裁剪后没有格子落入画布，本步未写入任何格子。",
                        index + 1
                    ));
                }
                total += step.written;
            }
            Err(ApplyError::Step(err)) => {
                errors.push((index + 1, op_name(op), err.to_string()));
            }
            Err(ApplyError::Children(children)) => {
                for (child_step, child_name, reason) in children {
                    errors.push((
                        index + 1,
                        op_name(op),
                        format!("子操作第 {child_step} 步（{child_name}）：{reason}"),
                    ));
                }
            }
        }
    }
    if !errors.is_empty() {
        canvas.abort_batch();
        return Err(aggregated_error_message(&errors));
    }
    canvas.end_batch();
    Ok((total, warnings))
}

fn apply_draw_op(
    canvas: &mut Canvas,
    op: &DrawOp,
    prepared: &PreparedOp,
    sprites: &BTreeMap<String, SpriteDef>,
) -> Result<StepOutcome, ApplyError> {
    match op {
        DrawOp::Line(DrawLineRequest {
            x0,
            y0,
            x1,
            y1,
            color,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas
                .paint_line(*x0, *y0, *x1, *y1, color, brush)
                .map(StepOutcome::stamped)
                .map_err(ApplyError::from)
        }
        DrawOp::Rect(DrawRectRequest {
            x0,
            y0,
            x1,
            y1,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas
                .paint_rect(*x0, *y0, *x1, *y1, color, *fill, brush)
                .map(StepOutcome::stamped)
                .map_err(ApplyError::from)
        }
        DrawOp::Triangle(DrawTriangleRequest {
            x0,
            y0,
            x1,
            y1,
            x2,
            y2,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas
                .paint_triangle(*x0, *y0, *x1, *y1, *x2, *y2, color, *fill, brush)
                .map(StepOutcome::stamped)
                .map_err(ApplyError::from)
        }
        DrawOp::Circle(DrawCircleRequest {
            x,
            y,
            diameter,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas
                .paint_circle(*x, *y, *diameter, color, *fill, brush)
                .map(StepOutcome::stamped)
                .map_err(ApplyError::from)
        }
        DrawOp::Ellipse(DrawEllipseRequest {
            x,
            y,
            width,
            height,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas
                .paint_ellipse(*x, *y, *width, *height, color, *fill, brush)
                .map(StepOutcome::stamped)
                .map_err(ApplyError::from)
        }
        DrawOp::Diamond(DrawDiamondRequest {
            x,
            y,
            width,
            height,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas
                .paint_diamond(*x, *y, *width, *height, color, *fill, brush)
                .map(StepOutcome::stamped)
                .map_err(ApplyError::from)
        }
        DrawOp::Curve(DrawCurveRequest {
            points,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            let path = curve_path(points).map_err(|message| CanvasError::InvalidOp { message })?;
            if *fill {
                canvas
                    .paint_curve_fill(&path, color)
                    .map(StepOutcome::stamped)
                    .map_err(ApplyError::from)
            } else {
                canvas
                    .paint_curve(&path, color, brush)
                    .map(StepOutcome::stamped)
                    .map_err(ApplyError::from)
            }
        }
        DrawOp::Grid(GridRequest {
            x,
            y,
            legend,
            rows,
            scale,
            flip_x,
            flip_y,
        }) => {
            let outcome =
                canvas.paint_grid(*x, *y, legend, rows, scale.unwrap_or(1), *flip_x, *flip_y)?;
            // Like `pixels`: a matrix of all `.` asked for nothing and is not a
            // clipping warning, while marks that all clipped away are.
            Ok(StepOutcome {
                written: outcome.written,
                clipped_empty: outcome.written == 0 && outcome.requested > 0,
                clip_notes: Vec::new(),
            })
        }
        DrawOp::Sprite(SpriteRequest {
            name,
            x,
            y,
            scale,
            rotate,
            flip_x,
            flip_y,
            legend,
        }) => {
            let outcome = canvas.paint_sprite(
                sprites,
                name,
                *x,
                *y,
                scale.unwrap_or(1),
                rotate.unwrap_or(0),
                *flip_x,
                *flip_y,
                legend,
            )?;
            // Like `grid`: a template of all `.` asked for nothing and is not a
            // clipping warning, while marks that all clipped away are.
            Ok(StepOutcome {
                written: outcome.written,
                clipped_empty: outcome.written == 0 && outcome.requested > 0,
                clip_notes: Vec::new(),
            })
        }
        DrawOp::Polygon(PolygonRequest {
            points,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            let vertices: Vec<(i32, i32)> = points.iter().map(|&[x, y]| (x, y)).collect();
            let written = canvas.paint_polygon(&vertices, color, *fill, brush)?;
            // A filled collinear polygon that lies inside the canvas has an
            // empty fill set by definition, not because the canvas clipped it
            // away. Only a fill that existed before clipping — or a degenerate
            // ring wholly outside the canvas — is the warning case.
            let clipped_empty = if *fill && written == 0 {
                polygon_fill_was_clipped_away(canvas, &vertices)
            } else {
                written == 0
            };
            Ok(StepOutcome {
                written,
                clipped_empty,
                clip_notes: Vec::new(),
            })
        }
        DrawOp::RoundedRect(RoundedRectRequest {
            x0,
            y0,
            x1,
            y1,
            radius,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas
                .paint_rounded_rect(*x0, *y0, *x1, *y1, *radius, color, *fill, brush)
                .map(StepOutcome::stamped)
                .map_err(ApplyError::from)
        }
        DrawOp::FloodFill(FloodFillRequest { x, y, color }) => canvas
            .flood_fill(*x, *y, color)
            .map(StepOutcome::quiet)
            .map_err(ApplyError::from),
        DrawOp::ReplaceColor(ReplaceColorRequest {
            from,
            to,
            map,
            x0,
            y0,
            x1,
            y1,
        }) => canvas
            .replace_color(
                from.as_deref(),
                to.as_deref(),
                map.as_ref(),
                *x0,
                *y0,
                *x1,
                *y1,
            )
            .map(StepOutcome::quiet)
            .map_err(ApplyError::from),
        DrawOp::CopyRegion(RegionRequest {
            x0,
            y0,
            x1,
            y1,
            dx,
            dy,
            tx,
            ty,
            skip_empty,
        }) => canvas
            .copy_region(*x0, *y0, *x1, *y1, *dx, *dy, *tx, *ty, *skip_empty)
            .map(|outcome| StepOutcome {
                written: outcome.written,
                clipped_empty: outcome.dest_clipped_empty,
                clip_notes: Vec::new(),
            })
            .map_err(ApplyError::from),
        DrawOp::Mirror(MirrorRequest {
            x0,
            y0,
            x1,
            y1,
            axis,
            center,
            skip_empty,
        }) => canvas
            .mirror_region(
                axis,
                *x0,
                *y0,
                *x1,
                *y1,
                *center,
                skip_empty.unwrap_or(true),
            )
            .map(|outcome| StepOutcome {
                written: outcome.written,
                clipped_empty: outcome.dest_clipped_empty,
                clip_notes: Vec::new(),
            })
            .map_err(ApplyError::from),
        DrawOp::Outline(OutlineRequest {
            color,
            connectivity,
            background,
            x0,
            y0,
            x1,
            y1,
        }) => canvas
            .outline_region(
                color,
                *connectivity,
                background.as_deref(),
                *x0,
                *y0,
                *x1,
                *y1,
            )
            .map(StepOutcome::quiet)
            .map_err(ApplyError::from),
        DrawOp::Symmetry(SymmetryRequest {
            axis,
            center_x,
            center_y,
            ops,
        }) => {
            // Empty scope: nothing to mirror, an ordinary step error.
            if ops.is_empty() {
                return Err(CanvasError::InvalidOp {
                    message: "symmetry 的 ops 不能为空：至少给 1 个子操作。".into(),
                }
                .into());
            }
            canvas.begin_symmetry(axis, *center_x, *center_y)?;
            debug_assert_eq!(ops.len(), prepared.children.len());
            let mut children_errors: Vec<(usize, &'static str, String)> = Vec::new();
            let mut clip_notes: Vec<String> = Vec::new();
            // The scope itself only warns when a child was genuinely clipped
            // empty and the scope still wrote nothing. A scope that wraps
            // zero-change ops (outline / flood_fill / replace_color / mirror /
            // copy_region), an all-`.` matrix or an empty `pixels` payload has
            // nothing to mirror but nothing was clipped either.
            let mut child_clipped_empty = false;
            for (child_step, (child, child_prepared)) in
                ops.iter().zip(&prepared.children).enumerate()
            {
                let child_step = child_step + 1;
                match apply_draw_op(canvas, child, child_prepared, sprites) {
                    Ok(outcome) => {
                        // Deeper scopes rewrap their notes on the way out, so
                        // every note carries its full `子操作` chain.
                        for note in outcome.clip_notes {
                            clip_notes.push(format!(
                                "子操作第 {child_step} 步（{}）：{note}",
                                op_name(child)
                            ));
                        }
                        child_clipped_empty |= outcome.clipped_empty;
                        if outcome.clipped_empty
                            && let Some(name) = clip_warned_op_name(child)
                        {
                            clip_notes.push(format!(
                                "子操作第 {child_step} 步（{name}）参数合法，但裁剪后没有格子落入画布，该子操作未写入任何格子。"
                            ));
                        }
                    }
                    Err(ApplyError::Step(err)) => {
                        children_errors.push((child_step, op_name(child), err.to_string()));
                    }
                    Err(ApplyError::Children(grand_children)) => {
                        for (grand_step, grand_name, reason) in grand_children {
                            children_errors.push((
                                child_step,
                                op_name(child),
                                format!("子操作第 {grand_step} 步（{grand_name}）：{reason}"),
                            ));
                        }
                    }
                }
                // Each child syncs its captured writes before the next one
                // runs, so later children see the symmetric picture.
                canvas.sync_symmetry();
            }
            let written = canvas.end_symmetry();
            if !children_errors.is_empty() {
                return Err(ApplyError::Children(children_errors));
            }
            Ok(StepOutcome {
                written,
                clipped_empty: written == 0 && child_clipped_empty,
                clip_notes,
            })
        }
        DrawOp::Pixels(DrawPixelsRequest { brush, .. }) => {
            // `draw_batch` parses every payload once before the first op runs
            // and always hands the matching outcome in, so there is no second
            // parse here — only the stored result is replayed.
            let parsed = prepared
                .pixels
                .as_ref()
                .expect("draw_batch pre-parses every pixels payload");
            let updates = parsed.as_ref().map_err(|message| CanvasError::InvalidOp {
                message: message.clone(),
            })?;
            let brush = BrushSize::parse(*brush)?;
            let written = canvas.paint(updates, brush)?;
            // An empty payload means nothing was asked for; a payload whose
            // every stamp clipped away is the warning case.
            Ok(StepOutcome {
                written,
                clipped_empty: written == 0 && !updates.is_empty(),
                clip_notes: Vec::new(),
            })
        }
    }
}

/// `draw_curve` path points for the single tool and the `draw_batch` `curve`
/// op, sharing [`MAX_CURVE_POINTS`]. The "at least 2 points" rejection stays in
/// `Canvas::paint_curve` and reports through the same `CanvasError::InvalidOp`
/// tool-error path.
fn curve_path(points: &[[i32; 2]]) -> Result<Vec<(i32, i32)>, String> {
    if points.len() > MAX_CURVE_POINTS {
        return Err(format!(
            "曲线最多允许 {MAX_CURVE_POINTS} 个路径点，当前 {} 个。",
            points.len()
        ));
    }
    Ok(points.iter().map(|[x, y]| (*x, *y)).collect())
}

/// Encode the 8x pixel preview on a blocking thread.
///
/// The nearest-neighbor rasterization and the PNG compression are heavy
/// synchronous work and never run on the async workers. Only the owned
/// [`CanvasFrame`] snapshot crosses over — no guard and no borrow of the
/// canvas — so no canvas lock is held while the encoding runs.
async fn encode_preview(frame: CanvasFrame) -> Result<Vec<u8>, McpError> {
    blocking(move || frame.encode_png_8x())
        .await
        .map_err(|err| McpError::internal_error(format!("PNG 编码失败: {err}"), None))
}

/// Encode the dynamically upscaled pixel-art PNG for `save_image` disk exports
/// on a blocking thread (integer nearest-neighbor scale targeting `<= 1024 px`
/// on the long side, clamped to `8..=32`).
async fn encode_pixel_export(frame: CanvasFrame) -> Result<Vec<u8>, McpError> {
    blocking(move || frame.encode_png_export())
        .await
        .map_err(|err| McpError::internal_error(format!("PNG 编码失败: {err}"), None))
}

/// `<stem>.manifest.json`: the companion manifest of the data trio,
/// field order fixed to the spec table. `counts` is an ordered JSON object
/// `{"A1":4,"F2":1,...}` in locked-palette order — [`BeadCounts`] serializes
/// its vector order instead of sorting keys like a `BTreeMap` would.
/// `bfp_file` / `log_file` name the files of the manifest's own set and are
/// filled in per write attempt.
#[derive(Debug, Clone, Serialize)]
struct ManifestFile {
    schema_version: u32,
    bfp_file: String,
    log_file: String,
    bfp_sha256: String,
    log_sha256: String,
    canvas_sha256: String,
    width: u32,
    height: u32,
    pack_ids: Vec<u16>,
    used_colors: u64,
    total_beads: u64,
    counts: BeadCounts,
    pixeldraw_version: String,
    git_commit: String,
    created_at_utc: String,
    exported_at_utc: String,
}

/// The data trio of one `save_image` export (): the canonical `.bfp`
/// bytes and the zstd-compressed session log — both independent of the file
/// names — plus the manifest assembled from them.
#[derive(Debug, Clone)]
struct DataTrio {
    bfp: Vec<u8>,
    zst: Vec<u8>,
    manifest: ManifestFile,
}

/// Encode the data trio on a blocking thread.
///
/// The `.bfp` encoding, the JSONL serialization, the zstd compression and the
/// hashing are heavy synchronous work and never run on the async workers. Only
/// the owned [`CanvasFrame`] and [`SessionLog`] snapshots plus the statistics
/// cross over — no guard and no borrow of the canvas — so no canvas lock is
/// held while the encoding runs.
async fn encode_data_trio(
    frame: CanvasFrame,
    log: SessionLog,
    counts: Vec<(String, u64)>,
) -> Result<DataTrio, McpError> {
    blocking(move || build_data_trio(frame, log, counts))
        .await
        .map_err(|err| McpError::internal_error(format!("数据包编码失败: {err}"), None))
}

/// Build the data trio from one export's snapshots.
///
/// `.bfp` is always `has_background = 0` — the canvas remembers no background
/// color (ADR-0002) — and the log copy grows exactly one `finalize` line while
/// the in-memory log stays untouched. `bfp_sha256` hashes the `.bfp` bytes and
/// `log_sha256` the written zstd bytes; `log_body_sha256` inside `finalize` is
/// computed by [`SessionLog::export_jsonl`] over the lines before it.
fn build_data_trio(
    frame: CanvasFrame,
    log: SessionLog,
    counts: Vec<(String, u64)>,
) -> Result<DataTrio, String> {
    let cells = frame.bead_cells();
    let width = frame.width() as u16;
    let height = frame.height() as u16;
    let bfp_bytes = bfp::encode_bfp(width, height, &cells, None)?;
    let bfp_sha256 = session_log::hex_sha256(&bfp_bytes);
    let canvas_sha256 = bfp::canvas_sha256(width, height, &cells)?;
    let used_colors = counts.len() as u64;
    let total_beads = counts.iter().map(|(_, count)| *count).sum();
    let exported_ts_ms = session_log::now_ms();
    let export = log.export_jsonl(FinalizeInput {
        exported_ts_ms,
        canvas_sha256: canvas_sha256.clone(),
        bfp_sha256: bfp_sha256.clone(),
        width: frame.width(),
        height: frame.height(),
        used_colors,
        total_beads,
        counts: counts.clone(),
    })?;
    let zst = zstd::encode_all(&export[..], zstd::DEFAULT_COMPRESSION_LEVEL)
        .map_err(|err| format!("日志压缩失败：{err}"))?;
    let log_sha256 = session_log::hex_sha256(&zst);
    let stamp = BuildStamp::current();
    let manifest = ManifestFile {
        schema_version: 1,
        bfp_file: String::new(),
        log_file: String::new(),
        bfp_sha256,
        log_sha256,
        canvas_sha256,
        width: frame.width(),
        height: frame.height(),
        pack_ids: vec![frame.pack().pack_id],
        used_colors,
        total_beads,
        counts: counts.into(),
        pixeldraw_version: stamp.pixeldraw_version,
        git_commit: stamp.git_commit,
        created_at_utc: log.created_at_utc().to_string(),
        exported_at_utc: session_log::format_utc(exported_ts_ms),
    };
    Ok(DataTrio {
        bfp: bfp_bytes,
        zst,
        manifest,
    })
}

/// Assemble the payload bytes of one write attempt from that
/// attempt's final file names, in role order. The PNGs and the two data files
/// are fixed bytes; the manifest is rebuilt per attempt so `bfp_file` /
/// `log_file` always name the files the set actually lands on.
fn assemble_export_set(
    roles: &[ExportRole],
    trio: &Option<DataTrio>,
    pixel_png: &Option<Vec<u8>>,
    pattern_png: &Option<Vec<u8>>,
    names: &[String],
) -> Result<Vec<Vec<u8>>, String> {
    let bfp_name = roles
        .iter()
        .position(|role| *role == ExportRole::Bfp)
        .and_then(|index| names.get(index))
        .cloned()
        .unwrap_or_default();
    let log_name = roles
        .iter()
        .position(|role| *role == ExportRole::Log)
        .and_then(|index| names.get(index))
        .cloned()
        .unwrap_or_default();
    roles
        .iter()
        .map(|role| match role {
            ExportRole::Bfp => trio
                .as_ref()
                .map(|trio| trio.bfp.clone())
                .ok_or_else(|| "数据三件套缺失".to_string()),
            ExportRole::Log => trio
                .as_ref()
                .map(|trio| trio.zst.clone())
                .ok_or_else(|| "数据三件套缺失".to_string()),
            ExportRole::Manifest => {
                let mut manifest = trio
                    .as_ref()
                    .ok_or_else(|| "数据三件套缺失".to_string())?
                    .manifest
                    .clone();
                manifest.bfp_file = bfp_name.clone();
                manifest.log_file = log_name.clone();
                let mut bytes = serde_json::to_vec_pretty(&manifest)
                    .map_err(|err| format!("manifest 序列化失败：{err}"))?;
                bytes.push(b'\n');
                Ok(bytes)
            }
            ExportRole::Pixel => pixel_png
                .clone()
                .ok_or_else(|| "像素画 PNG 缺失".to_string()),
            ExportRole::Pattern => pattern_png
                .clone()
                .ok_or_else(|| "拼豆图纸 PNG 缺失".to_string()),
        })
        .collect()
}

/// Encode the bead-pattern sheet on a blocking thread.
///
/// The sheet layout, glyph cache lookups and PNG compression are heavy
/// synchronous work; as with [`encode_preview`] only the owned
/// [`CanvasFrame`] snapshot crosses over.
async fn encode_pattern(frame: CanvasFrame, show_brand: bool) -> Result<Vec<u8>, McpError> {
    blocking(move || pattern::encode_png(&frame, show_brand))
        .await
        .map_err(|err| McpError::internal_error(format!("图纸 PNG 编码失败: {err}"), None))
}

/// Encode the read-only grid preview on a blocking thread.
///
/// Rasterizing the grid and its coordinate labels plus the PNG compression are
/// heavy synchronous work; as with [`encode_preview`] only the owned
/// [`CanvasFrame`] snapshot crosses over, so no canvas lock is held while the
/// encoding runs and the drawing previews and `save_image` exports never pass
/// through this seam.
async fn encode_grid_preview(frame: CanvasFrame) -> Result<Vec<u8>, McpError> {
    blocking(move || pattern::encode_grid_preview(&frame))
        .await
        .map_err(|err| McpError::internal_error(format!("网格预览 PNG 编码失败: {err}"), None))
}

/// Run one blocking job off the async workers and flatten its result to a
/// string error. Join failures and job errors share the one channel; callers
/// that need a tool error instead of an MCP error convert at the call site.
async fn blocking<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, String>
where
    T: Send + 'static,
    E: ToString + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(err.to_string()),
        Err(err) => Err(err.to_string()),
    }
}

/// Timeout for querying MCP client `roots/list` before gracefully falling back
/// to the default `./output` directory.
const LIST_ROOTS_TIMEOUT: Duration = Duration::from_secs(5);

/// Ask the connected MCP client for its declared workspace roots and return the
/// first valid local `file://` path. Clients that do not advertise `roots` are
/// never queried; transport errors or timeouts warn to stderr and fall back to
/// `None`.
#[allow(deprecated)]
async fn query_primary_workspace_root(peer: &Peer<RoleServer>) -> Option<PathBuf> {
    let supports_roots = peer
        .peer_info()
        .is_some_and(|info| info.capabilities.roots.is_some());
    if !supports_roots {
        return None;
    }
    match tokio::time::timeout(LIST_ROOTS_TIMEOUT, peer.list_roots()).await {
        Ok(Ok(result)) => result
            .roots
            .iter()
            .find_map(|root| file_uri_to_path(&root.uri)),
        Ok(Err(err)) => {
            tracing::warn!("MCP roots/list failed; falling back to default output dir: {err}");
            None
        }
        Err(_) => {
            tracing::warn!("MCP roots/list timed out; falling back to default output dir");
            None
        }
    }
}

/// Resolve the `save_image` export names on a blocking thread.
///
/// The preflight walks up to `MAX_SAVE_SUFFIX` + 1 retries and probes up to two
/// target paths per retry, so it is blocking filesystem metadata work that must
/// not run on an async worker. Only owned data crosses over.
async fn plan_exports_on_disk(
    output_dir: PathBuf,
    base: String,
    output: ExportOutput,
    autogenerated: bool,
) -> Result<ExportPlan, String> {
    blocking(move || plan_exports(&output_dir, &base, output, autogenerated)).await
}

/// Land a planned export set on disk on a blocking thread.
///
/// Directory creation, the temp-file write and the atomic no-clobber persist
/// are blocking I/O, so they run off the async workers with owned data only.
/// The payload builder is owned and name-driven: the manifest of the data trio
/// names the files of its own set, so each write attempt assembles its bytes
/// from the names it lands on. Error strings reach the caller unchanged.
async fn persist_exports_on_disk(
    output_dir: PathBuf,
    plan: ExportPlan,
    build: Box<ExportBuilder>,
) -> Result<Vec<PathBuf>, String> {
    blocking(move || persist_exports(&output_dir, &plan, &build)).await
}

/// Canvas-summary answer text: the whole-canvas summary with the
/// locked-palette ordered `code: count` list. A gentle low-frequency bead
/// reference line closes the summary when some canonical code is that rare.
fn canvas_summary_message(summary: &CanvasSummary) -> String {
    let mut text = format!(
        "画布 {}x{}，锁定色卡包 {}（pack_id={}），可撤回 {} 步，已用颜色 {} 种、豆子共 {} 颗。\n",
        summary.width,
        summary.height,
        summary.pack.name,
        summary.pack.pack_id,
        summary.undo_steps,
        summary.used_colors,
        summary.total_beads,
    );
    if summary.counts.is_empty() {
        text.push_str("颜色计数（按色表顺序）：无");
    } else {
        let counts: Vec<String> = summary
            .counts
            .iter()
            .map(|(code, count)| format!("{code}: {count}"))
            .collect();
        text.push_str(&format!("颜色计数（按色表顺序）：{}", counts.join("、")));
    }
    if let Some(reference) = low_frequency_reference(&summary.counts) {
        text.push('\n');
        text.push_str(&reference);
    }
    text
}

/// The busiest bead count the gentle low-frequency bead reference lists: a
/// canonical code with 1..=3 beads makes the list, a code with four beads or
/// more never does, and 空格 never counts at all.
const MAX_LOW_FREQUENCY_BEADS: usize = 3;

/// The `code(count)` entries of the gentle low-frequency bead reference: the
/// canonical codes with 1..=3 beads in the shared `code: count` statistics'
/// locked-palette order, joined by `、`. `None` when no code is that rare — an
/// all-empty 0-bead canvas included — so the reply stays clean.
fn low_frequency_entries(counts: &[(&str, usize)]) -> Option<String> {
    let listed: Vec<String> = counts
        .iter()
        .filter(|(_, count)| (1..=MAX_LOW_FREQUENCY_BEADS).contains(count))
        .map(|(code, count)| format!("{code}({count})"))
        .collect();
    if listed.is_empty() {
        None
    } else {
        Some(listed.join("、"))
    }
}

/// The gentle low-frequency bead reference line of a canvas summary: advisory
/// only — nothing is merged automatically and highlights / accents are
/// legitimate colors to keep — and never an isolated-bead, connectivity or
/// automatic-repaint message. Pure text: the picture is untouched by it.
fn low_frequency_reference(counts: &[(&str, usize)]) -> Option<String> {
    low_frequency_entries(counts).map(|entries| {
        format!(
            "低频色号参考（≤3 颗，仅供参考、不强制合并，高光/点缀等有意用色请保留；若为误混杂色可按需用 replace_color 合并）：{entries}"
        )
    })
}

/// The compact low-frequency bead reference line of a `save_image` answer: the
/// same codes and counts as [`low_frequency_reference`], with the advisory
/// wording kept and only the merge hint dropped.
fn compact_low_frequency_reference(counts: &[(&str, usize)]) -> Option<String> {
    low_frequency_entries(counts).map(|entries| {
        format!("低频色号参考（≤3 颗，仅供参考、不强制合并，高光/点缀等有意用色请保留）：{entries}")
    })
}

/// The canvas summary embedded in a `create_canvas` (with `ops`) or
/// `draw_batch` success text: [`inspect_message`]'s whole-canvas summary plus
/// the batch's non-blocking warning list. The warning section is rendered only
/// when the batch actually produced warnings — a fully clipped geometry step
/// is the producer today — so an empty list renders no section at all.
fn summary_message(summary: &CanvasSummary, warnings: &[String]) -> String {
    let mut text = canvas_summary_message(summary);
    if !warnings.is_empty() {
        text.push_str("\n非阻塞警告（不影响本次结果）：");
        for warning in warnings {
            text.push_str(&format!("\n- {warning}"));
        }
    }
    text
}

fn tool_error(message: impl Into<String>) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::error(vec![ContentBlock::text(
        message.into(),
    )]))
}

fn tool_text(message: impl Into<String>) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        message.into(),
    )]))
}

fn image_result(text: impl Into<String>, png: Vec<u8>) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![
        ContentBlock::text(text.into()),
        ContentBlock::image(STANDARD.encode(png), "image/png"),
    ]))
}

/// Upper bound on the items listed inside one `match_colors` hex-error
/// aggregate; the answer always names the total.
const MAX_MATCH_HEX_ERRORS: usize = 10;

/// The `match_colors` aggregate answer for every illegal hex value of one
/// call: the total is always named, and at most the first
/// [`MAX_MATCH_HEX_ERRORS`] items are listed, each with its 1-based position in
/// `colors`, the raw value and the parse reason.
fn aggregated_hex_errors(invalid: &[(usize, &str, String)]) -> String {
    let total = invalid.len();
    let suffix = if total > MAX_MATCH_HEX_ERRORS {
        format!("（最多列出前 {MAX_MATCH_HEX_ERRORS} 条）")
    } else {
        String::new()
    };
    let mut text = format!("colors 中共 {total} 个非法色值{suffix}：");
    for (position, raw, reason) in invalid.iter().take(MAX_MATCH_HEX_ERRORS) {
        text.push_str(&format!("\n- 第 {position} 项「{raw}」：{reason}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use rmcp::handler::server::wrapper::Parameters;

    use crate::schema::{
        CreateCanvasRequest, DrawBatchRequest, DrawOp, DrawPixelsRequest, GridRequest, PreviewMode,
        ReturnPreview, SaveImageRequest, SpriteRequest, UndoRequest,
    };
    use crate::session_log::LogLine;

    fn new_server(dir: &std::path::Path) -> PixelDraw {
        PixelDraw::new(dir.to_path_buf())
    }

    fn text(result: &CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|block| block.as_text())
            .map(|text| text.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn images(result: &CallToolResult) -> Vec<Vec<u8>> {
        result
            .content
            .iter()
            .filter_map(|block| block.as_image())
            .map(|image| {
                assert_eq!(image.mime_type, "image/png");
                STANDARD.decode(&image.data).unwrap()
            })
            .collect()
    }

    fn assert_ok(result: &CallToolResult) -> String {
        assert_ne!(result.is_error, Some(true), "{}", text(result));
        text(result)
    }

    fn assert_error(result: &CallToolResult) -> String {
        assert_eq!(result.is_error, Some(true), "{}", text(result));
        text(result)
    }

    fn create_request(width: u32, height: u32) -> CreateCanvasRequest {
        CreateCanvasRequest {
            width,
            height,
            palette: Some("221".into()),
            background: Background::White,
            background_color: None,
            ops: None,
            sprites: None,
            preview: Some(PreviewMode::None),
            context: None,
        }
    }

    async fn create(server: &PixelDraw, width: u32, height: u32) -> CallToolResult {
        server
            .create_canvas(Parameters(create_request(width, height)))
            .await
            .unwrap()
    }

    fn pixel_op(payload: &str) -> DrawOp {
        DrawOp::Pixels(DrawPixelsRequest {
            pixels: payload.into(),
            brush: None,
        })
    }

    fn batch(ops: Vec<DrawOp>) -> DrawBatchRequest {
        DrawBatchRequest {
            ops,
            sprites: None,
            preview: Some(PreviewMode::None),
        }
    }

    fn save(
        filename: Option<&str>,
        output: ExportOutput,
        preview: ReturnPreview,
    ) -> SaveImageRequest {
        SaveImageRequest {
            dir: ".".into(),
            filename: filename.map(str::to_string),
            output,
            return_preview: Some(preview),
            show_brand: true,
        }
    }

    impl PixelDraw {
        async fn save_image_for_test(
            &self,
            Parameters(request): Parameters<SaveImageRequest>,
        ) -> Result<CallToolResult, McpError> {
            self.save_image_with_root(request, None).await
        }
    }

    #[tokio::test]
    async fn create_canvas_installs_summary_and_preview_modes() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());

        let plain = create(&server, 4, 3).await;
        let message = assert_ok(&plain);
        assert!(message.contains("已创建 4x3 像素图纸"));
        assert!(message.contains("mard-221（pack_id=1）"));
        assert!(
            images(&plain).is_empty(),
            "no ops and no explicit preview is text-only"
        );

        let mut req = create_request(2, 2);
        req.preview = None;
        req.ops = Some(vec![pixel_op("0 0 正红")]);
        let with_ops = server.create_canvas(Parameters(req.clone())).await.unwrap();
        let message = assert_ok(&with_ops);
        assert!(message.contains("画布 2x2"));
        assert!(
            message.contains("可撤回 0 步"),
            "initial ops are not undoable"
        );
        assert_eq!(
            images(&with_ops).len(),
            1,
            "ops default the preview to pixel"
        );

        req.preview = Some(PreviewMode::Grid);
        let grid = server.create_canvas(Parameters(req)).await.unwrap();
        assert_eq!(images(&grid).len(), 1);

        let mut none = create_request(2, 2);
        none.preview = Some(PreviewMode::None);
        none.ops = Some(vec![pixel_op("0 0 正红")]);
        assert!(images(&server.create_canvas(Parameters(none)).await.unwrap()).is_empty());
    }

    #[tokio::test]
    async fn create_canvas_background_and_failure_keep_the_previous_session() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;

        let mut conflict = create_request(2, 2);
        conflict.background = Background::Empty;
        conflict.background_color = Some("正红".into());
        let message = assert_error(&server.create_canvas(Parameters(conflict)).await.unwrap());
        assert!(message.contains("互斥"), "{message}");

        let mut colored = create_request(2, 2);
        colored.background_color = Some("正红".into());
        assert_ok(&server.create_canvas(Parameters(colored)).await.unwrap());
        let saved = server
            .save_image_for_test(Parameters(save(
                Some("colored"),
                ExportOutput::Pixel,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        assert!(assert_ok(&saved).contains("2x2"));

        // A failed replacement leaves the old canvas and its history alone.
        let mut bad = create_request(2, 2);
        bad.background_color = Some("彩虹".into());
        let message = assert_error(&server.create_canvas(Parameters(bad)).await.unwrap());
        assert!(message.contains("未知颜色"), "{message}");
        let drawn = server
            .draw_batch(Parameters(batch(vec![pixel_op("0 0 纯黑")])))
            .await
            .unwrap();
        assert!(assert_ok(&drawn).contains("2x2"));
    }

    #[tokio::test]
    async fn create_canvas_ops_are_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;

        let mut bad = create_request(3, 3);
        bad.ops = Some(vec![
            pixel_op("0 0 正红"),
            DrawOp::Circle(DrawCircleRequest {
                x: 0,
                y: 0,
                diameter: 0,
                color: "纯黑".into(),
                fill: true,
                brush: None,
            }),
        ]);
        let message = assert_error(&server.create_canvas(Parameters(bad)).await.unwrap());
        assert!(message.contains("第 2 步（circle）"), "{message}");

        // The previous 4x4 canvas still answers and still has its own history.
        let drawn = server
            .draw_batch(Parameters(batch(vec![pixel_op("0 0 正红")])))
            .await
            .unwrap();
        assert!(assert_ok(&drawn).contains("4x4"));
    }

    #[tokio::test]
    async fn list_colors_and_palette_errors() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());

        let full = server
            .list_colors(Parameters(ListColorsRequest {
                palette: None,
                series: None,
            }))
            .await
            .unwrap();
        let message = assert_ok(&full);
        assert!(message.starts_with("色卡包 mard-221（pack_id=1），共 221 色。"));
        assert!(message.contains("雪白 H2 #FEFFFF"));

        let series = server
            .list_colors(Parameters(ListColorsRequest {
                palette: Some("221".into()),
                series: Some(" h ".into()),
            }))
            .await
            .unwrap();
        let message = assert_ok(&series);
        assert!(message.contains("色系 H") && message.contains("雪白 H2"));
        assert!(!message.contains("正红 F2"));

        for series in ["Z", "", "AA"] {
            let result = server
                .list_colors(Parameters(ListColorsRequest {
                    palette: None,
                    series: Some(series.into()),
                }))
                .await
                .unwrap();
            assert!(assert_error(&result).contains("A、B、C、D、E、F、G、H、M"));
        }
        let removed = server
            .list_colors(Parameters(ListColorsRequest {
                palette: Some("144".into()),
                series: None,
            }))
            .await
            .unwrap();
        assert!(assert_error(&removed).contains("mard-221"));

        create(&server, 2, 2).await;
        let locked = server
            .list_colors(Parameters(ListColorsRequest {
                palette: Some("24".into()),
                series: None,
            }))
            .await
            .unwrap();
        assert!(
            assert_error(&locked).contains("mard-221"),
            "palette is validated first"
        );
    }

    #[tokio::test]
    async fn match_colors_contract() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        let request = |colors: Vec<&str>, top_k: Option<u32>| MatchColorsRequest {
            colors: colors.into_iter().map(str::to_string).collect(),
            palette: None,
            top_k,
        };
        let matched = server
            .match_colors(Parameters(request(vec!["#FF0000"], Some(2))))
            .await
            .unwrap();
        let message = assert_ok(&matched);
        assert!(message.contains("#FF0000 -> 大红 F4"), "{message}");
        assert!(message.contains(" | "), "top_k=2 lists two candidates");

        let invalid = server
            .match_colors(Parameters(request(vec!["#fff", "red", "FF880011"], None)))
            .await
            .unwrap();
        let message = assert_error(&invalid);
        assert!(message.contains("共 3 个非法色值"));
        assert!(message.contains("第 1 项「#fff」") && message.contains("第 3 项"));

        for top_k in [Some(0), Some(11)] {
            assert!(
                assert_error(
                    &server
                        .match_colors(Parameters(request(vec!["FF0000"], top_k)))
                        .await
                        .unwrap()
                )
                .contains("top_k")
            );
        }
        assert!(
            assert_error(
                &server
                    .match_colors(Parameters(request(vec![], None)))
                    .await
                    .unwrap()
            )
            .contains("colors 不能为空")
        );

        create(&server, 2, 2).await;
        let locked = server
            .match_colors(Parameters(request(vec!["#FEFFFF"], None)))
            .await
            .unwrap();
        assert!(assert_ok(&locked).contains("当前图纸已锁定色卡包"));
    }
    #[tokio::test]
    async fn draw_batch_covers_every_op_and_undoes_as_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 16, 16).await;

        let mut sprites = BTreeMap::new();
        sprites.insert(
            "t".to_string(),
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "正红".to_string())]),
                rows: vec!["aa".to_string()],
            },
        );
        let ops = vec![
            pixel_op("0 0 正红"),
            DrawOp::Line(DrawLineRequest {
                x0: 0,
                y0: 1,
                x1: 4,
                y1: 1,
                color: "纯黑".into(),
                brush: None,
            }),
            DrawOp::Rect(DrawRectRequest {
                x0: 1,
                y0: 2,
                x1: 3,
                y1: 4,
                color: "明黄".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::Triangle(DrawTriangleRequest {
                x0: 5,
                y0: 0,
                x1: 8,
                y1: 0,
                x2: 6,
                y2: 3,
                color: "纯黑".into(),
                fill: false,
                brush: None,
            }),
            DrawOp::Circle(DrawCircleRequest {
                x: 9,
                y: 0,
                diameter: 4,
                color: "正红".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::Ellipse(DrawEllipseRequest {
                x: 0,
                y: 5,
                width: 4,
                height: 2,
                color: "纯黑".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::Diamond(DrawDiamondRequest {
                x: 5,
                y: 5,
                width: 4,
                height: 3,
                color: "正红".into(),
                fill: false,
                brush: None,
            }),
            DrawOp::Curve(DrawCurveRequest {
                points: vec![[0, 8], [4, 6], [8, 9]],
                color: "纯黑".into(),
                fill: false,
                brush: None,
            }),
            DrawOp::Grid(GridRequest {
                x: 9,
                y: 5,
                legend: BTreeMap::from([("a".to_string(), "正红".to_string())]),
                rows: vec!["aa".to_string()],
                scale: None,
                flip_x: false,
                flip_y: false,
            }),
            DrawOp::Sprite(SpriteRequest {
                name: "t".into(),
                x: 12,
                y: 10,
                scale: None,
                rotate: None,
                flip_x: false,
                flip_y: false,
                legend: BTreeMap::new(),
            }),
            DrawOp::Polygon(PolygonRequest {
                points: vec![[11, 0], [15, 0], [13, 4]],
                color: "正红".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::RoundedRect(RoundedRectRequest {
                x0: 0,
                y0: 11,
                x1: 4,
                y1: 15,
                radius: 1,
                color: "纯黑".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::FloodFill(FloodFillRequest {
                x: 15,
                y: 0,
                color: "明黄".into(),
            }),
            DrawOp::ReplaceColor(ReplaceColorRequest {
                from: Some("明黄".into()),
                to: Some("纯黑".into()),
                map: None,
                x0: None,
                y0: None,
                x1: None,
                y1: None,
            }),
            DrawOp::CopyRegion(RegionRequest {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
                dx: Some(1),
                dy: Some(0),
                tx: None,
                ty: None,
                skip_empty: false,
            }),
            DrawOp::Mirror(MirrorRequest {
                x0: Some(0),
                y0: Some(0),
                x1: Some(7),
                y1: Some(15),
                axis: "horizontal".into(),
                center: None,
                skip_empty: Some(true),
            }),
            DrawOp::Outline(OutlineRequest {
                color: "正红".into(),
                connectivity: Some(4),
                background: Some("H2".into()),
                x0: None,
                y0: None,
                x1: None,
                y1: None,
            }),
            DrawOp::Symmetry(SymmetryRequest {
                axis: "x".into(),
                center_x: None,
                center_y: None,
                ops: vec![pixel_op("0 15 纯黑")],
            }),
        ];
        let mut request = batch(ops);
        request.sprites = Some(sprites);
        request.preview = None;
        let result = server.draw_batch(Parameters(request)).await.unwrap();
        let message = assert_ok(&result);
        assert!(message.contains("批量已执行 19 步"), "{message}");
        assert_eq!(images(&result).len(), 1, "default preview is pixel");

        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        assert!(assert_ok(&undone).contains("已撤回 1 步，剩余可撤回 0 步"));
    }

    #[tokio::test]
    async fn draw_batch_prevalidation_aggregates_and_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 8, 8).await;
        let ops = vec![
            pixel_op("0 0 彩虹"),
            DrawOp::Circle(DrawCircleRequest {
                x: 0,
                y: 0,
                diameter: 0,
                color: "纯黑".into(),
                fill: true,
                brush: None,
            }),
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::new(),
                rows: vec!["Z".to_string()],
                scale: None,
                flip_x: false,
                flip_y: false,
            }),
        ];
        let message = assert_error(&server.draw_batch(Parameters(batch(ops))).await.unwrap());
        assert!(message.contains("批量预校验未通过"), "{message}");
        assert!(message.contains("- 第 1 步（pixels）"), "{message}");
        assert!(message.contains("- 第 2 步（circle）"), "{message}");
        assert!(message.contains("- 第 3 步（grid）"), "{message}");

        // Nothing was written and no undo step was recorded.
        let drawn = server
            .draw_batch(Parameters(batch(vec![pixel_op("0 0 正红")])))
            .await
            .unwrap();
        assert!(assert_ok(&drawn).contains("共绘制 1 个格"));

        let too_many: Vec<DrawOp> = (0..MAX_BATCH_OPS + 1)
            .map(|_| pixel_op("0 0 正红"))
            .collect();
        assert!(
            assert_error(
                &server
                    .draw_batch(Parameters(batch(too_many)))
                    .await
                    .unwrap()
            )
            .contains("不能超过 1024 步")
        );
        assert!(
            assert_error(&server.draw_batch(Parameters(batch(vec![]))).await.unwrap())
                .contains("ops 不能为空")
        );

        let deep = DrawOp::Symmetry(SymmetryRequest {
            axis: "x".into(),
            center_x: None,
            center_y: None,
            ops: vec![DrawOp::Symmetry(SymmetryRequest {
                axis: "y".into(),
                center_x: None,
                center_y: None,
                ops: vec![DrawOp::Symmetry(SymmetryRequest {
                    axis: "both".into(),
                    center_x: None,
                    center_y: None,
                    ops: vec![pixel_op("0 0 正红")],
                })],
            })],
        });
        assert!(
            assert_error(
                &server
                    .draw_batch(Parameters(batch(vec![deep])))
                    .await
                    .unwrap()
            )
            .contains("嵌套过深")
        );
    }

    #[tokio::test]
    async fn draw_batch_warns_on_clipped_steps_and_stays_quiet_for_zero_work() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;

        let clipped = server
            .draw_batch(Parameters(batch(vec![DrawOp::Circle(DrawCircleRequest {
                x: 100,
                y: 100,
                diameter: 4,
                color: "正红".into(),
                fill: true,
                brush: None,
            })])))
            .await
            .unwrap();
        let message = assert_ok(&clipped);
        assert!(message.contains("非阻塞警告"), "{message}");
        assert!(
            message.contains("第 1 步（circle）参数合法，但裁剪后没有格子落入画布"),
            "{message}"
        );

        let dots = server
            .draw_batch(Parameters(batch(vec![DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::new(),
                rows: vec!["..".to_string()],
                scale: None,
                flip_x: false,
                flip_y: false,
            })])))
            .await
            .unwrap();
        assert!(!assert_ok(&dots).contains("非阻塞警告"));

        let pixels = server
            .draw_batch(Parameters(batch(vec![pixel_op("100 100 正红")])))
            .await
            .unwrap();
        assert!(assert_ok(&pixels).contains("第 1 步（pixels）参数合法，但裁剪后没有格子"));
    }

    #[tokio::test]
    async fn sprite_templates_are_request_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;
        let mut sprites = BTreeMap::new();
        sprites.insert(
            "t".to_string(),
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "正红".to_string())]),
                rows: vec!["aa".to_string()],
            },
        );
        let mut request = batch(vec![DrawOp::Sprite(SpriteRequest {
            name: "t".into(),
            x: 0,
            y: 0,
            scale: None,
            rotate: None,
            flip_x: false,
            flip_y: false,
            legend: BTreeMap::new(),
        })]);
        request.sprites = Some(sprites);
        assert_ok(&server.draw_batch(Parameters(request)).await.unwrap());

        let missing = server
            .draw_batch(Parameters(batch(vec![DrawOp::Sprite(SpriteRequest {
                name: "t".into(),
                x: 0,
                y: 0,
                scale: None,
                rotate: None,
                flip_x: false,
                flip_y: false,
                legend: BTreeMap::new(),
            })])))
            .await
            .unwrap();
        assert!(assert_error(&missing).contains("未定义的模板名"));

        let mut bad_template = create_request(2, 2);
        bad_template.sprites = Some(BTreeMap::from([(
            "t".to_string(),
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "彩虹".to_string())]),
                rows: vec!["a".to_string()],
            },
        )]));
        assert!(
            assert_error(
                &server
                    .create_canvas(Parameters(bad_template))
                    .await
                    .unwrap()
            )
            .contains("颜色非法")
        );
    }

    #[tokio::test]
    async fn symmetry_child_errors_use_the_nested_wording() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;
        let op = DrawOp::Symmetry(SymmetryRequest {
            axis: "x".into(),
            center_x: None,
            center_y: None,
            ops: vec![
                pixel_op("0 0 正红"),
                pixel_op("1 0 彩虹"),
                pixel_op("2 0 正红"),
            ],
        });
        let message = assert_error(
            &server
                .draw_batch(Parameters(batch(vec![op])))
                .await
                .unwrap(),
        );
        assert!(
            message.contains("第 1 步（symmetry）：子操作第 2 步（pixels）"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn undo_contract() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        assert!(
            assert_error(
                &server
                    .undo(Parameters(UndoRequest { steps: None }))
                    .await
                    .unwrap()
            )
            .contains("尚未创建图纸")
        );
        create(&server, 4, 4).await;
        assert!(
            assert_error(
                &server
                    .undo(Parameters(UndoRequest { steps: None }))
                    .await
                    .unwrap()
            )
            .contains("没有可撤回")
        );
        assert!(
            assert_error(
                &server
                    .undo(Parameters(UndoRequest { steps: Some(0) }))
                    .await
                    .unwrap()
            )
            .contains("大于等于 1")
        );
        server
            .draw_batch(Parameters(batch(vec![pixel_op("0 0 正红")])))
            .await
            .unwrap();
        let undone = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert!(assert_ok(&undone).contains("已撤回 1 步，剩余可撤回 0 步"));
        assert_eq!(images(&undone).len(), 1, "undo returns the preview PNG");
    }

    #[tokio::test]
    async fn uncreated_tools_are_tool_errors() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        for result in [
            server
                .draw_batch(Parameters(batch(vec![pixel_op("0 0 正红")])))
                .await
                .unwrap(),
            server
                .save_image_for_test(Parameters(save(
                    None,
                    ExportOutput::Pixel,
                    ReturnPreview::None,
                )))
                .await
                .unwrap(),
        ] {
            assert!(assert_error(&result).contains("尚未创建图纸"));
        }
    }
    #[tokio::test]
    async fn save_image_outputs_and_return_preview() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;

        let pixel = server
            .save_image_for_test(Parameters(save(
                Some("pixel"),
                ExportOutput::Pixel,
                ReturnPreview::All,
            )))
            .await
            .unwrap();
        assert!(assert_ok(&pixel).contains("output=pixel"));
        let pixel_imgs = images(&pixel);
        assert_eq!(pixel_imgs.len(), 1);
        let disk_pixel = std::fs::read(dir.path().join("pixel.png")).unwrap();
        assert_eq!(
            image::load_from_memory(&disk_pixel)
                .unwrap()
                .to_rgba8()
                .dimensions(),
            (4 * 32, 4 * 32),
            "4x4 disk pixel PNG scales dynamically to 32x"
        );
        assert_eq!(
            image::load_from_memory(&pixel_imgs[0])
                .unwrap()
                .to_rgba8()
                .dimensions(),
            (4 * 32, 4 * 32),
            "return_preview=all returns the exported dynamic-scale PNG"
        );

        let pixel_preview = server
            .save_image_for_test(Parameters(save(
                Some("pixel-light"),
                ExportOutput::Pixel,
                ReturnPreview::Pixel,
            )))
            .await
            .unwrap();
        let pixel_light_disk = std::fs::read(dir.path().join("pixel-light.png")).unwrap();
        assert_eq!(
            image::load_from_memory(&pixel_light_disk)
                .unwrap()
                .to_rgba8()
                .dimensions(),
            (4 * 32, 4 * 32)
        );
        let pixel_preview_imgs = images(&pixel_preview);
        assert_eq!(pixel_preview_imgs[0], pixel_light_disk);
        assert_eq!(
            image::load_from_memory(&pixel_preview_imgs[0])
                .unwrap()
                .to_rgba8()
                .dimensions(),
            (4 * 32, 4 * 32),
            "return_preview=pixel matches the dynamically upscaled disk export"
        );

        let pattern = server
            .save_image_for_test(Parameters(save(
                Some("chart"),
                ExportOutput::Pattern,
                ReturnPreview::All,
            )))
            .await
            .unwrap();
        assert_eq!(images(&pattern).len(), 1);
        assert!(dir.path().join("chart.png").exists());
        let branded_chart =
            image::load_from_memory(&std::fs::read(dir.path().join("chart.png")).unwrap())
                .unwrap()
                .to_rgb8();
        assert!(
            branded_chart
                .pixels()
                .any(|p| p.0 == crate::pixel_font::BRAND_BADGE_RGB),
            "default pattern export keeps the brand badge"
        );

        let plain_pattern = server
            .save_image_for_test(Parameters(SaveImageRequest {
                dir: ".".into(),
                filename: Some("chart-plain".into()),
                output: ExportOutput::Pattern,
                return_preview: Some(ReturnPreview::Pixel),
                show_brand: false,
            }))
            .await
            .unwrap();
        let plain_preview = images(&plain_pattern);
        assert_eq!(plain_preview.len(), 1);
        assert_eq!(
            image::load_from_memory(&plain_preview[0])
                .unwrap()
                .to_rgba8()
                .dimensions(),
            (4 * 32, 4 * 32),
            "pattern export with return_preview=pixel returns the upscaled pixel PNG"
        );
        let plain_chart =
            image::load_from_memory(&std::fs::read(dir.path().join("chart-plain.png")).unwrap())
                .unwrap()
                .to_rgb8();
        assert!(
            plain_chart
                .pixels()
                .all(|p| p.0 != crate::pixel_font::BRAND_BADGE_RGB),
            "show_brand=false omits the brand badge"
        );

        let both = server
            .save_image_for_test(Parameters(save(
                Some("pair.PNG"),
                ExportOutput::Both,
                ReturnPreview::All,
            )))
            .await
            .unwrap();
        assert_eq!(images(&both).len(), 2);
        assert!(dir.path().join("pair.PNG").exists());
        assert!(dir.path().join("pair-pattern.png").exists());

        let all = server
            .save_image_for_test(Parameters(save(
                Some("all"),
                ExportOutput::All,
                ReturnPreview::All,
            )))
            .await
            .unwrap();
        assert_eq!(images(&all).len(), 2);
        for name in [
            "all.bfp",
            "all.bflog.jsonl.zst",
            "all.manifest.json",
            "all.png",
            "all-pattern.png",
        ] {
            assert!(dir.path().join(name).exists(), "{name}");
        }

        let none = server
            .save_image_for_test(Parameters(save(
                Some("text"),
                ExportOutput::Pixel,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        assert!(images(&none).is_empty());
        assert!(dir.path().join("text.png").exists());

        let bfp_preview = server
            .save_image_for_test(Parameters(save(
                Some("meta"),
                ExportOutput::Bfp,
                ReturnPreview::Pixel,
            )))
            .await
            .unwrap();
        let bfp_preview_imgs = images(&bfp_preview);
        assert_eq!(bfp_preview_imgs.len(), 1, "a trio export still previews");
        assert_eq!(
            image::load_from_memory(&bfp_preview_imgs[0])
                .unwrap()
                .to_rgba8()
                .dimensions(),
            (4 * 32, 4 * 32),
            "trio preview also uses the dynamically upscaled pixel PNG"
        );

        for (filename, output) in [
            ("cat.bfp", ExportOutput::Pixel),
            ("cat.png", ExportOutput::Bfp),
            ("../escape.png", ExportOutput::Pixel),
            ("NUL.png", ExportOutput::Pixel),
        ] {
            let result = server
                .save_image_for_test(Parameters(save(
                    Some(filename),
                    output,
                    ReturnPreview::None,
                )))
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(true), "{filename} {output:?}");
        }
        let message = assert_error(
            &server
                .save_image_for_test(Parameters(save(
                    Some("bad.bfp"),
                    ExportOutput::Both,
                    ReturnPreview::None,
                )))
                .await
                .unwrap(),
        );
        assert_eq!(
            message.matches(".png").count(),
            1,
            "deduped extensions: {message}"
        );

        // At 128×128 (`export_scale() == 8`), disk export and
        // `return_preview=pixel` share identical 1024×1024 PNGs.
        create(&server, 128, 128).await;
        let max_canvas = server
            .save_image_for_test(Parameters(save(
                Some("max-128"),
                ExportOutput::Pixel,
                ReturnPreview::Pixel,
            )))
            .await
            .unwrap();
        let max_disk = std::fs::read(dir.path().join("max-128.png")).unwrap();
        let max_preview = images(&max_canvas);
        assert_eq!(max_preview.len(), 1);
        assert_eq!(max_disk, max_preview[0]);
        assert_eq!(
            image::load_from_memory(&max_disk)
                .unwrap()
                .to_rgba8()
                .dimensions(),
            (1024, 1024)
        );
    }

    #[tokio::test]
    async fn save_image_preflights_every_target_and_auto_names_past_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;
        fs::write(dir.path().join("blocked-pattern.png"), b"keep").unwrap();
        let result = server
            .save_image_for_test(Parameters(save(
                Some("blocked"),
                ExportOutput::Both,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(!dir.path().join("blocked.png").exists());
        assert_eq!(
            fs::read(dir.path().join("blocked-pattern.png")).unwrap(),
            b"keep"
        );

        let before = fs::read_dir(dir.path()).unwrap().count();
        let auto = server
            .save_image_for_test(Parameters(save(
                None,
                ExportOutput::Pixel,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        assert_ok(&auto);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before + 1);

        fs::write(dir.path().join("blocked.png"), b"keep").unwrap();
        let existing = server
            .save_image_for_test(Parameters(save(
                Some("blocked"),
                ExportOutput::Both,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        assert_error(&existing);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before + 2);
    }

    #[tokio::test]
    async fn save_image_trio_hashes_manifest_and_session_log() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        let mut request = create_request(2, 2);
        request.ops = Some(vec![pixel_op("0 0 正红")]);
        assert_ok(&server.create_canvas(Parameters(request)).await.unwrap());
        let drawn = server
            .draw_batch(Parameters(batch(vec![pixel_op("1 1 纯黑")])))
            .await
            .unwrap();
        assert_ok(&drawn);
        let saved = server
            .save_image_for_test(Parameters(save(
                Some("trio"),
                ExportOutput::Bfp,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        let message = assert_ok(&saved);
        assert!(message.contains("canvas_sha256="), "{message}");
        assert!(message.contains("bfp_sha256="), "{message}");
        assert!(message.contains("log_sha256="), "{message}");

        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("trio.manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["schema_version"], 1);
        assert_eq!(manifest["bfp_file"], "trio.bfp");
        assert_eq!(manifest["log_file"], "trio.bflog.jsonl.zst");
        assert_eq!(manifest["width"], 2);
        assert_eq!(manifest["height"], 2);
        assert_eq!(manifest["pack_ids"], serde_json::json!([1]));
        assert_eq!(manifest["created_at_utc"].as_str().unwrap().len(), 20);
        assert_eq!(manifest["exported_at_utc"].as_str().unwrap().len(), 20);
        assert!(message.contains(manifest["canvas_sha256"].as_str().unwrap()));
        assert!(message.contains(manifest["bfp_sha256"].as_str().unwrap()));
        assert!(message.contains(manifest["log_sha256"].as_str().unwrap()));

        let zst = fs::read(dir.path().join("trio.bflog.jsonl.zst")).unwrap();
        let log_bytes = zstd::decode_all(zst.as_slice()).unwrap();
        let lines: Vec<&str> = std::str::from_utf8(&log_bytes).unwrap().lines().collect();
        assert!(lines[0].contains("\"type\":\"header\""));
        assert!(lines.last().unwrap().contains("\"type\":\"finalize\""));
        let body: String = lines[..lines.len() - 1]
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        let finalize: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(
            finalize["log_body_sha256"].as_str().unwrap(),
            crate::session_log::hex_sha256(body.as_bytes())
        );

        // The exported `.bfp` is the canonical has_background = 0 encoding.
        let bfp = fs::read(dir.path().join("trio.bfp")).unwrap();
        assert_eq!(
            bfp[5] & 0b0001_0000,
            0,
            "canvas exports never remember a background"
        );
        let decoded = crate::bfp::decode_bfp(&bfp).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(
            crate::bfp::canvas_sha256(2, 2, &decoded.cells).unwrap(),
            manifest["canvas_sha256"].as_str().unwrap()
        );
    }

    #[tokio::test]
    async fn space_and_h2_beads_are_accounted_separately() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());

        let mut blank = create_request(2, 2);
        blank.background = Background::Empty;
        assert_ok(&server.create_canvas(Parameters(blank)).await.unwrap());
        let saved = server
            .save_image_for_test(Parameters(save(
                Some("blank"),
                ExportOutput::Pixel,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        let message = assert_ok(&saved);
        assert!(message.contains("已用颜色 0 种、豆子共 0 颗"), "{message}");

        let mut white = create_request(2, 2);
        white.background_color = Some("H2".into());
        assert_ok(&server.create_canvas(Parameters(white)).await.unwrap());
        let saved = server
            .save_image_for_test(Parameters(save(
                Some("white"),
                ExportOutput::Pixel,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        let message = assert_ok(&saved);
        assert!(message.contains("已用颜色 1 种、豆子共 4 颗"), "{message}");
    }

    #[tokio::test]
    async fn session_log_records_only_effective_calls_and_replays() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        let mut request = create_request(3, 3);
        request.context = Some(BTreeMap::from([(
            "model".to_string(),
            serde_json::json!("m1"),
        )]));
        assert_ok(&server.create_canvas(Parameters(request)).await.unwrap());
        assert_ok(
            &server
                .draw_batch(Parameters(batch(vec![pixel_op("0 0 正红")])))
                .await
                .unwrap(),
        );
        assert_error(
            &server
                .draw_batch(Parameters(batch(vec![pixel_op("0 0 彩虹")])))
                .await
                .unwrap(),
        );
        assert_ok(
            &server
                .draw_batch(Parameters(batch(vec![DrawOp::ReplaceColor(
                    ReplaceColorRequest {
                        from: Some("明黄".into()),
                        to: Some("明黄".into()),
                        map: None,
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                    },
                )])))
                .await
                .unwrap(),
        );
        assert_ok(
            &server
                .undo(Parameters(UndoRequest { steps: None }))
                .await
                .unwrap(),
        );

        let saved = server
            .save_image_for_test(Parameters(save(
                Some("log"),
                ExportOutput::Bfp,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        assert_ok(&saved);
        let log_bytes = zstd::decode_all(
            fs::read(dir.path().join("log.bflog.jsonl.zst"))
                .unwrap()
                .as_slice(),
        )
        .unwrap();
        let rows: Vec<LogLine> = std::str::from_utf8(&log_bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let ops: Vec<&crate::session_log::OpLine> = rows
            .iter()
            .filter_map(|row| match row {
                LogLine::Op(op) => Some(op),
                _ => None,
            })
            .collect();
        assert_eq!(
            ops.len(),
            3,
            "create + one write + undo; failures and no-ops record nothing"
        );
        assert_eq!((ops[0].seq, ops[1].seq, ops[2].seq), (1, 2, 3));
        assert_eq!(ops[0].tool, crate::session_log::LogTool::CreateCanvas);
        assert!(matches!(ops[2].args, crate::session_log::LogArgs::Undo(_)));

        let report = crate::verify::verify_log(
            &dir.path().join("log.bflog.jsonl.zst"),
            Some(&dir.path().join("log.bfp")),
        )
        .expect("the exported session replays");
        assert_eq!(report.op_count, 3);
        assert!(report.bfp_checked);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn drawing_and_saving_release_the_session_lock() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 4, 4).await;

        let mut draw = batch(vec![pixel_op("0 0 纯黑")]);
        draw.preview = Some(PreviewMode::Pixel);
        let (drawn, saved) = tokio::join!(server.draw_batch(Parameters(draw)), async {
            assert!(
                server.session.try_lock().is_ok(),
                "the session lock is held while a preview encodes"
            );
            server
                .save_image_for_test(Parameters(save(
                    Some("after"),
                    ExportOutput::Pixel,
                    ReturnPreview::None,
                )))
                .await
        });
        let drawn = drawn.unwrap();
        let saved = saved.unwrap();
        assert_ok(&saved);
        let expected_export = server
            .lock_session()
            .as_ref()
            .unwrap()
            .canvas
            .frame()
            .encode_png_export()
            .unwrap();
        let exported_bytes = fs::read(dir.path().join("after.png")).unwrap();
        assert_eq!(
            exported_bytes, expected_export,
            "the export snapshotted after the draw painted"
        );
        let exported_img = image::load_from_memory(&exported_bytes).unwrap().to_rgba8();
        assert_eq!(exported_img.dimensions(), (128, 128));
        assert_eq!(exported_img.get_pixel(0, 0).0, [0, 0, 0, 255]);
        let preview_img = image::load_from_memory(&images(&drawn)[0])
            .unwrap()
            .to_rgba8();
        assert_eq!(preview_img.dimensions(), (32, 32));
        assert_eq!(preview_img.get_pixel(0, 0).0, [0, 0, 0, 255]);

        let (_, drawn_again) = tokio::join!(
            server.save_image_for_test(Parameters(save(
                Some("pair"),
                ExportOutput::Both,
                ReturnPreview::None,
            ))),
            async {
                assert!(
                    server.session.try_lock().is_ok(),
                    "the session lock is held while an export encodes or writes"
                );
                server
                    .draw_batch(Parameters(batch(vec![pixel_op("3 3 正红")])))
                    .await
            }
        );
        assert_ok(&drawn_again.unwrap());
    }

    #[tokio::test]
    async fn context_is_recorded_in_the_exported_header() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        let mut request = create_request(2, 2);
        request.context = Some(BTreeMap::from([
            ("model".to_string(), serde_json::json!("m1")),
            ("note".to_string(), serde_json::json!("hello")),
        ]));
        assert_ok(&server.create_canvas(Parameters(request)).await.unwrap());
        let saved = server
            .save_image_for_test(Parameters(save(
                Some("ctx"),
                ExportOutput::Bfp,
                ReturnPreview::None,
            )))
            .await
            .unwrap();
        assert_ok(&saved);
        let log = zstd::decode_all(
            fs::read(dir.path().join("ctx.bflog.jsonl.zst"))
                .unwrap()
                .as_slice(),
        )
        .unwrap();
        let header: serde_json::Value =
            serde_json::from_str(std::str::from_utf8(&log).unwrap().lines().next().unwrap())
                .unwrap();
        assert_eq!(header["context"]["model"], "m1");
        assert_eq!(header["context"]["note"], "hello");
    }

    #[tokio::test]
    async fn grid_preview_is_larger_than_the_pixel_preview() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 2, 2).await;
        let pixel = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![pixel_op("0 0 正红")],
                sprites: None,
                preview: Some(PreviewMode::Pixel),
            }))
            .await
            .unwrap();
        let grid = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![pixel_op("1 1 正红")],
                sprites: None,
                preview: Some(PreviewMode::Grid),
            }))
            .await
            .unwrap();
        let pixel_image = image::load_from_memory(&images(&pixel)[0]).unwrap();
        let grid_image = image::load_from_memory(&images(&grid)[0]).unwrap();
        assert_eq!((pixel_image.width(), pixel_image.height()), (16, 16));
        assert!(grid_image.width() > pixel_image.width());
        assert!(grid_image.height() > pixel_image.height());
    }

    #[tokio::test]
    async fn a_bfp_export_attaches_no_png_when_return_preview_is_all() {
        let dir = tempfile::tempdir().unwrap();
        let server = new_server(dir.path());
        create(&server, 2, 2).await;
        let saved = server
            .save_image_for_test(Parameters(save(
                Some("trio"),
                ExportOutput::Bfp,
                ReturnPreview::All,
            )))
            .await
            .unwrap();
        assert_ok(&saved);
        assert!(images(&saved).is_empty(), "the data trio carries no PNG");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[tokio::test]
    async fn save_image_dir_resolves_against_explicit_workspace_root_and_fallback() {
        let base = tempfile::tempdir().unwrap();
        let fallback_output = base.path().join("cwd").join("output");
        let workspace = base.path().join("workspace");
        let outside = base.path().join("outside");
        fs::create_dir_all(&workspace).unwrap();

        // Default server (no `--output-dir`): uses MCP workspace root when provided.
        let server = PixelDraw::with_default_output_dir(fallback_output.clone());
        create(&server, 2, 2).await;

        let mut ws_output = save(Some("ws-default"), ExportOutput::Pixel, ReturnPreview::None);
        ws_output.dir = "output".into();
        let default_ws = server
            .save_image_with_root(ws_output, Some(&workspace))
            .await
            .unwrap();
        assert_ok(&default_ws);
        assert!(workspace.join("output").join("ws-default.png").exists());

        let mut rel_req = save(Some("ws-rel"), ExportOutput::Pixel, ReturnPreview::None);
        rel_req.dir = "beads/cats".into();
        assert_ok(
            &server
                .save_image_with_root(rel_req, Some(&workspace))
                .await
                .unwrap(),
        );
        assert!(
            workspace
                .join("beads")
                .join("cats")
                .join("ws-rel.png")
                .exists()
        );

        let mut root_dot = save(Some("ws-dot"), ExportOutput::Pixel, ReturnPreview::None);
        root_dot.dir = ".".into();
        assert_ok(
            &server
                .save_image_with_root(root_dot, Some(&workspace))
                .await
                .unwrap(),
        );
        assert!(workspace.join("ws-dot.png").exists());

        let mut abs_req = save(Some("ws-abs"), ExportOutput::Pixel, ReturnPreview::None);
        abs_req.dir = outside.to_str().unwrap().to_string();
        assert_ok(
            &server
                .save_image_with_root(abs_req, Some(&workspace))
                .await
                .unwrap(),
        );
        assert!(outside.join("ws-abs.png").exists());

        // Without workspace root: falls back to `<cwd>/output` for relative dir.
        assert_ok(
            &server
                .save_image_with_root(
                    save(Some("fb-default"), ExportOutput::Pixel, ReturnPreview::None),
                    None,
                )
                .await
                .unwrap(),
        );
        assert!(fallback_output.join("fb-default.png").exists());

        let mut fb_rel = save(Some("fb-rel"), ExportOutput::Pixel, ReturnPreview::None);
        fb_rel.dir = "sub".into();
        assert_ok(&server.save_image_with_root(fb_rel, None).await.unwrap());
        assert!(fallback_output.join("sub").join("fb-rel.png").exists());

        // Explicit `--output-dir` takes precedence over workspace root, while absolute `dir` still works.
        let explicit_dir = base.path().join("explicit");
        let explicit_server = new_server(&explicit_dir);
        create(&explicit_server, 2, 2).await;
        assert_ok(
            &explicit_server
                .save_image_with_root(
                    save(Some("exp"), ExportOutput::Pixel, ReturnPreview::None),
                    Some(&workspace),
                )
                .await
                .unwrap(),
        );
        assert!(explicit_dir.join("exp.png").exists());
        let mut exp_rel = save(Some("exp-sub"), ExportOutput::Pixel, ReturnPreview::None);
        exp_rel.dir = "nested".into();
        assert_ok(
            &explicit_server
                .save_image_with_root(exp_rel, Some(&workspace))
                .await
                .unwrap(),
        );
        assert!(explicit_dir.join("nested").join("exp-sub.png").exists());

        // Blank `dir` and file-not-dir targets fail fast with tool errors.
        let mut blank = save(Some("bad"), ExportOutput::Pixel, ReturnPreview::None);
        blank.dir = "   ".into();
        assert!(
            assert_error(
                &server
                    .save_image_with_root(blank, Some(&workspace))
                    .await
                    .unwrap()
            )
            .contains("不能为空")
        );
        let file_blocker = base.path().join("blocker-file");
        fs::write(&file_blocker, b"file").unwrap();
        let mut blocked = save(Some("blocked"), ExportOutput::Pixel, ReturnPreview::None);
        blocked.dir = file_blocker.to_str().unwrap().to_string();
        assert!(
            assert_error(&server.save_image_with_root(blocked, None).await.unwrap())
                .contains("不是目录")
        );
    }
}
