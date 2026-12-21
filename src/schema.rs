use rmcp::schemars;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::canvas::{COORD_MAX, COORD_MIN, CanvasError, MAX_POLYGON_POINTS, MAX_SIZE, PixelUpdate};
use crate::palette::PalettePack;
use crate::shapes::{self, SpriteDef, grid_columns};

pub(crate) const MAX_PIXEL_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_STAMPS: usize = 65_536;
/// Upper bound on `curve` path points, from the wire schema `maxItems` down to
/// the runtime check.
pub(crate) const MAX_CURVE_POINTS: usize = 1024;
/// Upper bound on `draw_batch` steps, shared by the runtime check in
/// `server.rs` and the `ops` schema `maxItems` (both `draw_batch.ops` and
/// `create_canvas.ops`).
pub(crate) const MAX_BATCH_OPS: usize = 1024;
/// Whole-batch `pixels` budget: the raw `pixels` strings inside one `draw_batch`
/// may sum to at most 2 MiB, a second layer over the per-call
/// [`MAX_PIXEL_BYTES`] limit.
pub(crate) const MAX_BATCH_PIXEL_BYTES: usize = 2 * 1024 * 1024;
/// Per-`grid` expansion budget: one `grid` covers at most this many cells
/// before `scale` expansion — `rows × cols`, the `.` skip marks included.
pub(crate) const MAX_GRID_CELLS: usize = 16_384;
/// Whole-batch `grid` budget: the non-skip marks of every `grid` in one
/// `create_canvas` / `draw_batch` call sum to at most this many. A new layer of
/// its own alongside the `pixels` byte / stamp budgets — the messages never mix.
/// `sprite` placements share this budget, each counted at its template's
/// non-skip total before `scale` expansion.
pub(crate) const MAX_BATCH_GRID_UNITS: usize = 65_536;
/// Upper bound on the request-scoped `sprites` template map of one
/// `create_canvas` / `draw_batch` call (published as `maxProperties`).
pub(crate) const MAX_SPRITES: usize = 64;
/// Upper bound on `symmetry` nesting: a top-level `symmetry` scope is depth 1
/// and a `symmetry` inside one is depth 2; a third level rejects the batch in
/// the pre-execution pass.
pub(crate) const MAX_SYMMETRY_DEPTH: usize = 2;
/// Upper bound on one `match_colors` `colors` list (published as `maxItems`,
/// checked again at runtime).
pub(crate) const MAX_MATCH_COLORS: usize = 64;
/// `match_colors` `top_k` bounds and default: how many nearest candidates one
/// input color answers with (published as `minimum` / `maximum`, checked again
/// at runtime).
pub(crate) const MIN_MATCH_TOP_K: u32 = 1;
pub(crate) const MAX_MATCH_TOP_K: u32 = 10;
pub(crate) const DEFAULT_MATCH_TOP_K: usize = 3;

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Background {
    #[default]
    White,
    Empty,
}

/// The `save_image` export mode. `bfp` (the default) writes the data trio
/// `<stem>.bfp` + `<stem>.bflog.jsonl.zst` + `<stem>.manifest.json`; `all`
/// writes the trio plus the two PNGs. The variants carry no doc comments on
/// purpose: a commented variant would publish itself as a separate `const`
/// branch instead of the flat enum the wire contract promises.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExportOutput {
    #[default]
    Bfp,
    Pixel,
    Pattern,
    Both,
    All,
}

impl ExportOutput {
    /// The lowercase wire value (`bfp` / `pixel` / `pattern` / `both` / `all`),
    /// used by the `save_image` success message so it never echoes the Rust
    /// `Debug` spelling (`Bfp` / `Both`).
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ExportOutput::Bfp => "bfp",
            ExportOutput::Pixel => "pixel",
            ExportOutput::Pattern => "pattern",
            ExportOutput::Both => "both",
            ExportOutput::All => "all",
        }
    }
}

/// The preview attached to a `create_canvas` / `draw_batch` success response.
///
/// `Pixel` is the 8x pixel-art PNG, `Grid` the labeled 1px grid PNG of the
/// whole canvas and `None` a text-only answer that encodes no PNG at all.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PreviewMode {
    #[default]
    Pixel,
    Grid,
    None,
}

