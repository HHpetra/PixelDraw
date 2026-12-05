# Changelog

## Unreleased

- 拼豆图纸改为先按规范化色号建好缓存再逐格绘制：进入逐格循环前一次性算出当前已用色号的 RGB、对比墨色与拟合后的色号字号，四边 1 基序号也按文本内容缓存拟合字号与字宽。128×128（16,384 格）搭配大量色号的大画布导出时，不再每格重复查色表、重复测量文字，导出明显更快。缓存不改变图纸的任何像素：同一画布的导出结果与改动前逐字节一致；字形位图仍由字形缓存单独负责，版面预算、留白与文字拟合规则都不变。

- 拼豆图纸的笔画加粗改为确定性行为：格内规范化色号与四边 1 基序号不再把同一段文字在 `cx + 0.45` 处重绘一遍来伪造粗体，而是在字形位图层面按固定权重做水平加粗。加粗结果只取决于字符、字号与加粗标志，与单元格所在行列无关，整张图纸的笔画粗细一致；加粗不改变字形的 advance 宽度与包围盒，居中与字号拟合的宽度预算不会漂移，墨迹仍落在所属单元格内。页眉统计文本、品牌名、图例色号与图例 `(count)` 保持原有的非加粗外观。

- 拼豆图纸上的文字改为按可用内宽自适应拟合，四类文本（格内规范化色号、四边 1 基序号、图例色号与图例 `(count)` 计数）共用同一套字号求解：图例两行文本都按色块内宽的 88% 缩放，最小 36px 色块下 `(16384)` 也完整落在色块内，不再冲进相邻色块之间的白色间隙；格内色号与序号同时受单元格宽高约束，按比例缩小后低于可读字号时直接跳过该笔，不再用 8px/6px 硬下限把字撑出所属单元格。

- 拼豆图纸的版面尺寸改为只在规划阶段计算一次：页眉（统计文本、Logo 与品牌名）测出的最小宽度会参与图例排布，窄画布搭配大量规范化色号时单元格不再塌缩到 1px，常见尺寸也不会再额外损失一格宽度。图例块只保留色块行本身的高度，最后一个图例色块到图片底边的留白与页顶、左右外边距一致（此前多出两倍内边距）；空画布（0 颗豆子）不再预留图例区高度，页眉、四边 1 基序号带与计数线照旧完整。

