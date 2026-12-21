# PixelDraw

这个项目是使用 AI 绘制像素图。区别于直接文生图，本项目采用强约束的 MCP 工具进行绘制。AI 将绘制指令发送给 MCP 工具，MCP 工具生成并返回像素图。

开发语言使用 Rust。

## 绘制方式

不要直接文生图。必须通过 MCP 工具绘制。**推荐单轮对话多步出图：`match_colors` / `list_colors` 定精简色盘 → `create_canvas`（可带首轮 `ops` 与 `sprites` 模板）铺底与主体 → `draw_batch` 补色块与细节（按需 `preview: "grid"` 自查坐标）→ `save_image` 导出。多笔请用 `draw_batch` 一次提交（原子、顺序执行、只回最终预览）；不要并行调用多个绘制工具。精细局部优先 `grid` / `sprite`，大面积用图元，零星调整用 `pixels`。**

拼豆风格：使用干净的扁平色块（flat shading），克制总色数，避免抖动和无意义的零散单颗豆子；精细局部优先 `grid` / `sprite`，大块面优先 `polygon` / `rounded_rect` / `curve`（fill 闭合填充），对称结构用 `symmetry` / `mirror`，外缘用 `outline` 自动包边。

`tools/list` 恰好 6 个工具：

1. `match_colors({ colors, palette?, top_k? })` 感知色差匹配（纯只读）：给一批十六进制目标色，按 **Oklab** 感知色差 `Δ` 在当前色卡包中由近到远返回最接近的 MARD 色号、中文名、真实 `#RRGGBB` 与 `Δ`（0 为精确命中、越小越接近；等距候选按色卡包既有顺序稳定排序）。`colors` 为 1 到 64 个十六进制色值，形如 `#FF8800` 或 `ff8800`（可带 `#`、忽略首尾空白、6 位 ASCII 十六进制、大小写混写）；拒绝 3 位简写、8 位含透明度、非法字符与空字符串，多个非法项一次聚合报错（带 1 基序号与原值，最多列前 10 条）。`palette` 只接受 `"221"`（唯一支持的 mard-221 色卡包，`pack_id=1`），可省略（省略即 mard-221），未创建图纸时生效；显式传入已废弃的 `"24"` / `"144"` 或其他值返回清晰的工具错误、绝不静默回退；已有图纸时忽略此参数、按画布锁定的色卡包匹配并在首行注明。`top_k` 为每个输入色的候选数，1 到 10、默认 3，超过色卡包长度时截断，`0` 或超范围整次拒绝。不改画布与 undo 历史。
2. `list_colors({ palette?, series? })` 查色（纯只读）：每行为「中文名 色号 #RRGGBB」。已创建图纸时列出该图纸锁定的色卡包（并注明已锁定）；未创建时可传 `palette`（只接受 `"221"`，即 mard-221 色卡包，可省略；显式传 `"24"` / `"144"` 报清晰工具错误）。可选 `series` 只列出一个 MARD 色系（合法值 A、B、C、D、E、F、G、H、M，忽略首尾空白、大小写不敏感），非法值返回工具错误并列出合法色系。**只在需要查色时调用，不是作画必经步骤。**
3. `create_canvas({ width, height, palette?, background?, background_color?, ops?, sprites?, preview?, context? })` 创建图纸并锁定色卡包：宽和高为像素数，范围 `1..=128`。`palette` 只接受 `"221"`（唯一支持的 mard-221 色卡包，`pack_id=1`），可省略，**创建时锁定**、绘制中途不可更改，要换色卡包请重新 `create_canvas` 覆盖；显式传 `"24"` / `"144"` 等已废弃值返回清晰的工具错误。`background` 默认 `white`（H2 白豆），可选 `empty`（空格，不放豆；像素画导出透明、不计豆数）。`background_color` 为当前色卡包的中文名或 MARD 色号：整张铺该色豆（只是初始铺色，画布不记忆背景色），与 `background: empty` 互斥；颜色非法时不创建、不覆盖已有图纸。可选 `ops` 携带首轮绘制（与 `draw_batch` 的 `ops` 同构，1 到 1024 步按顺序原子执行，任一步非法整次失败、不覆盖已有图纸与历史）；初始 `ops` 就是初始画面，undo 从 0 步开始。可选 `sprites` 传入请求级模板（与 `draw_batch` 同构）。可选 `preview` 取 `pixel`（8 倍 PNG）/ `grid`（带 1px 细网格线与外围 0 基坐标标注的 PNG）/ `none`（只回文本）：带 `ops` 时省略默认 `pixel`，未传 `ops` 且省略只回文本。可选 `context` 传私有创作上下文（如 `model`、`prompt`、`note`；键为字符串，值可以是字符串、数字、布尔、数组等任意 JSON）：只写入作画日志的 header 行、不参与绘制与重放。带 `ops` 时成功文本内含画布摘要。
4. `draw_batch({ ops, sprites?, preview? })` 批量有序绘制：多笔合并进一次提交、按顺序原子执行、只回最终结果。`ops` 每项以 `type` 区分 **18 种操作**（契约见下节）：`pixels` / `line` / `rect` / `triangle` / `circle` / `ellipse` / `diamond` / `curve` / `grid` / `polygon` / `rounded_rect` / `flood_fill` / `replace_color` / `copy_region` / `mirror` / `outline` / `sprite` / `symmetry`。任一步非法（含颜色非法）整批拒绝、画布不变；成功且有写入时整批记 1 步 undo。执行前预校验并聚合报错：最多列前 10 条带步骤序号的错误（更多时文末注明总数），未知色号附最接近的候选。可选 `sprites` 为请求级模板字典（最多 64 个，只在本次调用内有效）。可选 `preview` 取 `pixel`（默认）/ `grid` / `none`。成功文本内含画布摘要。
5. `undo({ steps? })` 撤回绘制步骤：`steps` 必须是 ≥ 1 的整数（`0` 报错），省略默认 1；超出可用步数时撤回全部可用步骤，没有可撤回步骤时返回工具错误。每次有写入的 `draw_batch` 记 1 步，`create_canvas` 的初始 `ops` 不计步并清空历史；undo 历史最多保留 16 步（更早的步骤被挤掉）。**单向历史：撤回后无法再恢复（没有 redo）。**返回撤回后的 8 倍预览图。
6. `save_image({ dir, filename?, output?, return_preview?, show_brand? })` 导出当前画布快照，不覆盖已有文件；`dir` 为**必填**保存目录（相对路径或绝对路径，目录不存在时自动创建，禁止空字符串或纯空白）：首次调用必须直接传入最终目标目录，严禁先存到其他目录再重复导出或手工复制文件造成两处重复落盘（需要多种产物请单次使用 `output: "both"` / `"all"`）；传入相对路径时以「`--output-dir` → 客户端工作空间根目录（MCP `roots`）→ `./output`」为基准解析（例如 `"output"` 或 `"."`），传入绝对路径时直接保存到该目录；`filename` 仍只接受文件名、不接受路径。`output` 有五种：`bfp`（**默认**，写出 `.bfp` 数据三件套）/ `pixel`（按尺寸动态最近邻放大的像素画 PNG：目标长边 ≤ 1024px，整数倍 `8..=32×`）/ `pattern`（拼豆图纸：四边 1 基序号、逐格 MARD 色号、居中 5/10 格计数线——5 格黑色 2px、10 格红色 4px（紧凑小格 `cell < 30` 回退 2px）、外框黑色 2px，52 格 `1+50+1`、104 格 `2+100+2`、色号与数量图例）/ `both`（放大像素画 + 图纸，第二张文件名在扩展名前加 `-pattern`）/ `all`（三件套 + 两张 PNG 共五份、共享主干名）。**默认出图均使用放大倍率的像素图，如果不是用户明确要求，请不要自行生成或输出 `1×` 像素原图。**三件套为 `<stem>.bfp`（BFP1 数据包）+ `<stem>.bflog.jsonl.zst`（zstd 压缩的会话作画日志）+ `<stem>.manifest.json`（伴随清单）；空格留白不计数，H2 是白豆。`return_preview` 控制回传预览、与 `output` 独立：`pixel`（默认，只附带 1 张与落盘倍率一致的动态放大像素画 PNG：`8..=32×`、目标长边 ≤ 1024px，绝不回传拼豆图纸）/ `all`（附带本次 `output` 导出的全部 PNG；`output=bfp` 时导出物不含 PNG、也就一张都不附带）/ `none`（只返回保存路径与统计文本，不编码任何响应侧 PNG）。`show_brand`（布尔，默认 `true`）控制是否在拼豆图纸右上角显示「关注」徽标与「豆图工坊」标识（仅影响 `pattern` / `both` / `all`；**如果不是用户明确指出来，请不要取消右上角的标识**）。文件名只接受 ASCII 字母、数字、点、下划线和连字符；禁止路径、空名、尾点、空主干名（`.png`、`..png`）、以 `.` 或 `-` 开头的名字（`.a.png`、`-a.png`）与 Windows 设备名，补全派生扩展名后每个文件名最多 200 字节；`cat`、`cat.png`、`cat.PNG`、`COM0.png`、`LPT10.png` 合法。可省略扩展名，或带与所选 `output` 匹配的扩展名（如 `.bfp` / `.png`，大小写不敏感，不匹配即拒绝）。省略 `filename` 时按时间戳自动命名，重名最多重试 100 个数字后缀，`-k` 统一插在派生后缀之前（`pixeldraw-<ts>-<k>.bfp` / `pixeldraw-<ts>-<k>.bflog.jsonl.zst` / `pixeldraw-<ts>-<k>.manifest.json` / `pixeldraw-<ts>-<k>.png` + `pixeldraw-<ts>-<k>-pattern.png`，绝不出现 `-pattern-<k>`）。成功文案里的模式名为小写 `output=bfp|pixel|pattern|both|all`；含 `.bfp` 导出时成功文本附 `canvas_sha256`、`bfp_sha256`、`log_sha256`。每个文件独立原子保存；多文件并非事务，中途失败会列出已保存文件。成功文本含已用颜色数、总豆子数与（若有）低频色号参考。