/// The PNGs a `save_image` answer attaches, independent of what the `output`
/// exports to disk.
///
/// `Pixel` (the default) always attaches exactly one dynamically upscaled
/// pixel-art PNG (`8..=32x`, long side `<= 1024px`, matching the disk pixel
/// export scale) — the pattern sheet never rides back into the model's context,
/// whatever the `output` exported — `All` attaches every PNG this `output`
/// exported and `None` answers with the saved paths and statistics only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReturnPreview {
    #[default]
    Pixel,
    All,
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateCanvasRequest {
    /// 图纸宽度（像素），范围 1..=128
    #[schemars(range(min = 1, max = MAX_SIZE))]
    pub(crate) width: u32,
    /// 图纸高度（像素），范围 1..=128
    #[schemars(range(min = 1, max = MAX_SIZE))]
    pub(crate) height: u32,
    /// 色卡包：只接受 `"221"`（唯一支持的 mard-221 色卡包，pack_id=1）。省略即 mard-221。创建时锁定、绘制中途不可更改。
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["221"]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) palette: Option<String>,
    /// 背景：white（默认，H2 白豆）或 empty（空格，不放豆）。
    #[serde(default)]
    pub(crate) background: Background,
    /// 可选铺底颜色（当前色表的中文名或 MARD 色号）。省略则沿用 background。指定后整张铺该色豆。不能与 background 为 empty 同时使用。
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) background_color: Option<String>,
    /// 可选初始绘制操作，与 draw_batch 的 ops 同构（按顺序原子执行，任一步非法则整次失败、不覆盖已有图纸）。至少 1 步、最多与 draw_batch 共用同一步数上限；成功后初始 ops 就是初始画面，undo 从 0 步开始。
    // `minItems` / `maxItems` read the shared batch cap so the schema cannot
    // drift from the runtime limit (locked in `mod tests`).
    #[serde(default)]
    #[schemars(
        with = "Vec<DrawOp>",
        extend("minItems" = 1, "maxItems" = MAX_BATCH_OPS)
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ops: Option<Vec<DrawOp>>,
    /// 请求级 sprite 模板字典：模板名（非空、按原样精确匹配）→ {legend, rows}，最多 64 个。模板与 grid 共用字符解析规则（空白剔除、等宽校验、. 跳过、- 清为空格，不是 H2 白豆）；只在本次 create_canvas 调用内有效，不写入画布状态、不跨调用保留（ADR-0001），用 sprite op 摆放；未被引用的模板同样校验格式与颜色
    #[serde(default)]
    #[schemars(extend(
        "maxProperties" = MAX_SPRITES,
        "propertyNames" = {"minLength": 1}
    ))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sprites: Option<BTreeMap<String, SpriteDef>>,
    /// 预览模式：pixel（8 倍 PNG）、grid（1px 网格线与 0 基坐标标注 PNG）或 none（只返回文本、不编码 PNG）。带 ops 时省略默认 pixel；未传 ops 且省略时只返回文本。
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["pixel", "grid", "none"]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) preview: Option<PreviewMode>,
    /// 可选私有创作上下文（如 `model`、`prompt`、`note`）：一个 JSON 对象，键是字符串，
    /// 值可以是字符串、数字、布尔、数组或对象，只写入作画日志的 header 行、不参与绘制与重放。不传时 header 与调用体验不多出任何字段。
    #[serde(default)]
    #[schemars(extend("additionalProperties" = true))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) context: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListColorsRequest {
    /// 未创建图纸时指定要列出的色卡包：只接受 `"221"`（mard-221），省略即 mard-221。已有图纸时忽略此参数，列出当前锁定色卡包。
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["221"]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) palette: Option<String>,
    /// 可选 MARD 色系过滤：`A`、`B`、`C`、`D`、`E`、`F`、`G`、`H`、`M` 之一，忽略首尾空白、大小写不敏感，只列出该色系的颜色（每行为「中文名 色号 #RRGGBB」）；省略则列出全部。非法值（如 `Z`、空串）返回工具错误并列出合法色系。
    #[serde(default)]
    #[schemars(
        with = "String",
        extend("enum" = ["A", "B", "C", "D", "E", "F", "G", "H", "M"])
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) series: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MatchColorsRequest {
    /// 目标色列表：1 到 64 个十六进制色值，每个形如 `#FF8800` 或 `ff8800`（可带 `#`、忽略首尾空白、6 位 ASCII 十六进制、大小写混写）；拒绝 3 位简写、8 位含透明度、非法字符与空字符串，多个非法项一次聚合报错（带 1 基序号与原值，最多列前 10 条）
    // `minItems` / `maxItems` read the shared cap so the schema cannot drift
    // from the runtime check in `server.rs` (locked in `mod tests`).
    #[schemars(extend("minItems" = 1, "maxItems" = MAX_MATCH_COLORS))]
    pub(crate) colors: Vec<String>,
    /// 匹配色卡包：只接受 `"221"`（mard-221），省略即 mard-221。未创建图纸时生效；已有图纸时忽略此参数，按画布锁定的色卡包匹配并在首行注明。
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["221"]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) palette: Option<String>,
    /// 每个输入色返回的候选数：1 到 10，默认 3；大于色表长度时截断为色表长度。
    #[serde(default)]
    #[schemars(
        with = "u32",
        range(min = MIN_MATCH_TOP_K, max = MAX_MATCH_TOP_K)
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_k: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawPixelsRequest {
    /// 全部像素写成一个字符串：`x y 颜色` 三元组，可用空格或换行分隔。例如 `0 0 正红 0 1 纯黑`。落点坐标为有界有符号整数 -128..=256，支持负号（如 `-2 0 F2`），区间外整次拒绝。最多 1 MiB（1048576 字节）、65536 个落点。任一非法则整批拒绝。
    pub(crate) pixels: String,
    /// 笔刷大小：`1`、`2`、`4` 或 `8`，默认 `1`。从落点向右下一次涂满 size×size 方块并裁剪到画布，不要求网格对齐（与几何图元描边足迹一致）。
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawLineRequest {
    /// 起点 X。几何坐标为有界有符号整数：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x0: i32,
    /// 起点 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y0: i32,
    /// 终点 X。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x1: i32,
    /// 终点 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y1: i32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// 线宽笔刷：1、2、4 或 8，默认 1。按画笔大小加粗，不要求网格对齐。
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawRectRequest {
    /// 对角起点 X（可大于 x1，自动归一化）。几何坐标为有界有符号整数：范围内的负坐标与右下越界自动裁剪，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x0: i32,
    /// 对角起点 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y0: i32,
    /// 对角终点 X。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x1: i32,
    /// 对角终点 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y1: i32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// true 为填充，false 为描边
    pub(crate) fill: bool,
    /// 描边时的线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawTriangleRequest {
    /// 顶点 A 的 X。几何坐标为有界有符号整数：范围内的负坐标与右下越界自动裁剪，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x0: i32,
    /// 顶点 A 的 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y0: i32,
    /// 顶点 B 的 X。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x1: i32,
    /// 顶点 B 的 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y1: i32,
    /// 顶点 C 的 X。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x2: i32,
    /// 顶点 C 的 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y2: i32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// true 为填充，false 为描边
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawCircleRequest {
    /// 占据方形的左上角 X。几何坐标为有界有符号整数：范围内的负坐标与右下越界自动裁剪，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x: i32,
    /// 占据方形的左上角 Y。同 x 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y: i32,
    /// 直径（格子数），必须 ≥ 1；超过 512 按 512。圆占据 diameter×diameter 格
    #[schemars(range(min = 1))]
    pub(crate) diameter: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawEllipseRequest {
    /// 占据矩形的左上角 X。几何坐标为有界有符号整数：范围内的负坐标与右下越界自动裁剪，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x: i32,
    /// 占据矩形的左上角 Y。同 x 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y: i32,
    /// 宽度（格子数），必须 ≥ 1；超过 512 按 512
    #[schemars(range(min = 1))]
    pub(crate) width: u32,
    /// 高度（格子数），必须 ≥ 1；超过 512 按 512。宽高相等时与同直径的圆逐格相同
    #[schemars(range(min = 1))]
    pub(crate) height: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

/// The `draw_batch` `diamond` op payload: the top-left anchored bounding box.
///
/// `deny_unknown_fields` strictly rejects the retired `cx`/`cy`/`rx`/`ry`
/// center/half-axis parameters along with any other unknown field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawDiamondRequest {
    /// 外接矩形左上角 X。几何坐标为有界有符号整数：范围内的负坐标与右下越界自动裁剪，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x: i32,
    /// 外接矩形左上角 Y。同 x 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y: i32,
    /// 外接矩形宽度（格子数），必须 ≥ 1；超过 512 按 512。奇数与偶数宽高的填充都严格左右、上下对称
    #[schemars(range(min = 1))]
    pub(crate) width: u32,
    /// 外接矩形高度（格子数），必须 ≥ 1；超过 512 按 512。顶点锚定外接矩形四边（奇边 1 格尖端、偶边 2 格尖端），四边全触达
    #[schemars(range(min = 1))]
    pub(crate) height: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；- 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

/// Schema stand-in for one bounded signed coordinate, so the `points` items of
/// `curve` publish the same `COORD_MIN..=COORD_MAX` range as the plain
/// coordinate fields. Deserialization still uses plain `i32` pairs.
#[allow(dead_code)] // Schema-only marker type: the field is never read.
#[derive(schemars::JsonSchema)]
pub(crate) struct BoundedCoord(#[schemars(range(min = COORD_MIN, max = COORD_MAX))] i32);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawCurveRequest {
    /// 路径点列表，每项为 [x, y]，至少 2 个点、最多 1024 个点。
    /// 2 点画直线；3 点为二次贝塞尔（中点为控制点）；4 点为三次贝塞尔（中间两点为控制点）；5 点及以上为向心 Catmull-Rom 过点平滑样条（曲线经过每个点、不等距点位不过冲）；自动剔除 L 形拐角且方向无关。
    /// 每个路径点都是有界有符号坐标：范围内的负坐标与右下越界自动裁剪出贴边曲线，范围外整次拒绝。
    // `minItems` 2 mirrors `Canvas::paint_curve`'s "at least 2 path points"
    // rejection and `maxItems` reads `MAX_CURVE_POINTS` directly, so neither
    // bound can drift from the runtime limit (locked in `mod tests`). The
    // closed fill raises the runtime floor to 3 path points in
    // `Canvas::paint_curve_fill`; one `points` field feeds both modes, so the
    // schema `minItems` stays 2 (locked in `mod tests`).
    #[schemars(
        with = "Vec<[BoundedCoord; 2]>",
        extend("minItems" = 2, "maxItems" = MAX_CURVE_POINTS)
    )]
    pub(crate) points: Vec<[i32; 2]>,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// 闭合填充开关，默认 false：false 为沿采样曲线描边（与不传该字段逐格一致）；true 为把采样折线首尾闭合后按整数格心奇偶规则（含边界）填充内部，并把闭合轮廓经过的全部格子一并计入（防止极细花瓣与尖端丢格）；此时至少需要 3 个路径点、不足整次拒绝，填充忽略 brush；`-` 把填充格清为空格（不是 H2 白豆）
    #[serde(default)]
    pub(crate) fill: bool,
    /// 线宽笔刷 1/2/4/8，默认 1。从落点向右下扩展 N×N（与 pixels 一致），坐标不必对齐网格；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

/// The `grid` character-matrix request: the `draw_batch` `grid` op payload (the
/// op wraps this very struct). Row parsing and the legend rules live in
/// `shapes::parse_grid_*`; the expansion happens in `Canvas::paint_grid`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GridRequest {
    /// 左上角 X。几何坐标为有界有符号整数：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x: i32,
    /// 左上角 Y。同 x 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y: i32,
    /// 字符图例：把单字符映射到当前锁定色表的规范化色号（中文名或 MARD 色号）或 -（- 清为空格，不是 H2 白豆）。键必须恰好是单个字符，不得重定义 .（跳过）、- 或空白字符；省略则默认空表，rows 中只允许 .、- 与被剔除的空白
    #[serde(default)]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) legend: BTreeMap<String, String>,
    /// 字符点阵行列表，非空；每行先剔除全部 ASCII 空白再按 Unicode 字符计列（可插入空格做视觉分组），各行剔除后的列数必须一致。. 固定跳过不覆盖已有格子；- 清为空格（不是 H2 白豆）；其余字符必须在 legend 中
    #[schemars(extend("minItems" = 1))]
    pub(crate) rows: Vec<String>,
    /// 逐格放大倍数 1..=8，默认 1：先做 flip_x/flip_y 翻转，再以 (x, y) 为左上角把每格铺成 scale×scale 实心方块，越出画布的部分裁剪
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 3, 4, 5, 6, 7, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) scale: Option<u32>,
    /// 左右翻转点阵，默认 false；与 flip_y 一同先于 scale 生效
    #[serde(default)]
    pub(crate) flip_x: bool,
    /// 上下翻转点阵，默认 false；与 flip_x 一同先于 scale 生效
    #[serde(default)]
    pub(crate) flip_y: bool,
}

/// The `sprite` payload of the `draw_batch` `sprite` op: place one named
/// template from the request-scoped `sprites` dictionary (the op wraps this
/// very struct). The template never outlives the call that defined it — the
/// canvas stores no template state (ADR-0001).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpriteRequest {
    /// 模板名：必须与本次请求 sprites 中定义的某个模板名完全一致（按原样精确匹配）。模板只在当次 create_canvas / draw_batch 调用内有效，不写入画布状态、不跨调用保留
    #[schemars(length(min = 1))]
    pub(crate) name: String,
    /// 左上角 X（经变换、放大后摆放矩形的左上角）。几何坐标为有界有符号整数 -128..=256：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x: i32,
    /// 左上角 Y。同 x 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y: i32,
    /// 逐格放大倍数 1..=8，默认 1。变换顺序固定：先 rotate，再 flip_x/flip_y，最后 scale 以 (x, y) 为左上角把变换后的每格铺成 scale×scale 实心方块，越出画布的部分裁剪
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 3, 4, 5, 6, 7, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) scale: Option<u32>,
    /// 顺时针旋转角度：0（默认）、90、180、270 之一。变换顺序固定：先 rotate，再 flip_x/flip_y，最后 scale
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [0, 90, 180, 270]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rotate: Option<u32>,
    /// 左右翻转，默认 false；作用于旋转后的矩阵，在 rotate 之后、scale 之前生效
    #[serde(default)]
    pub(crate) flip_x: bool,
    /// 上下翻转，默认 false；作用于旋转后的矩阵，与 flip_x 一同在 rotate 之后、scale 之前生效
    #[serde(default)]
    pub(crate) flip_y: bool,
    /// 局部图例覆盖：与模板 legend 按同名键合并、op 侧优先，未覆盖的字符沿用模板映射。键必须恰好是单个字符，不得重定义 .（跳过）、- 或空白字符；值为规范化色号（当前色表的中文名或 MARD 色号）或 -（- 清为空格，不是 H2 白豆）
    #[serde(default)]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) legend: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PolygonRequest {
    /// 顶点列表，每项为 [x, y]，至少 3 个顶点、最多 1024 个顶点，末点到首点自动闭合。每个坐标都是有界有符号整数 -128..=256：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝。
    // `minItems` 3 mirrors `Canvas::paint_polygon`'s "at least 3 vertices"
    // rejection and `maxItems` reads `MAX_POLYGON_POINTS` directly, so neither
    // bound can drift from the runtime limit (locked in `mod tests`).
    #[schemars(
        with = "Vec<[BoundedCoord; 2]>",
        extend("minItems" = 3, "maxItems" = MAX_POLYGON_POINTS)
    )]
    pub(crate) points: Vec<[i32; 2]>,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// true 为按整数格心奇偶规则（顶点为格心、含边界）填充多边形内部，false 为沿顶点连线首尾闭合描边
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1。从落点向右下扩展 N×N（与 pixels 一致），坐标不必对齐网格；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

