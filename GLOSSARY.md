# PixelDraw

A local MCP server that lets an AI draw pixel art and bead patterns with explicit pixel coordinates on a constrained MARD palette. These are the project's domain terms; use them in tool names, issues and docs.

## Language

**豆子（bead）**:
画布一格上实际要放的 MARD 色号实体；拼豆图纸按它逐格标注与计数。
_Avoid_: 像素点, 颜色, pixel

**空格（empty cell）**:
没有放豆的格子，没有色号、不参与图纸计数；与放着 H2 白豆的格子是两件事。
_Avoid_: 透明格, 空白, 背景

**像素圆（pixel circle）**:
用格子拼出的圆，尺寸按直径表达、位置按占据方形的左上角锚定；与数学圆不同，它的顶端是一段平台而不是一个点。
_Avoid_: 圆形图元, circle 轮廓, 正圆

**直径（diameter）**:
像素圆占用的格子数，同时也是它占据的方形范围的边长；奇数直径有正中一格，偶数直径没有。
_Avoid_: 半径, radius, 圆宽

**椭圆尺寸（ellipse extent）**:
像素椭圆水平与垂直两个方向各自占用的格子数（宽度、高度），取代半轴表达；宽高相等时就是像素圆。
_Avoid_: 半轴, rx, ry, 轴长

**格心（cell center）**:
一个格子的整数坐标中心 `(x, y)`；直线、三角形、多边形、曲线等图元的顶点均直接锚定在格心上，保证填充与描边严格对齐且无半格偏移。
_Avoid_: 像素中心, 格中点, 格角

**外接矩形（bounding box）**:
图元占据的矩形范围，用左上角 `(x, y)` 与宽高表达（像素菱形等都按它锚定与定尺寸）；宽高是 ≥ 1 的整数，奇数与偶数都支持。
_Avoid_: 半轴, 中心锚定, rx, ry

**像素菱形（pixel diamond）**:
用格子拼出的菱形，位置与尺寸按外接矩形（左上角 + 宽高）表达，顶点锚定四边（奇边 1 格尖端、偶边 2 格尖端，四边全触达）；填充严格左右、上下及转置对称且轮廓无 L 形拐角，`fill: false` 取该填充的 1 格轮廓。
_Avoid_: 斜方块, 钻石, 旋转正方形

**字符点阵（grid）**:
把字符矩阵逐格展开写入画布的操作：`legend` 把单字符映射到规范化色号或 `-`，`.` 跳过不改写、`-` 清为空格，可整格放大与翻转；是精细局部的首选表达。
_Avoid_: ASCII 画, 文字图, 网格预览

**图块（sprite）**:
请求内定义、可按名反复摆放的字符点阵模板，可旋转、翻转、逐格放大并做局部图例改写；模板只在当次调用内有效，不写入画布状态（ADR-0001）。
_Avoid_: 图章, 印章, 素材库, 贴纸

**规范化色号（canonical bead code）**:
写入时一次性解析并存储的 MARD 色号（如 `H2`、`F2`），是占用信息与图纸的唯一真源，不从 RGB 反查；长期稳定身份是 `(pack_id, color_idx)` 序号对（如 H2 = (1, 185)），中文名与色号都只是可读别名。
_Avoid_: 颜色索引, color id, 调色板下标

**色卡包（palette pack）**:
外置 JSON 定义的一套冻结豆色（`pack_id`、包内序号、中文名、`#RRGGBB`），图纸只引用 `(pack_id, color_idx)`、不内嵌完整色卡；当前唯一为 mard-221（`pack_id = 1`，序号 `1..=221` 永久冻结、严禁重编），其定义哈希即 `palette_sha256`。
_Avoid_: 色表, 调色板, palette mode

**BFP1 数据包（BFP1 data pack）**:
`.bfp` 成品文件——只含尺寸、色卡包引用与局部色表索引的紧凑二进制豆子矩阵，确定性规范化编码使同一最终画面逐字节一致；不含 RGB、中文名与完整色卡。
_Avoid_: 图片导出, 二进制图, PNG 替代

