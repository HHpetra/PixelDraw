use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rmcp::ErrorData as McpError;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use serde::Serialize;

use crate::bfp;
use crate::canvas::{BrushSize, Canvas, CanvasError, CanvasFrame, InspectOutcome};
use crate::export::{
    ExportBuilder, ExportPlan, ExportRole, persist_exports, plan_exports, timestamp_stem,
};
use crate::palette::{self, BeadId, PalettePack};
use crate::pattern;
use crate::schema::{
    Background, CreateCanvasRequest, DEFAULT_MATCH_TOP_K, DrawBatchRequest, DrawCircleRequest,
    DrawCurveRequest, DrawDiamondRequest, DrawEllipseRequest, DrawLineRequest, DrawOp,
    DrawPixelsRequest, DrawRectRequest, DrawTriangleRequest, ExportOutput, FloodFillRequest,
    GridRequest, ListColorsRequest, MAX_BATCH_OPS, MAX_CURVE_POINTS, MAX_MATCH_COLORS,
    MAX_MATCH_TOP_K, MIN_MATCH_TOP_K, MatchColorsRequest, MirrorRequest, OutlineRequest,
    PolygonRequest, PreparedOp, PreviewMode, RegionRequest, ReplaceColorRequest, ReturnPreview,
    RoundedRectRequest, SaveImageRequest, SpriteRequest, SymmetryRequest, UndoRequest,
    check_grid_budget, check_sprites, check_symmetry_depth, expanded_op_count, parse_batch_pixels,
};
use crate::session_log::{
    self, BeadCounts, BuildStamp, FinalizeInput, LogArgs, SessionLog, StartSession,
};
use crate::shapes::{self, SpriteDef};

#[derive(Clone)]
pub struct PixelDraw {
    canvas: Arc<Mutex<Option<Canvas>>>,
    /// #80 (T3)：随当前画布保存的只追加作画日志，与画布成对替换（见
    /// [`Self::lock_session`]）。
    log: Arc<Mutex<Option<SessionLog>>>,
    output_dir: PathBuf,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl PixelDraw {
    pub fn new(output_dir: PathBuf) -> Self {
        Self {
            canvas: Arc::new(Mutex::new(None)),
            log: Arc::new(Mutex::new(None)),
            output_dir,
            tool_router: Self::tool_router(),
        }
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
    /// `pub(crate)` so the #82 (T5) acceptance tests drive the real recording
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
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(err)]));
            }
        };
        let background_color = background_color
            .as_deref()
            .map(str::trim)
            .filter(|color| !color.is_empty());
        if matches!(background, Background::Empty) && background_color.is_some() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "background 为 empty 与 background_color 互斥，不能同时传入：empty 表示不放豆（留空格）；要整张铺色豆请只传 background_color，并省略 background 或设为 white。",
            )]));
        }
        let canvas = match background_color {
            Some(color) => Canvas::new_with_color(width, height, pack, color),
            None => match background {
                Background::White => Canvas::new(width, height, pack),
                Background::Empty => Canvas::new_empty(width, height, pack),
            },
        };
        let mut canvas = match canvas {
            Ok(canvas) => canvas,
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    err.to_string(),
                )]));
            }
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
                Err(message) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(message)]));
                }
            };
            match apply_ops(&mut canvas, ops, &parsed, &sprites) {
                Ok((total, batch_warnings)) => {
                    initial_writes = total;
                    warnings = batch_warnings;
                }
                Err(message) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(message)]));
                }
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
                return Ok(CallToolResult::error(vec![ContentBlock::text(message)]));
            }
        }
        // The whole-canvas summary is read off the fresh canvas before the
        // install; its normalized bounds also drive a requested grid preview.
        let outcome = canvas
            .inspect(None, None, None, None)
            .expect("a whole-canvas inspect cannot fail");
        let frame = canvas.frame();
        // #80 (T3)：成功安装新画布即开一份新会话日志（唯一 `session_id`），
        // `seq=1` 的 `op` 行自足记录尺寸、初始铺色、初始 `ops`（颜色归一为规范
        // 化色号）与随行内联的模板；`changed_cells` = 初始铺色 W×H + 初始 ops
        // 的写入数。归一在执行成功之后做（那时颜色必然可解析）；失败的
        // `create_canvas` 都在上面提前返回，旧画布与旧日志一动不动。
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
        // The critical section only stores the new canvas and its log; the
        // preview encodes from the snapshot after the lock is gone.
        {
            let (mut canvas_guard, mut log_guard) = self.lock_session();
            *canvas_guard = Some(canvas);
            *log_guard = Some(log);
        }
        let mut text = format!(
            "已创建 {width}x{height} 像素图纸，已锁定色卡包 {}（pack_id={}）。多笔绘制请用 draw_batch 一次提交（原子、顺序执行，只回最终预览），尽量用 pixels 散点落豆、大面积再用图元；需要查色时再 list_colors（可按 series 过滤色系）。画完可查看返回的预览图，再继续修改和调整；画错可用 undo 撤回。绘制中途不能切换色卡包。",
            pack.name, pack.pack_id
        );
        if ops_used {
            // The one-call build embeds the canvas summary with the batch's
            // non-blocking warning list; an empty list renders no warning
            // section.
            text.push('\n');
            text.push_str(&summary_message(&outcome, &warnings));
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
            PreviewMode::Grid => image_result(
                text,
                encode_grid_preview(frame, outcome.preview_bounds()).await?,
            ),
            PreviewMode::None => Ok(CallToolResult::success(vec![ContentBlock::text(text)])),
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
            Err(err) => return Ok(CallToolResult::error(vec![ContentBlock::text(err)])),
        };
        let mut text = match palette::format_list(pack, series.as_deref()) {
            Ok(text) => text,
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(err)]));
            }
        };
        if locked {
            text = format!(
                "当前图纸已锁定色卡包 {}（pack_id={}），以下为该色卡包的颜色。\n{text}",
                pack.name, pack.pack_id
            );
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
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
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "top_k 必须是 {MIN_MATCH_TOP_K} 到 {MAX_MATCH_TOP_K} 的整数，当前为 {value}。"
                ))]));
            }
        };
        if colors.is_empty() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "colors 不能为空：请提供 1 到 {MAX_MATCH_COLORS} 个十六进制色值。"
            ))]));
        }
        if colors.len() > MAX_MATCH_COLORS {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "colors 最多 {MAX_MATCH_COLORS} 个色值，当前 {} 个。",
                colors.len()
            ))]));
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
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                aggregated_hex_errors(&invalid),
            )]));
        }
        // The pack is the one locked at canvas creation time; without a
        // canvas the request picks the pack exactly like `list_colors` does.
        let (pack, locked) = match self.read_only_pack(palette.as_deref()) {
            Ok(resolved) => resolved,
            Err(err) => return Ok(CallToolResult::error(vec![ContentBlock::text(err)])),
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
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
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
    /// `pub(crate)` for the #82 (T5) acceptance tests (see [`Self::create_canvas`]).
    pub(crate) async fn undo(
        &self,
        Parameters(UndoRequest { steps }): Parameters<UndoRequest>,
    ) -> Result<CallToolResult, McpError> {
        let steps = match steps {
            None => 1usize,
            Some(0) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "steps 必须是大于等于 1 的整数，当前为 0。",
                )]));
            }
            Some(steps) => steps as usize,
        };
        let outcome = {
            let (mut canvas_guard, mut log_guard) = self.lock_session();
            let Some(canvas) = canvas_guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            if canvas.undo_len() == 0 {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "没有可撤回的绘制步骤。",
                )]));
            }
            let available = canvas.undo_len().min(steps);
            let before = canvas.frame();
            match canvas.undo(steps) {
                Ok(remaining) => {
                    let frame = canvas.frame();
                    // #80 (T3)：成功的 `undo` 记一行 `op` —— 即使被撤回的步没改
                    // 变任何格值，它仍改变了撤回栈，必须入日志才能重放一致。
                    // `args.steps` 是实际生效的撤回步数（重放器按它从栈尾回退），
                    // `changed_cells` 是撤回前后逐格值差异。
                    log_guard.as_mut().expect("画布与会话日志同进同出").record(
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
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "批量绘制：多笔合并进一次提交、按顺序原子执行、只回最终结果，不要拆成多次调用、不要并行调用绘制工具。ops 每项以 type 区分 18 种操作：pixels / line / rect / triangle / circle / ellipse / diamond / curve / grid / polygon / rounded_rect / flood_fill / replace_color / copy_region / mirror / outline / sprite / symmetry（字段契约见各操作 Schema；grid 是字符点阵操作，与 preview 的 grid 网格预览互不相干）。任一步非法（含颜色非法）整批拒绝、画布不变，成功整批记 1 步 undo。执行前预校验并聚合报错：最多列前 10 条带步骤序号的错误（更多时文末注明总数），未知色号附最接近的候选。上限：最多 1024 步（symmetry 子操作按展开计数、嵌套不超过 2 层）；pixels 累计原始字节不超过 2 MiB（2097152 字节）、总落点数不超过 65536；curve 的 points 最多 1024 个路径点；单个 grid 展开前不超过 16384 格，grid 与 sprite 摆放的非跳过单元（非 . 字符，展开前、不含 scale 放大）合计不超过 65536；超出一律执行前整批拒绝。可选 preview 取 pixel（默认，8 倍 PNG）/grid（带 1px 细网格线与外围 0 基坐标标注）/none（只回文本）；成功文本内含画布摘要（宽×高、锁定色卡包、剩余可撤回步数、已用颜色数、总豆子数与 code: count 列表）。几何图元 line/rect/rounded_rect/triangle/circle/ellipse/diamond/curve/polygon（含 curve 全部路径点与 polygon 全部顶点）的坐标为有界有符号整数 -128..=256：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝、画布不变；裁剪后 0 格写入不报错，按 1 基步骤序号给非阻塞警告，整批 0 写入不记 undo。circle 用左上角 (x,y) 与直径 diameter，ellipse 用左上角 (x,y) 与宽 width、高 height，diamond 用左上角 (x,y) 与外接矩形 width/height（尺寸为 ≥1 的整数、超过 512 按 512，格心落在形状内才计入，填充严格左右、上下对称），fill=false 取该填充的 1 格轮廓。rounded_rect 用对角两点 (x0,y0)-(x1,y1)（含端点，反序自动归一化）与圆角半径 radius：radius 为 0 等同同坐标的 rect，超过短边一半自动钳位（不报错），四角按像素圆的格心判据裁出圆角。curve 的 points 为 [x,y] 列表：2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点过点平滑样条，fill=true 把采样折线首尾闭合后按格心奇偶规则填充内部（至少 3 个路径点），填充忽略 brush。polygon 用 3 到 1024 个 [x,y] 顶点（末点到首点闭合），fill 按格心奇偶规则填充、fill=false 沿顶点连线首尾闭合描边。rect/rounded_rect/triangle/circle/ellipse/diamond/polygon/curve 用 fill=true|false 区分填充/描边（curve 默认 false）；brush=1|2|4|8 从落点向右下涂满 N×N 并裁剪、不要求网格对齐，填充与 flood_fill 忽略 brush。所有 color 可用 - 清为空格（不是 H2 白豆）。grid 的 rows 为字符矩阵、legend 把单字符映射到色号或 -，. 跳过不覆盖；每行剔除 ASCII 空白后等宽，x/y 为左上角，可选 scale 1..=8 逐格放大、flip_x/flip_y 先于 scale 翻转。flood_fill 四连通替换种子点同色号区域。replace_color 有两种互斥写法：from/to 成对，或非空 map 批量映射（单遍原子替换、不串色，同源冲突拒绝）；可选含端点区域 x0/y0/x1/y1 全给或全省略（反序自动归一化），恒等映射或 0 匹配不记 undo。copy_region 复制含端点区域（dx/dy 或 tx/ty 互斥、二选一），源区域保留；skip_empty 默认 false 为整块覆盖、true 为透明叠加（源空格不覆盖目标），目标矩形超出画布自动裁剪、全裁空给非阻塞警告。mirror 把源区域镜像复制到轴线另一侧、源区域保留：axis 为 horizontal/vertical，center 为 0.5 的整数倍中轴（省略默认几何中心），可选源区域 x0/y0/x1/y1 全给或全省略，skip_empty 默认 true。outline 自动外轮廓描边：connectivity 为 4（默认）或 8，background 指定视为外部底色的格（默认 - 空格），只改写紧邻主体的 1 格宽外圈、绝不连锁蔓延。sprite 用 name 引用 sprites 请求级模板（模板名→{legend,rows}，最多 64 个、不跨调用，未引用也校验），以 (x,y) 为左上角摆放，变换顺序固定：rotate 顺时针 0/90/180/270 → flip_x/flip_y → scale 1..=8，op 的 legend 局部覆盖、op 侧优先。symmetry 对称绘制作用域：非空子 ops 每步写入即时同步到对称位置，axis 取 x/y/both（both 为四向对称），center_x/center_y 为 0.5 的整数倍中轴（省略默认几何中心），嵌套不超过 2 层。严格拒绝未知字段。颜色用当前色表的中文名或 MARD 色号，完整色表调用 list_colors。",
        annotations(
            title = "批量有序绘制",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    /// `pub(crate)` for the #82 (T5) acceptance tests (see [`Self::create_canvas`]).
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
        // `sprites` reads the palette mode first — a batch without a canvas is
        // rejected before anything could draw anyway.
        let sprites = sprites.unwrap_or_default();
        let mode = if sprites.is_empty() {
            None
        } else {
            let guard = self.lock_canvas();
            match guard.as_ref() {
                Some(canvas) => Some(canvas.pack()),
                None => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        "尚未创建图纸。请先调用 create_canvas。",
                    )]));
                }
            }
        };
        let parsed = match prepare_ops(&ops, &sprites, mode) {
            Ok(parsed) => parsed,
            Err(message) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(message)]));
            }
        };
        let (total, warnings, frame, outcome, width, height) = {
            let (mut canvas_guard, mut log_guard) = self.lock_session();
            let Some(canvas) = canvas_guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            let (total, warnings) = match apply_ops(canvas, &ops, &parsed, &sprites) {
                Ok(result) => result,
                Err(message) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(message)]));
                }
            };
            // The whole-canvas summary is read before the lock is released; its
            // normalized bounds also drive a requested grid preview.
            let outcome = canvas
                .inspect(None, None, None, None)
                .expect("a whole-canvas inspect cannot fail");
            let frame = canvas.frame();
            // #80 (T3)：有写入的批次记一行 `op`（与记 undo 步同一判定：报错、
            // 预校验拒绝与 0 写入的调用一行都不写）；`changed_cells` 与成功文案
            // 「共绘制 N 个格」同口径，`after_sha256` 为本步完成后的画布哈希。
            if total > 0 {
                let args = LogArgs::for_draw_batch(&ops, &sprites, canvas.pack())
                    .expect("成功执行的批量参数必然可归一（颜色已在同一次执行中解析成功）");
                log_guard.as_mut().expect("画布与会话日志同进同出").record(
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
                outcome,
                canvas.width(),
                canvas.height(),
            )
        };
        let steps = expanded_op_count(&ops);
        // The success text embeds the canvas summary with the batch's
        // non-blocking warning list; an empty list renders no warning section.
        let text = format!(
            "批量已执行 {steps} 步，共绘制 {total} 个格，当前图纸 {width}x{height}。\n{}",
            summary_message(&outcome, &warnings)
        );
        match preview.unwrap_or(PreviewMode::Pixel) {
            PreviewMode::Pixel => image_result(text, encode_preview(frame).await?),
            PreviewMode::Grid => image_result(
                text,
                encode_grid_preview(frame, outcome.preview_bounds()).await?,
            ),
            PreviewMode::None => Ok(CallToolResult::success(vec![ContentBlock::text(text)])),
        }
    }

    /// The canvas lock: a plain [`std::sync::Mutex`], not an async one.
    ///
    /// Every critical section is purely synchronous in-memory canvas work
    /// ending in a [`CanvasFrame`] snapshot — no `.await`, no PNG encoding and
    /// no disk I/O — so the lock never needs to be held across a yield point
    /// and a plain mutex is exactly the right tool. A poisoned lock is
    /// recovered instead of failing the tool call.
    fn lock_canvas(&self) -> MutexGuard<'_, Option<Canvas>> {
        self.canvas.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 画布与会话日志的成对锁（#80 (T3)）。
    ///
    /// 日志随当前画布保存、与画布同进同出；两把锁永远按「先画布、后日志」的
    /// 顺序成对获取，因此画布 + 日志对外就是一个原子的会话状态。临界区仍然
    /// 只做同步内存工作（日志行追加含一次小哈希），绝不持锁跨 `.await`。
    fn lock_session(
        &self,
    ) -> (
        MutexGuard<'_, Option<Canvas>>,
        MutexGuard<'_, Option<SessionLog>>,
    ) {
        let canvas = self.lock_canvas();
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        (canvas, log)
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
        let guard = self.lock_canvas();
        match guard.as_ref() {
            Some(canvas) => Ok((canvas.pack(), true)),
            None => Ok((requested, false)),
        }
    }

    #[tool(
        description = "导出当前快照：output 为 bfp（默认，写出 <stem>.bfp + <stem>.bflog.jsonl.zst + <stem>.manifest.json 三件套）、pixel（8 倍 PNG）、pattern（四边序号、逐格 MARD 色号、自中心每 10 格计数线与色号数量图例的拼豆图纸）、both（像素画 + 图纸，图纸文件名在扩展名前加 -pattern）或 all（三件套 + 两张 PNG 共五份、共享主干名）。空格留白不计数，H2 是白豆。每个文件原子保存且不覆盖已有文件，任一目标已存在则整次拒绝、不写任何文件；多文件并非事务、中途失败会列出已保存文件；未创建图纸时不可调用。可选 filename 仅允许 ASCII 字母、数字、点、下划线和连字符，禁止路径、空名、尾点、空主干名、以 . 或 - 开头的名字及 Windows 设备名，可省略扩展名或带与 output 匹配的扩展名（如 .bfp / .png，大小写不敏感，不匹配即拒绝），补全后最多 200 字节；省略则按时间戳命名，重名最多尝试 100 个数字后缀（-k 插在派生后缀之前，如 <base>-1.bfp / <base>-1-pattern.png）。可选 return_preview 控制回传预览：pixel（默认）只附带 1 张 8 倍像素画 PNG（不回传拼豆图纸）、none 只返回保存路径与统计文本（不附带任何 PNG）、all 附带本次 output 导出的全部 PNG。含 .bfp 导出时成功文本附 canvas_sha256、bfp_sha256、log_sha256。保存失败返回工具错误。",
        annotations(
            title = "导出图纸与数据包",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    /// `pub(crate)` for the #82 (T5) acceptance tests (see [`Self::create_canvas`]).
    pub(crate) async fn save_image(
        &self,
        Parameters(SaveImageRequest {
            filename,
            output,
            return_preview,
        }): Parameters<SaveImageRequest>,
    ) -> Result<CallToolResult, McpError> {
        let roles: Vec<ExportRole> = match output {
            ExportOutput::Bfp => vec![ExportRole::Bfp, ExportRole::Log, ExportRole::Manifest],
            ExportOutput::Pixel => vec![ExportRole::Pixel],
            ExportOutput::Pattern => vec![ExportRole::Pattern],
            ExportOutput::Both => vec![ExportRole::Pixel, ExportRole::Pattern],
            ExportOutput::All => vec![
                ExportRole::Bfp,
                ExportRole::Log,
                ExportRole::Manifest,
                ExportRole::Pixel,
                ExportRole::Pattern,
            ],
        };
        let with_trio = roles.contains(&ExportRole::Bfp);
        // One critical section takes the canvas frame, its whole-canvas
        // statistics and — for the data trio — the session-log snapshot whose
        // exported copy grows its own `finalize` line (#80 (T3) / #81 (T4)).
        // The in-memory log is never cleared: a later export still carries the
        // whole session.
        let (frame, outcome, log) = {
            let (canvas_guard, log_guard) = self.lock_session();
            let Some(canvas) = canvas_guard.as_ref() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            match canvas.inspect(None, None, None, None) {
                Ok(outcome) => (
                    canvas.frame(),
                    outcome,
                    with_trio.then(|| log_guard.as_ref().expect("画布与会话日志同进同出").clone()),
                ),
                Err(err) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        err.to_string(),
                    )]));
                }
            }
        };

        let autogenerated = filename.is_none();
        let base = filename.unwrap_or_else(timestamp_stem);
        // Validate every derived name (the `all` / trio companions included) and
        // preflight collisions before any payload is encoded, so an illegal name
        // or an existing target fails fast with no file written. The preflight
        // walks up to `MAX_SAVE_SUFFIX` + 1 directory probes, so it runs on a
        // blocking thread as well rather than stalling an async worker.
        let plan =
            match plan_exports_on_disk(self.output_dir.clone(), base, roles.clone(), autogenerated)
                .await
            {
                Ok(plan) => plan,
                Err(err) => return Ok(CallToolResult::error(vec![ContentBlock::text(err)])),
            };
        // Each PNG encodes on a blocking thread from the frame snapshot taken
        // above: the canvas lock is long gone and the async workers stay free.
        let mut pixel_png = None;
        let mut pattern_png = None;
        for role in plan.roles() {
            match role {
                ExportRole::Pixel => pixel_png = Some(encode_preview(frame.clone()).await?),
                ExportRole::Pattern => pattern_png = Some(encode_pattern(frame.clone()).await?),
                ExportRole::Bfp | ExportRole::Log | ExportRole::Manifest => {}
            }
        }
        let counts: Vec<(String, u64)> = outcome
            .counts
            .iter()
            .map(|(code, count)| ((*code).to_string(), *count as u64))
            .collect();
        // The data trio encodes, hashes and compresses on one blocking thread
        // from the owned snapshots (#81 (T4)).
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
            // Exactly the light 8x pixel-art preview: the pattern sheet never
            // rides back into the model's context, whatever `output` exported —
            // and a trio-only export still previews the picture.
            ReturnPreview::Pixel => {
                let png = match &pixel_png {
                    Some(png) => png.clone(),
                    None => encode_preview(frame.clone()).await?,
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
            assemble_export_set(&roles, &trio, &pixel_png, &pattern_png, names)
        };
        let paths =
            match persist_exports_on_disk(self.output_dir.clone(), plan, Box::new(build)).await {
                Ok(paths) => paths,
                Err(err) => return Ok(CallToolResult::error(vec![ContentBlock::text(err)])),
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
            outcome.used_colors,
            outcome.total_beads
        );
        // #81 (T4): a `.bfp` export additionally reports the three hashes of
        // what landed — canvas, data file and compressed log.
        if let Some((canvas_sha256, bfp_sha256, log_sha256)) = &hashes {
            text.push_str(&format!(
                "\ncanvas_sha256={canvas_sha256}\nbfp_sha256={bfp_sha256}\nlog_sha256={log_sha256}"
            ));
        }
        // The compact low-frequency reference closes the answer when some code
        // is that rare — text only, the saved files are already on disk and
        // untouched by it.
        if let Some(reference) = compact_low_frequency_reference(&outcome.counts) {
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
                "PixelDraw：用强约束像素指令绘图，不要直接文生图，共 6 个工具：create_canvas 建图、draw_batch 批量绘制、undo 撤回、save_image 导出、match_colors 选色、list_colors 列色。推荐单轮工作流：match_colors / list_colors 定精简色盘 → create_canvas（可带首轮 ops 与 sprites 模板）铺底与主体 → draw_batch 补色块与细节（按需 preview: \"grid\" 自查坐标）→ save_image 导出。多笔合并进一次 draw_batch 提交（原子、顺序执行、只回最终结果），禁止并行调用多个绘制工具；画错用 undo({steps?}) 撤回：最多 16 步、撤回后无法再恢复，create_canvas 清空历史。拼豆风格：用干净的扁平色块（flat shading），克制总色数，避免抖动和无意义的零散单颗豆子；精细局部优先 grid/sprite，大块面优先 polygon/rounded_rect/curve(fill)（自动闭合填充），对称结构用 symmetry/mirror，外缘用 outline 自动包边。ops 用 type 区分 18 种操作：pixels / line / rect / triangle / circle / ellipse / diamond / curve / grid / polygon / rounded_rect / flood_fill / replace_color / copy_region / mirror / outline / sprite / symmetry。grid 是字符点阵（legend 映色），与 preview 的 grid 网格预览互不相干；symmetry 的 axis 取 x/y/both（both 为四向对称）、center_x/center_y 为 0.5 的整数倍中轴、嵌套不超过 2 层。颜色只用当前锁定色卡包的中文名或 MARD 色号，非法即整批拒绝；契约细节见各工具描述与 Schema。",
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
/// `pub(crate)` so the offline `verify-log` replayer (#82 (T5)) pre-validates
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
/// `pub(crate)` so the offline `verify-log` replayer (#82 (T5)) replays logged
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
                    .paint_curve_fill(&path, color, brush)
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
            .map(|outcome| StepOutcome::quiet(outcome.written))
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
            .map(|outcome| StepOutcome::quiet(outcome.written))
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
    tokio::task::spawn_blocking(move || frame.encode_png_8x())
        .await
        .map_err(|err| McpError::internal_error(format!("PNG 编码失败: {err}"), None))?
        .map_err(|err| McpError::internal_error(format!("PNG 编码失败: {err}"), None))
}

/// `<stem>.manifest.json` (#81 (T4)): the companion manifest of the data trio,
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

/// The data trio of one `save_image` export (#81 (T4)): the canonical `.bfp`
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
    tokio::task::spawn_blocking(move || build_data_trio(frame, log, counts))
        .await
        .map_err(|err| McpError::internal_error(format!("数据包编码失败: {err}"), None))?
        .map_err(|err| McpError::internal_error(format!("数据包编码失败: {err}"), None))
}