/// The `draw_batch` `rounded_rect` op payload (the op wraps this very struct).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoundedRectRequest {
    /// 对角起点 X（可大于 x1，反序自动归一化）。几何坐标为有界有符号整数 -128..=256：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x0: i32,
    /// 对角起点 Y。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y0: i32,
    /// 对角终点 X（含端点）。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) x1: i32,
    /// 对角终点 Y（含端点）。同 x0 的范围与裁剪规则
    #[schemars(range(min = COORD_MIN, max = COORD_MAX))]
    pub(crate) y1: i32,
    /// 圆角半径（格子数），非负整数。radius 为 0 时与同坐标、同 fill、同颜色的 rect 逐格一致；超过短边一半时自动钳位到短边一半（不报错）；大于 0 时四角按直径 min(2×radius+1, min(w, h)) 的 Zingl 像素圆弧裁出圆角（radius=1 在 ≥3×3 矩形上即切去四角，满半径正方形与同边长圆逐格一致），填充严格左右、上下对称
    #[schemars(range(min = 0))]
    pub(crate) radius: u32,
    /// 规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1。从落点向右下扩展 N×N（与 pixels 一致），坐标不必对齐网格；填充时忽略
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [1, 2, 4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UndoRequest {
    /// 撤回步数，必须是大于等于 1 的整数，默认 1。每次成功的 draw_batch 调用记为一步（create_canvas 的初始 ops 不计步）。
    #[serde(default)]
    #[schemars(with = "u32", range(min = 1))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) steps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FloodFillRequest {
    /// 种子点 X，必须在图纸范围内
    pub(crate) x: u32,
    /// 种子点 Y
    pub(crate) y: u32,
    /// 填充颜色；替换与种子点相连的同色号区域（四连通），空格与白豆分开处理；可用 - 清为空格
    pub(crate) color: String,
}

/// The single `replace_color` request and the `draw_batch` `replace_color` op
/// payload (the op wraps this very struct).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplaceColorRequest {
    /// 要替换的源颜色：当前色表的中文名、MARD 色号，或 -（空格，不是 H2 白豆）。与 to 成对给出，二者与 map 互斥
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) from: Option<String>,
    /// 替换成的目标颜色：当前色表的中文名、MARD 色号，或 -（清为空格，不是 H2 白豆）。与 from 成对给出，二者与 map 互斥
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) to: Option<String>,
    /// 批量映射（换色表）：源色→新色的键值对，键和值都接受当前色表的中文名、MARD 色号或 -。与 from/to 互斥：要么同时给 from 与 to，要么只给非空 map。多个键解析为同一源色却映射到不同新值时按冲突拒绝；单遍原子替换，A→B、B→C 不串色
    #[serde(default)]
    #[schemars(extend("minProperties" = 1))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) map: Option<BTreeMap<String, String>>,
    /// 可选区域起点 X，含端点，可大于 x1，自动归一化。x0/y0/x1/y1 必须 4 个全给或全省略，省略时替换整张图纸
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) x0: Option<u32>,
    /// 可选区域起点 Y。与 x0/x1/y1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) y0: Option<u32>,
    /// 可选区域终点 X。与 x0/y0/y1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) x1: Option<u32>,
    /// 可选区域终点 Y。与 x0/y0/x1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) y1: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dx: Option<i32>,
    /// 相对位移 Y，可负。与 tx/ty 互斥。
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dy: Option<i32>,
    /// 目标区域左上角绝对 X。与 dx/dy 互斥。
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tx: Option<i32>,
    /// 目标区域左上角绝对 Y。与 dx/dy 互斥。
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ty: Option<i32>,
    /// 可选，true 时源区域的空格不覆盖目标格子（透明叠加，只复制非空豆子）；默认 false，目标整块覆盖（空格也覆盖）
    #[serde(default)]
    pub(crate) skip_empty: bool,
}

/// The `mirror` payload of the `draw_batch` `mirror` op: mirror-copy one source
/// area onto the far side of an axis while keeping the source (never an
/// in-place flip).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MirrorRequest {
    /// 可选源区域起点 X，含端点，可大于 x1，自动归一化。x0/y0/x1/y1 必须 4 个全给或全省略，端点必须在画布内；省略时 horizontal 取 sx <= floor(center) 的左半画布为源、vertical 取 sy <= floor(center) 的上半画布为源
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) x0: Option<u32>,
    /// 可选源区域起点 Y。与 x0/x1/y1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) y0: Option<u32>,
    /// 可选源区域终点 X。与 x0/y0/y1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) x1: Option<u32>,
    /// 可选源区域终点 Y。与 x0/y0/x1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) y1: Option<u32>,
    /// 镜像轴：horizontal 沿垂直中轴把源区域镜像复制到左右另一侧（x 映射）、vertical 沿水平中轴镜像复制到上下另一侧（y 映射），源区域一律保留。忽略首尾空白、大小写不敏感
    #[schemars(with = "String", extend("enum" = ["horizontal", "vertical"]))]
    pub(crate) axis: String,
    /// 镜像中轴位置，必须是有限数值且为 0.5 的整数倍（如 15.0 或 15.5）：axis 为 horizontal 时范围 0.0..=(width-1)、vertical 时 0.0..=(height-1)；省略时默认几何中心 (width-1)/2.0 / (height-1)/2.0，奇偶宽高都对齐。设 center2=round(center*2)，源格 (sx,sy) 映射到 (center2-sx, sy)（horizontal）或 (sx, center2-sy)（vertical），越出画布的格子裁剪
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) center: Option<f64>,
    /// 是否跳过源空格，默认 true：为 true 时源区域的空格不覆盖目标已有格子，false 时目标整块覆盖（空格也覆盖）；源与目标重叠时先完整快照源区域再写目标
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) skip_empty: Option<bool>,
}

/// The `outline` payload of the `draw_batch` `outline` op: wrap the subject with
/// a one-cell automatic outline ring.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutlineRequest {
    /// 描边颜色：规范化色号（当前色表的中文名或 MARD 色号）；`-` 清为空格（不是 H2 白豆）
    pub(crate) color: String,
    /// 邻域连通方式：4 为上下左右 4 邻域（默认 4）、8 为含对角的 8 邻域；扫描格等于 background 且邻域内至少 1 格不等于 background（即主体豆子）时改写为 color
    #[serde(default)]
    #[schemars(with = "u32", extend("enum" = [4, 8]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) connectivity: Option<u32>,
    /// 视为「外部底色」的格目标：当前色表的中文名、MARD 色号，或 - 表示空格（不是 H2 白豆），默认 -；白豆底可传 H2——只有等于它且紧邻主体的格子才会被描边改写
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) background: Option<String>,
    /// 可选扫描区域起点 X，含端点，可大于 x1，自动归一化。x0/y0/x1/y1 必须 4 个全给或全省略，端点必须在画布内；省略时扫描整张图纸
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) x0: Option<u32>,
    /// 可选扫描区域起点 Y。与 x0/x1/y1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) y0: Option<u32>,
    /// 可选扫描区域终点 X。与 x0/y0/y1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) x1: Option<u32>,
    /// 可选扫描区域终点 Y。与 x0/y0/x1 同时给出或同时省略
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) y1: Option<u32>,
}