## `.bfp` 数据三件套、作画日志与 `verify-log`

- **BFP1 数据包 `<stem>.bfp`**：成品豆子矩阵的紧凑二进制（确定性规范化编码，同一最终画面逐字节一致），不含 RGB、中文名与完整色卡，只引用色卡包 ID 与包内序号，供下游离线还原与实时渲染。
- **作画日志 `<stem>.bflog.jsonl.zst`**：从 `create_canvas` 起只追加、永不截断的会话过程日志（UTF-8 + LF 的 JSONL，导出时 zstd 压缩），与 `undo` 的 16 步上限完全解耦——被撤回的绘制永远保留，`undo` 行记实际生效步数；header 锁定 `pixeldraw_version`、`git_commit` 与色卡包（含 `palette_sha256`），每步记规范化参数与 `after_sha256`。导出不清空内存日志，继续绘制后再另存的新日志仍含完整历史。
- **伴随清单 `<stem>.manifest.json`**：记录 `canvas_sha256`、`bfp_sha256`、`log_sha256`、尺寸、色卡包、豆子计数与版本信息，`bfp_file` / `log_file` 指向本次实际落盘的文件名。
- **`pixeldraw verify-log <log-path> [--bfp <bfp-path>]`**：离线 CLI 子命令（不是 MCP 工具），从零重放作画日志、逐行核对 `after_sha256` 与最终 `canvas_sha256`，可选交叉核对 `.bfp` 字节哈希与解码矩阵；全部通过退出码 0，任一失败退出码 1 并指出原因（篡改定位到首个分叉的 `seq`）。接受未压缩 `.bflog.jsonl` 与 zstd 形态（按魔数识别）。
- **纯本地定位不变**：stdio MCP 服务，零网络监听、零数据库凭证；`verify-log` 只读本地文件、不读工作目录。

