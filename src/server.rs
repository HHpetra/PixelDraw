use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rmcp::ErrorData as McpError;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};

use crate::canvas::{
    BrushSize, Canvas, CanvasError, CanvasFrame, FlipOutcome, InspectOutcome, RegionOutcome,
    ReplaceOutcome,
};
use crate::export::{
    ExportPlan, ExportRole, persist_exports, plan_exports, sanitize_filename, timestamp_filename,
};
use crate::palette::{self, PaletteMode};
use crate::pattern;
use crate::schema::{
    Background, CreateCanvasRequest, DrawBatchRequest, DrawCircleRequest, DrawCurveRequest,
    DrawDiamondRequest, DrawEllipseRequest, DrawLineRequest, DrawMotifRequest, DrawOp,
    DrawPixelsRequest, DrawRectRequest, DrawTriangleRequest, ExportOutput, FillBackgroundRequest,
    FlipRegionRequest, FloodFillRequest, InspectCanvasRequest, ListColorsRequest, MAX_BATCH_OPS,
    MAX_CURVE_POINTS, ParsedPixels, RedoRequest, RegionRequest, ReplaceColorRequest,
    SaveImageRequest, UndoRequest, parse_batch_pixels, parse_pixels,
};

#[derive(Clone)]
pub struct PixelDraw {
    canvas: Arc<Mutex<Option<Canvas>>>,
    output_dir: PathBuf,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl PixelDraw {
    pub fn new(output_dir: PathBuf) -> Self {
        Self {
            canvas: Arc::new(Mutex::new(None)),
            output_dir,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "创建指定尺寸的像素图纸。background 可选 white（默认，H2 白豆）或 empty（空格，不放豆，像素画导出透明，不计豆数）。可选 background_color 为当前色表的中文名或 MARD 色号：整张铺该色豆，并记为当前背景色；省略时与只传 background 相同。background 为 empty 时不能同时传 background_color。之后 fill_background 会把当前背景色改成新颜色。宽和高必须在 1 到 128 之间。(0,0) 为左上角。palette 为色表模式：\"24\"、\"144\" 或 \"221\"，默认 \"221\"。色表在创建时锁定，绘制中途不可更改；要换色表请重新 create_canvas（会覆盖当前图纸）。颜色非法时不创建、不覆盖已有图纸。返回放大 8 倍后的 PNG。",
        annotations(
            title = "新建像素图纸",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_canvas(
        &self,
        Parameters(CreateCanvasRequest {
            width,
            height,
            palette,
            background,
            background_color,
        }): Parameters<CreateCanvasRequest>,
    ) -> Result<CallToolResult, McpError> {
        let mode = match PaletteMode::parse(palette.as_deref()) {
            Ok(mode) => mode,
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
                "background 为 empty 时不能同时指定 background_color。empty 表示不放豆；要设置背景颜色请传入 background_color，并省略 background 或设为 white。",
            )]));
        }
        let canvas = match background_color {
            Some(color) => Canvas::new_with_color(width, height, mode, color),
            None => match background {
                Background::White => Canvas::new(width, height, mode),
                Background::Empty => Canvas::new_empty(width, height, mode),
            },
        };
        let canvas = match canvas {
            Ok(canvas) => canvas,
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    err.to_string(),
                )]));
            }
        };
        let label = canvas.background_label();
        let frame = canvas.frame();
        // The critical section only stores the new canvas; the preview encodes
        // from the snapshot after the lock is gone.
        {
            let mut guard = self.lock_canvas();
            *guard = Some(canvas);
        }
        let png = encode_preview(frame).await?;
        image_result(
            format!(
                "已创建 {width}x{height} 像素图纸，背景为 {label}，已锁定 {} 色模式。直接用 draw_line / draw_rect / draw_triangle / draw_circle / draw_ellipse / draw_diamond / draw_curve / flood_fill / fill_background / replace_color / flip_region / draw_pixels / draw_motif / move_region / copy_region 画出图形；需要查色时再 list_colors（可按 series 过滤色系）。画完可查看返回的预览图，再继续修改和调整；画错可用 undo 撤回、redo 重做；需要精确读回用 inspect_canvas（纯只读，区域读回最多 1024 格）。绘制中途不能切换色表。fill_background 会把当前背景色更新为新的颜色。",
                mode.as_str()
            ),
            png,
        )
    }

    #[tool(
        description = "列出可用颜色（中文名、MARD 色号与 #RRGGBB 色值，每行为「中文名 色号 #RRGGBB」）。已创建图纸时列出该图纸锁定的色表；未创建时可传 palette（\"24\"、\"144\" 或 \"221\"），默认 221。可选 series 只列出一个 MARD 色系，合法值为 A、B、C、D、E、F、G、H、M（忽略首尾空白、大小写不敏感），非法值（如 Z、空串）返回工具错误并列出合法色系。",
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
        let (mode, locked) = {
            let guard = self.lock_canvas();
            match guard.as_ref() {
                Some(canvas) => (canvas.mode(), true),
                None => match PaletteMode::parse(palette.as_deref()) {
                    Ok(mode) => (mode, false),
                    Err(err) => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(err)]));
                    }
                },
            }
        };
        let mut text = match palette::format_list(mode, series.as_deref()) {
            Ok(text) => text,
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(err)]));
            }
        };
        if locked {
            text = format!("当前图纸已锁定以下色表。\n{text}");
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    #[tool(
        description = "只读画布检查：不修改画布格子、背景色与 undo/redo 历史。省略区域时返回画布摘要——宽×高、锁定色表模式、当前背景色标签、可用 undo 与 redo 步数、已用颜色数、总豆子数（空格不计）与按色表顺序排列的 code: count 列表。区域 x0/y0/x1/y1 必须 4 个全给或全省略（部分给出报错），0 基坐标、含端点，反序端点自动归一化，端点越界报错；面积最多 1024 格（32×32），超限报错并提示缩小范围。给定区域时附加带行号与列号对齐的逐格规范化色号矩阵（空格为 -）。可选 grid_preview 为 true 时附加一张带 1px 细网格线与外围 0 基坐标标注的 PNG 预览：给定区域时预览该区域并标注其绝对坐标，省略时预览全图；该预览只供查看，普通绘制预览与 save_image 导出永远不带网格。需要已创建图纸。",
        annotations(
            title = "只读画布检查",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn inspect_canvas(
        &self,
        Parameters(InspectCanvasRequest {
            x0,
            y0,
            x1,
            y1,
            grid_preview,
        }): Parameters<InspectCanvasRequest>,
    ) -> Result<CallToolResult, McpError> {
        // The critical section is a pure read ending in the summary and a frame
        // snapshot; the optional grid preview encodes after the lock is gone.
        let prepared = {
            let guard = self.lock_canvas();
            let Some(canvas) = guard.as_ref() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            match canvas.inspect(x0, y0, x1, y1) {
                Ok(outcome) => Ok((outcome, canvas.frame())),
                Err(err) => Err(err.to_string()),
            }
        };
        match prepared {
            Ok((outcome, frame)) => {
                let text = inspect_message(&outcome);
                if !grid_preview {
                    return Ok(CallToolResult::success(vec![ContentBlock::text(text)]));
                }
                let png = encode_grid_preview(frame, outcome.preview_bounds()).await?;
                Ok(CallToolResult::success(vec![
                    ContentBlock::text(text),
                    ContentBlock::image(STANDARD.encode(png), "image/png"),
                ]))
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "在当前像素图纸上按坐标填色。尽量使用像素绘制；其他工具仅用于大面积绘制。pixels 是一整段字符串，格式为「x y 颜色」三元组，可用空格或换行分隔，例如「0 0 正红\\n0 1 纯黑」。每次最多 1 MiB（1048576 字节）、65536 个落点，超限整批拒绝。可选 brush 为 1、2、4 或 8（默认 1）：在 (x,y) 涂满左上对齐的 N×N 方块，且 x、y 必须是 N 的倍数（笔刷 2 只能落在 0,2,4,6…），不对齐不吸附。坐标 (0,0) 为左上角。颜色必须使用创建时锁定色表中的中文名或 MARD 色号；用 - 清除为空格（不是 H2 白豆）；完整列表请调用 list_colors。格式错误、笔刷非法、未对齐、越界或颜色非法时整批拒绝。返回当前图纸放大 8 倍后的 PNG。",
        annotations(
            title = "像素落点绘制",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_pixels(
        &self,
        Parameters(DrawPixelsRequest { pixels, brush }): Parameters<DrawPixelsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let updates = match parse_pixels(&pixels) {
            Ok(updates) => updates,
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(err)]));
            }
        };
        let brush = match BrushSize::parse(brush) {
            Ok(brush) => brush,
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    err.to_string(),
                )]));
            }
        };

        let prepared = {
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            match canvas.paint(&updates, brush) {
                Ok(count) => Ok((count, canvas.frame(), canvas.width(), canvas.height())),
                Err(err) => Err(err.to_string()),
            }
        };
        match prepared {
            Ok((count, frame, width, height)) => {
                let png = encode_preview(frame).await?;
                let n = brush.size();
                let stamps = updates.len();
                image_result(
                    format!(
                        "已绘制 {count} 个格（笔刷 {n}，{stamps} 个落点），当前图纸 {width}x{height}。"
                    ),
                    png,
                )
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "画一条直线（Bresenham）。仅用于大面积绘制，细节请尽量用像素绘制。参数为起点 (x0,y0)、终点 (x1,y1) 和颜色；两端点必须在图纸内。可选 brush 为线宽 1、2、4 或 8（默认 1），从落点向右下扩展 N×N（与 draw_pixels 足迹一致），坐标不必对齐网格。返回 8 倍放大 PNG，可据预览继续修改和调整。",
        annotations(
            title = "绘制直线",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_line(
        &self,
        Parameters(DrawLineRequest {
            x0,
            y0,
            x1,
            y1,
            color,
            brush,
        }): Parameters<DrawLineRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| {
            let brush = BrushSize::parse(brush)?;
            canvas.paint_line(x0, y0, x1, y1, &color, brush)
        })
        .await
    }

    #[tool(
        description = "画矩形。仅用于大面积绘制，细节请尽量用像素绘制。对角两点 (x0,y0)-(x1,y1) 自动归一化。fill=true 填充整块；fill=false 只描边。描边可用 brush（1/2/4/8，默认 1）控制线宽，坐标不必对齐；填充忽略 brush。两端点必须在图纸内。返回 8 倍放大 PNG，可据预览继续修改和调整。",
        annotations(
            title = "绘制矩形",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_rect(
        &self,
        Parameters(DrawRectRequest {
            x0,
            y0,
            x1,
            y1,
            color,
            fill,
            brush,
        }): Parameters<DrawRectRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| {
            let brush = BrushSize::parse(brush)?;
            canvas.paint_rect(x0, y0, x1, y1, &color, fill, brush)
        })
        .await
    }

    #[tool(
        description = "画三角形。仅用于大面积绘制，细节请尽量用像素绘制。三个顶点 (x0,y0)、(x1,y1)、(x2,y2) 必须在图纸内。fill=true 填充，fill=false 描边。描边可用 brush（1/2/4/8，默认 1）控制线宽，坐标不必对齐；填充忽略 brush。返回 8 倍放大 PNG，可据预览继续修改和调整。",
        annotations(
            title = "绘制三角形",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_triangle(
        &self,
        Parameters(DrawTriangleRequest {
            x0,
            y0,
            x1,
            y1,
            x2,
            y2,
            color,
            fill,
            brush,
        }): Parameters<DrawTriangleRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| {
            let brush = BrushSize::parse(brush)?;
            canvas.paint_triangle(x0, y0, x1, y1, x2, y2, &color, fill, brush)
        })
        .await
    }

    #[tool(
        description = "画圆。仅用于大面积绘制，细节请尽量用像素绘制。左上角 (x,y) 为占据方形的锚点，直径 diameter 为 ≥1 的整数（超过 512 按 512）；圆占 diameter×diameter 格，格心落在圆内才计入。锚点必须在图纸内，右侧和下方超出部分裁剪。fill=true 填充，fill=false 取该填充的 1 格轮廓。描边可用 brush（1/2/4/8，默认 1）向右下加粗；填充忽略 brush。旧参数 cx、cy、radius 会报错。返回 8 倍放大 PNG，可据预览继续修改和调整。",
        annotations(
            title = "绘制像素圆",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_circle(
        &self,
        Parameters(DrawCircleRequest {
            x,
            y,
            diameter,
            color,
            fill,
            brush,
        }): Parameters<DrawCircleRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| {
            let brush = BrushSize::parse(brush)?;
            canvas.paint_circle(x, y, diameter, &color, fill, brush)
        })
        .await
    }

    #[tool(
        description = "画椭圆。仅用于大面积绘制，细节请尽量用像素绘制。左上角 (x,y) 为占据矩形的锚点，宽 width、高 height 为 ≥1 的整数（超过 512 按 512）；椭圆占 width×height 格，格心落在椭圆内才计入。宽高相等时与同直径的圆逐格相同。锚点必须在图纸内，右侧和下方超出部分裁剪。fill=true 填充，fill=false 取该填充的 1 格轮廓。描边可用 brush（1/2/4/8，默认 1）向右下加粗；填充忽略 brush。旧参数 cx、cy、rx、ry 会报错。返回 8 倍放大 PNG，可据预览继续修改和调整。",
        annotations(
            title = "绘制椭圆",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_ellipse(
        &self,
        Parameters(DrawEllipseRequest {
            x,
            y,
            width,
            height,
            color,
            fill,
            brush,
        }): Parameters<DrawEllipseRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| {
            let brush = BrushSize::parse(brush)?;
            canvas.paint_ellipse(x, y, width, height, &color, fill, brush)
        })
        .await
    }

    #[tool(
        description = "画像素菱形。仅用于大面积绘制，细节请尽量用像素绘制。(cx, cy) 是中心格，不是左上角锚定；rx、ry 是菱形半轴（从中心格沿水平或垂直方向延伸到边的格数，非负整数），宽高分别是 2*rx+1 与 2*ry+1，因此总是奇数。这里的 rx、ry 是菱形半轴，不是已废止的椭圆 rx、ry（椭圆已改用宽高，且可以是偶数）。格心落在菱形内才计入。半轴超过 255 按 255。中心格必须在图纸内，越过边缘的部分裁剪。fill=true 填充，fill=false 取该填充的 1 格轮廓。描边可用 brush（1/2/4/8，默认 1）向右下加粗；填充忽略 brush。返回 8 倍放大 PNG，可据预览继续修改和调整。",
        annotations(
            title = "绘制像素菱形",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_diamond(
        &self,
        Parameters(DrawDiamondRequest {
            cx,
            cy,
            rx,
            ry,
            color,
            fill,
            brush,
        }): Parameters<DrawDiamondRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| {
            let brush = BrushSize::parse(brush)?;
            canvas.paint_diamond(cx, cy, rx, ry, &color, fill, brush)
        })
        .await
    }

    #[tool(
        description = "盖一个预置小图形到当前图纸。name 为图形名；x、y 是它占据矩形（放大后即放大矩形）的左上角，必须在图纸内，不提供中心锚定。一次只上一种规范化色号 color（当前色表的中文名或 MARD 色号）；用 - 清为空格（不是 H2 白豆）。scale 为 1–8 的整数逐格放大倍数，省略时为 1：每一占用格铺成 scale×scale 实心方块，不插值、不改形状。显式 null、小数、字符串或布尔值都不是合法整数，会拒绝。face 省略表示不指定；显式 null 仍算传入并拒绝。只盖占用格，占位里的空位不写。越出画布的部分裁剪。覆盖已有内容，包括盖成空格。不改动已记录的背景色。盖一个小图形记一步 undo；没有格子被写到时不记步，也不改动已有的 undo 历史。draw_batch 里 type 为 motif，整批记一步。图形名不存在、骰子面缺 face 或超出 1–6、非骰子面传了 face（含 null）、scale 不是 1–8（含 null）、颜色非法、落点越界时整次拒绝，画布不变、不记 undo。返回 8 倍放大 PNG。小图形共 32 个图形名（骰子面按 face 展开 6 份点阵）：十字（3×3、5 格）、叉（3×3、5 格）、品字-缺左上（2×2、3 格）、品字-缺右上（2×2、3 格）、斜线-短（2×2、2 格）、斜线-长（3×3、3 格）、四点（3×3、4 格）、T字-下（3×3、5 格）、T字-上（3×3、5 格）、T字-右（3×3、5 格）、T字-左（3×3、5 格）、拐角-左上（2×2、3 格）、拐角-右上（2×2、3 格）、拐角-左下（2×2、3 格）、拐角-右下（2×2、3 格）、箭头-上（3×4、6 格）、箭头-下（3×4、6 格）、箭头-左（4×3、6 格）、箭头-右（4×3、6 格）、对勾（3×3、4 格）、感叹号（1×5、4 格）、四芒闪光（3×3、4 格）、五角星（5×5、13 格）、闪电（3×5、7 格）、小爱心（5×4、11 格）、水滴（3×4、7 格）、小花（5×5、13 格）、骰子面（3×3，face=1 为 1 格、face=2 为 2 格、face=3 为 3 格、face=4 为 4 格、face=5 为 5 格、face=6 为 6 格）、扑克-红心（5×4、11 格，与小爱心同一点阵）、扑克-方块（5×5、13 格）、扑克-梅花（5×5、12 格）、扑克-黑桃（5×5、13 格）。箭头-左的规格书末行写成 `. . # . .`（比声明的 4 列多一个空位）；锁定点阵为 4×3 的 .#../####/..#.，六个占用格坐标不变，不改成箭头-右的左右镜像。",
        annotations(
            title = "盖预置小图形",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_motif(
        &self,
        Parameters(DrawMotifRequest {
            name,
            x,
            y,
            color,
            scale,
            face,
        }): Parameters<DrawMotifRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| canvas.paint_motif(&name, x, y, &color, scale, face))
            .await
    }

    #[tool(
        description = "画曲线。仅用于大面积绘制，细节请尽量用像素绘制。points 为 [x,y] 路径点列表，至少 2 个点、最多 1024 个点且都必须在图纸内：2 点画直线；3 点为二次贝塞尔（中间点是控制点）；4 点为三次贝塞尔（中间两点是控制点）；5 点及以上为过点平滑样条（Catmull-Rom，曲线经过每一个点）。可选 brush 为线宽 1/2/4/8（默认 1），从落点向右下扩展 N×N（与 draw_pixels 一致），坐标不必对齐网格。返回 8 倍放大 PNG，可据预览继续修改和调整。",
        annotations(
            title = "绘制曲线",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_curve(
        &self,
        Parameters(DrawCurveRequest {
            points,
            color,
            brush,
        }): Parameters<DrawCurveRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| {
            let brush = BrushSize::parse(brush)?;
            let path = curve_path(&points).map_err(|message| CanvasError::InvalidOp { message })?;
            canvas.paint_curve(&path, &color, brush)
        })
        .await
    }

    #[tool(
        description = "撤回最近的绘制步骤。每次成功的绘制工具调用记为一步；draw_batch 整批只记一步；create_canvas 会清空历史且不可撤回。可选 steps 指定一次撤回几步，必须是大于等于 1 的整数，默认 1。返回撤回后的 8 倍预览图。",
        annotations(
            title = "撤回绘制步骤",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn undo(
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
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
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
            match canvas.undo(steps) {
                Ok(remaining) => Ok((
                    available,
                    remaining,
                    canvas.frame(),
                    canvas.width(),
                    canvas.height(),
                )),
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
        description = "重做最近被 undo 撤回的绘制步骤，一并恢复格子与记住的背景色。可选 steps 指定一次重做几步，必须是大于等于 1 的整数，默认 1；超出可用步数时重做全部可用步骤。没有可重做的步骤时返回工具错误。每步重做前把当前帧压回 undo 历史，undo 与 redo 各自最多保留 64 步。仅在真正记入 undo 的新绘制（含 draw_batch 有变更的整批提交）或 create_canvas 创建新图纸后清空可重做历史；报错、0 变更的调用与失败批（abort_batch）不清空。返回 8 倍放大 PNG 与剩余可重做、可撤回步数。",
        annotations(
            title = "重做绘制步骤",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn redo(
        &self,
        Parameters(RedoRequest { steps }): Parameters<RedoRequest>,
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
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            if canvas.redo_len() == 0 {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "没有可重做的绘制步骤。",
                )]));
            }
            let available = canvas.redo_len().min(steps);
            match canvas.redo(steps) {
                Ok(remaining) => Ok((
                    available,
                    remaining,
                    canvas.undo_len(),
                    canvas.frame(),
                    canvas.width(),
                    canvas.height(),
                )),
                Err(err) => Err(err.to_string()),
            }
        };
        match outcome {
            Ok((available, remaining_redo, remaining_undo, frame, width, height)) => {
                let png = encode_preview(frame).await?;
                image_result(
                    format!(
                        "已重做 {available} 步，剩余可重做 {remaining_redo} 步，剩余可撤回 {remaining_undo} 步，当前图纸 {width}x{height}。"
                    ),
                    png,
                )
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "油漆桶：仅用于大面积填充，细节请尽量用像素绘制。从种子点 (x,y) 四连通填充与该点当前色号相同的区域，替换为 color（可用 - 清为空格）。空格与 H2 白豆分开处理。种子点必须在图纸内。若目标色号与种子色号相同则不改动。返回 8 倍放大 PNG。",
        annotations(
            title = "油漆桶填充",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn flood_fill(
        &self,
        Parameters(FloodFillRequest { x, y, color }): Parameters<FloodFillRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.with_canvas(|canvas| canvas.flood_fill(x, y, &color))
            .await
    }

    #[tool(
        description = "填充背景颜色：用 color 强行覆盖当前图纸的每一个格子，已有画面、空格和其他颜色都会被替换，并把已记录的当前背景色改为该颜色。需要已创建图纸。color 为当前锁定色表的中文名或 MARD 色号；不接受 -。颜色非法时画布不变，背景色也不变。与 flood_fill 不同，本工具不看种子点，也不停在色块边界。有格子变化，或当前背景色与新颜色不同时，记一次 undo。格子和背景色都已是该颜色时不改动、不记步。undo 会一并恢复之前的背景色。返回 8 倍放大 PNG。",
        annotations(
            title = "覆盖背景色",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn fill_background(
        &self,
        Parameters(FillBackgroundRequest { color }): Parameters<FillBackgroundRequest>,
    ) -> Result<CallToolResult, McpError> {
        let outcome = {
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            match canvas.fill_background(&color) {
                Ok(count) => Ok((
                    count,
                    canvas.background_label(),
                    canvas.frame(),
                    canvas.width(),
                    canvas.height(),
                )),
                Err(err) => Err(err.to_string()),
            }
        };
        match outcome {
            Ok((count, label, frame, width, height)) => {
                let png = encode_preview(frame).await?;
                let area = width * height;
                image_result(
                    format!(
                        "已用背景色覆盖全部 {area} 个格子（改写 {count} 个），当前图纸 {width}x{height}。当前背景色为 {label}。"
                    ),
                    png,
                )
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "无状态换色：把 from 目标的所有格子替换成 to 目标，作用于整张图纸或可选的含端点矩形区域 (x0,y0)-(x1,y1)。from、to 接受当前色表的中文名、MARD 色号或 -（空格，不是 H2 白豆），空格与 H2 白豆分开处理。区域 4 个坐标必须全给或全省略（部分给出报错），反序端点自动归一化；端点越界或颜色非法时整次拒绝，画布不变。不改变记住的背景色（只有 create_canvas 与 fill_background 改背景色），from 恰为背景色时也不例外。from 与 to 解析为同一目标，或范围内 0 格匹配时：画布不变、不记 undo、不清空 redo；有变更时记一步 undo 并清空 redo。也可作为 draw_batch 的 replace_color 操作，与其他操作原子顺序执行、整批一步 undo。返回 8 倍放大 PNG 与改写格数。",
        annotations(
            title = "无状态换色",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn replace_color(
        &self,
        Parameters(ReplaceColorRequest {
            from,
            to,
            x0,
            y0,
            x1,
            y1,
        }): Parameters<ReplaceColorRequest>,
    ) -> Result<CallToolResult, McpError> {
        let region_given = x0.is_some();
        let outcome = {
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            match canvas.replace_color(&from, &to, x0, y0, x1, y1) {
                Ok(outcome) => Ok((
                    outcome,
                    canvas.background_label(),
                    canvas.frame(),
                    canvas.width(),
                    canvas.height(),
                )),
                Err(err) => Err(err.to_string()),
            }
        };
        match outcome {
            Ok((outcome, background, frame, width, height)) => {
                let png = encode_preview(frame).await?;
                image_result(
                    replace_message(
                        &outcome,
                        &from,
                        &to,
                        region_given,
                        &background,
                        width,
                        height,
                    ),
                    png,
                )
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "无状态区域镜像：把含端点矩形区域 (x0,y0)-(x1,y1)（含空格）原地镜像。axis 为 horizontal 时沿垂直中轴左右翻转，为 vertical 时沿水平中轴上下翻转（忽略首尾空白、大小写不敏感）。反序端点自动归一化；端点越界或 axis 非法时整次拒绝，画布不变、不记 undo。每次调用自带源区域，不保存任何选区状态。翻转前后区域逐格完全一致（本身已对称、1×1 或单行/单列无配对）时不写画布、不记 undo、不清空 redo；有变更时记一步 undo 并清空 redo。不改变记住的背景色。也可作为 draw_batch 的 flip_region 操作，与其他操作原子顺序执行、整批一步 undo。返回 8 倍放大 PNG 与翻转区域坐标、变更格数。",
        annotations(
            title = "无状态区域镜像",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn flip_region(
        &self,
        Parameters(FlipRegionRequest {
            x0,
            y0,
            x1,
            y1,
            axis,
        }): Parameters<FlipRegionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let outcome = {
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            match canvas.flip_region(x0, y0, x1, y1, &axis) {
                Ok(outcome) => Ok((
                    outcome,
                    canvas.background_label(),
                    canvas.frame(),
                    canvas.width(),
                    canvas.height(),
                )),
                Err(err) => Err(err.to_string()),
            }
        };
        match outcome {
            Ok((outcome, background, frame, width, height)) => {
                let png = encode_preview(frame).await?;
                image_result(
                    flip_message(&outcome, &axis, &background, width, height),
                    png,
                )
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "移动一块矩形区域。源区域 (x0,y0)-(x1,y1) 含端点，反序会自动归一化。整块读取（含空格）后再把源区域改回当前背景色并写入目标，因此重叠搬运（如右移 1 格）结果正确；背景为空格时源区域留空格。不改变已记录的背景色。寻址必须且只能给一组：相对位移 dx、dy（可负），或目标左上角绝对坐标 tx、ty。源端点越界或目标区域越界时整次拒绝，画布不变、不记 undo。内容与搬运结果逐格相同时不改画布、不记 undo。返回 8 倍放大 PNG。",
        annotations(
            title = "移动矩形区域",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn move_region(
        &self,
        Parameters(request): Parameters<RegionRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.apply_region(request, true).await
    }

    #[tool(
        description = "复制一块矩形区域。参数与 move_region 相同：源区域含端点，反序自动归一化；整块读取（含空格）后覆盖目标，源区域保留。空格会覆盖目标原有内容。寻址必须且只能给一组：相对位移 dx、dy（可负），或目标左上角绝对坐标 tx、ty。源端点越界或目标区域越界时整次拒绝，画布不变、不记 undo。内容与搬运结果逐格相同时不改画布、不记 undo。不改变已记录的背景色。返回 8 倍放大 PNG。",
        annotations(
            title = "复制矩形区域",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn copy_region(
        &self,
        Parameters(request): Parameters<RegionRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.apply_region(request, false).await
    }

    async fn apply_region(
        &self,
        RegionRequest {
            x0,
            y0,
            x1,
            y1,
            dx,
            dy,
            tx,
            ty,
        }: RegionRequest,
        erase_source: bool,
    ) -> Result<CallToolResult, McpError> {
        let outcome = {
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            let outcome = if erase_source {
                canvas.move_region(x0, y0, x1, y1, dx, dy, tx, ty)
            } else {
                canvas.copy_region(x0, y0, x1, y1, dx, dy, tx, ty)
            };
            match outcome {
                Ok(outcome) => Ok((outcome, canvas.frame())),
                Err(err) => Err(err.to_string()),
            }
        };
        match outcome {
            Ok((outcome, frame)) => {
                let png = encode_preview(frame).await?;
                image_result(region_message(&outcome, !erase_source), png)
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "批量绘制：将多条有序操作一次提交、原子执行，只返回最终一张预览。适合需要多笔时一次画完，避免并行调用多个绘制工具造成顺序混乱。ops 数组按顺序执行，每项用 type 区分：line / rect / triangle / circle / ellipse / diamond / curve / flood_fill / fill_background / replace_color / flip_region / pixels / move_region / copy_region / motif（参数与对应单笔工具相同）。任一步非法则整批拒绝且画布不变。成功时整批只记一次 undo。最多 256 步；所有 pixels 操作累计的原始字节数不超过 2 MiB（2097152 字节）、总落点数不超过 65536，超出时执行前整批拒绝；curve 的 points 最多 1024 个路径点。尽量使用像素绘制；大面积再用本工具的图元。小图形用 type 为 motif。",
        annotations(
            title = "批量有序绘制",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn draw_batch(
        &self,
        Parameters(DrawBatchRequest { ops }): Parameters<DrawBatchRequest>,
    ) -> Result<CallToolResult, McpError> {
        if ops.len() > MAX_BATCH_OPS {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "批量操作不能超过 {MAX_BATCH_OPS} 步，当前 {} 步。",
                ops.len()
            ))]));
        }
        if ops.is_empty() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "ops 不能为空。",
            )]));
        }
        // Pre-execution aggregate budget over every `pixels` op; the parse is
        // reused below so no payload is tokenized twice.
        let parsed = match parse_batch_pixels(&ops) {
            Ok(parsed) => parsed,
            Err(budget) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    budget.message(),
                )]));
            }
        };
        let (total, frame, width, height) = {
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            canvas.begin_batch();
            let mut total = 0usize;
            for (index, op) in ops.iter().enumerate() {
                match apply_draw_op(canvas, op, parsed[index].as_ref()) {
                    Ok(count) => total += count,
                    Err(err) => {
                        canvas.abort_batch();
                        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                            "批量第 {} 步失败，整批已拒绝：{err}",
                            index + 1
                        ))]));
                    }
                }
            }
            canvas.end_batch();
            (total, canvas.frame(), canvas.width(), canvas.height())
        };
        let png = encode_preview(frame).await?;
        let steps = ops.len();
        image_result(
            format!("批量已执行 {steps} 步，共绘制 {total} 个格，当前图纸 {width}x{height}。"),
            png,
        )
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

    /// Run one drawing op under the canvas lock and answer with its preview.
    ///
    /// The critical section applies `op` to the canvas and copies a
    /// [`CanvasFrame`]; only after the lock is released does the heavy PNG
    /// encoding run (on a blocking thread, see [`encode_preview`]), so another
    /// tool can take the canvas lock while this preview is still encoding.
    async fn with_canvas<F>(&self, op: F) -> Result<CallToolResult, McpError>
    where
        F: FnOnce(&mut Canvas) -> Result<usize, CanvasError>,
    {
        let prepared = {
            let mut guard = self.lock_canvas();
            let Some(canvas) = guard.as_mut() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            match op(canvas) {
                Ok(count) => Ok((count, canvas.frame(), canvas.width(), canvas.height())),
                Err(err) => Err(err.to_string()),
            }
        };
        match prepared {
            Ok((count, frame, width, height)) => {
                let png = encode_preview(frame).await?;
                image_result(
                    format!("已绘制 {count} 个格，当前图纸 {width}x{height}。"),
                    png,
                )
            }
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "导出当前快照：output 为 pixel（默认，8 倍 PNG）、pattern（四边序号、逐格 MARD 色号、自中心每 10 格计数线，以及色号与数量图例的 PNG）或 both（两者）。空格留白、不计数；H2 是白豆。both 使用 filename 保存像素画，并在扩展名前加 -pattern 保存图纸。每个文件原子保存且不覆盖；多文件并非事务，如遇中途磁盘故障会返回已保存路径。未创建图纸时不可调用。可选 filename（如 cat.png）仅允许 ASCII 字母、数字、点、下划线和连字符；禁止正反斜杠、空名、.、..、尾点、空主干名、以 . 或 - 开头的名字（如 .png、-a.png）及 Windows 设备名（含扩展名），补全 .png 后最多 200 字节。省略则按时间戳命名，重名时最多尝试 100 个数字后缀，both 时后缀插在 -pattern 之前。保存失败返回工具错误，成功返回保存路径和预览图。",
        annotations(
            title = "导出 PNG 图像",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn save_image(
        &self,
        Parameters(SaveImageRequest { filename, output }): Parameters<SaveImageRequest>,
    ) -> Result<CallToolResult, McpError> {
        let frame = {
            let guard = self.lock_canvas();
            let Some(canvas) = guard.as_ref() else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "尚未创建图纸。请先调用 create_canvas。",
                )]));
            };
            canvas.frame()
        };

        let base = match filename.as_deref().map(sanitize_filename).transpose() {
            Ok(name) => name.unwrap_or_else(timestamp_filename),
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(err)]));
            }
        };
        let roles: Vec<ExportRole> = match output {
            ExportOutput::Pixel => vec![ExportRole::Pixel],
            ExportOutput::Pattern => vec![ExportRole::Pattern],
            ExportOutput::Both => vec![ExportRole::Pixel, ExportRole::Pattern],
        };
        // Validate the derived `-pattern` name and preflight collisions before
        // encoding any PNG, so an illegal name or an existing target fails fast.
        // The preflight walks up to `MAX_SAVE_SUFFIX` + 1 directory probes, so it
        // runs on a blocking thread as well rather than stalling an async worker.
        let autogenerated = filename.is_none();
        let plan =
            match plan_exports_on_disk(self.output_dir.clone(), base, roles, autogenerated).await {
                Ok(plan) => plan,
                Err(err) => return Ok(CallToolResult::error(vec![ContentBlock::text(err)])),
            };
        // Each PNG encodes on a blocking thread from the frame snapshot taken
        // above: the canvas lock is long gone and the async workers stay free.
        let mut exports = Vec::new();
        for role in plan.roles().to_vec() {
            let png = match role {
                ExportRole::Pixel => encode_preview(frame.clone()).await?,
                ExportRole::Pattern => encode_pattern(frame.clone()).await?,
            };
            exports.push(png);
        }
        let images: Vec<String> = exports.iter().map(|png| STANDARD.encode(png)).collect();
        // The write phase (directory creation, temp file, atomic no-clobber
        // persist) is heavy blocking I/O and runs on a blocking thread too.
        let paths = match persist_exports_on_disk(self.output_dir.clone(), plan, exports).await {
            Ok(paths) => paths,
            Err(err) => return Ok(CallToolResult::error(vec![ContentBlock::text(err)])),
        };
        let mut content = vec![ContentBlock::text(format!(
            "已保存 {}x{}，output={}：{}",
            frame.width(),
            frame.height(),
            output.as_str(),
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))];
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
                "PixelDraw：用强约束像素指令绘图，不要直接文生图。共 22 个工具。尽量使用像素绘制；其他图元仅用于大面积绘制。多笔绘制请一次调用 draw_batch（ops 有序数组，原子执行，只回最终预览）；单笔可用 draw_line / draw_rect / draw_triangle / draw_circle / draw_ellipse / draw_diamond / draw_curve / flood_fill / fill_background / replace_color / flip_region / draw_pixels / draw_motif / move_region / copy_region。禁止并行调用多个绘制工具，会打乱顺序。流程：create_canvas(width, height, palette?, background?, background_color?) 建图并锁定色表 → draw_batch 或单笔工具作画 → 看 8 倍预览继续修改调整（画错可用 undo 撤回、redo 重做）→ save_image 保存。需要精确读回时用 inspect_canvas（纯只读，不改画布与历史）：省略区域返回画布摘要与按色表顺序的 code: count 统计，给定含端点区域（x0/y0/x1/y1 全给或全省略，面积最多 1024 格）附加逐格色号矩阵，grid_preview 为 true 时附带 1px 网格线与 0 基坐标标注的预览图（不影响普通预览与 save_image 导出）。矩形、三角形、圆、椭圆、菱形用 fill=true|false 区分填充/描边；直线、曲线与描边可用 brush=1|2|4|8 控制线宽（从落点向右下扩展 N×N，与 draw_pixels 足迹一致）。圆用左上角 (x,y) 与直径 diameter，椭圆用左上角 (x,y)、宽 width 与高 height（均为 ≥1 的整数，超过 512 按 512；锚点越界报错，右侧和下方裁剪；旧的 cx/cy/radius/rx/ry 会报错）。像素菱形 draw_diamond 用中心格 (cx,cy) 与菱形半轴 rx、ry（宽高为 2*rx+1 与 2*ry+1，总是奇数；超过 255 按 255；不是左上角锚定，也不是已废止的椭圆 rx/ry）。中心格必须在图纸内，越过边缘的部分裁剪。draw_motif 按图形名把预置小图形盖到左上角 (x,y)，一次一种规范化色号（- 清为空格，不是 H2 白豆），scale 省略时为 1，传入时必须是 1–8 的整数（显式 null 非法），越出图纸的部分裁剪；face 只给骰子面，取 1–6，省略表示不指定，显式 null 仍算传入并拒绝。不改背景色。图形名不存在、点数缺失或越界、非骰子面传了点数、scale 非法、颜色非法或落点越界时整次拒绝。没有格子被写到时不记 undo，也不丢掉已有历史。也可作为 draw_batch 的 motif 操作。小图形共 32 个图形名（骰子面按 face 展开 6 份点阵）：十字（3×3、5 格）、叉（3×3、5 格）、品字-缺左上（2×2、3 格）、品字-缺右上（2×2、3 格）、斜线-短（2×2、2 格）、斜线-长（3×3、3 格）、四点（3×3、4 格）、T字-下（3×3、5 格）、T字-上（3×3、5 格）、T字-右（3×3、5 格）、T字-左（3×3、5 格）、拐角-左上（2×2、3 格）、拐角-右上（2×2、3 格）、拐角-左下（2×2、3 格）、拐角-右下（2×2、3 格）、箭头-上（3×4、6 格）、箭头-下（3×4、6 格）、箭头-左（4×3、6 格）、箭头-右（4×3、6 格）、对勾（3×3、4 格）、感叹号（1×5、4 格）、四芒闪光（3×3、4 格）、五角星（5×5、13 格）、闪电（3×5、7 格）、小爱心（5×4、11 格）、水滴（3×4、7 格）、小花（5×5、13 格）、骰子面（3×3，face=1 为 1 格、face=2 为 2 格、face=3 为 3 格、face=4 为 4 格、face=5 为 5 格、face=6 为 6 格）、扑克-红心（5×4、11 格，与小爱心同一点阵）、扑克-方块（5×5、13 格）、扑克-梅花（5×5、12 格）、扑克-黑桃（5×5、13 格）。箭头-左锁定点阵为 4×3 的 .#../####/..#.（规格书末行多出的一格空位不占宽），不改成箭头-右的左右镜像。draw_curve 的 points 为 [x,y] 列表：2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点过点平滑样条。fill_background 用一种颜色覆盖整张图纸的每一个格子，并把当前背景色改为该颜色。move_region 把矩形区域（含空格）搬到 dx/dy 或 tx/ty 指定的位置，源区域改回当前背景色；copy_region 同样搬运但保留源区域。两组寻址只能给一组，源端点或目标越界整次拒绝。replace_color 无状态换色：把 from（中文名、MARD 色号或 - 空格）在整张图纸或可选区域 (x0,y0)-(x1,y1)（4 个坐标全给或全省略，反序归一化）内全部改成 to；不改变记住的背景色（from 恰为背景色时也不例外）；同目标或 0 匹配不记 undo、不清空 redo，有变更记一步 undo 并清空 redo。flip_region 无状态区域镜像：把含端点区域沿 axis（horizontal 左右 / vertical 上下，忽略首尾空白、大小写不敏感）原地镜像（含空格）；不改变记住的背景色、不保存任何选区状态；翻转前后逐格一致时不记 undo。两者都可作为 draw_batch 的 replace_color / flip_region 操作。undo 之后可用 redo({ steps? }) 重做（默认 1，steps 为 0 报错，没有可重做步骤报错，与 undo 各自最多 64 步），格子与背景色一并恢复；真正记入 undo 的新绘制或 create_canvas 会清空可重做历史，报错与 0 变更的调用不清空。draw_pixels、flood_fill 与 draw_motif 可用 - 清除为空格（不是 H2 白豆）；background 可选 white（默认）或 empty；background_color 可选，用色表颜色铺满并记为当前背景色。list_colors 只在需要查色时调用，每行为「中文名 色号 #RRGGBB」，可选 series 只列一个 MARD 色系（A、B、C、D、E、F、G、H、M，忽略首尾空白、大小写不敏感），非法值返回工具错误并列出合法色系。颜色只用当前模式的中文名或 MARD 色号。save_image 的 output 可选 pixel（默认 8 倍 PNG）、pattern（拼豆图纸）或 both；不覆盖已有文件。",
            )
    }
}

