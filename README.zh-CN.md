# PixelDraw

[English](README.md) | [简体中文](README.zh-CN.md)

让 AI 通过明确的坐标和受约束的 MARD 色表绘制像素画的本地 MCP 工具，而不是直接调用文生图模型。

Rust 程序负责执行绘图指令，MCP 客户端负责提供模型。PixelDraw 本身不需要 API Key，也不开放网络监听端口；模型服务的配置和费用由客户端负责。

## 功能介绍

在 MCP 客户端中描述想画的内容，AI 就会选定色表、创建画布，并用有序批次落笔——像素落点、直线、矩形、三角形、圆、椭圆、像素菱形、曲线、字符点阵、图块、多边形、圆角矩形、油漆桶、换色、区域复制、镜像复制、自动外轮廓与对称绘制作用域；画完可以出图看看效果，再继续修改和调整（画错可撤回），满意后保存。

- **精确像素绘制：** 画布宽高均支持 1 至 128 像素，通过坐标控制每个落点。
- **固定色卡包：** 唯一支持外置色卡包 `mard-221`（`pack_id = 1`，色号 `A1..M15` 永久冻结），可以使用色号或色卡包的中文颜色名。`list_colors` 每行给出「中文名 色号 #RRGGBB」，可按 MARD 色系过滤；`match_colors` 按 Oklab 感知色差把任意 `#RRGGBB` 目标色匹配到最接近的 MARD 色号。已废弃的 24 / 144 色表模式会收到清晰的工具错误，绝不静默回退。
- **批量导向的工具面：** 6 个工具覆盖全流程，所有绘制都走 `draw_batch`（或 `create_canvas` 的初始 `ops`），整批原子执行，任一步非法整批拒绝、不会只画上一部分。
- **构图原语：** 精细局部用字符点阵与图块，大块面用多边形/圆角矩形/闭合填充曲线，对称结构用 `symmetry` / `mirror`，外缘用 `outline` 一圈包边。
- **多尺寸笔刷：** 支持 1×1、2×2、4×4、8×8 方形笔刷，也可用作直线/曲线/描边线宽；不要求网格对齐，越出画布的部分自动裁剪。
- **即时预览：** 绘制与带初始 `ops` 的 `create_canvas` 返回最近邻放大 8 倍的 PNG，在支持图片工具结果的客户端中查看；不带 `ops` 的 `create_canvas` 默认只回文本，不回空画布 PNG。
- **单向撤回：** `undo` 撤回最近的绘制批次（最多 16 步），撤回即丢弃、无法恢复（没有 redo）；作画日志仍保留被撤回的绘制。
- **紧凑数据导出：** `save_image` 默认写出 `.bfp` 数据三件套——规范化 `BFP1` 豆子矩阵、压缩的会话作画日志与带内容哈希的伴随清单；按画布尺寸动态放大的像素画（目标长边 ≤ 1024px，整数倍 `8..=32×`）与拼豆图纸仍可按 PNG 导出。保存到指定输出目录，不覆盖已有作品。
- **离线校验：** `pixeldraw verify-log` 从零重放作画日志并逐项核对哈希（可与 `.bfp` 交叉核对），是纯本地只读的 CLI 举证与回归入口。

适合制作小图标、像素插画，以及探索 AI 通过工具调用进行绘图的过程。它不是独立的 AI 模型、照片转像素画工具或完整图像编辑器。

## 效果展示

以下选用项目 `output/` 中已有的作品，复制到 `docs/images/`，供 GitHub 展示。导出的 PNG 为原始画布的 8 倍大小；示例不代表模型每次都会生成相同的作品。

| 可颂 | 海边日落 | 天坛 |
| --- | --- | --- |
| ![可颂像素画](docs/images/croissant-32x32.png) | ![海边日落像素画](docs/images/seaside-sunset-32x32.png) | ![天坛像素画](docs/images/temple-of-heaven-64x64.png) |
| 32×32 画布 | 32×32 画布 | 64×64 画布 |

## 安装

### 免编译安装（推荐）