## mard-221 色卡包（唯一）

标准 MARD A–H + M 全套 221 色（不含 P/Q/R/T/Y/ZG），是唯一支持的色卡包 `mard-221`（`pack_id = 1`，包内序号 `1..=221` 永久冻结、严禁重编）。名称与 HEX 来自 <https://beiyapd.com/zh-CN/bead-tools#mard>，定义固化为外置色卡包文件 `assets/mard-221.json`（编译期内嵌为唯一真源）；`palette_sha256` 为归一化行尾后 JSON 文本字节的 SHA-256：`a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a`。旧的 MARD 24 / 144 色表模式已移除：显式传入 `"24"` / `"144"` 会收到清晰的工具错误，绝不静默回退。

色号与 HEX 不再内联在本文件里，按需查询：

- `list_colors`：列出当前色卡包（可按 `series` 过滤 A、B、C、D、E、F、G、H、M 色系），每行「中文名 色号 #RRGGBB」；
- `match_colors`：按 `#RRGGBB` 目标色做感知匹配，在当前色卡包中返回最接近的 MARD 色号、中文名、真实 `#RRGGBB` 与 Oklab 感知色差 `Δ`（`top_k` 可调候选数）。

## 18 种 `ops` 的行为契约

`draw_batch` 的 `ops` 与 `create_canvas` 的初始 `ops` 完全同构。所有 `color` 接受当前锁定色表的中文名或 MARD 色号；`-` 清为空格（不是 H2 白豆）；空格与 H2 白豆分开处理；`ops` 不接受 `#RRGGBB` 直接输入，颜色非法时整批拒绝。