/// Build the data trio from one export's snapshots (#81 (T4)).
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
    let cells: Vec<BeadId> = (0..frame.width() as usize * frame.height() as usize)
        .map(|index| {
            frame
                .bead_at(index)
                .expect("下标在画布快照的 width×height 范围内")
        })
        .collect();
    let bfp_bytes = bfp::encode_bfp(frame.width() as u16, frame.height() as u16, &cells, None)?;
    let bfp_sha256 = session_log::hex_sha256(&bfp_bytes);
    let canvas_sha256 = session_log::frame_sha256(&frame)?;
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
    let zst = zstd::encode_all(&export.jsonl[..], zstd::DEFAULT_COMPRESSION_LEVEL)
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

/// Assemble the payload bytes of one write attempt (#81 (T4)) from that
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
async fn encode_pattern(frame: CanvasFrame) -> Result<Vec<u8>, McpError> {
    tokio::task::spawn_blocking(move || pattern::encode_png(&frame))
        .await
        .map_err(|err| McpError::internal_error(format!("图纸 PNG 编码失败: {err}"), None))?
        .map_err(|err| McpError::internal_error(format!("图纸 PNG 编码失败: {err}"), None))
}

/// Encode the read-only grid preview on a blocking thread.
///
/// Rasterizing the grid and its coordinate labels plus the PNG compression are
/// heavy synchronous work; as with [`encode_preview`] only the owned
/// [`CanvasFrame`] snapshot and the normalized bounds cross over, so no canvas
/// lock is held while the encoding runs and the drawing previews and
/// `save_image` exports never pass through this seam.
async fn encode_grid_preview(frame: CanvasFrame, bounds: [u32; 4]) -> Result<Vec<u8>, McpError> {
    tokio::task::spawn_blocking(move || pattern::encode_grid_preview(&frame, bounds))
        .await
        .map_err(|err| McpError::internal_error(format!("网格预览 PNG 编码失败: {err}"), None))?
        .map_err(|err| McpError::internal_error(format!("网格预览 PNG 编码失败: {err}"), None))
}

/// Resolve the `save_image` export names on a blocking thread.
///
/// The preflight walks up to `MAX_SAVE_SUFFIX` + 1 retries and probes up to two
/// target paths per retry, so it is blocking filesystem metadata work that must
/// not run on an async worker. Only owned data crosses over.
async fn plan_exports_on_disk(
    output_dir: PathBuf,
    base: String,
    roles: Vec<ExportRole>,
    autogenerated: bool,
) -> Result<ExportPlan, String> {
    tokio::task::spawn_blocking(move || plan_exports(&output_dir, &base, &roles, autogenerated))
        .await
        .map_err(|err| format!("保存失败：{err}"))?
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
    tokio::task::spawn_blocking(move || persist_exports(&output_dir, &plan, &build))
        .await
        .map_err(|err| format!("保存失败：{err}"))?
}