/// The `symmetry` payload of the `draw_batch` `symmetry` op: the symmetric
/// drawing scope whose sub-operations mirror every cell they write — a picture
/// only ever paints half (or one quadrant) of itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SymmetryRequest {
    /// 对称轴：x 沿垂直中轴左右对称（写入格 (gx,gy) 同步到 (cx2-gx, gy)）、y 沿水平中轴上下对称（同步到 (gx, cy2-gy)）、both 同时两个方向四向对称；忽略首尾空白、大小写不敏感
    #[schemars(with = "String", extend("enum" = ["x", "y", "both"]))]
    pub(crate) axis: String,
    /// 对称中轴 X，必须是有限数值且为 0.5 的整数倍（如 15.0 或 15.5），范围 0.0..=(width-1)；省略默认几何中心 (width-1)/2.0，奇偶宽高都对齐。设 cx2=round(center_x*2)，写入格 (gx,gy) 同步到 (cx2-gx, gy)，越出画布裁剪、落在中轴上的格子只写一次
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) center_x: Option<f64>,
    /// 对称中轴 Y，同 center_x 的 0.5 整数倍规则，范围 0.0..=(height-1)；省略默认 (height-1)/2.0。设 cy2=round(center_y*2)，写入格 (gx,gy) 同步到 (gx, cy2-gy)
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) center_y: Option<f64>,
    /// 子操作列表（至少 1 个，元素与 draw_batch 的 ops 同构，可再嵌 symmetry 但嵌套不超过 2 层）：作用域内子操作写入的每一格（含 - 清为空格（不是 H2 白豆））都同步写到对称位置，任何子操作都自动获得对称语义；子操作按顺序执行、每步完成后立即同步，展开后的每个子操作计入整批 1024 步上限，整批只记一步 undo
    #[schemars(extend("minItems" = 1, "maxItems" = MAX_BATCH_OPS))]
    pub(crate) ops: Vec<DrawOp>,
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
    /// 像素菱形。左上角 (x, y) 与外接矩形宽 width、高 height（≥1，超过 512 按 512，奇数与偶数宽高都支持），顶点锚定四边（奇边 1 格尖端、偶边 2 格尖端，四向与转置严格对称）；fill=false 取该填充的 1 格轮廓
    Diamond(DrawDiamondRequest),
    /// 曲线：points 为 [x,y] 列表；2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点向心 Catmull-Rom 过点平滑样条（自动剔除 L 形拐角、方向无关）；fill=true 时首尾闭合按整数格心奇偶规则（含边界）填充内部（至少 3 个路径点），fill=false（默认）沿采样曲线描边
    Curve(DrawCurveRequest),
    /// 字符点阵（与 preview 的 grid 网格预览模式互不相干）：rows 为按行的字符矩阵，legend 把单字符映射到规范化色号或 -；. 跳过不覆盖已有格子、- 清为空格（不是 H2 白豆）；先 flip_x/flip_y 翻转点阵，再以 (x, y) 为左上角按 scale×scale 实心方块展开写入并裁剪
    Grid(GridRequest),
    /// 摆放 sprite 模板：name 引用本次请求 sprites 里定义的模板（模板只在当次调用内有效、不跨调用保留），以 (x, y) 为左上角写入。变换顺序固定：先 rotate（顺时针 0/90/180/270），再 flip_x/flip_y（作用于旋转后的矩阵），最后按 scale（1..=8）逐格铺成实心方块并裁剪；legend 为局部图例覆盖（与模板同名键合并、op 侧优先），. 跳过不覆盖、- 清为空格（不是 H2 白豆）
    Sprite(SpriteRequest),
    /// 任意多边形：points 为 [x, y] 顶点列（3 到 1024 个，顶点为格心，末点到首点自动闭合）；fill=true 按整数格心奇偶规则（含边界）填充内部，fill=false 对每对相邻顶点（含末点到首点的闭合边）用等步长对称像素直线首尾闭合描边（描边可用 brush）
    Polygon(PolygonRequest),
    /// 圆角矩形：对角两点 (x0,y0)-(x1,y1)（含端点，反序自动归一化）与圆角半径 radius；radius 为 0 时与同坐标、同 fill、同颜色的 rect 逐格一致，超过短边一半自动钳位到短边一半（不报错）；大于 0 时四角按直径 min(2×radius+1, min(w, h)) 的 Zingl 像素圆弧裁出圆角，填充严格左右、上下对称；fill=true 填充、fill=false 取该填充的 1 格轮廓（描边可用 brush 向右下扩展 N×N 并裁剪，填充忽略 brush）
    RoundedRect(RoundedRectRequest),
    /// 油漆桶
    FloodFill(FloodFillRequest),
    /// 无状态换色：from 与 to 成对给定做单组替换，或只给非空 map 做批量映射（两者互斥；单遍原子替换，A→B、B→C 不串色）
    ReplaceColor(ReplaceColorRequest),
    /// 复制区域：源矩形保留，目标矩形允许超出画布并按画布裁剪（完全裁空产生警告且不改画布）；skip_empty 为 true 时源空格不覆盖目标格子
    CopyRegion(RegionRequest),
    /// 镜像复制（源区域保留）：把源区域沿轴线镜像复制到轴线另一侧。axis 取 horizontal（沿垂直中轴左右镜像复制，x 映射）或 vertical（沿水平中轴上下镜像复制，y 映射），忽略首尾空白、大小写不敏感；center 为 0.5 整数倍的中轴（省略默认几何中心 (width-1)/2.0 / (height-1)/2.0，奇偶宽高都对齐）；设 center2=round(center*2)，源格 (sx,sy) 映射到 (center2-sx, sy) 或 (sx, center2-sy)，越出画布裁剪；可选源区域 x0/y0/x1/y1 必须 4 个全给或全省略（省略取 sx <= floor(center) 的左半 / sy <= floor(center) 的上半）；skip_empty 默认 true 不拿源空格覆盖目标已有格子；结果无变化不写画布、不记 undo
    Mirror(MirrorRequest),
    /// 自动外轮廓描边：对扫描范围（可选区域 x0/y0/x1/y1 必须 4 个全给或全省略，省略时整图）内每个格子读操作前快照，等于 background（默认 - 空格）且 4/8 邻域（connectivity，默认 4）内至少 1 格不等于 background 的格子改写为 color；邻域判定读操作前整图快照、只避开画布越界（区域外的主体也算邻居），两阶段写入只包 1 格宽、绝不连锁蔓延；color 为 - 时把描边格清为空格（不是 H2 白豆）
    Outline(OutlineRequest),
    /// 对称绘制作用域：子 ops 正常顺序执行，每个被写入的格子（含清为空格）都同步写到对称位置——axis 为 x 时 (cx2-gx, gy)、y 时 (gx, cy2-gy)、both 时四个象限；center_x/center_y 为 0.5 整数倍中轴（省略默认几何中心，奇偶宽高都对齐），越出画布裁剪、中轴格只写一次；ops 非空、可嵌套 symmetry 但不超过 2 层，展开后的子操作计入整批 1024 步上限，任何子操作（grid/sprite/polygon/curve/mirror/outline/pixels/…）都自动获得对称语义
    Symmetry(SymmetryRequest),
    /// 散点/方块笔刷落点，与 `x y 颜色` 三元组文本同义；坐标为 -128..=256 的有界有符号整数，粗笔刷向右下铺 N×N 并裁剪
    Pixels(DrawPixelsRequest),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawBatchRequest {
    /// 有序绘制操作；按数组顺序执行。任一步失败则整批拒绝、画布不变。最多 1024 步。所有 pixels 操作累计的原始字节数不超过 2 MiB（2097152 字节）、总落点数不超过 65536，超出时执行前整批拒绝。
    // `maxItems` reads `MAX_BATCH_OPS` directly so the schema cannot drift from
    // the runtime cap in `server.rs` (locked in `mod tests`).
    #[schemars(extend("minItems" = 1, "maxItems" = MAX_BATCH_OPS))]
    pub(crate) ops: Vec<DrawOp>,
    /// 请求级 sprite 模板字典：模板名（非空、按原样精确匹配）→ {legend, rows}，最多 64 个。模板与 grid 共用字符解析规则（空白剔除、等宽校验、. 跳过、- 清为空格，不是 H2 白豆）；只在本次 draw_batch 调用内有效，不写入画布状态、不跨调用保留（ADR-0001），用 sprite op 摆放；未被引用的模板同样校验格式与颜色
    #[serde(default)]
    #[schemars(extend(
        "maxProperties" = MAX_SPRITES,
        "propertyNames" = {"minLength": 1}
    ))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sprites: Option<BTreeMap<String, SpriteDef>>,
    /// 预览模式：pixel（默认，8 倍 PNG）、grid（带 1px 细网格线与外围 0 基坐标标注的 PNG）或 none（只返回文本、不编码 PNG）。
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["pixel", "grid", "none"]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) preview: Option<PreviewMode>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveImageRequest {
    /// 必填：目标保存目录（绝对路径或相对路径，目录不存在会自动创建）。只要用户指定了保存路径或目标文件夹，必须在此直接传入，严禁先存到其他目录再重复导出或手动复制文件造成两处重复落盘。绝对路径直接保存到该目录；相对路径按「启动参数 --output-dir → 客户端工作空间根目录（MCP roots）→ 当前工作目录下的 ./output」为基准解析（例如传 `"output"` 或 `"."`）。禁止空字符串或空白字符。
    #[schemars(length(min = 1))]
    pub(crate) dir: String,
    /// 可选文件名，例如 `cat.bfp` 或 `cat.png`，不填则按时间戳自动命名。不覆盖已有文件；任一派生目标已存在则整次拒绝、不写任何文件。仅允许 ASCII 字母、数字、点、下划线和连字符；禁止路径、空名、尾点、空主干名（`.png`、`..png`）、以 `.` 或 `-` 开头的名字（`.hidden.png`、`-a.png`）、Windows 设备名。可省略扩展名，或带与所选 output 匹配的扩展名（如 `.bfp` / `.png`，大小写不敏感，不匹配即拒绝）；补全派生名后每个文件名最多 200 字节。自动命名重名时最多尝试 100 个数字后缀，`-k` 插在派生后缀之前（`<base>-1.bfp` / `<base>-1.png` + `<base>-1-pattern.png`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) filename: Option<String>,
    /// 导出模式：bfp（默认，写出 <stem>.bfp + <stem>.bflog.jsonl.zst + <stem>.manifest.json 三件套）、pixel（按尺寸动态最近邻放大的像素画 PNG：目标长边 ≤ 1024px，整数倍 8..=32×）、pattern（四边序号、逐格色号、计数线与色号数量图例的拼豆图纸 PNG）、both（放大像素画 + 图纸，图纸文件名在扩展名前加 -pattern）或 all（三件套 + 两张 PNG 共五份，共享主干名）。默认出图均使用放大倍率的像素图；如果不是用户明确要求，请不要自行生成或输出 1× 像素原图。
    #[serde(default)]
    #[schemars(extend("default" = "bfp"))]
    pub(crate) output: ExportOutput,
    /// 回传预览：pixel（默认）只附带 1 张与落盘倍率一致的动态放大像素画 PNG（目标长边 ≤ 1024px，整数倍 8..=32×）；all 附带本次 output 导出的全部 PNG（output=bfp 时为 0 张）；none 只返回保存路径与统计文本，不附带任何 PNG。无论 output 是 pattern、both 还是 bfp，pixel 都不回传拼豆图纸，也不回传 1× 像素原图。
    #[serde(default)]
    #[schemars(
        with = "String",
        extend("enum" = ["pixel", "all", "none"], "default" = "pixel")
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) return_preview: Option<ReturnPreview>,
    /// 是否在拼豆图纸右上角显示品牌标识（「关注」徽标与「豆图工坊」），默认 true（仅影响含拼豆图纸的 pattern / both / all 导出）。如果不是用户明确指出来，请不要取消右上角的标识（不要设为 false）。
    #[serde(default = "default_true")]
    #[schemars(extend("default" = true))]
    pub(crate) show_brand: bool,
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
        let x = parse_pixel_coord(x_raw, 'X')?;
        let y = parse_pixel_coord(y_raw, 'Y')?;
        updates.push(PixelUpdate {
            x,
            y,
            color: color.to_string(),
        });
    }
    Ok(updates)
}

