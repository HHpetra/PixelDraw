use rmcp::schemars;
use serde::Deserialize;

use crate::canvas::{MAX_SIZE, PixelUpdate};

pub(crate) const MAX_PIXEL_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_STAMPS: usize = 65_536;
/// Upper bound on `draw_curve` path points, shared by the single tool and the
/// `draw_batch` `curve` op.
pub(crate) const MAX_CURVE_POINTS: usize = 1024;
/// Upper bound on `draw_batch` steps, shared by the runtime check in
/// `server.rs` and the `ops` schema `maxItems`.
pub(crate) const MAX_BATCH_OPS: usize = 256;
/// Whole-batch `pixels` budget: the raw `pixels` strings inside one `draw_batch`
/// may sum to at most 2 MiB, a second layer over the per-call
/// [`MAX_PIXEL_BYTES`] limit.
pub(crate) const MAX_BATCH_PIXEL_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Default, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Background {
    #[default]
    White,
    Empty,
}

#[derive(Debug, Default, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExportOutput {
    #[default]
    Pixel,
    Pattern,
    Both,
}

impl ExportOutput {
    /// The lowercase wire value (`pixel` / `pattern` / `both`), used by the
    /// `save_image` success message so it never echoes the Rust `Debug`
    /// spelling (`Pixel` / `Both`).
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ExportOutput::Pixel => "pixel",
            ExportOutput::Pattern => "pattern",
            ExportOutput::Both => "both",
        }
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateCanvasRequest {
    /// 图纸宽度（像素），范围 1..=128
    #[schemars(range(min = 1, max = MAX_SIZE))]
    pub(crate) width: u32,
    /// 图纸高度（像素），范围 1..=128
    #[schemars(range(min = 1, max = MAX_SIZE))]
    pub(crate) height: u32,
    /// 色表模式：`24`、`144` 或 `221`。省略则默认 `221`。创建后锁定，绘制中途不可更改。
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["24", "144", "221"]))]
    pub(crate) palette: Option<String>,
    /// 背景：white（默认，H2 白豆）或 empty（空格，不放豆）。
    #[serde(default)]
    pub(crate) background: Background,
    /// 可选背景颜色（当前色表的中文名或 MARD 色号）。省略则沿用 background。指定后整张铺该色豆，并记为当前背景色。不能与 background 为 empty 同时使用。
    #[serde(default)]
    pub(crate) background_color: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListColorsRequest {
    /// 未创建图纸时指定要列出的色表：`24`、`144` 或 `221`，默认 `221`。已有图纸时忽略此参数，列出当前锁定色表。
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["24", "144", "221"]))]
    pub(crate) palette: Option<String>,
    /// 可选 MARD 色系过滤：`A`、`B`、`C`、`D`、`E`、`F`、`G`、`H`、`M` 之一，忽略首尾空白、大小写不敏感，只列出该色系的颜色（每行为「中文名 色号 #RRGGBB」）；省略则列出全部。非法值（如 `Z`、空串）返回工具错误并列出合法色系。
    #[serde(default)]
    #[schemars(
        with = "String",
        extend("enum" = ["A", "B", "C", "D", "E", "F", "G", "H", "M"])
    )]
    pub(crate) series: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawPixelsRequest {
    /// 全部像素写成一个字符串：`x y 颜色` 三元组，可用空格或换行分隔。例如 `0 0 正红 0 1 纯黑`。最多 1 MiB（1048576 字节）、65536 个落点。任一非法则整批拒绝。
    pub(crate) pixels: String,
    /// 笔刷大小：`1`、`2`、`4` 或 `8`，默认 `1`。落点必须对齐到笔刷网格，并一次涂满 size×size 方块。
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawLineRequest {
    /// 起点 X，必须在图纸范围内
    pub(crate) x0: u32,
    /// 起点 Y
    pub(crate) y0: u32,
    /// 终点 X
    pub(crate) x1: u32,
    /// 终点 Y
    pub(crate) y1: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// 线宽笔刷：1、2、4 或 8，默认 1。按画笔大小加粗，不要求网格对齐。
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawRectRequest {
    /// 对角起点 X（可大于 x1，自动归一化）
    pub(crate) x0: u32,
    /// 对角起点 Y
    pub(crate) y0: u32,
    /// 对角终点 X
    pub(crate) x1: u32,
    /// 对角终点 Y
    pub(crate) y1: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// true 为填充，false 为描边
    pub(crate) fill: bool,
    /// 描边时的线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawTriangleRequest {
    /// 顶点 A 的 X，必须在图纸内
    pub(crate) x0: u32,
    /// 顶点 A 的 Y
    pub(crate) y0: u32,
    /// 顶点 B 的 X
    pub(crate) x1: u32,
    /// 顶点 B 的 Y
    pub(crate) y1: u32,
    /// 顶点 C 的 X
    pub(crate) x2: u32,
    /// 顶点 C 的 Y
    pub(crate) y2: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// true 为填充，false 为描边
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawCircleRequest {
    /// 占据方形的左上角 X，必须在图纸内；右侧超出部分裁剪
    pub(crate) x: u32,
    /// 占据方形的左上角 Y，必须在图纸内；下方超出部分裁剪
    pub(crate) y: u32,
    /// 直径（格子数），必须 ≥ 1；超过 512 按 512。圆占据 diameter×diameter 格
    #[schemars(range(min = 1))]
    pub(crate) diameter: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawEllipseRequest {
    /// 占据矩形的左上角 X，必须在图纸内；右侧超出部分裁剪
    pub(crate) x: u32,
    /// 占据矩形的左上角 Y，必须在图纸内；下方超出部分裁剪
    pub(crate) y: u32,
    /// 宽度（格子数），必须 ≥ 1；超过 512 按 512
    #[schemars(range(min = 1))]
    pub(crate) width: u32,
    /// 高度（格子数），必须 ≥ 1；超过 512 按 512。宽高相等时与同直径的圆逐格相同
    #[schemars(range(min = 1))]
    pub(crate) height: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawDiamondRequest {
    /// 中心格 X，必须在图纸内。不是左上角锚点；越过边缘的部分裁剪
    pub(crate) cx: u32,
    /// 中心格 Y，必须在图纸内。不是左上角锚点；越过边缘的部分裁剪
    pub(crate) cy: u32,
    /// 水平菱形半轴（从中心格向一侧的格数）。宽度为 2*rx+1。超过 255 按 255。不是已废止的椭圆 rx
    pub(crate) rx: u32,
    /// 垂直菱形半轴（从中心格向一侧的格数）。高度为 2*ry+1。超过 255 按 255。不是已废止的椭圆 ry
    pub(crate) ry: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawMotifRequest {
    /// 图形名。32 个预置小图形之一；骰子面再用 face 选 1–6。完整清单见工具描述
    pub(crate) name: String,
    /// 占据矩形（放大后即放大矩形）的左上角 X，必须在图纸内；右侧超出部分裁剪
    pub(crate) x: u32,
    /// 占据矩形的左上角 Y，必须在图纸内；下方超出部分裁剪
    pub(crate) y: u32,
    /// 一种规范化色号（当前色表的中文名或 MARD 色号）。用 - 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// 逐格放大倍数，1–8 的整数。省略表示 1。显式 null 非法。每一占用格铺成 scale×scale 实心方块
    #[serde(default, deserialize_with = "deserialize_motif_scale")]
    #[schemars(with = "u32", range(min = 1, max = 8))]
    pub(crate) scale: Option<u32>,
    /// 仅「骰子面」接受，取 1–6。省略表示不指定。显式 null 仍算传入，非法
    #[serde(default, deserialize_with = "deserialize_motif_face")]
    #[schemars(with = "u32", range(min = 1, max = 6))]
    pub(crate) face: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawCurveRequest {
    /// 路径点列表，每项为 [x, y]，至少 2 个点、最多 1024 个点，且都必须在图纸内。
    /// 2 点画直线；3 点为二次贝塞尔（中点为控制点）；4 点为三次贝塞尔（中间两点为控制点）；5 点及以上为过点平滑样条（Catmull-Rom，曲线经过每个点）。
    // `minItems` 2 mirrors `Canvas::paint_curve`'s "at least 2 path points"
    // rejection and `maxItems` reads `MAX_CURVE_POINTS` directly, so neither
    // bound can drift from the runtime limit (locked in `mod tests`).
    #[schemars(extend("minItems" = 2, "maxItems" = MAX_CURVE_POINTS))]
    pub(crate) points: Vec<[u32; 2]>,
    /// 规范化色号（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// 线宽笔刷 1/2/4/8，默认 1。从落点向右下扩展 N×N（与 draw_pixels 一致），坐标不必对齐网格。
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Default, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UndoRequest {
    /// 撤回步数，必须是大于等于 1 的整数，默认 1。每次成功的绘制工具调用记为一步；draw_batch 整批记为一步。
    #[serde(default)]
    #[schemars(with = "u32", range(min = 1))]
    pub(crate) steps: Option<u32>,
}

#[derive(Debug, Default, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RedoRequest {
    /// 重做步数，必须是大于等于 1 的整数，默认 1。重做最近被 undo 撤回的步骤，一并恢复格子与记住的背景色；超出可用步数时重做全部可用步骤。
    #[serde(default)]
    #[schemars(with = "u32", range(min = 1))]
    pub(crate) steps: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FloodFillRequest {
    /// 种子点 X，必须在图纸范围内
    pub(crate) x: u32,
    /// 种子点 Y
    pub(crate) y: u32,
    /// 填充颜色；替换与种子点相连的同色号区域（四连通），空格与白豆分开处理；可用 - 清为空格
    pub(crate) color: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FillBackgroundRequest {
    /// 背景颜色（当前色表的中文名或 MARD 色号）。覆盖整张图纸的每一个格子。
    pub(crate) color: String,
}

/// The single `replace_color` request and the `draw_batch` `replace_color` op
/// payload (the op wraps this very struct).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplaceColorRequest {
    /// 要替换的源颜色：当前色表的中文名、MARD 色号，或 -（空格，不是 H2 白豆）。只替换该目标的格子，空格与 H2 白豆分开处理
    pub(crate) from: String,
    /// 替换成的目标颜色：当前色表的中文名、MARD 色号，或 -（清为空格，不是 H2 白豆）
    pub(crate) to: String,
    /// 可选区域起点 X，含端点，可大于 x1，自动归一化。x0/y0/x1/y1 必须 4 个全给或全省略，省略时替换整张图纸
    #[serde(default)]
    pub(crate) x0: Option<u32>,
    /// 可选区域起点 Y。与 x0/x1/y1 同时给出或同时省略
    #[serde(default)]
    pub(crate) y0: Option<u32>,
    /// 可选区域终点 X。与 x0/y0/y1 同时给出或同时省略
    #[serde(default)]
    pub(crate) x1: Option<u32>,
    /// 可选区域终点 Y。与 x0/y0/x1 同时给出或同时省略
    #[serde(default)]
    pub(crate) y1: Option<u32>,
}

/// The single `flip_region` request and the `draw_batch` `flip_region` op
/// payload (the op wraps this very struct).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FlipRegionRequest {
    /// 区域起点 X，含端点，可大于 x1，自动归一化；两个端点都必须在图纸内
    pub(crate) x0: u32,
    /// 区域起点 Y。空格与豆子一起翻转
    pub(crate) y0: u32,
    /// 区域终点 X
    pub(crate) x1: u32,
    /// 区域终点 Y
    pub(crate) y1: u32,
    /// 翻转轴向：`horizontal` 沿垂直中轴左右翻转、`vertical` 沿水平中轴上下翻转（忽略首尾空白、大小写不敏感）
    #[schemars(with = "String", extend("enum" = ["horizontal", "vertical"]))]
    pub(crate) axis: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegionRequest {
    /// 源区域起点 X，含端点，可大于 x1，自动归一化
    pub(crate) x0: u32,
    /// 源区域起点 Y
    pub(crate) y0: u32,
    /// 源区域终点 X
    pub(crate) x1: u32,
    /// 源区域终点 Y
    pub(crate) y1: u32,
    /// 相对位移 X，可负。与 tx/ty 互斥，必须且只能给一组。
    #[serde(default)]
    pub(crate) dx: Option<i32>,
    /// 相对位移 Y，可负。与 tx/ty 互斥。
    #[serde(default)]
    pub(crate) dy: Option<i32>,
    /// 目标区域左上角绝对 X。与 dx/dy 互斥。
    #[serde(default)]
    pub(crate) tx: Option<i32>,
    /// 目标区域左上角绝对 Y。与 dx/dy 互斥。
    #[serde(default)]
    pub(crate) ty: Option<i32>,
}

/// The read-only `inspect_canvas` request: an optional inclusive region and the
/// grid-preview toggle.
#[derive(Debug, Default, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct InspectCanvasRequest {
    /// 可选区域起点 X，0 基坐标、含端点。x0/y0/x1/y1 必须 4 个全给或全省略（部分给出报错），省略时只返回整图概览；反序端点自动归一化。范围 0..=127，面积最多 1024 格，超限报错并提示缩小范围
    #[serde(default)]
    #[schemars(with = "u32", range(min = 0, max = MAX_SIZE - 1))]
    pub(crate) x0: Option<u32>,
    /// 可选区域起点 Y。与 x0/x1/y1 同时给出或同时省略
    #[serde(default)]
    #[schemars(with = "u32", range(min = 0, max = MAX_SIZE - 1))]
    pub(crate) y0: Option<u32>,
    /// 可选区域终点 X。与 x0/y0/y1 同时给出或同时省略
    #[serde(default)]
    #[schemars(with = "u32", range(min = 0, max = MAX_SIZE - 1))]
    pub(crate) x1: Option<u32>,
    /// 可选区域终点 Y。与 x0/y0/x1 同时给出或同时省略
    #[serde(default)]
    #[schemars(with = "u32", range(min = 0, max = MAX_SIZE - 1))]
    pub(crate) y1: Option<u32>,
    /// 是否附加带 1px 细网格线与外围 0 基坐标标注的 PNG 预览，默认 false。给定区域时预览该区域并标注绝对坐标，省略时预览全图；只供查看，不影响普通绘制预览与 save_image 导出
    #[serde(default)]
    #[schemars(extend("default" = false))]
    pub(crate) grid_preview: bool,
}

/// One drawing step inside `draw_batch`. Discriminated by `type`.
// Each variant wraps the matching single-tool request struct, so a drawing
// operation's parameter set is declared exactly once and the two layers can
// never drift. Measured serde behaviour (locked in `mod tests`): with
// `tag = "type"` the tag is consumed by the enum and never reaches the
// payload, and the container-level `deny_unknown_fields` does NOT apply to
// newtype payloads — strict rejection comes from each request struct's own
// `#[serde(deny_unknown_fields)]`, which rejects unknown fields with the same
// error text as the single-tool path.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DrawOp {
    /// 直线
    Line(DrawLineRequest),
    /// 矩形，fill 为 true 填充、false 描边
    Rect(DrawRectRequest),
    /// 三角形
    Triangle(DrawTriangleRequest),
    /// 圆。左上角 (x,y) 与直径 diameter（≥1，超过 512 按 512）
    Circle(DrawCircleRequest),
    /// 椭圆。左上角 (x,y)，宽 width、高 height（≥1，超过 512 按 512）
    Ellipse(DrawEllipseRequest),
    /// 像素菱形。中心格 (cx, cy) 与菱形半轴 rx、ry（宽高为 2*r+1，超过 255 按 255）
    Diamond(DrawDiamondRequest),
    /// 曲线：points 为 [x,y] 列表；2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点过点平滑样条
    Curve(DrawCurveRequest),
    /// 油漆桶
    FloodFill(FloodFillRequest),
    /// 填充背景：用 color 覆盖每一个格子，强行替换已有内容
    FillBackground(FillBackgroundRequest),
    /// 无状态换色：把 from 目标的格子整图或区域内替换为 to，不改变记住的背景色
    ReplaceColor(ReplaceColorRequest),
    /// 无状态区域镜像：把含端点矩形区域（含空格）沿 axis 指定的中轴原地镜像，不改变记住的背景色
    FlipRegion(FlipRegionRequest),
    /// 移动区域：源矩形整块搬到目标，源区域改回当前背景色
    MoveRegion(RegionRequest),
    /// 复制区域：源矩形整块覆盖目标，源区域保留
    CopyRegion(RegionRequest),
    /// 与 draw_pixels 相同的点阵/方块笔刷落点
    Pixels(DrawPixelsRequest),
    /// 小图形。左上角 (x,y)，scale 1–8 默认 1；face 仅骰子面
    Motif(DrawMotifRequest),
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawBatchRequest {
    /// 有序绘制操作；按数组顺序执行。任一步失败则整批拒绝、画布不变。最多 256 步。所有 pixels 操作累计的原始字节数不超过 2 MiB（2097152 字节）、总落点数不超过 65536，超出时执行前整批拒绝。
    // `maxItems` reads `MAX_BATCH_OPS` directly so the schema cannot drift from
    // the runtime cap in `server.rs` (locked in `mod tests`).
    #[schemars(extend("minItems" = 1, "maxItems" = MAX_BATCH_OPS))]
    pub(crate) ops: Vec<DrawOp>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveImageRequest {
    /// 可选文件名，例如 `cat.png`，不填则按时间戳自动命名。不覆盖已有文件。仅允许 ASCII 字母、数字、点、下划线和连字符；禁止路径、空名、尾点、空主干名（`.png`、`..png`）、以 `.` 或 `-` 开头的名字（`.hidden.png`、`-a.png`）、Windows 设备名，补全 .png 后最多 200 字节。自动命名重名时最多尝试 100 个数字后缀；`both` 的后缀插在 `-pattern` 之前（`<base>-<n>.png` + `<base>-<n>-pattern.png`）。
    pub(crate) filename: Option<String>,
    /// pixel（默认）：8 倍像素画；pattern：四边序号、逐格色号、计数线与色号数量图例的 PNG；both：两者。
    #[serde(default)]
    pub(crate) output: ExportOutput,
}

fn deserialize_motif_scale<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_integer(deserializer, 1, 8, "scale")
}

fn deserialize_motif_face<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_integer(deserializer, 1, 6, "face")
}

/// Present optional integers. Omission is handled by `#[serde(default)]` and
/// never reaches here. JSON `null` is present and rejected, as are non-integers
/// and values outside `min..=max`.
fn deserialize_bounded_integer<'de, D>(
    deserializer: D,
    min: u32,
    max: u32,
    field: &'static str,
) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Bounded {
        min: u32,
        max: u32,
        field: &'static str,
    }

    impl<'de> serde::de::Visitor<'de> for Bounded {
        type Value = Option<u32>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                formatter,
                "an integer from {} to {} for {}",
                self.min, self.max, self.field
            )
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
            let value = u32::try_from(value).map_err(E::custom)?;
            if (self.min..=self.max).contains(&value) {
                Ok(Some(value))
            } else {
                Err(E::custom(format!(
                    "{field} 必须是 {min} 到 {max} 的整数，当前为 {value}。",
                    field = self.field,
                    min = self.min,
                    max = self.max
                )))
            }
        }

        fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
            if value < 0 {
                return Err(E::custom(format!(
                    "{field} 必须是 {min} 到 {max} 的整数，当前为 {value}。",
                    field = self.field,
                    min = self.min,
                    max = self.max
                )));
            }
            self.visit_u64(value as u64)
        }

        fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
            Err(E::custom(format!(
                "{field} 必须是 {min} 到 {max} 的整数，当前为小数 {value}。",
                field = self.field,
                min = self.min,
                max = self.max
            )))
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Err(E::custom(format!(
                "{field} 必须是 {min} 到 {max} 的整数，当前为字符串「{value}」。",
                field = self.field,
                min = self.min,
                max = self.max
            )))
        }

        fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
            Err(E::custom(format!(
                "{field} 必须是 {min} 到 {max} 的整数，当前为布尔值 {value}。",
                field = self.field,
                min = self.min,
                max = self.max
            )))
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Err(E::custom(format!(
                "{field} 不能为 null。省略该字段；传入时必须是 {min} 到 {max} 的整数。",
                field = self.field,
                min = self.min,
                max = self.max
            )))
        }
    }

    deserializer.deserialize_any(Bounded { min, max, field })
}