打开 [最新 Release](https://github.com/HHpetra/PixelDraw/releases/latest)，展开 **Assets**，下载适合系统的安装包。不要选择 GitHub 自动生成的 **Source code** 源码压缩包。

| 系统 | 文件名后缀 |
| --- | --- |
| Windows x64 | `x86_64-pc-windows-msvc.zip` |
| Linux x64（glibc 2.35 及以上，例如 Ubuntu 22.04 及以上） | `x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon（ARM64，M 系列芯片） | `aarch64-apple-darwin.tar.gz` |
| macOS Intel（x64） | `x86_64-apple-darwin.tar.gz` |

解压到固定目录。Windows 程序为 `pixeldraw.exe`，Linux/macOS 为 `pixeldraw`，包内附使用文档。运行服务不需要安装 Rust、Cargo、Git 或额外的模型运行环境；AI 模型仍由 MCP 客户端提供。

Windows PowerShell 示例（路径按实际解压位置修改）：

```powershell
& "C:/Tools/PixelDraw/pixeldraw.exe" --version
& "C:/Tools/PixelDraw/pixeldraw.exe" --help
```

Linux/macOS 解压与检查示例（这里以 Apple Silicon 安装包为例）：

```sh
tar -xzf pixeldraw-v0.3.1-aarch64-apple-darwin.tar.gz
./pixeldraw-v0.3.1-aarch64-apple-darwin/pixeldraw --version
```

然后在 OpenCode 中配置程序的**绝对路径**，不再使用 `cargo run`：

```json
{
  "mcp": {
    "pixeldraw": {
      "type": "local",
      "command": ["C:/Tools/PixelDraw/pixeldraw.exe", "--output-dir", "C:/Pictures/PixelDraw"],
      "enabled": true
    }
  }
}
```

Linux/macOS 将程序路径改为实际位置，例如 `/home/you/tools/pixeldraw` 或 `/Users/you/tools/pixeldraw`，同时替换输出目录。配置完成后重启或重新加载 MCP 客户端，由客户端启动服务。双击程序不会出现绘图窗口，它是供 AI 调用的后台工具。

每个压缩包附有 `.sha256` 校验文件。PowerShell 使用 `Get-FileHash <压缩包> -Algorithm SHA256` 对照校验值；Linux 使用 `sha256sum -c <压缩包>.sha256`；macOS 使用 `shasum -a 256 -c <压缩包>.sha256`。压缩包与校验文件应放在同一目录。校验值用于验证文件完整性，不等于发布者身份签名。

程序尚未进行代码签名或 macOS 公证，系统可能显示安全提示。确认来自本仓库 Release 后，按系统提供的单文件批准流程处理，不要关闭系统级安全防护。

### 源码安装（开发者）

通过 [rustup](https://rustup.rs/) 安装 Rust 1.96.1 或更新版本，然后执行：

```sh
git clone https://github.com/HHpetra/PixelDraw.git
cd PixelDraw
cargo install --path . --locked
pixeldraw --help
```

程序安装到 Cargo 的 bin 目录，该目录需要在 PATH 中。从 v0.1.1 开始提供预编译安装包。CI 在 Windows、Linux 和 macOS 上运行，具体结果可查看仓库 Actions 页面。

## 连接 MCP 客户端

配置 stdio MCP 服务，启动命令为 `pixeldraw`，参数为 `--output-dir` 和输出目录。建议使用绝对路径；如果桌面客户端无法找到程序，也需要指定可执行文件的绝对路径。

OpenCode 配置示例：

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "pixeldraw": {
      "type": "local",
      "command": ["pixeldraw", "--output-dir", "/absolute/path/to/art"],
      "enabled": true
    }
  }
}
```

将示例目录替换为实际目录。Windows 可以使用 `C:/Users/you/Pictures/PixelDraw` 这样的路径。仓库中的 `opencode.json` 是从项目目录启动 Cargo 的开发配置。

自动化测试覆盖 MCP 通信流程，但不同客户端版本的配置方式和图片显示能力可能不同。

## 绘制第一张图

可以向 AI 提出：

> 请使用MCP工具绘制一幅像素画，内容为海边日落。尺寸为32*32

先匹配色盘，再分批落笔、逐次查看预览。最小流程如下，花括号内为工具参数，而不是终端命令：

```text
match_colors  {"colors":["#F7B733","#FEFFFF"],"top_k":1}
create_canvas {"width":16,"height":16,"palette":"221"}
draw_batch    {"ops":[
  {"type":"circle","x":2,"y":2,"diameter":12,"color":"C4","fill":true},
  {"type":"rect","x0":2,"y0":2,"x1":13,"y1":13,"color":"A4","fill":false,"brush":2}
]}
save_image    {"filename":"first-icon.png","output":"pixel"}
```

这会画一个填充圆和一圈描边，输出一张 512×512（动态放大 32 倍）的 PNG。示例显式写了
`"output":"pixel"`：0.3.0 起省略 `output` 的默认行为已改为写出 `.bfp`
数据三件套（见下节），显式指定即可保持 PNG 工作流。工具返回文字和 PNG
图片内容，需要支持图片工具结果的客户端才能直接预览。

## 选择导出类型

`save_image.output` 有五个选项。0.3.0 起省略时默认写 `.bfp` 数据三件套，不再是 PNG：

| output | 保存内容 | filename 为 `cat` 时 |
| --- | --- | --- |
| `bfp`（0.3.0 起默认） | `.bfp` 数据三件套 | `cat.bfp`、`cat.bflog.jsonl.zst`、`cat.manifest.json` |
| `pixel` | 按尺寸动态最近邻放大的像素画 PNG（目标长边 ≤ 1024px，`8..=32×`）；空格透明 | `cat.png` |
| `pattern` | 拼豆图纸 PNG | `cat.png` |
| `both` | 同一快照的像素画和图纸 | `cat.png`、`cat-pattern.png` |
| `all` | 三件套 + 两张 PNG 共五份、共享主干名 | 上面五份 |

`return_preview` 与 `output` 独立：`pixel`（默认）恒回 1 张与落盘倍率一致的
动态放大像素画预览（`8..=32×`，目标长边 ≤ 1024px）；`all` 回本次 `output`
导出的全部 PNG（`bfp` 模式一张都不回）；`none` 只回路径与统计文本、不编码
任何响应侧 PNG。默认出图均使用放大倍率的像素图，非用户明确要求不要输出
`1×` 像素原图。

`show_brand`（布尔，默认 `true`）控制拼豆图纸（`pattern` / `both` / `all`）
右上角的小红书徽标与「豆图工坊」标识；非用户明确指出取消，请保持默认
`true`。

数据三件套：

- `cat.bfp` —— `BFP1` 规范化豆子矩阵：确定性编码、体积紧凑，不含 RGB、中文名与完整色卡，只引用色卡包 ID 与包内序号，下游可离线还原与去重，不必从像素反查色号。
- `cat.bflog.jsonl.zst` —— 会话作画日志：从 `create_canvas` 起只追加、永不截断（`undo` 不动作日志、被撤回的绘制保留，`undo` 行记实际生效步数），zstd 压缩；header 锁定 `pixeldraw_version`、`git_commit` 与色卡包（含 `palette_sha256`）。
- `cat.manifest.json` —— 伴随清单：含 `canvas_sha256`、`bfp_sha256`、`log_sha256`、尺寸、色卡包、豆子计数与版本信息，`bfp_file` / `log_file` 指向本次实际落盘的文件名。

图纸四边是浅蓝色序号带，行列都从 1 计。每格写 MARD 色号；空格留白、不写色号。计数线按拼豆板习惯居中划分为 5 格与 10 格网格：每条边统一居中取与边长同奇偶的最大 5 的倍数作为核心区、两侧留相等的 0–4 格边距，不做额外尺寸特判（例如 52 格标准板为 `1 + 50 + 1`，四周各留 1 格；104 格为 `2 + 100 + 2`，每侧各留 2 格、单轴共留 4 格；50 / 100 格则直接落在 5 与 10 的整倍数）。其中 5 格次线为 2px 黑色实线（`#000000`）、10 格主线为 4px 红色实线（`#DC2626`，单格 `< 30px` 时自动回退为 2px 以免遮挡紧凑色号）、外框为 2px 黑色实线（`#000000`），按次线 → 主线 → 外框的层级叠加并贯穿四边序号带。页眉写尺寸、色板、总颜色数和总拼豆数，默认附双色像素字小红书徽标与豆图工坊（仅在用户明确要求时通过 `show_brand: false` 取消）；宽图单行排布，小图自动折成 2 行或 3 行，避免信息文字与徽标重叠或把小图强行撑宽。下方方色块分两行写色号和数量（例如 `H2` 与 `(12)`），不加颜色名称。导出边长不超过 2048 像素（小红书超过会二次压缩导致小字变糊），单格上限 40px（在 2048px 内尽可能放大方格）；PNG 导出自动采用无损索引色（1/2/4/8-bit `PLTE`，含透明格时裁剪 `tRNS`）配合 `Up` 行滤波与高压缩（超过 256 色自动无损回退 RGB8/RGBA8），大幅减小文件体积；全部文字改用整数倍硬边 1-bit 像素点阵字体绘制（关闭灰度抗锯齿），并按当前色卡包真实最宽 3 字符色号统一测宽（`cell ≥ 38px` 用 `Regular5x7 @ 2×` 与 2 字符等高，`32..=37px` 用 `Medium4x6 @ 2×`）；在较小的单元格（`cell < 32px`，如 64×64 至 128×128 图纸）中，3 字符色号（如 `M15`、`A12`）自动改为上下两行堆叠（上行 `M`、下行 `15`）以增大单字清晰度。页眉中文采用开源像素字体 **Fusion Pixel 12px**（SIL OFL 1.1，见 `THIRD_PARTY.md`）子集点阵，不依赖 Python、系统字体或联网；当前不提供 SVG/PDF 或自动拆页，也不是实物 1:1 定位纸。画布坐标仍从 0 开始。

空格与白色豆严格区分：

```text
create_canvas {"width":24,"height":24,"palette":"221","background":"empty"}
draw_batch    {"ops":[
  {"type":"pixels","pixels":"0 0 H2 1 0 H7 2 0 F5"},
  {"type":"pixels","pixels":"2 0 -"}
]}
save_image    {"filename":"cat","output":"all"}
```

`background` 默认为 `white`（整张铺 H2 白豆）；设成 `empty` 时不放豆。可选 `background_color`（中文名或 MARD 色号）会整张铺该色豆作为初始铺色——画布不记忆背景色，之后的绘制像普通格子一样改写它。`background` 为 `empty` 时不能同时传 `background_color`。`-` 表示清除为空格，支持相同的笔刷与整批校验。H2 始终是需要放的白色豆，空格不标号、不计数；上例只需 2 颗豆。白色区域不会自动当作背景删除。

所有导出共用同一快照的规范化色号和占用信息，不从 RGB 反查色号。重叠绘制只统计最后留下的豆子。由于画布不记忆背景色，导出的 `.bfp` 恒为 `has_background = 0`，`canvas_sha256` 只对最终格子矩阵取哈希——逐格一致的两张图纸会去重为同一哈希。

每个文件单独原子保存且绝不覆盖已有文件：任一派生目标已存在则整次拒绝、不写任何文件。多文件导出并非整体事务，磁盘故障或并发写入导致中途失败时，错误会列出本次已经保存的文件。省略文件名时整组重名会按数字后缀重试（最多 100 次），`-k` 后缀统一插在派生后缀之前（`pixeldraw-<ts>-<k>.bfp`、`pixeldraw-<ts>-<k>.png` 与 `pixeldraw-<ts>-<k>-pattern.png`）。成功文案里的模式名为小写 `output=bfp|pixel|pattern|both|all`，含 `.bfp` 导出时附 `canvas_sha256`、`bfp_sha256`、`log_sha256` 三行。派生文件名也必须满足 200 字节限制，超长会在写文件前报错。

## 作画日志与离线校验

每次成功的 `create_canvas` 开启一份新的会话日志（新的 `session_id`，`seq` 从 1 重新开始）；失败的 `create_canvas` 不动旧画布与旧日志。日志记录每一次有效调用——包括 `undo` 与其撤回的绘制——完整保留创作过程。导出不清空内存日志：初稿导出后继续微调、换个文件名再存，两份日志各自完整独立。

用 CLI 子命令离线重放（不是 MCP 工具）：

```sh
pixeldraw verify-log cat.bflog.jsonl.zst --bfp cat.bfp
```

`verify-log` 接受 zstd 压缩的 `.bflog.jsonl.zst` 与未压缩的 `.bflog.jsonl`（按 zstd 魔数识别），校验 `log_body_sha256`，用与服务端完全相同的绘制引擎逐步重放、逐行核对 `after_sha256` 与最终 `canvas_sha256`，带 `--bfp` 时还核对 `.bfp` 字节哈希与解码矩阵。全部通过退出码 0；任一失败退出码 1 并给出原因（被篡改的日志会指出首个分叉的 `seq`）。该命令纯只读、不读工作目录。PixelDraw 本身保持纯本地：stdio MCP 服务，零网络监听、零数据库凭证。

## 工具与约束

服务共提供 6 个工具：

| 工具 | 功能 |
| --- | --- |
| `match_colors` | 感知色差匹配（纯只读）。`colors` 为 1 到 64 个十六进制色值（形如 `#FF8800` 或 `ff8800`：可带 `#`、忽略首尾空白、6 位 ASCII 十六进制、大小写混写）；3 位简写、8 位含透明度、非法字符与空字符串一律拒绝，多个非法项一次聚合报错（带 1 基序号与原值，最多列前 10 条）。每个输入色一行，返回由近到远的 MARD 候选——中文名、色号、真实 `#RRGGBB` 与 Oklab 感知色差 `Δ`（`Δ=0.000` 为精确命中，等距按色卡包顺序稳定排序）。`top_k`（1 到 10，默认 3）控制候选数、超过色卡包长度时截断，`0` 或超范围整次拒绝。`palette` 只接受 `"221"`（唯一支持的 mard-221 色卡包，`pack_id=1`），可省略；传入已废弃的 `"24"` / `"144"` 返回清晰工具错误。未创建图纸时生效；已有图纸时按画布锁定的色卡包匹配并在首行注明。不改画布与 undo 历史。 |
| `list_colors` | 查询色卡包，每行为「中文名 色号 #RRGGBB」。已创建图纸时列出锁定色卡包（注明已锁定）；未创建时可传 `palette`（只接受 `"221"`，可省略；传 `"24"` / `"144"` 报清晰工具错误）。可选 `series` 只列出一个 MARD 色系（A、B、C、D、E、F、G、H、M，忽略首尾空白、大小写不敏感），非法值返回工具错误并列出合法色系。仅在需要查色时调用。 |
| `create_canvas` | 创建 `width` × `height`（各 1 至 128）画布并锁定色卡包（`palette` 只接受 `"221"` 或省略；创建时锁定，换色卡包需重新创建覆盖；传 `"24"` / `"144"` 等已废弃值报清晰工具错误）。`background` 为 `white`（默认，H2 白豆）或 `empty`（空格，不放豆，像素画导出透明、不计豆数）；`background_color`（中文名或 MARD 色号）整张铺该色豆作为初始铺色，与 `empty` 互斥——画布不记忆背景色。颜色非法时不创建、不覆盖已有图纸。可选 `ops` 与 `sprites` 在一次调用里画出初始画面，走与 `draw_batch` 相同的预校验原子路径（1 到 1024 步；任一步非法整次失败，已有图纸、其历史与预览保持不变）。初始 `ops` 就是初始画面：`undo` 从 0 步开始，且 `create_canvas` 清空历史。`preview` 取 `pixel`（8 倍 PNG）/ `grid`（1px 网格线与 0 基坐标标注）/ `none`（只回文本）：带 `ops` 时默认 `pixel`，未传 `ops` 且未指定时只回文本。可选 `context` 传私有创作上下文（`model` / `prompt` / `note`），只写入作画日志的 header。带 `ops` 时成功文本内含画布摘要。 |
| `draw_batch` | 下述 18 种操作的有序原子批量：任一步非法（含颜色非法）整批拒绝、画布不变；成功且有写入时整批记 1 步 undo。执行前预校验并聚合报错（最多列前 10 条带步骤序号，更多时注明总数），未知色号附最接近的候选。`ops` 为 1 到 1024 步（`symmetry` 子操作按展开计数）；`sprites` 定义最多 64 个请求级模板，只在本次调用内有效、绝不写入画布状态（ADR-0001）；`preview` 取 `pixel`（默认）/ `grid` / `none`。成功文本内含画布摘要与非阻塞警告。 |
| `undo` | 撤回绘制步骤（`steps` 可选，必须是 ≥ 1 的整数，传 `0` 报错；省略默认 1；超出可用步数时撤回全部可用步骤，没有可撤回步骤时返回工具错误）。一次成功 `draw_batch` 记 1 步；`create_canvas` 清空历史、初始 `ops` 不计步。历史最多保留 16 步、更早的被挤掉，且是单向历史——撤回即丢弃、无法恢复（没有 redo；作画日志仍保留被撤回的绘制）。返回撤回后的 8 倍预览图。 |
| `save_image` | 导出到 `--output-dir`，绝不覆盖已有文件。`output` 取 `bfp`（0.3.0 起默认——数据三件套 `<stem>.bfp` + `<stem>.bflog.jsonl.zst` + `<stem>.manifest.json`）/ `pixel`（按尺寸动态最近邻放大的像素画 PNG：目标长边 ≤ 1024px，`8..=32×`）/ `pattern`（拼豆图纸 PNG）/ `both`（两张 PNG，第二张加 `-pattern`）/ `all`（三件套 + 两张 PNG 共五份、共享主干名）。每个文件原子保存；多文件并非整体事务，任一派生目标已存在则整次拒绝、不写任何文件。`return_preview` 与 `output` 独立：`pixel`（默认——只附带 1 张与落盘倍率一致的动态放大像素画，`8..=32×`、目标长边 ≤ 1024px）/ `all`（本次 `output` 导出的全部 PNG，`bfp` 模式一张都不附带）/ `none`（只返回路径与统计）。可选 `show_brand`（默认 `true`）控制拼豆图纸右上角的小红书徽标与「豆图工坊」标识（仅影响 `pattern` / `both` / `all`；非用户明确指出不要设为 `false`）。默认出图均使用放大倍率的像素图，非用户明确要求不要输出 `1×` 像素原图。文件名只接受 ASCII 字母、数字、点、下划线和连字符——禁止路径、空名、尾点、以 `.` 或 `-` 开头（`.png`、`..png`、`.a.png`、`-a.png` 一律拒绝）与 Windows 设备名，补全派生扩展名后每个文件名最多 200 字节；`cat`、`cat.png`、`cat.PNG`、`COM0.png`、`LPT10.png` 仍合法。可省略扩展名，或带与所选 `output` 匹配的扩展名（如 `.bfp` / `.png`，大小写不敏感，不匹配即拒绝）。省略 `filename` 时按时间戳自动命名、重名最多重试 100 个数字后缀（`-k` 插在派生后缀之前）。成功文本含已用颜色数、总豆子数（含 `.bfp` 导出时的 `canvas_sha256` / `bfp_sha256` / `log_sha256`）与（若有）低频色号参考。 |

`draw_batch` 的操作（`create_canvas` 初始 `ops` 与之完全同构）恰为 18 种：

`pixels` / `line` / `rect` / `triangle` / `circle` / `ellipse` / `diamond` / `curve` / `grid` / `polygon` / `rounded_rect` / `flood_fill` / `replace_color` / `copy_region` / `mirror` / `outline` / `sprite` / `symmetry`

- `pixels`：空格或换行分隔的 `x y 颜色` 三元组，`-` 清为空格。单个载荷最多 1 MiB（1048576 字节）、65536 个落点。
- `line` / `rect` / `triangle`：像素风基础图元（`line` 为等步长对称像素直线、无 L 形拐角；`triangle` 按整数格心精确有理数求交并做最小对称桥接、顶点置换无关）；`fill` 区分填充/描边，描边用 `brush` 线宽。矩形端点含端点、反序自动归一化。
- `circle` / `ellipse`：左上角 `(x, y)` 与 `diameter`，或 `width` 与 `height`（≥ 1 的整数，超过 512 按 512），采用归一化 Alois Zingl 外接矩形整数中点算法（四边全触达、四向与转置严格对称、圆为八向对称、无 L 形拐角，`diameter=3` 为 5 格十字）；`fill: false` 画该填充的 1 格轮廓。宽高相等的椭圆与同直径的圆逐格相同。
- `diamond`：像素菱形，按外接矩形 `(x, y, width, height)` 锚定与定尺寸（≥ 1 的整数，超过 512 按 512，奇偶宽高都支持），顶点锚定四边（奇边 1 格尖端、偶边 2 格尖端，四边全触达），填充严格左右上下及转置对称且无 L 形拐角；`fill: false` 为 1 格轮廓。旧参数 `cx`、`cy`、`rx`、`ry` 会被严格拒绝。
- `curve`：`points` 为 `[x,y]` 列表（2 到 1024 个）：2 点直线、3 点二次贝塞尔、4 点三次贝塞尔、≥5 点向心 Catmull-Rom 过点平滑样条（`α=0.5`，不等距点位不过冲），经方向归一化、对称取整与像素完美 L 形拐角剔除。`fill: true` 把采样折线首尾闭合后按整数格心奇偶规则（含边界）填充（至少 3 个路径点，否则整步拒绝）；默认 `fill: false` 沿采样曲线描边。
- `grid`：字符点阵逐格展开。`legend` 把单字符映射到规范化色号或 `-`；`.` 跳过不覆盖、`-` 清为空格；每行剔除 ASCII 空白后计列。以 `(x, y)` 为左上角，`flip_x`/`flip_y` 先于 `scale`（1..=8）逐格放大生效。与 `preview` 的 `grid` 网格预览互不相干。
- `sprite`：摆放请求级 `sprites` 字典里的模板，`(x, y)` 为左上角。变换顺序固定：先 `rotate`（0/90/180/270），再 `flip_x`/`flip_y`，最后 `scale`（1..=8）；可选 `legend` 局部覆盖模板映射。模板与 `grid` 共用字符解析规则，未被引用的模板同样校验。
- `polygon`：3 到 1024 个 `[x,y]` 格心顶点，末点到首点自动闭合；`fill` 按整数格心奇偶规则（含边界）填充（共线退化返回空，自交蝴蝶结正常填充），`fill: false` 沿顶点连线首尾闭合描边。
- `rounded_rect`：对角两点（含端点，反序归一化）加 `radius`：0 等同同坐标的 `rect`，超过短边一半自动钳位，正半径四角按直径 `min(2×radius+1, min(w, h))` 的 Zingl 像素圆弧裁出圆角（`radius=1` 在 `≥3×3` 矩形上即切去四角，满半径正方形与同边长 `circle` 逐格一致）；`fill: false` 为 1 格轮廓。
- `flood_fill`：四连通替换种子点同色号区域（种子必须在画布内）；空格与 H2 白豆分开处理；`-` 清为空格。
- `replace_color`：无状态换色——`from`/`to` 成对，或非空 `map` 批量映射，二者互斥（同源冲突拒绝；单遍原子替换，`A→B、B→C` 不串色）——作用于整张图纸或一个含端点区域（4 个坐标全给或全省略，反序归一化）。恒等映射或 0 匹配不写画布、不记 undo。
- `copy_region`：复制含端点区域（源端点必须在画布内），用相对位移 `dx`/`dy` 或目标左上角 `tx`/`ty` 寻址（必须且只能给一组）。源区域保留；`skip_empty`（默认 `false`）在整块覆盖与只复制非空豆的透明叠加之间切换。目标矩形允许超出画布并裁剪（完全裁空只警告、不改画布）。结果无变化不记 undo。
- `mirror`：镜像复制（源区域一律保留）：源区域为显式区域或默认的左半/上半画布，沿 `axis`（`horizontal` 左右、`vertical` 上下；忽略首尾空白、大小写不敏感）以 `center`（0.5 整数倍，默认几何中心）为中轴复制到另一侧。`skip_empty` 默认 `true`。越出画布的目标格裁剪；结果无变化不写画布。
- `outline`：自动外轮廓：等于 `background`（默认空格；白豆底可传 `H2`）且 `connectivity` 邻域（4（默认）或 8）内至少 1 格不等于 `background` 的格子改写为 `color`。只包 1 格宽、绝不连锁蔓延；可选区域限定扫描范围。
- `symmetry`：对称绘制作用域：子操作写入的每一格（含清为空格）都同步到 `axis: "x"`（左右）、`"y"`（上下）或 `"both"`（四象限）的对称位置，中轴 `center_x`/`center_y` 为 0.5 整数倍（默认几何中心）。子操作按顺序执行、每步完成后同步；可再嵌套 1 层 `symmetry`（共 2 层）。展开后的子操作计入整批上限，整批只记 1 步 undo。

通用规则与上限：

- 坐标系：`(0, 0)` 为左上角，`y` 向下。图元端点、顶点、曲线路径点与 `pixels` 落点是有界有符号整数 -128..=256：范围内的越界自动裁剪出贴边图形（完全裁空只警告），范围外整次拒绝。油漆桶种子与区域端点（`replace_color`、`copy_region`、`mirror`、`outline`）必须在画布内。
- 笔刷为 1、2、4 或 8，从落点向右下涂满 `N×N`——不要求网格对齐、越界裁剪；描边当线宽用，填充与油漆桶忽略笔刷。
- 颜色用当前锁定色表的中文名或 MARD 色号；`-` 清为空格（不是 H2 白豆），空格与 H2 白豆分开处理。`ops` 不接受 `#RRGGBB` 直接输入；未知色号整批拒绝并列出最接近的候选。
- 批量上限（全部在执行前检查、超限整批拒绝、画布不变）：最多 1024 步（`symmetry` 子操作按展开计数、嵌套不超过 2 层）；`pixels` 累计不超过 2 MiB（2097152 字节）、65536 个落点；`curve` 与 `polygon` 不超过 1024 个点；单个 `grid` 或 sprite 模板展开前不超过 16384 格；单批 `grid` 与 `sprite` 摆放的非跳过单元合计不超过 65536；sprite 模板不超过 64 个。
- 所有工具请求与每个操作都严格拒绝未知字段：拼错或已废止的参数（如 diamond 的 `cx`、`cy`、`rx`、`ry`）直接报错，不会被静默忽略。
- 合法参数裁剪后 0 格写入的步骤只给非阻塞警告、不写画布；整批 0 写入不记 undo。
- `create_canvas`（含 `ops`）与 `draw_batch` 的成功文本含画布摘要（宽×高、锁定色表、剩余可撤回步数、已用颜色数、总豆子数（空格不计）与按色表顺序的 `code: count`），`save_image` 报告尺寸、已用颜色数与总豆子数；三者都会在有低频色号时附上温和的低频色号参考：仅 1–3 颗的色号会被列出，仅供参考、不强制合并（高光/点缀等有意用色请保留），从不阻塞绘制或导出。
- `tools/list` 的 JSON Schema 带枚举/范围/长度约束（如 `palette` 枚举、宽高 1 至 128、`ops` 1 至 1024、`steps` ≥ 1），每个工具带标准 MCP Tool Annotations。
- 每个服务实例只有一张内存画布；重启会丢失未保存内容。undo 历史仅存内存（最多 16 步、单向），`create_canvas` 会清空；作画日志独立于 undo 历史、保留每一步有效操作，只通过 `save_image` 的数据三件套离开进程。暂不支持导入或原始尺寸导出。
- 像素画回传预览保持最近邻放大 8 倍，落盘导出的像素画 PNG 按画布长边动态最近邻放大（目标长边 ≤ 1024px，整数倍 `8..=32×`）；拼豆图纸使用独立的网格布局。颜色来自唯一冻结的 `mard-221` 色卡包（`pack_id = 1`）：MARD 色号恒指该色卡包的中文名与 RGB，每颗豆的稳定身份是 `(pack_id, color_idx)` 序号对。

## 输出与排错

`--output-dir PATH` 指定保存目录，默认是服务运行目录下的 `./output`，不是源码或可执行文件所在目录。请使用自己控制且可写的目录；本地工具不是文件系统沙箱。

文件名只接受 ASCII 字母、数字、点、下划线和连字符；补全派生扩展名后每个文件名最多 200 字节。路径、尾点和 Windows 设备名会被拒绝；空主干名和以 `.`、`-` 开头的名字（如 `.png`、`..png`、`.a.png`、`-a.png`）也一律拒绝，而 `cat`、`cat.png`、`cat.PNG`、`COM0.png`、`LPT10.png` 仍合法。文件名可省略扩展名，或带与所选 `output` 匹配的扩展名（`.bfp`、`.bflog.jsonl.zst`、`.manifest.json`、`.png`，大小写不敏感）；词汇表内的扩展名与模式不匹配时明确拒绝，而 `cat.jpg` 这类未识别尾部仍算主干。省略 `filename` 可自动命名并重试冲突；显式文件名已存在时返回错误。

直接在终端启动后看似没有反应是正常现象：服务正在等待标准输入上的 MCP 消息。日志写入标准错误。保存失败时检查目录权限；颜色被拒绝时先调用 `list_colors`。需要诊断日志时可设置环境变量 `RUST_LOG=debug`。

## 开发与许可

开发检查见 [CONTRIBUTING.md](CONTRIBUTING.md)，完整绘制说明与色表结构见 [AGENTS.md](AGENTS.md)。代码采用 [MIT 许可证](LICENSE)，色表来源及第三方权利范围见 [THIRD_PARTY.md](THIRD_PARTY.md)。

仓库只收录精选展示图片；本地参考照片、截图和其余 `output/` 内容不随文档发布。
