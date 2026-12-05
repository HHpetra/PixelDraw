use rmcp::schemars;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::canvas::{COORD_MAX, COORD_MIN, CanvasError, MAX_POLYGON_POINTS, MAX_SIZE, PixelUpdate};
use crate::palette::PalettePack;
use crate::shapes::{self, SpriteDef, grid_columns};

pub(crate) const MAX_PIXEL_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_STAMPS: usize = 65_536;
/// Upper bound on `draw_curve` path points, shared by the single tool and the
/// `draw_batch` `curve` op.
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
/// `Pixel` (the default) always attaches exactly one light 8x pixel-art PNG —
/// the pattern sheet never rides back into the model's context, whatever the
/// `output` exported — `All` attaches every PNG this `output` exported and
/// `None` answers with the saved paths and statistics only.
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

/// The single `diamond` request and the `draw_batch` `diamond` op payload (the
/// op wraps this very struct).
///
/// `Deserialize` is hand-written (see below) so the retired `cx`/`cy`/`rx`/`ry`
/// fail by name instead of as generic unknown fields; strictness and the error
/// text for ordinary typos stay exactly the derive's. The `deny_unknown_fields`
/// attribute keeps `additionalProperties: false` in the JSON Schema.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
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
    /// 外接矩形高度（格子数），必须 ≥ 1；超过 512 按 512。格心落在菱形内才计入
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

impl DrawDiamondRequest {
    /// The wire field set, shared by the deserializer and its error texts.
    const FIELDS: &'static [&'static str] =
        &["x", "y", "width", "height", "color", "fill", "brush"];
    /// The retired center/half-axis parameters that must fail by name.
    const RETIRED: &'static [&'static str] = &["cx", "cy", "rx", "ry"];
}

/// Field-by-field map visitor: the retired `cx`/`cy`/`rx`/`ry` produce the
/// "retired parameter" error naming the bounding-box replacement, ordinary
/// unknown fields and missing fields keep the derive's standard wording.
struct DrawDiamondVisitor;

impl<'de> serde::de::Visitor<'de> for DrawDiamondVisitor {
    type Value = DrawDiamondRequest;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("diamond 参数对象（x、y、width、height、color、fill、brush）")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        use serde::de::Error as _;
        let mut x = None;
        let mut y = None;
        let mut width = None;
        let mut height = None;
        let mut color = None;
        let mut fill = None;
        let mut brush = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "x" => {
                    if x.is_some() {
                        return Err(A::Error::duplicate_field("x"));
                    }
                    x = Some(map.next_value::<i32>()?);
                }
                "y" => {
                    if y.is_some() {
                        return Err(A::Error::duplicate_field("y"));
                    }
                    y = Some(map.next_value::<i32>()?);
                }
                "width" => {
                    if width.is_some() {
                        return Err(A::Error::duplicate_field("width"));
                    }
                    width = Some(map.next_value::<u32>()?);
                }
                "height" => {
                    if height.is_some() {
                        return Err(A::Error::duplicate_field("height"));
                    }
                    height = Some(map.next_value::<u32>()?);
                }
                "color" => {
                    if color.is_some() {
                        return Err(A::Error::duplicate_field("color"));
                    }
                    color = Some(map.next_value::<String>()?);
                }
                "fill" => {
                    if fill.is_some() {
                        return Err(A::Error::duplicate_field("fill"));
                    }
                    fill = Some(map.next_value::<bool>()?);
                }
                "brush" => {
                    if brush.is_some() {
                        return Err(A::Error::duplicate_field("brush"));
                    }
                    brush = Some(map.next_value::<Option<u32>>()?);
                }
                other if DrawDiamondRequest::RETIRED.contains(&other) => {
                    return Err(A::Error::custom(format!(
                        "diamond 的旧参数 {} 已废弃、不可再传入（本次传入：{other}）；\
                         diamond 现用左上角外接矩形 x、y、width、height 指定：\
                         宽和高至少 1，超过 512 按 512，奇数与偶数宽高都支持。",
                        DrawDiamondRequest::RETIRED.join("、")
                    )));
                }
                other => return Err(A::Error::unknown_field(other, DrawDiamondRequest::FIELDS)),
            }
        }
        Ok(DrawDiamondRequest {
            x: x.ok_or_else(|| A::Error::missing_field("x"))?,
            y: y.ok_or_else(|| A::Error::missing_field("y"))?,
            width: width.ok_or_else(|| A::Error::missing_field("width"))?,
            height: height.ok_or_else(|| A::Error::missing_field("height"))?,
            color: color.ok_or_else(|| A::Error::missing_field("color"))?,
            fill: fill.ok_or_else(|| A::Error::missing_field("fill"))?,
            brush: brush.flatten(),
        })
    }
}