fn apply_draw_op(
    canvas: &mut Canvas,
    op: &DrawOp,
    pixels: Option<&ParsedPixels>,
) -> Result<usize, CanvasError> {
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
            canvas.paint_line(*x0, *y0, *x1, *y1, color, brush)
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
            canvas.paint_rect(*x0, *y0, *x1, *y1, color, *fill, brush)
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
            canvas.paint_triangle(*x0, *y0, *x1, *y1, *x2, *y2, color, *fill, brush)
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
            canvas.paint_circle(*x, *y, *diameter, color, *fill, brush)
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
            canvas.paint_ellipse(*x, *y, *width, *height, color, *fill, brush)
        }
        DrawOp::Diamond(DrawDiamondRequest {
            cx,
            cy,
            rx,
            ry,
            color,
            fill,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            canvas.paint_diamond(*cx, *cy, *rx, *ry, color, *fill, brush)
        }
        DrawOp::Curve(DrawCurveRequest {
            points,
            color,
            brush,
        }) => {
            let brush = BrushSize::parse(*brush)?;
            let path = curve_path(points).map_err(|message| CanvasError::InvalidOp { message })?;
            canvas.paint_curve(&path, color, brush)
        }
        DrawOp::FloodFill(FloodFillRequest { x, y, color }) => canvas.flood_fill(*x, *y, color),
        DrawOp::FillBackground(FillBackgroundRequest { color }) => canvas.fill_background(color),
        DrawOp::ReplaceColor(ReplaceColorRequest {
            from,
            to,
            x0,
            y0,
            x1,
            y1,
        }) => canvas
            .replace_color(from, to, *x0, *y0, *x1, *y1)
            .map(|outcome| outcome.written),
        DrawOp::FlipRegion(FlipRegionRequest {
            x0,
            y0,
            x1,
            y1,
            axis,
        }) => canvas
            .flip_region(*x0, *y0, *x1, *y1, axis)
            .map(|outcome| outcome.written),
        DrawOp::MoveRegion(RegionRequest {
            x0,
            y0,
            x1,
            y1,
            dx,
            dy,
            tx,
            ty,
        }) => canvas
            .move_region(*x0, *y0, *x1, *y1, *dx, *dy, *tx, *ty)
            .map(|outcome| outcome.written),
        DrawOp::CopyRegion(RegionRequest {
            x0,
            y0,
            x1,
            y1,
            dx,
            dy,
            tx,
            ty,
        }) => canvas
            .copy_region(*x0, *y0, *x1, *y1, *dx, *dy, *tx, *ty)
            .map(|outcome| outcome.written),
        DrawOp::Pixels(DrawPixelsRequest { brush, .. }) => {
            // `draw_batch` parses every payload once before the first op runs
            // and always hands the matching outcome in, so there is no second
            // parse here — only the stored result is replayed.
            let parsed = pixels.expect("draw_batch pre-parses every pixels payload");
            let updates = parsed.as_ref().map_err(|message| CanvasError::InvalidOp {
                message: message.clone(),
            })?;
            let brush = BrushSize::parse(*brush)?;
            canvas.paint(updates, brush)
        }
        DrawOp::Motif(DrawMotifRequest {
            name,
            x,
            y,
            color,
            scale,
            face,
        }) => canvas.paint_motif(name, *x, *y, color, *scale, *face),
    }
}

