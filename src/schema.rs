use rmcp::schemars;
use serde::Deserialize;

use crate::canvas::PixelUpdate;

pub(crate) const MAX_PIXEL_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_STAMPS: usize = 65_536;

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

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct CreateCanvasRequest {
    /// 图纸宽度（像素），范围 1..=128
    pub(crate) width: u32,
    /// 图纸高度（像素），范围 1..=128
    pub(crate) height: u32,
    /// 色表模式：`24`、`144` 或 `221`。省略则默认 `221`。创建后锁定，绘制中途不可更改。
    #[serde(default)]
    pub(crate) palette: Option<String>,
    /// 背景：white（默认，H2 白豆）或 empty（空格，不放豆）。
    #[serde(default)]
    pub(crate) background: Background,
    /// 可选背景颜色（当前色表的中文名或 MARD 色号）。省略则沿用 background。指定后整张铺该色豆，并记为当前背景色。不能与 background 为 empty 同时使用。
    #[serde(default)]
    pub(crate) background_color: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub(crate) struct ListColorsRequest {
    /// 未创建图纸时指定要列出的色表：`24`、`144` 或 `221`，默认 `221`。已有图纸时忽略此参数，列出当前锁定色表。
    #[serde(default)]
    pub(crate) palette: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct DrawPixelsRequest {
    /// 全部像素写成一个字符串：`x y 颜色` 三元组，可用空格或换行分隔。例如 `0 0 正红 0 1 纯黑`。最多 1 MiB（1048576 字节）、65536 个落点。任一非法则整批拒绝。
    pub(crate) pixels: String,
    /// 笔刷大小：`1`、`2`、`4` 或 `8`，默认 `1`。落点必须对齐到笔刷网格，并一次涂满 size×size 方块。
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct DrawLineRequest {
    /// 起点 X，必须在图纸范围内
    pub(crate) x0: u32,
    /// 起点 Y
    pub(crate) y0: u32,
    /// 终点 X
    pub(crate) x1: u32,
    /// 终点 Y
    pub(crate) y1: u32,
    /// 颜色（当前色表的中文名或 MARD 色号）
    pub(crate) color: String,
    /// 线宽笔刷：1、2、4 或 8，默认 1。按画笔大小加粗，不要求网格对齐。
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct DrawRectRequest {
    /// 对角起点 X（可大于 x1，自动归一化）
    pub(crate) x0: u32,
    /// 对角起点 Y
    pub(crate) y0: u32,
    /// 对角终点 X
    pub(crate) x1: u32,
    /// 对角终点 Y
    pub(crate) y1: u32,
    /// 颜色
    pub(crate) color: String,
    /// true 为填充，false 为描边
    pub(crate) fill: bool,
    /// 描边时的线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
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
    /// 颜色
    pub(crate) color: String,
    /// true 为填充，false 为描边
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawCircleRequest {
    /// 占据方形的左上角 X，必须在图纸内；右侧超出部分裁剪
    pub(crate) x: u32,
    /// 占据方形的左上角 Y，必须在图纸内；下方超出部分裁剪
    pub(crate) y: u32,
    /// 直径（格子数），必须 ≥ 1；超过 512 按 512。圆占据 diameter×diameter 格
    pub(crate) diameter: u32,
    /// 颜色
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawEllipseRequest {
    /// 占据矩形的左上角 X，必须在图纸内；右侧超出部分裁剪
    pub(crate) x: u32,
    /// 占据矩形的左上角 Y，必须在图纸内；下方超出部分裁剪
    pub(crate) y: u32,
    /// 宽度（格子数），必须 ≥ 1；超过 512 按 512
    pub(crate) width: u32,
    /// 高度（格子数），必须 ≥ 1；超过 512 按 512。宽高相等时与同直径的圆逐格相同
    pub(crate) height: u32,
    /// 颜色
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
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
    /// 颜色
    pub(crate) color: String,
    /// true 为填充，false 为该填充的 1 格轮廓
    pub(crate) fill: bool,
    /// 描边线宽笔刷 1/2/4/8，默认 1；填充时忽略
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct DrawCurveRequest {
    /// 路径点列表，每项为 [x, y]，至少 2 个点，且都必须在图纸内。
    /// 2 点画直线；3 点为二次贝塞尔（中点为控制点）；4 点为三次贝塞尔（中间两点为控制点）；5 点及以上为过点平滑样条（Catmull-Rom，曲线经过每个点）。
    pub(crate) points: Vec<[u32; 2]>,
    /// 颜色
    pub(crate) color: String,
    /// 线宽笔刷 1/2/4/8，默认 1。从落点向右下扩展 N×N（与 draw_pixels 一致），坐标不必对齐网格。
    #[serde(default)]
    pub(crate) brush: Option<u32>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub(crate) struct UndoRequest {
    /// 撤回步数，默认 1。每次成功的绘制工具调用记为一步；draw_batch 整批记为一步。
    #[serde(default)]
    pub(crate) steps: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct FloodFillRequest {
    /// 种子点 X，必须在图纸范围内
    pub(crate) x: u32,
    /// 种子点 Y
    pub(crate) y: u32,
    /// 填充颜色；替换与种子点相连的同色号区域（四连通），空格与白豆分开处理；可用 - 清为空格
    pub(crate) color: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct FillBackgroundRequest {
    /// 背景颜色（当前色表的中文名或 MARD 色号）。覆盖整张图纸的每一个格子。
    pub(crate) color: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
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

/// One drawing step inside `draw_batch`. Discriminated by `type`.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DrawOp {
    /// 直线
    Line {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        color: String,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 矩形，fill 为 true 填充、false 描边
    Rect {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        color: String,
        fill: bool,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 三角形
    Triangle {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        color: String,
        fill: bool,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 圆。左上角 (x,y) 与直径 diameter（≥1，超过 512 按 512）
    Circle {
        x: u32,
        y: u32,
        diameter: u32,
        color: String,
        fill: bool,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 椭圆。左上角 (x,y)，宽 width、高 height（≥1，超过 512 按 512）
    Ellipse {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        color: String,
        fill: bool,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 像素菱形。中心格 (cx, cy) 与菱形半轴 rx、ry（宽高为 2*r+1，超过 255 按 255）
    Diamond {
        cx: u32,
        cy: u32,
        rx: u32,
        ry: u32,
        color: String,
        fill: bool,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 曲线：points 为 [x,y] 列表；2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点过点平滑样条
    Curve {
        points: Vec<[u32; 2]>,
        color: String,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 油漆桶
    FloodFill { x: u32, y: u32, color: String },
    /// 填充背景：用 color 覆盖每一个格子，强行替换已有内容
    FillBackground { color: String },
    /// 移动区域：源矩形整块搬到目标，源区域改回当前背景色
    MoveRegion {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        #[serde(default)]
        dx: Option<i32>,
        #[serde(default)]
        dy: Option<i32>,
        #[serde(default)]
        tx: Option<i32>,
        #[serde(default)]
        ty: Option<i32>,
    },
    /// 复制区域：源矩形整块覆盖目标，源区域保留
    CopyRegion {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        #[serde(default)]
        dx: Option<i32>,
        #[serde(default)]
        dy: Option<i32>,
        #[serde(default)]
        tx: Option<i32>,
        #[serde(default)]
        ty: Option<i32>,
    },
    /// 与 draw_pixels 相同的点阵/方块笔刷落点
    Pixels {
        pixels: String,
        #[serde(default)]
        brush: Option<u32>,
    },
    /// 小图形。左上角 (x,y)，scale 1–8 默认 1；face 仅骰子面
    Motif {
        name: String,
        x: u32,
        y: u32,
        color: String,
        #[serde(default, deserialize_with = "deserialize_motif_scale")]
        #[schemars(with = "u32", range(min = 1, max = 8))]
        scale: Option<u32>,
        #[serde(default, deserialize_with = "deserialize_motif_face")]
        #[schemars(with = "u32", range(min = 1, max = 6))]
        face: Option<u32>,
    },
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct DrawBatchRequest {
    /// 有序绘制操作；按数组顺序执行。任一步失败则整批拒绝、画布不变。最多 256 步。
    pub(crate) ops: Vec<DrawOp>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct SaveImageRequest {
    /// 可选文件名，例如 `cat.png`，不填则按时间戳自动命名，重名时最多尝试 100 个数字后缀。不覆盖已有文件。仅允许 ASCII 字母、数字、点、下划线和连字符；禁止路径、空名、尾点及 Windows 设备名，补全 .png 后最多 200 字节。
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(matches!(op, DrawOp::FillBackground { color } if color == "正红"));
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
            DrawOp::Circle {
                x: 1,
                y: 2,
                diameter: 8,
                fill: false,
                ..
            }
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
            DrawOp::Diamond {
                cx: 4,
                cy: 5,
                rx: 0,
                ry: 3,
                fill: false,
                ..
            }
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
            DrawOp::Motif {
                ref name,
                x: 4,
                y: 5,
                face: Some(1),
                scale: None,
                ..
            } if name == "骰子面"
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
            DrawOp::Motif {
                face: Some(6),
                scale: Some(1),
                ..
            }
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
}
