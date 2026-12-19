<div align="center">

# 🎨 PixelDraw

**让 AI 用精确坐标与标准拼豆色卡绘制像素画和拼豆图纸的本地 MCP 工具**

[English](README.md) · **简体中文**

[![Release](https://img.shields.io/github/v/release/HHpetra/PixelDraw?color=f97316&label=Release)](https://github.com/HHpetra/PixelDraw/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.96.1%2B-dea584?logo=rust&logoColor=white)](Cargo.toml)
[![MCP](https://img.shields.io/badge/MCP-stdio%20Local-2563eb)](https://modelcontextprotocol.io/)
[![Palette](https://img.shields.io/badge/Palette-MARD%20221-10b981)](#ai-rules)
[![License: MIT](https://img.shields.io/badge/License-MIT-eab308)](LICENSE)

<br />

[✨ 简介](#intro) · [🚀 安装](#install) · [🎨 使用方法](#usage) · [🖼️ 作品展示](#gallery) · [🤖 AI 与开发者文档](#ai-reference) · [📄 版权许可](#license)

</div>

---

<a id="intro"></a>

**PixelDraw** 是一个纯本地运行的 MCP 像素绘图工具。区别于直接调用文生图模型，它为你的 AI 助手提供一块精确到每一格的像素画布与标准 **MARD 221 色**拼豆色卡——AI 通过坐标、几何图形与点阵指令逐格落笔，再由本地 Rust 程序即时渲染出干净清晰的像素画，以及可直接对照拼制的拼豆图纸。

它**不需要额外的 API Key**，也不开放任何网络监听端口，AI 模型由你常用的 MCP 客户端提供；适合制作小图标、像素插画和拼豆图纸（它不是独立 AI 模型、照片转像素工具或通用修图软件）。

- 🎯 **像素级精准可控**：支持 `1×1` 至 `128×128` 画布，逐格落笔，随时修改局部或撤回，告别文生图的“假像素”与模糊杂点。
- 🌈 **标准 MARD 221 拼豆色卡**：支持按色号、中文名或目标色自动匹配最接近的拼豆颜色，色彩干净克制。
- 📐 **像素画 + 拼豆图纸双形态**：像素画自动无损放大、边缘锐利；拼豆图纸自带四边行列序号、逐格色号、5/10 格计数线与色块豆数统计。
- 🔒 **轻量纯本地运行**：单一可执行文件，零网络依赖，无需安装 Python 或额外系统字体。

---

<a id="install"></a>

## 🚀 安装

你不需要自己研究命令行或手动修改配置文件——只需把下面这段提示词直接发给你正在使用的 AI 助手（如 **Claude Code**、**OpenCode**、**Cursor**、**Codex** 等），让它代你完成下载与 MCP 接入：

```text
请帮我安装并配置 PixelDraw 这个本地 MCP 工具（GitHub 仓库：https://github.com/HHpetra/PixelDraw）。
请先阅读仓库 README.md 的「第二部分：技术文档与完整参考」，根据我的操作系统优先从最新 Release 下载预编译安装包（若无法下载再从源码编译），将其配置到我当前使用的 MCP 客户端中，并把默认输出目录设置为我本机一个方便查看的图片文件夹。
配置完成后请告诉我图片保存路径，并提醒我如何重启或刷新客户端以生效。
```

> [!TIP]
> - **重启生效**：AI 完成配置后，请重启或重新加载你的 MCP 客户端，使 `pixeldraw` 工具生效。
> - **后台运行**：PixelDraw 是由 MCP 客户端自动拉起的后台服务，直接双击程序不会弹出绘图窗口。
> - **手动安装**：如果你希望手动下载、校验文件或从源码编译，请直接查看下方 [第 4 节：编译、安装与部署配置](#ai-setup)。

---

<a id="usage"></a>

## 🎨 使用方法

安装完成后，像平常聊天一样告诉 AI **画什么、画布多大、导出什么图**即可。AI 会自动挑色、分批落笔并检查预览图，不满意时可以随时让它调整细节或撤回，满意后保存到你的输出目录。

可以直接复制下面的提示词试试：

**🖼️ 画一张像素画**

```text
请使用 PixelDraw 工具帮我画一幅 32×32 的海边日落像素画，风格干净简洁，完成后请导出像素画图片。
```

**🧩 画一张拼豆图纸（推荐同时导出像素画与图纸）**

```text
请使用 PixelDraw 工具帮我画一只 52×52 的泡温泉水豚，适合用来做拼豆，完成后请同时导出像素画和拼豆图纸。
```

**✏️ 在当前画面上继续调整**

```text
把背景颜色调浅一点，再给主体外围加一圈深色轮廓线，改好后重新导出拼豆图纸。
```

> [!NOTE]
> - **常见拼豆板参考尺寸**：`29×29`（小板）、`52×52`（标准大板）、`52×104`（1×2 双板）、`104×104`（2×2 四板），最大支持 `128×128`。
> - **实时预览**：在支持展示工具返回图片的 MCP 客户端中，你可以在对话里实时看到每一步的绘制效果。

---

<a id="gallery"></a>

## 🖼️ 作品展示

以下精选自项目 `output/` 目录中的已有成品，未经重编码或缩放直接复制到 `docs/images/` 展示。所有作品均使用 **GPT-6.2 Sol (`xhigh`)** 仅通过 `pixeldraw` MCP 工具绘制，覆盖 `29×29` 至 `104×104` 常见拼豆板尺寸，以像素画 + 拼豆图纸双图导出。

> 示例用于展示工具表达能力，不代表模型每次都会生成完全相同的作品。

| 草莓奶油大福 | 宇航员小柴犬头像 | 抹茶红豆刨冰 |
| :---: | :---: | :---: |
| ![草莓奶油大福像素画](docs/images/strawberry-daifuku-29x29.png) | ![宇航员小柴犬头像像素画](docs/images/astro-shiba-32x32.png) | ![抹茶红豆刨冰像素画](docs/images/matcha-shaved-ice-36x36.png) |
| 29×29 · 11 色 · 561 颗豆 · [查看图纸](docs/images/strawberry-daifuku-29x29-pattern.png) | 32×32 · 13 色 · 716 颗豆 · [查看图纸](docs/images/astro-shiba-32x32-pattern.png) | 36×36 · 15 色 · 719 颗豆 · [查看图纸](docs/images/matcha-shaved-ice-36x36-pattern.png) |

| 复古红白掌机 | 泡温泉的水豚 | 招财达摩不倒翁 |
| :---: | :---: | :---: |
| ![复古红白掌机像素画](docs/images/retro-handheld-40x40.png) | ![泡温泉的水豚像素画](docs/images/onsen-capybara-52x52.png) | ![招财达摩不倒翁像素画](docs/images/lucky-daruma-58x58.png) |
| 40×40 · 14 色 · 1,323 颗豆 · [查看图纸](docs/images/retro-handheld-40x40-pattern.png) | 52×52 · 20 色 · 2,704 颗豆 · [查看图纸](docs/images/onsen-capybara-52x52-pattern.png) | 58×58 · 16 色 · 2,526 颗豆 · [查看图纸](docs/images/lucky-daruma-58x58-pattern.png) |

| 玻璃瓶里的星空灯塔 | 森林蘑菇小木屋 | 富士山樱花电车 |
| :---: | :---: | :---: |
| ![玻璃瓶里的星空灯塔像素画](docs/images/bottle-lighthouse-64x64.png) | ![森林蘑菇小木屋像素画](docs/images/mushroom-cottage-78x78.png) | ![富士山樱花电车像素画](docs/images/fuji-sakura-train-104x104.png) |
| 64×64 · 20 色 · 2,707 颗豆 · [查看图纸](docs/images/bottle-lighthouse-64x64-pattern.png) | 78×78 · 24 色 · 6,084 颗豆 · [查看图纸](docs/images/mushroom-cottage-78x78-pattern.png) | 104×104 · 28 色 · 10,816 颗豆 · [查看图纸](docs/images/fuji-sakura-train-104x104-pattern.png) |

| 深夜霓虹拉面屋（52×104 像素图） | 深夜霓虹拉面屋（拼豆图纸） |
| :---: | :---: |
| ![深夜霓虹拉面屋像素画](docs/images/neon-ramen-shop-52x104.png) | ![深夜霓虹拉面屋拼豆图纸](docs/images/neon-ramen-shop-52x104-pattern.png) |
| 52×104（1×2 双板竖拼）· 23 色 · 5,408 颗豆 | 居中 5/10 格计数线 · MARD 色号与色块图例 |

<details>
<summary>🧩 展开查看其余 9 张方形拼豆图纸</summary>

<br />

| 29×29 草莓奶油大福 | 32×32 宇航员小柴犬头像 | 36×36 抹茶红豆刨冰 |
| :---: | :---: | :---: |
| ![草莓奶油大福图纸](docs/images/strawberry-daifuku-29x29-pattern.png) | ![宇航员小柴犬头像图纸](docs/images/astro-shiba-32x32-pattern.png) | ![抹茶红豆刨冰图纸](docs/images/matcha-shaved-ice-36x36-pattern.png) |

| 40×40 复古红白掌机 | 52×52 泡温泉的水豚 | 58×58 招财达摩不倒翁 |
| :---: | :---: | :---: |
| ![复古红白掌机图纸](docs/images/retro-handheld-40x40-pattern.png) | ![泡温泉的水豚图纸](docs/images/onsen-capybara-52x52-pattern.png) | ![招财达摩不倒翁图纸](docs/images/lucky-daruma-58x58-pattern.png) |

| 64×64 玻璃瓶里的星空灯塔 | 78×78 森林蘑菇小木屋 | 104×104 富士山樱花电车 |
| :---: | :---: | :---: |
| ![玻璃瓶里的星空灯塔图纸](docs/images/bottle-lighthouse-64x64-pattern.png) | ![森林蘑菇小木屋图纸](docs/images/mushroom-cottage-78x78-pattern.png) | ![富士山樱花电车图纸](docs/images/fuji-sakura-train-104x104-pattern.png) |

</details>

---

<a id="ai-reference"></a>

# 🤖 技术文档与完整参考（面向 AI 代理与开发者）

> [!IMPORTANT]
> 本部分提供面向 AI 代理与开发者的**完整、精确、无歧义**技术规范：
> - **安装与配置任务**：请严格按照 [第 4 节](#ai-setup) 下载/编译可执行文件、配置 stdio MCP 服务并核验 CLI 参数。
> - **绘图与导出任务**：请严格遵循 [第 5–8 节](#ai-tools) 的 6 个 MCP 工具参数契约、18 种 `ops` 行为定义、批量配额上限与导出规则。

<a id="ai-setup"></a>

## 4. 编译、安装与部署配置

PixelDraw 是纯本地 **stdio MCP 服务端**（无网络监听端口、无数据库或模型 API 凭证），运行期不依赖 Rust、Cargo、Git、Python 或系统字体。

### 4.1 方式一：下载预编译二进制（推荐优先）

1. 打开 [最新 Release](https://github.com/HHpetra/PixelDraw/releases/latest)（预编译包自 v0.1.1 起提供），展开 **Assets**，按宿主机架构下载对应压缩包（**不要**选择 GitHub 自动生成的 **Source code** 压缩包）：

| 操作系统与架构 | 安装包文件名后缀 |
| --- | --- |
| Windows x64 | `x86_64-pc-windows-msvc.zip` |
| Linux x64（glibc 2.35+，如 Ubuntu 22.04+） | `x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon（ARM64 / M 系列） | `aarch64-apple-darwin.tar.gz` |
| macOS Intel（x64） | `x86_64-apple-darwin.tar.gz` |

2. 解压到固定目录（Windows 可执行文件为 `pixeldraw.exe`，Linux/macOS 为 `pixeldraw`，包内附文档）。
3. **完整性校验（可选但推荐）**：每个压缩包均附带同名 `.sha256` 文件，将压缩包与校验文件置于同一目录后执行：
   - **Windows PowerShell**：`Get-FileHash <压缩包> -Algorithm SHA256` 并对照 `.sha256` 内容
   - **Linux**：`sha256sum -c <压缩包>.sha256`
   - **macOS**：`shasum -a 256 -c <压缩包>.sha256`
   - 注：校验值仅验证文件完整性，不等同于发布者身份签名。二进制目前未做代码签名或 macOS 公证，若操作系统弹出安全拦截，请在确认来源为本仓库 Release 后按系统单文件放行流程处理，**不要**关闭系统级安全防护。
4. **验证可执行文件**：

```powershell
# Windows PowerShell（替换为实际解压路径）
& "C:/Tools/PixelDraw/pixeldraw.exe" --version
& "C:/Tools/PixelDraw/pixeldraw.exe" --help
```

```sh
# Linux / macOS（以 Apple Silicon 安装包为例，按实际版本与目录替换）
tar -xzf pixeldraw-v0.3.1-aarch64-apple-darwin.tar.gz
./pixeldraw-v0.3.1-aarch64-apple-darwin/pixeldraw --version
```

### 4.2 方式二：从源码编译安装

需要 **Rust 1.96.1 或更新版本**（Edition 2024，可通过 [rustup](https://rustup.rs/) 安装）。保持使用仓库中的 `Cargo.lock` 以确保可复现构建：

```sh
git clone https://github.com/HHpetra/PixelDraw.git
cd PixelDraw
cargo install --path . --locked
pixeldraw --help
```

- `cargo install --path . --locked` 会将可执行文件安装到 Cargo 的 bin 目录（需位于 `PATH` 中，或在客户端配置中直接使用完整绝对路径）。
- 如只需在仓库内构建二进制而不全局安装，可执行 `cargo build --release --locked`，产物位于 `target/release/pixeldraw`（Windows 为 `target/release/pixeldraw.exe`）。
- 仓库根目录的 [opencode.json](opencode.json) 为开发态配置，使用 `cargo run --quiet` 从项目目录启动；面向日常使用推荐直接指向已安装的二进制绝对路径。
- CI 在 Windows、Linux 与 macOS 上持续运行构建与测试，具体状态可查看仓库 Actions 页面。

### 4.3 CLI 参数、子命令与环境变量

| 命令行形式 | 说明 |
| --- | --- |
| `pixeldraw [--output-dir PATH]` | 启动 stdio MCP 服务。`--output-dir` 指定默认导出目录（同时作为 `save_image.dir` 相对路径的基准）；未传时优先使用 MCP 客户端声明的工作空间根目录下的 `<root>/output`，客户端未提供 `roots` 时降级为服务**当前工作目录**下的 `./output`（而非源码或二进制所在目录）。重复传入 `--output-dir` 时后者覆盖前者；空路径或未知参数将报错退出。 |
| `pixeldraw -h` / `--help` | 打印用法说明并退出，不访问工作目录。 |
| `pixeldraw -V` / `--version` | 打印 `pixeldraw <version>` 并退出，不访问工作目录。 |
| `pixeldraw verify-log <log-path> [--bfp <bfp-path>]` | 离线只读校验子命令（不是 MCP 工具），重放会话作画日志并可选交叉核对 `.bfp` 成品，不访问工作目录。详情见 [第 8.3 节](#ai-verify)。 |

- **传输与日志**：服务通过 `stdin`/`stdout` 进行 MCP JSON-RPC 通信，所有运行日志固定输出到 `stderr`（启动就绪时输出 `pixeldraw mcp ready`）。
- **环境变量**：支持 `RUST_LOG`（由 `tracing_subscriber::EnvFilter` 解析，例如 `RUST_LOG=debug` 用于输出详细诊断日志）。
- **目录安全**：PixelDraw 是本地命令行工具而非文件系统沙箱，请始终将 `--output-dir` 指向用户明确可控且可写的目录。

### 4.4 MCP 客户端配置规范

配置要点：
- 传输类型为本地 **stdio**。
- 可执行文件与 `--output-dir` **强烈建议均使用绝对路径**（桌面 MCP 客户端常常不继承终端的 `PATH`，且默认工作目录不确定）。
- 配置保存后必须重启或重新加载 MCP 客户端。

**OpenCode 配置示例（推荐预编译二进制绝对路径）：**

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "pixeldraw": {
      "type": "local",
      "command": [
        "C:/Tools/PixelDraw/pixeldraw.exe",
        "--output-dir",
        "C:/Pictures/PixelDraw"
      ],
      "enabled": true
    }
  }
}
```

Linux / macOS 将可执行文件路径替换为例如 `/home/you/tools/pixeldraw` 或 `/Users/you/tools/pixeldraw`（若通过 `cargo install` 且客户端可读取 `PATH`，命令首项也可写 `"pixeldraw"`）。

**通用 `mcpServers` 客户端配置示例（Claude Desktop / Cursor 等）：**

```json
{
  "mcpServers": {
    "pixeldraw": {
      "command": "/absolute/path/to/pixeldraw",
      "args": ["--output-dir", "/absolute/path/to/output"]
    }
  }
}
```

> 注：线协议由仓库自动化集成测试覆盖；不同 MCP 客户端及版本在配置结构与图片工具结果渲染支持上可能存在差异。

---

<a id="ai-tools"></a>

## 5. MCP 工具清单与参数契约

`tools/list` 固定暴露 **6 个工具**，全部带机器可读的 JSON Schema 范围/枚举/长度约束与标准 MCP Tool Annotations，并严格启用 `additionalProperties: false`（拒绝任何未知字段）。

### 5.1 推荐调用工作流与重要约定

1. **标准流程**：`match_colors` / `list_colors`（仅在需要查色或配色时调用，非必经步骤）→ `create_canvas`（可携带首轮 `ops` 与 `sprites` 直接铺底与起稿）→ `draw_batch`（多笔合并、原子递增细化，按需传 `preview: "grid"` 自查坐标）→ `undo`（按需回退）→ `save_image`（导出落地）。
2. **串行批量提交**：多笔操作务必合并进同一次 `draw_batch` 提交，**不要并行调用多个绘制工具**。
3. **拼豆绘图原则**：优先干净的扁平色块（flat shading），克制总色数，避免无意义的抖动与杂色单豆；精细局部优先用 `grid` / `sprite`，大块面优先用 `polygon` / `rounded_rect` / 闭合填充 `curve`，对称结构用 `symmetry` / `mirror`，外缘用 `outline` 自动包边。
4. **导出模式注意**：自 `0.3.0` 起，`save_image` 省略 `output` 默认写出 `.bfp` 数据三件套而非 PNG。**当用户要求导出像素画或拼豆图纸时，必须显式传入 `output: "pixel"`、`"pattern"`、`"both"` 或 `"all"`**。

**最小端到端调用示例（花括号内为各工具的 JSON 参数）：**

```text
match_colors  {"colors":["#F7B733","#FEFFFF"],"top_k":1}
create_canvas {"width":16,"height":16,"palette":"221"}
draw_batch    {"ops":[
  {"type":"circle","x":2,"y":2,"diameter":12,"color":"C4","fill":true},
  {"type":"rect","x0":2,"y0":2,"x1":13,"y1":13,"color":"A4","fill":false,"brush":2}
]}
save_image    {"filename":"first-icon.png","output":"pixel"}
```

**空格与白豆（`H2`）严格区分示例：**

```text
create_canvas {"width":24,"height":24,"palette":"221","background":"empty"}
draw_batch    {"ops":[
  {"type":"pixels","pixels":"0 0 H2 1 0 H7 2 0 F5"},
  {"type":"pixels","pixels":"2 0 -"}
]}
save_image    {"filename":"cat","output":"all"}
```

上例最终保留 `H2` 与 `H7` 共 2 颗豆（`(2, 0)` 被 `-` 清为空格，空格不标号、不计豆数；`H2` 始终是真实白色豆，不会自动当作背景去除）。

### 5.2 六个工具逐项参数说明

#### 1. `match_colors`（只读：Oklab 感知色差匹配）

将目标十六进制颜色按 **Oklab 感知色差 `Δ`** 在色卡包中由近到远匹配为 MARD 拼豆候选，不改动画布与 undo 历史。

| 参数 | 必填 | 类型与取值约束 | 默认值 | 说明 |
| --- | :---: | --- | --- | --- |
| `colors` | 是 | `string[]`，长度 `1..=64` | — | 6 位 ASCII 十六进制色值（如 `#FF8800`、`ff8800`，`#` 可选、忽略首尾空白、大小写混写）。拒绝 3 位简写、8 位含透明度、非法字符与空串；多个非法项一次聚合报错（附 1 基序号与原值，最多列前 10 条）。 |
| `palette` | 否 | `"221"` | `"221"` | 仅接受 `"221"`（`mard-221`，`pack_id=1`）；传入已废弃的 `"24"` / `"144"` 或其他值报清晰错误、绝不静默回退。未创建画布时生效；已有画布时忽略此参数，按画布锁定色卡包匹配并在首行注明。 |
| `top_k` | 否 | 整数 `1..=10` | `3` | 每个输入色返回的候选数量；大于色卡包长度时截断；`0` 或越界整次拒绝。 |

- **返回**：每个输入色一行，按距离升序列出「中文名 色号 真实 `#RRGGBB` `Δ`」（`Δ=0.000` 为精确命中；等距候选保持色卡包既有稳定顺序）。

#### 2. `list_colors`（只读：列出色卡包）

按「中文名 色号 `#RRGGBB`」逐行列出当前色卡包（仅在需要查色时调用）。

| 参数 | 必填 | 类型与取值约束 | 默认值 | 说明 |
| --- | :---: | --- | --- | --- |
| `palette` | 否 | `"221"` | `"221"` | 未创建画布时生效；已有画布时忽略并列出已锁定的色卡包（同时注明已锁定）。传入 `"24"` / `"144"` 报工具错误。 |
| `series` | 否 | `"A" \| "B" \| "C" \| "D" \| "E" \| "F" \| "G" \| "H" \| "M"` | 省略（全量） | 仅列出指定 MARD 色系（忽略首尾空白、大小写不敏感）；非法值报错并列出合法色系。 |

#### 3. `create_canvas`（创建画布并锁定色卡包）

创建新画布、锁定色卡包、清空 undo 历史并开启一份新的会话作画日志；若创建失败（如颜色或 `ops` 非法），原有画布、undo 历史与日志保持原样不被破坏。

| 参数 | 必填 | 类型与取值约束 | 默认值 | 说明 |
| --- | :---: | --- | --- | --- |
| `width` | 是 | 整数 `1..=128` | — | 画布宽度（像素/豆格数）。 |
| `height` | 是 | 整数 `1..=128` | — | 画布高度（像素/豆格数）。 |
| `palette` | 否 | `"221"` | `"221"` | 创建时锁定，绘制中途不可更改；更换需重新调用 `create_canvas` 覆盖。传入 `"24"` / `"144"` 报工具错误。 |
| `background` | 否 | `"white" \| "empty"` | `"white"` | `"white"` 整张铺 `H2` 白豆；`"empty"` 全空格（像素导出透明、不计豆数）。 |
| `background_color` | 否 | 色卡中文名或 MARD 色号 | 省略 | 整张初始铺满该色豆；**与 `background: "empty"` 互斥**。仅作初始铺色，画布不记忆背景色，后续绘制像普通格子一样覆盖。 |
| `ops` | 否 | `DrawOp[]`，长度 `1..=1024` | 省略 | 首轮初始绘制操作，与 `draw_batch.ops` 完全同构，按顺序原子执行；任一步非法整次失败且不覆盖旧画布。初始 `ops` 构成初始画面，不计入 undo 步数（undo 从 0 开始）。 |
| `sprites` | 否 | `Record<string, SpriteDef>`，最多 64 个 | 省略 | 请求级模板字典（键非空、按原样精确匹配），与 `draw_batch.sprites` 同构，仅本次调用有效、不落画布状态。 |
| `preview` | 否 | `"pixel" \| "grid" \| "none"` | 带 `ops` 默认 `"pixel"`；不带 `ops` 默认只回文本 | `"pixel"` 返回 8× 最近邻 PNG；`"grid"` 返回带 1px 细网格线与外围 0 基坐标标注的 PNG；`"none"` 仅返回文本不编码 PNG。 |
| `context` | 否 | 任意 JSON 对象（`Record<string, any>`） | 省略 | 私有创作元数据（如 `model`、`prompt`、`note`），仅写入会话作画日志的 header 行，不参与绘制与重放。 |

- **返回**：文本结果（带 `ops` 时嵌入画布摘要与非阻塞警告）+ 按 `preview` 规则决定的预览 PNG。

#### 4. `draw_batch`（有序原子批量绘制）

将多笔绘制操作合并为单次原子提交，按数组顺序执行，只返回最终状态。

| 参数 | 必填 | 类型与取值约束 | 默认值 | 说明 |
| --- | :---: | --- | --- | --- |
| `ops` | 是 | `DrawOp[]`，长度 `1..=1024` | — | 见 [第 6 节](#ai-ops) 的 18 种操作类型。执行前全量预校验并聚合报错（最多列前 10 条带步骤序号的错误，超出注明总数；未知色号附最接近候选）。任一步非法整批拒绝、画布不变；成功且有实际格子写入时整批记 **1 步** undo（0 写入不记 undo）。 |
| `sprites` | 否 | `Record<string, SpriteDef>`，最多 64 个 | 省略 | 请求级模板字典：`{ "模板名": { "legend": { ... }, "rows": [...] } }`。与 `grid` 共用解析规则；未被引用的模板同样校验格式与颜色；仅当次调用有效，绝不写入画布状态（ADR-0001）。 |
| `preview` | 否 | `"pixel" \| "grid" \| "none"` | `"pixel"` | `"pixel"`（8× PNG）、`"grid"`（1px 网格线 + 0 基坐标标注 PNG）或 `"none"`（仅文本）。 |

- **返回**：画布摘要文本、非阻塞警告（如有）与按 `preview` 生成的预览图。

#### 5. `undo`（单向撤回绘制步骤）

撤回最近的绘制批次。

| 参数 | 必填 | 类型与取值约束 | 默认值 | 说明 |
| --- | :---: | --- | --- | --- |
| `steps` | 否 | 整数 `>= 1` | `1` | 传 `0` 报错；大于当前可撤回步数时撤回全部可用步骤；无可撤回步骤时返回工具错误。 |

- **语义**：每次有写入的 `draw_batch` 记 1 步；`create_canvas` 清空历史且其初始 `ops` 不计步；内存历史最多保留 **16 步**（更早步数被淘汰）；**单向不可恢复（无 redo）**；会话作画日志与 undo 解耦，仍完整保留被撤回的绘制。
- **返回**：撤回状态文本与 8× 预览 PNG。

#### 6. `save_image`（导出数据包、像素画或拼豆图纸）

将当前画布同一快照导出到解析后的目标目录（目录不存在时自动创建），**绝不覆盖任何已有文件**。

| 参数 | 必填 | 类型与取值约束 | 默认值 | 说明 |
| --- | :---: | --- | --- | --- |
| `dir` | 否 | 非空相对路径或绝对路径 | `--output-dir` → `<root>/output` → `./output` | 可选保存目录（不存在时自动创建）。传入相对路径时以 `--output-dir` → MCP 工作空间根目录（`roots`） → `./output` 为基准解析；传入绝对路径时直接保存到该目录。 |
| `filename` | 否 | ASCII 安全文件名（见下述规则） | 按时间戳自动命名 | 仅接受文件名，禁止路径；省略时自动命名并支持最多 100 次 `-k` 重试。 |
| `output` | 否 | `"bfp" \| "pixel" \| "pattern" \| "both" \| "all"` | `"bfp"` | 导出目标组合（见下表）。自 `0.3.0` 起默认为 `"bfp"`，导出图片须显式指定。 |
| `return_preview` | 否 | `"pixel" \| "all" \| "none"` | `"pixel"` | 与 `output` 独立控制响应附带的 PNG：`"pixel"` 恒附带 1 张与落盘倍率一致的动态放大像素画（`8..=32×`，长边 `<= 1024px`，绝不回传拼豆图纸）；`"all"` 附带本次 `output` 落盘的全部 PNG（`bfp` 时 0 张）；`"none"` 不编码任何响应 PNG。 |
| `show_brand` | 否 | `boolean` | `true` | 控制拼豆图纸（`pattern` / `both` / `all`）右上角是否显示小红书徽标与「豆图工坊」标识。**非用户明确指出取消，请保持默认 `true`**。 |

**`output` 五种导出模式对照（以 `filename: "cat"` 为例）：**

| `output` | 落盘文件 | 说明 |
| --- | --- | --- |
| `bfp`（默认） | `cat.bfp`、`cat.bflog.jsonl.zst`、`cat.manifest.json` | `.bfp` 数据三件套（规范豆子矩阵 + zstd 会话日志 + 伴随清单）。 |
| `pixel` | `cat.png` | 动态整数倍最近邻放大像素画 PNG（倍率 `8..=32×`，目标长边 `<= 1024px`），空格导出为透明。非用户明确要求不得输出 `1×` 原始像素图。 |
| `pattern` | `cat.png` | 拼豆图纸 PNG（四边 1 基序号、逐格 MARD 色号、居中 5/10 格计数线、色号与豆数图例）。 |
| `both` | `cat.png`、`cat-pattern.png` | 同一快照的像素画 + 拼豆图纸（图纸在扩展名前加 `-pattern`）。 |
| `all` | 上述全部 5 个文件 | 数据三件套 + 两张 PNG，共享同一主干名。 |

**文件名安全与原子写入规则：**
- 仅允许 ASCII 字母、数字、`.`、`_`、`-`；补全派生扩展名后每个文件名最多 **200 字节**。
- 拒绝路径分隔符、空名、尾点、空主干名（如 `.png`、`..png`）、以 `.` 或 `-` 开头（如 `.a.png`、`-a.png`）与 Windows 保留设备名；`cat`、`cat.png`、`cat.PNG`、`COM0.png`、`LPT10.png` 均合法。
- 可省略扩展名，或携带与所选 `output` 匹配的已知扩展名（`.bfp`、`.bflog.jsonl.zst`、`.manifest.json`、`.png`，大小写不敏感）；词汇表内的扩展名与 `output` 不匹配时直接拒绝，而 `cat.jpg` 这类未识别后缀保留为主干名一部分。
- 任一派生目标已存在则整次拒绝、不写任何文件；自动命名冲突重试最多 100 次，`-k` 统一插在派生后缀之前（例如 `pixeldraw-<ts>-<k>.bfp`、`pixeldraw-<ts>-<k>.png` + `pixeldraw-<ts>-<k>-pattern.png`，绝不生成 `-pattern-<k>`）。
- 每个文件独立原子写入；多文件导出非整体事务，中途遇磁盘错误或并发冲突会在报错中列出已保存文件。
- 成功文本以小写输出 `output=bfp|pixel|pattern|both|all`，报告尺寸、已用颜色数、总豆数、低频色号参考（若有），含 `.bfp` 导出时另附 `canvas_sha256`、`bfp_sha256`、`log_sha256`。

---

<a id="ai-ops"></a>

## 6. 18 种绘制操作（`ops`）详细契约

`draw_batch.ops` 与 `create_canvas.ops` 完全同构，每项以 `"type"` 区分以下恰 **18 种**操作。所有 `color` 均接受当前锁定色卡包的中文名、MARD 色号或 `"-"`（清为空格，不是 `H2` 白豆）；不接受 `#RRGGBB`。

### 6.1 像素与基础几何图元（10 种）

| `type` | 参数签名 | 算法语义与约束 |
| --- | --- | --- |
| `pixels` | `pixels: string`, `brush?: 1\|2\|4\|8` | 空格或换行分隔的 `x y color` 三元组文本（如 `"0 0 正红 0 1 纯黑"`），支持负坐标（`-128..=256`）。单载荷上限 **1 MiB**（1,048,576 字节）与 **65,536** 个落点。 |
| `line` | `x0, y0, x1, y1, color`, `brush?` | 等步长对称像素直线：步长差 `<= 1`、无 L 形拐角、方向无关、全斜率水平镜像对称。 |
| `rect` | `x0, y0, x1, y1, color, fill: bool`, `brush?` | 含端点矩形，反序自动归一化；`fill: true` 填充（忽略 `brush`），`false` 描边。 |
| `rounded_rect` | `x0, y0, x1, y1, radius: u32, color, fill: bool`, `brush?` | 含端点圆角矩形（反序归一化）。`radius = 0` 等同同参数 `rect`；超过短边一半静默钳位；正半径四角按直径 `min(2*radius + 1, min(w, h))` 的 Zingl 像素圆弧裁剪（`radius = 1` 在 `>= 3×3` 上切四角，满半径正方形与同边长 `circle` 逐格一致），严格四向对称无 L 形拐角；`fill: false` 为 1 格轮廓。 |
| `triangle` | `x0, y0, x1, y1, x2, y2, color, fill: bool`, `brush?` | 非共线按整数格心精确有理数求交并做最小对称对角桥接，顶点置换无关、等腰严格对称；共线退化为三条对称直线。`fill: false` 取填充的 1 格轮廓。 |
| `circle` | `x, y, diameter: u32 (>=1), color, fill: bool`, `brush?` | 左上角 `(x, y)` 锚定、占据 `diameter×diameter` 格（超过 512 钳位至 512）。Alois Zingl 外接矩形整数中点算法（八向对称、无 L 形拐角、`diameter = 3` 为 5 格十字）；`fill: false` 为 1 格轮廓。 |
| `ellipse` | `x, y, width: u32 (>=1), height: u32 (>=1), color, fill: bool`, `brush?` | 左上角 `(x, y)` 锚定、占据 `width×height` 格（超过 512 钳位至 512）。归一化 Zingl 外接矩形整数中点算法（四向与转置严格对称、四边全触达、无 L 形拐角）；`width == height` 与同直径 `circle` 逐格一致。 |
| `diamond` | `x, y, width: u32 (>=1), height: u32 (>=1), color, fill: bool`, `brush?` | 外接矩形锚定的像素菱形（超过 512 钳位至 512，支持奇偶宽高）：顶点锚定四边（奇边 1 格尖端、偶边 2 格尖端、四边全触达），四向与转置严格对称且无 L 形拐角；`fill: false` 为 1 格轮廓。**已废止旧参数 `cx`/`cy`/`rx`/`ry`，传入严格报错。** |
| `polygon` | `points: [i32, i32][] (3..=1024), color, fill: bool`, `brush?` | 顶点即像素格心，末点到首点自动闭合。`fill: true` 按整数格心奇偶规则（含边界）填充（共线退化返回空，自交蝴蝶结正常填充）；`fill: false` 沿闭合边用对称直线描边。 |
| `curve` | `points: [i32, i32][] (2..=1024), color`, `fill?: bool (默认 false)`, `brush?` | 2 点直线、3 点二次贝塞尔（中点控制）、4 点三次贝塞尔（中两点控制）、`>= 5` 点向心 Catmull-Rom 过点平滑样条（`α = 0.5`，不等距不过冲），经方向归一化、对称取整与 L 形拐角剔除。`fill: true` 闭合折线并按格心奇偶规则（含边界）填充且并入闭合轮廓（至少 3 点，不足整步拒绝，填充忽略 `brush`）。 |

### 6.2 点阵与模板（2 种）

| `type` | 参数签名 | 算法语义与约束 |
| --- | --- | --- |
| `grid` | `x, y, rows: string[] (非空)`, `legend?: Record<char, color>`, `scale?: 1..=8 (默认 1)`, `flip_x?: bool`, `flip_y?: bool` | 字符点阵（与 `preview: "grid"` 无关）。每行先剔除 ASCII 空白后按 Unicode 字符计列且须等宽；`.` 固定跳过不覆盖、`-` 清为空格；`legend` 键须为单字符且不得重定义 `.`、`-` 或空白（省略 `legend` 时 `rows` 仅允许 `.`、`-` 与空白）。先 `flip_x`/`flip_y` 翻转，再以 `(x, y)` 为左上角将每格铺成 `scale×scale` 实心方块并裁剪。 |
| `sprite` | `name: string, x, y`, `rotate?: 0\|90\|180\|270 (默认 0)`, `flip_x?: bool`, `flip_y?: bool`, `scale?: 1..=8 (默认 1)`, `legend?: Record<char, color>` | 精确匹配本次请求 `sprites` 字典中的模板名，以 `(x, y)` 为左上角写入。变换顺序固定：**先顺时针 `rotate` → 再 `flip_x`/`flip_y`（作用于旋转后矩阵）→ 最后 `scale` 放大**。`legend` 为局部覆盖（同名键 op 侧优先）。模板与 `grid` 共用字符解析规则。 |

### 6.3 区域编辑与构图（6 种）

| `type` | 参数签名 | 算法语义与约束 |
| --- | --- | --- |
| `flood_fill` | `x: u32, y: u32, color` | 四连通油漆桶：种子 `(x, y)` 必须在画布内；替换同色号连通区域，空格与 `H2` 白豆严格分开；`color: "-"` 清为空格。忽略 `brush`。 |
| `replace_color` | (`from, to`) **或** `map: Record<color, color>`（互斥）, 可选 `x0, y0, x1, y1` | 无状态单遍原子换色（`A→B, B→C` 绝不串色）。`from`/`to` 与非空 `map` 二选一；多键解析到同一源色却映射不同目标色时冲突拒绝。可选含端点区域必须 4 坐标全给或全省略（端点须在画布内、反序归一化）。恒等映射或 0 匹配不写画布、不记 undo。 |
| `copy_region` | `x0, y0, x1, y1`, (`dx, dy` **或** `tx, ty` 互斥), `skip_empty?: bool (默认 false)` | 复制含端点源区域（源端点须在画布内、反序归一化，源区域保留）。相对位移 `dx`/`dy`（可负）与目标左上角绝对坐标 `tx`/`ty` 必须且只能给一组。`skip_empty: false` 整块覆盖（含空格）；`true` 仅复制非空豆透明叠加。目标允许越界裁剪（完全裁空给警告、不改画布）；结果逐格无变化不记 undo。 |
| `mirror` | `axis: "horizontal"\|"vertical"`, 可选 `x0, y0, x1, y1`, `center?: f64`, `skip_empty?: bool (默认 true)` | 镜像复制（源区域一律保留，非原地翻转）。`axis` 忽略首尾空白、大小写不敏感：`horizontal` 沿垂直中轴左右复制（x 映射），`vertical` 沿水平中轴上下复制（y 映射）。`center` 须为 `0.5` 的整数倍且在 `0..=(w-1)` / `0..=(h-1)` 内，默认几何中心 `(w-1)/2.0` / `(h-1)/2.0`；设 `center2 = round(center * 2)`，源 `(sx, sy)` 映射至 `(center2 - sx, sy)` 或 `(sx, center2 - sy)`。省略区域时默认取 `sx <= floor(center)` 左半 / `sy <= floor(center)` 上半。源与目标重叠时先完整快照源区域再写入；越界裁剪；结果无变化不记 undo。 |
| `outline` | `color`, `connectivity?: 4\|8 (默认 4)`, `background?: color (默认 "-")`, 可选 `x0, y0, x1, y1` | 自动 1 格外轮廓描边：读操作前整图快照，扫描范围（默认整图，可选区域须 4 坐标全给且在画布内）内等于 `background` 且 4/8 邻域至少 1 格不等于 `background` 的格子改写为 `color`（白豆底可传 `"H2"`）。两阶段写入只包 1 格宽、绝不连锁蔓延；邻域判定不受扫描区域边界截断（只避开画布越界）。 |
| `symmetry` | `axis: "x"\|"y"\|"both"`, `center_x?: f64`, `center_y?: f64`, `ops: DrawOp[] (非空)` | 对称绘制作用域：`axis` 忽略首尾空白、大小写不敏感；`center_x`/`center_y` 为 `0.5` 整数倍（默认几何中心）。子操作按顺序执行，每步写入的每个格子（含 `-` 清空）立即同步至对称位置（`x`: `(cx2-gx, gy)`；`y`: `(gx, cy2-gy)`；`both`: 四象限；越界裁剪、中轴格只写一次）。允许嵌套 1 层 `symmetry`（最多 2 层）；展开后子操作计入整批 1024 步上限，整批仍只记 1 步 undo。 |

---

<a id="ai-rules"></a>

## 7. 通用规则、色卡包与配额上限

### 7.1 唯一色卡包 `mard-221`

- 唯一支持的色卡包为标准 MARD A–H + M 全套 221 色（不含 P/Q/R/T/Y/ZG）：`pack_id = 1`，包内序号 `1..=221` **永久冻结、严禁重编**。
- 定义固化于 [assets/mard-221.json](assets/mard-221.json)（编译期内嵌为唯一真源），行尾归一化后的 `palette_sha256` 为：
  `a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a`。
- 每颗豆的稳定身份是 `(pack_id, color_idx)` 序号对，MARD 色号恒指该色卡包的中文名与 RGB。
- 已移除旧版 24 / 144 色表模式：显式传入 `"24"` 或 `"144"` 将返回清晰的工具错误，绝不静默回退。
- `ops` 中仅接受当前色卡包的中文名、MARD 色号或 `"-"`（空格）；**绝不接受 `#RRGGBB`**；空格与 `H2` 白豆严格分开处理。

### 7.2 坐标系、笔刷与校验规则

- **坐标系**：`(0, 0)` 为左上角，`x` 向右、`y` 向下。
- **坐标边界**：
  - 几何图元端点、顶点、曲线路径点、`grid`/`sprite` 锚点及 `pixels` 落点为有界有符号整数 **`-128..=256`**：范围内负坐标与右下越界自动裁剪出贴边图形（完全裁空仅给 1 基步骤号的非阻塞警告，不报错），超出区间则整批拒绝。
  - `flood_fill` 种子与区域操作（`replace_color`、`copy_region`、`mirror`、`outline`）的 `x0/y0/x1/y1` 必须在画布内，越界整批拒绝。
- **笔刷 `brush`**：仅允许 `1`、`2`、`4`、`8`（默认 `1`），从每个落点向右下铺满 `N×N` 方块并裁剪（不要求网格对齐）；对 `pixels`、`line`、`curve` 描边及 `fill: false` 的几何图元生效，填充模式与 `flood_fill` 忽略。
- **严格校验**：全部工具请求与 18 种 `ops` 均严格拒绝未知字段（含已废止的 `diamond` `cx/cy/rx/ry`）。

### 7.3 批量配额上限汇总（`draw_batch` 与 `create_canvas.ops` 共用）

所有配额在执行第一步前完成预检查，任一超限整批拒绝且画布与 undo 历史不变：

| 限制项 | 上限 | 说明 |
| --- | --- | --- |
| 单批操作步数 | `1..=1024` | `symmetry` 子操作按展开计数 |
| `symmetry` 嵌套深度 | `<= 2` 层 | 顶层 `symmetry` 为第 1 层 |
| 单个 `pixels` 载荷 | `<= 1 MiB`（1,048,576 字节）/ `<= 65,536` 落点 | 任一超限整批拒绝 |
| 整批 `pixels` 累计 | `<= 2 MiB`（2,097,152 字节）/ `<= 65,536` 落点 | 跨同一批次内所有 `pixels` 求和 |
| `curve` 路径点 / `polygon` 顶点 | `<= 1024` 个 | `curve` 描边 `>= 2`、填充 `>= 3`；`polygon` `>= 3` |
| 单个 `grid` 或 `sprite` 模板格数 | `<= 16,384` 格 | 按 `rows × cols`（展开前，计入 `.`）计算 |
| 整批 `grid` 与 `sprite` 摆放单元总和 | `<= 65,536` 格 | 仅计非 `.` 单元，按 `scale` 放大前统计 |
| 单次 `sprites` 模板数量 | `<= 64` 个 | 未被引用的模板同样参与校验 |

### 7.4 内存状态模型、预览倍率与摘要约定

- **单画布内存模型**：每个服务实例仅维护一张内存画布，进程重启即丢失未保存内容；暂不支持从外部导入或导出 `1×` 原始尺寸像素图。
- **历史解耦**：undo 历史仅存内存（最多 16 步、单向），由 `create_canvas` 清空；会话作画日志独立记录每一步有效操作（含 `undo` 及其撤回的绘制），仅通过 `save_image` 的 `.bfp` 数据三件套写出。
- **缩放倍率**：`create_canvas` / `draw_batch` / `undo` 的 `pixel` 预览恒为最近邻 `8×` PNG；`save_image` 的落盘 `pixel` PNG 与默认 `return_preview: "pixel"` 按画布长边动态计算整数倍放大（`8..=32×`，目标长边 `<= 1024px`）。
- **画布摘要与低频色号参考**：`create_canvas`（含 `ops`）与 `draw_batch` 的成功文本附带画布摘要（宽×高、锁定色卡、剩余可撤回步数、已用颜色数、总豆数（不含空格）与按色表顺序的 `code: count`），`save_image` 附精简统计。三者在存在数量为 `1..=3` 颗的色号时，会附加一行温和的「低频色号参考」——**仅供参考、绝不自动改色或阻塞**（高光/点缀等有意用色应保留，若为误混杂色可按需用 `replace_color` 合并）。

---

<a id="ai-export"></a>

## 8. 导出产物规格、作画日志与离线校验

所有导出模式共享同一画布快照的规范化色号与占用矩阵，绝不从 RGB 像素反查色号，重叠绘制只统计最终留下的豆子。

### 8.1 `.bfp` 数据三件套

| 文件 | 作用与关键特性 |
| --- | --- |
| `<stem>.bfp` | `BFP1` 规范化豆子矩阵二进制包：确定性编码、体积紧凑，不含 RGB、中文名或完整色卡，仅存色卡包 ID 与包内序号；因画布不记忆背景色，恒为 `has_background = 0`；`canvas_sha256` 只对最终格子矩阵计算，逐格相同的画面可确定性去重。 |
| `<stem>.bflog.jsonl.zst` | zstd 压缩的会话作画日志（UTF-8 + LF JSONL）：每次成功 `create_canvas` 开启新 `session_id`（`seq` 从 1 起），只追加、永不被 `undo` 截断（被撤回的绘制保留，`undo` 行记实际生效步数）；header 锁定 `pixeldraw_version`、`git_commit`、色卡包（含 `palette_sha256`）与可选 `context`；每步记录规范化参数与 `after_sha256`。导出不清空内存日志，继续修改再另存会各自产出完整独立日志。 |
| `<stem>.manifest.json` | 伴随清单：记录 `canvas_sha256`、`bfp_sha256`、`log_sha256`、尺寸、色卡包信息、豆数统计、版本信息及实际落盘的 `bfp_file` / `log_file` 文件名。 |

### 8.2 拼豆图纸 PNG 渲染规范

- **标注与计数线**：四边为浅蓝色 1 基行列序号带，每颗豆格标 MARD 色号，空格留白不标号。计数线按拼豆板习惯居中对齐：每轴取与边长同奇偶的最大 5 的倍数作为核心区、两侧留相等 0–4 格边距（如 `52` 为 `1 + 50 + 1`，`104` 为 `2 + 100 + 2`，`50` / `100` 落在 5 和 10 的整倍数）。5 格次线为 2px 黑色（`#000000`）、10 格主线为 4px 红色（`#DC2626`，`cell < 30px` 时回退 2px 防遮字）、外框为 2px 黑色，按「次线 → 主线 → 外框」层级叠加并贯穿四边序号带。
- **尺寸、字体与压缩**：成图边长不超过 `2048px`（适配平台压缩阈值避免糊字），单格上限 `40px`；全部文字使用内置 1-bit 硬边整数倍像素点阵字体（无抗锯齿毛边），按色卡包真实最宽 3 字符统一测宽（`cell >= 38px` 用 `Regular5x7 @ 2×`，`32..=37px` 用 `Medium4x6 @ 2×`，`cell < 32px` 时如 `M15` 等 3 字符色号自动拆分为上下两行堆叠提升清晰度）；页眉含尺寸、色板、颜色数、总豆数及默认双色像素徽标（`show_brand: true`），宽图单行、小图自动折成 2–3 行防碰撞；下方图例方块两行显示色号与数量（如 `H2` / `(12)`），不含颜色名称。PNG 采用无损自动位深索引色（1/2/4/8-bit `PLTE` + 裁剪 `tRNS` + `Up` 滤波高压缩，超过 256 色自动无损回退 RGB8/RGBA8）。
- **边界说明**：仅输出 PNG，不提供 SVG/PDF、自动分页或实物 1:1 打印定位纸；绘制坐标保持 0 基。

<a id="ai-verify"></a>

### 8.3 离线校验子命令 `verify-log`

```sh
pixeldraw verify-log cat.bflog.jsonl.zst --bfp cat.bfp
```

- 自动按 zstd 魔数识别压缩的 `.bflog.jsonl.zst` 或未压缩的 `.bflog.jsonl`。
- 校验 `log_body_sha256`，使用与服务端完全一致的绘图引擎从零重放每一步并核对逐行 `after_sha256` 与最终 `canvas_sha256`；传入 `--bfp` 时额外交叉核对 `.bfp` 文件字节哈希与解码后的格子矩阵。
- 纯只读、不访问当前工作目录；全部一致退出码 **`0`**，任一失败退出码 **`1`** 并输出原因（若日志被篡改会定位至首个分叉的 `seq`）。

---

<a id="ai-troubleshooting"></a>

## 9. 故障排查

| 现象 | 原因与处理方式 |
| --- | --- |
| 在终端直接运行 `pixeldraw` 后看似卡住无响应 | **正常现象**。服务正在 `stdin` 上等待 MCP JSON-RPC 消息，`stderr` 会输出 `pixeldraw mcp ready`。请通过 MCP 客户端启动，或用 `--help` / `--version` 测试二进制。 |
| 找不到导出的文件或报目录权限错误 | 未传 `--output-dir` 时默认写入服务工作目录下的 `./output`。请在 MCP 配置中显式传入绝对路径的 `--output-dir` 并确认目录可写。 |
| `save_image` 报文件已存在或文件名非法 | 工具绝不覆盖已有文件；请更换新文件名或省略 `filename` 使用自动命名。文件名须满足 ASCII 字符、无路径/前导点或连字符、`<= 200` 字节且扩展名与 `output` 匹配。 |
| 报错未知颜色或提示 `palette` 不合法 | 仅支持 `mard-221`（`"221"`），已移除 `"24"` / `"144"`；`ops` 不接受 `#RRGGBB`。请先用 `match_colors` 匹配色号或用 `list_colors` 查表。 |
| 客户端里看不到预览图 | 确认调用时未传 `preview: "none"` / `return_preview: "none"`，并确认所用 MCP 客户端支持展示工具返回的 PNG 图片内容。 |
| 需要查看详细运行日志 | 启动服务时设置环境变量 `RUST_LOG=debug`，在 MCP 客户端的 stderr 日志面板中查看输出。 |

---

<a id="license"></a>

## 📄 补充信息、开发与版权许可

### 开发与延伸文档

提交代码前请按 [CONTRIBUTING.md](CONTRIBUTING.md) 运行全套本地检查（需 Rust 1.96.1+）：

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

- 代理绘图约定与行为摘要：[AGENTS.md](AGENTS.md)
- 领域术语与架构决策：[GLOSSARY.md](GLOSSARY.md) · [docs/adr/](docs/adr/)
- 版本变更记录：[CHANGELOG.md](CHANGELOG.md)
- 展示图库清单：[docs/images/README.md](docs/images/README.md)

### 版权与开源许可

- 本项目源代码采用 **[MIT License](LICENSE)** 开源（Copyright © 2026 HHpetra）。
- **第三方素材、字体、依赖与商标声明**请详见 [THIRD_PARTY.md](THIRD_PARTY.md)：
  - `mard-221` 色卡名称与 HEX 数值整理自 [beiyapd.com](https://beiyapd.com/zh-CN/bead-tools#mard)（仅记录数据来源，不主张上游色卡归属本仓库 MIT 许可）。
  - 拼豆图纸页眉中文点阵子集提取自 **Fusion Pixel Font 12px Proportional zh_hans**（SIL Open Font License 1.1，完整许可见 [assets/FUSION_PIXEL_OFL.txt](assets/FUSION_PIXEL_OFL.txt)）；ASCII 像素点阵表与双色徽标点阵为本项目原创（MIT）。
  - 图纸默认徽标中的「小红书」名称与标识仍为第三方商标，不包含在本仓库 MIT 许可范围内。
  - Rust 依赖各自保留原有许可（精确版本见 `Cargo.lock`，其中 `zstd` / `zstd-sys` 使用 BSD 许可路径）。
  - 仓库仅收录 `docs/images/` 中的精选展示成品；本地参考照片、截图及 `output/` 其余内容不随仓库发布，亦不授予任何底层第三方参考素材的权利。