/// `draw_curve` path points for the single tool and the `draw_batch` `curve`
/// op, sharing [`MAX_CURVE_POINTS`]. The "at least 2 points" rejection stays in
/// `Canvas::paint_curve` and reports through the same `CanvasError::InvalidOp`
/// tool-error path.
fn curve_path(points: &[[u32; 2]]) -> Result<Vec<(u32, u32)>, String> {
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

/// Encode the read-only `inspect_canvas` grid preview on a blocking thread.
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
/// Error strings reach the caller unchanged.
async fn persist_exports_on_disk(
    output_dir: PathBuf,
    plan: ExportPlan,
    exports: Vec<Vec<u8>>,
) -> Result<Vec<PathBuf>, String> {
    tokio::task::spawn_blocking(move || persist_exports(&output_dir, &plan, &exports))
        .await
        .map_err(|err| format!("保存失败：{err}"))?
}

fn region_message(outcome: &RegionOutcome, copy: bool) -> String {
    if !outcome.changed {
        return "内容无变化：源区域与目标内容一致，未修改画布。".to_string();
    }
    let verb = if copy { "复制到" } else { "移动到" };
    format!(
        "已将 ({},{})-({},{}) 的内容{verb} ({},{})-({},{})。",
        outcome.x0,
        outcome.y0,
        outcome.x1,
        outcome.y1,
        outcome.nx0,
        outcome.ny0,
        outcome.nx1,
        outcome.ny1
    )
}

/// `replace_color` answer text: the scanned scope, the rewritten cell count and
/// the untouched remembered background color, or the no-change wording that
/// also spells out the missing undo step and kept redo stack.
fn replace_message(
    outcome: &ReplaceOutcome,
    from: &str,
    to: &str,
    region_given: bool,
    background: &str,
    width: u32,
    height: u32,
) -> String {
    let scope = if region_given {
        format!(
            "区域 ({},{})-({},{}) 内",
            outcome.x0, outcome.y0, outcome.x1, outcome.y1
        )
    } else {
        "整张图纸".to_string()
    };
    if outcome.written == 0 {
        return format!(
            "内容无变化：「{from}」与「{to}」解析为同一目标，或{scope}没有匹配格；画布未修改、未记 undo、不清空 redo。当前背景色为 {background}。"
        );
    }
    format!(
        "已将{scope}的「{from}」替换为「{to}」，改写 {} 个格，当前图纸 {width}x{height}。当前背景色不变，仍为 {background}。",
        outcome.written
    )
}

/// `flip_region` answer text: the normalized region, the axis it mirrored on,
/// the changed cell count and the untouched remembered background color, or the
/// no-change wording that also spells out the missing undo step and kept redo
/// stack.
fn flip_message(
    outcome: &FlipOutcome,
    axis: &str,
    background: &str,
    width: u32,
    height: u32,
) -> String {
    let region = format!(
        "区域 ({},{})-({},{})",
        outcome.x0, outcome.y0, outcome.x1, outcome.y1
    );
    if outcome.written == 0 {
        return format!(
            "内容无变化：{region} 翻转前后逐格一致，画布未修改、未记 undo、不清空 redo。当前背景色为 {background}。"
        );
    }
    let axis_label = if axis.trim().eq_ignore_ascii_case("vertical") {
        "水平中轴上下"
    } else {
        "垂直中轴左右"
    };
    format!(
        "已将{region}沿{axis_label}镜像翻转，改写 {} 个格，当前图纸 {width}x{height}。当前背景色不变，仍为 {background}。",
        outcome.written
    )
}

/// `inspect_canvas` answer text: the whole-canvas summary with the
/// locked-palette ordered `code: count` list and, when a region was read back,
/// its row/column-numbered canonical bead-code matrix.
fn inspect_message(outcome: &InspectOutcome) -> String {
    let mut text = format!(
        "画布 {}x{}，色表 {}（已锁定），背景色 {}，可撤回 {} 步、可重做 {} 步，已用颜色 {} 种、豆子共 {} 颗。\n",
        outcome.width,
        outcome.height,
        outcome.mode.as_str(),
        outcome.background,
        outcome.undo_steps,
        outcome.redo_steps,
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
    text
}

fn image_result(text: impl Into<String>, png: Vec<u8>) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![
        ContentBlock::text(text.into()),
        ContentBlock::image(STANDARD.encode(png), "image/png"),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    use crate::canvas::PixelUpdate;
    use crate::schema::{MAX_PIXEL_BYTES, MAX_STAMPS};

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
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true));
        assert!(!dir.path().join(format!("{}.png", "a".repeat(196))).exists());
    }

    #[test]
    fn parsed_invalid_color_rejects_whole_batch() {
        let mut canvas = Canvas::new(4, 4, PaletteMode::Colors144).unwrap();
        let updates = parse_pixels("0 0 正红 1 1 彩虹").unwrap();
        let err = canvas.paint(&updates, BrushSize::One).unwrap_err();
        assert!(err.to_string().contains("未知颜色"));

        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(
            img.get_pixel(0, 0),
            &image::Rgb(PaletteMode::Colors144.white_rgb())
        );
    }

    #[test]
    fn parsed_string_paints_pixels() {
        let mut canvas = Canvas::new(4, 4, PaletteMode::Colors144).unwrap();
        let updates = parse_pixels("0 0 正红\n1 2 纯黑").unwrap();
        assert_eq!(canvas.paint(&updates, BrushSize::One).unwrap(), 2);
        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0), &image::Rgb([0xFC, 0x3D, 0x46]));
        assert_eq!(img.get_pixel(8, 16), &image::Rgb([0, 0, 0]));
    }

    #[test]
    fn parsed_string_paints_with_brush_two() {
        let mut canvas = Canvas::new(8, 8, PaletteMode::Colors144).unwrap();
        let updates = parse_pixels("0 0 正红\n2 0 纯黑").unwrap();
        assert_eq!(canvas.paint(&updates, BrushSize::Two).unwrap(), 8);
        let png = canvas.encode_png_8x().unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(8, 8), &image::Rgb([0xFC, 0x3D, 0x46]));
        assert_eq!(img.get_pixel(16, 0), &image::Rgb([0, 0, 0]));
        assert_eq!(
            img.get_pixel(32, 0),
            &image::Rgb(PaletteMode::Colors144.white_rgb())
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
                background: Background::White,
                background_color: None,
                width: 4,
                height: 4,
                palette: Some("24".into()),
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
                background: Background::White,
                background_color: None,
                width: 16,
                height: 16,
                palette: Some("24".into()),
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
            .draw_circle(Parameters(DrawCircleRequest {
                x: 1,
                y: 1,
                diameter: 9,
                color: "纯黑".into(),
                fill: true,
                brush: None,
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let ellipse = server
            .draw_ellipse(Parameters(DrawEllipseRequest {
                x: 0,
                y: 0,
                width: 9,
                height: 9,
                color: "中国红".into(),
                fill: true,
                brush: Some(8),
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
                ops: vec![DrawOp::Ellipse(DrawEllipseRequest {
                    x: 16,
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
            .draw_diamond(Parameters(DrawDiamondRequest {
                cx: 1,
                cy: 1,
                rx: 1,
                ry: 1,
                color: "纯黑".into(),
                fill: true,
                brush: None,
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
                background: Background::White,
                background_color: None,
                width: 16,
                height: 16,
                palette: Some("24".into()),
            }))
            .await
            .unwrap();
        let drawn = server
            .draw_diamond(Parameters(DrawDiamondRequest {
                cx: 6,
                cy: 6,
                rx: 3,
                ry: 2,
                color: "纯黑".into(),
                fill: true,
                brush: None,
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
                        cx: 16,
                        cy: 0,
                        rx: 2,
                        ry: 2,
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
            .draw_diamond(Parameters(DrawDiamondRequest {
                cx: 1,
                cy: 1,
                rx: 2,
                ry: 2,
                color: "彩虹".into(),
                fill: false,
                brush: Some(4),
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
                ops: vec![
                    DrawOp::Diamond(DrawDiamondRequest {
                        cx: 2,
                        cy: 2,
                        rx: 0,
                        ry: 2,
                        color: "中国红".into(),
                        fill: true,
                        brush: Some(8),
                    }),
                    DrawOp::Diamond(DrawDiamondRequest {
                        cx: 12,
                        cy: 4,
                        rx: 2,
                        ry: 0,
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

    #[tokio::test]
    async fn motif_is_one_undo_and_bad_batch_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let missing = server
            .draw_motif(Parameters(DrawMotifRequest {
                name: "十字".into(),
                x: 0,
                y: 0,
                color: "纯黑".into(),
                scale: None,
                face: None,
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
                background: Background::White,
                background_color: None,
                width: 16,
                height: 16,
                palette: Some("24".into()),
            }))
            .await
            .unwrap();
        let drawn = server
            .draw_motif(Parameters(DrawMotifRequest {
                name: "骰子面".into(),
                x: 1,
                y: 1,
                color: "纯黑".into(),
                scale: Some(1),
                face: Some(3),
            }))
            .await
            .unwrap();
        assert_ne!(drawn.is_error, Some(true));
        assert!(
            drawn.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("已绘制 3 个格")
        );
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
        let background = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .background_code();

        for op in [
            DrawOp::Motif(DrawMotifRequest {
                name: "没有".into(),
                x: 0,
                y: 0,
                color: "纯黑".into(),
                scale: None,
                face: None,
            }),
            DrawOp::Motif(DrawMotifRequest {
                name: "骰子面".into(),
                x: 0,
                y: 0,
                color: "纯黑".into(),
                scale: None,
                face: None,
            }),
            DrawOp::Motif(DrawMotifRequest {
                name: "骰子面".into(),
                x: 0,
                y: 0,
                color: "纯黑".into(),
                scale: None,
                face: Some(9),
            }),
            DrawOp::Motif(DrawMotifRequest {
                name: "十字".into(),
                x: 0,
                y: 0,
                color: "纯黑".into(),
                scale: None,
                face: Some(1),
            }),
            DrawOp::Motif(DrawMotifRequest {
                name: "十字".into(),
                x: 0,
                y: 0,
                color: "彩虹".into(),
                scale: None,
                face: None,
            }),
            DrawOp::Motif(DrawMotifRequest {
                name: "十字".into(),
                x: 16,
                y: 0,
                color: "纯黑".into(),
                scale: None,
                face: None,
            }),
            DrawOp::Motif(DrawMotifRequest {
                name: "十字".into(),
                x: 0,
                y: 0,
                color: "纯黑".into(),
                scale: Some(0),
                face: None,
            }),
        ] {
            let bad = server
                .draw_batch(Parameters(DrawBatchRequest {
                    ops: vec![
                        DrawOp::Line(DrawLineRequest {
                            x0: 0,
                            y0: 0,
                            x1: 4,
                            y1: 0,
                            color: "明黄".into(),
                            brush: Some(1),
                        }),
                        op,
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
        }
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
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            background
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let batched = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![
                    DrawOp::Motif(DrawMotifRequest {
                        name: "小爱心".into(),
                        x: 0,
                        y: 0,
                        color: "中国红".into(),
                        scale: None,
                        face: None,
                    }),
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 15,
                        x1: 3,
                        y1: 15,
                        color: "明黄".into(),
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

    #[tokio::test]
    async fn clipped_motif_keeps_full_history_and_scale_eight_paints() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                background: Background::White,
                background_color: None,
                width: 4,
                height: 4,
                palette: Some("24".into()),
            }))
            .await
            .unwrap();
        for i in 0..64u32 {
            let drawn = server
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: format!("{} {} H7", i % 4, (i / 4) % 4),
                    brush: None,
                }))
                .await
                .unwrap();
            assert_ne!(drawn.is_error, Some(true), "{drawn:?}");
        }
        let (before, png) = {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            assert_eq!(canvas.undo_len(), 64);
            (canvas.codes().to_vec(), canvas.encode_png_8x().unwrap())
        };
        let clipped = server
            .draw_motif(Parameters(DrawMotifRequest {
                name: "十字".into(),
                x: 3,
                y: 3,
                color: "H7".into(),
                scale: None,
                face: None,
            }))
            .await
            .unwrap();
        assert_ne!(clipped.is_error, Some(true), "{clipped:?}");
        assert!(
            clipped.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("已绘制 0 个格")
        );
        let batched = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![DrawOp::Motif(DrawMotifRequest {
                    name: "十字".into(),
                    x: 3,
                    y: 3,
                    color: "H7".into(),
                    scale: Some(8),
                    face: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(batched.is_error, Some(true), "{batched:?}");
        {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            assert_eq!(canvas.undo_len(), 64);
            assert_eq!(canvas.codes(), before.as_slice());
            assert_eq!(canvas.encode_png_8x().unwrap(), png);
            assert_eq!(canvas.background_code(), Some("H2"));
        }
        canvas_undo_all(&server, 64).await;
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            0
        );

        server
            .create_canvas(Parameters(CreateCanvasRequest {
                background: Background::White,
                background_color: None,
                width: 16,
                height: 16,
                palette: Some("24".into()),
            }))
            .await
            .unwrap();
        let scaled = server
            .draw_motif(Parameters(DrawMotifRequest {
                name: "斜线-短".into(),
                x: 0,
                y: 0,
                color: "H7".into(),
                scale: Some(8),
                face: None,
            }))
            .await
            .unwrap();
        assert_ne!(scaled.is_error, Some(true), "{scaled:?}");
        assert!(
            scaled.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("已绘制 128 个格")
        );
        {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            assert_eq!(canvas.undo_len(), 1);
            assert_eq!(canvas.codes()[0], Some("H7"));
            assert_eq!(canvas.codes()[8], Some("H2"));
            assert_eq!(canvas.codes()[8 * 16 + 8], Some("H7"));
            assert_eq!(canvas.background_code(), Some("H2"));
        }
    }

    async fn canvas_undo_all(server: &PixelDraw, steps: u32) {
        server
            .undo(Parameters(UndoRequest { steps: Some(steps) }))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn shape_tools_draw_in_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        let lined = server
            .draw_line(Parameters(DrawLineRequest {
                x0: 0,
                y0: 0,
                x1: 3,
                y1: 0,
                color: "纯黑".into(),
                brush: Some(1),
            }))
            .await
            .unwrap();
        assert_ne!(lined.is_error, Some(true));
        let filled = server
            .draw_rect(Parameters(DrawRectRequest {
                x0: 0,
                y0: 1,
                x1: 3,
                y1: 3,
                color: "中国红".into(),
                fill: true,
                brush: None,
            }))
            .await
            .unwrap();
        assert_ne!(filled.is_error, Some(true));
        let png = response_png(&filled);
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0), &image::Rgb([0, 0, 0]));
        assert_eq!(img.get_pixel(8, 8), &image::Rgb([0xE7, 0x00, 0x2F]));

        let seed = server
            .flood_fill(Parameters(FloodFillRequest {
                x: 0,
                y: 0,
                color: "明黄".into(),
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
            .draw_line(Parameters(DrawLineRequest {
                x0: 0,
                y0: 0,
                x1: 3,
                y1: 0,
                color: "纯黑".into(),
                brush: Some(1),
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
            .draw_curve(Parameters(DrawCurveRequest {
                points: vec![[0, 3], [1, 0], [3, 3]],
                color: "纯黑".into(),
                brush: Some(1),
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
            .draw_curve(Parameters(DrawCurveRequest {
                points: vec![[0, 0]],
                color: "纯黑".into(),
                brush: None,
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

        let points: Vec<[u32; 2]> = (0..MAX_CURVE_POINTS)
            .map(|i| if i % 2 == 0 { [0, 0] } else { [1, 1] })
            .collect();
        let drawn = server
            .draw_curve(Parameters(DrawCurveRequest {
                points: points.clone(),
                color: "纯黑".into(),
                brush: None,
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
            .draw_curve(Parameters(DrawCurveRequest {
                points: too_many.clone(),
                color: "纯黑".into(),
                brush: None,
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
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "3 3 明黄".into(),
                        brush: None,
                    }),
                    DrawOp::Curve(DrawCurveRequest {
                        points: too_many,
                        color: "纯黑".into(),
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
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                }))
                .await
                .unwrap(),
        );
        let second = response_png(
            &server
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: "1 1 正红".into(),
                    brush: None,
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

    /// #47: `redo` replays undone steps (default 1, over-asked clamps to the
    /// available count) and its text reports both remaining counts; `steps: 0`
    /// is a tool error demanding `>= 1`, and an empty redo stack is a tool
    /// error that changes nothing.
    #[tokio::test]
    async fn redo_replays_undone_steps_and_reports_both_counts() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let uncreated = server
            .redo(Parameters(RedoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(uncreated.is_error, Some(true));

        let blank = response_png(&create(&server).await);
        let first = response_png(
            &server
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                }))
                .await
                .unwrap(),
        );
        let second = response_png(
            &server
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: "1 1 正红".into(),
                    brush: None,
                }))
                .await
                .unwrap(),
        );

        // `steps: 0` is rejected before anything is replayed.
        let bad = server
            .redo(Parameters(RedoRequest { steps: Some(0) }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert!(
            tool_text(&bad).contains("大于等于 1"),
            "{}",
            tool_text(&bad)
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            0
        );

        let undone = server
            .undo(Parameters(UndoRequest { steps: Some(2) }))
            .await
            .unwrap();
        assert_eq!(response_png(&undone), blank);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            2
        );

        // `steps: 0` keeps the two replayable steps.
        let bad = server
            .redo(Parameters(RedoRequest { steps: Some(0) }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            2
        );

        // The default replays exactly one step and reports both counts.
        let one = server
            .redo(Parameters(RedoRequest { steps: None }))
            .await
            .unwrap();
        assert_ne!(one.is_error, Some(true), "{one:?}");
        assert_eq!(response_png(&one), first);
        let text = tool_text(&one).to_string();
        assert!(text.contains("已重做 1 步"), "{text}");
        assert!(text.contains("剩余可重做 1 步"), "{text}");
        assert!(text.contains("剩余可撤回 1 步"), "{text}");

        // Over-asking replays every remaining step and reports zero redo left.
        let rest = server
            .redo(Parameters(RedoRequest { steps: Some(5) }))
            .await
            .unwrap();
        assert_eq!(response_png(&rest), second);
        let text = tool_text(&rest).to_string();
        assert!(text.contains("已重做 1 步"), "{text}");
        assert!(text.contains("剩余可重做 0 步"), "{text}");
        assert!(text.contains("剩余可撤回 2 步"), "{text}");

        // Nothing replayable is a tool error, not a silent no-op.
        let empty = server
            .redo(Parameters(RedoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(empty.is_error, Some(true));
        assert!(
            tool_text(&empty).contains("没有可重做"),
            "{}",
            tool_text(&empty)
        );
    }

    /// #47: only a real undo commit (a single effective draw or a `draw_batch`
    /// that writes) and `create_canvas` drop the redo stack; zero-change calls
    /// and a rejected batch (the `abort_batch` path) keep it.
    #[tokio::test]
    async fn effective_draws_and_create_canvas_clear_redo_while_failures_keep_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let blank = response_png(&create(&server).await);
        let painted = response_png(
            &server
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: "0 0 纯黑".into(),
                    brush: None,
                }))
                .await
                .unwrap(),
        );
        let undone = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(response_png(&undone), blank);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            1
        );

        // A zero-change call records no undo step and keeps the redo step.
        let noop = server
            .flood_fill(Parameters(FloodFillRequest {
                x: 0,
                y: 0,
                color: "H2".into(),
            }))
            .await
            .unwrap();
        assert_ne!(noop.is_error, Some(true), "{noop:?}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            1
        );

        // A rejected batch rolls back through abort_batch and keeps it too.
        let bad = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![DrawOp::Line(DrawLineRequest {
                    x0: 0,
                    y0: 0,
                    x1: 1,
                    y1: 0,
                    color: "彩虹".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            1
        );

        // The step survived both failures and is still replayable.
        let replayed = server
            .redo(Parameters(RedoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(response_png(&replayed), painted);

        // A batch that writes commits one undo step and drops the redo stack.
        server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            1
        );
        let batch = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![DrawOp::Line(DrawLineRequest {
                    x0: 0,
                    y0: 0,
                    x1: 2,
                    y1: 0,
                    color: "纯黑".into(),
                    brush: None,
                })],
            }))
            .await
            .unwrap();
        assert_ne!(batch.is_error, Some(true), "{batch:?}");
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            0
        );

        // And a fresh canvas starts a new timeline with no redo history.
        server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            1
        );
        create(&server).await;
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().redo_len(),
            0
        );
        let empty = server
            .redo(Parameters(RedoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(empty.is_error, Some(true));
    }

    #[tokio::test]
    async fn uncreated_handlers_return_tool_errors() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().join("output"));
        let result = server
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 H2".into(),
                brush: None,
            }))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let result = server
            .save_image(Parameters(SaveImageRequest {
                output: ExportOutput::Pixel,
                filename: None,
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
            assert_eq!(canvas.mode(), PaletteMode::Colors24);
            assert_eq!(canvas.encode_png_8x().unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn invalid_paint_is_atomic_including_brush_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let expected = response_png(&create(&server).await);
        for (pixels, brush) in [
            ("0 0 F5 2 2 invalid".into(), Some(2)),
            ("0 0 F5 4 0 H7".into(), Some(2)),
            ("0 0 F5 1 0 H7".into(), Some(2)),
            ("0 0 F5".into(), Some(3)),
            ("0 0 F5 1".into(), None),
            ("0 0 纯白".into(), None),
            (" ".repeat(MAX_PIXEL_BYTES + 1), None),
            ("0 0 F5 ".repeat(MAX_STAMPS + 1), None),
        ] {
            let result = server
                .draw_pixels(Parameters(DrawPixelsRequest { pixels, brush }))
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
                palette: Some("invalid".into()),
                series: None,
            }))
            .await
            .unwrap();
        assert_ne!(listed.is_error, Some(true));
        let text = &listed.content[0].as_text().unwrap().text;
        assert_eq!(
            text,
            &format!(
                "当前图纸已锁定以下色表。\n{}",
                palette::format_list(PaletteMode::Colors24, None).unwrap()
            )
        );
        let painted = first
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 H7".into(),
                brush: Some(2),
            }))
            .await
            .unwrap();
        let png = response_png(&painted);
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (32, 32));
        assert_eq!(image.get_pixel(15, 15), &image::Rgb([0, 0, 0]));
        assert_eq!(
            image.get_pixel(16, 16),
            &image::Rgb(PaletteMode::Colors24.white_rgb())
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

    #[tokio::test]
    async fn fill_background_overwrites_canvas_and_undoes_once() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let missing = server
            .fill_background(Parameters(FillBackgroundRequest {
                color: "正红".into(),
            }))
            .await
            .unwrap();
        assert_eq!(missing.is_error, Some(true));
        assert!(
            missing.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("尚未创建图纸")
        );

        let blank = response_png(&create(&server).await);
        let painted = server
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 纯黑\n1 1 正红\n3 3 明黄".into(),
                brush: Some(1),
            }))
            .await
            .unwrap();
        let painted_png = response_png(&painted);
        assert_ne!(painted_png, blank);
        let before_codes = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .codes()
            .to_vec();
        let undo_before = server.canvas.lock().unwrap().as_ref().unwrap().undo_len();

        let rejected = server
            .fill_background(Parameters(FillBackgroundRequest {
                color: "彩虹".into(),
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
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            before_codes
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo_before
        );

        let filled = server
            .fill_background(Parameters(FillBackgroundRequest {
                color: "中国红".into(),
            }))
            .await
            .unwrap();
        let text = &filled.content[0].as_text().unwrap().text;
        assert!(text.contains("覆盖全部 16 个格子"));
        assert!(text.contains("改写 16 个"));
        let png = response_png(&filled);
        let img = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (32, 32));
        assert!(img.pixels().all(|pixel| pixel.0 == [0xE7, 0x00, 0x2F]));
        assert!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .all(|code| *code == Some("F5"))
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("F5")
        );
        assert!(text.contains("当前背景色为 中国红（F5）"));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo_before + 1
        );

        let same = server
            .fill_background(Parameters(FillBackgroundRequest { color: "f5".into() }))
            .await
            .unwrap();
        assert!(
            same.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("改写 0 个")
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo_before + 1
        );

        let undone = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        assert_eq!(response_png(&undone), painted_png);
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            before_codes
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("H2")
        );

        let backup = server.canvas.lock().unwrap().clone();
        let bad_batch = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![
                    DrawOp::FillBackground(FillBackgroundRequest {
                        color: "纯黑".into(),
                    }),
                    DrawOp::Line(DrawLineRequest {
                        x0: 0,
                        y0: 0,
                        x1: 1,
                        y1: 1,
                        color: "彩虹".into(),
                        brush: None,
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(bad_batch.is_error, Some(true));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            backup.as_ref().unwrap().codes()
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            backup.as_ref().unwrap().undo_len()
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            backup.as_ref().unwrap().background_code()
        );

        server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![
                    DrawOp::FillBackground(FillBackgroundRequest {
                        color: "明黄".into(),
                    }),
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: Some(1),
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            2
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("A4")
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes()[0],
            Some("H7")
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .codes()
                .iter()
                .filter(|code| **code == Some("A4"))
                .count(),
            15
        );
        let reverted = server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        assert_eq!(response_png(&reverted), painted_png);
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("H2")
        );

        server
            .create_canvas(Parameters(CreateCanvasRequest {
                background: Background::Empty,
                background_color: None,
                width: 2,
                height: 2,
                palette: Some("24".into()),
            }))
            .await
            .unwrap();
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            0
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            None
        );
        let empty_filled = server
            .fill_background(Parameters(FillBackgroundRequest {
                color: "纯黑".into(),
            }))
            .await
            .unwrap();
        assert!(
            empty_filled.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("改写 4 个")
        );
        let empty_png = response_png(&empty_filled);
        let empty_img = image::load_from_memory(&empty_png).unwrap().to_rgba8();
        assert_eq!(empty_img.dimensions(), (16, 16));
        assert!(empty_img.pixels().all(|pixel| pixel.0 == [0, 0, 0, 255]));
        assert!(
            empty_filled.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("当前背景色为 纯黑（H7）")
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("H7")
        );
        let restored = server
            .undo(Parameters(UndoRequest { steps: None }))
            .await
            .unwrap();
        let restored_img = image::load_from_memory(&response_png(&restored))
            .unwrap()
            .to_rgba8();
        assert!(restored_img.pixels().all(|pixel| pixel.0[3] == 0));
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            None
        );
    }

    #[tokio::test]
    async fn create_canvas_background_color_is_optional_and_tracks_refill() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let created = server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 2,
                height: 2,
                palette: Some("24".into()),
                background: Background::White,
                background_color: Some("正红".into()),
            }))
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true));
        assert!(
            created.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("背景为 正红（F2）")
        );
        let img = image::load_from_memory(&response_png(&created))
            .unwrap()
            .to_rgb8();
        assert!(img.pixels().all(|pixel| pixel.0 == [0xFC, 0x3D, 0x46]));
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("F2")
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            0
        );

        let white = server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 2,
                height: 2,
                palette: Some("24".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        assert!(
            white.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("背景为 雪白（H2）")
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("H2")
        );

        let rejected = server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 2,
                height: 2,
                palette: Some("24".into()),
                background: Background::White,
                background_color: Some("淡鹅黄".into()),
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
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("H2")
        );

        let conflict = server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 2,
                height: 2,
                palette: Some("24".into()),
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
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("H2")
        );

        let blank = server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 2,
                height: 2,
                palette: Some("24".into()),
                background: Background::Empty,
                background_color: Some("   ".into()),
            }))
            .await
            .unwrap();
        assert_ne!(blank.is_error, Some(true));
        assert!(
            blank.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("背景为 空格")
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            None
        );

        server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 2,
                height: 2,
                palette: Some("144".into()),
                background: Background::White,
                background_color: Some("f2".into()),
            }))
            .await
            .unwrap();
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("F2")
        );
        server
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 纯黑".into(),
                brush: Some(1),
            }))
            .await
            .unwrap();
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("F2")
        );

        let filled = server
            .fill_background(Parameters(FillBackgroundRequest {
                color: "中国红".into(),
            }))
            .await
            .unwrap();
        assert!(
            filled.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("当前背景色为 中国红（F5）")
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            Some("F5")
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
                .background_code(),
            Some("F2")
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes()[0],
            Some("H7")
        );
    }

    #[allow(clippy::too_many_arguments)] // Mirrors RegionRequest fields.
    fn region(
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        dx: Option<i32>,
        dy: Option<i32>,
        tx: Option<i32>,
        ty: Option<i32>,
    ) -> RegionRequest {
        RegionRequest {
            x0,
            y0,
            x1,
            y1,
            dx,
            dy,
            tx,
            ty,
        }
    }

    fn tool_text(result: &CallToolResult) -> &str {
        &result.content[0].as_text().unwrap().text
    }

    #[tokio::test]
    async fn region_address_requires_one_pair_and_a_canvas() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        let missing = server
            .move_region(Parameters(region(0, 0, 0, 0, Some(1), Some(0), None, None)))
            .await
            .unwrap();
        assert_eq!(missing.is_error, Some(true));
        assert!(tool_text(&missing).contains("尚未创建图纸"));
        let missing_copy = server
            .copy_region(Parameters(region(0, 0, 0, 0, None, None, Some(0), Some(0))))
            .await
            .unwrap();
        assert!(tool_text(&missing_copy).contains("尚未创建图纸"));

        create(&server).await;
        server
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 正红".into(),
                brush: Some(1),
            }))
            .await
            .unwrap();
        let before_codes = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .codes()
            .to_vec();
        let undo = server.canvas.lock().unwrap().as_ref().unwrap().undo_len();
        let background = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .background_code();

        let address = "「dx,dy」与「tx,ty」只能给一组：相对位移填 dx/dy，绝对目标填 tx/ty。";
        for (dx, dy, tx, ty) in [
            (Some(1), Some(0), Some(1), Some(0)),
            (None, None, None, None),
            (Some(1), None, None, None),
            (None, Some(0), Some(1), None),
        ] {
            for copy in [false, true] {
                let result = if copy {
                    server
                        .copy_region(Parameters(region(0, 0, 0, 0, dx, dy, tx, ty)))
                        .await
                        .unwrap()
                } else {
                    server
                        .move_region(Parameters(region(0, 0, 0, 0, dx, dy, tx, ty)))
                        .await
                        .unwrap()
                };
                assert_eq!(result.is_error, Some(true));
                assert_eq!(tool_text(&result), address);
            }
        }
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            before_codes
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            undo
        );
        assert_eq!(
            server
                .canvas
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .background_code(),
            background
        );

        let moved = server
            .move_region(Parameters(region(0, 0, 0, 0, Some(1), Some(0), None, None)))
            .await
            .unwrap();
        assert_ne!(moved.is_error, Some(true));
        assert_eq!(
            tool_text(&moved),
            "已将 (0,0)-(0,0) 的内容移动到 (1,0)-(1,0)。"
        );
        let copied = server
            .copy_region(Parameters(region(1, 0, 1, 0, None, None, Some(2), Some(0))))
            .await
            .unwrap();
        assert_eq!(
            tool_text(&copied),
            "已将 (1,0)-(1,0) 的内容复制到 (2,0)-(2,0)。"
        );
        let unchanged = server
            .move_region(Parameters(region(3, 3, 3, 3, Some(0), Some(0), None, None)))
            .await
            .unwrap();
        assert_ne!(unchanged.is_error, Some(true));
        assert_eq!(
            tool_text(&unchanged),
            "内容无变化：源区域与目标内容一致，未修改画布。"
        );
        assert!(unchanged.content[1].as_image().is_some());
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            3
        );
    }

    #[tokio::test]
    async fn draw_batch_move_region_preserves_order_and_rejects_as_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        create(&server).await;
        server
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 正红\n1 0 纯黑".into(),
                brush: Some(1),
            }))
            .await
            .unwrap();
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let batched = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![
                    DrawOp::MoveRegion(RegionRequest {
                        x0: 0,
                        y0: 0,
                        x1: 1,
                        y1: 0,
                        dx: Some(2),
                        dy: Some(0),
                        tx: None,
                        ty: None,
                    }),
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "2 0 明黄".into(),
                        brush: Some(1),
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_ne!(batched.is_error, Some(true));
        let codes = server
            .canvas
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .codes()
            .to_vec();
        assert_eq!(codes[0], Some("H2"));
        assert_eq!(codes[1], Some("H2"));
        // pixels runs after the move, so it overwrites the transplanted 正红.
        assert_eq!(codes[2], Some("A4"));
        assert_eq!(codes[3], Some("H7"));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            2
        );

        server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes()[0],
            Some("F2")
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes()[1],
            Some("H7")
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes()[2],
            Some("H2")
        );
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
            .codes()
            .to_vec();
        let bad = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![
                    DrawOp::MoveRegion(RegionRequest {
                        x0: 0,
                        y0: 0,
                        x1: 1,
                        y1: 0,
                        dx: Some(2),
                        dy: Some(0),
                        tx: None,
                        ty: None,
                    }),
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "2 0 彩虹".into(),
                        brush: Some(1),
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(bad.is_error, Some(true));
        assert!(tool_text(&bad).contains("批量第 2 步失败"));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            before
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );

        let bad_move = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![
                    DrawOp::Pixels(DrawPixelsRequest {
                        pixels: "0 0 纯黑".into(),
                        brush: Some(1),
                    }),
                    DrawOp::CopyRegion(RegionRequest {
                        x0: 0,
                        y0: 0,
                        x1: 0,
                        y1: 0,
                        dx: None,
                        dy: None,
                        tx: Some(-1),
                        ty: Some(0),
                    }),
                ],
            }))
            .await
            .unwrap();
        assert_eq!(bad_move.is_error, Some(true));
        assert!(tool_text(&bad_move).contains("目标区域越界"));
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().codes(),
            before
        );
        assert_eq!(
            server.canvas.lock().unwrap().as_ref().unwrap().undo_len(),
            1
        );
    }

    #[tokio::test]
    async fn draw_batch_failure_rolls_back_a_full_canvas_and_keeps_its_history() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                background: Background::White,
                background_color: None,
                width: 128,
                height: 128,
                palette: Some("24".into()),
            }))
            .await
            .unwrap();
        let (blank, full) = {
            let mut guard = server.canvas.lock().unwrap();
            let canvas = guard.as_mut().unwrap();
            let blank = canvas.codes();
            for i in 0..crate::canvas::MAX_UNDO {
                let update = PixelUpdate {
                    x: (i as u32) % 128,
                    y: (i as u32) / 128,
                    color: if i % 2 == 0 { "正红" } else { "纯黑" }.into(),
                };
                canvas.paint(&[update], BrushSize::One).unwrap();
            }
            assert_eq!(canvas.undo_len(), crate::canvas::MAX_UNDO);
            (blank, canvas.codes())
        };

        let failed = server
            .draw_batch(Parameters(DrawBatchRequest {
                ops: vec![
                    DrawOp::FillBackground(FillBackgroundRequest {
                        color: "明黄".into(),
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
            tool_text(&failed).contains("批量第 3 步失败，整批已拒绝"),
            "{}",
            tool_text(&failed)
        );

        {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            // Cells and the remembered background color both rolled back to
            // the pre-batch state, and the failed batch added no undo step.
            assert_eq!(canvas.codes(), full);
            assert_eq!(canvas.background_code(), Some("H2"));
            assert_eq!(canvas.undo_len(), crate::canvas::MAX_UNDO);
        }

        // The oldest snapshot is intact too: replaying all 64 steps lands on
        // the blank canvas the history started from.
        server
            .undo(Parameters(UndoRequest { steps: Some(64) }))
            .await
            .unwrap();
        let guard = server.canvas.lock().unwrap();
        let canvas = guard.as_ref().unwrap();
        assert_eq!(canvas.codes(), blank);
        assert_eq!(canvas.undo_len(), 0);
        assert_eq!(canvas.background_code(), Some("H2"));
    }

    #[tokio::test]
    async fn save_image_exports_a_light_frame_with_a_full_history() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                background: Background::Empty,
                background_color: None,
                width: 8,
                height: 8,
                palette: Some("24".into()),
            }))
            .await
            .unwrap();
        {
            let mut guard = server.canvas.lock().unwrap();
            let canvas = guard.as_mut().unwrap();
            for i in 0..crate::canvas::MAX_UNDO {
                let update = PixelUpdate {
                    x: (i as u32) % 8,
                    y: (i as u32) / 8,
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
    /// `inspect_canvas` grid-preview encode, the export-name preflight and the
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
            "spawn_blocking(move || persist_exports(&output_dir, &plan, &exports))",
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
            server.draw_line(Parameters(DrawLineRequest {
                x0: 0,
                y0: 0,
                x1: 2,
                y1: 0,
                color: "纯黑".into(),
                brush: Some(1),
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
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 纯黑".into(),
                brush: None,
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
            })),
            async {
                assert!(
                    server.canvas.try_lock().is_ok(),
                    "the canvas lock is held while an export encodes or writes"
                );
                server
                    .draw_pixels(Parameters(DrawPixelsRequest {
                        pixels: "3 3 正红".into(),
                        brush: None,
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

    /// #50: `inspect_canvas` answers with the whole-canvas summary — size, the
    /// locked palette mode, the remembered background label, the remaining
    /// undo/redo steps, the used-color count, the total bead count and the
    /// `code: count` list in locked-palette order — and appends the
    /// row/column-numbered canonical bead-code matrix when a region is given,
    /// with reversed endpoints normalized to the same rectangle.
    #[tokio::test]
    async fn inspect_canvas_reports_the_summary_and_the_region_matrix() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 4,
                height: 3,
                palette: Some("24".into()),
                background: Background::Empty,
                background_color: None,
            }))
            .await
            .unwrap();
        for pixels in ["0 0 中国红 1 0 纯黑 2 0 纯黑", "3 2 碧绿"] {
            server
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: pixels.into(),
                    brush: None,
                }))
                .await
                .unwrap();
        }
        let summary = "画布 4x3，色表 24（已锁定），背景色 空格，可撤回 2 步、可重做 0 步，已用颜色 3 种、豆子共 4 颗。\n颜色计数（按色表顺序）：H7: 2、F5: 1、B5: 1";
        let result = server
            .inspect_canvas(Parameters(InspectCanvasRequest {
                x0: None,
                y0: None,
                x1: None,
                y1: None,
                grid_preview: false,
            }))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(tool_text(&result), summary);

        let result = server
            .inspect_canvas(Parameters(InspectCanvasRequest {
                x0: Some(3),
                y0: Some(2),
                x1: Some(1),
                y1: Some(0),
                grid_preview: false,
            }))
            .await
            .unwrap();
        assert_eq!(
            tool_text(&result),
            concat!(
                "画布 4x3，色表 24（已锁定），背景色 空格，可撤回 2 步、可重做 0 步，已用颜色 3 种、豆子共 4 颗。\n",
                "颜色计数（按色表顺序）：H7: 2、F5: 1、B5: 1\n",
                "区域 (1,0)-(3,2) 逐格色号（0 基坐标、含端点、空格为 -）：\n",
                "     1   2   3\n",
                "0   H7  H7   -\n",
                "1    -   -   -\n",
                "2    -   -  B5"
            )
        );
    }

    /// #50: `inspect_canvas` is pure read-only — cells, the remembered
    /// background and both history stacks are identical before and after every
    /// call, successful or rejected — and a partial region, an out-of-canvas
    /// endpoint and a region over the 1024-cell read-back cap are tool errors
    /// that change nothing.
    #[tokio::test]
    async fn inspect_canvas_is_read_only_and_rejects_bad_regions() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 40,
                height: 32,
                palette: Some("24".into()),
                background: Background::White,
                background_color: Some("明黄".into()),
            }))
            .await
            .unwrap();
        for pixels in ["0 0 纯黑", "1 1 正红"] {
            server
                .draw_pixels(Parameters(DrawPixelsRequest {
                    pixels: pixels.into(),
                    brush: None,
                }))
                .await
                .unwrap();
        }
        server
            .undo(Parameters(UndoRequest { steps: Some(1) }))
            .await
            .unwrap();
        let snapshot = || {
            let guard = server.canvas.lock().unwrap();
            let canvas = guard.as_ref().unwrap();
            (
                canvas.frame(),
                canvas.background_label(),
                canvas.undo_len(),
                canvas.redo_len(),
            )
        };
        let before = snapshot();
        for request in [
            InspectCanvasRequest {
                x0: None,
                y0: None,
                x1: None,
                y1: None,
                grid_preview: false,
            },
            InspectCanvasRequest {
                x0: Some(1),
                y0: Some(1),
                x1: Some(4),
                y1: Some(4),
                grid_preview: false,
            },
            InspectCanvasRequest {
                x0: Some(5),
                y0: Some(5),
                x1: Some(0),
                y1: Some(0),
                grid_preview: true,
            },
        ] {
            let result = server.inspect_canvas(Parameters(request)).await.unwrap();
            assert_ne!(result.is_error, Some(true), "{result:?}");
            assert_eq!(snapshot(), before, "inspect_canvas modified the canvas");
        }
        for (request, needle) in [
            (
                InspectCanvasRequest {
                    x0: Some(1),
                    y0: None,
                    x1: Some(2),
                    y1: None,
                    grid_preview: false,
                },
                "必须 4 个全给或全省略",
            ),
            (
                InspectCanvasRequest {
                    x0: Some(0),
                    y0: Some(0),
                    x1: Some(40),
                    y1: Some(31),
                    grid_preview: false,
                },
                "越界",
            ),
            (
                InspectCanvasRequest {
                    x0: Some(0),
                    y0: Some(0),
                    x1: Some(32),
                    y1: Some(31),
                    grid_preview: true,
                },
                "1024",
            ),
        ] {
            let result = server.inspect_canvas(Parameters(request)).await.unwrap();
            assert_eq!(result.is_error, Some(true), "{result:?}");
            let text = tool_text(&result);
            assert!(text.contains(needle), "{text}");
            assert_eq!(snapshot(), before, "a rejected inspect modified the canvas");
        }
        assert!(
            tool_text(
                &server
                    .inspect_canvas(Parameters(InspectCanvasRequest {
                        x0: Some(0),
                        y0: Some(0),
                        x1: Some(32),
                        y1: Some(31),
                        grid_preview: false,
                    }))
                    .await
                    .unwrap()
            )
            .contains("缩小范围")
        );
    }

    /// #50: `grid_preview: true` attaches a PNG laid out as a labeled grid —
    /// 1px grid lines on every cell boundary and 0-based coordinate labels
    /// outside the grid, with a region preview showing its absolute
    /// coordinates — while the drawing preview and the `save_image` exports
    /// stay the grid-free 8x render and pattern sheet.
    #[tokio::test]
    async fn inspect_canvas_grid_preview_draws_a_labeled_grid_without_touching_exports() {
        let dir = tempfile::tempdir().unwrap();
        let server = PixelDraw::new(dir.path().to_path_buf());
        server
            .create_canvas(Parameters(CreateCanvasRequest {
                width: 2,
                height: 2,
                palette: Some("24".into()),
                background: Background::White,
                background_color: None,
            }))
            .await
            .unwrap();
        server
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "0 0 纯黑".into(),
                brush: None,
            }))
            .await
            .unwrap();
        let frame = {
            let guard = server.canvas.lock().unwrap();
            guard.as_ref().unwrap().frame()
        };
        let black = palette::resolve_color(PaletteMode::Colors24, "纯黑")
            .unwrap()
            .rgb;
        let white = PaletteMode::Colors24.white_rgb();

        let result = server
            .inspect_canvas(Parameters(InspectCanvasRequest {
                x0: None,
                y0: None,
                x1: None,
                y1: None,
                grid_preview: true,
            }))
            .await
            .unwrap();
        let image = image::load_from_memory(&response_png(&result))
            .unwrap()
            .to_rgb8();
        // Two 16px cells plus three 1px lines, with the label margins around
        // the grid: 28px on the left for row numbers, 20px on top for columns.
        assert_eq!((image.width(), image.height()), (63, 55));
        let grid = image.get_pixel(28, 20).0;
        assert_eq!(grid, [0x80, 0x80, 0x80], "grid corner line");
        for y in 20..55 {
            assert_eq!(image.get_pixel(45, y).0, grid, "vertical line at (45,{y})");
        }
        for x in 28..63 {
            assert_eq!(
                image.get_pixel(x, 37).0,
                grid,
                "horizontal line at ({x},37)"
            );
        }
        assert_eq!(image.get_pixel(37, 29).0, black, "bead cell fill");
        assert_eq!(image.get_pixel(54, 46).0, white, "background cell fill");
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

        // A region preview is exactly one labeled cell: absolute coordinates,
        // 1px lines and the 28/20 label margins.
        let result = server
            .inspect_canvas(Parameters(InspectCanvasRequest {
                x0: Some(0),
                y0: Some(0),
                x1: Some(0),
                y1: Some(0),
                grid_preview: true,
            }))
            .await
            .unwrap();
        let image = image::load_from_memory(&response_png(&result))
            .unwrap()
            .to_rgb8();
        assert_eq!((image.width(), image.height()), (46, 38));
        assert!(
            inked(&image, 0, 0, 46, 20),
            "no column coordinate above the region grid"
        );
        assert!(
            inked(&image, 0, 0, 28, 38),
            "no row coordinate left of the region grid"
        );

        // The grid preview never reaches the drawing preview or `save_image`.
        let saved = server
            .save_image(Parameters(SaveImageRequest {
                filename: Some("grid".into()),
                output: ExportOutput::Both,
            }))
            .await
            .unwrap();
        assert_ne!(saved.is_error, Some(true), "{saved:?}");
        assert_eq!(
            fs::read(dir.path().join("grid.png")).unwrap(),
            frame.encode_png_8x().unwrap()
        );
        assert_eq!(
            fs::read(dir.path().join("grid-pattern.png")).unwrap(),
            crate::pattern::encode_png(&frame).unwrap()
        );
        let drawn = server
            .draw_pixels(Parameters(DrawPixelsRequest {
                pixels: "1 1 纯黑".into(),
                brush: None,
            }))
            .await
            .unwrap();
        let preview = response_png(&drawn);
        let after = {
            let guard = server.canvas.lock().unwrap();
            guard.as_ref().unwrap().frame()
        };
        assert_eq!(preview, after.encode_png_8x().unwrap());
        let preview = image::load_from_memory(&preview).unwrap();
        assert_eq!((preview.width(), preview.height()), (16, 16));
    }
}