- Shape painters (`draw_line`, `draw_rect`, `draw_triangle`, `draw_circle`, `draw_ellipse`, `draw_diamond`, `draw_curve`) now resolve and validate the color after checking geometry but before rasterizing any points, so an unknown color on a huge circle, ellipse, diamond, triangle, or curve fails immediately with `UnknownColor` and leaves the canvas and undo history untouched instead of building a large rasterization first. `draw_pixels` with brush 2/4/8 now reports a footprint-specific error when an aligned landing point is on the canvas but its `N×N` footprint runs past the right or bottom edge — e.g. `笔刷 4×4 足迹 (8..12, 0..4) 超出画布 0..10 x 0..10。…` — while brush 1 keeps the short coordinate-only out-of-bounds wording.
- `draw_curve` sampling is now direction independent and tangent aware. Quadratic Beziers count steps from the symmetric control polygon (`|c-P0| + |P1-c|` in Manhattan length) and cubics from `|C1-P0| + |C2-C1| + |P1-C2|`, so reversing the path points yields exactly the same step count and an equivalent cell trajectory instead of a different one. Each Catmull-Rom segment adds the Manhattan lengths of both half-tangents (`(P2-P0)/2` at P1 and `(P3-P1)/2` at P2) to its chord span, so coincident or near-coincident waypoints with distant neighbors stay smoothly sampled instead of collapsing to the 4-step floor, while the 512-step per-segment cap is kept. Chaining consecutive samples now skips the shared cell, so no duplicate coordinate is pushed on a seam; curves remain 8-connected, include both endpoints, and are stamped through the same `stamp_points` seam with uniform (not centripetal) parameterization.
- Circle, ellipse, and diamond outlines now come from the row-convex fill: each row's span contributes its two ends plus the prefixes/suffixes missing from the spans above and below, so at most six segments per row, a stroke costs O(rows), and the fill is never materialized or put through a hash set. Shapes also rasterize through an inclusive clip rectangle: fills clip to the canvas and strokes clip to the reverse reach of the brush footprint (`1 - N` left/up through the last canvas cell), so a diameter-512 circle, a 512-wide ellipse, or a half-axis-255 diamond no longer allocates the hundreds of thousands of points that would be clipped away. The painted cells are unchanged — clipped and unclipped generation agree cell for cell, and a row at the clip edge still uses the mathematical fill for its neighbor test.
- A failed `draw_batch` now rolls back through the new `Canvas::abort_batch`, which restores the cells and the remembered background color from the pre-batch snapshot and leaves the undo history untouched (no step added, no oldest step evicted), instead of cloning the whole canvas including all 64 undo snapshots as a backup. `save_image` likewise copies only the current frame — width, height, locked palette, remembered background and cells, with no undo history or batch state — while holding the canvas lock, then encodes after releasing it; the pixel and pattern outputs, filenames and non-overwrite rules are unchanged.
- Undo snapshots are committed only after a draw actually writes a cell, so a fully clipped shape or motif issued while the 64-step history is full no longer evicts the oldest step, and consecutive zero-hit calls leave both the step count and the replayable state untouched. The history is now a deque: the oldest snapshot is evicted from the front and `undo` pops the newest from the back. `move_region` / `copy_region` derive `changed` from the `written` count of one scan instead of comparing the whole grid twice. Repainting a cell with the bead it already holds through `paint` or a shape stamp still records one step (unchanged contract, now documented), unlike `flood_fill`, `fill_background` and the transplant tools, which record nothing when no bead changes. A batch still collapses into at most one step, and a batch that writes nothing records none.
- Canvas and undo snapshots now store one canonical bead code per cell (a compact locked-palette index) instead of parallel RGB and code arrays, so a cell can never disagree with its color. The 8x preview, transplant write-back, and bead-pattern sheet read a cell's code and RGB in O(1) from its stored palette entry instead of scanning the palette, empty cells stay distinct from H2 beads, and `create_canvas` with `background_color` validates the size and color before allocating the grid. Drawing, undo, transplant, and export behavior is unchanged.
- `draw_motif`: place one of 32 embedded motifs by name at the top-left `(x, y)` of its bounding box. One canonical color per call (`-` clears a cell to empty, distinct from an H2 white bead). `scale` is an integer 1–8. Omitting it means 1; JSON `null`, fractions, strings, and booleans are rejected rather than treated as omitted. `face` JSON `null` is also rejected, including on non-dice names. Each occupied cell expands into a solid `scale×scale` block; gaps in the bitmap are not painted. The anchor must be on the canvas; overflow is clipped. The call overwrites existing cells, does not change the remembered background color, and records one undo step. A fully clipped placement writes nothing, records no undo step, and does not drop an older step when the 64-entry history is already full. A `draw_batch` op (`type: motif`) shares that step with the rest of the batch. Unknown names, a missing or out-of-range dice `face`, a `face` on any other motif, a `scale` outside 1–8, an unknown color, or an anchor outside the canvas reject the whole call. 箭头-左 is locked at 4×3 as `.#../####/..#.` The issue matrix ends with `. . # . .`; the fifth character is an empty cell past the declared width. Dropping it keeps the six occupied coordinates and does not turn the bitmap into the left-right mirror of 箭头-右. Names, sizes, and counts: 十字 3×3/5, 叉 3×3/5, 品字-缺左上 2×2/3, 品字-缺右上 2×2/3, 斜线-短 2×2/2, 斜线-长 3×3/3, 四点 3×3/4, T字-下 3×3/5, T字-上 3×3/5, T字-右 3×3/5, T字-左 3×3/5, 拐角-左上 2×2/3, 拐角-右上 2×2/3, 拐角-左下 2×2/3, 拐角-右下 2×2/3, 箭头-上 3×4/6, 箭头-下 3×4/6, 箭头-左 4×3/6, 箭头-右 4×3/6, 对勾 3×3/4, 感叹号 1×5/4, 四芒闪光 3×3/4, 五角星 5×5/13, 闪电 3×5/7, 小爱心 5×4/11, 水滴 3×4/7, 小花 5×5/13, 骰子面 3×3 with `face` 1–6 (cell count equals the face), 扑克-红心 5×4/11 (same bitmap as 小爱心), 扑克-方块 5×5/13, 扑克-梅花 5×5/12, 扑克-黑桃 5×5/13.
- `draw_diamond`: pixel diamond centered on cell `(cx, cy)` with diamond half-axes `rx` and `ry` (not top-left anchored, and not the retired ellipse `rx`/`ry`). Width and height are `2*rx+1` and `2*ry+1` (always odd). A cell is painted when its center lies inside (`|x-cx|*ry + |y-cy|*rx ≤ rx*ry`). `fill: false` is the 1-cell outline of that fill. Half-axes above 255 clamp to 255. The center must be on the canvas; parts past the edge are clipped. `rx = 0` is a vertical bar, `ry = 0` is a horizontal bar, and both 0 is a single cell. Stroke uses `brush`; fill ignores it. Also a `draw_batch` op (`type: diamond`).
- **Breaking:** `draw_circle` takes top-left `x`, `y`, and `diameter` (cell count). `draw_ellipse` takes top-left `x`, `y`, `width`, and `height`. `cx`, `cy`, `radius`, `rx`, and `ry` are removed and rejected as unknown fields. `draw_batch` rejects unknown fields on every op, so a leftover `radius` next to `diameter` fails the whole batch. A circle occupies `diameter × diameter` cells and an ellipse occupies `width × height`; a cell is painted when its center lies inside (`dx² + dy² <= 1` after normalizing to `[-1, 1]`). `fill: false` is the 1-cell outline of that fill. Diameters and axes must be integers ≥ 1 and are clamped to 512. The anchor must be on the canvas; right and bottom overflow is clipped. Convert an old radius with `diameter = 2 × radius + 1` (the anchor moves to `center − radius`). Even diameters such as 16 and 32 had no old equivalent.
- `move_region` and `copy_region`: transplant a rectangle, including empty cells, by relative `dx`/`dy` or absolute destination top-left `tx`/`ty` (exactly one pair). The block is read before the destination is written, so a one-cell overlap stays correct. Move fills the source with the current background bead, or leaves spaces when the background is empty, and does not change the remembered background color. Copy keeps the source; empty cells overwrite the destination. A source endpoint or destination rectangle outside the canvas rejects the whole call. A transplant that would not change any cell records no undo step. Both operations are `draw_batch` ops (`type: move_region` / `copy_region`).
- `fill_background`: replace every cell on the current canvas with one palette color (MARD code or Chinese name), overwriting existing artwork and empty cells. An unknown color is rejected and the canvas stays unchanged. A fill that changes nothing records no undo step; any real change is one undo step. The same operation is available in `draw_batch` as `type: fill_background`.
- `create_canvas` accepts optional `background_color` (Chinese name or MARD code). Omitting it keeps `background: white` (H2 beads) and `background: empty` (no beads). When set, every cell starts as that bead and the canvas remembers it as the current background color. `background: empty` cannot be combined with `background_color`. An unknown color does not replace an existing canvas.
- `fill_background` updates that remembered background color to the new color, including when every cell was already that color but the remembered color differed. Undo restores the previous background color together with the cells. A fill that changes neither the cells nor the remembered color still records no undo step.

