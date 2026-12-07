# PixelDraw

[English](README.md) | [简体中文](README.zh-CN.md)

A local MCP server that lets AI draw pixel art through explicit coordinates
and constrained MARD palettes, rather than text-to-image generation.

Rust executes the drawing commands; your MCP client supplies the model.
PixelDraw itself needs no API key and exposes no network listener.

## What it does

PixelDraw gives an AI assistant a small drawing workspace. You describe what
to draw in your MCP client; the assistant picks a palette, creates a canvas and
lays the picture down in ordered batches — pixel stamps, lines, rectangles,
triangles, circles, ellipses, diamonds, curves, character grids, sprites,
polygons, rounded rectangles, flood fill, color replacement, region copies,
mirrors, automatic outlines and symmetric drawing scopes. After each pass it
reviews the returned preview, keeps adjusting (undo is available), then saves
when satisfied.

- **Precise pixel placement:** draw on a 1..128 pixel-wide and -high canvas
  with explicit coordinates, rather than asking an image model to imitate pixels.
- **Constrained colors:** one frozen external color-card pack, `mard-221`
  (`pack_id = 1`, codes `A1..M15` permanently frozen), addressed by code or by
  the pack's Chinese names. `list_colors` prints each bead's `#RRGGBB` value and
  can filter to a single MARD series, while `match_colors` maps any `#RRGGBB`
  target to the nearest MARD beads by perceptual (Oklab) color distance. The
  removed 24/144 table modes answer a clear tool error instead of silently
  falling back.
