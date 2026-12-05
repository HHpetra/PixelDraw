# 批量导向的六工具收敛

面向 AI 单轮对话多步出图，把 22 个交互式工具收敛为 6 个批量导向核心工具：`match_colors` / `list_colors` 选色、`create_canvas` 建图（可带首轮 `ops` 与请求级 `sprites` 模板）、`draw_batch` 批量绘制、`undo` 撤回、`save_image` 导出；全部绘制能力收进 `draw_batch` 与 `create_canvas` 初始 `ops` 共用的 18 种操作，逐笔工具（`draw_line`、`draw_pixels`、`draw_motif` 等）不再单独暴露。同一决策移除两类隐式状态：「当前背景色」记忆——`create_canvas` 的 `background` / `background_color` 只决定初始铺色，之后就是普通格子，`fill_background` 与 `move_region` 随之消失——以及重做栈：`undo` 成为单向历史、最多保留 16 步，撤回即丢弃。这延续了 ADR-0001 的无状态原则：服务端只保存画布格子与 undo 快照，每次调用自带全部输入，模板与选区一样不跨调用存活。理由是 AI 的真实工作方式是一轮对话里规划好一批指令：逐笔工具迫使多轮往返、每个工具描述都占用上下文，而批量原子执行让「任一步非法、整批回滚」成为唯一需要理解的失败语义，画布里也再没有一处「记住的背景色」需要各工具分别表态。

**Considered Options**:

- 维持 22 个逐笔工具、继续打补丁：对旧调用最友好，但工具面与描述持续膨胀，多轮往返的 token 成本与出错面同步膨胀，每加一个原语都要再加一个顶层工具。
- 加深交互式状态：保留背景色记忆与重做栈，再加选区/剪贴板方便微调。每份隐式状态都要回答它与 `create_canvas`、色表锁定、跨调用存活的关系，这套问题 ADR-0001 已经拒绝过一次。
- 彻底无 undo 的纯无状态：最简单，但一笔画坏只能整图重画，AI 自查循环里「撤一步」远比重建整图便宜。
- 单一万能 `draw` 工具配自由 DSL：工具数最少，但等于重新发明一门描述语言，Schema、报错与教学成本都更高。

**Consequences**:

- `tools/list` 恰好 6 个工具，`instructions` 与工具描述大幅瘦身，历史勘误与已废止参数说明移出提示词，代之以单轮工作流与扁平色块的风格指引。
- 契约集中在 18 种 `ops`：每个操作的参数集只声明一次，`create_canvas` 初始 `ops` 与 `draw_batch` 共用同一套预算（步数、`pixels` 字节/落点、`grid`/`sprite` 单元）与原子语义。
- `undo` 语义简化：一次成功 `draw_batch` 一步、上限 16 步、无 redo；撤多了只能重画，`create_canvas` 从 0 步重新开始。
- 背景铺色成为普通格子：换色、复制、镜像不再需要「恢复到背景色」这类分支规则，行为只取决于格子内容。
- 破坏性迁移：旧调用方需要改写——`draw_motif` 改用 `sprite` / `grid`，`fill_background` 改用 `create_canvas` 的 `background_color` 或 `rect` 整张填充，`move_region` 改用 `copy_region` 加 `replace_color`，`flip_region` 改用 `mirror`（镜像复制、源保留），`inspect_canvas` 的摘要随绘制与导出返回；已废止参数（如 diamond 的 `cx`/`cy`/`rx`/`ry`）传入直接报错而不是静默忽略。
- 请求级 `sprites` 模板只在单次调用内有效、不写入画布状态，与 ADR-0001 的搬运语义保持一致。