impl<'de> Deserialize<'de> for DrawDiamondRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_struct("DrawDiamondRequest", Self::FIELDS, DrawDiamondVisitor)
    }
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
    /// 2 点画直线；3 点为二次贝塞尔（中点为控制点）；4 点为三次贝塞尔（中间两点为控制点）；5 点及以上为过点平滑样条（Catmull-Rom，曲线经过每个点）。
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
    /// 闭合填充开关，默认 false：false 为沿采样曲线描边（与不传该字段逐格一致）；true 为把采样折线首尾闭合后按格心奇偶规则填充内部，并把闭合轮廓经过的全部格子一并计入（防止极细花瓣与尖端丢格）；此时至少需要 3 个路径点、不足整次拒绝，填充忽略 brush；`-` 把填充格清为空格（不是 H2 白豆）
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
    /// true 为按格心奇偶规则填充多边形内部，false 为沿顶点连线首尾闭合描边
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
    /// 圆角半径（格子数），非负整数。radius 为 0 时与同坐标、同 fill、同颜色的 rect 逐格一致；超过短边一半时自动钳位到短边一半（不报错）；大于 0 时四角按像素圆（直径 2×radius）的格心判据裁出圆角，填充严格左右、上下对称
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
    /// 像素菱形。左上角 (x, y) 与外接矩形宽 width、高 height（≥1，超过 512 按 512，奇数与偶数宽高都支持），格心落在菱形内才计入；fill=false 取该填充的 1 格轮廓
    Diamond(DrawDiamondRequest),
    /// 曲线：points 为 [x,y] 列表；2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点过点平滑样条；fill=true 时首尾闭合按格心奇偶规则填充内部（至少 3 个路径点），fill=false（默认）沿采样曲线描边
    Curve(DrawCurveRequest),
    /// 字符点阵（与 preview 的 grid 网格预览模式互不相干）：rows 为按行的字符矩阵，legend 把单字符映射到规范化色号或 -；. 跳过不覆盖已有格子、- 清为空格（不是 H2 白豆）；先 flip_x/flip_y 翻转点阵，再以 (x, y) 为左上角按 scale×scale 实心方块展开写入并裁剪
    Grid(GridRequest),
    /// 摆放 sprite 模板：name 引用本次请求 sprites 里定义的模板（模板只在当次调用内有效、不跨调用保留），以 (x, y) 为左上角写入。变换顺序固定：先 rotate（顺时针 0/90/180/270），再 flip_x/flip_y（作用于旋转后的矩阵），最后按 scale（1..=8）逐格铺成实心方块并裁剪；legend 为局部图例覆盖（与模板同名键合并、op 侧优先），. 跳过不覆盖、- 清为空格（不是 H2 白豆）
    Sprite(SpriteRequest),
    /// 任意多边形：points 为 [x, y] 顶点列（3 到 1024 个，末点到首点自动闭合）；fill=true 按格心奇偶规则填充内部，fill=false 对每对相邻顶点（含末点到首点的闭合边）用对称 Bresenham 直线首尾闭合描边（描边可用 brush）
    Polygon(PolygonRequest),
    /// 圆角矩形：对角两点 (x0,y0)-(x1,y1)（含端点，反序自动归一化）与圆角半径 radius；radius 为 0 时与同坐标、同 fill、同颜色的 rect 逐格一致，超过短边一半自动钳位到短边一半（不报错）；大于 0 时四角按像素圆（直径 2×radius）的格心判据裁出圆角，填充严格左右、上下对称；fill=true 填充、fill=false 取该填充的 1 格轮廓（描边可用 brush 向右下扩展 N×N 并裁剪，填充忽略 brush）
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveImageRequest {
    /// 可选文件名，例如 `cat.bfp` 或 `cat.png`，不填则按时间戳自动命名。不覆盖已有文件；任一派生目标已存在则整次拒绝、不写任何文件。仅允许 ASCII 字母、数字、点、下划线和连字符；禁止路径、空名、尾点、空主干名（`.png`、`..png`）、以 `.` 或 `-` 开头的名字（`.hidden.png`、`-a.png`）、Windows 设备名。可省略扩展名，或带与所选 output 匹配的扩展名（如 `.bfp` / `.png`，大小写不敏感，不匹配即拒绝）；补全派生名后每个文件名最多 200 字节。自动命名重名时最多尝试 100 个数字后缀，`-k` 插在派生后缀之前（`<base>-1.bfp` / `<base>-1.png` + `<base>-1-pattern.png`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) filename: Option<String>,
    /// 导出模式：bfp（默认，写出 <stem>.bfp + <stem>.bflog.jsonl.zst + <stem>.manifest.json 三件套）、pixel（8 倍像素画 PNG）、pattern（四边序号、逐格色号、计数线与色号数量图例的拼豆图纸 PNG）、both（像素画 + 图纸，图纸文件名在扩展名前加 -pattern）或 all（三件套 + 两张 PNG 共五份，共享主干名）。
    #[serde(default)]
    #[schemars(extend("default" = "bfp"))]
    pub(crate) output: ExportOutput,
    /// 回传预览：pixel（默认）只附带 1 张 8 倍像素画 PNG；all 附带本次 output 导出的全部 PNG（output=bfp 时为 0 张）；none 只返回保存路径与统计文本，不附带任何 PNG。无论 output 是 pattern、both 还是 bfp，pixel 都不回传拼豆图纸。
    #[serde(default)]
    #[schemars(
        with = "String",
        extend("enum" = ["pixel", "all", "none"], "default" = "pixel")
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) return_preview: Option<ReturnPreview>,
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

    use crate::canvas::{BrushSize, Canvas};
    use crate::palette;

    #[test]
    fn defaults_and_invalid_output_are_typed() {
        // #81 (T4): the default `output` moved from `pixel` to `bfp`, and the
        // enum grew `bfp` / `all` alongside the three PNG modes.
        let req: SaveImageRequest = serde_json::from_str("{}").unwrap();
        assert!(matches!(req.output, ExportOutput::Bfp));
        for (json, expected) in [
            (r#"{"output":"bfp"}"#, ExportOutput::Bfp),
            (r#"{"output":"pixel"}"#, ExportOutput::Pixel),
            (r#"{"output":"pattern"}"#, ExportOutput::Pattern),
            (r#"{"output":"both"}"#, ExportOutput::Both),
            (r#"{"output":"all"}"#, ExportOutput::All),
        ] {
            let req: SaveImageRequest = serde_json::from_str(json).unwrap();
            assert_eq!(req.output, expected, "{json}");
        }
        assert_eq!(ExportOutput::Bfp.as_str(), "bfp");
        assert_eq!(ExportOutput::Pixel.as_str(), "pixel");
        assert_eq!(ExportOutput::Pattern.as_str(), "pattern");
        assert_eq!(ExportOutput::Both.as_str(), "both");
        assert_eq!(ExportOutput::All.as_str(), "all");
        assert!(serde_json::from_str::<SaveImageRequest>(r#"{"output":"unknown"}"#).is_err());
        assert!(serde_json::from_str::<SaveImageRequest>(r#"{"output":"Bfp"}"#).is_err());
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
            serde_json::from_str(r#"{"type":"flood_fill","x":1,"y":1,"color":"正红"}"#).unwrap();
        assert!(matches!(op, DrawOp::FloodFill(FloodFillRequest { color, .. }) if color == "正红"));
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
    fn diamond_uses_the_bounding_box_and_rejects_unknown_fields() {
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
            r#"{"x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"cy":0}"#,
            r#"{"x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"rx":5}"#,
            r#"{"x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"ry":5}"#,
            r#"{"x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"diameter":5}"#,
            r#"{"x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"radius":2}"#,
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true}"#,
            r#"{"x":1,"y":1,"color":"纯黑","fill":true}"#,
            r#"{"x":1,"y":1,"width":-2,"height":2,"color":"纯黑","fill":true}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawDiamondRequest>(json).is_err(),
                "{json}"
            );
        }
        assert!(serde_json::from_str::<DrawOp>(
            r#"{"type":"diamond","x":1,"y":1,"width":2,"height":2,"color":"纯黑","fill":true,"width2":4}"#
        )
        .is_err());
        assert!(serde_json::from_str::<DrawOp>(
            r#"{"type":"diamond","cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true,"radius":1}"#
        )
        .is_err());
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"diamond","x":4,"y":5,"width":1,"height":7,"color":"纯黑","fill":false}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Diamond(DrawDiamondRequest {
                x: 4,
                y: 5,
                width: 1,
                height: 7,
                fill: false,
                ..
            })
        ));
    }

    /// #59 (T4): the retired diamond parameters `cx`/`cy`/`rx`/`ry` fail by
    /// name — the error points at the retired parameter and says the diamond
    /// now takes the top-left bounding box `x`/`y`/`width`/`height`, because a
    /// generic unknown-field error alone never tells the caller the parameter
    /// was retired rather than mistyped.
    #[test]
    fn diamond_names_the_retired_parameters_in_the_error() {
        for json in [
            r#"{"cx":1,"cy":1,"rx":2,"ry":2,"color":"纯黑","fill":true}"#,
            r#"{"x":1,"y":1,"width":5,"height":5,"color":"纯黑","fill":true,"cx":0}"#,
            r#"{"x":1,"y":1,"width":5,"height":5,"color":"纯黑","fill":true,"cy":0}"#,
            r#"{"x":1,"y":1,"width":5,"height":5,"color":"纯黑","fill":true,"rx":2}"#,
            r#"{"x":1,"y":1,"width":5,"height":5,"color":"纯黑","fill":true,"ry":2}"#,
        ] {
            let err = serde_json::from_str::<DrawDiamondRequest>(json)
                .unwrap_err()
                .to_string();
            for name in ["cx", "cy", "rx", "ry"] {
                assert!(err.contains(name), "{json}: {err}");
            }
            assert!(err.contains("废弃"), "{json}: {err}");
            assert!(err.contains("外接矩形"), "{json}: {err}");
            for name in ["x", "y", "width", "height"] {
                assert!(err.contains(name), "{json}: {err}");
            }
        }
        // The batch payload reports the same error text as the single request.
        let single = serde_json::from_value::<DrawDiamondRequest>(serde_json::json!({
            "x": 1, "y": 1, "width": 5, "height": 5, "color": "纯黑", "fill": true, "rx": 2
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "diamond", "x": 1, "y": 1, "width": 5, "height": 5, "color": "纯黑", "fill": true, "rx": 2
        }))
        .unwrap_err()
        .to_string();
        assert_eq!(batch, single);
        // An ordinary typo keeps the standard unknown-field rejection.
        let err = serde_json::from_str::<DrawDiamondRequest>(
            r#"{"x":1,"y":1,"width":5,"height":5,"color":"纯黑","fill":true,"radius":2}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown field"), "{err}");
        assert!(err.contains("radius"), "{err}");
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

    /// #60 (T5): `pixels` text carries bounded signed coordinates — the ticket
    /// example `-2 0 F2` parses — while malformed triplet structure and
    /// non-integer coordinates keep rejecting the payload.
    #[test]
    fn parse_pixels_accepts_signed_coordinate_text() {
        let parsed = parse_pixels("-2 0 F2\n0 -1 纯黑").unwrap();
        assert_eq!(
            parsed,
            vec![
                PixelUpdate {
                    x: -2,
                    y: 0,
                    color: "F2".into(),
                },
                PixelUpdate {
                    x: 0,
                    y: -1,
                    color: "纯黑".into(),
                },
            ]
        );
        assert!(parse_pixels("0 0 正红 1").is_err());
        assert!(parse_pixels("a 0 正红").is_err());
        assert!(parse_pixels("0 b 正红").is_err());
    }

    /// #60 (T5): `pixels` text coordinates share the bounded signed range with
    /// the geometry primitives (`-128..=256`); a coordinate outside it is named
    /// in the rejection message together with both bounds.
    #[test]
    fn parse_pixels_rejects_coordinates_out_of_the_signed_range() {
        assert_eq!(parse_pixels("-128 -128 F2 256 256 F2").unwrap().len(), 2);
        for raw in ["-129 0 F2", "0 -129 F2", "257 0 F2", "0 257 F2"] {
            let err = parse_pixels(raw).unwrap_err();
            assert!(err.contains("-128"), "{raw}: {err}");
            assert!(err.contains("256"), "{raw}: {err}");
        }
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
        assert_eq!(
            parsed[0].pixels.as_ref().unwrap().as_ref().unwrap().len(),
            1
        );
        assert!(
            parsed[1]
                .pixels
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("像素字符串格式无效"),
            "{parsed:?}"
        );
        assert_eq!(
            parsed[2].pixels.as_ref().unwrap().as_ref().unwrap().len(),
            1
        );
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

    /// #64 (T1): the `grid` budgets are their own layer over the `pixels` ones
    /// — one `grid` covers at most [`MAX_GRID_CELLS`] cells before `scale`
    /// expansion (`.` skips included) and the non-skip marks of every `grid` in
    /// one batch sum to at most [`MAX_BATCH_GRID_UNITS`] (`.` skips excluded).
    /// Exactly the caps pass, one cell or one mark more is rejected before
    /// execution, and the messages name the grid budget rather than the
    /// `pixels` one.
    #[test]
    fn grid_budget_caps_single_grid_cells_and_batch_non_skip_units() {
        fn grid(rows: Vec<String>) -> DrawOp {
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::new(),
                rows,
                scale: None,
                flip_x: false,
                flip_y: false,
            })
        }
        fn matrix(rows: usize, cols: usize, fill: char) -> Vec<String> {
            (0..rows).map(|_| fill.to_string().repeat(cols)).collect()
        }

        // 128×128 = 16,384 covered cells is the per-grid cap; one column more
        // is rejected naming its step and its size.
        assert!(check_grid_budget(&[grid(matrix(128, 128, 'a'))], &BTreeMap::new()).is_ok());
        let err = check_grid_budget(&[grid(matrix(128, 129, 'a'))], &BTreeMap::new()).unwrap_err();
        assert!(
            matches!(
                &err,
                BatchGridBudget::SingleGrid {
                    step,
                    rows: 128,
                    cols: 129
                } if step == "第 1 步"
            ),
            "{err:?}"
        );
        let message = err.message();
        assert!(message.contains("16384"), "{message}");
        assert!(message.contains("单个 grid"), "{message}");
        assert!(message.contains("执行前整批拒绝"), "{message}");
        assert!(!message.contains("pixels"), "{message}");

        // Four full 128×128 grids sum to exactly 65,536 non-skip marks; the
        // fifth crosses the batch cap.
        let full = || grid(matrix(128, 128, 'a'));
        assert!(check_grid_budget(&[full(), full(), full(), full()], &BTreeMap::new()).is_ok());
        let err = check_grid_budget(&[full(), full(), full(), full(), full()], &BTreeMap::new())
            .unwrap_err();
        assert!(
            matches!(&err, BatchGridBudget::Units(total) if *total == MAX_BATCH_GRID_UNITS + 16_384),
            "{err:?}"
        );
        let message = err.message();
        assert!(message.contains("65536"), "{message}");
        assert!(message.contains("非跳过单元"), "{message}");
        assert!(!message.contains("pixels"), "{message}");

        // `.` is a skip: it still covers a cell against the per-grid cap but
        // never counts against the batch total.
        let dotted = || {
            let mut rows = matrix(128, 128, '.');
            rows[0] = "a".repeat(128);
            grid(rows)
        };
        assert!(
            check_grid_budget(
                &[dotted(), dotted(), dotted(), dotted(), dotted()],
                &BTreeMap::new()
            )
            .is_ok()
        );
    }

    /// #65 (T2): every `sprites` template definition is validated at request
    /// level — referenced by a `sprite` step or not — so no malformed template
    /// survives as a silent error. Each rejection is one request-level message
    /// (like the budget ones: no step numbers) naming the template, and an
    /// illegal color carries the usual locked-palette candidates.
    #[test]
    fn sprite_template_definitions_are_validated_at_request_level() {
        fn template(legend: &[(&str, &str)], rows: &[&str]) -> SpriteDef {
            SpriteDef {
                legend: legend
                    .iter()
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect(),
                rows: rows.iter().map(|row| row.to_string()).collect(),
            }
        }
        fn named(name: &str, def: SpriteDef) -> BTreeMap<String, SpriteDef> {
            BTreeMap::from([(name.to_string(), def)])
        }
        let mode = Some(palette::mard_221());

        // A legal template passes (including a `-` legend value), and an empty
        // dictionary needs no palette at all.
        assert!(
            check_sprites(
                &named("t", template(&[("a", "纯黑"), ("b", "-")], &["ab", "ba"])),
                mode
            )
            .is_ok()
        );
        assert!(check_sprites(&BTreeMap::new(), None).is_ok());

        // Empty and whitespace-only template names are rejected.
        for name in ["", "   "] {
            let err =
                check_sprites(&named(name, template(&[("a", "纯黑")], &["a"])), mode).unwrap_err();
            assert!(err.contains("模板名"), "{err}");
            assert!(err.contains("执行前整批拒绝"), "{err}");
            assert!(!err.contains("第 1 步"), "{err}");
        }

        // The whole dictionary must fit the 64-template cap.
        let many: BTreeMap<String, SpriteDef> = (0..=MAX_SPRITES)
            .map(|index| (format!("t{index}"), template(&[("a", "纯黑")], &["a"])))
            .collect();
        let err = check_sprites(&many, mode).unwrap_err();
        assert!(err.contains("64"), "{err}");
        assert!(err.contains("65 个"), "{err}");

        // Row problems name the template and the row position.
        for (rows, phrase) in [(vec!["a", "aa"], "行宽不一致"), (vec!["a", " "], "空行")] {
            let rows: Vec<&str> = rows;
            let err =
                check_sprites(&named("坏", template(&[("a", "纯黑")], &rows)), mode).unwrap_err();
            assert!(err.contains("模板「坏」"), "{err}");
            assert!(err.contains(phrase), "{err}");
            assert!(err.contains("执行前整批拒绝"), "{err}");
        }
        let err = check_sprites(&named("空", template(&[("a", "纯黑")], &[])), mode).unwrap_err();
        assert!(err.contains("rows 不能为空"), "{err}");
        let err = check_sprites(&named("t", template(&[], &["z"])), mode).unwrap_err();
        assert!(err.contains("未在 legend 中定义"), "{err}");

        // Legend key problems are shared with `grid` verbatim.
        for key in ["ab", ".", "-", " "] {
            let err =
                check_sprites(&named("t", template(&[(key, "纯黑")], &["a"])), mode).unwrap_err();
            assert!(err.contains("legend 的键"), "{key}: {err}");
        }

        // An illegal legend color — in an unreferenced template like all of
        // these — carries the closest candidates and no step number.
        let err = check_sprites(&named("t", template(&[("a", "彩虹")], &["a"])), mode).unwrap_err();
        assert!(err.contains("未知颜色「彩虹」"), "{err}");
        assert!(err.contains("最接近的候选"), "{err}");
        assert!(err.contains("执行前整批拒绝"), "{err}");
        assert!(!err.contains("第 1 步"), "{err}");
    }

    /// #65 (T2): `sprite` placements draw from the `grid` budget — one shared
    /// non-skip total per call, each placement counted at its template's
    /// non-skip marks before `scale` expansion — and every template carries the
    /// per-grid expansion cap under its own name. Exactly at the caps passes,
    /// one unit more is rejected before execution with the grid/sprite budget's
    /// own message (never a `pixels` one).
    #[test]
    fn sprite_placements_share_the_grid_budget_and_templates_carry_their_own_cap() {
        fn template(rows: Vec<String>) -> SpriteDef {
            SpriteDef {
                legend: BTreeMap::new(),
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
        fn grid(rows: Vec<String>) -> DrawOp {
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::new(),
                rows,
                scale: None,
                flip_x: false,
                flip_y: false,
            })
        }
        fn matrix(rows: usize, cols: usize, fill: char) -> Vec<String> {
            (0..rows).map(|_| fill.to_string().repeat(cols)).collect()
        }

        // One template above the expansion cap is rejected under its name,
        // even with no op referencing it.
        let big = BTreeMap::from([("big".to_string(), template(matrix(128, 129, 'a')))]);
        let err = check_grid_budget(&[], &big).unwrap_err();
        assert!(
            matches!(
                &err,
                BatchGridBudget::SingleTemplate { name, rows: 128, cols: 129 } if name == "big"
            ),
            "{err:?}"
        );
        let message = err.message();
        assert!(message.contains("16384"), "{message}");
        assert!(message.contains("big"), "{message}");
        assert!(message.contains("执行前整批拒绝"), "{message}");
        assert!(!message.contains("pixels"), "{message}");

        // 128×128 = 16,384 non-skip marks per placement: four placements are
        // exactly at the shared 65,536 total, the fifth crosses it.
        let full = BTreeMap::from([("full".to_string(), template(matrix(128, 128, 'a')))]);
        assert!(check_grid_budget(&vec![sprite("full"); 4], &full).is_ok());
        let err = check_grid_budget(&vec![sprite("full"); 5], &full).unwrap_err();
        assert!(
            matches!(&err, BatchGridBudget::Units(total) if *total == MAX_BATCH_GRID_UNITS + 16_384),
            "{err:?}"
        );
        let message = err.message();
        assert!(message.contains("非跳过单元"), "{message}");
        assert!(message.contains("65536"), "{message}");
        assert!(!message.contains("pixels"), "{message}");

        // Grid marks and sprite placements draw from the same total.
        let full_grid = || grid(matrix(128, 128, 'a'));
        assert!(
            check_grid_budget(
                &[full_grid(), full_grid(), sprite("full"), sprite("full")],
                &full
            )
            .is_ok()
        );
        let err = check_grid_budget(
            &[
                full_grid(),
                full_grid(),
                sprite("full"),
                sprite("full"),
                sprite("full"),
            ],
            &full,
        )
        .unwrap_err();
        assert!(
            matches!(&err, BatchGridBudget::Units(total) if *total == 5 * 16_384),
            "{err:?}"
        );

        // `.` is a skip in a template too, and a placement whose name is
        // undefined contributes no units here (its step is rejected by the
        // aggregated pre-validation).
        let dots = BTreeMap::from([("dots".to_string(), template(matrix(128, 128, '.')))]);
        assert!(check_grid_budget(&vec![sprite("dots"); 5], &dots).is_ok());
        assert!(check_grid_budget(&[sprite("ghost")], &BTreeMap::new()).is_ok());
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
            r#"{"width":1,"height":1,"palette":"221","background":"white","background_color":"正红"}"#,
            &[
                r#"{"width":1,"height":1,"bg_color":"正红"}"#,
                r#"{"width":1,"height":1,"format":"png"}"#,
                r#"{"width":1,"height":1,"pallete":"221"}"#,
            ],
        );
        assert_strict::<ListColorsRequest>(
            "list_colors",
            r#"{"palette":"221","series":"A"}"#,
            &[
                r#"{"mode":"221"}"#,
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
            r#"{"x":2,"y":2,"width":3,"height":3,"color":"纯黑","fill":true}"#,
            &[
                r#"{"x":2,"y":2,"width":3,"height":3,"color":"纯黑","fill":true,"radius":1}"#,
                r#"{"x":2,"y":2,"width":3,"height":3,"color":"纯黑","fill":true,"diameter":2}"#,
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
        assert_strict::<FloodFillRequest>(
            "flood_fill",
            r#"{"x":0,"y":0,"color":"纯黑"}"#,
            &[
                r#"{"x":0,"y":0,"color":"纯黑","tolerance":2}"#,
                r#"{"x":0,"y":0,"color":"纯黑","fill":true}"#,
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
        assert_strict::<RegionRequest>(
            "copy_region",
            r#"{"x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2}"#,
            &[r#"{"x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2,"offset_x":1}"#],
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

    /// #46 / #78 (T1): `ListColorsRequest` declares the optional `series`
    /// filter with a Chinese field description and the nine legal MARD series
    /// letters, keeps `deny_unknown_fields`, and still rejects a typo such as
    /// `serie`. The `palette` value stays a free string at the serde layer on
    /// purpose: a deprecated `"24"` reaches the tool layer and answers with
    /// the clear 色卡包 error instead of a generic deserialization failure.
    #[test]
    fn list_colors_declares_the_series_filter() {
        let request: ListColorsRequest =
            serde_json::from_str(r#"{"palette":"24","series":"A"}"#).unwrap();
        assert_eq!(request.palette.as_deref(), Some("24"));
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

    /// #60 (T5): `ReplaceColorRequest` takes the two mutually exclusive forms
    /// as optional fields — `from` / `to` together (a Chinese name, a MARD code
    /// or `-`), or a non-empty `map` of source → new value — plus the optional
    /// inclusive region whose four coordinates are all-or-none at runtime. The
    /// JSON Schema publishes Chinese field descriptions with the exclusivity
    /// spelled out, `map` as a non-empty string-valued object (`minProperties`
    /// 1), and every field optional: which combinations are legal is a runtime
    /// rule (locked in `canvas::tests`).
    #[test]
    fn replace_color_declares_the_optional_pair_map_and_region() {
        let request: ReplaceColorRequest =
            serde_json::from_str(r#"{"from":"正红","to":"-","x0":0,"y0":1,"x1":2,"y1":3}"#)
                .unwrap();
        assert_eq!(request.from.as_deref(), Some("正红"));
        assert_eq!(request.to.as_deref(), Some("-"));
        assert!(request.map.is_none());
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
        let request: ReplaceColorRequest =
            serde_json::from_str(r#"{"map":{"正红":"纯黑","F2":"-"}}"#).unwrap();
        let map = request.map.unwrap();
        assert_eq!(map.get("正红").map(String::as_str), Some("纯黑"));
        assert_eq!(map.get("F2").map(String::as_str), Some("-"));
        assert!(request.from.is_none() && request.to.is_none());
        // The pair, the map and the region stay individually parseable; the
        // ambiguous combinations are rejected at runtime by the canvas rule.
        let request: ReplaceColorRequest = serde_json::from_str("{}").unwrap();
        assert!(request.from.is_none() && request.to.is_none() && request.map.is_none());
        for json in [
            r#"{"from":"正红","to":"纯黑","x0":-1}"#,
            r#"{"from":"正红","to":"纯黑","x0":1.5}"#,
            r#"{"from":"正红","to":"纯黑","y1":"2"}"#,
            r#"{"from":1,"to":"纯黑"}"#,
            r#"{"map":{"正红":1}}"#,
            r#"{"map":[]}"#,
            r#"{"map":"正红"}"#,
        ] {
            assert!(
                serde_json::from_str::<ReplaceColorRequest>(json).is_err(),
                "{json}"
            );
        }

        let schema = serde_json::to_value(schemars::schema_for!(ReplaceColorRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        for name in ["from", "to", "x0", "y0", "x1", "y1", "map"] {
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
                schema["required"]
                    .as_array()
                    .map(|required| required.iter().all(|item| item != name))
                    .unwrap_or(true),
                "{name} must stay optional: {schema}"
            );
        }
        // The map is machine-readably a non-empty string-valued object, and
        // its description names the exclusivity with from/to.
        let map = &schema["properties"]["map"];
        assert_eq!(map["minProperties"], 1, "{map}");
        assert_eq!(map["additionalProperties"]["type"], "string", "{map}");
        assert!(
            map["description"]
                .as_str()
                .unwrap_or_default()
                .contains("互斥"),
            "{map}"
        );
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
                map: None,
                x0: Some(1),
                y0: Some(0),
                x1: Some(0),
                y1: Some(2),
            }) if from.as_deref() == Some("正红") && to.as_deref() == Some("-")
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
        for name in ["from", "to", "map", "x0", "y0", "x1", "y1"] {
            assert_eq!(
                owner["properties"][name]["description"],
                request["properties"][name]["description"],
                "{name}"
            );
        }
    }

    /// Every `draw_batch` op payload rejects unknown fields exactly like its
    /// single-tool request, including the retired circle/ellipse parameters
    /// and the retired diamond `cx`/`cy`/`rx`/`ry`.
    #[test]
    fn draw_batch_ops_reject_unknown_fields() {
        let valid = [
            r#"{"type":"line","x0":0,"y0":0,"x1":3,"y1":0,"color":"纯黑"}"#,
            r#"{"type":"rect","x0":0,"y0":0,"x1":3,"y1":3,"color":"纯黑","fill":true}"#,
            r#"{"type":"triangle","x0":0,"y0":0,"x1":3,"y1":0,"x2":1,"y2":3,"color":"纯黑","fill":false}"#,
            r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"纯黑","fill":true}"#,
            r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":2,"color":"纯黑","fill":true}"#,
            r#"{"type":"diamond","x":2,"y":2,"width":1,"height":3,"color":"纯黑","fill":false}"#,
            r#"{"type":"curve","points":[[0,0],[4,4]],"color":"纯黑"}"#,
            r#"{"type":"curve","points":[[0,0],[2,2],[4,0]],"color":"纯黑","fill":true,"brush":2}"#,
            r#"{"type":"curve","points":[[0,0],[2,2],[4,0]],"color":"-","fill":false}"#,
            r#"{"type":"flood_fill","x":0,"y":0,"color":"纯黑"}"#,
            r#"{"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2}"#,
            r#"{"type":"pixels","pixels":"0 0 纯黑"}"#,
            r#"{"type":"replace_color","from":"正红","to":"-"}"#,
            r#"{"type":"replace_color","from":"-","to":"纯黑","x0":0,"y0":0,"x1":1,"y1":1}"#,
            r#"{"type":"grid","x":0,"y":0,"legend":{"a":"纯黑"},"rows":["a"],"scale":2,"flip_x":true}"#,
            r#"{"type":"polygon","points":[[0,0],[4,0],[0,4]],"color":"纯黑","fill":true,"brush":2}"#,
            r#"{"type":"rounded_rect","x0":0,"y0":0,"x1":3,"y1":3,"radius":1,"color":"纯黑","fill":true}"#,
            r#"{"type":"rounded_rect","x0":3,"y0":3,"x1":0,"y1":0,"radius":0,"color":"-","fill":false,"brush":8}"#,
            r#"{"type":"mirror","axis":"horizontal"}"#,
            r#"{"type":"mirror","axis":"vertical","center":3.5,"x0":0,"y0":0,"x1":3,"y1":3,"skip_empty":false}"#,
            r#"{"type":"outline","color":"纯黑"}"#,
            r#"{"type":"outline","color":"-","connectivity":8,"background":"H2","x0":0,"y0":0,"x1":4,"y1":4}"#,
            r#"{"type":"sprite","name":"心","x":0,"y":0}"#,
            r#"{"type":"sprite","name":"心","x":1,"y":-2,"scale":2,"rotate":90,"flip_x":true,"flip_y":false,"legend":{"a":"纯黑"}}"#,
            r#"{"type":"symmetry","axis":"x","ops":[{"type":"pixels","pixels":"0 0 纯黑"}]}"#,
            r#"{"type":"symmetry","axis":"both","center_x":1.5,"center_y":2.0,"ops":[{"type":"line","x0":0,"y0":0,"x1":1,"y1":0,"color":"纯黑"},{"type":"symmetry","axis":"y","ops":[{"type":"rect","x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","fill":true}]}]}"#,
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
            r#"{"type":"diamond","x":2,"y":2,"width":1,"height":3,"color":"纯黑","fill":false,"diameter":2}"#,
            r#"{"type":"curve","points":[[0,0],[4,4]],"color":"纯黑","width":2}"#,
            // The curve keeps only its path / fill / stroke fields.
            r#"{"type":"curve","points":[[0,0],[4,4]],"color":"纯黑","filled":true}"#,
            r#"{"type":"curve","points":[[0,0],[4,4]],"color":"纯黑","fill_mode":"solid"}"#,
            r#"{"type":"flood_fill","x":0,"y":0,"color":"纯黑","tolerance":2}"#,
            r#"{"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":1,"tx":2,"ty":2,"offset_x":1}"#,
            r#"{"type":"pixels","pixels":"0 0 纯黑","width":2}"#,
            r#"{"type":"replace_color","from":"正红","to":"纯黑","tolerance":2}"#,
            r#"{"type":"replace_color","from":"正红","to":"纯黑","colour":"纯黑"}"#,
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
            // The diamond keeps only its bounding-box sides and nothing else.
            r#"{"type":"diamond","x":2,"y":2,"width":1,"height":3,"color":"纯黑","fill":false,"radius":1}"#,
            // The grid keeps only its character-matrix fields.
            r#"{"type":"grid","x":0,"y":0,"rows":["a"],"colour":"纯黑"}"#,
            r#"{"type":"grid","x":0,"y":0,"rows":["a"],"fill":true}"#,
            // The polygon keeps only its vertex-list fields.
            r#"{"type":"polygon","points":[[0,0],[4,0],[0,4]],"color":"纯黑","fill":true,"radius":1}"#,
            r#"{"type":"polygon","points":[[0,0],[4,0],[0,4]],"color":"纯黑","fill":true,"width":2}"#,
            // The rounded rect keeps only its corner/radius fields.
            r#"{"type":"rounded_rect","x0":0,"y0":0,"x1":3,"y1":3,"radius":1,"color":"纯黑","fill":true,"corner":2}"#,
            r#"{"type":"rounded_rect","x0":0,"y0":0,"x1":3,"y1":3,"radius":1,"color":"纯黑","fill":true,"diameter":2}"#,
            r#"{"type":"rounded_rect","x0":0,"y0":0,"x1":3,"y1":3,"radius":1,"color":"纯黑","fill":true,"cx":0}"#,
            // The mirror keeps only the axis/center/region contract.
            r#"{"type":"mirror","axis":"horizontal","flip":true}"#,
            r#"{"type":"mirror","axis":"horizontal","dx":1}"#,
            // The outline keeps only its color/connectivity/background fields.
            r#"{"type":"outline","color":"纯黑","tolerance":2}"#,
            r#"{"type":"outline","color":"纯黑","connectivity":8,"border":1}"#,
            // The sprite keeps only its named-template placement fields.
            r#"{"type":"sprite","name":"心","x":0,"y":0,"rows":["a"]}"#,
            r#"{"type":"sprite","name":"心","x":0,"y":0,"colour":"纯黑"}"#,
            r#"{"type":"sprite","name":"心","x":0,"y":0,"rotation":90}"#,
            // The symmetry keeps only its axis/center/sub-ops contract, at
            // both layers and inside the nested sub-operations alike.
            r#"{"type":"symmetry","axis":"x","ops":[{"type":"pixels","pixels":"0 0 纯黑"}],"center":1.0}"#,
            r#"{"type":"symmetry","axis":"x","ops":[{"type":"pixels","pixels":"0 0 纯黑"}],"children":[]}"#,
            r#"{"type":"symmetry","axis":"x","ops":[{"type":"line","x0":0,"y0":0,"x1":1,"y1":0,"color":"纯黑","width":2}]}"#,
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

    /// #64 (T1): the `grid` op payload is strict and machine-readable — `x` /
    /// `y` publish the signed `COORD_MIN..=COORD_MAX` range, `rows` needs at
    /// least one row of strings, `scale` is the 1..=8 enum, `legend` defaults
    /// to an empty table and `flip_x` / `flip_y` to `false`, an unknown field
    /// is rejected with exactly the single-request error text, and every field
    /// carries a Chinese description that spells out `- 清为空格（不是 H2 白豆）`
    /// wherever a `-` is accepted.
    #[test]
    fn grid_declares_the_matrix_fields_with_machine_readable_bounds() {
        let op: DrawOp =
            serde_json::from_str(r#"{"type":"grid","x":0,"y":0,"rows":["a"]}"#).unwrap();
        assert!(matches!(
            op,
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                ref legend,
                ref rows,
                scale: None,
                flip_x: false,
                flip_y: false,
            }) if legend.is_empty() && rows == &["a".to_string()]
        ));

        let single = serde_json::from_value::<GridRequest>(serde_json::json!({
            "x": 0, "y": 0, "rows": ["a"], "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "grid", "x": 0, "y": 0, "rows": ["a"], "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        let schema = serde_json::to_value(schemars::schema_for!(GridRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        for name in ["x", "y"] {
            let field = &schema["properties"][name];
            assert_eq!(field["type"], "integer", "{name}: {field}");
            assert_eq!(field["minimum"], COORD_MIN, "{name}: {field}");
            assert_eq!(field["maximum"], COORD_MAX, "{name}: {field}");
        }
        let rows = &schema["properties"]["rows"];
        assert_eq!(rows["items"]["type"], "string", "{rows}");
        assert_eq!(rows["minItems"], 1, "{rows}");
        let scale = &schema["properties"]["scale"];
        assert_eq!(
            scale["enum"],
            serde_json::json!([1, 2, 3, 4, 5, 6, 7, 8]),
            "{scale}"
        );
        let legend = &schema["properties"]["legend"];
        assert_eq!(legend["additionalProperties"]["type"], "string", "{legend}");
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|item| item.as_str().expect("required name"))
            .collect();
        required.sort_unstable();
        assert_eq!(required, ["rows", "x", "y"], "{schema}");
        for name in ["x", "y", "legend", "rows", "scale", "flip_x", "flip_y"] {
            let field = &schema["properties"][name];
            let description = field["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {field}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
        }
        for name in ["legend", "rows"] {
            let description = schema["properties"][name]["description"]
                .as_str()
                .unwrap_or_default();
            assert!(description.contains("- 清为空格"), "{name}: {description}");
            assert!(
                description.contains("不是 H2 白豆"),
                "{name}: {description}"
            );
        }
    }

    /// #65 (T2): `SpriteDef` is one request-scoped `sprites` template — the
    /// same `legend` + `rows` pair `grid` parses — strict and machine-readable:
    /// `legend` defaults to an empty table, `rows` needs at least one row, an
    /// unknown field is rejected, and both field descriptions keep the
    /// `- 清为空格（不是 H2 白豆）` wording.
    #[test]
    fn sprite_def_declares_the_template_legend_and_rows() {
        let def: SpriteDef =
            serde_json::from_str(r#"{"legend":{"a":"纯黑"},"rows":["a"]}"#).unwrap();
        assert_eq!(def.legend.get("a").map(String::as_str), Some("纯黑"));
        assert_eq!(def.rows, ["a".to_string()]);
        let empty: SpriteDef = serde_json::from_str(r#"{"rows":[".-"]}"#).unwrap();
        assert!(empty.legend.is_empty());

        for json in [
            r#"{"rows":["a"],"scale":2}"#,
            r#"{"rows":["a"],"fill":true}"#,
            r#"{"rows":["a"],"legend":{"a":"纯黑"},"colour":"纯黑"}"#,
        ] {
            let err = serde_json::from_str::<SpriteDef>(json)
                .unwrap_err()
                .to_string();
            assert!(err.contains("unknown field"), "{json}: {err}");
        }
        assert!(serde_json::from_str::<SpriteDef>(r#"{"legend":{"a":"纯黑"}}"#).is_err());
        // An empty `rows` list parses like `grid`'s and is rejected by the
        // runtime row check (locked with the request-level template checks).
        assert!(serde_json::from_str::<SpriteDef>(r#"{"rows":[]}"#).is_ok());

        let schema = serde_json::to_value(schemars::schema_for!(SpriteDef)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|item| item.as_str().expect("required name"))
            .collect();
        required.sort_unstable();
        assert_eq!(required, ["rows"], "{schema}");
        let rows = &schema["properties"]["rows"];
        assert_eq!(rows["items"]["type"], "string", "{rows}");
        assert_eq!(rows["minItems"], 1, "{rows}");
        let legend = &schema["properties"]["legend"];
        assert_eq!(legend["additionalProperties"]["type"], "string", "{legend}");
        for name in ["legend", "rows"] {
            let description = schema["properties"][name]["description"]
                .as_str()
                .unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {description}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
            assert!(description.contains("- 清为空格"), "{name}: {description}");
            assert!(
                description.contains("不是 H2 白豆"),
                "{name}: {description}"
            );
        }
    }

    /// #65 (T2): the `sprite` op payload is strict and machine-readable — the
    /// template `name`, the signed anchor, the 1..=8 `scale` enum, the
    /// clockwise `rotate` enum 0/90/180/270, the two flips and the `legend`
    /// override table. The transform order (rotate → flip → scale) is part of
    /// the wire contract and is spelled out in the field descriptions.
    #[test]
    fn sprite_declares_the_template_placement_fields_with_machine_readable_bounds() {
        let op: DrawOp =
            serde_json::from_str(r#"{"type":"sprite","name":"心","x":1,"y":-2}"#).unwrap();
        assert!(matches!(
            op,
            DrawOp::Sprite(SpriteRequest {
                ref name,
                x: 1,
                y: -2,
                scale: None,
                rotate: None,
                flip_x: false,
                flip_y: false,
                ref legend,
            }) if name == "心" && legend.is_empty()
        ));

        let single = serde_json::from_value::<SpriteRequest>(serde_json::json!({
            "name": "心", "x": 0, "y": 0, "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "sprite", "name": "心", "x": 0, "y": 0, "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        let schema = serde_json::to_value(schemars::schema_for!(SpriteRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let template_name = &schema["properties"]["name"];
        assert_eq!(template_name["type"], "string", "{template_name}");
        assert_eq!(template_name["minLength"], 1, "{template_name}");
        for name in ["x", "y"] {
            let field = &schema["properties"][name];
            assert_eq!(field["type"], "integer", "{name}: {field}");
            assert_eq!(field["minimum"], COORD_MIN, "{name}: {field}");
            assert_eq!(field["maximum"], COORD_MAX, "{name}: {field}");
        }
        let scale = &schema["properties"]["scale"];
        assert_eq!(
            scale["enum"],
            serde_json::json!([1, 2, 3, 4, 5, 6, 7, 8]),
            "{scale}"
        );
        let rotate = &schema["properties"]["rotate"];
        assert_eq!(
            rotate["enum"],
            serde_json::json!([0, 90, 180, 270]),
            "{rotate}"
        );
        for name in ["flip_x", "flip_y"] {
            assert_eq!(schema["properties"][name]["type"], "boolean", "{name}");
        }
        let legend = &schema["properties"]["legend"];
        assert_eq!(legend["additionalProperties"]["type"], "string", "{legend}");
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|item| item.as_str().expect("required name"))
            .collect();
        required.sort_unstable();
        assert_eq!(required, ["name", "x", "y"], "{schema}");
        for name in [
            "name", "x", "y", "scale", "rotate", "flip_x", "flip_y", "legend",
        ] {
            let field = &schema["properties"][name];
            let description = field["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {field}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
        }
        // The fixed transform order is documented: rotate (clockwise) first,
        // then flip_x / flip_y over the rotated matrix, then the scale.
        let rotate_description = schema["properties"]["rotate"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(
            rotate_description.contains("顺时针"),
            "{rotate_description}"
        );
        assert!(
            rotate_description.contains("先 rotate"),
            "{rotate_description}"
        );
        assert!(
            rotate_description.contains("最后 scale"),
            "{rotate_description}"
        );
        let legend_description = schema["properties"]["legend"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(
            legend_description.contains("- 清为空格"),
            "{legend_description}"
        );
        assert!(
            legend_description.contains("不是 H2 白豆"),
            "{legend_description}"
        );
    }

    /// #65 (T2): `create_canvas` and `draw_batch` publish the request-scoped
    /// `sprites` template map — at most 64 named `SpriteDef` entries, machine
    /// readable as `maxProperties: 64` — and the description pins the
    /// stateless rule: templates live only inside this one call and never
    /// cross calls (ADR-0001).
    #[test]
    fn create_canvas_and_draw_batch_declare_the_request_scoped_sprites_map() {
        let created: CreateCanvasRequest = serde_json::from_str(
            r#"{"width":1,"height":1,"sprites":{"心":{"legend":{"a":"纯黑"},"rows":["a"]}}}"#,
        )
        .unwrap();
        let sprites = created.sprites.unwrap();
        assert_eq!(sprites.len(), 1);
        assert_eq!(sprites["心"].rows, ["a".to_string()]);
        let plain: CreateCanvasRequest = serde_json::from_str(r#"{"width":1,"height":1}"#).unwrap();
        assert!(plain.sprites.is_none());
        let batch: DrawBatchRequest =
            serde_json::from_str(r#"{"ops":[{"type":"pixels","pixels":"0 0 纯黑"}],"sprites":{}}"#)
                .unwrap();
        assert!(batch.sprites.unwrap().is_empty());
        for json in [
            r#"{"width":1,"height":1,"sprites":[]}"#,
            r#"{"width":1,"height":1,"sprite":{}}"#,
        ] {
            assert!(
                serde_json::from_str::<CreateCanvasRequest>(json).is_err(),
                "{json}"
            );
        }
        assert!(
            serde_json::from_str::<DrawBatchRequest>(
                r#"{"ops":[{"type":"pixels","pixels":"0 0 纯黑"}],"sprites":[]}"#
            )
            .is_err()
        );

        for (schema, owner) in [
            (
                serde_json::to_value(schemars::schema_for!(CreateCanvasRequest)).unwrap(),
                "create_canvas",
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawBatchRequest)).unwrap(),
                "draw_batch",
            ),
        ] {
            let sprites = &schema["properties"]["sprites"];
            assert_eq!(
                sprites["maxProperties"],
                serde_json::json!(MAX_SPRITES),
                "{owner}: {sprites}"
            );
            assert_eq!(
                sprites["propertyNames"]["minLength"], 1,
                "{owner}: {sprites}"
            );
            let description = sprites["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{owner}: {sprites}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{owner}: {description}"
            );
            assert!(description.contains("64"), "{owner}: {description}");
            assert!(description.contains("不跨调用"), "{owner}: {description}");
            assert!(
                schema["required"]
                    .as_array()
                    .map(|required| required.iter().all(|item| item != "sprites"))
                    .unwrap_or(true),
                "sprites must stay optional: {owner}"
            );
        }
    }

    /// #66 (T3): the `polygon` op payload is strict and machine-readable —
    /// `points` publishes 3..=1024 `[x, y]` pairs of the bounded signed
    /// coordinates, `fill` is required, `brush` is the 1/2/4/8 enum that
    /// defaults to missing (= 1), an unknown field is rejected with exactly the
    /// single-request error text, and the `color` description spells out
    /// `- 清为空格（不是 H2 白豆）` like every other color field.
    #[test]
    fn polygon_declares_the_vertex_list_with_machine_readable_bounds() {
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"polygon","points":[[0,0],[4,0],[0,4]],"color":"纯黑","fill":true}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Polygon(PolygonRequest {
                ref points,
                ref color,
                fill: true,
                brush: None,
            }) if points == &[[0, 0], [4, 0], [0, 4]] && color == "纯黑"
        ));

        let single = serde_json::from_value::<PolygonRequest>(serde_json::json!({
            "points": [[0, 0], [4, 0], [0, 4]], "color": "纯黑", "fill": true, "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "polygon",
            "points": [[0, 0], [4, 0], [0, 4]],
            "color": "纯黑",
            "fill": true,
            "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        let schema = serde_json::to_value(schemars::schema_for!(PolygonRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let brush = &schema["properties"]["brush"];
        assert_eq!(brush["type"], "integer", "{brush}");
        assert_eq!(brush["enum"], serde_json::json!([1, 2, 4, 8]), "{brush}");
        assert_eq!(schema["properties"]["fill"]["type"], "boolean", "{schema}");
        for name in ["points", "color", "fill", "brush"] {
            let description = schema["properties"][name]["description"]
                .as_str()
                .unwrap_or_default();
            assert!(!description.is_empty(), "{name}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
        }
        let color = schema["properties"]["color"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(color.contains("`-` 清为空格"), "{color}");
        assert!(color.contains("不是 H2 白豆"), "{color}");
    }

    /// #69 (T6): `MirrorRequest` is strict and machine-readable — `axis` is the
    /// `horizontal` / `vertical` enum, `center` an optional number documented as
    /// a finite 0.5-multiple, `skip_empty` an optional boolean documented with
    /// its default `true`, and the four optional region coordinates carry the
    /// all-or-none rule. An unknown field is rejected with exactly the
    /// single-request error text, and every field keeps a Chinese description
    /// that says the source is kept (镜像复制, never an in-place flip).
    #[test]
    fn mirror_declares_the_axis_center_and_optional_region() {
        let op: DrawOp = serde_json::from_str(r#"{"type":"mirror","axis":"horizontal"}"#).unwrap();
        assert!(matches!(
            op,
            DrawOp::Mirror(MirrorRequest {
                x0: None,
                y0: None,
                x1: None,
                y1: None,
                ref axis,
                center: None,
                skip_empty: None,
            }) if axis == "horizontal"
        ));
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"mirror","axis":"vertical","center":3.5,"x0":1,"y0":0,"x1":2,"y1":3,"skip_empty":false}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Mirror(MirrorRequest {
                x0: Some(1),
                y0: Some(0),
                x1: Some(2),
                y1: Some(3),
                ref axis,
                center: Some(center),
                skip_empty: Some(false),
            }) if axis == "vertical" && center == 3.5
        ));

        let single = serde_json::from_value::<MirrorRequest>(serde_json::json!({
            "axis": "horizontal", "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "mirror", "axis": "horizontal", "colour": "纯黑"
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        let schema = serde_json::to_value(schemars::schema_for!(MirrorRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let axis = &schema["properties"]["axis"];
        assert_eq!(axis["type"], "string", "{axis}");
        assert_eq!(
            axis["enum"],
            serde_json::json!(["horizontal", "vertical"]),
            "{axis}"
        );
        let center = &schema["properties"]["center"];
        assert_eq!(
            center["type"],
            serde_json::json!(["number", "null"]),
            "{center}"
        );
        let skip_empty = &schema["properties"]["skip_empty"];
        assert_eq!(
            skip_empty["type"],
            serde_json::json!(["boolean", "null"]),
            "{skip_empty}"
        );
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|item| item.as_str().expect("required name"))
            .collect();
        required.sort_unstable();
        assert_eq!(required, ["axis"], "{schema}");
        for name in ["x0", "y0", "x1", "y1", "axis", "center", "skip_empty"] {
            let field = &schema["properties"][name];
            let description = field["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {field}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
            if name.starts_with('x') || name.starts_with('y') {
                assert!(
                    schema["required"]
                        .as_array()
                        .map(|required| required.iter().all(|item| item != name))
                        .unwrap_or(true),
                    "{name} must stay optional: {schema}"
                );
            }
        }
        // The wire wording says mirror-copy onto the far side of the axis with
        // the source kept — never an in-place flip.
        let axis_description = schema["properties"]["axis"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(axis_description.contains("镜像复制"), "{axis_description}");
        let center_description = schema["properties"]["center"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(center_description.contains("0.5"), "{center_description}");
        let skip_description = schema["properties"]["skip_empty"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(skip_description.contains("默认 true"), "{skip_description}");
    }

    /// #69 (T6): `OutlineRequest` is strict and machine-readable — `color`
    /// accepts the canonical bead code or `-`, `connectivity` is the 4 / 8 enum
    /// (missing = 4), `background` names the outside target (missing = `-`), and
    /// the four optional region coordinates carry the all-or-none rule. An
    /// unknown field is rejected with exactly the single-request error text, and
    /// the `color` description spells out `- 清为空格（不是 H2 白豆）`.
    #[test]
    fn outline_declares_the_color_connectivity_background_and_region() {
        let op: DrawOp = serde_json::from_str(r#"{"type":"outline","color":"纯黑"}"#).unwrap();
        assert!(matches!(
            op,
            DrawOp::Outline(OutlineRequest {
                ref color,
                connectivity: None,
                background: None,
                x0: None,
                y0: None,
                x1: None,
                y1: None,
            }) if color == "纯黑"
        ));
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"outline","color":"-","connectivity":8,"background":"H2","x0":0,"y0":1,"x1":2,"y1":3}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Outline(OutlineRequest {
                ref color,
                connectivity: Some(8),
                ref background,
                x0: Some(0),
                y0: Some(1),
                x1: Some(2),
                y1: Some(3),
            }) if color == "-" && background.as_deref() == Some("H2")
        ));

        let single = serde_json::from_value::<OutlineRequest>(serde_json::json!({
            "color": "纯黑", "tolerance": 2
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "outline", "color": "纯黑", "tolerance": 2
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);

        let schema = serde_json::to_value(schemars::schema_for!(OutlineRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let connectivity = &schema["properties"]["connectivity"];
        assert_eq!(connectivity["type"], "integer", "{connectivity}");
        assert_eq!(
            connectivity["enum"],
            serde_json::json!([4, 8]),
            "{connectivity}"
        );
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|item| item.as_str().expect("required name"))
            .collect();
        required.sort_unstable();
        assert_eq!(required, ["color"], "{schema}");
        for name in [
            "color",
            "connectivity",
            "background",
            "x0",
            "y0",
            "x1",
            "y1",
        ] {
            let field = &schema["properties"][name];
            let description = field["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{name}: {field}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{name}: {description}"
            );
        }
        let color = schema["properties"]["color"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(color.contains("`-` 清为空格"), "{color}");
        assert!(color.contains("不是 H2 白豆"), "{color}");
        let background = schema["properties"]["background"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(background.contains("外部底色"), "{background}");
    }

    /// Locks the measured serde behaviour that makes struct reuse safe:
    /// (1) an unknown field in a newtype payload is strictly rejected even
    /// though the enum-level `deny_unknown_fields` does not reach newtype
    /// payloads, (2) the `type` tag is consumed by the enum and never leaks
    /// into the payload, and (3) both layers report the same error text.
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
        let op: DrawOp =
            serde_json::from_str(r#"{"type":"flood_fill","x":4,"y":5,"color":"H7"}"#).unwrap();
        assert!(matches!(
            op,
            DrawOp::FloodFill(FloodFillRequest {
                x: 4,
                y: 5,
                ref color,
            }) if color == "H7"
        ));
    }

    /// Field-level Chinese descriptions must survive into the generated JSON
    /// Schema for every `draw_batch` operation, and the wire names of the op
    /// discriminators stay frozen.
    #[test]
    fn draw_batch_schema_describes_every_operation_field() {
        let schema = serde_json::to_value(schemars::schema_for!(DrawOp)).unwrap();
        let root = resolve_schema(&schema, &schema);
        let listed = root["oneOf"].as_array().expect("oneOf variants");
        assert_eq!(listed.len(), 18, "{schema}");
        // The recursive schema may publish each variant behind its own `$ref`.
        let variants: Vec<&serde_json::Value> = listed
            .iter()
            .map(|variant| resolve_schema(&schema, variant))
            .collect();
        let mut tags = Vec::new();
        for variant in &variants {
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
                "flood_fill",
                "grid",
                "line",
                "mirror",
                "outline",
                "pixels",
                "polygon",
                "rect",
                "replace_color",
                "rounded_rect",
                "sprite",
                "symmetry",
                "triangle",
            ]
        );
        // #59 (T4): the diamond payload's field set is frozen to the bounding
        // box contract — the retired `cx`/`cy`/`rx`/`ry` are gone.
        let diamond = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "diamond")
            .expect("diamond variant");
        let mut diamond_fields: Vec<&str> = diamond["properties"]
            .as_object()
            .expect("diamond properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        diamond_fields.sort_unstable();
        assert_eq!(
            diamond_fields,
            ["brush", "color", "fill", "height", "width", "x", "y"]
        );
        // #60 (T5): the `copy_region` payload is frozen to the addressing pair
        // plus `skip_empty`, and `replace_color` to the two mutually exclusive
        // forms plus the region.
        let copy = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "copy_region")
            .expect("copy_region variant");
        let mut copy_fields: Vec<&str> = copy["properties"]
            .as_object()
            .expect("copy_region properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        copy_fields.sort_unstable();
        assert_eq!(
            copy_fields,
            ["dx", "dy", "skip_empty", "tx", "ty", "x0", "x1", "y0", "y1"]
        );
        let replace = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "replace_color")
            .expect("replace_color variant");
        let mut replace_fields: Vec<&str> = replace["properties"]
            .as_object()
            .expect("replace_color properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        replace_fields.sort_unstable();
        assert_eq!(
            replace_fields,
            ["from", "map", "to", "x0", "x1", "y0", "y1"]
        );
        // #64 (T1): the `grid` payload is frozen to the character matrix
        // contract — anchor, legend, rows, scale and the two flips.
        let grid = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "grid")
            .expect("grid variant");
        let mut grid_fields: Vec<&str> = grid["properties"]
            .as_object()
            .expect("grid properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        grid_fields.sort_unstable();
        assert_eq!(
            grid_fields,
            ["flip_x", "flip_y", "legend", "rows", "scale", "x", "y"]
        );
        // #65 (T2): the `sprite` payload is frozen to the named-template
        // placement contract — name, anchor, scale, clockwise rotate, the two
        // flips and the legend override.
        let sprite = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "sprite")
            .expect("sprite variant");
        let mut sprite_fields: Vec<&str> = sprite["properties"]
            .as_object()
            .expect("sprite properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        sprite_fields.sort_unstable();
        assert_eq!(
            sprite_fields,
            [
                "flip_x", "flip_y", "legend", "name", "rotate", "scale", "x", "y"
            ]
        );
        // #66 (T3): the `polygon` payload is frozen to the vertex-list
        // contract — points, color, fill and the stroke brush.
        let polygon = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "polygon")
            .expect("polygon variant");
        let mut polygon_fields: Vec<&str> = polygon["properties"]
            .as_object()
            .expect("polygon properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        polygon_fields.sort_unstable();
        assert_eq!(polygon_fields, ["brush", "color", "fill", "points"]);
        // #67 (T4): the `curve` payload is frozen to the sampled-path contract
        // — points, color, the optional closed-fill flag and the stroke brush.
        let curve = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "curve")
            .expect("curve variant");
        let mut curve_fields: Vec<&str> = curve["properties"]
            .as_object()
            .expect("curve properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        curve_fields.sort_unstable();
        assert_eq!(curve_fields, ["brush", "color", "fill", "points"]);
        // #68 (T5): the `rounded_rect` payload is frozen to the rounded-box
        // contract — the two corners, the radius, the color, the fill flag and
        // the stroke brush.
        let rounded = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "rounded_rect")
            .expect("rounded_rect variant");
        let mut rounded_fields: Vec<&str> = rounded["properties"]
            .as_object()
            .expect("rounded_rect properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        rounded_fields.sort_unstable();
        assert_eq!(
            rounded_fields,
            ["brush", "color", "fill", "radius", "x0", "x1", "y0", "y1"]
        );
        // #69 (T6): the `mirror` payload is frozen to the mirror-copy contract —
        // the axis, the half-integer center, `skip_empty` and the optional
        // source region — and `outline` to the ring contract — the color, the
        // connectivity, the background target and the optional scan region.
        let mirror = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "mirror")
            .expect("mirror variant");
        let mut mirror_fields: Vec<&str> = mirror["properties"]
            .as_object()
            .expect("mirror properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        mirror_fields.sort_unstable();
        assert_eq!(
            mirror_fields,
            ["axis", "center", "skip_empty", "x0", "x1", "y0", "y1"]
        );
        let outline = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "outline")
            .expect("outline variant");
        let mut outline_fields: Vec<&str> = outline["properties"]
            .as_object()
            .expect("outline properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        outline_fields.sort_unstable();
        assert_eq!(
            outline_fields,
            [
                "background",
                "color",
                "connectivity",
                "x0",
                "x1",
                "y0",
                "y1"
            ]
        );
        // #70 (T7): the `symmetry` payload is frozen to the scope contract —
        // the axis, the two half-integer centers and the recursive
        // sub-operation list, whose items ride the same `DrawOp` `$ref` back
        // into this very variant list.
        let symmetry = variants
            .iter()
            .find(|variant| variant["properties"]["type"]["const"] == "symmetry")
            .expect("symmetry variant");
        let mut symmetry_fields: Vec<&str> = symmetry["properties"]
            .as_object()
            .expect("symmetry properties")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "type")
            .collect();
        symmetry_fields.sort_unstable();
        assert_eq!(symmetry_fields, ["axis", "center_x", "center_y", "ops"]);
        let sub_ops = &symmetry["properties"]["ops"];
        let items = &sub_ops["items"];
        assert!(items.get("$ref").is_some(), "symmetry.ops items: {items}");
        assert_eq!(
            resolve_schema(&schema, items)["oneOf"]
                .as_array()
                .expect("recursive oneOf")
                .len(),
            18
        );
    }

    fn assert_palette_enum(schema: &serde_json::Value, owner: &str) {
        let palette = &schema["properties"]["palette"];
        assert_eq!(palette["type"], "string", "{owner}: {palette}");
        assert_eq!(
            palette["enum"],
            serde_json::json!(["221"]),
            "{owner}: {palette}"
        );
        // #78 (T1): the description is single-pack wording — the removed
        // 24 / 144 tables never show up in the published schema text.
        let description = palette["description"].as_str().unwrap_or_default();
        assert!(!description.contains("24"), "{owner}: {description}");
        assert!(!description.contains("144"), "{owner}: {description}");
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
    ///
    /// #67 (T4): `curve`'s `points` keeps `minItems` 2 for the stroke while
    /// `fill: true` raises the runtime floor to 3 path points in
    /// `Canvas::paint_curve_fill` — one `points` field feeds both modes — and
    /// `fill` is the machine-readable boolean whose `false` default is spelled
    /// out in its Chinese description.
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
        // #67 (T4): `fill` is the machine-readable boolean with the false
        // default spelled out in its Chinese description.
        let fill = &curve["properties"]["fill"];
        assert_eq!(fill["type"], "boolean", "{fill}");
        assert!(
            fill["description"]
                .as_str()
                .unwrap_or_default()
                .contains("默认 false"),
            "{fill}"
        );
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

        // `points`' `minItems` mirrors the runtime boundary of
        // `Canvas::paint_curve`: one path point is rejected, two draw.
        let mut canvas = Canvas::new(2, 2, palette::mard_221()).unwrap();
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
        // #67 (T4): `fill: true` raises that floor to three path points while
        // the shared `points` field keeps `minItems` 2.
        assert!(
            canvas
                .paint_curve_fill(&[(0, 0), (1, 1)], "纯黑", BrushSize::One)
                .is_err()
        );
        assert!(
            canvas
                .paint_curve_fill(&[(0, 0), (1, 1), (0, 1)], "纯黑", BrushSize::One)
                .is_ok()
        );
    }

    /// #59 (T4): the machine-readable JSON Schema bounds match the runtime
    /// coordinate contract one-for-one — every geometry coordinate of the
    /// primitives (curve path points and polygon vertices included) declares
    /// the signed `COORD_MIN..=COORD_MAX` range, the diamond sides declare
    /// `>= 1` with no maximum (they clamp at 512 at runtime), and the diamond
    /// payload stays strict (`additionalProperties: false` rejects the retired
    /// fields).
    #[test]
    fn geometry_coordinates_and_diamond_bounds_are_machine_readable() {
        fn assert_coord_range(schema: &serde_json::Value, owner: &str, name: &str) {
            let field = &schema["properties"][name];
            assert_eq!(field["type"], "integer", "{owner}.{name}: {field}");
            assert_eq!(field["minimum"], COORD_MIN, "{owner}.{name}: {field}");
            assert_eq!(field["maximum"], COORD_MAX, "{owner}.{name}: {field}");
        }
        for (request, coords) in [
            (
                serde_json::to_value(schemars::schema_for!(DrawLineRequest)).unwrap(),
                ["x0", "y0", "x1", "y1"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawRectRequest)).unwrap(),
                ["x0", "y0", "x1", "y1"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(RoundedRectRequest)).unwrap(),
                ["x0", "y0", "x1", "y1"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawTriangleRequest)).unwrap(),
                ["x0", "y0", "x1", "y1", "x2", "y2"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawCircleRequest)).unwrap(),
                ["x", "y"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawEllipseRequest)).unwrap(),
                ["x", "y"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(DrawDiamondRequest)).unwrap(),
                ["x", "y"].as_slice(),
            ),
            (
                serde_json::to_value(schemars::schema_for!(GridRequest)).unwrap(),
                ["x", "y"].as_slice(),
            ),
        ] {
            for name in coords {
                assert_coord_range(&request, "request", name);
            }
        }
        // Curve path points are pairs of the same signed coordinates (the item
        // schema is a `$ref` into the schema's `$defs`, so follow it).
        let curve = serde_json::to_value(schemars::schema_for!(DrawCurveRequest)).unwrap();
        let mut item = &curve["properties"]["points"]["items"]["items"];
        while let Some(reference) = item.get("$ref").and_then(|r| r.as_str()) {
            item = curve
                .pointer(reference.trim_start_matches('#'))
                .unwrap_or_else(|| panic!("unresolvable $ref {reference} in {curve}"));
        }
        assert_eq!(item["minimum"], COORD_MIN, "{item}");
        assert_eq!(item["maximum"], COORD_MAX, "{item}");

        // #66 (T3): `polygon` `points` are 3..=1024 pairs of the same signed
        // coordinates (the item schema is a `$ref`, so follow it exactly like
        // the curve path points).
        let polygon = serde_json::to_value(schemars::schema_for!(PolygonRequest)).unwrap();
        let points = &polygon["properties"]["points"];
        assert_eq!(points["minItems"], 3, "{points}");
        assert_eq!(
            points["maxItems"],
            serde_json::json!(MAX_POLYGON_POINTS),
            "{points}"
        );
        let mut item = &points["items"]["items"];
        while let Some(reference) = item.get("$ref").and_then(|r| r.as_str()) {
            item = polygon
                .pointer(reference.trim_start_matches('#'))
                .unwrap_or_else(|| panic!("unresolvable $ref {reference} in {polygon}"));
        }
        assert_eq!(item["minimum"], COORD_MIN, "{item}");
        assert_eq!(item["maximum"], COORD_MAX, "{item}");

        // The diamond sides clamp at runtime, so they declare `>= 1` and no
        // maximum, and the retired fields stay rejected by name.
        let diamond = serde_json::to_value(schemars::schema_for!(DrawDiamondRequest)).unwrap();
        for name in ["width", "height"] {
            let field = &diamond["properties"][name];
            assert_eq!(field["minimum"], 1, "{name}: {field}");
            assert!(field.get("maximum").is_none(), "{name}: {field}");
        }
        assert_eq!(diamond["additionalProperties"], false, "{diamond}");
        for retired in ["cx", "cy", "rx", "ry"] {
            assert!(
                diamond["properties"].get(retired).is_none(),
                "{retired} in {diamond}"
            );
        }

        // #68 (T5): the rounded-rectangle `radius` declares its non-negative
        // floor and no maximum — an oversized radius clamps to half the short
        // side at runtime instead of failing — and the payload stays strict.
        let rounded = serde_json::to_value(schemars::schema_for!(RoundedRectRequest)).unwrap();
        let radius = &rounded["properties"]["radius"];
        assert_eq!(radius["type"], "integer", "{radius}");
        assert_eq!(radius["minimum"], 0, "{radius}");
        assert!(radius.get("maximum").is_none(), "{radius}");
        assert_eq!(rounded["additionalProperties"], false, "{rounded}");
    }

    /// #58 (T3): `create_canvas` publishes the optional initial `ops` (at least
    /// one step, at most the batch cap shared with `draw_batch`) and the
    /// `preview` enum `pixel` / `grid` / `none`, both machine-readable and
    /// strict: an unknown preview value or an unknown field rejects the whole
    /// request.
    #[test]
    fn create_canvas_declares_ops_and_preview_with_machine_readable_bounds() {
        let create = serde_json::to_value(schemars::schema_for!(CreateCanvasRequest)).unwrap();
        let ops = &create["properties"]["ops"];
        assert_eq!(ops["minItems"], 1, "{ops}");
        assert_eq!(ops["maxItems"], serde_json::json!(MAX_BATCH_OPS), "{ops}");
        let preview = &create["properties"]["preview"];
        assert_eq!(preview["type"], "string", "{preview}");
        assert_eq!(
            preview["enum"],
            serde_json::json!(["pixel", "grid", "none"]),
            "{preview}"
        );
        assert_eq!(create["additionalProperties"], false, "{create}");

        let created: CreateCanvasRequest = serde_json::from_str(
            r#"{"width":1,"height":1,"ops":[{"type":"pixels","pixels":"0 0 正红"}],"preview":"grid"}"#,
        )
        .unwrap();
        assert_eq!(created.ops.as_ref().unwrap().len(), 1);
        assert!(matches!(created.preview, Some(PreviewMode::Grid)));
        let plain: CreateCanvasRequest = serde_json::from_str(r#"{"width":1,"height":1}"#).unwrap();
        assert!(plain.ops.is_none());
        assert!(plain.preview.is_none());
        // #65 (T2): `sprites` joins the request field set as an optional,
        // request-scoped template map.
        assert!(plain.sprites.is_none());
        assert!(create["properties"]["sprites"].is_object(), "{create}");
        for json in [
            r#"{"width":1,"height":1,"preview":"png"}"#,
            r#"{"width":1,"height":1,"ops":[{"type":"pixels","pixels":"0 0 正红"}],"prevue":"pixel"}"#,
            r#"{"width":1,"height":1,"opsx":[]}"#,
        ] {
            assert!(
                serde_json::from_str::<CreateCanvasRequest>(json).is_err(),
                "{json}"
            );
        }
    }

    /// #83：`context` 的 schema 允许任意 JSON 值（字符串、数字、布尔、数组、
    /// 对象），不再是 `additionalProperties: {"type": "string"}`；整个字段仍然
    /// 必须是 JSON 对象、可省略。
    #[test]
    fn create_canvas_context_accepts_any_json_value() {
        let create = serde_json::to_value(schemars::schema_for!(CreateCanvasRequest)).unwrap();
        let context = &create["properties"]["context"];
        assert_ne!(
            context["additionalProperties"],
            serde_json::json!({"type": "string"}),
            "context 的值不能被限制成字符串：{context}"
        );

        let parsed: CreateCanvasRequest = serde_json::from_str(
            r#"{"width":1,"height":1,"context":{"seed":42,"draft":true,"tags":["a",2],"nested":{"k":1}}}"#,
        )
        .unwrap();
        let context = parsed.context.expect("context 解析成功");
        assert_eq!(context["seed"], serde_json::json!(42));
        assert_eq!(context["draft"], serde_json::json!(true));
        assert_eq!(context["tags"], serde_json::json!(["a", 2]));
        assert_eq!(context["nested"], serde_json::json!({"k": 1}));
        // 省略时为空，非对象仍然被拒绝。
        let plain: CreateCanvasRequest = serde_json::from_str(r#"{"width":1,"height":1}"#).unwrap();
        assert!(plain.context.is_none());
        assert!(
            serde_json::from_str::<CreateCanvasRequest>(
                r#"{"width":1,"height":1,"context":["a"]}"#
            )
            .is_err()
        );
    }

    /// #58 (T3): `draw_batch` publishes the optional `preview` enum — `pixel`
    /// (the default when omitted), `grid` and `none` — strict and
    /// machine-readable like `create_canvas`'s.
    #[test]
    fn draw_batch_declares_the_optional_preview_mode() {
        let batch = serde_json::to_value(schemars::schema_for!(DrawBatchRequest)).unwrap();
        let preview = &batch["properties"]["preview"];
        assert_eq!(preview["type"], "string", "{preview}");
        assert_eq!(
            preview["enum"],
            serde_json::json!(["pixel", "grid", "none"]),
            "{preview}"
        );
        assert_eq!(batch["additionalProperties"], false, "{batch}");

        let plain: DrawBatchRequest =
            serde_json::from_str(r#"{"ops":[{"type":"pixels","pixels":"0 0 正红"}]}"#).unwrap();
        assert!(plain.preview.is_none());
        // #65 (T2): `sprites` joins the request field set as an optional,
        // request-scoped template map.
        assert!(plain.sprites.is_none());
        assert!(batch["properties"]["sprites"].is_object(), "{batch}");
        let hidden: DrawBatchRequest = serde_json::from_str(
            r#"{"ops":[{"type":"pixels","pixels":"0 0 正红"}],"preview":"none"}"#,
        )
        .unwrap();
        assert!(matches!(hidden.preview, Some(PreviewMode::None)));
        for json in [
            r#"{"ops":[{"type":"pixels","pixels":"0 0 正红"}],"preview":"png"}"#,
            r#"{"ops":[{"type":"pixels","pixels":"0 0 正红"}],"previews":"pixel"}"#,
        ] {
            assert!(
                serde_json::from_str::<DrawBatchRequest>(json).is_err(),
                "{json}"
            );
        }
    }

    /// #81 (T4): `save_image` publishes the `output` enum `bfp`（默认）/ `pixel`
    /// / `pattern` / `both` / `all` — the data trio, the three PNG modes and the
    /// five-file combination — with a machine-readable `bfp` default and a
    /// Chinese field description.
    #[test]
    fn save_image_declares_the_output_enum_with_the_bfp_default() {
        let save = serde_json::to_value(schemars::schema_for!(SaveImageRequest)).unwrap();
        let output = &save["properties"]["output"];
        assert_eq!(output["default"], "bfp", "{output}");
        let resolved = resolve_schema(&save, output);
        assert_eq!(
            resolved["enum"],
            serde_json::json!(["bfp", "pixel", "pattern", "both", "all"]),
            "{resolved}"
        );
        let description = output["description"].as_str().unwrap_or_default();
        for phrase in ["bfp", "pixel", "pattern", "both", "all", "默认"] {
            assert!(description.contains(phrase), "{phrase}: {description}");
        }
    }

    /// #62 (T7): `save_image` publishes the optional `return_preview` — `pixel`
    /// (the default), `all` and `none` — as a machine-readable enum with a
    /// machine-readable `pixel` default and a Chinese field description, and
    /// the request body stays strict: an unknown value or an unknown field
    /// rejects the whole request.
    #[test]
    fn save_image_declares_the_return_preview_enum_and_pixel_default() {
        let save = serde_json::to_value(schemars::schema_for!(SaveImageRequest)).unwrap();
        let return_preview = &save["properties"]["return_preview"];
        assert_eq!(return_preview["type"], "string", "{return_preview}");
        assert_eq!(
            return_preview["enum"],
            serde_json::json!(["pixel", "all", "none"]),
            "{return_preview}"
        );
        assert_eq!(return_preview["default"], "pixel", "{return_preview}");
        let description = return_preview["description"].as_str().unwrap_or_default();
        for phrase in ["默认", "8 倍像素画", "不附带任何 PNG"] {
            assert!(description.contains(phrase), "{phrase}: {description}");
        }
        assert_eq!(save["additionalProperties"], false, "{save}");

        let plain: SaveImageRequest = serde_json::from_str("{}").unwrap();
        assert!(plain.return_preview.is_none());
        let pixel: SaveImageRequest =
            serde_json::from_str(r#"{"return_preview":"pixel"}"#).unwrap();
        assert!(matches!(pixel.return_preview, Some(ReturnPreview::Pixel)));
        let all: SaveImageRequest = serde_json::from_str(r#"{"return_preview":"all"}"#).unwrap();
        assert!(matches!(all.return_preview, Some(ReturnPreview::All)));
        let none: SaveImageRequest = serde_json::from_str(r#"{"return_preview":"none"}"#).unwrap();
        assert!(matches!(none.return_preview, Some(ReturnPreview::None)));
        for json in [
            r#"{"return_preview":"png"}"#,
            r#"{"return_preview":"all","returnpreview":"all"}"#,
            r#"{"return_preview":"all","preview":"pixel"}"#,
        ] {
            assert!(
                serde_json::from_str::<SaveImageRequest>(json).is_err(),
                "{json}"
            );
        }
    }

    /// Follows `$ref` chains inside one generated schema document, so the
    /// recursive `DrawOp` ↔ `symmetry.ops` cycle is asserted through the same
    /// indirection the wire schema publishes.
    fn resolve_schema<'a>(
        doc: &'a serde_json::Value,
        mut schema: &'a serde_json::Value,
    ) -> &'a serde_json::Value {
        while let Some(reference) = schema.get("$ref").and_then(serde_json::Value::as_str) {
            schema = doc
                .pointer(reference.trim_start_matches('#'))
                .unwrap_or_else(|| panic!("unresolvable $ref {reference} in {doc}"));
        }
        schema
    }

    /// #70 (T7): `SymmetryRequest` is strict and machine-readable — `axis` is
    /// the `x` / `y` / `both` enum (missing names and unknown fields reject
    /// with the same text as the batch layer), `center_x` / `center_y` declare
    /// the `0.5`-multiple rule and stay optional, and `ops` declares
    /// `minItems` 1 / `maxItems` 1024 with its items `$ref`-ing the very same
    /// recursive `DrawOp` schema — sub-operations are ordinary batch ops.
    #[test]
    fn symmetry_declares_the_axis_centers_and_recursive_sub_ops() {
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"symmetry","axis":"x","ops":[{"type":"pixels","pixels":"0 0 纯黑"}]}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Symmetry(SymmetryRequest {
                ref axis,
                center_x: None,
                center_y: None,
                ref ops,
            }) if axis == "x" && ops.len() == 1
        ));
        let op: DrawOp = serde_json::from_str(
            r#"{"type":"symmetry","axis":"both","center_x":1.5,"center_y":2.0,"ops":[{"type":"line","x0":0,"y0":0,"x1":1,"y1":0,"color":"纯黑"},{"type":"symmetry","axis":"y","ops":[{"type":"rect","x0":0,"y0":0,"x1":1,"y1":1,"color":"纯黑","fill":true}]}]}"#,
        )
        .unwrap();
        assert!(matches!(
            op,
            DrawOp::Symmetry(SymmetryRequest {
                ref axis,
                center_x: Some(cx),
                center_y: Some(cy),
                ref ops,
            }) if axis == "both" && cx == 1.5 && cy == 2.0
                && matches!(&ops[1], DrawOp::Symmetry(_))
        ));

        // An unknown field is rejected with exactly the single-request error
        // text at both layers, including inside a nested sub-operation.
        let single = serde_json::from_value::<SymmetryRequest>(serde_json::json!({
            "axis": "x", "ops": [{"type": "pixels", "pixels": "0 0 纯黑"}], "center": 1.0
        }))
        .unwrap_err()
        .to_string();
        let batch = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "symmetry", "axis": "x", "ops": [{"type": "pixels", "pixels": "0 0 纯黑"}], "center": 1.0
        }))
        .unwrap_err()
        .to_string();
        assert!(single.contains("unknown field"), "{single}");
        assert_eq!(batch, single);
        let nested = serde_json::from_value::<DrawOp>(serde_json::json!({
            "type": "symmetry", "axis": "x",
            "ops": [{"type": "line", "x0": 0, "y0": 0, "x1": 1, "y1": 0, "color": "纯黑", "width": 2}]
        }))
        .unwrap_err()
        .to_string();
        assert!(nested.contains("unknown field"), "{nested}");

        let schema = serde_json::to_value(schemars::schema_for!(SymmetryRequest)).unwrap();
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let axis = &schema["properties"]["axis"];
        assert_eq!(axis["type"], "string", "{axis}");
        assert_eq!(
            axis["enum"],
            serde_json::json!(["x", "y", "both"]),
            "{axis}"
        );
        for name in ["center_x", "center_y"] {
            let field = &schema["properties"][name];
            assert_eq!(
                field["type"],
                serde_json::json!(["number", "null"]),
                "{name}: {field}"
            );
            let description = field["description"].as_str().unwrap_or_default();
            assert!(description.contains("0.5"), "{name}: {description}");
            assert!(
                description
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{4FFF}').contains(&c)),
                "{name}: {description}"
            );
        }
        let ops = &schema["properties"]["ops"];
        assert_eq!(ops["minItems"], 1, "{ops}");
        assert_eq!(ops["maxItems"], MAX_BATCH_OPS, "{ops}");
        // The recursion rides a `$ref`: the items schema resolves to the very
        // same `DrawOp` variant list the batch publishes.
        let items = &ops["items"];
        assert!(
            items.get("$ref").is_some(),
            "ops.items must ride a $ref: {items}"
        );
        let resolved = resolve_schema(&schema, items);
        assert_eq!(
            resolved["oneOf"].as_array().expect("oneOf").len(),
            18,
            "{resolved}"
        );
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|item| item.as_str().expect("required name"))
            .collect();
        required.sort_unstable();
        assert_eq!(required, ["axis", "ops"], "{schema}");
    }

    /// #70 (T7): the `symmetry` sub-operations share every batch budget — the
    /// `pixels` byte and stamp totals, the per-`grid` expansion cap and the
    /// shared `grid` / `sprite` non-skip total all count the children, and the
    /// offenders are named in the nested `（symmetry）的子操作第 k 步` wording.
    #[test]
    fn symmetry_children_share_the_pixels_and_grid_budgets() {
        fn symmetry(children: Vec<DrawOp>) -> DrawOp {
            DrawOp::Symmetry(SymmetryRequest {
                axis: "x".into(),
                center_x: None,
                center_y: None,
                ops: children,
            })
        }
        fn pixels(text: String) -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels: text,
                brush: None,
            })
        }
        fn grid(rows: Vec<String>) -> DrawOp {
            DrawOp::Grid(GridRequest {
                x: 0,
                y: 0,
                legend: BTreeMap::new(),
                rows,
                scale: None,
                flip_x: false,
                flip_y: false,
            })
        }
        fn matrix(rows: usize, cols: usize, fill: char) -> Vec<String> {
            (0..rows).map(|_| fill.to_string().repeat(cols)).collect()
        }

        // A child `pixels` payload counts toward the aggregate stamp budget:
        // MAX_STAMPS stamps inside the scope plus one outside crosses it.
        let full = "0 0 H2 ".repeat(MAX_STAMPS);
        let err = parse_batch_pixels(&[symmetry(vec![pixels(full)]), pixels("0 0 H2".into())])
            .unwrap_err();
        assert!(
            matches!(&err, BatchPixelsBudget::Stamps(total) if *total == MAX_STAMPS + 1),
            "{err:?}"
        );

        // An oversized `grid` child is named by its nested step label.
        let err = check_grid_budget(
            &[symmetry(vec![
                grid(matrix(128, 128, 'a')),
                grid(matrix(128, 129, 'a')),
            ])],
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(
            matches!(
                &err,
                BatchGridBudget::SingleGrid {
                    step,
                    rows: 128,
                    cols: 129,
                } if step == "第 1 步（symmetry）的子操作第 2 步"
            ),
            "{err:?}"
        );

        // Children share the batch non-skip total: three full grids nested in
        // one scope plus one outside sum to exactly 65,536, and a fifth grid
        // child crosses the cap at its own position.
        let full = || grid(matrix(128, 128, 'a'));
        assert!(
            check_grid_budget(
                &[symmetry(vec![full(), full(), full()]), full()],
                &BTreeMap::new()
            )
            .is_ok()
        );
        let err = check_grid_budget(
            &[
                symmetry(vec![full(), full(), full(), full(), full()]),
                full(),
            ],
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(
            matches!(&err, BatchGridBudget::Units(total) if *total == 5 * 16_384),
            "{err:?}"
        );
    }

    /// #70 (T7): `symmetry` nesting stops at [`MAX_SYMMETRY_DEPTH`] — the top
    /// level is depth 1, one nested scope is depth 2, and a third level
    /// rejects the batch in the pre-execution pass, naming the nested step —
    /// while the expanded step count puts every child into the shared
    /// `MAX_BATCH_OPS` cap.
    #[test]
    fn symmetry_depth_stops_at_two_and_expanded_steps_count_every_child() {
        fn symmetry(children: Vec<DrawOp>) -> DrawOp {
            DrawOp::Symmetry(SymmetryRequest {
                axis: "x".into(),
                center_x: None,
                center_y: None,
                ops: children,
            })
        }
        fn pixels() -> DrawOp {
            DrawOp::Pixels(DrawPixelsRequest {
                pixels: "0 0 纯黑".into(),
                brush: None,
            })
        }

        // Two levels are legal; a third level is named by its nested label.
        let depth_two = vec![symmetry(vec![symmetry(vec![pixels()])])];
        assert!(check_symmetry_depth(&depth_two).is_ok());
        let depth_three = vec![symmetry(vec![symmetry(vec![symmetry(vec![pixels()])])])];
        let err = check_symmetry_depth(&depth_three).unwrap_err();
        assert!(err.contains("symmetry 嵌套过深"), "{err}");
        assert!(err.contains("不能超过 2 层"), "{err}");
        assert!(err.contains("第 3 层"), "{err}");
        assert!(
            err.contains("第 1 步（symmetry）的子操作第 1 步（symmetry）的子操作第 1 步"),
            "{err}"
        );
        assert!(err.contains("执行前整批拒绝"), "{err}");

        // The expanded count walks the whole tree in execution order.
        assert_eq!(expanded_op_count(&[pixels(), pixels(), pixels()]), 3);
        assert_eq!(
            expanded_op_count(&[symmetry(vec![pixels(), symmetry(vec![pixels(), pixels()])])]),
            5
        );
    }
}
