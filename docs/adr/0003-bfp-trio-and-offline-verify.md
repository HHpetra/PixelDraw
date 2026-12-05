# 色卡包收敛与 .bfp 数据三件套

数据面收敛为「唯一外置色卡包 + `.bfp` 数据三件套 + 只追加会话日志 + 离线校验」五项一体的决策：①只保留 `mard-221` 外置色卡包——完整色卡抽离为规范化的外置 JSON（`assets/mard-221.json`，编译期内嵌为唯一真源），`pack_id = 1`、包内序号 `1..=221` 与旧 221 色主表 1:1 对齐并**永久冻结、严禁重编**，每格身份是 `(pack_id, color_idx)` 稳定标识（`(0, 0)` 保留给空格），`palette_sha256` 口径为「先把 `\r\n` 与孤立 `\r` 归一为 `\n`、不含 BOM 的 JSON 文本 UTF-8 字节」的 SHA-256（64 位小写十六进制），mard-221 实测值 `a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a`；②`.bfp`（`BFP1`）成为 `save_image` 的默认导出并成组落盘三件套——`<stem>.bfp`（不含 RGB、中文名与完整色卡的紧凑豆子矩阵，只引用色卡包 ID 与包内序号）、`<stem>.bflog.jsonl.zst`（zstd 压缩的会话作画日志）、`<stem>.manifest.json`（含 `canvas_sha256` / `bfp_sha256` / `log_sha256` 的伴随清单），编码确定性规范化，同一最终画面永远逐字节一致；③`canvas_sha256` 只对最终格子矩阵取规范化 SHA-256、**忽略背景色**（`codec` 与局部 `pack_slot` 下标同样忽略），让去重流水线把「逐格一致、仅背景记忆不同」的两张图纸判为同一张；④会话作画日志自 `create_canvas` 起**只追加、永不截断**，与 `undo` 的 16 步快照上限彻底解耦——被撤回的绘制永远保留在日志里，`undo` 行记实际生效步数（`min(请求步数, 可撤回步数)`）使离线重放可复算；⑤`verify-log` 是离线 CLI 子命令（`pixeldraw verify-log <log-path> [--bfp <bfp-path>]`）而不是 MCP 工具——校验是运维与举证动作，不该占用六工具面与模型上下文。两项既有立场在此明确衔接：ADR-0001 的无状态原则——三件套各自自足、不给服务端引入任何新会话状态之外的记忆；ADR-0002（#53）「画布不记忆背景色」——导出恒 `has_background = 0`、不写 `background_color` 字节，但 BFP1 编解码器**完整保留 bit 4 的背景色能力**，因为它是 BeadFabGallery 的跨仓格式契约。另有一项跨仓口径备忘：PackBits RLE「从左到右贪心、重复段当且仅当严格更小、段边界最左最长」的分段规则是 PixelDraw 侧确定的同实现确定性口径（解码端接受任何合法 PackBits 分段），若 BeadFabGallery 也编码 `.bfp` 并要求字节级一致，须把这段贪心规则补进跨仓契约。

**Considered Options**:

- 保留 24 / 144 / 221 三套色表：对旧调用最友好，但色号下标映射复杂度翻倍、与「规范化色号为唯一真源」冲突，且未来多色卡包组合需要的是 `(pack_id, color_idx)` 而不是又一套子集表。
- 只导 PNG、不建 `.bfp` 数据面：现有工作流零改动，但百万级图纸的存储与带宽开销无法承受，从 RGB 反查色号既低效又会漂移，去重与离线还原都没有锚点。
- 日志复用 `undo` 快照（只留 16 步）：实现最省，但超过 16 步的创作过程与被撤回的绘制全部丢失，版权举证要的是完整过程而不是终局快照。
- 把校验做成 MCP 工具（如 `verify_log` 工具）：调用方便，但校验是离线运维与举证动作，塞进工具面会膨胀 `tools/list` 与模型上下文，还让「纯本地 stdio 绘图服务」多出一个与绘图无关的职责。
- `canvas_sha256` 把背景色计入哈希：实现直白，但两张逐格一致、仅初始铺色路径不同的图纸会得到不同哈希，去重语义直接失效。
- 作画日志随 `undo` 截断或只记生效差异：日志更短，但重放要靠猜、被撤回的绘制消失，「绘制 → 审视 → 撤回 → 调整」的真实过程无法还原。

**Consequences**:

- 破坏性变更：`save_image.output` 默认值由 `pixel` 改为 `bfp`（省略 `output` 即落盘三件套），MARD 24 / 144 色表模式被移除——`palette` 只剩 `"221"`（可省略），显式传 `"24"` / `"144"` 返回清晰的工具错误、绝不静默回退。
- 数据面新增三件套：`output=bfp`（默认）写 `<stem>.bfp` + `<stem>.bflog.jsonl.zst` + `<stem>.manifest.json`，`output=all` 再加两张 PNG 共五份共享主干名，`pixel` / `pattern` / `both` 的 PNG 行为逐字节兼容旧行为；`return_preview` 与 `output` 独立（默认仍回 1 张 8 倍像素画，`none` 零 PNG）。
- 依赖新增：`sha2`（`canvas_sha256` / `palette_sha256` / 文件字节哈希）、`zstd`（日志压缩，经 `zstd-sys` 内嵌 zstd C 源）、`serde_json`（日志与清单序列化，从 dev-dependency 转正）；跨平台静态构建不受影响。
- PixelDraw 仍保持**纯本地**：stdio MCP、零网络监听、零数据库凭证；`verify-log` 只读本地文件、不读工作目录。
- 跨仓契约注意两处：`has_background` 的 bit 4 能力由编解码器保留、PixelDraw 导出恒 0；RLE 贪心分段规则如需跨仓字节级一致，要补进 BeadFabGallery 的格式契约。
- `undo` 语义不变（16 步、单向、无 redo），但与日志解耦：撤回只回退画布，作画日志保留被撤回的绘制；`verify-log` 用真实 `Canvas` 复刻同一 16 步压栈/淘汰序列做重放，逐行核对 `after_sha256`、终局核对 `canvas_sha256`（可选交叉核对 `.bfp`），全部通过退出码 0、任一失败 1。