- `pixels`：`pixels` 为 `x y 颜色` 三元组文本（空格或换行分隔，如 `0 0 正红 0 1 纯黑`），`brush?` 加粗。单个 `pixels` 载荷最多 1 MiB（1048576 字节）、65536 个落点。
- `line`：`x0, y0, x1, y1, color, brush?` 等步长对称像素直线（步长差 ≤ 1、无 L 形拐角、方向无关、全斜率水平镜像对称）。
- `rect`：`x0, y0, x1, y1, color, fill, brush?` 矩形；`fill: true` 填充、`false` 描边。对角两点含端点，反序自动归一化。
- `triangle`：三顶点 `x0, y0, x1, y1, x2, y2, color, fill, brush?` 三角形（非共线按整数格心精确有理数求交并做最小对称对角桥接，顶点置换无关、等腰严格对称；共线退化为三条对称直线）；`fill: false` 取该填充的 1 格轮廓。
- `circle`：左上角 `(x, y)` 与直径 `diameter`（≥ 1 的整数，超过 512 按 512），占据 `diameter×diameter` 格；采用 Alois Zingl 外接矩形整数中点算法（八向对称、无 L 形拐角，`diameter=3` 为 5 格十字）。`fill: false` 取该填充的 1 格轮廓。
- `ellipse`：左上角 `(x, y)` 与宽 `width`、高 `height`（≥ 1 的整数，超过 512 按 512），占据 `width×height` 格；采用归一化 Zingl 外接矩形整数中点算法（四向与转置严格对称、四边全触达、无 L 形拐角）；宽高相等时与同直径的圆逐格相同。锚点、裁剪、`fill`、`brush` 规则与圆一致。
- `diamond`：像素菱形，左上角 `(x, y)` 与外接矩形宽 `width`、高 `height`（≥ 1 的整数，超过 512 按 512，奇数与偶数宽高都支持），顶点锚定外接矩形四边（奇边 1 格尖端、偶边 2 格尖端，四边全触达），填充严格左右、上下及转置对称且轮廓无 L 形拐角；`fill: false` 取该填充的 1 格轮廓。旧参数 `cx`、`cy`、`rx`、`ry` 已废弃，传入会报错。
- `curve`：`points` 为 `[x, y]` 列表（2 到 1024 个路径点）：2 点直线、3 点二次贝塞尔（中点为控制点）、4 点三次贝塞尔（中间两点为控制点）、≥5 点向心 Catmull-Rom 过点平滑样条（`α=0.5`，不等距点位不过冲）；采样经方向归一化、对称取整与像素完美 L 形拐角剔除。`fill: true` 把采样折线首尾闭合后按整数格心奇偶规则（含边界）填充内部并并入闭合轮廓（至少 3 个路径点，不足整次拒绝），填充忽略 `brush`；默认 `fill: false` 沿采样曲线描边。
- `grid`：字符点阵（与 `preview` 的 `grid` 网格预览互不相干）。`rows` 为按行的字符矩阵（非空；每行剔除 ASCII 空白后按 Unicode 字符计列、列数必须一致，可插入空格做视觉分组）；`legend` 把单字符映射到规范化色号或 `-`（键必须恰好是单个字符，不得重定义 `.`、`-` 或空白字符；省略则 `rows` 只允许 `.`、`-` 与被剔除的空白）。`.` 跳过不覆盖已有格子、`-` 清为空格。`x, y` 为左上角；`flip_x` / `flip_y` 先于 `scale` 翻转点阵；`scale` 为 1..=8 的逐格放大倍数（默认 1），每格铺成 `scale×scale` 实心方块，越出画布裁剪。
- `sprite`：摆放 `sprites` 模板：`name` 精确匹配本次请求 `sprites` 里定义的模板名（模板只在当次 `create_canvas` / `draw_batch` 调用内有效、不写入画布状态、不跨调用保留，见 ADR-0001/ADR-0002），以 `(x, y)` 为左上角写入。变换顺序固定：先 `rotate`（顺时针 0/90/180/270），再 `flip_x` / `flip_y`（作用于旋转后的矩阵），最后 `scale`（1..=8）逐格放大。`legend` 为局部图例覆盖（与模板 legend 同名键合并、op 侧优先）。模板与 `grid` 共用字符解析规则；未被引用的模板同样校验格式与颜色。
- `polygon`：`points` 为 `[x, y]` 顶点列（3 到 1024 个，顶点即像素格心，末点到首点自动闭合），`color, fill, brush?`。`fill: true` 按整数格心奇偶规则（含边界）填充内部（共线退化多边形返回空，自交蝴蝶结正常填充）；`fill: false` 沿顶点连线首尾闭合描边（描边可用 `brush`）。
- `rounded_rect`：对角两点 `(x0, y0)-(x1, y1)`（含端点，反序自动归一化）与圆角半径 `radius`（非负整数）：`radius` 为 0 时与同坐标、同 `fill`、同颜色的 `rect` 逐格一致；超过短边一半自动钳位到短边一半（不报错）；大于 0 时四角按直径 `min(2×radius+1, min(w, h))` 的 Zingl 像素圆弧裁出圆角（`radius=1` 在 `≥3×3` 矩形上即切去四角，满半径正方形与同边长 `circle` 逐格一致），填充严格左右、上下对称且轮廓无 L 形拐角；`fill: false` 取该填充的 1 格轮廓。
- `flood_fill`：油漆桶，种子 `(x, y)` 必须在图纸范围内；四连通替换种子点同色号区域，空格与 H2 白豆分开处理；`color` 可用 `-` 清为空格。
- `replace_color`：无状态换色，两种互斥写法——`from` 与 `to` 成对给定做单组替换，或只给非空 `map` 做批量映射（换色表）。键和值都接受中文名、MARD 色号或 `-`。多个键解析为同一源色却映射到不同新值时按冲突拒绝；单遍原子替换，`A→B、B→C` 不串色。可选含端点区域 `x0/y0/x1/y1` 必须 4 个全给或全省略（省略时作用于整张图纸，反序自动归一化，端点必须在画布内）。恒等映射或 0 格匹配不写画布、不记 undo。
- `copy_region`：复制含端点区域（反序自动归一化，源端点必须在画布内）：源矩形保留，`dx/dy` 相对位移（可负）或 `tx/ty` 目标左上角绝对坐标二选一、必须且只能给一组。`skip_empty` 默认 `false` 为目标整块覆盖（空格也覆盖），`true` 为透明叠加（只复制非空豆子）。目标矩形允许超出画布并按画布裁剪（完全裁空产生非阻塞警告且不改画布）。内容与复制结果逐格相同时不写画布、不记 undo。
- `mirror`：镜像复制（源区域一律保留，不是原地翻转）：`axis` 取 `horizontal`（沿垂直中轴把源区域镜像复制到左右另一侧，x 映射）或 `vertical`（沿水平中轴镜像复制到上下另一侧，y 映射），忽略首尾空白、大小写不敏感。可选源区域 `x0/y0/x1/y1` 必须 4 个全给或全省略（省略时 `horizontal` 取 `sx <= floor(center)` 的左半画布、`vertical` 取上半画布），端点必须在画布内。`center` 为 0.5 整数倍的镜像中轴（如 15.0 或 15.5；省略默认几何中心 `(width-1)/2.0` / `(height-1)/2.0`，奇偶宽高都对齐）：设 `center2=round(center*2)`，源格 `(sx, sy)` 映射到 `(center2-sx, sy)` 或 `(sx, center2-sy)`，越出画布的格子裁剪。`skip_empty` 默认 `true`（源空格不覆盖目标已有格子），`false` 整块覆盖；源与目标重叠时先完整快照源区域再写目标。结果无变化不写画布、不记 undo。
- `outline`：自动外轮廓描边：对扫描范围（可选区域 `x0/y0/x1/y1` 必须 4 个全给或全省略，省略时整图，端点必须在画布内）内每个格子读操作前快照，等于 `background` 且 `connectivity` 邻域（`4` 为上下左右、默认 4；`8` 含对角）内至少 1 格不等于 `background` 的格子改写为 `color`。`background` 为视为「外部底色」的格目标（中文名、MARD 色号或 `-` 空格，默认 `-`；白豆底可传 H2——只有等于它且紧邻主体的格子才会被描边改写）。两阶段写入只包 1 格宽、绝不连锁蔓延；邻域判定读操作前整图快照、只避开画布越界。`color` 为 `-` 时把描边格清为空格。
- `symmetry`：对称绘制作用域：`axis` 取 `x`（沿垂直中轴左右对称）、`y`（沿水平中轴上下对称）或 `both`（四向对称），忽略首尾空白、大小写不敏感。`center_x` / `center_y` 为 0.5 整数倍中轴（省略默认几何中心 `(width-1)/2.0` / `(height-1)/2.0`）：写入格 `(gx, gy)` 同步到 `(cx2-gx, gy)`（x）、`(gx, cy2-gy)`（y）或四象限（both），越出画布裁剪、落在中轴上的格子只写一次。`ops` 至少 1 个子操作（与外层 `ops` 同构，任何子操作都自动获得对称语义，含 `-` 清空），可再嵌套 `symmetry` 但不超过 2 层；子操作按顺序执行、每步完成后立即同步；展开后的每个子操作计入整批 1024 步上限，整批只记 1 步 undo。