/// Parse `x y color` triplets separated by any whitespace, including newlines.
pub(crate) fn parse_pixels(raw: &str) -> Result<Vec<PixelUpdate>, String> {
    if raw.len() > MAX_PIXEL_BYTES {
        return Err("像素字符串不能超过 1 MiB（1048576 字节）".into());
    }
    let tokens: Vec<&str> = raw.split_whitespace().take(MAX_STAMPS * 3 + 1).collect();
    if tokens.len() > MAX_STAMPS * 3 {
        return Err("每次最多允许 65536 个落点".into());
    }
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    if !tokens.len().is_multiple_of(3) {
        return Err(format!(
            "像素字符串格式无效：应为「x y 颜色」三元组（可用空格或换行分隔），当前有 {} 个词，不是 3 的倍数。",
            tokens.len()
        ));
    }
    let mut updates = Vec::with_capacity(tokens.len() / 3);
    for &[x_raw, y_raw, color] in tokens.as_chunks::<3>().0 {
        let x = x_raw
            .parse::<u32>()
            .map_err(|_| format!("无效的 X 坐标「{}」，必须是非负整数。", x_raw))?;
        let y = y_raw
            .parse::<u32>()
            .map_err(|_| format!("无效的 Y 坐标「{}」，必须是非负整数。", y_raw))?;
        updates.push(PixelUpdate {
            x,
            y,
            color: color.to_string(),
        });
    }
    Ok(updates)
}