- **Batch-oriented tools:** six tools cover the whole workflow; every drawing
  step lives in `draw_batch` (or `create_canvas`'s initial `ops`) and a batch is
  atomic — an invalid step rejects it without partially painting it.
- **Composition primitives:** character grids and sprites for fine details,
  polygons, rounded rectangles and filled curves for large flat areas, `symmetry`
  and `mirror` for symmetric structures, `outline` for a one-cell contour.
- **Brush sizes:** 1x1, 2x2, 4x4 and 8x8 stamps, also used as line/curve/stroke
  width; no grid alignment is required and overhang clips at the canvas edge.
- **Immediate previews:** drawing and `create_canvas` calls with initial `ops`
  return an 8x nearest-neighbor PNG so an image-capable client can display the
  current canvas; a bare `create_canvas` (no `ops`) answers with text only and
  never ships an empty-canvas PNG.
- **One-way undo:** `undo` reverses recent batches (up to 16 steps); an undone
  step is gone and cannot be restored — there is no redo. The session log keeps
  the undone draws anyway.
- **Compact data export:** `save_image` defaults to a `.bfp` data trio — the
  canonical `BFP1` bead matrix, the compressed session drawing log and a
  manifest with content hashes — with dynamically upscaled pixel art (integer
  nearest-neighbor scale `8..=32x`, targeting a long side `<= 1024px`) and the
  labelled bead pattern sheet still available as PNG exports. Files land in a
  configurable directory without overwriting existing work.
- **Offline verification:** `pixeldraw verify-log` replays a session log from
  zero and checks every hash (optionally against the `.bfp`) — a local,
  read-only CLI for provenance and regression checks.

Use it for small icons, pixel-art illustrations, and experiments with tool-driven
AI drawing. It is not a standalone AI model, a photo converter, or a full image editor.

## Gallery

Selected existing artwork from this project's `output/` directory, copied to
`docs/images/` for GitHub display. The source canvases below are enlarged 8x
in the exported PNGs; these examples do not guarantee identical model output.

| Croissant | Seaside sunset | Temple of Heaven |
| --- | --- | --- |
| ![Pixel-art croissant](docs/images/croissant-32x32.png) | ![Pixel-art seaside sunset](docs/images/seaside-sunset-32x32.png) | ![Pixel-art Temple of Heaven](docs/images/temple-of-heaven-64x64.png) |
| 32x32 canvas | 32x32 canvas | 64x64 canvas |

## Install

### Download a binary (no Rust required)

Open [Releases](https://github.com/HHpetra/PixelDraw/releases/latest), expand
**Assets**, and download the archive for your system. Do not choose GitHub's
automatically generated **Source code** archives.

| System | Archive suffix |
| --- | --- |
| Windows x64 | `x86_64-pc-windows-msvc.zip` |
| Linux x64 (glibc 2.35+, e.g. Ubuntu 22.04+) | `x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon (ARM64) | `aarch64-apple-darwin.tar.gz` |
| macOS Intel (x64) | `x86_64-apple-darwin.tar.gz` |

Extract the archive to a permanent folder. It contains `pixeldraw.exe` on
Windows or `pixeldraw` on Linux/macOS, plus documentation. No Rust, Cargo,
Git or separate model runtime is needed for the server.

Windows PowerShell (example after extraction):

```powershell
& "C:/Tools/PixelDraw/pixeldraw.exe" --version
& "C:/Tools/PixelDraw/pixeldraw.exe" --help
```

Linux/macOS (substitute the actual extracted directory):

```sh
tar -xzf pixeldraw-v0.3.1-aarch64-apple-darwin.tar.gz
./pixeldraw-v0.3.1-aarch64-apple-darwin/pixeldraw --version
```

Use the executable's **absolute path** in your client's MCP configuration:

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

On Linux/macOS replace the executable with a path such as
`/home/you/tools/pixeldraw` or `/Users/you/tools/pixeldraw`, and choose your own
output directory. This OpenCode example does not invoke Cargo. Restart or
reload the MCP client after configuration. The client starts the server;
double-clicking the executable does not open a drawing window.

Each archive has a `.sha256` file. Compare it with `Get-FileHash <archive>
-Algorithm SHA256` in PowerShell, `sha256sum -c <archive>.sha256` on Linux,
or `shasum -a 256 -c <archive>.sha256` on macOS. Keep archive and checksum in
the same directory. Checksums verify integrity, not publisher identity.
The binaries are not code-signed or notarized; macOS or Windows may show a
security warning. Verify the download source before using the OS's per-file
approval flow; do not disable system-wide security protections.

### Build from source (developers)

Install Rust 1.96.1 or newer using [rustup](https://rustup.rs/), then:

```sh
git clone https://github.com/HHpetra/PixelDraw.git
cd PixelDraw
cargo install --path . --locked
pixeldraw --help
```

The executable is installed into Cargo's bin directory, which must be on PATH.
Prebuilt packages are available starting with v0.1.1. CI checks Windows,
Linux and macOS; inspect the Actions results for platform status.

## Connect an MCP client

Configure a stdio server with command `pixeldraw` and arguments
`["--output-dir", "/absolute/path/to/art"]`. Use an absolute executable path
if your desktop client does not inherit Cargo's PATH. On Windows, use a path
such as `C:/Users/you/Pictures/PixelDraw`.

For OpenCode, merge this entry into your configuration:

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

Replace the example path with your own. The repository's `opencode.json` is
a development configuration that runs Cargo from the project directory.
The wire protocol is covered by an automated smoke test; individual client
versions may differ in image display and configuration support.

## Draw your first image

Ask your client:

> Please use MCP tools to draw a pixel-art seaside sunset. The canvas size should be 32*32.

Match a palette first, then draw in batches and review each preview. Minimal
workflow (arguments shown as JSON):

```text
match_colors  {"colors":["#F7B733","#FEFFFF"],"top_k":1}
create_canvas {"width":16,"height":16,"palette":"221"}
draw_batch    {"ops":[
  {"type":"circle","x":2,"y":2,"diameter":12,"color":"C4","fill":true},
  {"type":"rect","x0":2,"y0":2,"x1":13,"y1":13,"color":"A4","fill":false,"brush":2}
]}
save_image    {"filename":"first-icon.png","output":"pixel"}
```

This produces a filled circle and a stroked rectangle in a 512x512 PNG
(dynamically upscaled 32x). The
explicit `"output":"pixel"` is shown because the default changed in 0.3.0:
omitting `output` now writes the `.bfp` data trio instead of a PNG (see below).
Tool calls return PNG image content and text; use an MCP client that can display
image tool results.

## Choosing an export

`save_image.output` accepts five values. Since 0.3.0 omitting it writes the
`.bfp` data trio, not a PNG:

| output | Result with `filename: "cat"` |
| --- | --- |
| `bfp` (default since 0.3.0) | `cat.bfp`, `cat.bflog.jsonl.zst`, `cat.manifest.json` — the data trio |
| `pixel` | `cat.png`: dynamically upscaled pixel art (`8..=32x`, long side `<= 1024px`), with transparent empty cells |
| `pattern` | `cat.png`: a labelled bead pattern sheet |
| `both` | `cat.png` and `cat-pattern.png` |
| `all` | the trio plus both PNGs — five files sharing one stem |

`return_preview` works independently of `output`: `pixel` (default) always
returns one dynamically upscaled pixel-art preview PNG (`8..=32x`, long side
`<= 1024px`, matching the disk `pixel` export scale), `all` returns every PNG
this `output` wrote (none for `bfp`), and `none` returns paths and statistics
only without encoding any response-side PNG. Pixel outputs always default to
upscaled nearest-neighbor PNGs — do not export `1x` raw pixel images unless the
user explicitly asks for one.

`show_brand` (boolean, default `true`) toggles the top-right Xiaohongshu badge
and `豆图工坊` brand mark on pattern sheets (`pattern` / `both` / `all`). Keep
the default `true` unless the user explicitly asks to remove it.

The data trio:

- `cat.bfp` — the `BFP1` canonical bead matrix: deterministic, compact and
  free of RGB values, Chinese names and the full color table; it references
  only the color-card pack id and per-pack index, so downstream tools can
  re-render or de-duplicate without guessing codes from pixels.
- `cat.bflog.jsonl.zst` — the session drawing log, append-only from
  `create_canvas` onward and never truncated by `undo` (undone draws stay in
  the log; each `undo` line records its effective step count), compressed with
  zstd. The header locks `pixeldraw_version`, `git_commit` and the palette pack
  (`palette_sha256` included).
- `cat.manifest.json` — the companion manifest with `canvas_sha256`,
  `bfp_sha256`, `log_sha256`, size, pack ids, bead counts and version info;
  `bfp_file` / `log_file` name the files actually written.

Pattern sheets place a MARD code in each occupied cell and a light-blue index band with one-based numbers on all four sides. Counting lines divide each sheet into a centered 5- and 10-bead grid matching physical pegboards: each axis takes the largest parity-matched multiple of 5 as its centered core (equal 0–4 bead margins on both edges, with no size-specific special cases; e.g. `52` becomes `1 + 50 + 1` with lines at `1, 6, 11, …, 51`, `104` becomes `2 + 100 + 2` leaving 4 margin beads per axis with lines at `2, 7, 12, …, 102`, and `50`/`100` place lines at exact multiples of 5 and 10). Minor 5-bead lines are 2 px black (`#000000`), major 10-bead lines are 4 px red (`#DC2626`, scaling down to 2 px when `cell < 30` px so tight labels never clip), and the outer frame is 2 px black (`#000000`), drawn in ascending priority order across the grid and index bands. The header shows size, palette, color count, and bead count alongside a crisp 2-color pixel-font Xiaohongshu badge and 豆图工坊 (omitted with `show_brand: false` when the user explicitly asks to hide it), staying on one row for wide sheets and wrapping cleanly into two or three rows on smaller sheets so text and badge never collide. Square swatches below show the code and count on two lines, such as `H2` and `(12)`, without color names. Exported sheets stay within 2048px per side (Xiaohongshu recompresses larger images and small codes lose sharpness), sizing cells up to 40px whenever space allows; exported PNGs use lossless automatic-depth indexed palettes (1/2/4/8-bit `PLTE`, trimmed `tRNS` when transparent) with `Up` row filtering and high compression (transparently falling back to RGB8/RGBA8 above 256 unique colors) for compact files; all text is rendered with integer-scaled, hard-edge 1-bit pixel bitmap fonts (no anti-aliasing fringe) measured against the locked pack's real widest 3-character code (`Regular5x7 @ 2x` on `cell >= 38px` matching 2-character code height, `Medium4x6 @ 2x` on `cell = 32..=37px`), and on tighter cells (`cell < 32px`, such as 64×64 to 128×128 sheets) 3-character codes like `M15` stack onto two lines (`M` over `15`) to keep strokes crisp and legible. Rendering uses built-in bitmap fonts (with the header CJK subset derived from Fusion Pixel 12px under SIL OFL 1.1; see `THIRD_PARTY.md`) and needs no Python, system fonts, or network. Pattern sheets are PNG only, without SVG/PDF, pagination, or physical 1:1 printing. Drawing coordinates remain zero-based.

```text
create_canvas {"width":24,"height":24,"palette":"221","background":"empty"}
draw_batch    {"ops":[
  {"type":"pixels","pixels":"0 0 H2 1 0 H7 2 0 F5"},
  {"type":"pixels","pixels":"2 0 -"}
]}
save_image    {"filename":"cat","output":"all"}
```

The default `background: "white"` fills the canvas with H2 beads. `empty` starts without beads. Optional `background_color` (a MARD code or Chinese name) fills every cell with that bead as the initial fill — the canvas keeps no remembered background color, so later steps rewrite those cells like any others. `background: "empty"` cannot be combined with `background_color`. Use `-` to clear cells, with the same brushes and batch validation as painting. H2 always means a real white bead; empty cells have no code label and are excluded from totals. The example uses two beads. No white region is automatically removed as background.

All exports share one snapshot with canonical bead codes and occupancy, never RGB-to-code inference. Overlapping strokes count only the final cells. Because the canvas remembers no background color, the exported `.bfp` always encodes `has_background = 0`, and `canvas_sha256` hashes only the final cell matrix — two pictures that are cell-for-cell identical de-duplicate to the same hash.

Each file is saved atomically and existing files are never overwritten: if any derived target exists, the whole set is refused before anything is written. Multi-file exports are not a transaction: on a late disk error or concurrent collision, the error lists already saved files. Automatically named sets retry numeric suffixes for collisions (up to 100), and the retry suffix is inserted before every derived suffix (`pixeldraw-<ts>-<k>.bfp`, `pixeldraw-<ts>-<k>.png` + `pixeldraw-<ts>-<k>-pattern.png`). The success message prints the lowercase `output` value (`output=bfp|pixel|pattern|both|all`) and, whenever a `.bfp` is written, the `canvas_sha256`, `bfp_sha256` and `log_sha256` lines. Derived filenames must also fit the 200-byte limit; an overlong name fails before writing.

## Session logs and offline verification

Every successful `create_canvas` starts a fresh session log (a new `session_id`,
`seq` restarting at 1); a failed `create_canvas` keeps the previous canvas and
log untouched. The log records every effective call — including `undo` steps and
the draws they reverted — so the full creative process survives for provenance.
Exporting does not clear the in-memory log: saving, continuing to draw and
saving again under a new name yields two complete, independent logs.

Replay a log offline with the CLI subcommand (not an MCP tool):

```sh
pixeldraw verify-log cat.bflog.jsonl.zst --bfp cat.bfp
```

`verify-log` reads either the compressed `.bflog.jsonl.zst` or an uncompressed
`.bflog.jsonl` (recognized by the zstd magic bytes), checks `log_body_sha256`,
replays every step through the exact drawing engine, compares each
`after_sha256` and the final `canvas_sha256`, and with `--bfp` also the `.bfp`
byte hash and decoded matrix. Everything checks out → exit code 0; any failure →
exit code 1 with the reason (a tampered log names the first diverging `seq`).
The command is read-only and never touches the working directory. PixelDraw
itself stays purely local: a stdio MCP server with no network listener and no
database credentials.

## Tools and constraints

The server exposes 6 tools:

| Tool | Behavior |
| --- | --- |
| `match_colors` | Perceptual palette matching (read-only). `colors` takes 1..=64 hex values such as `#FF8800` or `ff8800` (optional `#`, surrounding whitespace ignored, 6 ASCII hex digits, mixed case); 3-digit shorthand, 8-digit values with alpha, illegal characters and empty strings are rejected, and every illegal item is reported in one aggregate with its 1-based position and raw value (at most the first 10 listed). Each input color answers one line of the nearest MARD beads — Chinese name, code, real `#RRGGBB` and the Oklab distance `Δ` — nearest first (`Δ=0.000` is an exact hit; equal distances keep the pack order). `top_k` (1..=10, default 3) sets the candidates per color and truncates to the pack length; `0` or out-of-range rejects the call. `palette` accepts only `"221"` (the one `mard-221` pack, `pack_id=1`) and may be omitted; the removed `"24"` / `"144"` values fail with a clear tool error. It applies before a canvas exists; with a canvas the locked pack wins and the first line says so. Never touches the canvas or the undo history. |
| `list_colors` | Lists the pack as `name code #RRGGBB` lines: the locked pack once a canvas exists (noted as locked), or the requested `palette` (`"221"` only) before creation. The optional `series` filter lists exactly one MARD series (`A`/`B`/`C`/`D`/`E`/`F`/`G`/`H`/`M`, surrounding whitespace ignored, case-insensitive); an illegal value fails as a tool error naming the legal series. Optional lookup only. |
| `create_canvas` | Creates a `width` x `height` canvas (1..128 each) and locks the color-card pack (`palette` accepts only `"221"` or can be omitted; locked at creation, re-create to switch). `background` is `white` (default, H2 beads) or `empty` (no beads, transparent in the pixel export, excluded from bead totals); `background_color` (Chinese name or MARD code) fills every cell as the initial fill and cannot be combined with `empty` — there is no remembered background color. An unknown color does not create or replace a canvas. Optional `ops` and `sprites` build the first picture in one call through the same pre-checked atomic batch path as `draw_batch` (1..=1024 steps; any illegal step fails the call and leaves the previous canvas, its history and the preview untouched). The initial `ops` are the initial picture: `undo` starts at zero steps, and `create_canvas` clears the history. `preview` picks `pixel` (8x PNG), `grid` (1px grid lines with 0-based coordinate labels) or `none` (text only): with `ops` the default is `pixel`, without `ops` and without an explicit `preview` the answer is text only. Optional `context` carries private creation metadata (`model` / `prompt` / `note`) into the session log header only. With `ops` the success text embeds the canvas summary. |
| `draw_batch` | Ordered atomic batch of the 18 op types below: any illegal step (colors included) rejects the whole batch with the canvas unchanged, and a successful batch with writes records exactly one undo step. Pre-execution validation aggregates errors (at most the first 10 with step numbers, the total noted when there are more) and lists closest candidates for unknown colors. `ops` takes 1..=1024 steps (`symmetry` children count expanded); `sprites` defines up to 64 request-scoped templates, valid for this call only and never stored on the canvas (ADR-0001); `preview` is `pixel` (default), `grid` or `none`. The success text embeds the canvas summary and non-blocking warnings. |
| `undo` | Reverses recent drawing steps (`steps` optional, an integer ≥ 1 — passing 0 is an error; default 1; over-asking reverts every available step, and none left is a tool error). One successful `draw_batch` is one step; `create_canvas` clears the history and its initial `ops` are not a step. The history keeps at most 16 steps and evicts the oldest; it is one-directional — an undone step is gone and there is no redo (the session log still keeps the reverted draws). Answers with the 8x preview. |
| `save_image` | Exports into `--output-dir`, never overwriting an existing file. `output` is `bfp` (default since 0.3.0 — the data trio `<stem>.bfp` + `<stem>.bflog.jsonl.zst` + `<stem>.manifest.json`), `pixel` (dynamically upscaled pixel art PNG: integer nearest-neighbor `8..=32x`, long side `<= 1024px`), `pattern` (bead pattern sheet PNG), `both` (the two PNGs, the second file gains `-pattern`) or `all` (the trio plus both PNGs — five files sharing one stem). Each file lands atomically; a multi-file export is not a transaction and any pre-existing derived target refuses the whole set before writing. `return_preview` is independent of `output`: `pixel` (default — one dynamically upscaled pixel-art PNG matching disk scale, `8..=32x`, long side `<= 1024px`), `all` (every PNG this `output` wrote; none for `bfp`) or `none` (paths and statistics only). Optional `show_brand` (default `true`) controls the top-right Xiaohongshu badge and `豆图工坊` mark on pattern sheets (`pattern` / `both` / `all`); do not pass `false` unless the user explicitly asks to hide it. Pixel-art exports default to dynamically upscaled PNGs rather than `1x` raw images unless explicitly requested. Filenames take ASCII letters, digits, dots, underscores and hyphens only — no paths, empty stems, trailing dots, leading `.`/`-` (`.png`, `..png`, `.a.png`, `-a.png` are rejected) or Windows device names — at most 200 bytes per completed name; bring no extension or one matching the chosen `output` (`.bfp` / `.png` and friends, case-insensitive). Omitting `filename` auto-names with up to 100 numeric collision retries, the `-k` suffix inserted before every derived suffix. The success text reports used colors, total beads (plus `canvas_sha256` / `bfp_sha256` / `log_sha256` when a `.bfp` is written) and the low-frequency bead reference when present. |

`draw_batch` ops — shared verbatim by `create_canvas`'s initial `ops` — are
exactly 18 types:

`pixels` / `line` / `rect` / `triangle` / `circle` / `ellipse` / `diamond` / `curve` / `grid` / `polygon` / `rounded_rect` / `flood_fill` / `replace_color` / `copy_region` / `mirror` / `outline` / `sprite` / `symmetry`

- `pixels`: whitespace- or newline-separated `x y color` triples; `-` clears a cell. One payload is at most 1 MiB (1048576 bytes) and 65536 stamps.
- `line` / `rect` / `triangle`: pixel-art primitives (`line` uses uniform-run symmetric rasterization with no L-corners; `triangle` uses exact integer cell-center edge intersections with minimal symmetric gap bridging and vertex-permutation invariance); `fill` selects filled vs stroked and strokes use `brush` width. Rectangular endpoints are inclusive and reversed corners normalize.
- `circle` / `ellipse`: top-left `(x, y)` with `diameter`, or `width` and `height` (integers ≥ 1, values above 512 clamp to 512), rasterized with Alois Zingl's canonicalized bounding-box integer midpoint algorithm (full box coverage, exact transpose symmetry, 8-fold circle symmetry, zero L-corners; `diameter: 3` is a 5-cell cross). `fill: false` paints the 1-cell outline of that fill; `width == height` matches the circle of that diameter.
- `diamond`: apex-anchored pixel diamond sized by its bounding box `(x, y, width, height)` (integers ≥ 1, above 512 clamp to 512, odd sides get 1-cell tips and even sides get 2-cell tips), touching all four edges with strict 4-fold and transpose symmetry and zero L-corners; `fill: false` is the 1-cell outline. The retired `cx`/`cy`/`rx`/`ry` parameters are strictly rejected.
- `curve`: `[x,y]` points (2..=1024): 2=line, 3=quadratic Bezier, 4=cubic Bezier, 5+=centripetal Catmull-Rom (`α=0.5`, overshoot-free) through every point, with direction canonicalization, symmetric rounding, and pixel-perfect L-corner pruning. `fill: true` closes the sampled polyline and fills it by the boundary-inclusive integer cell-center parity rule (at least 3 points or the step is rejected); `fill: false` (default) strokes the sampled curve.
- `grid`: a character matrix expanded cell by cell. `legend` maps single characters to canonical codes or `-`; `.` skips without overwriting and `-` clears to empty. Rows strip ASCII whitespace before counting columns. Placed at `(x, y)` with `flip_x`/`flip_y` applied before the `scale` (1..=8) block expansion. Unrelated to the `grid` preview mode.
- `sprite`: places a named template from the request-scoped `sprites` dictionary at `(x, y)`. Transform order is fixed: `rotate` (0/90/180/270), then `flip_x`/`flip_y`, then `scale` (1..=8). An optional per-op `legend` overrides the template's mapping. Templates use the `grid` parsing rules and are validated even when never placed.
- `polygon`: 3..=1024 `[x,y]` cell-center vertices, auto-closed from the last back to the first; `fill` fills by the boundary-inclusive integer cell-center parity rule (collinear rings return empty; self-intersecting bowties fill normally), `fill: false` strokes the closed outline.
- `rounded_rect`: corner-to-corner rectangle (inclusive endpoints, reversed corners normalize) plus `radius`: 0 matches the same `rect`, values above half the short side clamp silently, and positive radii round each corner with a Zingl pixel-circle arc of diameter `min(2*radius + 1, min(w, h))` (`radius: 1` rounds corners on boxes ≥ 3×3; full-radius squares match `circle`); `fill: false` is the 1-cell outline.
- `flood_fill`: four-connected replacement of the seed's bead code (the seed must be on the canvas); empty cells are distinct from H2 white beads; `-` clears to empty.
- `replace_color`: stateless replace color — either a `from`/`to` pair or a non-empty `map` of batch mappings, mutually exclusive (conflicting sources rejected; single-pass, so `A→B, B→C` never chains) — over the whole canvas or one inclusive region (all four coordinates or none, reversed corners normalized). Identity mappings and zero matches write nothing and record no undo step.
- `copy_region`: copies an inclusive source rectangle by relative `dx`/`dy` or absolute `tx`/`ty` (exactly one pair; source endpoints must be on the canvas). The source stays; `skip_empty` (default `false`) switches between whole-block overwrite and a transparent overlay of beads only. The destination may overhang and clips to the canvas; a fully clipped destination warns and writes nothing. A copy identical to its input records no undo step.
- `mirror`: mirror-copies a source area — an explicit inclusive region, or the left/top half of the canvas by default — to the far side of the axis (`horizontal` flips x, `vertical` flips y; trimmed, case-insensitive) around a `center` that is a multiple of 0.5 (default: geometric center, aligned for odd and even sizes). The source is always kept; `skip_empty` defaults to `true`. Out-of-canvas mirror targets clip; an unchanged result writes nothing.
- `outline`: wraps the subject with a one-cell outline ring. Cells equal to `background` (default the empty cell; pass `H2` on a white canvas) that touch at least one non-`background` neighbour (`connectivity`: 4 (default) or 8) are rewritten as `color`. One ring only — the write is two-phase and never cascades. An optional inclusive region limits the scan.
- `symmetry`: symmetric drawing scope. Every cell a child op writes (clearing to empty included) is mirrored to the matching position for `axis: "x"` (left-right), `"y"` (top-bottom) or `"both"` (four quadrants) around `center_x`/`center_y` (multiples of 0.5, default geometric center). Children run in order and sync after each step; one nested `symmetry` is allowed (2 levels total). Expanded children count against the batch cap and the whole batch is one undo step.

Shared rules and limits:

- Coordinates: `(0, 0)` is the top-left and y grows downward. Geometry endpoints, vertices, curve points and `pixels` stamps are bounded signed integers -128..=256: in-range overflow clips to a flush shape and a fully clipped step only warns, while an out-of-range coordinate rejects the call. Flood-fill seeds and region endpoints (`replace_color`, `copy_region`, `mirror`, `outline`) must lie inside the canvas.
- Brushes are 1, 2, 4 or 8 and expand as an `N×N` square toward the bottom-right from each raster point — no grid alignment required, overhang clips. Strokes use it as line width; fills and flood fill ignore it.
- Colors take the locked palette's Chinese name or MARD code; `-` clears a cell to empty (never an H2 bead), and empty cells and H2 beads stay distinct. `ops` never accept raw `#RRGGBB`; an unknown color rejects the batch and lists the closest candidates.
- Batch budgets, all enforced before the first op runs with the canvas untouched: at most 1024 steps (`symmetry` children expanded, nesting at most 2 levels); `pixels` payloads summing to at most 2 MiB (2097152 bytes) and 65536 stamps; `curve` and `polygon` at most 1024 points; one `grid` or sprite template at most 16384 covered cells before scaling; `grid` marks and `sprite` placements summing to at most 65536 non-skip cells per call; at most 64 sprite templates.
- Every request and every op rejects unknown fields strictly: a misspelled or retired argument (such as the diamond `cx`, `cy`, `rx`, `ry`) fails the call instead of being silently ignored.
- A step whose legal parameters clip down to zero cells writes nothing and only raises a non-blocking warning; a batch that writes nothing records no undo step.
- The success texts of `create_canvas` (with `ops`) and `draw_batch` carry the canvas summary (size, locked palette, remaining undo steps, used colors, total beads — empty cells excluded — and a `code: count` list) and `save_image` reports the size, used colors and total beads — all three adding the gentle low-frequency bead reference when present: codes with 1..=3 beads are listed as advisory only, never merged automatically (highlights and accents are legitimate colors to keep), and nothing blocks drawing or export.
- `tools/list` publishes machine-readable schema bounds (the `palette` enum, width/height 1..128, `ops` 1..1024, `steps` ≥ 1) and standard MCP Tool Annotations on every tool.
- Only one canvas is held in memory per server instance. Restarting loses unsaved work. The undo history is in-memory only (at most 16 steps) and is cleared by `create_canvas`; the session drawing log is separate, keeps every effective step and leaves the server only through `save_image`'s data trio. There is no import or native-size export.
- Returned pixel previews stay enlarged 8x with nearest-neighbor sampling, while exported disk pixel PNGs upscale dynamically by an integer factor (`8..=32x`, targeting a long side `<= 1024px`); bead pattern sheets have a separate grid layout. Colors come from the one frozen `mard-221` pack (`pack_id = 1`); a MARD code always means that pack's Chinese name and RGB, and per-bead identity is the stable `(pack_id, color_idx)` pair.

## Output and troubleshooting

`--output-dir PATH` selects the destination. The default is `./output` relative
to the server's working directory, not the source or executable directory.
Use a directory you control; this local tool is not a filesystem sandbox.

Filenames accept ASCII letters, digits, dots, underscores and hyphens, with
a maximum of 200 bytes per completed file name (the derived extension counts).
Paths, trailing dots and Windows device names are rejected, as are empty stems and
names starting with `.` or `-` (`.png`, `..png`, `.a.png`, `-a.png`), while
`cat`, `cat.png`, `cat.PNG`, `COM0.png` and `LPT10.png` stay legal. A filename
may omit the extension or carry one that matches the chosen `output`
(`.bfp`, `.bflog.jsonl.zst`, `.manifest.json`, `.png`, case-insensitive); an
extension from that vocabulary that does not match the mode is rejected, while
unrecognized tails such as `cat.jpg` stay part of the stem. Omit
`filename` for an automatic name with collision retries; explicit existing
names return an error.

If the server appears idle in a terminal, that is expected: it waits for MCP
messages on stdin. Logs go to stderr. For permission failures, select a writable
output directory. If colors are rejected, query `list_colors` rather than
assuming names transfer between palettes. Use `RUST_LOG=debug` for diagnostics.

## Development and licensing

See [CONTRIBUTING.md](CONTRIBUTING.md) for checks and [AGENTS.md](AGENTS.md)
for detailed drawing guidance and palette notes. Code is licensed under
[MIT](LICENSE); see [THIRD_PARTY.md](THIRD_PARTY.md) for palette provenance
and the scope of third-party rights. Only the selected gallery images are
included; local reference images, screenshots and the rest of `output/` remain excluded.