### 批量上限与校验（`draw_batch` 与 `create_canvas` 初始 `ops` 共用）

- `ops` 最多 1024 步（`symmetry` 子操作按展开计数），至少 1 步；`symmetry` 嵌套不超过 2 层（顶层为第 1 层）。
- 所有 `pixels` 操作累计的原始字节数不超过 2 MiB（2097152 字节）、总落点数不超过 65536（单个 `pixels` 载荷另有 1 MiB / 65536 落点上限）。
- `curve` 路径点最多 1024 个；`polygon` 顶点最多 1024 个。
- 单个 `grid` 展开前（行数×列数，`.` 计入）不超过 16384 格；单个 `sprites` 模板同样不超过 16384 格；单批所有 `grid` 与 `sprite` 摆放的非跳过单元（非 `.` 字符，展开前、不含 `scale` 放大）合计不超过 65536；`sprites` 模板最多 64 个。
- 以上任一超限都在执行前整批拒绝、画布与 undo 历史不变。

## 通用契约

坐标系：`(0, 0)` 为左上角，`x` 向右，`y` 向下。

**几何坐标**：图元端点、顶点、曲线路径点与 `pixels` 落点都是有界有符号整数，范围 `-128..=256`：范围内的负坐标与右下越界自动裁剪出贴边图形，范围外整次拒绝、画布不变；裁剪后 0 格写入不报错，按 1 基步骤序号给非阻塞警告。`flood_fill` 的种子点与区域操作（`replace_color` / `copy_region` / `mirror` / `outline` 的 `x0/y0/x1/y1`）使用画布内的含端点坐标，越界整次拒绝。