## 0.2.2

- Ellipse and circle fills rasterize along the major axis and are clamped to a staircase that matches its own transpose, so `(rx, ry)` rotated by 90° now paints exactly the transposed cells of `(ry, rx)`. Tall ellipses used to come out as a 3px-wide banana while the same ellipse rotated stayed a thin lens.
- A circle is now exactly its own transpose at every radius. `r=4` used to paint `4,4,4,3,1` row extents — a notch no rotation could reproduce — and now paints `4,4,3,3,1`.
- A batch (`draw_batch`) can no longer lose its undo step when the history is full. The pre-batch snapshot is captured before the first op instead of being merged afterwards, which used to evict it as soon as the batch wrote 64 steps.
- A batch that paints nothing records no undo step, matching single drawing calls.

## 0.2.1

- Pixel-art circle and ellipse fills use midpoint half-widths so silhouettes stay round at every size: small bead circles keep their classic shape, and large circles / flat ellipses no longer collapse into cones or boxes.
- Circle and ellipse strokes remain the 1px contour of the matching fill (hollow, gap-free, stroke never outside the fill).
- Triangle strokes are the contour of the barycentric fill, so acute and flat triangles no longer draw edges outside the painted region.
- Regression tests lock circle smoothness (monotone silhouette, true equator) and triangle stroke/fill consistency.

## 0.2.0

- Shape tools: `draw_line`, `draw_rect`, `draw_triangle`, `draw_circle`, `draw_ellipse`, and `flood_fill` for large-area fills and outlines.
- `draw_batch`: submit multiple ordered ops atomically; one final preview and one undo step.
- `draw_curve`: quadratic/cubic Bezier and Catmull-Rom smooth curves through waypoints.
- `undo`: reverse recent drawing steps.
- `save_image` `output`: `pixel`, bead `pattern`, or `both` in one call.
- Pattern sheets: four-side 1-based index bands, per-cell MARD codes, center-out every-10 counting lines, and a color/count legend; sized for Xiaohongshu's 2048px limit with larger codes.
- Unify MARD color names across the 24/144/221 palettes (BeiYa color card).
- `background: empty` starts a canvas with no beads; `flood_fill` / `draw_pixels` accept `-` to clear cells.
- Symmetric Bresenham lines: A→B and B→A always cover the same pixels.
- Circle/ellipse strokes are the 1px contour of the matching fill (hollow, gap-free).
- Unify thick-brush footprints: stroke tools and `draw_pixels` stamp the same top-left `N×N` block.
- Cap circle/ellipse radii at 256 before rasterization.
- Skip undo history for draw calls that write zero pixels.
- Report unique painted cell counts instead of `stamps × brush²`.
- Keep shape and flood-fill bead state in sync (empty cells vs H2 white beads).

## 0.1.1

- Prebuilt Windows x64, Linux x64, macOS ARM64 and macOS x64 archives.
- Automated release builds with release-mode MCP tests and SHA-256 checksums.
- English and Chinese instructions for use without Rust or Cargo.

## 0.1.0

- Initial source release of the stdio MCP server.
- Locked 24/144/221 palettes and canvases up to 128 x 128 pixels.
- Atomic validation of drawing batches and aligned 1/2/4/8 brushes.
- Nearest-neighbor 8x PNG previews and exports.
- Runtime output directory, atomic non-overwriting saves, portable filenames.
- Isolated file tests, MCP smoke coverage, and cross-platform CI.