/// One signed `pixels` coordinate inside `COORD_MIN..=COORD_MAX`.
///
/// The text form carries a sign (`-2 0 F2` is a legal triplet); a non-integer
/// or an out-of-range value names the accepted bounds and rejects the payload.
fn parse_pixel_coord(raw: &str, axis: char) -> Result<i32, String> {
    raw.parse::<i32>()
        .ok()
        .filter(|value| (COORD_MIN..=COORD_MAX).contains(value))
        .ok_or_else(|| {
            format!("无效的 {axis} 坐标「{raw}」，必须是 {COORD_MIN}..={COORD_MAX} 范围内的整数。")
        })
}

/// One `pixels` payload parsed up front: either its updates or the untouched
/// [`parse_pixels`] message, kept so execution can report a malformed payload
/// at its own op position with the original wording.
pub(crate) type ParsedPixels = Result<Vec<PixelUpdate>, String>;

/// One op's pre-execution parse result: the `pixels` payload parse of a
/// `pixels` step, plus the same for each `symmetry` child — one entry per op
/// in tree order, so execution replays the matching parse instead of
/// tokenizing twice.
#[derive(Debug, Default)]
pub(crate) struct PreparedOp {
    /// The parse outcome of this step's `pixels` payload, `None` for every
    /// other op.
    pub(crate) pixels: Option<ParsedPixels>,
    /// The same result for each `symmetry` sub-operation, in order.
    pub(crate) children: Vec<PreparedOp>,
}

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

/// Aggregate `grid` budget of one `create_canvas` / `draw_batch` call, checked
/// before the first op runs. Its own layer over [`BatchPixelsBudget`], with its
/// own messages.
#[derive(Debug)]
pub(crate) enum BatchGridBudget {
    /// One `grid` covers more than [`MAX_GRID_CELLS`] cells before expansion.
    SingleGrid {
        /// Step label of the oversized `grid`: `第 n 步` at the batch top level
        /// and the nested `（symmetry）的子操作第 k 步` chain below it.
        step: String,
        /// Row count of that `grid`.
        rows: usize,
        /// Widest stripped row of that `grid`, standing in for its column count.
        cols: usize,
    },
    /// One `sprites` template covers more than [`MAX_GRID_CELLS`] cells before
    /// expansion and before any `sprite` placement scales it.
    SingleTemplate {
        /// Name of the oversized template.
        name: String,
        /// Row count of that template.
        rows: usize,
        /// Widest stripped row of that template, standing in for its column count.
        cols: usize,
    },
    /// The non-skip marks of every `grid` and every `sprite` placement in the
    /// batch exceed [`MAX_BATCH_GRID_UNITS`] — the two share one total, each
    /// placement counted at its template's non-skip marks before `scale`
    /// expansion.
    Units(usize),
}

impl BatchGridBudget {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::SingleGrid { step, rows, cols } => format!(
                "grid 预算超限：单个 grid 展开前（行数×列数）不能超过 {MAX_GRID_CELLS} 格，{step}当前 {rows} 行 × {cols} 列 = {} 格。执行前整批拒绝，画布与 undo 历史不变。",
                rows.saturating_mul(*cols)
            ),
            Self::SingleTemplate { name, rows, cols } => format!(
                "grid 预算超限：单个 sprite 模板展开前（行数×列数）不能超过 {MAX_GRID_CELLS} 格，模板「{name}」当前 {rows} 行 × {cols} 列 = {} 格。执行前整批拒绝，画布与 undo 历史不变。",
                rows.saturating_mul(*cols)
            ),
            Self::Units(total) => format!(
                "grid 预算超限：单批所有 grid 与 sprite 摆放的非跳过单元（非 `.` 字符）总数不能超过 {MAX_BATCH_GRID_UNITS}，当前 {total} 个（每次 sprite 摆放按模板的非跳过单元数计，展开前、不含 scale 放大）。执行前整批拒绝，画布与 undo 历史不变。"
            ),
        }
    }
}

/// `draw_batch` pre-execution pass over its `grid` and `sprite` ops plus the
/// request's `sprites` templates: enforce the per-matrix expansion cap
/// ([`MAX_GRID_CELLS`] covered cells before `scale` expansion — one `grid`, or
/// one template regardless of how often it is placed) and the batch's shared
/// non-skip total ([`MAX_BATCH_GRID_UNITS`]) before the first op runs. Rows are
/// measured after the same ASCII-whitespace strip the parser applies: `.`
/// marks count as covered cells against the per-matrix cap and as skips against
/// the batch total, and one `sprite` placement counts its template's non-skip
/// marks before `scale` expansion. A ragged matrix is counted at its widest
/// row, so the budget can never undercount a matrix the parser rejects anyway.
/// A `symmetry` scope's sub-operations count exactly like top-level ones and an
/// offender is named by its nested step label.
pub(crate) fn check_grid_budget(
    ops: &[DrawOp],
    sprites: &BTreeMap<String, SpriteDef>,
) -> Result<(), BatchGridBudget> {
    // Pass 1: each `grid` alone must fit the expansion cap, reported in step
    // order — `symmetry` children included, under their nested step label.
    check_single_grid_budget(ops, None)?;
    // Pass 1b: every template — referenced or not — must fit the same
    // expansion cap under its own name.
    for (name, template) in sprites {
        let cols = template
            .rows
            .iter()
            .map(|row| grid_columns(row).len())
            .max()
            .unwrap_or(0);
        let cells = template.rows.len().saturating_mul(cols);
        if cells > MAX_GRID_CELLS {
            return Err(BatchGridBudget::SingleTemplate {
                name: name.clone(),
                rows: template.rows.len(),
                cols,
            });
        }
    }
    // Pass 2: the non-skip marks of all `grid` ops and all `sprite` placements
    // together must fit the shared batch cap, short-circuiting on the op that
    // crosses it. A placement of an undefined template contributes nothing here
    // — its step is rejected by the aggregated pre-validation anyway.
    let mut units = 0usize;
    accumulate_grid_units(ops, sprites, &mut units)?;
    Ok(())
}

/// The `第 n 步` label of one batch op, extended with the
/// `（symmetry）的子操作第 k 步` chain of every enclosing scope — the same
/// nested wording the aggregated batch errors and warnings use. Only a
/// `symmetry` scope holds sub-operations, so `symmetry` is always the parent
/// name in the chain.
fn child_step_label(parent: &str, step: usize) -> String {
    format!("{parent}（symmetry）的子操作第 {step} 步")
}