**canvas_sha256**:
对最终格子矩阵（行优先 `(pack_id, color_idx)`）的规范化 SHA-256 去重哈希，忽略背景色、编码方式与局部下标；两张逐格一致的图纸必然得到同一哈希。
_Avoid_: 文件哈希, 图片指纹, bfp_sha256

**作画日志（session log）**:
从 `create_canvas` 起只追加、永不截断的会话过程记录（JSONL，导出为 `.bflog.jsonl.zst`）：header 锁定版本与色卡包，每步记规范化参数与 `after_sha256`；被撤回的绘制永远保留。
_Avoid_: undo 历史, 操作录像, 草稿

**verify-log**:
离线 CLI 子命令 `pixeldraw verify-log`，从零重放作画日志并逐项核对哈希（可与 `.bfp` 交叉核对），版权举证与回归复现的入口；不是 MCP 工具。
_Avoid_: 校验工具, verify_log 工具, 在线验证

**初始铺色（initial fill）**:
`create_canvas` 的 `background` / `background_color` 决定的初始格子内容：white 铺 H2 白豆、empty 留空格、`background_color` 铺指定色豆；之后就是普通格子，画布不记忆任何底色。
_Avoid_: 底色, 底图, 背景填充

**区域（region）**:
画布上一个含首尾端点的矩形格子范围。
_Avoid_: 选区, selection, 选框, 范围

**搬运（transplant）**:
把一个区域的内容原样写到另一个位置的动作；现行只有复制一种，每次调用自带源矩形（ADR-0001）。
_Avoid_: 拖拽, 位移, 拖动

**复制（copy）**:
搬运时保留源区域；目标默认整块写入（空格也写入），`skip_empty` 为 true 时透明叠加、只复制非空豆子。
_Avoid_: 粘贴, 图章, 复制粘贴

**换色（replace color）**:
把画布或一个区域内某个色号（或空格）的全部格子改写成另一目标，或用 `map` 一次批量映射多组「源色→新色」的动作；单遍原子替换、不串色，不保存任何状态。
_Avoid_: 批量改色, 调色, recolor

**镜像复制（mirror）**:
把源区域沿镜像中轴复制到轴线另一侧的动作，源区域一律保留（不是原地翻转）；每次调用自带源区域。
_Avoid_: 翻转, flip, 原地镜像

**外轮廓（outline）**:
紧贴主体豆子外缘、1 格宽的描边圈：把等于外部底色且紧邻主体的格子改写为描边色，只包一圈、不连锁蔓延。
_Avoid_: 描边扩散, 光环, 自动描边加粗

**对称（symmetry）**:
对称绘制作用域：作用域内子操作写入的每一格（含清为空格）都同步写到对称位置，画一半（或一个象限）即可得到整幅。
_Avoid_: 镜像复制, 旋转对称, 对称轴工具

**感知色差匹配（match colors）**:
按 `#RRGGBB` 目标色在当前色表中挑选最接近 MARD 色号的只读查询，以 Oklab 感知色差 `Δ` 由近到远排序（0 为精确命中、越小越接近）。
_Avoid_: 取色器, 吸管, RGB 量化

**低频色号参考（low-frequency bead reference）**:
摘要里对仅出现 1–3 颗的色号给出的温和提示，仅供参考、不强制合并，高光/点缀等有意用色请保留。
_Avoid_: 杂色告警, 异常检测, 去噪

**撤回（undo）**:
单向的绘制历史回退：一次成功且有写入的 `draw_batch` 记 1 步，最多保留 16 步，撤回即丢弃、无法恢复。撤回只回退画布、与作画日志解耦——被撤回的绘制仍保留在日志里（见作画日志）。
_Avoid_: 恢复, replay, 撤销栈

**拼豆图纸（pattern sheet）**:
逐格标注规范化色号、带四边 1 基序号与计数线的可打印图纸。
_Avoid_: 图纸导出, chart, 网格图