**画笔大小 `brush`** 只能是 `1`、`2`、`4`、`8`，**默认 `1`**：
- 粗笔刷从落点 `(x, y)` 向右下涂满 `N×N` 方块（`pixels` 与几何描边足迹一致），越出画布的部分裁剪，不要求网格对齐。
- 对 `line`、`curve` 与描边模式的 `rect` / `rounded_rect` / `triangle` / `circle` / `ellipse` / `diamond` / `polygon`：表示线宽。
- 填充模式与 `flood_fill` 忽略 `brush`。

**颜色**：只用当前锁定色表的中文名或 MARD 色号；`-` 清为空格（不是 H2 白豆）；空格与 H2 白豆分开处理。颜色非法时整批拒绝（未知色号附最接近的候选）。

**严格性**：所有工具请求与每个 `ops` 操作都严格拒绝未知字段，模型拼错的参数不会被静默忽略；已废止参数（如 diamond 的 `cx`、`cy`、`rx`、`ry`）传入会明确报错。`tools/list` 的 JSON Schema 带枚举/范围/长度约束（如 `palette` 枚举、宽高 `1..=128`、`ops` `1..=1024`、`steps` ≥ 1），各工具带标准 MCP Tool Annotations。

**画布摘要**：`create_canvas`（含 `ops`）与 `draw_batch` 的成功文本含画布摘要——宽×高、锁定色表、剩余可撤回步数、已用颜色数、总豆子数（空格不计）与按色表顺序的 `code: count` 统计；`save_image` 的成功文本为精简统计（尺寸、已用颜色数、总豆子数）。

**低频色号参考**：摘要里若存在数量为 1..=3 颗的规范化色号，会附一行温和提示，例如「低频色号参考（≤3 颗，仅供参考、不强制合并，高光/点缀等有意用色请保留；若为误混杂色可按需用 replace_color 合并）：A16(1)、G8(2)」。**仅供参考、不强制合并**；它从不阻塞绘制或导出，也不对画面做任何自动改色；无低频色号时不输出该行。

## Agent skills

### Issue tracker

Issues and specs live as GitHub issues in `HHpetra/PixelDraw`, managed with the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Five canonical triage roles mapped to same-named labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout: `GLOSSARY.md` plus `docs/adr/` at the repo root. See `docs/agents/domain.md`.