/// One `pixels` payload parsed up front: either its updates or the untouched
/// [`parse_pixels`] message, kept so execution can report a malformed payload
/// at its own op position with the original wording.
pub(crate) type ParsedPixels = Result<Vec<PixelUpdate>, String>;

/// Aggregate `pixels` budget of one `draw_batch`, checked before the first op
/// runs. The per-call [`MAX_PIXEL_BYTES`] / [`MAX_STAMPS`] limits stay a
/// separate layer with their own messages.
#[derive(Debug)]
pub(crate) enum BatchPixelsBudget {
    /// Summed byte length of every `pixels` string exceeded
    /// [`MAX_BATCH_PIXEL_BYTES`].
    Bytes(usize),
    /// Summed parsed stamps of every `pixels` string exceeded [`MAX_STAMPS`].
    Stamps(usize),
}

impl BatchPixelsBudget {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Bytes(total) => format!(
                "整批 pixels 预算超限：所有 pixels 操作累计的原始字节数不能超过 2 MiB（{MAX_BATCH_PIXEL_BYTES} 字节），当前 {total} 字节。执行前整批拒绝，画布不变。"
            ),
            Self::Stamps(total) => format!(
                "整批 pixels 预算超限：所有 pixels 操作累计的落点数不能超过 {MAX_STAMPS}，当前 {total} 个落点。执行前整批拒绝，画布不变。"
            ),
        }
    }
}