/// Canvas-summary answer text: the whole-canvas summary with the
/// locked-palette ordered `code: count` list and, when a region was read back,
/// its row/column-numbered canonical bead-code matrix. A gentle low-frequency
/// bead reference line closes the summary when some canonical code is that
/// rare.
fn inspect_message(outcome: &InspectOutcome) -> String {
    let mut text = format!(
        "画布 {}x{}，锁定色卡包 {}（pack_id={}），可撤回 {} 步，已用颜色 {} 种、豆子共 {} 颗。\n",
        outcome.width,
        outcome.height,
        outcome.pack.name,
        outcome.pack.pack_id,
        outcome.undo_steps,
        outcome.used_colors,
        outcome.total_beads,
    );
    if outcome.counts.is_empty() {
        text.push_str("颜色计数（按色表顺序）：无");
    } else {
        let counts: Vec<String> = outcome
            .counts
            .iter()
            .map(|(code, count)| format!("{code}: {count}"))
            .collect();
        text.push_str(&format!("颜色计数（按色表顺序）：{}", counts.join("、")));
    }
    if let Some(region) = &outcome.region {
        text.push_str(&format!(
            "\n区域 ({},{})-({},{}) 逐格色号（0 基坐标、含端点、空格为 -）：\n{}",
            region.x0,
            region.y0,
            region.x1,
            region.y1,
            region.matrix_text()
        ));
    }
    if let Some(reference) = low_frequency_reference(&outcome.counts) {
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
fn summary_message(outcome: &InspectOutcome, warnings: &[String]) -> String {
    let mut text = inspect_message(outcome);
    if !warnings.is_empty() {
        text.push_str("\n非阻塞警告（不影响本次结果）：");
        for warning in warnings {
            text.push_str(&format!("\n- {warning}"));
        }
    }
    text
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

    use serde_json::json;

    use crate::canvas::PixelUpdate;
    use crate::schema::{MAX_PIXEL_BYTES, MAX_STAMPS, parse_pixels};
    use crate::session_log::{FinalizeInput, LogLine, LogTool, OpLine, PalettePackLine};

    #[tokio::test]
    async fn export_modes_and_companion_collision() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        for (output, name, image_count) in [
            (ExportOutput::Pixel, "pixel", 1),
            (ExportOutput::Pattern, "chart", 1),
            (ExportOutput::Both, "pair.PNG", 2),
        ] {
            let r = server
                .save_image(Parameters(SaveImageRequest {
                    filename: Some(name.into()),
                    output,
                    return_preview: Some(ReturnPreview::All),
                }))
                .await
                .unwrap();
            assert_ne!(r.is_error, Some(true));
            assert_eq!(
                r.content.iter().filter(|c| c.as_image().is_some()).count(),
                image_count
            );
        }
        assert!(dir.path().join("pair.PNG").exists());
        assert!(dir.path().join("pair-pattern.png").exists());
        let pixel = image::open(dir.path().join("pixel.png")).unwrap();
        let chart = image::open(dir.path().join("chart.png")).unwrap();
        assert_eq!((pixel.width(), pixel.height()), (32, 32));
        assert!(chart.width() > pixel.width());
        fs::write(dir.path().join("blocked-pattern.png"), b"keep").unwrap();
        let r = server
            .save_image(Parameters(SaveImageRequest {
                filename: Some("blocked".into()),
                output: ExportOutput::Both,
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true));
        assert!(!dir.path().join("blocked.png").exists());
        assert_eq!(
            fs::read(dir.path().join("blocked-pattern.png")).unwrap(),
            b"keep"
        );
        // Validate the derived filename before writing the first file.
        let r = server
            .save_image(Parameters(SaveImageRequest {
                filename: Some("a".repeat(196)),
                output: ExportOutput::Both,
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true));
        assert!(!dir.path().join(format!("{}.png", "a".repeat(196))).exists());
    }

    #[test]
    fn parsed_invalid_color_rejects_whole_batch() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let updates = parse_pixels("0 0 正红 1 1 彩虹").unwrap();
        let err = canvas.paint(&updates, BrushSize::One).unwrap_err();
        assert!(err.to_string().contains("未知颜色"));

        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(
            img.get_pixel(0, 0),
            &image::Rgb(palette::mard_221().white_rgb())
        );
    }

    #[test]
    fn parsed_string_paints_pixels() {
        let mut canvas = Canvas::new(4, 4, palette::mard_221()).unwrap();
        let updates = parse_pixels("0 0 正红\n1 2 纯黑").unwrap();
        assert_eq!(canvas.paint(&updates, BrushSize::One).unwrap(), 2);
        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0), &image::Rgb([0xFC, 0x3D, 0x46]));
        assert_eq!(img.get_pixel(8, 16), &image::Rgb([0, 0, 0]));
    }

    #[test]
    fn parsed_string_paints_with_brush_two() {
        let mut canvas = Canvas::new(8, 8, palette::mard_221()).unwrap();
        let updates = parse_pixels("0 0 正红\n2 0 纯黑").unwrap();
        assert_eq!(canvas.paint(&updates, BrushSize::Two).unwrap(), 8);
        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(8, 8), &image::Rgb([0xFC, 0x3D, 0x46]));
        assert_eq!(img.get_pixel(16, 0), &image::Rgb([0, 0, 0]));
        assert_eq!(
            img.get_pixel(32, 0),
            &image::Rgb(palette::mard_221().white_rgb())
        );
    }

    fn response_png(result: &CallToolResult) -> Vec<u8> {
        assert_ne!(result.is_error, Some(true));
        assert!(result.content[0].as_text().is_some());
        let image = result.content[1].as_image().unwrap();
        assert_eq!(image.mime_type, "image/png");
        STANDARD.decode(&image.data).unwrap()
    }

    async fn create(server: &PixelDraw) -> CallToolResult {
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                background: Background::White,
                background_color: None,
                width: 4,
                height: 4,
                palette: Some("221".into()),
            }))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn save_handler_writes_image_and_preserves_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("nested");
        let server = PixelDraw::new(output.clone());
        let expected = response_png(&create(&server).await);
        let result = server
            .save_image(Parameters(SaveImageRequest {
                output: ExportOutput::Pixel,
                filename: Some("demo".into()),
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_eq!(response_png(&result), expected);
        assert_eq!(fs::read(output.join("demo.png")).unwrap(), expected);
        fs::write(output.join("demo.png"), b"existing").unwrap();
        let result = server
            .save_image(Parameters(SaveImageRequest {
                output: ExportOutput::Pixel,
                filename: Some("demo".into()),
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(fs::read(output.join("demo.png")).unwrap(), b"existing");
        assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
        let result = server
            .save_image(Parameters(SaveImageRequest {
                output: ExportOutput::Pixel,
                filename: None,
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_eq!(response_png(&result), expected);
        assert_eq!(fs::read_dir(&output).unwrap().count(), 2);
        for filename in ["", "../escape.png", r"..\escape.png", "NUL.png"] {
            let result = server
                .save_image(Parameters(SaveImageRequest {
                    output: ExportOutput::Pixel,
                    filename: Some(filename.into()),
                    return_preview: None,
                }))
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(true));
        }
    }

    #[tokio::test]
    async fn save_output_failure_is_a_tool_error() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("not-a-directory");
        fs::write(&output, b"existing").unwrap();
        let server = PixelDraw::new(output.clone());
        create(&server).await;
        let result = server
            .save_image(Parameters(SaveImageRequest {
                output: ExportOutput::Pixel,
                filename: None,
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(fs::read(output).unwrap(), b"existing");
    }

    #[tokio::test]
    async fn draw_batch_is_atomic_and_ordered() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;

        let ok = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 3,
                        y1: 0,
                        color: "纯黑".into(),
                        brush: Some(1),
                    }),
                    DrawOp::Rect(DrawRectRequest {
                        x0: 0,
                        y0: 1,
                        x1: 3,
                        y1: 3,
                        color: "中国红".into(),
                        fill: true,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(ok.is_error, Some(true));
        let png = response_png(&ok);
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0), &image::Rgb([0, 0, 0]));
        assert_eq!(img.get_pixel(8, 16), &image::Rgb([0xE7, 0x00, 0x2F]));

        let before = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .encode_png_8x()
            .unwrap();
        let before_codes = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .codes()
            .to_vec();
        let bad = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Circle(DrawCircleRequest {
                        x: 1,
                        y: 1,
                        diameter: 1,
                        color: "明黄".into(),
                        fill: true,
                        brush: None,
                    }),
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 1,
                        y1: 1,
                        color: "彩虹".into(),
                        brush: Some(1),
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        let after = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .encode_png_8x()
            .unwrap();
        assert_eq!(before, after);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            before_codes
        );
    }

    #[tokio::test]
    async fn circle_and_ellipse_are_one_undo_and_bad_batch_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                background: Background::White,
                background_color: None,
                width: 16,
                height: 16,
                palette: Some("221".into()),
            }))
            .await
            .unwrap();
        let blank = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .encode_png_8x()
            .unwrap();

        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Circle(DrawCircleRequest {
                    x: 1,
                    y: 1,
                    diameter: 9,
                    color: "纯黑".into(),
                    fill: true,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let ellipse = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Ellipse(DrawEllipseRequest {
                    x: 0,
                    y: 0,
                    width: 9,
                    height: 9,
                    color: "中国红".into(),
                    fill: true,
                    brush: Some(8),
                })],
            }))
            .await
            .unwrap();
        assert_ne!(ellipse.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            2
        );
        // Same width and height as the circle, but a different anchor, so the
        // second step is visible. One undo removes only the ellipse.
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        assert_ne!(undone.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let before = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .encode_png_8x()
            .unwrap();
        let bad = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 4,
                        y1: 0,
                        color: "明黄".into(),
                        brush: Some(1),
                    }),
                    DrawOp::Circle(DrawCircleRequest {
                        x: 0,
                        y: 0,
                        diameter: 0,
                        color: "纯黑".into(),
                        fill: true,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert!(bad.content[0].as_text().unwrap().text.contains("直径"));
        let oob = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Ellipse(DrawEllipseRequest {
                    x: 300,
                    y: 0,
                    width: 4,
                    height: 4,
                    color: "纯黑".into(),
                    fill: false,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_eq!(oob.is_error, Some(true));
        let after = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .encode_png_8x()
            .unwrap();
        assert_eq!(before, after);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
        server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .encode_png_8x()
                .unwrap(),
            blank
        );
    }

    #[tokio::test]
    async fn diamond_is_one_undo_and_bad_batch_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let missing = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Diamond(DrawDiamondRequest {
                    x: 1,
                    y: 1,
                    width: 3,
                    height: 3,
                    color: "纯黑".into(),
                    fill: true,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_eq!(missing.is_error, Some(true));
        assert!(
            missing.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("create_canvas")
        );

        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                background: Background::White,
                background_color: None,
                width: 16,
                height: 16,
                palette: Some("221".into()),
            }))
            .await
            .unwrap();
        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Diamond(DrawDiamondRequest {
                    x: 3,
                    y: 2,
                    width: 7,
                    height: 5,
                    color: "纯黑".into(),
                    fill: true,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
        let before = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .encode_png_8x()
            .unwrap();
        let before_codes = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .codes()
            .to_vec();

        let bad = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 4,
                        y1: 0,
                        color: "明黄".into(),
                        brush: Some(1),
                    }),
                    DrawOp::Diamond(DrawDiamondRequest {
                        x: 16,
                        y: 0,
                        width: 0,
                        height: 4,
                        color: "纯黑".into(),
                        fill: true,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert!(
            bad.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("整批已拒绝")
        );
        let unknown = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Diamond(DrawDiamondRequest {
                    x: 1,
                    y: 1,
                    width: 5,
                    height: 5,
                    color: "彩虹".into(),
                    fill: false,
                    brush: Some(4),
                })],
            }))
            .await
            .unwrap();
        assert_eq!(unknown.is_error, Some(true));
        let after = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .encode_png_8x()
            .unwrap();
        assert_eq!(before, after);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            before_codes
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let batched = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Diamond(DrawDiamondRequest {
                        x: 2,
                        y: 2,
                        width: 1,
                        height: 5,
                        color: "中国红".into(),
                        fill: true,
                        brush: Some(8),
                    }),
                    DrawOp::Diamond(DrawDiamondRequest {
                        x: 12,
                        y: 4,
                        width: 5,
                        height: 1,
                        color: "明黄".into(),
                        fill: false,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(batched.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            2
        );
        server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .encode_png_8x()
                .unwrap(),
            before
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
    }

    /// #69 (T6): over the handler surface `mirror` follows `copy_region`'s
    /// accounting — only a mirror whose whole mirrored target clips out of the
    /// canvas joins the non-blocking warning list, while one that changes
    /// nothing stays quiet and records no undo — and `outline` follows
    /// `replace_color`'s quiet semantics: a zero-change ring never warns.
    /// Illegal mirror/outline parameters land in the aggregated batch error at
    /// their 1-based step numbers and leave canvas and history untouched, and
    /// `create_canvas` initial ops accept both operations.
    #[tokio::test]
    async fn mirror_and_outline_steps_keep_the_copy_and_replace_accounting() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;

        // Step 2's mirror target clips fully out of the canvas (center 0.0 maps
        // column 2 to -2): warning. Step 3's outline finds no empty cell to ring
        // on the white canvas: quiet zero change. Only the pixels step writes.
        let warned = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: None,
                    }),
                    DrawOp::Mirror(MirrorRequest {
                        x0: Some(2),
                        y0: Some(0),
                        x1: Some(2),
                        y1: Some(3),
                        axis: "horizontal".into(),
                        center: Some(0.0),
                        skip_empty: None,
                    }),
                    DrawOp::Outline(OutlineRequest {
                        color: "纯黑".into(),
                        connectivity: None,
                        background: None,
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(warned.is_error, Some(true), "{warned:?}");
        let text = tool_text(&warned);
        assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
        assert!(text.contains("第 2 步（mirror）"), "{text}");
        assert!(!text.contains("第 3 步"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        // A batch whose mirror maps a single source column onto itself and whose
        // outline finds nothing to ring both change nothing: success without
        // warnings and no undo step.
        let quiet = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Mirror(MirrorRequest {
                        x0: Some(3),
                        y0: Some(0),
                        x1: Some(3),
                        y1: Some(3),
                        axis: "horizontal".into(),
                        center: Some(3.0),
                        skip_empty: Some(false),
                    }),
                    DrawOp::Outline(OutlineRequest {
                        color: "纯黑".into(),
                        connectivity: None,
                        background: None,
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(quiet.is_error, Some(true), "{quiet:?}");
        let text = tool_text(&quiet);
        assert!(!text.contains("非阻塞警告"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        // Illegal mirror and outline parameters aggregate at their step numbers.
        let rejected = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Mirror(MirrorRequest {
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                        axis: "diagonal".into(),
                        center: None,
                        skip_empty: None,
                    }),
                    DrawOp::Outline(OutlineRequest {
                        color: "纯黑".into(),
                        connectivity: Some(5),
                        background: None,
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                    }),
                    DrawOp::Mirror(MirrorRequest {
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                        axis: "vertical".into(),
                        center: Some(0.25),
                        skip_empty: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true), "{rejected:?}");
        let text = tool_text(&rejected);
        assert!(
            text.contains("批量预校验未通过，整批已拒绝，画布与 undo 历史不变："),
            "{text}"
        );
        assert!(text.contains("- 第 1 步（mirror）："), "{text}");
        assert!(
            text.contains("axis 只能是 horizontal 或 vertical"),
            "{text}"
        );
        assert!(text.contains("- 第 2 步（outline）："), "{text}");
        assert!(text.contains("connectivity 只能是 4 或 8"), "{text}");
        assert!(text.contains("- 第 3 步（mirror）："), "{text}");
        assert!(text.contains("0.5 的整数倍"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        // `create_canvas` initial ops accept both operations: the 5-wide empty
        // canvas stamps (0,0), mirrors it to (4,0) at center 2.0 and rings both
        // with an 8-connected outline — the initial picture is no undo step.
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: Some(vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 正红".into(),
                        brush: None,
                    }),
                    DrawOp::Mirror(MirrorRequest {
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                        axis: "horizontal".into(),
                        center: Some(2.0),
                        skip_empty: None,
                    }),
                    DrawOp::Outline(OutlineRequest {
                        color: "纯黑".into(),
                        connectivity: Some(8),
                        background: None,
                        x0: None,
                        y0: None,
                        x1: None,
                        y1: None,
                    }),
                ]),
                preview: Some(PreviewMode::None),
                background: Background::Empty,
                background_color: None,
                width: 5,
                height: 1,
                palette: Some("221".into()),
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true), "{created:?}");
        let text = tool_text(&created);
        assert!(text.contains("可撤回 0 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            [Some("F2"), Some("H7"), None, Some("H7"), Some("F2")]
        );
    }

    /// #59 (T4): a geometry step whose legal parameters clip down to zero
    /// canvas cells is not an error — the batch succeeds and the summary
    /// carries a non-blocking warning naming the 1-based step — and a batch
    /// that writes nothing at all records no undo step.
    #[tokio::test]
    async fn fully_clipped_geometry_steps_warn_with_1_based_step_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let result = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: None,
                    }),
                    DrawOp::Circle(DrawCircleRequest {
                        x: 200,
                        y: 200,
                        diameter: 4,
                        color: "纯黑".into(),
                        fill: true,
                        brush: None,
                    }),
                    DrawOp::Diamond(DrawDiamondRequest {
                        x: -128,
                        y: -128,
                        width: 2,
                        height: 2,
                        color: "纯黑".into(),
                        fill: true,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
        assert!(text.contains("第 2 步"), "{text}");
        assert!(text.contains("circle"), "{text}");
        assert!(text.contains("第 3 步"), "{text}");
        assert!(text.contains("diamond"), "{text}");
        assert!(!text.contains("第 1 步"), "{text}");
        // The one written bead is one undo step despite the two warnings.
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        // A batch that clips down to zero cells succeeds with warnings and
        // records no undo step at all.
        let empty = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Line(DrawLineRequest {
                        x0: 200,
                        y0: 200,
                        x1: 240,
                        y1: 240,
                        color: "纯黑".into(),
                        brush: None,
                    }),
                    DrawOp::Rect(DrawRectRequest {
                        x0: -50,
                        y0: -50,
                        x1: -40,
                        y1: -40,
                        color: "纯黑".into(),
                        fill: false,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(empty.is_error, Some(true), "{empty:?}");
        let text = tool_text(&empty);
        assert!(text.contains("第 1 步"), "{text}");
        assert!(text.contains("第 2 步"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
    }

    /// #60 (T5): a `pixels` step whose every stamp clips down to zero canvas
    /// cells joins the same non-blocking warning channel as the geometry steps
    /// — a 1-based step number, no failure and no undo step for the write-less
    /// batch.
    #[tokio::test]
    async fn fully_clipped_pixels_steps_warn_with_1_based_step_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let result = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: None,
                    }),
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "8 0 纯黑".into(),
                        brush: Some(4),
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
        assert!(text.contains("第 2 步"), "{text}");
        assert!(text.contains("pixels"), "{text}");
        assert!(!text.contains("第 1 步"), "{text}");
        // The one written bead is one undo step despite the warning.
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        // A batch whose pixels steps all clip down to zero cells writes nothing
        // and records no undo step.
        let empty = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "9 9 纯黑".into(),
                        brush: None,
                    }),
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "-4 0 纯黑".into(),
                        brush: Some(2),
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(empty.is_error, Some(true), "{empty:?}");
        let text = tool_text(&empty);
        assert!(text.contains("第 1 步"), "{text}");
        assert!(text.contains("第 2 步"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
    }

    /// #60 (T5): a copy step whose destination rectangle clips down to zero
    /// canvas cells is not an error — the batch succeeds, the summary warns
    /// with the 1-based step number and the canvas keeps its cells and history.
    #[tokio::test]
    async fn fully_clipped_copy_region_steps_warn_with_1_based_step_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let clipped_copy = || {
            DrawOp::CopyRegion(RegionRequest {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
                dx: None,
                dy: None,
                tx: Some(9),
                ty: Some(0),
                skip_empty: false,
            })
        };
        let result = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: None,
                    }),
                    clipped_copy(),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
        assert!(text.contains("第 2 步"), "{text}");
        assert!(text.contains("copy_region"), "{text}");
        assert!(!text.contains("第 1 步"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");

        // A batch that is only a clipped copy writes nothing and records no
        // undo step.
        let empty = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![clipped_copy()],
            }))
            .await
            .unwrap();
        assert_ne!(empty.is_error, Some(true), "{empty:?}");
        let text = tool_text(&empty);
        assert!(text.contains("第 1 步"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
    }

    #[tokio::test]
    async fn shape_tools_draw_in_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let lined = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Line(DrawLineRequest {
                    x0: 0,
                    y0: 0,
                    x1: 3,
                    y1: 0,
                    color: "纯黑".into(),
                    brush: Some(1),
                })],
            }))
            .await
            .unwrap();
        assert_ne!(lined.is_error, Some(true));
        let filled = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Rect(DrawRectRequest {
                    x0: 0,
                    y0: 1,
                    x1: 3,
                    y1: 3,
                    color: "中国红".into(),
                    fill: true,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(filled.is_error, Some(true));
        let png = response_png(&filled);
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0), &image::Rgb([0, 0, 0]));
        assert_eq!(img.get_pixel(8, 8), &image::Rgb([0xE7, 0x00, 0x2F]));

        let seed = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::FloodFill(FloodFillRequest {
                    x: 0,
                    y: 0,
                    color: "明黄".into(),
                })],
            }))
            .await
            .unwrap();
        assert_ne!(seed.is_error, Some(true));
        let png = response_png(&seed);
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0), &image::Rgb([0xFB, 0xED, 0x56]));
    }

    #[tokio::test]
    async fn undo_restores_after_draw_and_batch() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let blank = response_png(&create(&server).await);

        let painted = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Line(DrawLineRequest {
                    x0: 0,
                    y0: 0,
                    x1: 3,
                    y1: 0,
                    color: "纯黑".into(),
                    brush: Some(1),
                })],
            }))
            .await
            .unwrap();
        let painted_png = response_png(&painted);
        assert_ne!(painted_png, blank);

        let undone = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_ne!(undone.is_error, Some(true));
        assert_eq!(response_png(&undone), blank);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            0
        );

        let again = server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        assert_eq!(again.is_error, Some(true));

        server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 3,
                        y1: 0,
                        color: "纯黑".into(),
                        brush: Some(1),
                    }),
                    DrawOp::Rect(DrawRectRequest {
                        x0: 0,
                        y0: 1,
                        x1: 3,
                        y1: 3,
                        color: "中国红".into(),
                        fill: true,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
        let undone = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(response_png(&undone), blank);
    }

    #[tokio::test]
    async fn draw_curve_paints_path_and_undo_reverts_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let blank = response_png(&create(&server).await);
        let curved = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Curve(DrawCurveRequest {
                    points: vec![[0, 3], [1, 0], [3, 3]],
                    color: "纯黑".into(),
                    fill: false,
                    brush: Some(1),
                })],
            }))
            .await
            .unwrap();
        assert_ne!(curved.is_error, Some(true));
        let png = response_png(&curved);
        assert_ne!(png, blank);
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 24), &image::Rgb([0, 0, 0]));
        assert_eq!(img.get_pixel(24, 24), &image::Rgb([0, 0, 0]));

        let bad = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Curve(DrawCurveRequest {
                    points: vec![[0, 0]],
                    color: "纯黑".into(),
                    fill: false,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));

        let undone = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(response_png(&undone), blank);
    }

    /// #40: `MAX_CURVE_POINTS` (1024) is shared by the single `draw_curve` and
    /// the `draw_batch` `curve` op. Exactly 1024 points draw, 1025 is a tool
    /// error naming the cap, and a rejected call changes neither the canvas nor
    /// the undo history.
    #[tokio::test]
    async fn curve_point_cap_is_shared_by_the_tool_and_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let blank = response_png(&create(&server).await);

        let points: Vec<[i32; 2]> = (0..MAX_CURVE_POINTS)
            .map(|i| if i % 2 == 0 { [0, 0] } else { [1, 1] })
            .collect();
        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Curve(DrawCurveRequest {
                    points: points.clone(),
                    color: "纯黑".into(),
                    fill: false,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true), "{drawn:?}");
        let painted = response_png(&drawn);
        assert_ne!(painted, blank);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let mut too_many = points;
        too_many.push([0, 0]);
        assert_eq!(too_many.len(), MAX_CURVE_POINTS + 1);
        let bad = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Curve(DrawCurveRequest {
                    points: too_many.clone(),
                    color: "纯黑".into(),
                    fill: false,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert!(
            tool_text(&bad).contains("曲线最多允许"),
            "{}",
            tool_text(&bad)
        );
        assert!(tool_text(&bad).contains("1024"), "{}", tool_text(&bad));

        let batch = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "3 3 明黄".into(),
                        brush: None,
                    }),
                    DrawOp::Curve(DrawCurveRequest {
                        points: too_many,
                        color: "纯黑".into(),
                        fill: false,
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(batch.is_error, Some(true));
        assert!(
            tool_text(&batch).contains("整批已拒绝"),
            "{}",
            tool_text(&batch)
        );
        assert!(tool_text(&batch).contains("1024"), "{}", tool_text(&batch));

        let guard = server.canvas.lock().unwrap();
        let canvas = guard.as_ref().unwrap();
        assert_eq!(canvas.encode_png_8x().unwrap(), painted);
        assert_eq!(canvas.undo_len(), 1);
    }

    /// #40: `undo({ steps: 0 })` is a tool error demanding `>= 1` and reverts
    /// nothing; omitting `steps` still reverts exactly one step.
    #[tokio::test]
    async fn undo_rejects_zero_steps_without_reverting_anything() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let blank = response_png(&create(&server).await);
        let first = response_png(
            &server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: None,
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: None,
                    })],
                }))
                .await
                .unwrap(),
        );
        let second = response_png(
            &server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: None,
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "1 1 正红".into(),
                        brush: None,
                    })],
                }))
                .await
                .unwrap(),
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            2
        );

        let bad = server
            .undo(Parameters(UndoRequest { steps: Some(0) }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert!(
            tool_text(&bad).contains("大于等于 1"),
            "{}",
            tool_text(&bad)
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .encode_png_8x()
                .unwrap(),
            second
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            2
        );

        let one = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_ne!(one.is_error, Some(true), "{one:?}");
        assert_eq!(response_png(&one), first);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let rest = server
            .undo(Parameters(UndoRequest { steps: Some(2) }))
            .await
            .unwrap();
        assert_eq!(response_png(&rest), blank);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            0
        );
    }

    #[tokio::test]
    async fn uncreated_handlers_return_tool_errors() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().join("output"));
        let result = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 H2".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let result = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let result = server
            .save_image(Parameters(SaveImageRequest {
                output: ExportOutput::Pixel,
                filename: None,
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(!server.output_dir.exists());
    }

    #[tokio::test]
    async fn invalid_create_retains_canvas_and_palette() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let expected = response_png(&create(&server).await);
        for (width, height, palette) in [(0, 4, "144"), (4, 129, "221"), (4, 4, "bad")] {
            let result = server
                .create_canvas(Parameters(CreateCanvasRequest {
                    context: None,
                    sprites: None,
                    ops: None,
                    preview: Some(PreviewMode::Pixel),
                    background: Background::White,
                    background_color: None,
                    width,
                    height,
                    palette: Some(palette.into()),
                }))
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(true));
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            assert_eq!(canvas.pack(), palette::mard_221());
            assert_eq!(canvas.encode_png_8x().unwrap(), expected);
        }
    }

    /// #78 (T1): the removed `24` / `144` MARD tables — and any other
    /// non-`"221"` `palette` value — are clear tool-level errors on
    /// `create_canvas`, `list_colors` and `match_colors`, each naming
    /// `mard-221` as the only supported pack. Nothing falls back to 221 and
    /// nothing is silently ignored, and a rejected `create_canvas` neither
    /// creates nor overwrites the canvas or its history.
    #[tokio::test]
    async fn removed_palette_tables_are_tool_errors_on_every_tool() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let before = response_png(&create(&server).await);
        for bad in ["24", "144", "96"] {
            for result in [
                server
                    .create_canvas(Parameters(CreateCanvasRequest {
                        context: None,
                        sprites: None,
                        ops: None,
                        preview: Some(PreviewMode::Pixel),
                        background: Background::White,
                        background_color: None,
                        width: 8,
                        height: 8,
                        palette: Some(bad.into()),
                    }))
                    .await
                    .unwrap(),
                server
                    .list_colors(Parameters(ListColorsRequest {
                        palette: Some(bad.into()),
                        series: None,
                    }))
                    .await
                    .unwrap(),
                server
                    .match_colors(Parameters(MatchColorsRequest {
                        colors: vec!["#FEFFFF".into()],
                        palette: Some(bad.into()),
                        top_k: None,
                    }))
                    .await
                    .unwrap(),
            ] {
                assert_eq!(result.is_error, Some(true));
                let text = tool_text(&result);
                assert!(text.contains("mard-221"), "{text}");
                assert!(text.contains(bad), "{text}");
            }
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            assert_eq!(canvas.encode_png_8x().unwrap(), before);
            assert_eq!(canvas.undo_len(), 0);
        }
    }

    /// #78 (T1): every user-facing summary speaks the single locked
    /// color-card pack — 「色卡包 mard-221（pack_id=1）」 — in the created
    /// note, the canvas summary and the `list_colors` / `match_colors`
    /// headers (locked and canvas-less alike), and the retired table wording
    /// (「N 色模式」) never appears again.
    #[tokio::test]
    async fn summaries_name_the_locked_mard_221_pack() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let listed = server
            .list_colors(Parameters(ListColorsRequest {
                palette: None,
                series: Some("H".into()),
            }))
            .await
            .unwrap();
        let text = tool_text(&listed);
        assert!(
            text.starts_with("色卡包 mard-221（pack_id=1），色系 H，共 23 色。"),
            "{text}"
        );
        assert!(!text.contains("色模式"), "{text}");
        let matched = server
            .match_colors(Parameters(MatchColorsRequest {
                colors: vec!["#FEFFFF".into()],
                palette: None,
                top_k: None,
            }))
            .await
            .unwrap();
        assert!(
            tool_text(&matched).starts_with(
                "色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）："
            ),
            "{}",
            tool_text(&matched)
        );
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 H7".into(),
                    brush: None,
                })]),
                preview: Some(PreviewMode::None),
                background: Background::White,
                background_color: None,
                width: 4,
                height: 4,
                palette: Some("221".into()),
            }))
            .await
            .unwrap();
        let text = tool_text(&created);
        assert!(
            text.starts_with("已创建 4x4 像素图纸，已锁定色卡包 mard-221（pack_id=1）。"),
            "{text}"
        );
        assert!(
            text.contains("画布 4x4，锁定色卡包 mard-221（pack_id=1），可撤回 0 步，已用颜色 2 种、豆子共 16 颗。"),
            "{text}"
        );
        assert!(!text.contains("色模式"), "{text}");
        let listed = server
            .list_colors(Parameters(ListColorsRequest {
                palette: Some("221".into()),
                series: None,
            }))
            .await
            .unwrap();
        assert!(
            tool_text(&listed)
                .starts_with("当前图纸已锁定色卡包 mard-221（pack_id=1），以下为该色卡包的颜色。"),
            "{}",
            tool_text(&listed)
        );
        let matched = server
            .match_colors(Parameters(MatchColorsRequest {
                colors: vec!["#FEFFFF".into()],
                palette: Some("221".into()),
                top_k: None,
            }))
            .await
            .unwrap();
        assert!(
            tool_text(&matched).starts_with(
                "当前图纸已锁定色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）："
            ),
            "{}",
            tool_text(&matched)
        );
    }

    #[tokio::test]
    async fn invalid_paint_is_atomic_including_brush_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let expected = response_png(&create(&server).await);
        for (pixels, brush) in [
            ("0 0 F5 2 2 invalid".into(), Some(2)),
            // #60 (T5): unaligned landings and footprints that clip at the edge
            // are legal now — only malformed payloads, illegal brushes, unknown
            // colors and over-budget payloads still reject the whole batch.
            ("0 0 F5".into(), Some(3)),
            ("0 0 F5 1".into(), None),
            ("0 0 彩虹".into(), None),
            (" ".repeat(MAX_PIXEL_BYTES + 1), None),
            ("0 0 F5 ".repeat(MAX_STAMPS + 1), None),
        ] {
            let result = server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: None,
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest { pixels, brush })],
                }))
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(true));
            assert_eq!(
                server
                    .canvas
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .encode_png_8x()
                    .unwrap(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn palette_lock_image_response_and_independent_instances() {
        let dir = tempfile::tempdir().unwrap();
        let first = PixelDraw::new(dir.path().join("first"));
        let second = PixelDraw::new(dir.path().join("second"));
        let initial = response_png(&create(&first).await);
        assert_eq!(response_png(&create(&second).await), initial);
        let listed = first
            .list_colors(Parameters(ListColorsRequest {
                palette: Some("221".into()),
                series: None,
            }))
            .await
            .unwrap();
        assert_ne!(listed.is_error, Some(true));
        let text = &listed.content[0].as_text().unwrap().text;
        assert_eq!(
            text,
            &format!(
                "当前图纸已锁定色卡包 mard-221（pack_id=1），以下为该色卡包的颜色。\n{}",
                palette::format_list(palette::mard_221(), None).unwrap()
            )
        );
        let painted = first
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 H7".into(),
                    brush: Some(2),
                })],
            }))
            .await
            .unwrap();
        let png = response_png(&painted);
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (32, 32));
        assert_eq!(image.get_pixel(15, 15), &image::Rgb([0, 0, 0]));
        assert_eq!(
            image.get_pixel(16, 16),
            &image::Rgb(palette::mard_221().white_rgb())
        );
        assert_ne!(png, initial);
        assert_eq!(
            second
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .encode_png_8x()
                .unwrap(),
            initial
        );
        assert_ne!(first.output_dir, second.output_dir);
    }

    /// #55 / #73 (T1): before any canvas exists `match_colors` matches inside
    /// the requested pack, normalizes each input color to an uppercase
    /// `#RRGGBB` and answers one line per input color with the closest MARD
    /// beads — Chinese name, 色号, real `#RRGGBB` and `Δ` — nearest first.
    /// `top_k` picks the candidate count and defaults to 3.
    #[tokio::test]
    async fn match_colors_matches_in_the_requested_palette_before_a_canvas_exists() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let matched = server
            .match_colors(Parameters(MatchColorsRequest {
                colors: vec!["#FEFFFF".into(), " #fF8800 ".into()],
                palette: Some("221".into()),
                top_k: Some(2),
            }))
            .await
            .unwrap();
        assert_ne!(matched.is_error, Some(true));
        assert_eq!(
            tool_text(&matched),
            "色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：\n\
             #FEFFFF -> 雪白 H2 #FEFFFF (Δ=0.000) | 纯白 H1 #FDFBFF (Δ=0.010)\n\
             #FF8800 -> 橙黄 A7 #FE8B4C (Δ=0.035) | 橘橙 A10 #F77C31 (Δ=0.039)"
        );

        let defaulted = server
            .match_colors(Parameters(MatchColorsRequest {
                colors: vec!["#FEFFFF".into()],
                palette: None,
                top_k: None,
            }))
            .await
            .unwrap();
        assert_eq!(
            tool_text(&defaulted),
            "色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：\n\
             #FEFFFF -> 雪白 H2 #FEFFFF (Δ=0.000) | 纯白 H1 #FDFBFF (Δ=0.010) | 乳白 H18 #FFFDF0 (Δ=0.019)"
        );
    }

    /// #55 / #73 (T1): with a canvas the answer matches inside the pack locked
    /// at creation time — the first line says so — and the whole call is pure
    /// reading: the cells, the locked pack and the undo history are exactly
    /// what they were before.
    #[tokio::test]
    async fn match_colors_locks_the_canvas_palette_and_stays_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let painted = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 H7".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert!(
            tool_text(&painted).contains("可撤回 1 步"),
            "{}",
            tool_text(&painted)
        );
        let before = {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            (
                canvas.encode_png_8x().unwrap(),
                canvas.undo_len(),
                canvas.codes(),
            )
        };

        let matched = server
            .match_colors(Parameters(MatchColorsRequest {
                colors: vec!["#FDFBFF".into()],
                palette: Some("221".into()),
                top_k: None,
            }))
            .await
            .unwrap();
        assert_eq!(
            tool_text(&matched),
            "当前图纸已锁定色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：\n\
             #FDFBFF -> 纯白 H1 #FDFBFF (Δ=0.000) | 雪白 H2 #FEFFFF (Δ=0.010) | 乳白 H18 #FFFDF0 (Δ=0.022)"
        );

        let after = {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            (
                canvas.encode_png_8x().unwrap(),
                canvas.undo_len(),
                canvas.codes(),
            )
        };
        assert_eq!(before, after, "match_colors must not touch the canvas");
    }

    /// #55 / #73 (T1): every illegal hex value is reported in one answer —
    /// 1-based position, the raw value and the reason — and the answer lists at
    /// most the first 10 items while always naming the total.
    #[tokio::test]
    async fn match_colors_aggregates_every_illegal_hex_value_with_positions() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let rejected = server
            .match_colors(Parameters(MatchColorsRequest {
                colors: vec![
                    "#FEFFFF".into(),
                    "fff".into(),
                    "#FF880011".into(),
                    "red".into(),
                    "".into(),
                ],
                palette: None,
                top_k: None,
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        let text = tool_text(&rejected);
        assert!(text.contains("共 4 个非法色值"), "{text}");
        assert!(
            text.contains("第 2 项「fff」") && text.contains("3 位简写"),
            "{text}"
        );
        assert!(
            text.contains("第 3 项「#FF880011」") && text.contains("8 位"),
            "{text}"
        );
        assert!(
            text.contains("第 4 项「red」") && text.contains("非法字符"),
            "{text}"
        );
        assert!(
            text.contains("第 5 项「」") && text.contains("空字符串"),
            "{text}"
        );

        // More than ten illegal values list the first ten only and still name
        // the total: the legal first item keeps its 1-based position.
        let mut many = vec!["#FEFFFF".to_string()];
        many.extend(std::iter::repeat_n("zzz".to_string(), 12));
        let capped = server
            .match_colors(Parameters(MatchColorsRequest {
                colors: many,
                palette: None,
                top_k: None,
            }))
            .await
            .unwrap();
        assert_eq!(capped.is_error, Some(true));
        let text = tool_text(&capped);
        assert!(text.contains("共 12 个非法色值"), "{text}");
        assert!(text.contains("前 10"), "{text}");
        assert!(text.contains("第 2 项"), "{text}");
        assert!(text.contains("第 11 项"), "{text}");
        assert!(!text.contains("第 12 项"), "{text}");
    }

    /// #55 / #73 (T1): `colors` outside 1..=64 and `top_k` outside 1..=10 reject
    /// the whole call — no color answers at all — and each error names the
    /// bound and the offending value.
    #[tokio::test]
    async fn match_colors_rejects_empty_oversized_and_out_of_range_top_k() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let call = |colors: Vec<String>, top_k: Option<u32>| {
            let server = server.clone();
            async move {
                server
                    .match_colors(Parameters(MatchColorsRequest {
                        colors,
                        palette: None,
                        top_k,
                    }))
                    .await
                    .unwrap()
            }
        };

        let empty = call(vec![], None).await;
        assert_eq!(empty.is_error, Some(true));
        let text = tool_text(&empty);
        assert!(
            text.contains("colors") && text.contains("不能为空"),
            "{text}"
        );

        let oversized = call(vec!["#000000".to_string(); 65], None).await;
        assert_eq!(oversized.is_error, Some(true));
        let text = tool_text(&oversized);
        assert!(text.contains("64") && text.contains("65"), "{text}");

        for bad in [0, 11] {
            let rejected = call(vec!["#000000".to_string()], Some(bad)).await;
            assert_eq!(rejected.is_error, Some(true), "top_k={bad}");
            let text = tool_text(&rejected);
            assert!(
                text.contains("top_k")
                    && text.contains("1 到 10")
                    && text.contains(&format!("{bad}")),
                "top_k={bad}: {text}"
            );
        }
    }

    #[tokio::test]
    async fn create_canvas_background_color_is_optional_and_rejects_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: Some("正红".into()),
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true));
        let created_text = &created.content[0].as_text().unwrap().text;
        assert!(!created_text.contains("背景"), "{created_text}");
        assert!(
            created_text.contains("已锁定色卡包 mard-221（pack_id=1）"),
            "{created_text}"
        );
        let img = image::load_from_memory(&response_png(&created))
            .unwrap()
            .to_rgb8();
        assert!(img.pixels().all(|pixel| pixel.0 == [0xFC, 0x3D, 0x46]));
        assert!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .all(|code| *code == Some("F2"))
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            0
        );

        let white = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        let white_text = &white.content[0].as_text().unwrap().text;
        assert!(!white_text.contains("背景"), "{white_text}");
        assert!(
            white_text.contains("已锁定色卡包 mard-221（pack_id=1）"),
            "{white_text}"
        );
        assert!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .all(|code| *code == Some("H2"))
        );

        let rejected = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: Some("彩虹".into()),
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        assert!(
            rejected.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("未知颜色")
        );
        assert!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .all(|code| *code == Some("H2"))
        );

        let conflict = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::Empty,
                background_color: Some("正红".into()),
            }))
            .await
            .unwrap();
        assert_eq!(conflict.is_error, Some(true));
        assert!(
            conflict.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("background_color")
        );
        assert!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .all(|code| *code == Some("H2"))
        );

        let blank = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::Empty,
                background_color: Some("   ".into()),
            }))
            .await
            .unwrap();
        assert_ne!(blank.is_error, Some(true));
        let blank_text = &blank.content[0].as_text().unwrap().text;
        assert!(!blank_text.contains("背景"), "{blank_text}");
        assert!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .all(Option::is_none)
        );

        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: Some("f2".into()),
            }))
            .await
            .unwrap();
        assert!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .all(|code| *code == Some("F2"))
        );
    }

    fn tool_text(result: &CallToolResult) -> &str {
        &result.content[0].as_text().unwrap().text
    }

    /// #57: the canvas summary describes cells and the one-way undo history
    /// only — the remembered background color is gone, so the text never
    /// mentions one.
    #[test]
    fn inspect_message_reports_the_summary_without_background_state() {
        let mut canvas = Canvas::new_with_color(2, 2, palette::mard_221(), "正红").unwrap();
        canvas
            .paint(
                &[PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "纯黑".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        let text = inspect_message(&canvas.inspect(None, None, None, None).unwrap());
        assert!(
            text.contains("画布 2x2，锁定色卡包 mard-221（pack_id=1）"),
            "{text}"
        );
        assert!(text.contains("H7: 1"), "{text}");
        assert!(text.contains("F2: 3"), "{text}");
        assert!(!text.contains("背景"), "{text}");
    }

    /// #57: with no redo path left, the summary reports only the remaining
    /// undo steps and never mentions a redo counter.
    #[test]
    fn inspect_message_counts_only_undo_steps() {
        let mut canvas = Canvas::new(2, 1, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "纯黑".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        let text = inspect_message(&canvas.inspect(None, None, None, None).unwrap());
        assert!(text.contains("可撤回 1 步"), "{text}");
        assert!(!text.contains("重做"), "{text}");
    }

    /// #58 (T3): the canvas summary embedded in a `create_canvas` (with `ops`)
    /// or `draw_batch` success text renders the whole-canvas summary plus the
    /// batch's non-blocking warning list — and the warning section is omitted
    /// entirely when the batch produced none, which is the expected state until
    /// the clipping-warning producers land.
    #[test]
    fn batch_summary_renders_the_warning_list_only_when_present() {
        let mut canvas = Canvas::new_empty(2, 1, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "纯黑".into(),
                }],
                BrushSize::One,
            )
            .unwrap();
        let outcome = canvas.inspect(None, None, None, None).unwrap();

        let quiet = summary_message(&outcome, &[]);
        assert!(
            quiet.contains(
                "画布 2x1，锁定色卡包 mard-221（pack_id=1），可撤回 1 步，已用颜色 1 种、豆子共 1 颗。"
            ),
            "{quiet}"
        );
        assert!(quiet.contains("颜色计数（按色表顺序）：H7: 1"), "{quiet}");
        assert!(!quiet.contains("非阻塞警告"), "{quiet}");

        let warned = summary_message(
            &outcome,
            &[
                "第 3 步全裁空，未写入任何格子".to_string(),
                "第 5 步全裁空，未写入任何格子".to_string(),
            ],
        );
        assert!(warned.starts_with(&quiet), "{warned}");
        assert!(warned.contains("非阻塞警告"), "{warned}");
        assert!(warned.contains("第 3 步全裁空，未写入任何格子"), "{warned}");
        assert!(warned.contains("第 5 步全裁空，未写入任何格子"), "{warned}");
    }

    /// #55 / #74 (T2): the canvas summary embedded in a `create_canvas` (with
    /// `ops`) or `draw_batch` answer ends with one gentle low-frequency bead
    /// reference line listing the canonical codes holding 1..=3 beads (空格
    /// never counts) in locked-palette order. The copy is advisory only —
    /// "不强制合并", highlights and accents keep — never an isolated-bead or
    /// connectivity warning, and no automatic recolor follows. Codes with four
    /// beads stay off the list; when nothing is that rare (an all-empty 0-bead
    /// canvas included) the line is omitted entirely.
    #[test]
    fn batch_summary_appends_the_low_frequency_bead_reference() {
        let mut canvas = Canvas::new_empty(10, 1, palette::mard_221()).unwrap();
        canvas
            .paint(
                &[
                    // H7: 2 beads, F2: 1 bead and B5: 3 beads are all listed;
                    // G8: 4 beads is not.
                    PixelUpdate {
                        x: 0,
                        y: 0,
                        color: "纯黑".into(),
                    },
                    PixelUpdate {
                        x: 1,
                        y: 0,
                        color: "纯黑".into(),
                    },
                    PixelUpdate {
                        x: 2,
                        y: 0,
                        color: "正红".into(),
                    },
                    PixelUpdate {
                        x: 3,
                        y: 0,
                        color: "碧绿".into(),
                    },
                    PixelUpdate {
                        x: 4,
                        y: 0,
                        color: "碧绿".into(),
                    },
                    PixelUpdate {
                        x: 5,
                        y: 0,
                        color: "碧绿".into(),
                    },
                    PixelUpdate {
                        x: 6,
                        y: 0,
                        color: "暗棕".into(),
                    },
                    PixelUpdate {
                        x: 7,
                        y: 0,
                        color: "暗棕".into(),
                    },
                    PixelUpdate {
                        x: 8,
                        y: 0,
                        color: "暗棕".into(),
                    },
                    PixelUpdate {
                        x: 9,
                        y: 0,
                        color: "暗棕".into(),
                    },
                ],
                BrushSize::One,
            )
            .unwrap();
        let text = summary_message(&canvas.inspect(None, None, None, None).unwrap(), &[]);
        let line = "低频色号参考（≤3 颗，仅供参考、不强制合并，高光/点缀等有意用色请保留；若为误混杂色可按需用 replace_color 合并）：B5(3)、F2(1)、H7(2)";
        assert!(text.contains(line), "{text}");
        assert!(
            text.trim_end().ends_with(line),
            "the reference belongs at the summary's end: {text}"
        );
        assert_eq!(
            text.lines()
                .filter(|row| row.starts_with("低频色号参考"))
                .count(),
            1,
            "{text}"
        );
        let reference = text
            .lines()
            .find(|row| row.starts_with("低频色号参考"))
            .unwrap();
        assert!(!reference.contains("G8"), "four beads never list: {text}");
        for word in ["孤立", "连通", "断连", "异常色块"] {
            assert!(!text.contains(word), "{text}");
        }

        // A canvas whose every code holds four beads renders no line at all.
        let mut busy = Canvas::new_empty(8, 1, palette::mard_221()).unwrap();
        busy.paint(
            &[
                PixelUpdate {
                    x: 0,
                    y: 0,
                    color: "纯黑".into(),
                },
                PixelUpdate {
                    x: 1,
                    y: 0,
                    color: "纯黑".into(),
                },
                PixelUpdate {
                    x: 2,
                    y: 0,
                    color: "纯黑".into(),
                },
                PixelUpdate {
                    x: 3,
                    y: 0,
                    color: "纯黑".into(),
                },
                PixelUpdate {
                    x: 4,
                    y: 0,
                    color: "正红".into(),
                },
                PixelUpdate {
                    x: 5,
                    y: 0,
                    color: "正红".into(),
                },
                PixelUpdate {
                    x: 6,
                    y: 0,
                    color: "正红".into(),
                },
                PixelUpdate {
                    x: 7,
                    y: 0,
                    color: "正红".into(),
                },
            ],
            BrushSize::One,
        )
        .unwrap();
        let text = summary_message(&busy.inspect(None, None, None, None).unwrap(), &[]);
        assert!(!text.contains("低频色号参考"), "{text}");

        // An all-empty canvas (0 beads) keeps the reply clean too.
        let empty = Canvas::new_empty(4, 4, palette::mard_221()).unwrap();
        let text = summary_message(&empty.inspect(None, None, None, None).unwrap(), &[]);
        assert!(text.contains("颜色计数（按色表顺序）：无"), "{text}");
        assert!(!text.contains("低频色号参考"), "{text}");
    }

    #[tokio::test]
    async fn draw_batch_failure_rolls_back_a_full_canvas_and_keeps_its_history() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                background: Background::White,
                background_color: None,
                width: 128,
                height: 128,
                palette: Some("221".into()),
            }))
            .await
            .unwrap();
        let (blank, full) = {
            let mut guard = server.canvas.lock().unwrap();
            let canvas = guard.as_mut().unwrap();
            let blank = canvas.codes();
            for i in 0..crate::canvas::MAX_UNDO {
                let update = PixelUpdate {
                    x: (i % 128) as i32,
                    y: (i / 128) as i32,
                    color: if i % 2 == 0 { "正红" } else { "纯黑" }.into(),
                };
                canvas.paint(&[update], BrushSize::One).unwrap();
            }
            assert_eq!(canvas.undo_len(), crate::canvas::MAX_UNDO);
            (blank, canvas.codes())
        };

        let failed = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![
                    DrawOp::Rect(DrawRectRequest {
                        x0: 0,
                        y0: 0,
                        x1: 127,
                        y1: 127,
                        color: "明黄".into(),
                        fill: true,
                        brush: None,
                    }),
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: Some(1),
                    }),
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 3,
                        y1: 3,
                        color: "彩虹".into(),
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(failed.is_error, Some(true));
        assert!(
            tool_text(&failed).contains("- 第 3 步（line）："),
            "{}",
            tool_text(&failed)
        );
        assert!(
            tool_text(&failed).contains("整批已拒绝"),
            "{}",
            tool_text(&failed)
        );

        {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            // Cells rolled back to the pre-batch state, and the failed batch
            // added no undo step.
            assert_eq!(canvas.codes(), full);
            assert_eq!(canvas.undo_len(), crate::canvas::MAX_UNDO);
        }

        // The oldest snapshot is intact too: replaying all 16 steps lands on
        // the blank canvas the history started from.
        server
            .undo(Parameters(UndoRequest { steps: Some(16) }))
            .await
            .unwrap();
        let guard = server.canvas.lock().unwrap();
        let canvas = guard.as_ref().unwrap();
        assert_eq!(canvas.codes(), blank);
        assert_eq!(canvas.undo_len(), 0);
    }

    /// #61 (T6): `create_canvas.ops` and `draw_batch.ops` share one step cap —
    /// 1024 steps execute and 1025 are rejected before anything runs, naming
    /// the cap — and neither entry point accepts more than the other.
    #[tokio::test]
    async fn batch_caps_accept_1024_steps_and_reject_1025_on_both_entry_points() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let step = || {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels: "0 0 纯黑".into(),
                brush: None,
            })
        };
        let accepted: Vec<DrawOp> = (0..1024).map(|_| step()).collect();
        let mut rejected = accepted.clone();
        rejected.push(step());

        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: Some(accepted.clone()),
                preview: Some(PreviewMode::None),
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true), "{created:?}");
        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: accepted,
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true), "{drawn:?}");
        assert!(
            tool_text(&drawn).contains("批量已执行 1024 步"),
            "{}",
            tool_text(&drawn)
        );

        let over_create = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: Some(rejected.clone()),
                preview: Some(PreviewMode::None),
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        assert_eq!(over_create.is_error, Some(true));
        assert!(
            tool_text(&over_create).contains("批量操作不能超过 1024 步"),
            "{}",
            tool_text(&over_create)
        );
        let over_batch = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: rejected,
            }))
            .await
            .unwrap();
        assert_eq!(over_batch.is_error, Some(true));
        assert!(
            tool_text(&over_batch).contains("批量操作不能超过 1024 步"),
            "{}",
            tool_text(&over_batch)
        );
    }

    /// #61 (T6): batch pre-validation covers every error category of the
    /// drawing contract — geometry and `pixels` coordinate ranges, color
    /// parsing, the brush enum, `curve` point counts on both bounds,
    /// `flood_fill` seeds, `copy_region` addressing and source regions,
    /// `replace_color` exclusions and map conflicts, `pixels` syntax, and the
    /// whole-batch `pixels` budget — each named with its 1-based step and its
    /// concrete reason.
    #[tokio::test]
    async fn prevalidation_names_every_error_category_with_its_step_number() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::None),
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        let assert_line = |text: &str, step: usize, op: &str, reason: &str| {
            let line = format!("- 第 {step} 步（{op}）：");
            let at = text
                .find(&line)
                .unwrap_or_else(|| panic!("{line} missing from {text}"));
            assert!(text[at..].contains(reason), "{reason} missing from {text}");
        };
        let run = |ops: Vec<DrawOp>| {
            let server = server.clone();
            async move {
                server
                    .draw_batch(Parameters(DrawBatchRequest {
                        sprites: None,
                        preview: Some(PreviewMode::None),
                        ops,
                    }))
                    .await
                    .unwrap()
            }
        };
        let ops = |steps: Vec<serde_json::Value>| -> Vec<DrawOp> {
            serde_json::from_value(serde_json::Value::Array(steps)).expect("typed op fixtures")
        };

        let too_many_points: Vec<serde_json::Value> = (0..1025)
            .map(|i| serde_json::json!([i % 8, i / 8 % 8]))
            .collect();
        let geometry_and_colors = run(ops(vec![
            serde_json::json!({"type":"line","x0":400,"y0":0,"x1":1,"y1":1,"color":"H7"}),
            serde_json::json!({"type":"pixels","pixels":"0 400 F2"}),
            serde_json::json!({"type":"rect","x0":0,"y0":0,"x1":1,"y1":1,"color":"彩虹","fill":true}),
            serde_json::json!({"type":"line","x0":0,"y0":0,"x1":1,"y1":1,"color":"H7","brush":3}),
            serde_json::json!({"type":"curve","points":[[0,0]],"color":"H7"}),
            serde_json::json!({"type":"curve","points":too_many_points,"color":"H7"}),
        ]))
        .await;
        assert_eq!(geometry_and_colors.is_error, Some(true));
        let text = tool_text(&geometry_and_colors);
        assert_line(text, 1, "line", "坐标超出允许范围");
        assert_line(text, 2, "pixels", "无效的 Y 坐标「400」");
        assert_line(text, 3, "rect", "未知颜色");
        assert_line(text, 4, "line", "笔刷大小无效");
        assert_line(text, 5, "curve", "曲线至少需要 2 个路径点");
        assert_line(text, 6, "curve", "曲线最多允许 1024 个路径点");

        let regions_and_replace = run(ops(vec![
            serde_json::json!({"type":"flood_fill","x":9,"y":0,"color":"H7"}),
            serde_json::json!({"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":1,"dx":2}),
            serde_json::json!({"type":"copy_region","x0":0,"y0":0,"x1":9,"y1":1,"dx":0,"dy":0}),
            serde_json::json!({"type":"replace_color","from":"H7","to":"H2","map":{"H7":"H2"}}),
            serde_json::json!({"type":"replace_color","map":{"F5":"H7","中国红":"A4"}}),
            serde_json::json!({"type":"pixels","pixels":"0 0"}),
        ]))
        .await;
        assert_eq!(regions_and_replace.is_error, Some(true));
        let text = tool_text(&regions_and_replace);
        assert_line(text, 1, "flood_fill", "坐标越界");
        assert_line(text, 2, "copy_region", "「dx,dy」与「tx,ty」只能给一组");
        assert_line(text, 3, "copy_region", "坐标越界");
        assert_line(text, 4, "replace_color", "互斥");
        assert_line(text, 5, "replace_color", "map 冲突");
        assert_line(text, 6, "pixels", "像素字符串格式无效");

        // The whole-batch `pixels` budget stays a batch-level rejection of its
        // own, before any step is validated.
        let space = " ".repeat(1024 * 1024 + 1);
        let over_budget = run(ops(vec![
            serde_json::json!({"type":"pixels","pixels":space.clone()}),
            serde_json::json!({"type":"pixels","pixels":space}),
        ]))
        .await;
        assert_eq!(over_budget.is_error, Some(true));
        assert!(
            tool_text(&over_budget).contains("整批 pixels 预算超限"),
            "{}",
            tool_text(&over_budget)
        );
    }

    /// #64 (T1): `grid` steps ride the established batch contract — row, legend
    /// and color errors join the aggregated pre-validation with their 1-based
    /// step numbers (candidates included) and roll the whole batch back, a
    /// fully clipped grid warns without failing while an all-`.` grid asks for
    /// nothing and stays quiet, and one successful batch records exactly one
    /// undo step that restores the whole picture.
    #[tokio::test]
    async fn grid_steps_aggregate_errors_warn_when_clipped_and_undo_as_one() {
        use std::collections::BTreeMap;

        fn grid(legend: &[(&str, &str)], rows: &[&str], x: i32, y: i32) -> DrawOp {
            DrawOp::Grid(GridRequest {
                x,
                y,
                legend: legend
                    .iter()
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect::<BTreeMap<_, _>>(),
                rows: rows.iter().map(|row| row.to_string()).collect(),
                scale: None,
                flip_x: false,
                flip_y: false,
            })
        }

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let blank = server.canvas.lock().unwrap().as_ref().unwrap().codes();

        // Every bad grid is reported at its own step next to a bad non-grid
        // step, and the batch rolls back completely.
        let rejected = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    grid(&[("a", "纯黑"), ("b", "纯黑")], &["ab", "a"], 0, 0),
                    grid(&[("a", "纯黑"), ("b", "纯黑")], &["ab", "bz"], 0, 0),
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 1,
                        y1: 0,
                        color: "纯黑".into(),
                        brush: Some(3),
                    }),
                    grid(&[("a", "彩虹")], &["a"], 0, 0),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        let text = tool_text(&rejected);
        let assert_line = |step: usize, op: &str, reason: &str| {
            let line = format!("- 第 {step} 步（{op}）：");
            let at = text
                .find(&line)
                .unwrap_or_else(|| panic!("{line} missing from {text}"));
            assert!(text[at..].contains(reason), "{reason} missing from {text}");
        };
        assert_line(1, "grid", "第 2 行");
        assert_line(2, "grid", "第 2 列");
        assert_line(3, "line", "笔刷大小无效");
        assert_line(4, "grid", "最接近的候选");
        assert!(
            text.starts_with("批量预校验未通过，整批已拒绝，画布与 undo 历史不变："),
            "{text}"
        );
        {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            assert_eq!(canvas.codes(), blank);
            assert_eq!(canvas.undo_len(), 0);
        }

        // A clipped grid warns with its step number; an all-`.` grid asked for
        // nothing and stays out of the warning list; the batch records one undo
        // step for the single bead it wrote.
        let mixed = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    grid(&[("a", "纯黑")], &["a"], 0, 0),
                    grid(&[("a", "纯黑")], &["a"], 200, 200),
                    grid(&[], &["."], 0, 0),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(mixed.is_error, Some(true), "{mixed:?}");
        let text = tool_text(&mixed);
        assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
        assert!(text.contains("第 2 步（grid）"), "{text}");
        assert!(!text.contains("第 3 步"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");
        {
            let guard = server.canvas.lock().unwrap();
            assert_eq!(guard.as_ref().unwrap().undo_len(), 1);
        }

        // A batch that writes nothing at all records no undo step, and undo
        // takes the mixed batch back to the blank canvas in one call.
        let nothing = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    grid(&[("a", "纯黑")], &["a"], 200, 200),
                    grid(&[], &["."], 0, 0),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(nothing.is_error, Some(true), "{nothing:?}");
        let text = tool_text(&nothing);
        assert!(text.contains("共绘制 0 个格"), "{text}");
        assert!(text.contains("第 1 步（grid）"), "{text}");
        assert!(!text.contains("第 2 步"), "{text}");
        assert!(text.contains("可撤回 1 步"), "{text}");

        server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        let guard = server.canvas.lock().unwrap();
        let canvas = guard.as_ref().unwrap();
        assert_eq!(canvas.codes(), blank);
        assert_eq!(canvas.undo_len(), 0);
    }

    /// #64 (T1): the `grid` budgets reject the whole batch before the first op
    /// runs — on both entry points — with the grid budget's own message (never
    /// a `pixels` one), and neither the canvas cells nor the undo history move.
    #[tokio::test]
    async fn grid_budgets_reject_the_batch_before_any_step_runs() {
        use std::collections::BTreeMap;

        fn grid(rows: Vec<String>) -> DrawOp {
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::from([("a".to_string(), "纯黑".to_string())]),
                rows,
                scale: None,
                flip_x: false,
                flip_y: false,
            })
        }
        fn matrix(rows: usize, cols: usize) -> Vec<String> {
            (0..rows).map(|_| "a".repeat(cols)).collect()
        }

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let blank = server.canvas.lock().unwrap().as_ref().unwrap().codes();

        // One grid alone above the expansion cap: step 1 of the batch.
        let over_single = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![grid(matrix(128, 129))],
            }))
            .await
            .unwrap();
        assert_eq!(over_single.is_error, Some(true));
        let text = tool_text(&over_single);
        assert!(text.contains("grid 预算超限"), "{text}");
        assert!(text.contains("单个 grid"), "{text}");
        assert!(text.contains("16384"), "{text}");
        assert!(text.contains("画布与 undo 历史不变"), "{text}");
        assert!(!text.contains("pixels 预算超限"), "{text}");

        // Five full grids sum past the batch non-skip total.
        let over_batch = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    grid(matrix(128, 128)),
                    grid(matrix(128, 128)),
                    grid(matrix(128, 128)),
                    grid(matrix(128, 128)),
                    grid(matrix(128, 128)),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(over_batch.is_error, Some(true));
        let text = tool_text(&over_batch);
        assert!(text.contains("grid 预算超限"), "{text}");
        assert!(text.contains("非跳过单元"), "{text}");
        assert!(text.contains("65536"), "{text}");

        // `create_canvas`'s initial ops share the same pre-flight budget and an
        // over-budget call leaves the current canvas installed.
        let over_create = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: Some(vec![grid(matrix(128, 129))]),
                preview: Some(PreviewMode::None),
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        assert_eq!(over_create.is_error, Some(true));
        assert!(tool_text(&over_create).contains("grid 预算超限"));

        // Exactly at both caps the batch runs: one 128×128 grid writes what
        // fits on the 4×4 canvas and records its single undo step.
        let at_cap = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![grid(matrix(128, 128))],
            }))
            .await
            .unwrap();
        assert_ne!(at_cap.is_error, Some(true), "{at_cap:?}");
        let guard = server.canvas.lock().unwrap();
        let canvas = guard.as_ref().unwrap();
        assert_ne!(canvas.codes(), blank, "the capped grid must draw");
        assert_eq!(canvas.undo_len(), 1);
    }

    /// #65 (T2): `sprites` template problems reject the whole request at
    /// request level on both entry points — one message without step numbers,
    /// and an unreferenced template is validated exactly like a placed one —
    /// `create_canvas` failures leave the previous canvas installed, and
    /// `sprite` placements draw from the shared `grid` budget on both entry
    /// points.
    #[tokio::test]
    async fn sprite_templates_reject_at_request_level_and_share_the_grid_budget() {
        use std::collections::BTreeMap;

        fn template(rows: Vec<String>) -> SpriteDef {
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "纯黑".to_string())]),
                rows,
            }
        }
        fn sprite(name: &str) -> DrawOp {
            DrawOp::Sprite(SpriteRequest {
                name: name.to_string(),
                x: 0,
                y: 0,
                scale: None,
                rotate: None,
                flip_x: false,
                flip_y: false,
                legend: BTreeMap::new(),
            })
        }
        fn matrix(rows: usize, cols: usize) -> Vec<String> {
            (0..rows).map(|_| "a".repeat(cols)).collect()
        }

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let blank = server.canvas.lock().unwrap().as_ref().unwrap().codes();

        // An unreferenced template with ragged rows rejects the batch before
        // any step runs: one request-level message, no step numbers, and the
        // canvas stays as it was.
        let ragged = server
            .draw_batch(Parameters(DrawBatchRequest {
                preview: Some(PreviewMode::None),
                sprites: Some(BTreeMap::from([(
                    "坏".to_string(),
                    template(vec!["a".to_string(), "aa".to_string()]),
                )])),
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_eq!(ragged.is_error, Some(true));
        let text = tool_text(&ragged);
        assert!(text.contains("执行前整批拒绝"), "{text}");
        assert!(text.contains("行宽不一致"), "{text}");
        assert!(text.contains("模板「坏」"), "{text}");
        assert!(!text.contains("第 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            blank
        );

        // A template with an illegal color rejects `create_canvas` the same
        // way — with the usual candidates — and keeps the previous canvas.
        let rejected = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                })]),
                sprites: Some(BTreeMap::from([(
                    "t".to_string(),
                    SpriteDef {
                        legend: BTreeMap::from([("a".to_string(), "彩虹".to_string())]),
                        rows: vec!["a".to_string()],
                    },
                )])),
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        let text = tool_text(&rejected);
        assert!(text.contains("未知颜色「彩虹」"), "{text}");
        assert!(text.contains("最接近的候选"), "{text}");
        assert!(!text.contains("第 1 步"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            blank
        );

        // `sprite` placements share the `grid` budget: five placements of a
        // 128×128 template sum past the 65,536 non-skip total on both entry
        // points, with the grid/sprite budget's own message.
        let full = BTreeMap::from([("full".to_string(), template(matrix(128, 128)))]);
        let over = server
            .draw_batch(Parameters(DrawBatchRequest {
                preview: Some(PreviewMode::None),
                sprites: Some(full.clone()),
                ops: vec![sprite("full"); 5],
            }))
            .await
            .unwrap();
        assert_eq!(over.is_error, Some(true));
        let text = tool_text(&over);
        assert!(text.contains("非跳过单元"), "{text}");
        assert!(text.contains("65536"), "{text}");
        assert!(!text.contains("pixels 预算超限"), "{text}");

        let over_create = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: Some(vec![sprite("full"); 5]),
                sprites: Some(full),
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        assert_eq!(over_create.is_error, Some(true));
        assert!(tool_text(&over_create).contains("65536"));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            blank
        );

        // `sprites` without `ops` places nothing and stores nothing, but the
        // templates still validate at request level — and a legal dictionary
        // simply creates the canvas.
        let unused_bad = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: None,
                sprites: Some(BTreeMap::from([(
                    "t".to_string(),
                    template(vec!["a".to_string(), "aa".to_string()]),
                )])),
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        assert_eq!(unused_bad.is_error, Some(true));
        assert!(tool_text(&unused_bad).contains("行宽不一致"));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            blank
        );

        let unused_ok = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: None,
                sprites: Some(BTreeMap::from([(
                    "t".to_string(),
                    template(vec!["a".to_string()]),
                )])),
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        assert_ne!(unused_ok.is_error, Some(true), "{unused_ok:?}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            vec![Some("H2"); 4]
        );
    }

    #[tokio::test]
    async fn save_image_exports_a_light_frame_with_a_full_history() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: None,
                preview: Some(PreviewMode::Pixel),
                background: Background::Empty,
                background_color: None,
                width: 8,
                height: 8,
                palette: Some("221".into()),
            }))
            .await
            .unwrap();
        {
            let mut guard = server.canvas.lock().unwrap();
            let canvas = guard.as_mut().unwrap();
            for i in 0..crate::canvas::MAX_UNDO {
                let update = PixelUpdate {
                    x: (i % 8) as i32,
                    y: (i / 8) as i32,
                    color: if i % 2 == 0 { "H2" } else { "纯黑" }.into(),
                };
                canvas.paint(&[update], BrushSize::One).unwrap();
            }
            assert_eq!(canvas.undo_len(), crate::canvas::MAX_UNDO);
        }

        let frame = {
            let guard = server.canvas.lock().unwrap();
            guard.as_ref().unwrap().frame()
        };
        let result = server
            .save_image(Parameters(SaveImageRequest {
                filename: Some("frame".into()),
                output: ExportOutput::Both,
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true));
        assert_eq!(
            fs::read(dir.path().join("frame.png")).unwrap(),
            frame.encode_png_8x().unwrap()
        );
        assert_eq!(
            fs::read(dir.path().join("frame-pattern.png")).unwrap(),
            crate::pattern::encode_png(&frame).unwrap()
        );
        // Export copies the current frame only; the history is untouched.
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            crate::canvas::MAX_UNDO
        );
    }

    /// Sorted file names of one export directory — what a `save_image` call
    /// left behind, nothing more.
    fn dir_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// An independent SHA-256 (FIPS 180-4) used to recompute the exported
    /// hashes from the bytes that landed on disk — deliberately not the `sha2`
    /// crate the production code hashes with, so an expected value is never
    /// recomputed the way the code computes it.
    fn independent_sha256(bytes: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a_2f98,
            0x7137_4491,
            0xb5c0_fbcf,
            0xe9b5_dba5,
            0x3956_c25b,
            0x59f1_11f1,
            0x923f_82a4,
            0xab1c_5ed5,
            0xd807_aa98,
            0x1283_5b01,
            0x2431_85be,
            0x550c_7dc3,
            0x72be_5d74,
            0x80de_b1fe,
            0x9bdc_06a7,
            0xc19b_f174,
            0xe49b_69c1,
            0xefbe_4786,
            0x0fc1_9dc6,
            0x240c_a1cc,
            0x2de9_2c6f,
            0x4a74_84aa,
            0x5cb0_a9dc,
            0x76f9_88da,
            0x983e_5152,
            0xa831_c66d,
            0xb003_27c8,
            0xbf59_7fc7,
            0xc6e0_0bf3,
            0xd5a7_9147,
            0x06ca_6351,
            0x1429_2967,
            0x27b7_0a85,
            0x2e1b_2138,
            0x4d2c_6dfc,
            0x5338_0d13,
            0x650a_7354,
            0x766a_0abb,
            0x81c2_c92e,
            0x9272_2c85,
            0xa2bf_e8a1,
            0xa81a_664b,
            0xc24b_8b70,
            0xc76c_51a3,
            0xd192_e819,
            0xd699_0624,
            0xf40e_3585,
            0x106a_a070,
            0x19a4_c116,
            0x1e37_6c08,
            0x2748_774c,
            0x34b0_bcb5,
            0x391c_0cb3,
            0x4ed8_aa4a,
            0x5b9c_ca4f,
            0x682e_6ff3,
            0x748f_82ee,
            0x78a5_636f,
            0x84c8_7814,
            0x8cc7_0208,
            0x90be_fffa,
            0xa450_6ceb,
            0xbef9_a3f7,
            0xc671_78f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09_e667,
            0xbb67_ae85,
            0x3c6e_f372,
            0xa54f_f53a,
            0x510e_527f,
            0x9b05_688c,
            0x1f83_d9ab,
            0x5be0_cd19,
        ];
        let mut message = bytes.to_vec();
        let bit_len = (bytes.len() as u64).wrapping_mul(8);
        message.push(0x80);
        while message.len() % 64 != 56 {
            message.push(0);
        }
        message.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in message.chunks(64) {
            let mut w = [0u32; 64];
            for (index, word) in w.iter_mut().take(16).enumerate() {
                *word = u32::from_be_bytes([
                    chunk[index * 4],
                    chunk[index * 4 + 1],
                    chunk[index * 4 + 2],
                    chunk[index * 4 + 3],
                ]);
            }
            for index in 16..64 {
                let s0 = w[index - 15].rotate_right(7)
                    ^ w[index - 15].rotate_right(18)
                    ^ (w[index - 15] >> 3);
                let s1 = w[index - 2].rotate_right(17)
                    ^ w[index - 2].rotate_right(19)
                    ^ (w[index - 2] >> 10);
                w[index] = w[index - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[index - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for index in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ (!e & g);
                let temp1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[index])
                    .wrapping_add(w[index]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }
            for (slot, value) in [
                (0, a),
                (1, b),
                (2, c),
                (3, d),
                (4, e),
                (5, f),
                (6, g),
                (7, hh),
            ] {
                h[slot] = h[slot].wrapping_add(value);
            }
        }
        h.iter().map(|word| format!("{word:08x}")).collect()
    }

    /// The independent hasher is pinned to the published FIPS 180-4 vectors
    /// before any exported hash is recomputed with it.
    #[test]
    fn the_independent_hasher_matches_the_fips_180_4_vectors() {
        assert_eq!(
            independent_sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            independent_sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// #81 (T4)：2×2 白底画布、(0,0) 铺一颗 F2 —— 三件套测试共用的会话。
    /// `canvas_sha256` 取 T3 已钉死的独立 (.NET) 字面向量，`.bfp` 字节按 BFP1
    /// 格式契约手推，均非实现回算。
    const TRIO_CANVAS_SHA256: &str =
        "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30";
    /// 手推的规范化 `.bfp`：`BFP1`、version 1、flags `0x04`（codec=raw、
    /// compact_single_pack、**has_background=0**）、2×2、`pack_ids=[1]`、
    /// 局部色表 `[F2=139, H2=185]`、行优先局部索引 `[1,2,2,2]`；PackBits 与
    /// raw 同为 4 字节，按「严格更小」规则回退 raw。
    const TRIO_BFP_BYTES: [u8; 20] = [
        0x42, 0x46, 0x50, 0x31, 0x01, 0x04, 0x02, 0x00, 0x02, 0x00, 0x01, 0x01, 0x00, 0x02, 0x8B,
        0xB9, 0x01, 0x02, 0x02, 0x02,
    ];
    /// 上述 20 字节的 SHA-256，由独立实现（.NET SHA256）算出。
    const TRIO_BFP_SHA256: &str =
        "8829b4d3db7904487d29154c26b203571666e78ca6518c05f7df0f958727cc07";

    /// Build the trio test session: 2×2 white canvas with one F2 at (0, 0).
    async fn trio_session(dir: &std::path::Path) -> PixelDraw {
        let server = PixelDraw::new(dir.to_path_buf());
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 F2".into(),
                    brush: None,
                })]),
                preview: Some(PreviewMode::None),
                background: Background::White,
                background_color: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true), "{created:?}");
        server
    }

    /// #81 (T4)：省略 `output` 即按 `output=bfp` 写出 `<stem>.bfp` +
    /// `<stem>.bflog.jsonl.zst` + `<stem>.manifest.json` 三件套，成功文案带
    /// 小写 `output=bfp` 与三个 SHA-256，且三个哈希都能对落盘字节独立复算。
    #[tokio::test]
    async fn save_image_defaults_to_the_bfp_trio_and_reports_three_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        // The default `output` is the data trio: the request carries only a name.
        let request: SaveImageRequest = serde_json::from_str(r#"{"filename":"trio"}"#).unwrap();
        let result = server.save_image(Parameters(request)).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(text.contains("output=bfp"), "{text}");
        assert_eq!(
            dir_names(dir.path()),
            ["trio.bflog.jsonl.zst", "trio.bfp", "trio.manifest.json"]
        );
        // canvas_sha256 对上 T3 的独立字面向量，另两个哈希由独立实现对落盘
        // 字节复算后与文案一致。
        assert!(
            text.contains(&format!("canvas_sha256={TRIO_CANVAS_SHA256}")),
            "{text}"
        );
        let bfp = fs::read(dir.path().join("trio.bfp")).unwrap();
        assert!(
            text.contains(&format!("bfp_sha256={}", independent_sha256(&bfp))),
            "{text}"
        );
        assert_eq!(independent_sha256(&bfp), TRIO_BFP_SHA256);
        let zst = fs::read(dir.path().join("trio.bflog.jsonl.zst")).unwrap();
        assert!(
            text.contains(&format!("log_sha256={}", independent_sha256(&zst))),
            "{text}"
        );
    }

    /// #81 (T4)：导出的 `.bfp` 就是手推的规范化字节，恒 `has_background = 0`
    /// （flags bit 4 为 0）、无 `background_color` 字节。
    #[tokio::test]
    async fn the_exported_bfp_is_the_canonical_has_background_zero_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        let request: SaveImageRequest = serde_json::from_str(r#"{"filename":"kit"}"#).unwrap();
        server.save_image(Parameters(request)).await.unwrap();
        let bfp = fs::read(dir.path().join("kit.bfp")).unwrap();
        assert_eq!(bfp, TRIO_BFP_BYTES);
        assert_eq!(bfp[5] & 0x10, 0, "has_background 必须为 0");
    }

    /// #81 (T4)：`<stem>.manifest.json` 字段恰好是规范全表，`counts` 是按色卡
    /// 包顺序的 `[code, count]` 对，三个哈希与两份落盘字节独立复算一致，
    /// `created_at_utc` 取自日志 header、`exported_at_utc` 为导出时刻。
    #[tokio::test]
    async fn save_image_manifest_fields_match_the_spec_table() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        let request: SaveImageRequest = serde_json::from_str(r#"{"filename":"kit"}"#).unwrap();
        server.save_image(Parameters(request)).await.unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("kit.manifest.json")).unwrap())
                .unwrap();
        // 字段恰好是 T4 的全表，无缺无多。
        let mut keys: Vec<&str> = manifest
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "bfp_file",
                "bfp_sha256",
                "canvas_sha256",
                "counts",
                "created_at_utc",
                "exported_at_utc",
                "git_commit",
                "height",
                "log_file",
                "log_sha256",
                "pack_ids",
                "pixeldraw_version",
                "schema_version",
                "total_beads",
                "used_colors",
                "width"
            ]
        );
        assert_eq!(manifest["schema_version"], 1);
        assert_eq!(manifest["bfp_file"], "kit.bfp");
        assert_eq!(manifest["log_file"], "kit.bflog.jsonl.zst");
        assert_eq!(manifest["width"], 2);
        assert_eq!(manifest["height"], 2);
        assert_eq!(manifest["pack_ids"], serde_json::json!([1]));
        assert_eq!(manifest["used_colors"], 2);
        assert_eq!(manifest["total_beads"], 4);
        // 画布是 (0,0)=F2 + 三颗 H2 白豆：按色卡包顺序（F2 在 H2 前）计数，
        // 且必须是标准 JSON 对象：值对之外，原文里的键序也必须是色卡包顺序。
        assert_eq!(manifest["counts"], serde_json::json!({"F2": 1, "H2": 3}));
        let manifest_text = fs::read_to_string(dir.path().join("kit.manifest.json")).unwrap();
        let f2_at = manifest_text.find("\"F2\"").expect("counts 里必须有 F2");
        let h2_at = manifest_text.find("\"H2\"").expect("counts 里必须有 H2");
        assert!(
            f2_at < h2_at,
            "counts 的键序必须是色卡包顺序（F2 在 H2 前）：{manifest_text}"
        );
        assert_eq!(manifest["pixeldraw_version"], env!("CARGO_PKG_VERSION"));
        let git_commit = manifest["git_commit"].as_str().unwrap();
        assert!(
            git_commit == "unknown"
                || (git_commit.len() == 40 && git_commit.chars().all(|ch| ch.is_ascii_hexdigit())),
            "{git_commit}"
        );
        // 三个哈希独立复算：canvas 对 T3 字面向量，另两个对落盘字节。
        assert_eq!(manifest["canvas_sha256"], TRIO_CANVAS_SHA256);
        let bfp = fs::read(dir.path().join("kit.bfp")).unwrap();
        assert_eq!(manifest["bfp_sha256"], independent_sha256(&bfp));
        assert_eq!(manifest["bfp_sha256"], TRIO_BFP_SHA256);
        let zst = fs::read(dir.path().join("kit.bflog.jsonl.zst")).unwrap();
        assert_eq!(manifest["log_sha256"], independent_sha256(&zst));
        // created_at_utc 与日志 header 同源；两个时间戳都是秒精度 UTC。
        let jsonl = zstd::decode_all(&zst[..]).unwrap();
        let header: serde_json::Value = serde_json::from_slice(first_jsonl_line(&jsonl)).unwrap();
        assert_eq!(manifest["created_at_utc"], header["created_at_utc"]);
        for key in ["created_at_utc", "exported_at_utc"] {
            let stamp = manifest[key].as_str().unwrap();
            assert_eq!(stamp.len(), 20, "{key}: {stamp}");
            assert!(
                stamp.bytes().enumerate().all(|(index, byte)| match index {
                    4 | 7 => byte == b'-',
                    10 => byte == b'T',
                    13 | 16 => byte == b':',
                    19 => byte == b'Z',
                    _ => byte.is_ascii_digit(),
                }),
                "{key}: {stamp}"
            );
        }
    }

    /// The bytes of the first JSONL line (its trailing LF included).
    fn first_jsonl_line(jsonl: &[u8]) -> &[u8] {
        let end = jsonl
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(jsonl.len());
        &jsonl[..end]
    }

    /// #81 (T4)：`<stem>.bflog.jsonl.zst` 是 zstd 压缩的会话日志副本——header +
    /// 全部 op 行 + 本次导出新追加的 finalize 行；`finalize.log_body_sha256`
    /// 覆盖它之前的全部行（含每行 `\n`），可用独立实现复算。
    #[tokio::test]
    async fn the_exported_log_is_the_zstd_session_snapshot_ending_in_finalize() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        let request: SaveImageRequest = serde_json::from_str(r#"{"filename":"kit"}"#).unwrap();
        server.save_image(Parameters(request)).await.unwrap();
        let zst = fs::read(dir.path().join("kit.bflog.jsonl.zst")).unwrap();
        let jsonl = zstd::decode_all(&zst[..]).unwrap();
        assert!(jsonl.ends_with(b"\n"), "JSONL 每行都以 LF 结束");
        let lines: Vec<&[u8]> = jsonl.split_inclusive(|byte| *byte == b'\n').collect();
        assert_eq!(lines.len(), 3, "header + create_canvas op + finalize");
        let header: serde_json::Value = serde_json::from_slice(first_jsonl_line(&jsonl)).unwrap();
        assert_eq!(header["type"], "header");
        assert_eq!(header["schema_version"], 1);
        let op: serde_json::Value = serde_json::from_slice(lines[1]).unwrap();
        assert_eq!(op["type"], "op");
        assert_eq!(op["seq"], 1);
        assert_eq!(op["tool"], "create_canvas");
        assert_eq!(op["after_sha256"], TRIO_CANVAS_SHA256);
        let finalize: serde_json::Value = serde_json::from_slice(lines[2]).unwrap();
        assert_eq!(finalize["type"], "finalize");
        assert_eq!(finalize["canvas_sha256"], TRIO_CANVAS_SHA256);
        assert_eq!(finalize["bfp_sha256"], TRIO_BFP_SHA256);
        assert_eq!(finalize["effective_ops"], 1);
        assert_eq!(finalize["width"], 2);
        assert_eq!(finalize["height"], 2);
        assert_eq!(finalize["used_colors"], 2);
        assert_eq!(finalize["total_beads"], 4);
        // `counts` 是标准 JSON 对象（不是 `[code, count]` 对数组），键序是
        // 冻结的色卡包顺序：直接钉住这一行的原文片段。
        assert!(
            String::from_utf8_lossy(lines[2]).contains("\"counts\":{\"F2\":1,\"H2\":3}"),
            "counts 必须是保序的 JSON 对象：{}",
            String::from_utf8_lossy(lines[2])
        );
        // log_body_sha256 = finalize 之前全部行（含 \n）的 SHA-256，独立复算。
        let body = &jsonl[..jsonl.len() - lines[2].len()];
        assert_eq!(
            finalize["log_body_sha256"],
            independent_sha256(body),
            "finalize 之前的正文哈希必须可独立复算"
        );
    }

    /// #81 (T4)：`output=all` 一次写出三件套 + 8 倍像素画 + 拼豆图纸共五份，
    /// 共享同一主干名；`return_preview=all` 附带本次写出的全部 PNG（按导出
    /// 顺序、逐字节等于落盘文件）。
    #[tokio::test]
    async fn save_image_all_writes_five_files_sharing_one_stem() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        let request: SaveImageRequest =
            serde_json::from_str(r#"{"filename":"kit","output":"all","return_preview":"all"}"#)
                .unwrap();
        let result = server.save_image(Parameters(request)).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(text.contains("output=all"), "{text}");
        assert_eq!(
            dir_names(dir.path()),
            [
                "kit-pattern.png",
                "kit.bflog.jsonl.zst",
                "kit.bfp",
                "kit.manifest.json",
                "kit.png"
            ]
        );
        // 两张 PNG 都回传，且就是落盘的那两份（按导出顺序：像素画、拼豆图纸）。
        let images: Vec<Vec<u8>> = result
            .content
            .iter()
            .filter_map(|block| block.as_image())
            .map(|image| STANDARD.decode(&image.data).unwrap())
            .collect();
        assert_eq!(
            images,
            vec![
                fs::read(dir.path().join("kit.png")).unwrap(),
                fs::read(dir.path().join("kit-pattern.png")).unwrap()
            ]
        );
    }

    /// #81 (T4)：`return_preview` 与 `output` 正交——数据模式下 `pixel` 仍附
    /// 1 张 8 倍像素画预览、`all` 只附本次实际写出的 PNG（`output=bfp` 为
    /// 0 张）、`none` 一张不附。
    #[tokio::test]
    async fn return_preview_counts_stay_independent_of_the_data_modes() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        let mut id = 0;
        for (output, mode, expected) in [
            ("bfp", "pixel", 1),
            ("bfp", "all", 0),
            ("bfp", "none", 0),
            ("all", "pixel", 1),
            ("all", "all", 2),
            ("all", "none", 0),
        ] {
            id += 1;
            let request: SaveImageRequest = serde_json::from_value(serde_json::json!({
                "filename": format!("case-{id}"),
                "output": output,
                "return_preview": mode,
            }))
            .unwrap();
            let result = server.save_image(Parameters(request)).await.unwrap();
            assert_ne!(result.is_error, Some(true), "{output}/{mode}");
            assert_eq!(
                result
                    .content
                    .iter()
                    .filter(|block| block.as_image().is_some())
                    .count(),
                expected,
                "{output}/{mode}: {result:?}"
            );
        }
    }

    /// #81 (T4)：任一派生目标已存在就整次拒绝、一个文件都不写，既有文件原样
    /// 保留——三件套与 `all` 五件套都先全量冲突探测再落盘。
    #[tokio::test]
    async fn save_image_rejects_the_whole_set_when_any_derived_target_exists() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        fs::write(dir.path().join("kit.manifest.json"), b"keep").unwrap();
        let request: SaveImageRequest =
            serde_json::from_str(r#"{"filename":"kit","output":"bfp"}"#).unwrap();
        let result = server.save_image(Parameters(request)).await.unwrap();
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert!(tool_text(&result).contains("已存在"));
        assert_eq!(dir_names(dir.path()), ["kit.manifest.json"]);
        assert_eq!(
            fs::read(dir.path().join("kit.manifest.json")).unwrap(),
            b"keep"
        );

        fs::write(dir.path().join("kit2-pattern.png"), b"keep").unwrap();
        let request: SaveImageRequest =
            serde_json::from_str(r#"{"filename":"kit2","output":"all","return_preview":"none"}"#)
                .unwrap();
        let result = server.save_image(Parameters(request)).await.unwrap();
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert_eq!(
            dir_names(dir.path()),
            ["kit.manifest.json", "kit2-pattern.png"]
        );
        assert_eq!(
            fs::read(dir.path().join("kit2-pattern.png")).unwrap(),
            b"keep"
        );
    }

    /// One `save_image` call with a name, a mode and no attached PNG.
    async fn save_as(server: &PixelDraw, filename: &str, output: &str) -> CallToolResult {
        let request: SaveImageRequest = serde_json::from_value(serde_json::json!({
            "filename": filename,
            "output": output,
            "return_preview": "none",
        }))
        .unwrap();
        server.save_image(Parameters(request)).await.unwrap()
    }

    /// One auto-named `save_image` call (no `filename`) with no attached PNG.
    async fn save_auto(server: &PixelDraw, output: &str) -> CallToolResult {
        let request: SaveImageRequest = serde_json::from_value(serde_json::json!({
            "output": output,
            "return_preview": "none",
        }))
        .unwrap();
        server.save_image(Parameters(request)).await.unwrap()
    }

    /// One writing `draw_batch` of `x y 颜色` triplets, preview off.
    async fn draw_pixels(server: &PixelDraw, pixels: &str) {
        let result = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: pixels.into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
    }

    /// #81 (T4)：`filename` 可省略扩展名，或带与所选 `output` 匹配的扩展名
    /// （大小写不敏感；`output=all` 时 `.bfp` 与 `.png` 都算匹配）；不匹配的
    /// 扩展名清晰拒绝，用户给出的大小写拼写原样保留（`cat.PNG` 仍是
    /// `cat.PNG`，逐字节兼容旧行为）。
    #[tokio::test]
    async fn filename_extensions_match_the_output_and_keep_the_users_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        // 不匹配的扩展名整次拒绝，且报错点名扩展名与所选模式。
        let result = save_as(&server, "bad1.png", "bfp").await;
        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result).to_string();
        assert!(text.contains(".png"), "{text}");
        assert!(text.contains("output=bfp"), "{text}");
        let result = save_as(&server, "bad2.bfp", "pixel").await;
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert!(!dir.path().join("bad1.png").exists());
        assert!(!dir.path().join("bad2.bfp").exists());

        // 匹配的扩展名（大小写不敏感）接受，用户拼写保留在对应文件上。
        let result = save_as(&server, "Case.BFP", "bfp").await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(
            dir_names(dir.path()),
            ["Case.BFP", "Case.bflog.jsonl.zst", "Case.manifest.json"]
        );
        let result = save_as(&server, "Case2.PNG", "pixel").await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert!(dir.path().join("Case2.PNG").exists());
        // output=all 时 .bfp 与 .png 都算匹配。
        for (name, extension) in [("All1", ""), ("All2.bfp", ".bfp"), ("All3.png", ".png")] {
            let result = save_as(&server, name, "all").await;
            assert_ne!(result.is_error, Some(true), "{name}: {result:?}");
            let stem = name.trim_end_matches(extension);
            for suffix in [
                ".bfp",
                ".bflog.jsonl.zst",
                ".manifest.json",
                ".png",
                "-pattern.png",
            ] {
                assert!(
                    dir.path().join(format!("{stem}{suffix}")).exists(),
                    "{stem}{suffix}"
                );
            }
        }
    }

    /// #81 (T4)：全部派生名都过既有白名单 / Windows 设备名 / 200 字节规则，
    /// 含路径注入与尾点；补全后超限的派生名在写盘前就整次拒绝。
    #[tokio::test]
    async fn derived_names_enforce_the_200_byte_cap_device_names_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        // 196 字节主干 + `.bflog.jsonl.zst` = 212 字节，超出 200 字节上限。
        let request: SaveImageRequest = serde_json::from_value(serde_json::json!({
            "filename": "a".repeat(196),
            "output": "bfp",
        }))
        .unwrap();
        let result = server.save_image(Parameters(request)).await.unwrap();
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert!(tool_text(&result).contains("200"));
        for (filename, output) in [
            ("NUL", "bfp"),
            ("con.bfp", "bfp"),
            ("COM1.bfp", "bfp"),
            ("../escape", "bfp"),
            (r"..\escape.bfp", "bfp"),
            ("cat.", "bfp"),
            ("cat..bfp", "pixel"),
            ("-a.bfp", "bfp"),
            ("", "all"),
        ] {
            let request: SaveImageRequest = serde_json::from_value(serde_json::json!({
                "filename": filename,
                "output": output,
            }))
            .unwrap();
            let result = server.save_image(Parameters(request)).await.unwrap();
            assert_eq!(result.is_error, Some(true), "{filename} -> {result:?}");
        }
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            0,
            "被拒绝的 save_image 不留任何文件（含临时文件）"
        );
    }

    /// Unix seconds `timestamp_stem` names from, widened a little so a second
    /// boundary crossing between test and server cannot flake the auto-naming
    /// tests.
    fn auto_name_window() -> Vec<String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        (now - 1..=now + 2)
            .map(|secs| format!("pixeldraw-{secs}"))
            .collect()
    }

    /// #81 (T4)：省略 `filename` 自动命名，重试后缀 `-k` 统一插在最终派生后缀
    /// 之前——`pixeldraw-<ts>-1.bfp` / `.bflog.jsonl.zst` / `.manifest.json` /
    /// `.png` / `-1-pattern.png`，五份共享同一主干名。
    #[tokio::test]
    async fn auto_names_insert_the_retry_suffix_before_every_derived_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        // Block the unsuffixed attempt for every plausible timestamp: one file
        // per attempt is enough, `names_taken` looks at the whole set.
        let mut blocked = Vec::new();
        for stem in auto_name_window() {
            let name = format!("{stem}.bfp");
            fs::write(dir.path().join(&name), b"blocked").unwrap();
            blocked.push(name);
        }
        let result = save_auto(&server, "all").await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let mut written = dir_names(dir.path());
        written.retain(|name| !blocked.contains(name));
        assert_eq!(written.len(), 5, "{written:?}");
        let mut stems = std::collections::BTreeSet::new();
        let mut tails = Vec::new();
        for name in &written {
            let rest = name.strip_prefix("pixeldraw-").unwrap();
            let (digits, tail) = rest.split_once("-1").unwrap();
            assert!(digits.chars().all(|ch| ch.is_ascii_digit()), "{name}");
            stems.insert(digits.to_string());
            tails.push(tail);
        }
        tails.sort_unstable();
        assert_eq!(
            tails,
            [
                "-pattern.png",
                ".bflog.jsonl.zst",
                ".bfp",
                ".manifest.json",
                ".png"
            ]
        );
        assert_eq!(stems.len(), 1, "五份文件共享同一主干名：{written:?}");
    }

    /// #81 (T4)：导出不清空内存日志——导出初稿 → 继续绘制 → 另存，两份日志
    /// 各自完整、互相独立：初稿文件字节不被第二次导出改动，两份都从
    /// `create_canvas` 起完整记录、各自以自己的 `finalize` 收尾。
    #[tokio::test]
    async fn two_trio_exports_keep_both_session_logs_complete_and_independent() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        draw_pixels(&server, "1 1 明黄").await;
        let result = save_as(&server, "draft", "bfp").await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let draft_zst = fs::read(dir.path().join("draft.bflog.jsonl.zst")).unwrap();

        draw_pixels(&server, "0 1 纯黑").await;
        let result = save_as(&server, "final", "bfp").await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        // 第一次导出的文件原样保留。
        assert_eq!(
            fs::read(dir.path().join("draft.bflog.jsonl.zst")).unwrap(),
            draft_zst
        );

        let draft = zstd::decode_all(&draft_zst[..]).unwrap();
        let final_log =
            zstd::decode_all(&fs::read(dir.path().join("final.bflog.jsonl.zst")).unwrap()[..])
                .unwrap();
        let draft_lines: Vec<serde_json::Value> = draft
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        let final_lines: Vec<serde_json::Value> = final_log
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        // 初稿：header + create_canvas + 第一笔 draw_batch + finalize。
        assert_eq!(draft_lines.len(), 4, "{draft_lines:?}");
        assert_eq!(draft_lines[3]["type"], "finalize");
        assert_eq!(draft_lines[3]["effective_ops"], 2);
        // 另存：内存日志未被清空，从建画布起的全部历史 + 第二笔 + 新 finalize。
        assert_eq!(final_lines.len(), 5, "{final_lines:?}");
        assert_eq!(final_lines[4]["type"], "finalize");
        assert_eq!(final_lines[4]["effective_ops"], 3);
        // 共同的历史逐行一致，且两份 finalize 各自锚定自己的导出时刻。
        assert_eq!(draft_lines[..3], final_lines[..3]);
        assert_ne!(
            draft_lines[3]["canvas_sha256"], final_lines[4]["canvas_sha256"],
            "两次导出的画布不同，finalize 各自锚定自己的导出快照"
        );
    }

    /// #81 (T4)：自动命名重试最多 100 个数字后缀；全部被占时整次拒绝、不写
    /// 任何文件。
    #[tokio::test]
    async fn auto_names_give_up_after_the_hundredth_retry_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let server = trio_session(dir.path()).await;
        let mut blocked = 0;
        for stem in auto_name_window() {
            fs::write(dir.path().join(format!("{stem}.bfp")), b"blocked").unwrap();
            blocked += 1;
            for retry in 1..=100 {
                fs::write(dir.path().join(format!("{stem}-{retry}.bfp")), b"blocked").unwrap();
                blocked += 1;
            }
        }
        let result = save_auto(&server, "bfp").await;
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert!(tool_text(&result).contains("已存在"));
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            blocked,
            "放弃重试时不写任何文件"
        );
    }

    /// #43: the canvas lock is a plain `std::sync::Mutex`. Every critical
    /// section is synchronous in-memory canvas work plus a frame snapshot, so
    /// the lock needs no async mutex semantics and cannot be held across an
    /// `.await` — this compiles that fact into the type.
    #[test]
    fn the_canvas_lock_is_a_plain_std_mutex() {
        fn assert_std_sync_mutex(_: &Mutex<Option<Canvas>>) {}
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        assert_std_sync_mutex(&server.canvas);
    }

    /// #43 / #202: heavy PNG encoding, export-name preflighting and disk writes
    /// run only inside the blocking seam. Pinned as a structural fact over this
    /// file: in the production code (everything above `#[cfg(test)]`) each heavy
    /// operation — the 8x preview encode, the bead-pattern sheet encode, the
    /// grid-preview encode, the export-name preflight and the
    /// export write phase — has exactly one call site, spelled as the body of a
    /// `spawn_blocking` closure, and no async canvas mutex remains. A canvas
    /// critical section therefore cannot reach encoding, preflighting or
    /// writing.
    #[test]
    fn heavy_encoding_and_writes_live_only_in_the_blocking_seam() {
        let source = include_str!("server.rs");
        let production = source.split("#[cfg(test)]").next().unwrap();
        assert!(
            !production.contains("tokio::sync::Mutex"),
            "an async canvas mutex returned"
        );
        for heavy in [
            "encode_png_8x(",
            "pattern::encode_png(",
            "pattern::encode_grid_preview(",
            "plan_exports(",
            "persist_exports(",
            // #81 (T4): the data trio is heavy work of its own.
            "encode_bfp(",
            "export_jsonl(",
            "zstd::encode_all(",
            "serde_json::to_vec_pretty(",
        ] {
            assert_eq!(
                production.matches(heavy).count(),
                1,
                "{heavy} must have exactly one call site"
            );
        }
        for seam in [
            "spawn_blocking(move || frame.encode_png_8x())",
            "spawn_blocking(move || pattern::encode_png(&frame))",
            "spawn_blocking(move || pattern::encode_grid_preview(&frame, bounds))",
            "spawn_blocking(move || plan_exports(&output_dir, &base, &roles, autogenerated))",
            // #81 (T4): the payload builder is name-driven, so the seam spells it.
            "spawn_blocking(move || persist_exports(&output_dir, &plan, &build))",
            "spawn_blocking(move || build_data_trio(frame, log, counts))",
        ] {
            assert!(
                production.contains(seam),
                "{seam} missing — heavy work escaped the blocking seam"
            );
        }
    }

    /// #43: the canvas lock is free while a preview encodes. On a
    /// current-thread runtime `tokio::join!` polls the drawing tool first, so
    /// the second branch runs strictly after the draw painted and snapshotted
    /// its frame while the preview is still being encoded on the blocking
    /// thread: `try_lock` must succeed, and `save_image` then exports exactly
    /// the picture the draw returned. The interleaving is the poll order of
    /// `join!` — no sleeps and no timing assumptions.
    #[tokio::test(flavor = "current_thread")]
    async fn drawing_releases_the_canvas_lock_while_the_preview_encodes() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let (drawn, saved) = tokio::join!(
            server.draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Line(DrawLineRequest {
                    x0: 0,
                    y0: 0,
                    x1: 2,
                    y1: 0,
                    color: "纯黑".into(),
                    brush: Some(1),
                })],
            })),
            async {
                // Strictly after the draw's first poll: the paint and the frame
                // snapshot are done and the preview encodes off-thread, so the
                // canvas lock must already be free again.
                assert!(
                    server.canvas.try_lock().is_ok(),
                    "the canvas lock is held while a preview encodes"
                );
                server
                    .save_image(Parameters(SaveImageRequest {
                        filename: Some("after-line".into()),
                        output: ExportOutput::Pixel,
                        return_preview: None,
                    }))
                    .await
            }
        );
        let drawn = drawn.unwrap();
        let saved = saved.unwrap();
        let drawn_png = response_png(&drawn);
        assert_ne!(saved.is_error, Some(true));
        // The export snapshotted after the draw painted, so the landed pixel
        // file is byte-for-byte the preview the draw returned.
        assert_eq!(
            fs::read(dir.path().join("after-line.png")).unwrap(),
            drawn_png
        );
    }

    /// #50 / #58 (T3): `draw_batch`'s `preview: "grid"` attaches a PNG laid out
    /// as a labeled grid — 1px grid lines on every cell boundary and 0-based
    /// coordinate labels outside the grid — and that grid PNG encodes after
    /// the canvas lock is released: on a current-thread runtime `join!` polls
    /// the drawing tool first, so the second branch runs while the grid
    /// preview is still encoding on the blocking thread and `try_lock` must
    /// succeed. The ordinary drawing preview and the `save_image` exports stay
    /// the grid-free 8x render and pattern sheet.
    #[tokio::test(flavor = "current_thread")]
    async fn draw_batch_grid_preview_draws_a_labeled_grid_outside_the_canvas_lock() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        let bead = DrawOp::Pixels(DrawPixelsRequest {
            pixels: "0 0 纯黑".into(),
            brush: None,
        });
        server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![bead.clone()],
            }))
            .await
            .unwrap();
        let frame = {
            let guard = server.canvas.lock().unwrap();
            guard.as_ref().unwrap().frame()
        };
        let black = palette::mard_221().resolve_color("纯黑").unwrap().rgb;
        let white = palette::mard_221().white_rgb();

        // The grid PNG encodes with the canvas lock already released.
        let (grid, _probe) = tokio::join!(
            server.draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::Grid),
                ops: vec![bead.clone()],
            })),
            async {
                assert!(
                    server.canvas.try_lock().is_ok(),
                    "the canvas lock is held while a grid preview encodes"
                );
            }
        );
        let grid = grid.unwrap();
        assert_ne!(grid.is_error, Some(true), "{grid:?}");
        let image = image::load_from_memory(&response_png(&grid))
            .unwrap()
            .to_rgb8();
        // Two 16px cells plus three 1px lines, with the label margins around
        // the grid: 28px on the left for row numbers, 20px on top for columns.
        assert_eq!((image.width(), image.height()), (63, 55));
        let grid_line = image.get_pixel(28, 20).0;
        assert_eq!(grid_line, [0x80, 0x80, 0x80], "grid corner line");
        for y in 20..55 {
            assert_eq!(image.get_pixel(45, y).0, grid_line, "vertical line");
        }
        for x in 28..63 {
            assert_eq!(image.get_pixel(x, 37).0, grid_line, "horizontal line");
        }
        assert_eq!(image.get_pixel(37, 29).0, black, "bead cell fill");
        assert_eq!(image.get_pixel(54, 46).0, white, "H2 cell fill");
        fn inked(image: &image::RgbImage, x0: u32, y0: u32, x1: u32, y1: u32) -> bool {
            (y0..y1).any(|y| {
                (x0..x1).any(|x| {
                    let pixel = image.get_pixel(x, y).0;
                    u32::from(pixel[0]) + u32::from(pixel[1]) + u32::from(pixel[2]) < 480
                })
            })
        }
        assert!(
            inked(&image, 0, 0, 63, 20),
            "no column coordinates above the grid"
        );
        assert!(
            inked(&image, 0, 0, 28, 55),
            "no row coordinates left of the grid"
        );

        // The grid never leaks into the drawing preview or the exports.
        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![bead],
            }))
            .await
            .unwrap();
        let preview = response_png(&drawn);
        assert_eq!(preview, frame.encode_png_8x().unwrap());
        assert_eq!(
            image::load_from_memory(&preview)
                .unwrap()
                .to_rgb8()
                .dimensions(),
            (16, 16)
        );
        let saved = server
            .save_image(Parameters(SaveImageRequest {
                filename: Some("grid-free".into()),
                output: ExportOutput::Both,
                return_preview: None,
            }))
            .await
            .unwrap();
        assert_ne!(saved.is_error, Some(true), "{saved:?}");
        assert_eq!(
            fs::read(dir.path().join("grid-free.png")).unwrap(),
            frame.encode_png_8x().unwrap()
        );
        assert_eq!(
            fs::read(dir.path().join("grid-free-pattern.png")).unwrap(),
            crate::pattern::encode_png(&frame).unwrap()
        );
    }

    /// #43: the canvas lock is equally free while `save_image` encodes and
    /// writes. `join!` polls the export first (frame snapshot, name preflight,
    /// then the blocking encode and write), so the second branch runs while
    /// that export is still in flight: the drawing tool gets the canvas lock
    /// immediately and the landed files are exactly the pre-draw frame.
    #[tokio::test(flavor = "current_thread")]
    async fn saving_releases_the_canvas_lock_while_encoding_and_writing() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: None,
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        let before = {
            let guard = server.canvas.lock().unwrap();
            guard.as_ref().unwrap().frame()
        };
        let (saved, drawn) = tokio::join!(
            server.save_image(Parameters(SaveImageRequest {
                filename: Some("pair".into()),
                output: ExportOutput::Both,
                return_preview: None,
            })),
            async {
                assert!(
                    server.canvas.try_lock().is_ok(),
                    "the canvas lock is held while an export encodes or writes"
                );
                server
                    .draw_batch(Parameters(DrawBatchRequest {
                        sprites: None,
                        preview: None,
                        ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                            pixels: "3 3 正红".into(),
                            brush: None,
                        })],
                    }))
                    .await
            }
        );
        let saved = saved.unwrap();
        let drawn = drawn.unwrap();
        assert_ne!(saved.is_error, Some(true));
        // The export snapshotted before the second branch painted: the landed
        // pair is exactly the pre-draw frame, while the draw's preview shows
        // the added bead.
        assert_eq!(
            fs::read(dir.path().join("pair.png")).unwrap(),
            before.encode_png_8x().unwrap()
        );
        assert_eq!(
            fs::read(dir.path().join("pair-pattern.png")).unwrap(),
            crate::pattern::encode_png(&before).unwrap()
        );
        assert_ne!(response_png(&drawn), before.encode_png_8x().unwrap());
    }

    /// #70 (T7): a `symmetry` step's sub-operation errors join the aggregated
    /// batch answer in the nested wording — `第 n 步（symmetry）：子操作第 k 步
    /// （op）：原因`, one line per bad child at every nesting level, unknown
    /// colors carrying their candidates — and the batch stays atomic with its
    /// history untouched. Twelve bad children still stop at the ten reported
    /// lines and name the total.
    #[tokio::test]
    async fn symmetry_steps_aggregate_child_errors_in_the_nested_wording() {
        fn pixels(text: &str) -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels: text.into(),
                brush: None,
            })
        }
        fn symmetry(axis: &str, children: Vec<DrawOp>) -> DrawOp {
            DrawOp::Symmetry(SymmetryRequest {
                axis: axis.into(),
                center_x: None,
                center_y: None,
                ops: children,
            })
        }

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let blank = server.canvas.lock().unwrap().as_ref().unwrap().codes();
        let undo = server.canvas.lock().unwrap().as_ref().unwrap().undo_len();

        let rejected = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![
                    symmetry(
                        "x",
                        vec![
                            pixels("0 0 纯黑"),
                            DrawOp::Rect(DrawRectRequest {
                                x0: 0,
                                y0: 0,
                                x1: 1,
                                y1: 1,
                                color: "彩虹".into(),
                                fill: true,
                                brush: None,
                            }),
                            DrawOp::Line(DrawLineRequest {
                                x0: 0,
                                y0: 0,
                                x1: 1,
                                y1: 0,
                                color: "纯黑".into(),
                                brush: Some(3),
                            }),
                        ],
                    ),
                    DrawOp::Line(DrawLineRequest {
                        x0: 400,
                        y0: 0,
                        x1: 1,
                        y1: 0,
                        color: "纯黑".into(),
                        brush: None,
                    }),
                    symmetry("y", vec![symmetry("x", vec![pixels("0 400 F2")])]),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        let assert_line = |text: &str, step: usize, op: &str, reason: &str| {
            let line = format!("- 第 {step} 步（{op}）：");
            let at = text
                .find(&line)
                .unwrap_or_else(|| panic!("{line} missing from {text}"));
            assert!(text[at..].contains(reason), "{reason} missing from {text}");
        };
        let text = tool_text(&rejected);
        assert_line(text, 1, "symmetry", "子操作第 2 步（rect）：未知颜色");
        assert_line(text, 1, "symmetry", "最接近的候选");
        assert_line(text, 1, "symmetry", "子操作第 3 步（line）：笔刷大小无效");
        assert_line(text, 2, "line", "坐标超出允许范围");
        assert_line(
            text,
            3,
            "symmetry",
            "子操作第 1 步（symmetry）：子操作第 1 步（pixels）：无效的 Y 坐标「400」",
        );
        assert!(
            text.starts_with("批量预校验未通过，整批已拒绝，画布与 undo 历史不变："),
            "{text}"
        );

        // The rejected batch rolled back completely: same picture, same
        // history.
        {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            assert_eq!(canvas.codes(), blank);
            assert_eq!(canvas.undo_len(), undo);
        }

        // Twelve bad children report the first ten lines and name the total.
        let flooded = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![symmetry(
                    "x",
                    (0..12)
                        .map(|_| {
                            DrawOp::Rect(DrawRectRequest {
                                x0: 0,
                                y0: 0,
                                x1: 0,
                                y1: 0,
                                color: "彩虹".into(),
                                fill: true,
                                brush: None,
                            })
                        })
                        .collect(),
                )],
            }))
            .await
            .unwrap();
        assert_eq!(flooded.is_error, Some(true));
        let text = tool_text(&flooded);
        assert_line(text, 1, "symmetry", "子操作第 10 步（rect）");
        assert!(!text.contains("子操作第 11 步"), "{text}");
        assert!(
            text.contains("（共 12 条错误，仅显示前 10 条。）"),
            "{text}"
        );
    }

    /// #70 (T7): fully clipped `symmetry` children warn in the nested wording
    /// while the scope itself stays the stamped family — a scope that ends up
    /// writing nothing carries its own 1-based warning and records no undo
    /// step, and a successful symmetric batch is still exactly one undo step
    /// that restores the whole picture.
    #[tokio::test]
    async fn symmetry_children_warn_when_clipped_and_the_scope_undoes_as_one() {
        fn pixels(text: &str) -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels: text.into(),
                brush: None,
            })
        }
        fn symmetry(axis: &str, children: Vec<DrawOp>) -> DrawOp {
            DrawOp::Symmetry(SymmetryRequest {
                axis: axis.into(),
                center_x: None,
                center_y: None,
                ops: children,
            })
        }
        fn grid(x: i32, y: i32) -> DrawOp {
            DrawOp::Grid(GridRequest {
                x,
                y,
                legend: std::collections::BTreeMap::from([("a".to_string(), "纯黑".to_string())]),
                rows: vec![String::from("a")],
                scale: None,
                flip_x: false,
                flip_y: false,
            })
        }

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;

        // Child 1 clips away entirely and warns; child 2 writes one bead (and
        // its mirror), so the scope itself stays quiet.
        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![symmetry("x", vec![grid(10, 10), pixels("0 0 纯黑")])],
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true), "{drawn:?}");
        let text = tool_text(&drawn).to_string();
        assert!(
            text.contains(
                "- 第 1 步（symmetry）：子操作第 1 步（grid）参数合法，但裁剪后没有格子落入画布，该子操作未写入任何格子。"
            ),
            "{text}"
        );
        assert!(!text.contains("第 1 步（symmetry）参数合法"), "{text}");

        // A scope whose only child clips away warns as a whole step too and
        // records no undo step — zero writes stay zero steps.
        let undo = server.canvas.lock().unwrap().as_ref().unwrap().undo_len();
        let empty = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![symmetry("x", vec![pixels("20 20 纯黑")])],
            }))
            .await
            .unwrap();
        assert_ne!(empty.is_error, Some(true), "{empty:?}");
        let text = tool_text(&empty).to_string();
        assert!(
            text.contains(
                "- 第 1 步（symmetry）：子操作第 1 步（pixels）参数合法，但裁剪后没有格子落入画布，该子操作未写入任何格子。"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "- 第 1 步（symmetry）参数合法，但裁剪后没有格子落入画布，本步未写入任何格子。"
            ),
            "{text}"
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo
        );

        // One successful batch with a `symmetry` step is exactly one undo step
        // that restores the whole picture.
        let before = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .codes()
            .to_vec();
        let undo_before = server.canvas.lock().unwrap().as_ref().unwrap().undo_len();
        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![symmetry("x", vec![pixels("1 1 正红")]), pixels("0 0 纯黑")],
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true), "{drawn:?}");
        {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            let codes = canvas.codes();
            assert_eq!(canvas.undo_len(), undo_before + 1);
            // Hand-derived 4×4 rows at cx2 = 3: (1, 1) → index 5 and its
            // mirror (2, 1) → index 6.
            assert_eq!(codes[5], Some("F2"));
            assert_eq!(codes[6], Some("F2"));
            assert_eq!(codes[0], Some("H7"));
        }
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        assert_ne!(undone.is_error, Some(true), "{undone:?}");
        let guard = server.canvas.lock().unwrap();
        assert_eq!(guard.as_ref().unwrap().codes(), before);
    }

    /// #54 review: a `symmetry` scope is not a clipping warning just because it
    /// ends up writing zero cells. Zero-change children inside the canvas, an
    /// all-`.` grid/sprite and an empty `pixels` payload stay quiet; a scope
    /// with a genuinely clipped child still warns when nothing else wrote.
    #[tokio::test]
    async fn symmetry_zero_change_children_stay_quiet_but_a_clipped_child_warns() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let undo_before = server.canvas.lock().unwrap().as_ref().unwrap().undo_len();

        let quiet_children = vec![
            DrawOp::Outline(OutlineRequest {
                color: "纯黑".into(),
                connectivity: None,
                background: None,
                x0: None,
                y0: None,
                x1: None,
                y1: None,
            }),
            DrawOp::FloodFill(FloodFillRequest {
                x: 0,
                y: 0,
                color: "H2".into(),
            }),
            DrawOp::ReplaceColor(ReplaceColorRequest {
                from: Some("正红".into()),
                to: Some("纯黑".into()),
                map: None,
                x0: None,
                y0: None,
                x1: None,
                y1: None,
            }),
            DrawOp::Mirror(MirrorRequest {
                x0: Some(0),
                y0: Some(0),
                x1: Some(0),
                y1: Some(3),
                axis: "horizontal".into(),
                center: Some(0.0),
                skip_empty: Some(false),
            }),
            DrawOp::CopyRegion(RegionRequest {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 3,
                dx: Some(0),
                dy: Some(0),
                tx: None,
                ty: None,
                skip_empty: false,
            }),
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::new(),
                rows: vec![String::from("..")],
                scale: None,
                flip_x: false,
                flip_y: false,
            }),
            DrawOp::Sprite(SpriteRequest {
                name: "dots".into(),
                x: 0,
                y: 0,
                scale: None,
                rotate: None,
                flip_x: false,
                flip_y: false,
                legend: BTreeMap::new(),
            }),
            DrawOp::Pixels(DrawPixelsRequest {
                pixels: String::new(),
                brush: None,
            }),
        ];
        let quiet = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: Some(BTreeMap::from([(
                    "dots".to_string(),
                    SpriteDef {
                        legend: BTreeMap::new(),
                        rows: vec![String::from("..")],
                    },
                )])),
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Symmetry(SymmetryRequest {
                    axis: "x".into(),
                    center_x: None,
                    center_y: None,
                    ops: quiet_children,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(quiet.is_error, Some(true), "{quiet:?}");
        let text = tool_text(&quiet);
        assert!(!text.contains("非阻塞警告"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo_before
        );

        let clipped = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Symmetry(SymmetryRequest {
                    axis: "x".into(),
                    center_x: None,
                    center_y: None,
                    ops: vec![
                        DrawOp::FloodFill(FloodFillRequest {
                            x: 0,
                            y: 0,
                            color: "H2".into(),
                        }),
                        DrawOp::Pixels(DrawPixelsRequest {
                            pixels: "20 20 纯黑".into(),
                            brush: None,
                        }),
                    ],
                })],
            }))
            .await
            .unwrap();
        assert_ne!(clipped.is_error, Some(true), "{clipped:?}");
        let text = tool_text(&clipped);
        assert!(
            text.contains(
                "- 第 1 步（symmetry）：子操作第 2 步（pixels）参数合法，但裁剪后没有格子落入画布，该子操作未写入任何格子。"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "- 第 1 步（symmetry）参数合法，但裁剪后没有格子落入画布，本步未写入任何格子。"
            ),
            "{text}"
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo_before
        );
    }

    /// #54 review: a filled collinear polygon inside the canvas has an empty
    /// fill set before clipping, so it is a legal zero-change step. Only a fill
    /// that existed unclipped but missed the canvas — or a degenerate empty
    /// fill whose bounding box lies wholly outside — carries the warning.
    #[tokio::test]
    async fn polygon_fill_zero_area_inside_is_quiet_but_clipped_fill_warns() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let undo_before = server.canvas.lock().unwrap().as_ref().unwrap().undo_len();

        let quiet = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Polygon(PolygonRequest {
                    points: vec![[0, 0], [1, 0], [2, 0]],
                    color: "纯黑".into(),
                    fill: true,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(quiet.is_error, Some(true), "{quiet:?}");
        let text = tool_text(&quiet);
        assert!(!text.contains("非阻塞警告"), "{text}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo_before
        );

        // A nondegenerate fill wholly outside the canvas was clipped away.
        let clipped = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Polygon(PolygonRequest {
                    points: vec![[10, 10], [12, 10], [10, 12]],
                    color: "纯黑".into(),
                    fill: true,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(clipped.is_error, Some(true), "{clipped:?}");
        let text = tool_text(&clipped);
        assert!(
            text.contains(
                "- 第 1 步（polygon）参数合法，但裁剪后没有格子落入画布，本步未写入任何格子。"
            ),
            "{text}"
        );

        // An empty (collinear) fill whose whole bounding box is outside is
        // still a clipped-away step.
        let outside_line = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Polygon(PolygonRequest {
                    points: vec![[10, 10], [11, 10], [12, 10]],
                    color: "纯黑".into(),
                    fill: true,
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(outside_line.is_error, Some(true), "{outside_line:?}");
        let text = tool_text(&outside_line);
        assert!(
            text.contains(
                "- 第 1 步（polygon）参数合法，但裁剪后没有格子落入画布，本步未写入任何格子。"
            ),
            "{text}"
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo_before
        );
    }

    /// #70 (T7): the structural `symmetry` rules run in the pre-execution pass
    /// on both entry points — nesting deeper than `MAX_SYMMETRY_DEPTH` and a
    /// batch whose expanded step count crosses `MAX_BATCH_OPS` reject before a
    /// single step runs (the children count toward the shared cap), while an
    /// empty `symmetry.ops` is an ordinary aggregated step error.
    #[tokio::test]
    async fn symmetry_structure_and_expanded_caps_reject_on_both_entry_points() {
        fn pixels() -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels: "0 0 纯黑".into(),
                brush: None,
            })
        }
        fn symmetry(axis: &str, children: Vec<DrawOp>) -> DrawOp {
            DrawOp::Symmetry(SymmetryRequest {
                axis: axis.into(),
                center_x: None,
                center_y: None,
                ops: children,
            })
        }

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;

        // Three levels of nesting: rejected before anything runs.
        let deep = vec![symmetry(
            "x",
            vec![symmetry("y", vec![symmetry("both", vec![pixels()])])],
        )];
        let over_batch = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: deep.clone(),
            }))
            .await
            .unwrap();
        assert_eq!(over_batch.is_error, Some(true));
        let text = tool_text(&over_batch);
        assert!(text.contains("symmetry 嵌套过深"), "{text}");
        assert!(text.contains("第 3 层"), "{text}");
        let over_create = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                sprites: None,
                ops: Some(deep),
                preview: Some(PreviewMode::None),
                width: 8,
                height: 8,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        assert_eq!(over_create.is_error, Some(true));
        assert!(tool_text(&over_create).contains("symmetry 嵌套过深"));

        // 1 top-level scope + 1024 children = 1025 expanded steps: rejected
        // naming the expanded count; 1023 children fit the shared cap exactly.
        let over = vec![symmetry("x", (0..1024).map(|_| pixels()).collect())];
        let rejected = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: over,
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        assert!(
            tool_text(&rejected).contains("批量操作不能超过 1024 步，当前 1025 步。"),
            "{}",
            tool_text(&rejected)
        );
        let fits = vec![symmetry("x", (0..1023).map(|_| pixels()).collect())];
        let accepted = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: fits,
            }))
            .await
            .unwrap();
        assert_ne!(accepted.is_error, Some(true), "{accepted:?}");
        assert!(
            tool_text(&accepted).contains("批量已执行 1024 步"),
            "{}",
            tool_text(&accepted)
        );

        // An empty sub-operation list is an ordinary aggregated step error.
        let empty = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![symmetry("x", vec![])],
            }))
            .await
            .unwrap();
        assert_eq!(empty.is_error, Some(true));
        assert!(
            tool_text(&empty).contains("- 第 1 步（symmetry）：symmetry 的 ops 不能为空"),
            "{}",
            tool_text(&empty)
        );
    }

    /// 观察缝：当前会话日志的完整导出快照 —— 与 T4 `save_image` 的 `.bflog`
    /// 导出走同一 API（正文 + 追加的 `finalize` 行）。`finalize` 输入是占位值，
    /// 观察正文才是这些测试的目的。
    fn session_jsonl(server: &PixelDraw) -> String {
        let (_canvas, log) = server.lock_session();
        let log = log.as_ref().expect("尚未创建图纸");
        let export = log
            .export_jsonl(FinalizeInput {
                exported_ts_ms: 1_767_000_001_000,
                canvas_sha256: "canvas".into(),
                bfp_sha256: "bfp".into(),
                width: 0,
                height: 0,
                used_colors: 0,
                total_beads: 0,
                counts: Vec::new(),
            })
            .unwrap();
        String::from_utf8(export.jsonl).unwrap()
    }

    /// 同一份快照逐行解析成日志行类型（与 T82 `verify-log` 的读取路径一致）。
    fn session_lines(server: &PixelDraw) -> Vec<LogLine> {
        session_jsonl(server)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// #80 (T3)：成功的 `create_canvas` 开一份新日志 —— `header` 行锁定
    /// `session_id` / 版本 / `git_commit` / `palette_packs` 四元组 /
    /// `created_at_utc`，`context` 只在传入时出现、不多出别的字段；`seq=1` 的
    /// `op` 行记录尺寸、初始铺色与初始 `ops`（中文颜色名归一为规范化色号）、
    /// `changed_cells`（初始铺色 W×H + 初始 ops 写入数）与 `after_sha256`
    /// （字面向量：2×2 全 H2 再画左上角 F2）。
    #[tokio::test]
    async fn create_canvas_records_the_session_header_and_first_op_line() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: Some(BTreeMap::from([
                    ("model".to_string(), json!("m1")),
                    ("note".to_string(), json!("初稿")),
                    ("seed".to_string(), json!(7)),
                    ("draft".to_string(), json!(true)),
                    ("tags".to_string(), json!(["猫", "像素"])),
                ])),
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 正红".into(),
                    brush: None,
                })]),
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true), "{}", tool_text(&created));

        let text = session_jsonl(&server);
        let lines = session_lines(&server);
        assert_eq!(lines.len(), 3, "{text}"); // header + op + finalize
        let LogLine::Header(header) = &lines[0] else {
            panic!("首行必须是 header：{text}");
        };
        assert_eq!(header.schema_version, 1);
        let mut id_parts = header.session_id.split('-');
        assert!(
            id_parts.next().unwrap_or_default().parse::<u64>().is_ok()
                && id_parts.next().is_some()
                && id_parts.next().is_some()
                && id_parts.next().is_none(),
            "session_id 形如 <unix 毫秒>-<进程号>-<计数>：{}",
            header.session_id
        );
        assert_eq!(header.pixeldraw_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(header.git_commit, env!("PIXELDRAW_GIT_COMMIT"));
        assert_eq!(
            header.palette_packs,
            vec![PalettePackLine {
                pack_id: 1,
                name: "mard-221".into(),
                version: "1.0.0".into(),
                sha256: "a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a".into(),
            }]
        );
        assert_eq!(header.created_at_utc.len(), 20, "{}", header.created_at_utc);
        assert!(
            header.created_at_utc.ends_with('Z'),
            "{}",
            header.created_at_utc
        );
        // #83：`context` 的值可以是任意 JSON —— 字符串、数字、布尔、数组原样
        // 落进 header 并原样读回（键按字典序）。
        assert_eq!(
            header.context,
            Some(BTreeMap::from([
                ("model".to_string(), json!("m1")),
                ("note".to_string(), json!("初稿")),
                ("seed".to_string(), json!(7)),
                ("draft".to_string(), json!(true)),
                ("tags".to_string(), json!(["猫", "像素"])),
            ]))
        );
        assert!(
            text.contains("\"context\":{\"draft\":true,\"model\":\"m1\",\"note\":\"初稿\",\"seed\":7,\"tags\":[\"猫\",\"像素\"]}"),
            "context 必须原样写进 header：{text}"
        );

        let LogLine::Op(op) = &lines[1] else {
            panic!("第二行必须是 op：{text}");
        };
        assert_eq!(op.seq, 1);
        assert_eq!(op.tool, LogTool::CreateCanvas);
        assert_eq!(op.changed_cells, 5); // 2×2 初始铺色 4 格 + 初始 ops 1 格
        assert_eq!(
            op.after_sha256,
            "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30"
        );
        assert!(op.ts_ms > 0);
        assert_eq!(
            serde_json::to_value(&op.args).unwrap(),
            json!({
                "width": 2, "height": 2, "background": "white",
                "ops": [{"type": "pixels", "pixels": "0 0 F2"}]
            })
        );

        // 不传 `context`：header 一个字段都不多。
        let plain = PixelDraw::new(dir.path().to_path_buf());
        plain
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 1,
                height: 1,
                palette: Some("221".into()),
                background: Background::Empty,
                background_color: None,
                ops: None,
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        let text = session_jsonl(&plain);
        assert!(!text.contains("\"context\""), "{text}");
        let lines = session_lines(&plain);
        assert_eq!(lines.len(), 3, "{text}"); // header + op + finalize
        let LogLine::Op(op) = &lines[1] else {
            panic!("第二行必须是 op：{text}");
        };
        assert_eq!(op.changed_cells, 1); // 1×1 初始铺色
        assert_eq!(
            serde_json::to_value(&op.args).unwrap(),
            json!({"width": 1, "height": 1, "background": "empty"})
        );
    }

    /// 同一份快照里的 `op` 行（header / finalize 之外）。
    fn session_ops(server: &PixelDraw) -> Vec<OpLine> {
        session_lines(server)
            .into_iter()
            .filter_map(|line| match line {
                LogLine::Op(op) => Some(op),
                _ => None,
            })
            .collect()
    }

    /// #80 (T3)：有效 `draw_batch` 记一行 `op`，`changed_cells` 与成功文案「共
    /// 绘制 N 个格」同口径；报错、整批预校验拒绝与 0 写入调用一行都不写（与
    /// 记 undo 步同一判定），画布与日志保持一致。
    #[tokio::test]
    async fn draw_batch_records_one_op_line_only_when_it_writes() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        assert_eq!(session_ops(&server).len(), 1); // create_canvas 的 seq=1

        let drawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 正红".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true), "{}", tool_text(&drawn));
        assert!(
            tool_text(&drawn).contains("共绘制 1 个格"),
            "{}",
            tool_text(&drawn)
        );
        let ops = session_ops(&server);
        assert_eq!(ops.len(), 2);
        let op = &ops[1];
        assert_eq!(op.seq, 2);
        assert_eq!(op.tool, LogTool::DrawBatch);
        assert_eq!(op.changed_cells, 1, "与「共绘制 1 个格」同口径");
        assert!(
            op.after_sha256.chars().all(|c| c.is_ascii_hexdigit()) && op.after_sha256.len() == 64,
            "{}",
            op.after_sha256
        );
        assert_eq!(
            serde_json::to_value(&op.args).unwrap(),
            json!({"ops": [{"type": "pixels", "pixels": "0 0 F2"}]})
        );

        // 颜色非法：整批拒绝、一行不写。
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
        assert_eq!(session_ops(&server).len(), 2);

        // 预校验拒绝：同样一行不写。
        let rejected = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![],
            }))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true), "{}", tool_text(&rejected));
        assert_eq!(session_ops(&server).len(), 2);

        // 0 写入（恒等换色）：调用成功但一行不写，undo 也不记步。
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
        assert_eq!(session_ops(&server).len(), 2);
    }

    /// #80 (T3)：`undo` 各记一行 `op` —— `args.steps` 是实际生效的撤回步数
    /// （与成功文案「已撤回 N 步」同口径），`changed_cells` 是撤回前后逐格值
    /// 差异，`after_sha256` 回到撤回目标状态（与更早的行相等）；被撤回的绘制
    /// 行保留在日志里，没有可撤回步骤的 `undo` 报错且一行不写。
    #[tokio::test]
    async fn undo_lines_record_effective_steps_and_keep_undone_draws() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: None,
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        for color in ["正红", "纯黑"] {
            let drawn = server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: Some(PreviewMode::None),
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                        pixels: format!("0 0 {color}"),
                        brush: None,
                    })],
                }))
                .await
                .unwrap();
            assert_ne!(drawn.is_error, Some(true));
        }

        // 一次撤 5 步：可撤回只有 2 步，全部撤回、按 2 记录。
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(5) }))
            .await
            .unwrap();
        assert_ne!(undone.is_error, Some(true), "{}", tool_text(&undone));
        assert!(
            tool_text(&undone).contains("已撤回 2 步"),
            "{}",
            tool_text(&undone)
        );

        let ops = session_ops(&server);
        assert_eq!(ops.len(), 4, "{ops:?}"); // create + 2 draws + undo
        assert_eq!(
            ops[1].after_sha256,
            "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30"
        );
        assert_eq!(
            ops[2].after_sha256,
            "f256a242593665346a95de9db9aa78bf8d7b4d5d817e28b42ba65cdc2298a932"
        );
        let undo_line = &ops[3];
        assert_eq!(undo_line.seq, 4);
        assert_eq!(undo_line.tool, LogTool::Undo);
        assert_eq!(
            serde_json::to_value(&undo_line.args).unwrap(),
            json!({"steps": 2})
        );
        assert_eq!(undo_line.changed_cells, 1); // 只有 (0,0) 一格回到撤回目标状态
        assert_eq!(undo_line.after_sha256, ops[0].after_sha256);
        assert_eq!(
            undo_line.after_sha256,
            "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61"
        );

        // 没有可撤回步骤：报错且一行不写。
        let empty = server.undo(Parameters(UndoRequest { steps: None })).await;
        let empty = empty.unwrap();
        assert_eq!(empty.is_error, Some(true), "{}", tool_text(&empty));
        assert_eq!(session_ops(&server).len(), 4);

        // 再绘制：日志继续增长，前面的历史一行不少。
        let redrawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 正红".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(redrawn.is_error, Some(true));
        let ops = session_ops(&server);
        assert_eq!(ops.len(), 5);
        assert_eq!(ops[4].seq, 5);
        assert_eq!(ops[4].after_sha256, ops[1].after_sha256);
    }

    /// #80 (T3)：覆盖画布重新开日志 —— `session_id` 变化、`seq` 从 1 重新开始；
    /// 失败的 `create_canvas`（背景互斥、初始 ops 非法）不动旧画布与旧日志，
    /// 旧日志的下一行照旧接着增长。
    #[tokio::test]
    async fn overwriting_create_canvas_restarts_the_log_and_a_failed_one_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 正红".into(),
                    brush: None,
                })]),
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        let before = session_jsonl(&server);
        let before_lines = session_lines(&server);

        // 背景互斥：整次失败，旧画布与旧日志一动不动。
        let clash = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::Empty,
                background_color: Some("正红".into()),
                ops: None,
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        assert_eq!(clash.is_error, Some(true), "{}", tool_text(&clash));
        assert_eq!(session_jsonl(&server), before);

        // 初始 ops 非法：同样不污染旧日志。
        let bad_ops = server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 彩虹".into(),
                    brush: None,
                })]),
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        assert_eq!(bad_ops.is_error, Some(true), "{}", tool_text(&bad_ops));
        assert_eq!(session_jsonl(&server), before);

        // 失败之后旧日志照旧继续增长（下一行 seq=3）。
        server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "1 1 明黄".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        let ops = session_ops(&server);
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[2].seq, 3);

        // 覆盖：新 session_id、seq 从 1 重新开始。
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: Some(BTreeMap::from([("note".to_string(), json!("第二稿"))])),
                width: 1,
                height: 1,
                palette: Some("221".into()),
                background: Background::Empty,
                background_color: None,
                ops: None,
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        let after_lines = session_lines(&server);
        assert_eq!(after_lines.len(), 3, "{after_lines:?}"); // header + op + finalize
        let ops = session_ops(&server);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].seq, 1);
        assert_eq!(
            ops[0].after_sha256,
            "4498c62f8b7ee5d8c7d81a6398c97e153e81aba61d136a8c51e891c92c4cecba"
        );
        let (LogLine::Header(old), LogLine::Header(new)) = (&before_lines[0], &after_lines[0])
        else {
            panic!("两份日志的首行都必须是 header");
        };
        assert_ne!(old.session_id, new.session_id, "覆盖后必须换 session_id");
    }

    /// #80 (T3) 验收：长会话 —— `create_canvas` 带初始 ops、32 步 `draw_batch`、
    /// 多次 `undo`、再绘制，夹杂中文颜色名与失败/0 写入调用：日志完整、`seq`
    /// 连续、每行 `after_sha256` 按独立字面向量逐行钉死、`undo` 行与被撤回的
    /// 绘制行同时保留，超过 16 步后日志继续增长无截断。
    #[tokio::test]
    async fn the_long_session_log_stays_complete_and_replayable() {
        // 独立实现（.NET SHA256）按 `canvas_sha256` 公式算出的 2×2 字面向量。
        const H2_ALL: &str = "a3eda87a6107164f014beb55dcd6594631cf844d38350dc3a53c5fea84133a61";
        const F2_AT0: &str = "7cf8f1592767e874a53d1335b056d75b9e6e318205391f5358d7eadcc26e6c30";
        const H7_AT0: &str = "f256a242593665346a95de9db9aa78bf8d7b4d5d817e28b42ba65cdc2298a932";
        const EMPTY_AT0: &str = "dbe0718b5c2f09ae98f874eeae2bdfacfb156aea420c61efd28e4ffdc59f52f6";
        // 第 i 笔（0 基）画完 (0,0) 之后的整图状态。
        let cycle = [H7_AT0, F2_AT0, EMPTY_AT0, H2_ALL];
        let strokes = ["纯黑", "正红", "-", "雪白"];

        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let mut expected: Vec<(LogTool, &str, u64)> = Vec::new();

        server
            .create_canvas(Parameters(CreateCanvasRequest {
                context: None,
                width: 2,
                height: 2,
                palette: Some("221".into()),
                background: Background::White,
                background_color: None,
                ops: Some(vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 正红".into(),
                    brush: None,
                })]),
                sprites: None,
                preview: Some(PreviewMode::None),
            }))
            .await
            .unwrap();
        expected.push((LogTool::CreateCanvas, F2_AT0, 5)); // 4 格初始铺色 + 1 格

        for index in 0..32usize {
            // 夹杂失败调用与 0 写入调用：一行都不该出现在日志里。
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
                _ => {}
            }
            let drawn = server
                .draw_batch(Parameters(DrawBatchRequest {
                    sprites: None,
                    preview: Some(PreviewMode::None),
                    ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                        pixels: format!("0 0 {}", strokes[index % 4]),
                        brush: None,
                    })],
                }))
                .await
                .unwrap();
            assert_ne!(drawn.is_error, Some(true), "第 {} 笔", index + 1);
            assert!(
                tool_text(&drawn).contains("共绘制 1 个格"),
                "{}",
                tool_text(&drawn)
            );
            expected.push((LogTool::DrawBatch, cycle[index % 4], 1));
        }

        // 多次 undo：一次超量（按实际生效步数记录），一次按 16 步上限钳位，
        // 一次无步可撤（报错、不记行）。
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(3) }))
            .await
            .unwrap();
        assert!(
            tool_text(&undone).contains("已撤回 3 步"),
            "{}",
            tool_text(&undone)
        );
        expected.push((LogTool::Undo, H7_AT0, 1)); // 回到第 29 笔之后
        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(20) }))
            .await
            .unwrap();
        assert!(
            tool_text(&undone).contains("已撤回 13 步"),
            "{}",
            tool_text(&undone)
        );
        expected.push((LogTool::Undo, H2_ALL, 1)); // 回到第 16 笔之后
        let empty = server.undo(Parameters(UndoRequest { steps: None })).await;
        assert_eq!(empty.unwrap().is_error, Some(true));

        // 再绘制 + 撤回一步。
        let redrawn = server
            .draw_batch(Parameters(DrawBatchRequest {
                sprites: None,
                preview: Some(PreviewMode::None),
                ops: vec![DrawOp::Pixels(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(redrawn.is_error, Some(true));
        expected.push((LogTool::DrawBatch, H7_AT0, 1));
        let undone = server.undo(Parameters(UndoRequest { steps: None })).await;
        assert_ne!(undone.unwrap().is_error, Some(true));
        expected.push((LogTool::Undo, H2_ALL, 1));

        // 逐行核对：`seq` 连续、工具、`after_sha256` 与 `changed_cells` 全部对
        // 得上独立字面向量；被撤回的绘制行都还在（37 行 ≫ 16 步上限）。
        let ops = session_ops(&server);
        assert_eq!(ops.len(), 37, "{ops:?}");
        assert_eq!(ops.len(), expected.len());
        for (index, (op, (tool, after, changed))) in ops.iter().zip(&expected).enumerate() {
            assert_eq!(op.seq, index as u64 + 1, "seq 必须从 1 连续递增");
            assert_eq!(op.tool, *tool, "第 {} 行", index + 1);
            assert_eq!(op.after_sha256, *after, "第 {} 行", index + 1);
            assert_eq!(op.changed_cells, *changed, "第 {} 行", index + 1);
        }
        // 中文颜色名只允许出现在模板名等调用方文本里：本会话没有任何模板，
        // 整份日志不得出现中文颜色名。
        let text = session_jsonl(&server);
        for name in ["正红", "纯黑", "雪白", "明黄"] {
            assert!(!text.contains(name), "{name} 泄入日志：{text}");
        }
    }
}