fn check_single_grid_budget(
    ops: &[DrawOp],
    parent_label: Option<&str>,
) -> Result<(), BatchGridBudget> {
    for (index, op) in ops.iter().enumerate() {
        let label = match parent_label {
            None => format!("第 {} 步", index + 1),
            Some(parent) => child_step_label(parent, index + 1),
        };
        match op {
            DrawOp::Grid(GridRequest { rows, .. }) => {
                let cols = rows
                    .iter()
                    .map(|row| grid_columns(row).len())
                    .max()
                    .unwrap_or(0);
                let cells = rows.len().saturating_mul(cols);
                if cells > MAX_GRID_CELLS {
                    return Err(BatchGridBudget::SingleGrid {
                        step: label,
                        rows: rows.len(),
                        cols,
                    });
                }
            }
            DrawOp::Symmetry(SymmetryRequest { ops, .. }) => {
                check_single_grid_budget(ops, Some(&label))?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn accumulate_grid_units(
    ops: &[DrawOp],
    sprites: &BTreeMap<String, SpriteDef>,
    units: &mut usize,
) -> Result<(), BatchGridBudget> {
    for op in ops {
        match op {
            DrawOp::Grid(GridRequest { rows, .. }) => {
                for row in rows {
                    *units += grid_columns(row).iter().filter(|ch| **ch != '.').count();
                }
            }
            DrawOp::Sprite(SpriteRequest { name, .. }) => {
                if let Some(template) = sprites.get(name) {
                    for row in &template.rows {
                        *units += grid_columns(row).iter().filter(|ch| **ch != '.').count();
                    }
                }
            }
            DrawOp::Symmetry(SymmetryRequest { ops, .. }) => {
                accumulate_grid_units(ops, sprites, units)?;
                continue;
            }
            _ => continue,
        }
        if *units > MAX_BATCH_GRID_UNITS {
            return Err(BatchGridBudget::Units(*units));
        }
    }
    Ok(())
}

/// Request-level validation of the `sprites` template dictionary, shared by
/// `draw_batch` and `create_canvas`'s initial-`ops` path. It runs before any
/// canvas work over every definition — referenced by a `sprite` step or not —
/// so no malformed template survives as a silent error, and its answers are
/// single request-level rejections like the budget ones (no step numbers).
///
/// `pack` is the locked color-card pack the legend values must resolve
/// against; both entry points hand it over whenever `sprites` is set, and an
/// empty dictionary needs no pack at all.
pub(crate) fn check_sprites(
    sprites: &BTreeMap<String, SpriteDef>,
    pack: Option<&'static PalettePack>,
) -> Result<(), String> {
    if sprites.is_empty() {
        return Ok(());
    }
    let pack = pack.ok_or_else(|| {
        "sprites 模板需要当前锁定色卡包才能校验，但调用方没有提供色卡包。".to_string()
    })?;
    if sprites.len() > MAX_SPRITES {
        return Err(format!(
            "sprites 模板不能超过 {MAX_SPRITES} 个，当前 {} 个。执行前整批拒绝，画布与 undo 历史不变。",
            sprites.len()
        ));
    }
    for (name, template) in sprites {
        if name.trim().is_empty() {
            return Err(
                "sprites 模板名不能为空（也不能全为空白）。执行前整批拒绝，画布与 undo 历史不变。"
                    .into(),
            );
        }
        let legend = shapes::parse_grid_legend(&template.legend).map_err(|message| {
            format!(
                "sprites 模板「{name}」的 legend 非法：{message}执行前整批拒绝，画布与 undo 历史不变。"
            )
        })?;
        shapes::parse_grid_rows(&template.rows, &legend).map_err(|message| {
            format!(
                "sprites 模板「{name}」的 rows 非法：{message}执行前整批拒绝，画布与 undo 历史不变。"
            )
        })?;
        for value in template.legend.values() {
            if value.trim() == "-" {
                continue;
            }
            if pack.resolve(value).is_none() {
                let unknown = CanvasError::UnknownColor {
                    color: value.clone(),
                    pack,
                };
                return Err(format!(
                    "sprites 模板「{name}」的 legend 颜色非法：{unknown}执行前整批拒绝，画布与 undo 历史不变。"
                ));
            }
        }
    }
    Ok(())
}

/// `draw_batch` pre-execution pass over its `pixels` ops: enforce the aggregate
/// budgets — [`MAX_BATCH_PIXEL_BYTES`] raw bytes summed over every `pixels`
/// string and [`MAX_STAMPS`] stamps summed over every parsed triplet — before
/// the first op runs. The byte budget is checked first and needs no parsing, so
/// an over-budget batch never allocates a parse result; the stamp budget is
/// checked while parsing, short-circuiting on the op that crosses it. A
/// `symmetry` scope's sub-operations count into both budgets exactly like
/// top-level payloads. The result aligns with the op tree — one [`PreparedOp`]
/// per op with the matching children — so execution reuses this parse instead
/// of tokenizing twice and still reports a malformed payload in op order with
/// the original message (a payload that fails to parse contributes no triplets,
/// and the batch is rejected at that op anyway).
pub(crate) fn parse_batch_pixels(ops: &[DrawOp]) -> Result<Vec<PreparedOp>, BatchPixelsBudget> {
    // Pass 1 sums the raw byte lengths only. Measuring needs no tokenizing, so
    // an over-budget batch is rejected before a single `parse_pixels` allocation
    // happens — the old order allocated every payload first and checked after.
    let mut bytes = 0usize;
    sum_pixels_bytes(ops, &mut bytes);
    if bytes > MAX_BATCH_PIXEL_BYTES {
        return Err(BatchPixelsBudget::Bytes(bytes));
    }

    // Pass 2 parses each payload exactly once and short-circuits the stamp
    // budget on the op that crosses it, instead of finishing the whole batch
    // first. The reported total is therefore the running sum at the crossing
    // op, which is always above the cap by at least one.
    let mut stamps = 0usize;
    parse_prepared_ops(ops, &mut stamps)
}

fn sum_pixels_bytes(ops: &[DrawOp], bytes: &mut usize) {
    for op in ops {
        match op {
            DrawOp::Pixels(DrawPixelsRequest { pixels, .. }) => *bytes += pixels.len(),
            DrawOp::Symmetry(SymmetryRequest { ops, .. }) => sum_pixels_bytes(ops, bytes),
            _ => {}
        }
    }
}

fn parse_prepared_ops(
    ops: &[DrawOp],
    stamps: &mut usize,
) -> Result<Vec<PreparedOp>, BatchPixelsBudget> {
    let mut parsed = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            DrawOp::Pixels(DrawPixelsRequest { pixels, .. }) => {
                let outcome = parse_pixels(pixels);
                if let Ok(updates) = &outcome {
                    *stamps += updates.len();
                    if *stamps > MAX_STAMPS {
                        return Err(BatchPixelsBudget::Stamps(*stamps));
                    }
                }
                parsed.push(PreparedOp {
                    pixels: Some(outcome),
                    children: Vec::new(),
                });
            }
            DrawOp::Symmetry(SymmetryRequest { ops, .. }) => parsed.push(PreparedOp {
                pixels: None,
                children: parse_prepared_ops(ops, stamps)?,
            }),
            _ => parsed.push(PreparedOp::default()),
        }
    }
    Ok(parsed)
}

/// Every op of one batch with its `symmetry` sub-operations expanded: one
/// count per executed step, sharing the `MAX_BATCH_OPS` cap.
pub(crate) fn expanded_op_count(ops: &[DrawOp]) -> usize {
    ops.iter()
        .map(|op| match op {
            DrawOp::Symmetry(SymmetryRequest { ops, .. }) => 1 + expanded_op_count(ops),
            _ => 1,
        })
        .sum()
}

/// Pre-execution `symmetry` structure check: the nesting of `symmetry` scopes
/// stays within [`MAX_SYMMETRY_DEPTH`] (the top level is depth 1), and the
/// offender is named by its nested step label in the shared batch-rejection
/// wording.
pub(crate) fn check_symmetry_depth(ops: &[DrawOp]) -> Result<(), String> {
    walk_symmetry_depth(ops, None, 0)
}

fn walk_symmetry_depth(
    ops: &[DrawOp],
    parent_label: Option<&str>,
    depth: usize,
) -> Result<(), String> {
    for (index, op) in ops.iter().enumerate() {
        let label = match parent_label {
            None => format!("第 {} 步", index + 1),
            Some(parent) => child_step_label(parent, index + 1),
        };
        if let DrawOp::Symmetry(SymmetryRequest { ops, .. }) = op {
            let depth = depth + 1;
            if depth > MAX_SYMMETRY_DEPTH {
                return Err(format!(
                    "symmetry 嵌套过深：子操作嵌套不能超过 {MAX_SYMMETRY_DEPTH} 层（顶层 symmetry 为第 1 层），{label}嵌套到了第 {depth} 层。执行前整批拒绝，画布与 undo 历史不变。"
                ));
            }
            walk_symmetry_depth(ops, Some(&label), depth)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pixels(payload: &str) -> DrawOp {
        DrawOp::Pixels(DrawPixelsRequest {
            pixels: payload.into(),
            brush: None,
        })
    }

    fn grid_op(rows: &[&str]) -> DrawOp {
        DrawOp::Grid(GridRequest {
            x: 0,
            y: 0,
            legend: BTreeMap::new(),
            rows: rows.iter().map(|row| (*row).to_string()).collect(),
            scale: None,
            flip_x: false,
            flip_y: false,
        })
    }

    fn sprite_op(name: &str) -> DrawOp {
        DrawOp::Sprite(SpriteRequest {
            name: name.into(),
            x: 0,
            y: 0,
            scale: None,
            rotate: None,
            flip_x: false,
            flip_y: false,
            legend: BTreeMap::new(),
        })
    }

    fn symmetry_op(ops: Vec<DrawOp>) -> DrawOp {
        DrawOp::Symmetry(SymmetryRequest {
            axis: "x".into(),
            center_x: None,
            center_y: None,
            ops,
        })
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
    fn request_defaults_and_wire_enums() {
        assert!(serde_json::from_str::<SaveImageRequest>("{}").is_err());
        assert!(serde_json::from_str::<SaveImageRequest>(r#"{"dir":null}"#).is_err());
        let save: SaveImageRequest = serde_json::from_str(r#"{"dir":"."}"#).unwrap();
        assert_eq!(save.dir, ".");
        assert!(matches!(save.output, ExportOutput::Bfp));
        assert!(save.return_preview.is_none());
        assert!(save.show_brand);
        let save_dir: SaveImageRequest = serde_json::from_str(r#"{"dir":"assets/beads"}"#).unwrap();
        assert_eq!(save_dir.dir, "assets/beads");
        let save_plain: SaveImageRequest =
            serde_json::from_str(r#"{"dir":".","show_brand":false}"#).unwrap();
        assert!(!save_plain.show_brand);
        assert!(
            serde_json::from_str::<SaveImageRequest>(r#"{"dir":".","show_brand":null}"#).is_err()
        );
        for (json, expected) in [
            (r#"{"dir":".","output":"bfp"}"#, ExportOutput::Bfp),
            (r#"{"dir":".","output":"pixel"}"#, ExportOutput::Pixel),
            (r#"{"dir":".","output":"pattern"}"#, ExportOutput::Pattern),
            (r#"{"dir":".","output":"both"}"#, ExportOutput::Both),
            (r#"{"dir":".","output":"all"}"#, ExportOutput::All),
        ] {
            assert_eq!(
                serde_json::from_str::<SaveImageRequest>(json)
                    .unwrap()
                    .output,
                expected
            );
        }
        for output in [
            ExportOutput::Bfp,
            ExportOutput::Pixel,
            ExportOutput::Pattern,
            ExportOutput::Both,
            ExportOutput::All,
        ] {
            assert_eq!(
                serde_json::from_str::<ExportOutput>(&format!("\"{}\"", output.as_str())).unwrap(),
                output
            );
        }
        assert!(
            serde_json::from_str::<SaveImageRequest>(r#"{"dir":".","output":"unknown"}"#).is_err()
        );
        assert!(serde_json::from_str::<SaveImageRequest>(r#"{"dir":".","output":"Bfp"}"#).is_err());

        let create: CreateCanvasRequest =
            serde_json::from_str(r#"{"width":1,"height":1}"#).unwrap();
        assert!(matches!(create.background, Background::White));
        assert!(create.background_color.is_none());
        assert!(create.ops.is_none() && create.sprites.is_none() && create.preview.is_none());
        assert!(
            serde_json::from_str::<CreateCanvasRequest>(
                r#"{"width":1,"height":1,"background":"unknown"}"#
            )
            .is_err()
        );
        let undo: UndoRequest = serde_json::from_str("{}").unwrap();
        assert!(undo.steps.is_none());
    }

    #[test]
    fn retired_and_unknown_fields_are_rejected() {
        for json in [
            r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"cx":1}"#,
            r#"{"x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"radius":1}"#,
            r#"{"x":0,"y":0,"color":"纯黑","fill":true}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawCircleRequest>(json).is_err(),
                "{json}"
            );
        }
        for json in [
            r#"{"x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true,"rx":1}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":1,"color":"纯黑","fill":true}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawEllipseRequest>(json).is_err(),
                "{json}"
            );
        }
        let diamond: DrawDiamondRequest = serde_json::from_str(
            r#"{"x":3,"y":4,"width":2,"height":5,"color":"纯黑","fill":true,"brush":2}"#,
        )
        .unwrap();
        assert_eq!(
            (
                diamond.x,
                diamond.y,
                diamond.width,
                diamond.height,
                diamond.brush
            ),
            (3, 4, 2, 5, Some(2))
        );
        for json in [
            r#"{"x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"cx":0}"#,
            r#"{"x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"rx":5}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true}"#,
            r#"{"x":1,"y":1,"color":"纯黑","fill":true}"#,
        ] {
            let err = serde_json::from_str::<DrawDiamondRequest>(json)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("unknown field") || err.contains("missing field"),
                "{json}: {err}"
            );
        }
        assert!(
            serde_json::from_str::<DrawDiamondRequest>(
                r#"{"x":1,"y":1,"width":-2,"height":2,"color":"纯黑","fill":true}"#
            )
            .is_err()
        );
        for json in [
            r#"{"type":"diamond","x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"cx":0}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true,"radius":1}"#,
            r#"{"type":"flood_fill","x":0,"y":0,"color":"纯黑","extra":1}"#,
        ] {
            assert!(serde_json::from_str::<DrawOp>(json).is_err(), "{json}");
        }
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"diamond","x":4,"y":5,"width":1,"height":7,"color":"纯黑","fill":false}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Diamond(DrawDiamondRequest { x: 4, width: 1, .. })
        ));
    }

    #[test]
    fn parse_pixels_contract() {
        assert!(parse_pixels(&" ".repeat(MAX_PIXEL_BYTES)).is_ok());
        assert!(parse_pixels(&" ".repeat(MAX_PIXEL_BYTES + 1)).is_err());
        assert_eq!(
            parse_pixels(&"0 0 H2 ".repeat(MAX_STAMPS)).unwrap().len(),
            MAX_STAMPS
        );
        assert!(parse_pixels(&"0 0 H2 ".repeat(MAX_STAMPS + 1)).is_err());

        let one_line = parse_pixels("0 0 正红 0 1 纯黑 2 0 正红").unwrap();
        let multiline = parse_pixels("0 0 正红\n0 1 纯黑\r\n2 0 正红").unwrap();
        assert_eq!(one_line, multiline);
        assert_eq!(one_line.len(), 3);
        assert_eq!(
            (one_line[1].x, one_line[1].y, one_line[1].color.as_str()),
            (0, 1, "纯黑")
        );

        let signed = parse_pixels("-2 0 F2 3 -4 H2").unwrap();
        assert_eq!((signed[0].x, signed[0].y), (-2, 0));
        assert_eq!((signed[1].x, signed[1].y), (3, -4));
        for payload in [
            format!("{} 0 F2", COORD_MIN - 1),
            format!("{} 0 F2", COORD_MAX + 1),
            "a 0 F2".to_string(),
            "0 0".to_string(),
            "0 0 F2 1".to_string(),
        ] {
            assert!(parse_pixels(&payload).is_err(), "{payload}");
        }
        assert!(parse_pixels("").unwrap().is_empty());
    }

    #[test]
    fn batch_pixel_and_grid_budgets() {
        let bytes = parse_batch_pixels(&[pixels(&" ".repeat(MAX_PIXEL_BYTES))]);
        assert!(bytes.is_ok());
        let too_many_bytes = parse_batch_pixels(&[
            pixels(&" ".repeat(MAX_PIXEL_BYTES)),
            pixels(&" ".repeat(MAX_PIXEL_BYTES)),
            pixels(&" ".repeat(MAX_PIXEL_BYTES)),
        ])
        .unwrap_err();
        assert!(matches!(too_many_bytes, BatchPixelsBudget::Bytes(_)));

        let stamps = "0 0 F2 ".repeat(MAX_STAMPS / 4);
        let ops = vec![pixels(&stamps); 5];
        assert!(matches!(
            parse_batch_pixels(&ops).unwrap_err(),
            BatchPixelsBudget::Stamps(_)
        ));
        let prepared = parse_batch_pixels(&[pixels("0 0 F2"), grid_op(&["a"])]).unwrap();
        assert_eq!(prepared.len(), 2);
        assert!(prepared[0].pixels.is_some());
        assert!(prepared[1].pixels.is_none());

        let huge_grid = "a".repeat(MAX_GRID_CELLS + 1);
        let err = check_grid_budget(&[grid_op(&[&huge_grid])], &BTreeMap::new()).unwrap_err();
        assert!(matches!(err, BatchGridBudget::SingleGrid { .. }));
        let rows: Vec<String> = (0..MAX_GRID_CELLS / 2 + 1)
            .map(|_| "aa".to_string())
            .collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        assert!(matches!(
            check_grid_budget(&[grid_op(&rows)], &BTreeMap::new()).unwrap_err(),
            BatchGridBudget::SingleGrid { .. }
        ));

        let legend = BTreeMap::from([("a".to_string(), "正红".to_string())]);
        let template = SpriteDef {
            legend,
            rows: vec!["a".repeat(MAX_GRID_CELLS + 1)],
        };
        let sprites = BTreeMap::from([("t".to_string(), template)]);
        assert!(matches!(
            check_grid_budget(&[], &sprites).unwrap_err(),
            BatchGridBudget::SingleTemplate { .. }
        ));

        assert!(check_grid_budget(&[grid_op(&["aaaa"]), sprite_op("t")], &BTreeMap::new()).is_ok());
        let full_grid = "a".repeat(MAX_GRID_CELLS);
        let grids: Vec<DrawOp> = (0..5).map(|_| grid_op(&[&full_grid])).collect();
        assert!(matches!(
            check_grid_budget(&grids, &BTreeMap::new()).unwrap_err(),
            BatchGridBudget::Units(_)
        ));
    }

    #[test]
    fn sprite_templates_validate_at_request_level() {
        let pack = Some(crate::palette::mard_221());
        assert!(check_sprites(&BTreeMap::new(), pack).is_ok());
        assert!(check_sprites(&BTreeMap::new(), None).is_ok());

        let template = SpriteDef {
            legend: BTreeMap::from([("a".to_string(), "正红".to_string())]),
            rows: vec!["aa".to_string()],
        };
        let sprites = BTreeMap::from([("t".to_string(), template)]);
        assert!(check_sprites(&sprites, pack).is_ok());
        assert!(check_sprites(&sprites, None).is_err());

        let unknown_color = BTreeMap::from([(
            "t".to_string(),
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "彩虹".to_string())]),
                rows: vec!["a".to_string()],
            },
        )]);
        assert!(check_sprites(&unknown_color, pack).is_err());
        let dash = BTreeMap::from([(
            "t".to_string(),
            SpriteDef {
                legend: BTreeMap::from([("a".to_string(), "-".to_string())]),
                rows: vec!["a".to_string()],
            },
        )]);
        assert!(check_sprites(&dash, pack).is_ok());
        let empty_name = BTreeMap::from([(
            "  ".to_string(),
            SpriteDef {
                legend: BTreeMap::new(),
                rows: vec!["a".to_string()],
            },
        )]);
        assert!(check_sprites(&empty_name, pack).is_err());
        let bad_rows = BTreeMap::from([(
            "t".to_string(),
            SpriteDef {
                legend: BTreeMap::new(),
                rows: vec!["aa".to_string(), "a".to_string()],
            },
        )]);
        assert!(check_sprites(&bad_rows, pack).is_err());
        let too_many: BTreeMap<String, SpriteDef> = (0..=MAX_SPRITES)
            .map(|index| {
                (
                    format!("t{index}"),
                    SpriteDef {
                        legend: BTreeMap::new(),
                        rows: vec!["a".to_string()],
                    },
                )
            })
            .collect();
        assert!(check_sprites(&too_many, pack).is_err());
    }

    #[test]
    fn symmetry_depth_and_expanded_count() {
        assert_eq!(expanded_op_count(&[pixels("0 0 F2")]), 1);
        assert_eq!(
            expanded_op_count(&[symmetry_op(vec![pixels("0 0 F2"), pixels("1 0 F2")])]),
            3
        );
        assert!(check_symmetry_depth(&[symmetry_op(vec![pixels("0 0 F2")])]).is_ok());
        let nested = symmetry_op(vec![symmetry_op(vec![pixels("0 0 F2")])]);
        assert!(check_symmetry_depth(std::slice::from_ref(&nested)).is_ok());
        let too_deep = symmetry_op(vec![symmetry_op(vec![nested])]);
        let err = check_symmetry_depth(&[too_deep]).unwrap_err();
        assert!(err.contains("嵌套过深"), "{err}");
    }

    #[test]
    fn schema_declares_the_published_bounds() {
        let create = serde_json::to_value(schemars::schema_for!(CreateCanvasRequest)).unwrap();
        for name in ["width", "height"] {
            assert_eq!(create["properties"][name]["minimum"], 1);
            assert_eq!(create["properties"][name]["maximum"], json!(MAX_SIZE));
        }
        assert_eq!(create["properties"]["palette"]["enum"], json!(["221"]));
        assert_eq!(create["additionalProperties"], false);
        assert_eq!(
            create["properties"]["ops"]["maxItems"],
            json!(MAX_BATCH_OPS)
        );
        assert_eq!(
            create["properties"]["sprites"]["maxProperties"],
            json!(MAX_SPRITES)
        );

        let circle = serde_json::to_value(schemars::schema_for!(DrawCircleRequest)).unwrap();
        assert_eq!(circle["properties"]["diameter"]["minimum"], 1);
        assert!(circle["properties"]["diameter"].get("maximum").is_none());
        assert_eq!(circle["properties"]["brush"]["enum"], json!([1, 2, 4, 8]));

        let curve = serde_json::to_value(schemars::schema_for!(DrawCurveRequest)).unwrap();
        assert_eq!(curve["properties"]["points"]["minItems"], 2);
        assert_eq!(
            curve["properties"]["points"]["maxItems"],
            json!(MAX_CURVE_POINTS)
        );

        let polygon = serde_json::to_value(schemars::schema_for!(PolygonRequest)).unwrap();
        assert_eq!(polygon["properties"]["points"]["minItems"], 3);
        assert_eq!(
            polygon["properties"]["points"]["maxItems"],
            json!(MAX_POLYGON_POINTS)
        );

        let batch = serde_json::to_value(schemars::schema_for!(DrawBatchRequest)).unwrap();
        assert_eq!(batch["properties"]["ops"]["minItems"], 1);
        assert_eq!(batch["properties"]["ops"]["maxItems"], json!(MAX_BATCH_OPS));
        assert_eq!(
            batch["properties"]["sprites"]["maxProperties"],
            json!(MAX_SPRITES)
        );

        let undo = serde_json::to_value(schemars::schema_for!(UndoRequest)).unwrap();
        assert_eq!(undo["properties"]["steps"]["minimum"], 1);

        let save = serde_json::to_value(schemars::schema_for!(SaveImageRequest)).unwrap();
        assert_eq!(save["required"], json!(["dir"]));
        assert_eq!(save["properties"]["dir"]["type"], "string");
        assert_eq!(save["properties"]["dir"]["minLength"], 1);
        let dir_desc = save["properties"]["dir"]["description"]
            .as_str()
            .expect("dir description");
        assert!(
            dir_desc.contains("--output-dir")
                && dir_desc.contains("roots")
                && dir_desc.contains("重复"),
            "{dir_desc}"
        );
        assert_eq!(save["properties"]["output"]["default"], "bfp");
        assert_eq!(save["properties"]["output"]["$ref"], "#/$defs/ExportOutput");
        assert_eq!(
            save["$defs"]["ExportOutput"]["enum"],
            json!(["bfp", "pixel", "pattern", "both", "all"])
        );
        assert_eq!(
            save["properties"]["return_preview"]["enum"],
            json!(["pixel", "all", "none"])
        );
        assert_eq!(save["properties"]["return_preview"]["default"], "pixel");
        assert_eq!(save["properties"]["show_brand"]["type"], "boolean");
        assert_eq!(save["properties"]["show_brand"]["default"], true);
        let brand_desc = save["properties"]["show_brand"]["description"]
            .as_str()
            .expect("show_brand description");
        assert!(brand_desc.contains("不要取消"), "{brand_desc}");

        let match_colors = serde_json::to_value(schemars::schema_for!(MatchColorsRequest)).unwrap();
        assert_eq!(match_colors["properties"]["colors"]["minItems"], 1);
        assert_eq!(
            match_colors["properties"]["colors"]["maxItems"],
            json!(MAX_MATCH_COLORS)
        );
        assert_eq!(
            match_colors["properties"]["top_k"]["minimum"],
            MIN_MATCH_TOP_K
        );
        assert_eq!(
            match_colors["properties"]["top_k"]["maximum"],
            MAX_MATCH_TOP_K
        );
        assert_eq!(
            match_colors["properties"]["palette"]["enum"],
            json!(["221"])
        );

        let symmetry = serde_json::to_value(schemars::schema_for!(SymmetryRequest)).unwrap();
        assert_eq!(symmetry["properties"]["ops"]["minItems"], 1);
        assert_eq!(
            symmetry["properties"]["ops"]["maxItems"],
            json!(MAX_BATCH_OPS)
        );
        assert_eq!(
            symmetry["properties"]["axis"]["enum"],
            json!(["x", "y", "both"])
        );

        let mirror = serde_json::to_value(schemars::schema_for!(MirrorRequest)).unwrap();
        assert_eq!(
            mirror["properties"]["axis"]["enum"],
            json!(["horizontal", "vertical"])
        );

        let outline = serde_json::to_value(schemars::schema_for!(OutlineRequest)).unwrap();
        assert_eq!(outline["properties"]["connectivity"]["enum"], json!([4, 8]));
    }

    #[test]
    fn schema_geometry_ranges_and_strictness() {
        fn assert_range(schema: &serde_json::Value, name: &str) {
            let field = &schema["properties"][name];
            assert_eq!(field["minimum"], COORD_MIN, "{name}: {field}");
            assert_eq!(field["maximum"], COORD_MAX, "{name}: {field}");
        }
        for (schema, fields) in [
            (
                serde_json::to_value(schemars::schema_for!(DrawLineRequest)).unwrap(),
                ["x0", "y0", "x1", "y1"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawRectRequest)).unwrap(),
                ["x0", "y0", "x1", "y1"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawCircleRequest)).unwrap(),
                ["x", "y"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawDiamondRequest)).unwrap(),
                ["x", "y"].as_slice(),
            ),
        ] {
            for field in fields {
                assert_range(&schema, field);
            }
        }
        let diamond = serde_json::to_value(schemars::schema_for!(DrawDiamondRequest)).unwrap();
        for name in ["width", "height"] {
            assert_eq!(diamond["properties"][name]["minimum"], 1);
            assert!(diamond["properties"][name].get("maximum").is_none());
        }
        assert_eq!(diamond["additionalProperties"], false);

        for schema in [
            serde_json::to_value(schemars::schema_for!(DrawPixelsRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(GridRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(SpriteRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(RegionRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(MirrorRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(OutlineRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(ReplaceColorRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(RoundedRectRequest)).unwrap(),
        ] {
            assert_eq!(schema["additionalProperties"], false, "{schema}");
        }
    }

    #[test]
    fn draw_ops_round_trip_and_reject_unknown_fields() {
        let samples = [
            (
                r#"{"type":"line","x0":0,"y0":0,"x1":1,"y1":1,"color":"正红"}"#,
                "Line",
            ),
            (
                r#"{"type":"rect","x0":0,"y0":0,"x1":1,"y1":1,"color":"正红","fill":true}"#,
                "Rect",
            ),
            (
                r#"{"type":"triangle","x0":0,"y0":0,"x1":1,"y1":1,"x2":0,"y2":1,"color":"正红","fill":false}"#,
                "Triangle",
            ),
            (
                r#"{"type":"circle","x":0,"y":0,"diameter":3,"color":"正红","fill":true}"#,
                "Circle",
            ),
            (
                r#"{"type":"ellipse","x":0,"y":0,"width":3,"height":2,"color":"正红","fill":true}"#,
                "Ellipse",
            ),
            (
                r#"{"type":"diamond","x":0,"y":0,"width":3,"height":2,"color":"正红","fill":true}"#,
                "Diamond",
            ),
            (
                r#"{"type":"curve","points":[[0,0],[1,1]],"color":"正红"}"#,
                "Curve",
            ),
            (r#"{"type":"grid","x":0,"y":0,"rows":["a"]}"#, "Grid"),
            (r#"{"type":"sprite","name":"t","x":0,"y":0}"#, "Sprite"),
            (
                r#"{"type":"polygon","points":[[0,0],[1,1],[0,1]],"color":"正红","fill":true}"#,
                "Polygon",
            ),
            (
                r#"{"type":"rounded_rect","x0":0,"y0":0,"x1":1,"y1":1,"radius":1,"color":"正红","fill":true}"#,
                "RoundedRect",
            ),
            (
                r#"{"type":"flood_fill","x":0,"y":0,"color":"正红"}"#,
                "FloodFill",
            ),
            (
                r#"{"type":"replace_color","from":"正红","to":"纯黑"}"#,
                "ReplaceColor",
            ),
            (
                r#"{"type":"copy_region","x0":0,"y0":0,"x1":0,"y1":0,"dx":1,"dy":0}"#,
                "CopyRegion",
            ),
            (r#"{"type":"mirror","axis":"horizontal"}"#, "Mirror"),
            (r#"{"type":"outline","color":"正红"}"#, "Outline"),
            (
                r#"{"type":"symmetry","axis":"x","ops":[{"type":"flood_fill","x":0,"y":0,"color":"正红"}]}"#,
                "Symmetry",
            ),
            (r#"{"type":"pixels","pixels":"0 0 正红"}"#, "Pixels"),
        ];
        for (json, variant) in samples {
            let op: DrawOp =
                serde_json::from_str(json).unwrap_or_else(|err| panic!("{variant}: {err}"));
            assert_eq!(
                serde_json::from_str::<DrawOp>(&serde_json::to_string(&op).unwrap()).unwrap(),
                op
            );
            let value: serde_json::Value = serde_json::from_str(json).unwrap();
            let mut extra = value.clone();
            extra["unknownField"] = json!(1);
            assert!(
                serde_json::from_value::<DrawOp>(extra).is_err(),
                "{variant}"
            );
        }
        assert!(serde_json::from_str::<DrawOp>(r#"{"type":"bogus"}"#).is_err());
    }

    #[test]
    fn create_canvas_context_and_preview_are_published() {
        let create = serde_json::to_value(schemars::schema_for!(CreateCanvasRequest)).unwrap();
        assert_eq!(
            create["properties"]["preview"]["enum"],
            json!(["pixel", "grid", "none"])
        );
        assert_eq!(
            create["$defs"]["Background"]["enum"],
            json!(["white", "empty"])
        );
        assert_eq!(
            create["properties"]["context"]["type"],
            json!(["object", "null"])
        );
        assert_eq!(
            create["properties"]["context"]["additionalProperties"],
            true
        );
        let batch = serde_json::to_value(schemars::schema_for!(DrawBatchRequest)).unwrap();
        assert_eq!(
            batch["properties"]["preview"]["enum"],
            json!(["pixel", "grid", "none"])
        );
        let sprite = serde_json::to_value(schemars::schema_for!(SpriteRequest)).unwrap();
        assert_eq!(
            sprite["properties"]["scale"]["enum"],
            json!([1, 2, 3, 4, 5, 6, 7, 8])
        );
        assert_eq!(
            sprite["properties"]["rotate"]["enum"],
            json!([0, 90, 180, 270])
        );
        let grid = serde_json::to_value(schemars::schema_for!(GridRequest)).unwrap();
        assert_eq!(
            grid["properties"]["scale"]["enum"],
            json!([1, 2, 3, 4, 5, 6, 7, 8])
        );
        let op = serde_json::to_value(schemars::schema_for!(DrawOp)).unwrap();
        let points = find_properties_with(&op, "points").expect("points payload");
        assert_eq!(points["properties"]["points"]["minItems"], 2);
        assert_eq!(points["additionalProperties"], false);
    }
}