/// `draw_batch` pre-execution pass over its `pixels` ops: enforce the aggregate
/// budgets — [`MAX_BATCH_PIXEL_BYTES`] raw bytes summed over every `pixels`
/// string and [`MAX_STAMPS`] stamps summed over every parsed triplet — before
/// the first op runs. The byte budget is checked first and needs no parsing, so
/// an over-budget batch never allocates a parse result; the stamp budget is
/// checked while parsing, short-circuiting on the op that crosses it. The result
/// aligns with `ops`: `None` marks a non-`pixels` op and each `Some` carries that
/// payload's parse outcome, so execution reuses this parse instead of tokenizing
/// twice and still reports a malformed payload in op order with the original
/// message (a payload that fails to parse contributes no triplets, and the batch
/// is rejected at that op anyway).
pub(crate) fn parse_batch_pixels(
    ops: &[DrawOp],
) -> Result<Vec<Option<ParsedPixels>>, BatchPixelsBudget> {
    // Pass 1 sums the raw byte lengths only. Measuring needs no tokenizing, so
    // an over-budget batch is rejected before a single `parse_pixels` allocation
    // happens — the old order allocated every payload first and checked after.
    let mut bytes = 0usize;
    for op in ops {
        if let DrawOp::Pixels(DrawPixelsRequest { pixels, .. }) = op {
            bytes += pixels.len();
        }
    }
    if bytes > MAX_BATCH_PIXEL_BYTES {
        return Err(BatchPixelsBudget::Bytes(bytes));
    }

    // Pass 2 parses each payload exactly once and short-circuits the stamp
    // budget on the op that crosses it, instead of finishing the whole batch
    // first. The reported total is therefore the running sum at the crossing
    // op, which is always above the cap by at least one.
    let mut stamps = 0usize;
    let mut parsed = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            DrawOp::Pixels(DrawPixelsRequest { pixels, .. }) => {
                let outcome = parse_pixels(pixels);
                if let Ok(updates) = &outcome {
                    stamps += updates.len();
                    if stamps > MAX_STAMPS {
                        return Err(BatchPixelsBudget::Stamps(stamps));
                    }
                }
                parsed.push(Some(outcome));
            }
            _ => parsed.push(None),
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::canvas::{BrushSize, Canvas};
    use crate::palette::PaletteMode;

    #[test]
    fn defaults_and_invalid_output_are_typed() {
        let req: SaveImageRequest = serde_json::from_str("{}").unwrap();
        assert!(matches!(req.output, ExportOutput::Pixel));
        assert!(serde_json::from_str::<SaveImageRequest>(r#"{"output":"unknown"}"#).is_err());
        let req: CreateCanvasRequest = serde_json::from_str(r#"{"width":1,"height":1}"#).unwrap();
        assert!(matches!(req.background, Background::White));
        assert!(req.background_color.is_none());
        let req: CreateCanvasRequest =
            serde_json::from_str(r#"{"width":1,"height":1,"background_color":"正红"}"#).unwrap();
        assert!(matches!(req.background, Background::White));
        assert_eq!(req.background_color.as_deref(), Some("正红"));
        assert!(
            serde_json::from_str::<CreateCanvasRequest>(
                r#"{"width":1,"height":1,"background":"unknown"}"#
            )
            .is_err()
        );
        let op: DrawOp =
            serde_json::from_str(r#"{"type":"fill_background","color":"正红"}"#).unwrap();
        assert!(
            matches!(op, DrawOp::FillBackground(FillBackgroundRequest { color }) if color == "正红")
        );
    }

    #[test]
    fn circle_and_ellipse_reject_old_and_missing_parameters() {
        let circle: DrawCircleRequest =
            serde_json::from_str(r#"{"x":1,"y":2,"diameter":4,"color":"纯黑","fill":true}"#)
                .unwrap();
        assert_eq!((circle.x, circle.y, circle.diameter), (1, 2, 4));
        assert!(circle.brush.is_none());
        let ellipse: DrawEllipseRequest = serde_json::from_str(
            r#"{"x":0,"y":0,"width":3,"height":5,"color":"纯黑","fill":false,"brush":2}"#,
        )
        .unwrap();
        assert_eq!(
            (ellipse.width, ellipse.height, ellipse.brush),
            (3, 5, Some(2))
        );

        for json in [
            r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"cx":1}"#,
            r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"cy":1}"#,
            r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"radius":1}"#,
            r#"{"cx":1,"cy":1,"radius":2,"color":"纯黑","fill":true}"#,
            r#"{"x":0,"y":0,"color":"纯黑","fill":true}"#,
            r#"{"x":0,"y":0,"diameter":-1,"color":"纯黑","fill":true}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawCircleRequest>(json).is_err(),
                "{json}"
            );
        }
        for json in [
            r#"{"x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"rx":1}"#,
            r#"{"x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"ry":1}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":1,"color":"纯黑","fill":true}"#,
            r#"{"x":0,"y":0,"width":4,"color":"纯黑","fill":true}"#,
            r#"{"x":0,"y":0,"width":4,"height":-2,"color":"纯黑","fill":true}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawEllipseRequest>(json).is_err(),
                "{json}"
            );
        }
        assert!(serde_json::from_str::<DrawOp>(
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"radius":1}"#
        )
        .is_err());
        assert!(serde_json::from_str::<DrawOp>(
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"cx":0}"#
        )
        .is_err());
        assert!(
            serde_json::from_str::<DrawOp>(
                r#"{"type":"circle","cx":0,"cy":0,"radius":2,"color":"纯黑","fill":true}"#
            )
            .is_err()
        );
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"circle","x":1,"y":2,"diameter":8,"color":"纯黑","fill":false}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Circle(DrawCircleRequest {
                x: 1,
                y: 2,
                diameter: 8,
                fill: false,
                ..
            })
        ));
    }

    #[test]
    fn diamond_rejects_unknown_fields_and_keeps_half_axes() {
        let diamond: DrawDiamondRequest = serde_json::from_str(
            r#"{"cx":3,"cy":4,"rx":2,"ry":5,"color":"纯黑","fill":true,"brush":2}"#,
        )
        .unwrap();
        assert_eq!(
            (
                diamond.cx,
                diamond.cy,
                diamond.rx,
                diamond.ry,
                diamond.brush
            ),
            (3, 4, 2, 5, Some(2))
        );
        for json in [
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"x":0}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"y":0}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"width":5}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"height":5}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"diameter":5}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"radius":2}"#,
            r#"{"x":0,"y":0,"width":5,"height":5,"color":"纯黑","fill":true}"#,
            r#"{"cx":1,"cy":1,"color":"纯黑","fill":true}"#,
            r#"{"cx":1,"cy":1,"rx":-1,"ry":2,"color":"纯黑","fill":true}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawDiamondRequest>(json).is_err(),
                "{json}"
            );
        }
        assert!(serde_json::from_str::<DrawOp>(
            r#"{"type":"diamond","cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"width":4}"#
        )
        .is_err());
        assert!(serde_json::from_str::<DrawOp>(
            r#"{"type":"diamond","cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"radius":1}"#
        )
        .is_err());
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"diamond","cx":4,"cy":5,"rx":0,"ry":3,"color":"纯黑","fill":false}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Diamond(DrawDiamondRequest {
                cx: 4,
                cy: 5,
                rx: 0,
                ry: 3,
                fill: false,
                ..
            })
        ));
    }

    #[test]
    fn motif_rejects_unknown_fields_and_defaults_scale() {
        let motif: DrawMotifRequest =
            serde_json::from_str(r#"{"name":"十字","x":1,"y":2,"color":"纯黑"}"#).unwrap();
        assert_eq!(motif.name, "十字");
        assert_eq!((motif.x, motif.y), (1, 2));
        assert!(motif.scale.is_none());
        assert!(motif.face.is_none());
        let dice: DrawMotifRequest =
            serde_json::from_str(r#"{"name":"骰子面","x":0,"y":0,"color":"-","scale":3,"face":6}"#)
                .unwrap();
        assert_eq!((dice.scale, dice.face), (Some(3), Some(6)));
        for json in [
            r#"{"name":"十字","x":0,"y":0,"color":"纯黑","brush":1}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"纯黑","fill":true}"#,
            r#"{"x":0,"y":0,"color":"纯黑"}"#,
            r#"{"name":"十字","y":0,"color":"纯黑"}"#,
            r#"{"name":"十字","x":-1,"y":0,"color":"纯黑"}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawMotifRequest>(json).is_err(),
                "{json}"
            );
        }
        assert!(
            serde_json::from_str::<DrawOp>(
                r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"纯黑","brush":2}"#
            )
            .is_err()
        );
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"motif","name":"骰子面","x":4,"y":5,"color":"H7","face":1}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Motif(DrawMotifRequest {
                ref name,
                x: 4,
                y: 5,
                face: Some(1),
                scale: None,
                ..
            }) if name == "骰子面"
        ));

        let scaled: DrawMotifRequest =
            serde_json::from_str(r#"{"name":"斜线-短","x":0,"y":0,"color":"H7","scale":8}"#)
                .unwrap();
        assert_eq!(scaled.scale, Some(8));
        assert!(scaled.face.is_none());
        let dice_face: DrawOp = serde_json::from_str(
            r#"{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":6,"scale":1}"#,
        )
        .unwrap();
        assert!(matches!(
            dice_face,
            DrawOp::Motif(DrawMotifRequest {
                face: Some(6),
                scale: Some(1),
                ..
            })
        ));

        for json in [
            r#"{"name":"十字","x":0,"y":0,"color":"H7","scale":null}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"H7","scale":0}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"H7","scale":9}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"H7","scale":-1}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"H7","scale":1.5}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"H7","scale":"2"}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"H7","scale":true}"#,
            r#"{"name":"十字","x":0,"y":0,"color":"H7","face":null}"#,
            r#"{"name":"骰子面","x":0,"y":0,"color":"H7","face":null}"#,
            r#"{"name":"骰子面","x":0,"y":0,"color":"H7","face":0}"#,
            r#"{"name":"骰子面","x":0,"y":0,"color":"H7","face":7}"#,
            r#"{"name":"骰子面","x":0,"y":0,"color":"H7","face":-1}"#,
            r#"{"name":"骰子面","x":0,"y":0,"color":"H7","face":1.5}"#,
            r#"{"name":"骰子面","x":0,"y":0,"color":"H7","face":"6"}"#,
            r#"{"name":"骰子面","x":0,"y":0,"color":"H7","face":false}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawMotifRequest>(json).is_err(),
                "{json}"
            );
        }
        // face 1 on 十字 is a legal integer; the name check happens later.
        let stray: DrawMotifRequest =
            serde_json::from_str(r#"{"name":"十字","x":0,"y":0,"color":"H7","face":1}"#).unwrap();
        assert_eq!(stray.face, Some(1));
        for json in [
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":null}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":0}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":9}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":-1}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":1.5}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":"8"}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":false}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","face":null}"#,
            r#"{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":null}"#,
            r#"{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":0}"#,
            r#"{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":9}"#,
            r#"{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":1.5}"#,
            r#"{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":"1"}"#,
            r#"{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":true}"#,
        ] {
            assert!(serde_json::from_str::<DrawOp>(json).is_err(), "{json}");
        }

        let request = serde_json::to_value(schemars::schema_for!(DrawMotifRequest)).unwrap();
        assert_optional_integer(&request, "scale", 1, 8);
        assert_optional_integer(&request, "face", 1, 6);
        let op = serde_json::to_value(schemars::schema_for!(DrawOp)).unwrap();
        assert_optional_integer(&op, "scale", 1, 8);
        assert_optional_integer(&op, "face", 1, 6);
    }

    fn assert_optional_integer(schema: &serde_json::Value, name: &str, min: i64, max: i64) {
        let owner = find_properties_with(schema, name)
            .unwrap_or_else(|| panic!("{name} missing from {schema}"));
        let field = &owner["properties"][name];
        assert_eq!(field["type"], "integer", "{name}: {field}");
        assert!(
            field.get("type").and_then(|ty| ty.as_array()).is_none(),
            "{name} must not be nullable: {field}"
        );
        assert_eq!(field["minimum"], min, "{name}: {field}");
        assert_eq!(field["maximum"], max, "{name}: {field}");
        if let Some(required) = owner["required"].as_array() {
            assert!(
                required.iter().all(|item| item != name),
                "{name} should be optional in {required:?}"
            );
        }
    }

    fn find_properties_with<'a>(
        schema: &'a serde_json::Value,
        name: &str,
    ) -> Option<&'a serde_json::Value> {
        match schema {
            serde_json::Value::Object(map) => {
                if map
                    .get("properties")
                    .and_then(|props| props.get(name))
                    .is_some()
                {
                    return Some(schema);
                }
                map.values()
                    .find_map(|child| find_properties_with(child, name))
            }
            serde_json::Value::Array(items) => items
                .iter()
                .find_map(|child| find_properties_with(child, name)),
            _ => None,
        }
    }

    #[test]
    fn parse_pixels_enforces_byte_and_stamp_limits() {
        assert!(parse_pixels(&" ".repeat(MAX_PIXEL_BYTES)).is_ok());
        assert!(parse_pixels(&" ".repeat(MAX_PIXEL_BYTES + 1)).is_err());
        assert!(parse_pixels(&"　".repeat(MAX_PIXEL_BYTES / 3 + 1)).is_err());
        assert_eq!(
            parse_pixels(&"0 0 H2 ".repeat(MAX_STAMPS)).unwrap().len(),
            MAX_STAMPS
        );
        assert!(parse_pixels(&"0 0 H2 ".repeat(MAX_STAMPS + 1)).is_err());
    }

    #[test]
    fn parse_pixels_accepts_spaces_and_newlines() {
        let one_line = parse_pixels("0 0 正红 0 1 纯黑 2 0 正红").unwrap();
        let multiline = parse_pixels("0 0 正红\n0 1 纯黑\r\n2 0 正红").unwrap();
        let mixed = parse_pixels("0 0 正红\n0 1 纯黑 2 0 正红").unwrap();
        let expected = vec![
            PixelUpdate {
                x: 0,
                y: 0,
                color: "正红".into(),
            },
            PixelUpdate {
                x: 0,
                y: 1,
                color: "纯黑".into(),
            },
            PixelUpdate {
                x: 2,
                y: 0,
                color: "正红".into(),
            },
        ];
        assert_eq!(one_line, expected);
        assert_eq!(multiline, expected);
        assert_eq!(mixed, expected);
        assert!(parse_pixels("").unwrap().is_empty());
        assert!(parse_pixels("  \n\t ").unwrap().is_empty());
    }

    #[test]
    fn parse_pixels_rejects_incomplete_or_invalid_coords() {
        assert!(parse_pixels("0 0 正红 1").is_err());
        assert!(parse_pixels("a 0 正红").is_err());
        assert!(parse_pixels("0 -1 正红").is_err());
    }

    /// The `draw_batch` aggregate `pixels` budget is a second layer over the
    /// per-call limits: exactly 2 MiB of raw bytes or exactly `MAX_STAMPS`
    /// parsed stamps across ops passes, one byte or one stamp more is rejected
    /// before execution, and a malformed payload is kept for op-ordered
    /// reporting instead of being turned into a budget failure.
    #[test]
    fn batch_pixels_budget_caps_aggregate_bytes_and_stamps() {
        fn op(pixels: String) -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels,
                brush: None,
            })
        }

        let half = " ".repeat(MAX_PIXEL_BYTES);
        assert_eq!(half.len(), MAX_PIXEL_BYTES);
        assert!(parse_batch_pixels(&[op(half.clone()), op(half.clone())]).is_ok());
        let err =
            parse_batch_pixels(&[op(half.clone()), op(half.clone()), op(" ".into())]).unwrap_err();
        assert!(
            matches!(&err, BatchPixelsBudget::Bytes(total) if *total == MAX_BATCH_PIXEL_BYTES + 1),
            "{err:?}"
        );
        assert!(
            err.message().contains("2 MiB（2097152 字节）"),
            "{}",
            err.message()
        );

        let full = "0 0 H2 ".repeat(MAX_STAMPS);
        assert_eq!(parse_pixels(&full).unwrap().len(), MAX_STAMPS);
        assert!(parse_batch_pixels(&[op(full.clone())]).is_ok());
        assert!(parse_batch_pixels(&[op(full.clone()), op(String::new())]).is_ok());
        let err = parse_batch_pixels(&[op(full), op("0 0 H2".into())]).unwrap_err();
        assert!(
            matches!(&err, BatchPixelsBudget::Stamps(total) if *total == MAX_STAMPS + 1),
            "{err:?}"
        );
        assert!(err.message().contains("65536"), "{}", err.message());

        // A malformed payload is not a budget failure: its original message is
        // kept so execution can report it at its own op position.
        let parsed =
            parse_batch_pixels(&[op("0 0 H2".into()), op("3 3".into()), op("0 0 H2".into())])
                .unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].as_ref().unwrap().as_ref().unwrap().len(), 1);
        assert!(
            parsed[1]
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("像素字符串格式无效"),
            "{parsed:?}"
        );
        assert_eq!(parsed[2].as_ref().unwrap().as_ref().unwrap().len(), 1);
    }

    /// #202: the byte budget is measured before any payload is parsed, so the
    /// reported total is the complete byte sum even when a later payload is
    /// malformed — measuring never depends on a parse outcome.
    #[test]
    fn batch_pixels_bytes_are_summed_before_any_payload_is_parsed() {
        fn op(pixels: String) -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels,
                brush: None,
            })
        }
        let chunk = " ".repeat(700_000);
        // Three 700 kB payloads plus a malformed tail total 2,100,003 bytes,
        // above the 2 MiB (2,097,152 byte) cap. Every payload is under the
        // per-call 1 MiB limit, and the tail's parse outcome must not influence
        // the byte verdict.
        let err = parse_batch_pixels(&[
            op(chunk.clone()),
            op(chunk.clone()),
            op(chunk),
            op("3 3".into()),
        ])
        .unwrap_err();
        assert!(
            matches!(&err, BatchPixelsBudget::Bytes(total) if *total == 2_100_003),
            "{err:?}"
        );
    }

    /// #202: the stamp budget short-circuits on the op that crosses it, so the
    /// reported total is the running sum at that op rather than the sum of the
    /// whole batch (which would keep parsing and allocating every later op).
    #[test]
    fn batch_pixels_stamps_short_circuit_on_the_crossing_op() {
        fn op(pixels: String) -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels,
                brush: None,
            })
        }
        // Each payload parses to 32,769 stamps: two are under the 65,536 cap,
        // the second crosses it. A full-batch sum would report 98,307.
        let chunk = "0 0 H2 ".repeat(MAX_STAMPS / 2 + 1);
        assert_eq!(parse_pixels(&chunk).unwrap().len(), MAX_STAMPS / 2 + 1);
        let err =
            parse_batch_pixels(&[op(chunk.clone()), op(chunk.clone()), op(chunk)]).unwrap_err();
        assert!(
            matches!(&err, BatchPixelsBudget::Stamps(total) if *total == MAX_STAMPS + 2),
            "{err:?}"
        );
    }

    /// Every single-tool request body rejects unknown fields instead of
    /// silently ignoring a typo such as `format`, `bg_color` or `width` in
    /// place of `brush`.
    #[test]
    fn single_tool_requests_reject_unknown_fields() {
        fn assert_strict<T: serde::de::DeserializeOwned>(tool: &str, valid: &str, bad: &[&str]) {
            assert!(serde_json::from_str::<T>(valid).is_ok(), "{tool}: {valid}");
            for json in bad {
                let err = match serde_json::from_str::<T>(json) {
                    Ok(_) => panic!("{tool}: {json} should be rejected"),
                    Err(err) => err.to_string(),
                };
                assert!(
                    err.contains("unknown field"),
                    "{tool}: {json} should report an unknown field, got {err}"
                );
            }
        }

        assert_strict::<CreateCanvasRequest>(
            "create_canvas",
            r#"{"width":1,"height":1,"palette":"24","background":"white","background_color":"正红"}"#,
            &[
                r#"{"width":1,"height":1,"bg_color":"正红"}"#,
                r#"{"width":1,"height":1,"format":"png"}"#,
                r#"{"width":1,"height":1,"pallete":"24"}"#,
            ],
        );
        assert_strict::<ListColorsRequest>(
            "list_colors",
            r#"{"palette":"144","series":"A"}"#,
            &[
                r#"{"mode":"24"}"#,
                r#"{"format":"hex"}"#,
                r#"{"series":"A","serie":"A"}"#,
            ],
        );
        assert_strict::<DrawPixelsRequest>(
            "draw_pixels",
            r#"{"pixels":"0 0 正红","brush":2}"#,
            &[
                r#"{"pixels":"0 0 正红","width":2}"#,
                r#"{"pixels":"0 0 正红","scale":2}"#,
            ],
        );
        assert_strict::<DrawLineRequest>(
            "draw_line",
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","brush":1}"#,
            &[
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","width":2}"#,
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","bg_color":"纯黑"}"#,
            ],
        );
        assert_strict::<DrawRectRequest>(
            "draw_rect",
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","fill":true}"#,
            &[
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","fill":true,"width":2}"#,
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","fill":true,"border":1}"#,
            ],
        );
        assert_strict::<DrawTriangleRequest>(
            "draw_triangle",
            r#"{"x0":0,"y0":0,"x1":1,"y1":0,"x2":0,"y2":1,"color":"纯黑","fill":false}"#,
            &[
                r#"{"x0":0,"y0":0,"x1":1,"y1":0,"x2":0,"y2":1,"color":"纯黑","fill":false,"width":2}"#,
                r#"{"x0":0,"y0":0,"x1":1,"y1":0,"x2":0,"y2":1,"color":"纯黑","fill":false,"vertex":2}"#,
            ],
        );
        assert_strict::<DrawCircleRequest>(
            "draw_circle",
            r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true}"#,
            &[
                r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"radius":2}"#,
                r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"format":"png"}"#,
            ],
        );
        assert_strict::<DrawEllipseRequest>(
            "draw_ellipse",
            r#"{"x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true}"#,
            &[
                r#"{"x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"rx":2}"#,
                r#"{"x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"cy":2}"#,
            ],
        );
        assert_strict::<DrawDiamondRequest>(
            "draw_diamond",
            r#"{"cx":2,"cy":2,"rx":1,"ry":1,"color":"纯黑","fill":true}"#,
            &[
                r#"{"cx":2,"cy":2,"rx":1,"ry":1,"color":"纯黑","fill":true,"x":0}"#,
                r#"{"cx":2,"cy":2,"rx":1,"ry":1,"color":"纯黑","fill":true,"radius":1}"#,
            ],
        );
        assert_strict::<DrawMotifRequest>(
            "draw_motif",
            r#"{"name":"十字","x":0,"y":0,"color":"纯黑","scale":2,"face":1}"#,
            &[
                r#"{"name":"十字","x":0,"y":0,"color":"纯黑","brush":1}"#,
                r#"{"name":"十字","x":0,"y":0,"color":"纯黑","width":2}"#,
            ],
        );
        assert_strict::<DrawCurveRequest>(
            "draw_curve",
            r#"{"points":[[0,0],[4,4]],"color":"纯黑","brush":2}"#,
            &[
                r#"{"points":[[0,0],[4,4]],"color":"纯黑","width":2}"#,
                r#"{"points":[[0,0],[4,4]],"color":"纯黑","segments":8}"#,
            ],
        );
        assert_strict::<UndoRequest>(
            "undo",
            r#"{"steps":1}"#,
            &[r#"{"count":1}"#, r#"{"format":"png"}"#],
        );
        assert_strict::<RedoRequest>(
            "redo",
            r#"{"steps":1}"#,
            &[r#"{"count":1}"#, r#"{"format":"png"}"#],
        );
        assert_strict::<FloodFillRequest>(
            "flood_fill",
            r#"{"x":0,"y":0,"color":"纯黑"}"#,
            &[
                r#"{"x":0,"y":0,"color":"纯黑","tolerance":2}"#,
                r#"{"x":0,"y":0,"color":"纯黑","fill":true}"#,
            ],
        );
        assert_strict::<FillBackgroundRequest>(
            "fill_background",
            r#"{"color":"纯黑"}"#,
            &[
                r#"{"color":"纯黑","bg_color":"纯黑"}"#,
                r#"{"colour":"纯黑"}"#,
            ],
        );
        assert_strict::<ReplaceColorRequest>(
            "replace_color",
            r#"{"from":"正红","to":"-","x0":0,"y0":0,"x1":1,"y1":1}"#,
            &[
                r#"{"from":"正红","to":"-","src":"正红"}"#,
                r#"{"from":"正红","to":"-","region":{"x0":0}}"#,
                r#"{"from":"正红","to":"-","brush":1}"#,
            ],
        );
        assert_strict::<FlipRegionRequest>(
            "flip_region",
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal"}"#,
            &[
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","brush":1}"#,
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","direction":"left"}"#,
            ],
        );
        assert_strict::<RegionRequest>(
            "move_region",
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0}"#,
            &[
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"offset_x":1}"#,
                r#"{"x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"radius":1}"#,
            ],
        );
        assert_strict::<RegionRequest>(
            "copy_region",
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2}"#,
            &[r#"{"x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2,"offset_x":1}"#],
        );
        assert_strict::<InspectCanvasRequest>(
            "inspect_canvas",
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"grid_preview":true}"#,
            &[
                r#"{"x0":0,"grid":true}"#,
                r#"{"grid_preview":true,"preview":true}"#,
            ],
        );
        assert_strict::<SaveImageRequest>(
            "save_image",
            r#"{"filename":"cat.png","output":"both"}"#,
            &[
                r#"{"filename":"cat.png","format":"png"}"#,
                r#"{"filename":"cat.png","path":"out/cat.png"}"#,
                r#"{"filename":"cat.png","scale":2}"#,
            ],
        );
        assert_strict::<DrawBatchRequest>(
            "draw_batch",
            r#"{"ops":[]}"#,
            &[
                r#"{"ops":[],"format":"png"}"#,
                r#"{"ops":[],"steps":2}"#,
                r#"{"operation":[]}"#,
            ],
        );
    }

    /// #46: `ListColorsRequest` declares the optional `series` filter with a
    /// Chinese field description and the nine legal MARD series letters, keeps
    /// `deny_unknown_fields`, and still rejects a typo such as `serie`.
    #[test]
    fn list_colors_declares_the_series_filter() {
        let request: ListColorsRequest =
            serde_json::from_str(r#"{"palette":"144","series":"A"}"#).unwrap();
        assert_eq!(request.palette.as_deref(), Some("144"));
        assert_eq!(request.series.as_deref(), Some("A"));
        let request: ListColorsRequest = serde_json::from_str(r#"{}"#).unwrap();
        assert!(request.palette.is_none());
        assert!(request.series.is_none());
        for json in [
            r#"{"series":"A","serie":"A"}"#,
            r#"{"series":"A","format":"hex"}"#,
            r#"{"series":"M","color_series":"M"}"#,
        ] {
            let err = serde_json::from_str::<ListColorsRequest>(json)
                .unwrap_err()
                .to_string();
            assert!(err.contains("unknown field"), "{json}: {err}");
        }

        let schema = serde_json::to_value(schemars::schema_for!(ListColorsRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let series = &schema["properties"]["series"];
        assert_eq!(series["type"], "string", "{series}");
        assert_eq!(
            series["enum"],
            serde_json::json!(["A", "B", "C", "D", "E", "F", "G", "H", "M"]),
            "{series}"
        );
        let description = series["description"].as_str().unwrap_or_default();
        assert!(!description.is_empty(), "{series}");
        assert!(
            description
                .chars()
                .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
            "{description}"
        );
    }

    /// #47: `RedoRequest` mirrors `UndoRequest`: optional `steps` declared as an
    /// integer `>= 1` with a Chinese field description, `deny_unknown_fields`
    /// kept, and a typo such as `count` rejected.
    #[test]
    fn redo_declares_the_steps_bound() {
        let request: RedoRequest = serde_json::from_str(r#"{"steps":2}"#).unwrap();
        assert_eq!(request.steps, Some(2));
        let request: RedoRequest = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(request.steps, None);
        for json in [r#"{"steps":1,"count":1}"#, r#"{"steps":1,"format":"png"}"#] {
            let err = serde_json::from_str::<RedoRequest>(json)
                .unwrap_err()
                .to_string();
            assert!(err.contains("unknown field"), "{json}: {err}");
        }

        let schema = serde_json::to_value(schemars::schema_for!(RedoRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let steps = &schema["properties"]["steps"];
        assert_eq!(steps["type"], "integer", "{steps}");
        assert_eq!(steps["minimum"], 1, "{steps}");
        assert!(steps.get("maximum").is_none(), "{steps}");
        let description = steps["description"].as_str().unwrap_or_default();
        assert!(!description.is_empty(), "{steps}");
        assert!(
            description
                .chars()
                .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
            "{description}"
        );
    }

    /// #48: `ReplaceColorRequest` takes required `from` / `to` color strings —
    /// a Chinese name, a MARD code or `-` — plus the optional inclusive region
    /// whose four coordinates are all-or-none at runtime. It keeps
    /// `deny_unknown_fields`, and the JSON Schema publishes Chinese field
    /// descriptions with `from` / `to` required and every coordinate optional.
    #[test]
    fn replace_color_declares_from_to_and_the_optional_region() {
        let request: ReplaceColorRequest =
            serde_json::from_str(r#"{"from":"正红","to":"-","x0":0,"y0":1,"x1":2,"y1":3}"#)
                .unwrap();
        assert_eq!(request.from, "正红");
        assert_eq!(request.to, "-");
        assert_eq!(
            (request.x0, request.y0, request.x1, request.y1),
            (Some(0), Some(1), Some(2), Some(3))
        );
        let request: ReplaceColorRequest =
            serde_json::from_str(r#"{"from":"-","to":"纯黑"}"#).unwrap();
        assert_eq!(
            (request.x0, request.y0, request.x1, request.y1),
            (None, None, None, None)
        );
        for json in [
            r#"{"from":"正红"}"#,
            r#"{"to":"纯黑"}"#,
            r#"{}"#,
            r#"{"from":"正红","to":"纯黑","x0":-1}"#,
            r#"{"from":"正红","to":"纯黑","x0":1.5}"#,
            r#"{"from":"正红","to":"纯黑","y1":"2"}"#,
            r#"{"from":1,"to":"纯黑"}"#,
        ] {
            assert!(
                serde_json::from_str::<ReplaceColorRequest>(json).is_err(),
                "{json}"
            );
        }

        let schema = serde_json::to_value(schemars::schema_for!(ReplaceColorRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let required = schema["required"].as_array().expect("required");
        for name in ["from", "to", "x0", "y0", "x1", "y1"] {
            let field = &schema["properties"][name];
            let description = field["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {field}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
            if name == "from" || name == "to" {
                assert_eq!(field["type"], "string", "{name}: {field}");
                assert!(required.iter().any(|item| item == name), "{required:?}");
            } else {
                assert!(
                    required.iter().all(|item| item != name),
                    "{name} must stay optional: {required:?}"
                );
                // Plain `Option<u32>`, the same shape as the transplant
                // addressing fields: an optional JSON integer coordinate.
                assert_eq!(
                    field["type"],
                    serde_json::json!(["integer", "null"]),
                    "{name}: {field}"
                );
            }
        }
    }

    /// #48: the `draw_batch` `replace_color` op wraps the single-tool request
    /// struct — same fields, same strict unknown-field rejection with the same
    /// error text — and the JSON Schema variant carries the same per-field
    /// Chinese descriptions under the `replace_color` discriminator.
    #[test]
    fn replace_color_op_reuses_the_request_struct_with_matching_errors() {
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"replace_color","from":"正红","to":"-","x0":1,"y0":0,"x1":0,"y1":2}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::ReplaceColor(ReplaceColorRequest {
                ref from,
                ref to,
                x0: Some(1),
                y0: Some(0),
                x1: Some(0),
                y1: Some(2),
            }) if from == "正红" && to == "-"
        ));

        let single = serde_json::from_value::<ReplaceColorRequest>(serde_json::json!({
            "from": "正红", "to": "纯黑", "brush": 1
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "replace_color", "from": "正红", "to": "纯黑", "brush": 1
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        let request = serde_json::to_value(schemars::schema_for!(ReplaceColorRequest)).unwrap();
        let op = serde_json::to_value(schemars::schema_for!(DrawOp)).unwrap();
        let owner = find_properties_with(&op, "from").expect("replace_color op");
        assert_eq!(
            owner["properties"]["type"]["const"], "replace_color",
            "{owner}"
        );
        for name in ["from", "to", "x0", "y0", "x1", "y1"] {
            assert_eq!(
                owner["properties"][name]["description"],
                request["properties"][name]["description"],
                "{name}"
            );
        }
    }

    /// #49: `FlipRegionRequest` takes the four required inclusive region
    /// coordinates plus a required `axis` limited to the two mirror spellings.
    /// It keeps `deny_unknown_fields`, and the JSON Schema publishes Chinese
    /// field descriptions with every field required and the `axis` enum.
    #[test]
    fn flip_region_declares_the_region_and_the_axis_enum() {
        let request: FlipRegionRequest =
            serde_json::from_str(r#"{"x0":3,"y0":1,"x1":0,"y1":2,"axis":"horizontal"}"#).unwrap();
        assert_eq!(
            (request.x0, request.y0, request.x1, request.y1),
            (3, 1, 0, 2)
        );
        assert_eq!(request.axis, "horizontal");
        let request: FlipRegionRequest =
            serde_json::from_str(r#"{"x0":0,"y0":0,"x1":1,"y1":1,"axis":"vertical"}"#).unwrap();
        assert_eq!(request.axis, "vertical");
        for json in [
            r#"{"x0":0,"y0":0,"x1":1,"y1":1}"#,
            r#"{"x0":0,"y0":0,"x1":1,"axis":"horizontal"}"#,
            r#"{}"#,
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"axis":5}"#,
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"axis":null}"#,
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"axis":["horizontal"]}"#,
            r#"{"x0":-1,"y0":0,"x1":1,"y1":1,"axis":"horizontal"}"#,
            r#"{"x0":0,"y0":0,"x1":1,"y1":1.5,"axis":"horizontal"}"#,
            r#"{"x0":0,"y0":0,"x1":1,"y1":"1","axis":"horizontal"}"#,
        ] {
            assert!(
                serde_json::from_str::<FlipRegionRequest>(json).is_err(),
                "{json}"
            );
        }

        let schema = serde_json::to_value(schemars::schema_for!(FlipRegionRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let required = schema["required"].as_array().expect("required");
        for name in ["x0", "y0", "x1", "y1", "axis"] {
            let field = &schema["properties"][name];
            let description = field["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {field}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
            assert!(
                required.iter().any(|item| item == name),
                "{name} must be required: {required:?}"
            );
        }
        for name in ["x0", "y0", "x1", "y1"] {
            let field = &schema["properties"][name];
            assert_eq!(field["type"], "integer", "{name}: {field}");
        }
        let axis = &schema["properties"]["axis"];
        assert_eq!(axis["type"], "string", "{axis}");
        assert_eq!(
            axis["enum"],
            serde_json::json!(["horizontal", "vertical"]),
            "{axis}"
        );
    }

    /// #49: the `draw_batch` `flip_region` op wraps the single-tool request
    /// struct — same fields, same strict unknown-field rejection with the same
    /// error text — and the JSON Schema variant carries the same per-field
    /// Chinese descriptions and `axis` enum under the `flip_region`
    /// discriminator.
    #[test]
    fn flip_region_op_reuses_the_request_struct_with_matching_errors() {
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"flip_region","x0":2,"y0":0,"x1":0,"y1":1,"axis":"vertical"}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::FlipRegion(FlipRegionRequest {
                x0: 2,
                y0: 0,
                x1: 0,
                y1: 1,
                ref axis,
            }) if axis == "vertical"
        ));

        let single = serde_json::from_value::<FlipRegionRequest>(serde_json::json!({
            "x0": 0, "y0": 0, "x1": 1, "y1": 1, "axis": "horizontal", "brush": 1
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "flip_region", "x0": 0, "y0": 0, "x1": 1, "y1": 1, "axis": "horizontal", "brush": 1
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        let request = serde_json::to_value(schemars::schema_for!(FlipRegionRequest)).unwrap();
        let op = serde_json::to_value(schemars::schema_for!(DrawOp)).unwrap();
        let owner = find_properties_with(&op, "axis").expect("flip_region op");
        assert_eq!(
            owner["properties"]["type"]["const"], "flip_region",
            "{owner}"
        );
        for name in ["x0", "y0", "x1", "y1", "axis"] {
            assert_eq!(
                owner["properties"][name]["description"],
                request["properties"][name]["description"],
                "{name}"
            );
        }
        assert_eq!(
            owner["properties"]["axis"]["enum"],
            serde_json::json!(["horizontal", "vertical"]),
            "{owner}"
        );
    }

    /// #50: `InspectCanvasRequest` takes the optional all-or-none region and
    /// the `grid_preview` toggle (default `false`), keeps
    /// `deny_unknown_fields`, and the JSON Schema publishes Chinese field
    /// descriptions with 0..=127 region coordinates and the boolean default.
    #[test]
    fn inspect_canvas_declares_the_optional_region_and_grid_preview() {
        let request: InspectCanvasRequest =
            serde_json::from_str(r#"{"x0":0,"y0":1,"x1":2,"y1":3,"grid_preview":true}"#).unwrap();
        assert_eq!(
            (request.x0, request.y0, request.x1, request.y1),
            (Some(0), Some(1), Some(2), Some(3))
        );
        assert!(request.grid_preview);
        let request: InspectCanvasRequest = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(
            (request.x0, request.y0, request.x1, request.y1),
            (None, None, None, None)
        );
        assert!(!request.grid_preview);
        for json in [
            r#"{"x0":0,"left":0}"#,
            r#"{"grid_preview":true,"preview":true}"#,
            r#"{"grid":true}"#,
        ] {
            let err = serde_json::from_str::<InspectCanvasRequest>(json)
                .unwrap_err()
                .to_string();
            assert!(err.contains("unknown field"), "{json}: {err}");
        }

        let schema = serde_json::to_value(schemars::schema_for!(InspectCanvasRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let required = schema.get("required").and_then(|value| value.as_array());
        assert!(
            required.is_none_or(Vec::is_empty),
            "every inspect_canvas field is optional: {schema}"
        );
        for name in ["x0", "y0", "x1", "y1"] {
            let field = &schema["properties"][name];
            assert_eq!(field["type"], "integer", "{name}: {field}");
            assert_eq!(field["minimum"], 0, "{name}: {field}");
            assert_eq!(field["maximum"], 127, "{name}: {field}");
            let description = field["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {field}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{description}"
            );
        }
        let grid = &schema["properties"]["grid_preview"];
        assert_eq!(grid["type"], "boolean", "{grid}");
        assert_eq!(grid["default"], false, "{grid}");
        let description = grid["description"].as_str().unwrap_or_default();
        assert!(!description.is_empty(), "{grid}");
        assert!(
            description
                .chars()
                .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
            "{description}"
        );
    }

    /// Every `draw_batch` op payload rejects unknown fields exactly like its
    /// single-tool request, including the retired circle/ellipse parameters,
    /// while the diamond half-axes `rx`/`ry` stay legal on `diamond`.
    #[test]
    fn draw_batch_ops_reject_unknown_fields() {
        let valid = [
            r#"{"type":"line","x0":0,"y0":0,"x1":3,"y1":0,"color":"纯黑"}"#,
            r#"{"type":"rect","x0":0,"y0":0,"x1":3,"y1":3,"color":"纯黑","fill":true}"#,
            r#"{"type":"triangle","x0":0,"y0":0,"x1":3,"y1":0,"x2":1,"y2":3,"color":"纯黑","fill":false}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true}"#,
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true}"#,
            r#"{"type":"diamond","cx":2,"cy":2,"rx":1,"ry":0,"color":"纯黑","fill":false}"#,
            r#"{"type":"curve","points":[[0,0],[4,4]],"color":"纯黑"}"#,
            r#"{"type":"flood_fill","x":0,"y":0,"color":"纯黑"}"#,
            r#"{"type":"fill_background","color":"纯黑"}"#,
            r#"{"type":"move_region","x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0}"#,
            r#"{"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2}"#,
            r#"{"type":"pixels","pixels":"0 0 纯黑"}"#,
            r#"{"type":"replace_color","from":"正红","to":"-"}"#,
            r#"{"type":"replace_color","from":"-","to":"纯黑","x0":0,"y0":0,"x1":1,"y1":1}"#,
            r#"{"type":"flip_region","x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal"}"#,
            r#"{"type":"flip_region","x0":1,"y0":1,"x1":0,"y1":0,"axis":"vertical"}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"纯黑"}"#,
        ];
        for json in valid {
            assert!(serde_json::from_str::<DrawOp>(json).is_ok(), "{json}");
        }
        let bad = [
            r#"{"type":"line","x0":0,"y0":0,"x1":3,"y1":0,"color":"纯黑","width":2}"#,
            r#"{"type":"rect","x0":0,"y0":0,"x1":3,"y1":3,"color":"纯黑","fill":true,"border":1}"#,
            r#"{"type":"triangle","x0":0,"y0":0,"x1":3,"y1":0,"x2":1,"y2":3,"color":"纯黑","fill":false,"width":2}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"bg_color":"纯黑"}"#,
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"format":"png"}"#,
            r#"{"type":"diamond","cx":2,"cy":2,"rx":1,"ry":0,"color":"纯黑","fill":false,"width":2}"#,
            r#"{"type":"curve","points":[[0,0],[4,4]],"color":"纯黑","width":2}"#,
            r#"{"type":"flood_fill","x":0,"y":0,"color":"纯黑","tolerance":2}"#,
            r#"{"type":"fill_background","color":"纯黑","bg_color":"纯黑"}"#,
            r#"{"type":"move_region","x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"offset_x":1}"#,
            r#"{"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2,"offset_x":1}"#,
            r#"{"type":"pixels","pixels":"0 0 纯黑","width":2}"#,
            r#"{"type":"replace_color","from":"正红","to":"纯黑","tolerance":2}"#,
            r#"{"type":"replace_color","from":"正红","to":"纯黑","colour":"纯黑"}"#,
            r#"{"type":"flip_region","x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","brush":1}"#,
            r#"{"type":"flip_region","x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","direction":"left"}"#,
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"纯黑","brush":1}"#,
            // Retired circle parameters: the whole batch is rejected.
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"cx":0}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"cy":0}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"radius":2}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"rx":2}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"ry":2}"#,
            // Retired ellipse parameters.
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"cx":0}"#,
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"cy":0}"#,
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"radius":2}"#,
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"rx":2}"#,
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"ry":2}"#,
            // The diamond keeps its own rx/ry half-axes but nothing else.
            r#"{"type":"diamond","cx":2,"cy":2,"rx":1,"ry":0,"color":"纯黑","fill":false,"radius":1}"#,
        ];
        for json in bad {
            let err = serde_json::from_str::<DrawOp>(json)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("unknown field"),
                "{json} should report an unknown field, got {err}"
            );
        }
    }

    /// Locks the measured serde behaviour that makes struct reuse safe:
    /// (1) an unknown field in a newtype payload is strictly rejected even
    /// though the enum-level `deny_unknown_fields` does not reach newtype
    /// payloads, (2) the `type` tag is consumed by the enum and never leaks
    /// into the payload, (3) both layers report the same error text, and
    /// (4) `DrawMotifRequest` keeps its explicit-`null` rejection for
    /// `scale`/`face` byte-identical in both layers.
    #[test]
    fn batch_payloads_reuse_request_structs_with_matching_errors() {
        let single = serde_json::from_value::<DrawLineRequest>(serde_json::json!({
            "x0": 0, "y0": 0, "x1": 1, "y1": 1, "color": "纯黑", "width": 3
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "line", "x0": 0, "y0": 0, "x1": 1, "y1": 1, "color": "纯黑", "width": 3
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        // The tag is stripped before the payload is parsed: a valid op carries
        // no trace of `type`, and only the wrapped request fields are read.
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"motif","name":"骰子面","x":4,"y":5,"color":"H7","face":2}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Motif(DrawMotifRequest {
                ref name,
                x: 4,
                y: 5,
                ref color,
                scale: None,
                face: Some(2),
            }) if name == "骰子面" && color == "H7"
        ));

        for (field, value) in [
            ("scale", serde_json::json!(null)),
            ("scale", serde_json::json!(0)),
            ("scale", serde_json::json!(9)),
            ("scale", serde_json::json!(1.5)),
            ("face", serde_json::json!(null)),
            ("face", serde_json::json!(7)),
        ] {
            let mut arguments = serde_json::json!({"name":"骰子面","x":0,"y":0,"color":"H7"});
            arguments[field] = value;
            let single = serde_json::from_value::<DrawMotifRequest>(arguments.clone())
                .unwrap_err()
                .to_string();
            let mut tagged = arguments;
            tagged["type"] = serde_json::json!("motif");
            let batch = serde_json::from_value::<DrawOp>(tagged)
                .unwrap_err()
                .to_string();
            assert_eq!(batch, single, "{field}");
        }
        for json in [
            serde_json::json!({"name":"十字","x":0,"y":0,"color":"H7","scale":null}),
            serde_json::json!({"name":"十字","x":0,"y":0,"color":"H7","face":null}),
        ] {
            let single = serde_json::from_value::<DrawMotifRequest>(json.clone())
                .unwrap_err()
                .to_string();
            assert!(single.contains("不能为 null"), "{single}");
            let mut tagged = json;
            tagged["type"] = serde_json::json!("motif");
            let batch = serde_json::from_value::<DrawOp>(tagged)
                .unwrap_err()
                .to_string();
            assert_eq!(batch, single);
        }
    }

    /// Field-level Chinese descriptions must survive into the generated JSON
    /// Schema for every `draw_batch` operation, and the wire names of the op
    /// discriminators stay frozen.
    #[test]
    fn draw_batch_schema_describes_every_operation_field() {
        let schema = serde_json::to_value(schemars::schema_for!(DrawOp)).unwrap();
        let variants = schema["oneOf"].as_array().expect("oneOf variants");
        assert_eq!(variants.len(), 15, "{schema}");
        let mut tags = Vec::new();
        for variant in variants {
            let description = variant["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "op description missing: {variant}");
            for (name, property) in variant["properties"].as_object().expect("properties") {
                if name == "type" {
                    tags.push(property["const"].as_str().expect("type const").to_string());
                    continue;
                }
                let description = property["description"].as_str().unwrap_or_default();
                assert!(
                    !description.is_empty(),
                    "{name} missing description in {variant}"
                );
            }
        }
        tags.sort();
        assert_eq!(
            tags,
            [
                "circle",
                "copy_region",
                "curve",
                "diamond",
                "ellipse",
                "fill_background",
                "flip_region",
                "flood_fill",
                "line",
                "motif",
                "move_region",
                "pixels",
                "rect",
                "replace_color",
                "triangle",
            ]
        );
    }

    fn assert_palette_enum(schema: &serde_json::Value, owner: &str) {
        let palette = &schema["properties"]["palette"];
        assert_eq!(palette["type"], "string", "{owner}: {palette}");
        assert_eq!(
            palette["enum"],
            serde_json::json!(["24", "144", "221"]),
            "{owner}: {palette}"
        );
    }

    fn assert_brush_enum(schema: &serde_json::Value, owner: &str) {
        let brush = &schema["properties"]["brush"];
        assert_eq!(brush["type"], "integer", "{owner}: {brush}");
        assert_eq!(
            brush["enum"],
            serde_json::json!([1, 2, 4, 8]),
            "{owner}: {brush}"
        );
    }

    /// The machine-readable bounds in the generated JSON Schemas track the
    /// runtime limits one-for-one: the `points` / `ops` caps read the shared
    /// constants (so they cannot drift from `curve_path` and `draw_batch`),
    /// `points`' `minItems` mirrors `Canvas::paint_curve`'s "at least 2 path
    /// points" rejection, and the canvas sides follow `canvas::MAX_SIZE`. The
    /// bounds are declarations only: `deny_unknown_fields` and every runtime
    /// accept/reject boundary stay exactly as they were.
    #[test]
    fn schema_constraints_match_runtime_limits() {
        let create = serde_json::to_value(schemars::schema_for!(CreateCanvasRequest)).unwrap();
        for name in ["width", "height"] {
            let field = &create["properties"][name];
            assert_eq!(field["minimum"], 1, "{name}: {field}");
            assert_eq!(
                field["maximum"],
                serde_json::json!(MAX_SIZE),
                "{name}: {field}"
            );
        }
        assert_palette_enum(&create, "create_canvas");
        assert_eq!(create["additionalProperties"], false, "{create}");
        let list_colors = serde_json::to_value(schemars::schema_for!(ListColorsRequest)).unwrap();
        assert_palette_enum(&list_colors, "list_colors");

        let circle = serde_json::to_value(schemars::schema_for!(DrawCircleRequest)).unwrap();
        let diameter = &circle["properties"]["diameter"];
        assert_eq!(diameter["minimum"], 1, "{diameter}");
        // Values above 512 clamp at runtime instead of being rejected, so the
        // schema declares no maximum (and never the 128 canvas bound).
        assert!(diameter.get("maximum").is_none(), "{diameter}");
        assert_brush_enum(&circle, "draw_circle");
        let ellipse = serde_json::to_value(schemars::schema_for!(DrawEllipseRequest)).unwrap();
        for name in ["width", "height"] {
            let field = &ellipse["properties"][name];
            assert_eq!(field["minimum"], 1, "{name}: {field}");
            assert!(field.get("maximum").is_none(), "{name}: {field}");
        }
        assert_brush_enum(&ellipse, "draw_ellipse");

        let curve = serde_json::to_value(schemars::schema_for!(DrawCurveRequest)).unwrap();
        let points = &curve["properties"]["points"];
        assert_eq!(points["minItems"], 2, "{points}");
        assert_eq!(
            points["maxItems"],
            serde_json::json!(MAX_CURVE_POINTS),
            "{points}"
        );
        assert_brush_enum(&curve, "draw_curve");
        for request in [
            serde_json::to_value(schemars::schema_for!(DrawPixelsRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(DrawLineRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(DrawRectRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(DrawTriangleRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(DrawDiamondRequest)).unwrap(),
        ] {
            assert_brush_enum(&request, "brush request");
        }

        let batch = serde_json::to_value(schemars::schema_for!(DrawBatchRequest)).unwrap();
        let ops = &batch["properties"]["ops"];
        assert_eq!(ops["minItems"], 1, "{ops}");
        assert_eq!(ops["maxItems"], serde_json::json!(MAX_BATCH_OPS), "{ops}");
        // `DrawOp` reuses the request structs, so the batch payload inherits
        // the very same bounds as the single tools.
        let op = serde_json::to_value(schemars::schema_for!(DrawOp)).unwrap();
        let op_points =
            &find_properties_with(&op, "points").expect("curve op")["properties"]["points"];
        assert_eq!(op_points["minItems"], 2, "{op_points}");
        assert_eq!(
            op_points["maxItems"],
            serde_json::json!(MAX_CURVE_POINTS),
            "{op_points}"
        );
        let op_diameter =
            &find_properties_with(&op, "diameter").expect("circle op")["properties"]["diameter"];
        assert_eq!(op_diameter["minimum"], 1, "{op_diameter}");

        let undo = serde_json::to_value(schemars::schema_for!(UndoRequest)).unwrap();
        let steps = &undo["properties"]["steps"];
        assert_eq!(steps["type"], "integer", "{steps}");
        assert_eq!(steps["minimum"], 1, "{steps}");
        assert!(steps.get("maximum").is_none(), "{steps}");
        let redo = serde_json::to_value(schemars::schema_for!(RedoRequest)).unwrap();
        let steps = &redo["properties"]["steps"];
        assert_eq!(steps["type"], "integer", "{steps}");
        assert_eq!(steps["minimum"], 1, "{steps}");
        assert!(steps.get("maximum").is_none(), "{steps}");

        // `points`' `minItems` mirrors the runtime boundary of
        // `Canvas::paint_curve`: one path point is rejected, two draw.
        let mut canvas = Canvas::new(2, 2, PaletteMode::Colors221).unwrap();
        assert!(
            canvas
                .paint_curve(&[(0, 0)], "纯黑", BrushSize::One)
                .is_err()
        );
        assert!(
            canvas
                .paint_curve(&[(0, 0), (1, 1)], "纯黑", BrushSize::One)
                .is_ok()
        );
    }
}
