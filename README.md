<div align="center">

# 🎨 PixelDraw

**A local MCP server that lets AI draw crisp pixel art and perler-bead patterns with explicit coordinates and MARD palettes**

**English** · [简体中文](README.zh-CN.md)

[![Release](https://img.shields.io/github/v/release/HHpetra/PixelDraw?color=f97316&label=Release)](https://github.com/HHpetra/PixelDraw/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.96.1%2B-dea584?logo=rust&logoColor=white)](Cargo.toml)
[![MCP](https://img.shields.io/badge/MCP-stdio%20Local-2563eb)](https://modelcontextprotocol.io/)
[![Palette](https://img.shields.io/badge/Palette-MARD%20221-10b981)](#ai-rules)
[![License: MIT](https://img.shields.io/badge/License-MIT-eab308)](LICENSE)

<br />

[✨ Overview](#intro) · [🚀 Install](#install) · [🎨 Usage](#usage) · [🖼️ Gallery](#gallery) · [🤖 AI & Developer Docs](#ai-reference) · [📄 License](#license)

</div>

---

<a id="intro"></a>

**PixelDraw** is a local-only MCP pixel-art drawing server. Rather than relying on text-to-image generation, it gives your AI assistant a constrained, cell-accurate canvas paired with the full **MARD 221-color** perler-bead palette — the AI places pixels, geometric primitives, and character grids step by step, while the local Rust engine renders clean pixel art and ready-to-bead pattern sheets.

It requires **no extra API key** and opens **no network ports**; your MCP client provides the AI model. Use it for small icons, pixel-art illustrations, and perler-bead patterns (it is not a standalone AI model, a photo-to-pixel converter, or a general image editor).

- 🎯 **Cell-accurate control:** Draw on `1×1` to `128×128` canvases with explicit coordinates, tweak details locally, or undo mistakes — no blurry edges or "fake pixels."
- 🌈 **Standard MARD 221 bead palette:** Matches colors by code, Chinese name, or perceptual distance to keep palettes clean and faithful to real beads.
- 📐 **Pixel art + bead pattern sheets:** Pixel art exports cleanly upscaled with sharp edges; pattern sheets include 1-based border coordinates, per-cell MARD codes, centered 5/10 counting lines, and bead-count legends.
- 🔒 **Lightweight & local-first:** Single executable, zero network listeners, and no Python or system font dependencies.

---

<a id="install"></a>

## 🚀 Install

You don't need to dig through terminal commands or hand-edit JSON files — simply copy the prompt below and send it to your AI assistant (such as **Claude Code**, **OpenCode**, **Cursor**, or **Codex**), and let it install and wire up PixelDraw for you:

```text
Please install and configure the local PixelDraw MCP server for me (GitHub repo: https://github.com/HHpetra/PixelDraw).
First read Part 2 (Technical Documentation & Full Reference) of the repo's README.md. Prefer downloading the latest prebuilt Release binary for my OS (falling back to building from source only if downloading isn't possible), configure it in my current MCP client, and point the default output directory to an easy-to-find folder for my images.
Once configured, tell me where exported images will be saved and remind me how to restart or reload my client.
```

> [!TIP]
> - **Restart to activate:** After your AI finishes configuring PixelDraw, restart or reload your MCP client so the `pixeldraw` tools appear.
> - **Background service:** PixelDraw is launched automatically by your MCP client — double-clicking the executable will not open a GUI window.
> - **Manual setup:** Prefer downloading archives, verifying checksums, or building from source yourself? Jump straight to [Section 4: Build, Install & Configuration](#ai-setup).

---

<a id="usage"></a>

## 🎨 Usage

Once connected, just describe **what to draw, the canvas size, and which image(s) to export** in plain language. Your AI will pick colors, draw in ordered batches while inspecting previews, let you refine or undo along the way, and save the finished images to your output folder.

Try copying one of these prompts:

**🖼️ Draw pixel art**

```text
Please use the PixelDraw tools to draw a clean 32×32 pixel-art seaside sunset, and export the pixel art image when done.
```

**🧩 Draw a perler-bead pattern (pixel art + pattern sheet)**

```text
Please use the PixelDraw tools to draw a 52×52 capybara soaking in a hot spring, designed for perler beads. Please export both the pixel art image and the bead pattern sheet.
```

**✏️ Refine the current artwork**

```text
Make the background slightly lighter and add a dark 1-pixel outline around the subject, then export the updated bead pattern sheet.
```

> [!NOTE]
> - **Common pegboard sizes:** `29×29` (mini board), `52×52` (standard board), `52×104` (1×2 double board), and `104×104` (2×2 quad board); canvases support up to `128×128`.
> - **Live previews:** Use an MCP client that displays image tool results (such as OpenCode, Claude Desktop, or Cursor) to preview each drawing step directly in chat.

---

<a id="gallery"></a>

## 🖼️ Gallery

Selected existing artwork from this repository's `output/` directory, copied to `docs/images/` without re-encoding or resizing. Every piece below was drawn by **GPT-6.2 Sol (`xhigh`)** solely through `pixeldraw` MCP tools across common `29×29` to `104×104` pegboard sizes, exported as paired pixel-art PNGs and labelled bead pattern sheets.

> Examples illustrate what the tools can produce and do not guarantee identical model output on every run.

| Strawberry cream daifuku | Astronaut Shiba Inu | Matcha red bean shaved ice |
| :---: | :---: | :---: |
| ![Strawberry cream daifuku pixel art](docs/images/strawberry-daifuku-29x29.png) | ![Astronaut Shiba Inu pixel art](docs/images/astro-shiba-32x32.png) | ![Matcha red bean shaved ice pixel art](docs/images/matcha-shaved-ice-36x36.png) |
| 29×29 · 11 colors · 561 beads · [Pattern](docs/images/strawberry-daifuku-29x29-pattern.png) | 32×32 · 13 colors · 716 beads · [Pattern](docs/images/astro-shiba-32x32-pattern.png) | 36×36 · 15 colors · 719 beads · [Pattern](docs/images/matcha-shaved-ice-36x36-pattern.png) |

| Retro handheld console | Onsen capybara | Lucky Daruma |
| :---: | :---: | :---: |
| ![Retro handheld console pixel art](docs/images/retro-handheld-40x40.png) | ![Onsen capybara pixel art](docs/images/onsen-capybara-52x52.png) | ![Lucky Daruma pixel art](docs/images/lucky-daruma-58x58.png) |
| 40×40 · 14 colors · 1,323 beads · [Pattern](docs/images/retro-handheld-40x40-pattern.png) | 52×52 · 20 colors · 2,704 beads · [Pattern](docs/images/onsen-capybara-52x52-pattern.png) | 58×58 · 16 colors · 2,526 beads · [Pattern](docs/images/lucky-daruma-58x58-pattern.png) |

| Starry lighthouse in a bottle | Forest mushroom cottage | Mount Fuji sakura tram |
| :---: | :---: | :---: |
| ![Starry lighthouse in a bottle pixel art](docs/images/bottle-lighthouse-64x64.png) | ![Forest mushroom cottage pixel art](docs/images/mushroom-cottage-78x78.png) | ![Mount Fuji sakura tram pixel art](docs/images/fuji-sakura-train-104x104.png) |
| 64×64 · 20 colors · 2,707 beads · [Pattern](docs/images/bottle-lighthouse-64x64-pattern.png) | 78×78 · 24 colors · 6,084 beads · [Pattern](docs/images/mushroom-cottage-78x78-pattern.png) | 104×104 · 28 colors · 10,816 beads · [Pattern](docs/images/fuji-sakura-train-104x104-pattern.png) |

| Neon ramen shop (52×104 pixel art) | Neon ramen shop (bead pattern sheet) |
| :---: | :---: |
| ![Neon ramen shop pixel art](docs/images/neon-ramen-shop-52x104.png) | ![Neon ramen shop bead pattern sheet](docs/images/neon-ramen-shop-52x104-pattern.png) |
| 52×104 (1×2 double board) · 23 colors · 5,408 beads | Centered 5/10 counting lines · MARD codes & legend |

<details>
<summary>🧩 View all 9 square bead pattern sheets</summary>

<br />

| 29×29 Strawberry cream daifuku | 32×32 Astronaut Shiba Inu | 36×36 Matcha red bean shaved ice |
| :---: | :---: | :---: |
| ![Strawberry cream daifuku pattern](docs/images/strawberry-daifuku-29x29-pattern.png) | ![Astronaut Shiba Inu pattern](docs/images/astro-shiba-32x32-pattern.png) | ![Matcha red bean shaved ice pattern](docs/images/matcha-shaved-ice-36x36-pattern.png) |

| 40×40 Retro handheld console | 52×52 Onsen capybara | 58×58 Lucky Daruma |
| :---: | :---: | :---: |
| ![Retro handheld console pattern](docs/images/retro-handheld-40x40-pattern.png) | ![Onsen capybara pattern](docs/images/onsen-capybara-52x52-pattern.png) | ![Lucky Daruma pattern](docs/images/lucky-daruma-58x58-pattern.png) |

| 64×64 Starry lighthouse in a bottle | 78×78 Forest mushroom cottage | 104×104 Mount Fuji sakura tram |
| :---: | :---: | :---: |
| ![Starry lighthouse in a bottle pattern](docs/images/bottle-lighthouse-64x64-pattern.png) | ![Forest mushroom cottage pattern](docs/images/mushroom-cottage-78x78-pattern.png) | ![Mount Fuji sakura tram pattern](docs/images/fuji-sakura-train-104x104-pattern.png) |

</details>

---

<a id="ai-reference"></a>

# 🤖 Technical Documentation & Full Reference (for AI Agents & Developers)

> [!IMPORTANT]
> This part provides the **complete, exact, machine-oriented specification** for AI agents and developers:
> - **Installing, building, or configuring PixelDraw:** Follow [Section 4](#ai-setup) for prebuilt binaries, source builds, CLI options, and MCP client configs.
> - **Drawing or exporting via MCP tools:** Follow [Sections 5–8](#ai-tools) for the 6 tool contracts, 18 `ops` definitions, batch budgets, and export defaults.

<a id="ai-setup"></a>

## 4. Build, Install & Configuration

PixelDraw is a pure local **stdio MCP server** (no network listener, no database or model API credentials) with zero runtime dependencies on Rust, Cargo, Git, Python, or system fonts.

### 4.1 Option A: Download a prebuilt binary (preferred)

1. Open [Releases](https://github.com/HHpetra/PixelDraw/releases/latest) (prebuilt archives are published starting with `v0.1.1`), expand **Assets**, and download the archive matching the host platform (**do not** pick GitHub's automatically generated **Source code** archives):

| OS & Architecture | Archive suffix |
| --- | --- |
| Windows x64 | `x86_64-pc-windows-msvc.zip` |
| Linux x64 (glibc 2.35+, e.g. Ubuntu 22.04+) | `x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon (ARM64) | `aarch64-apple-darwin.tar.gz` |
| macOS Intel (x64) | `x86_64-apple-darwin.tar.gz` |

2. Extract the archive to a permanent folder. It contains `pixeldraw.exe` (Windows) or `pixeldraw` (Linux/macOS), plus documentation.
3. **Integrity verification (optional but recommended):** Every archive ships with a matching `.sha256` file. Keep both files in the same directory and verify:
   - **Windows PowerShell:** `Get-FileHash <archive> -Algorithm SHA256` and compare against `<archive>.sha256`
   - **Linux:** `sha256sum -c <archive>.sha256`
   - **macOS:** `shasum -a 256 -c <archive>.sha256`
   - Note: Checksums verify file integrity, not publisher identity. The binaries are not code-signed or notarized; if the OS shows a security prompt, verify the download came from this repository's Releases and use the OS's per-file approval flow — **never** disable system-wide security protections.
4. **Verify the binary:**

```powershell
# Windows PowerShell (substitute your actual extracted path)
& "C:/Tools/PixelDraw/pixeldraw.exe" --version
& "C:/Tools/PixelDraw/pixeldraw.exe" --help
```

```sh
# Linux / macOS (example using the Apple Silicon archive; substitute version & folder)
tar -xzf pixeldraw-v0.3.1-aarch64-apple-darwin.tar.gz
./pixeldraw-v0.3.1-aarch64-apple-darwin/pixeldraw --version
```

### 4.2 Option B: Build from source

Requires **Rust 1.96.1 or newer** (Edition 2024, installed via [rustup](https://rustup.rs/)). Keep `Cargo.lock` intact for reproducible builds:

```sh
git clone https://github.com/HHpetra/PixelDraw.git
cd PixelDraw
cargo install --path . --locked
pixeldraw --help
```

- `cargo install --path . --locked` installs the executable into Cargo's bin directory (ensure it is on `PATH`, or reference the binary by absolute path in MCP config).
- To build locally without installing globally, run `cargo build --release --locked`; the binary lands at `target/release/pixeldraw` (`target/release/pixeldraw.exe` on Windows).
- The repository root's [opencode.json](opencode.json) is a development configuration that runs `cargo run --quiet` from the project directory; for everyday use, point directly at the installed binary's absolute path.
- CI checks Windows, Linux, and macOS; inspect the repository's Actions tab for platform status.

### 4.3 CLI arguments, subcommands & environment variables

| Invocation | Behavior |
| --- | --- |
| `pixeldraw [--output-dir PATH]` | Starts the stdio MCP server. `--output-dir` sets the default export folder (and relative base for `save_image.dir`); when omitted, PixelDraw uses `<workspace_root>/output` if the MCP client exposes `roots`, otherwise falling back to `./output` relative to the server's **working directory** (not the source or executable directory). Passing `--output-dir` multiple times lets the last value win; empty paths or unknown arguments exit with an error. |
| `pixeldraw -h` / `--help` | Prints usage text and exits without reading the working directory. |
| `pixeldraw -V` / `--version` | Prints `pixeldraw <version>` and exits without reading the working directory. |
| `pixeldraw verify-log <log-path> [--bfp <bfp-path>]` | Read-only offline CLI subcommand (not an MCP tool) that replays a session log and optionally cross-checks a `.bfp` file without reading the working directory. See [Section 8.3](#ai-verify). |

- **Transport & logging:** MCP JSON-RPC traffic flows over `stdin`/`stdout`; all diagnostics go to `stderr` (printing `pixeldraw mcp ready` on startup).
- **Environment variable:** `RUST_LOG` (parsed via `tracing_subscriber::EnvFilter`, e.g. `RUST_LOG=debug` for diagnostic logs).
- **Directory safety:** PixelDraw is a local tool, not a filesystem sandbox — always point `--output-dir` at a writable directory controlled by the user.

### 4.4 MCP client configuration

Key rules:
- Transport is local **stdio**.
- Always prefer **absolute paths** for both the executable and `--output-dir` (desktop MCP clients often do not inherit shell `PATH` or a predictable working directory).
- Restart or reload the MCP client after editing configuration.

**OpenCode configuration example (recommended prebuilt binary with absolute paths):**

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

On Linux/macOS, substitute executable paths such as `/home/you/tools/pixeldraw` or `/Users/you/tools/pixeldraw` (or `"pixeldraw"` if installed on `PATH` and inherited by the client).

**Generic `mcpServers` client example (Claude Desktop, Cursor, etc.):**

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

> Note: The stdio wire protocol is covered by automated integration tests; configuration formats and image preview rendering may vary across MCP clients and versions.

---

<a id="ai-tools"></a>

## 5. MCP Tool Surface & Parameter Contracts

`tools/list` exposes exactly **6 tools**, each publishing machine-readable JSON Schema bounds/enums/lengths, standard MCP Tool Annotations, and strict `additionalProperties: false` (every unknown field is rejected).

### 5.1 Recommended workflow & critical conventions

1. **Standard flow:** `match_colors` / `list_colors` (optional lookup only) → `create_canvas` (may carry initial `ops` and `sprites`) → `draw_batch` (combine multiple steps into ordered atomic batches; use `preview: "grid"` when checking coordinates) → `undo` (if needed) → `save_image`.
2. **Sequential batches only:** Combine multiple strokes into a single `draw_batch` call; **never invoke multiple drawing tools in parallel**.
3. **Bead-art style guidance:** Prefer clean flat shading with a restrained color count and avoid noisy dithering or stray single beads. Use `grid` / `sprite` for crisp local details, `polygon` / `rounded_rect` / filled `curve` for large shapes, `symmetry` / `mirror` for symmetric forms, and `outline` for 1-cell contours.
4. **Export mode reminder:** Since `0.3.0`, omitting `save_image.output` defaults to `"bfp"` (the data trio), **not** a PNG. **Whenever the user asks for pixel art or a bead pattern sheet, explicitly pass `output: "pixel"`, `"pattern"`, `"both"`, or `"all"`.**

**Minimal end-to-end example (JSON tool arguments):**

```text
match_colors  {"colors":["#F7B733","#FEFFFF"],"top_k":1}
create_canvas {"width":16,"height":16,"palette":"221"}
draw_batch    {"ops":[
  {"type":"circle","x":2,"y":2,"diameter":12,"color":"C4","fill":true},
  {"type":"rect","x0":2,"y0":2,"x1":13,"y1":13,"color":"A4","fill":false,"brush":2}
]}
save_image    {"filename":"first-icon.png","output":"pixel"}
```

**Empty cells (`-`) vs white beads (`H2`) example:**

```text
create_canvas {"width":24,"height":24,"palette":"221","background":"empty"}
draw_batch    {"ops":[
  {"type":"pixels","pixels":"0 0 H2 1 0 H7 2 0 F5"},
  {"type":"pixels","pixels":"2 0 -"}
]}
save_image    {"filename":"cat","output":"all"}
```

This leaves exactly 2 beads (`H2` and `H7`): cell `(2, 0)` is cleared to empty by `-`. Empty cells have no label and are excluded from bead totals; `H2` is always a real white bead and white regions are never auto-stripped as background.

### 5.2 Per-tool specifications

#### 1. `match_colors` (read-only: Oklab perceptual matching)

Maps target hex colors to the nearest MARD beads by **Oklab** perceptual distance `Δ`. Never modifies the canvas or undo history.

| Parameter | Required | Type & constraints | Default | Behavior |
| --- | :---: | --- | --- | --- |
| `colors` | Yes | `string[]`, length `1..=64` | — | 6-digit ASCII hex strings (`#FF8800` or `ff8800`; optional `#`, surrounding whitespace trimmed, mixed case). Rejects 3-digit shorthand, 8-digit RGBA, invalid chars, and empty strings; aggregates all invalid items with 1-based positions and raw values (up to first 10 listed). |
| `palette` | No | `"221"` | `"221"` | Accepts only `"221"` (`mard-221`, `pack_id=1`); removed `"24"` / `"144"` or other values fail with a clear tool error (never silently fall back). Applied before canvas creation; ignored once a canvas exists (matches against the locked pack and notes so on line 1). |
| `top_k` | No | integer `1..=10` | `3` | Candidates returned per input color, truncated to pack size; `0` or out-of-range rejects the call. |

- **Returns:** One line per input color ordered nearest-first with Chinese name, MARD code, actual `#RRGGBB`, and `Δ` (`Δ=0.000` is an exact match; ties keep pack order).

#### 2. `list_colors` (read-only: palette lookup)

Lists colors as `name code #RRGGBB` lines. Call only when lookup is needed.

| Parameter | Required | Type & constraints | Default | Behavior |
| --- | :---: | --- | --- | --- |
| `palette` | No | `"221"` | `"221"` | Applied before canvas creation; ignored once a canvas exists (lists the locked pack and notes it is locked). Passing `"24"` / `"144"` returns a tool error. |
| `series` | No | `"A" \| "B" \| "C" \| "D" \| "E" \| "F" \| "G" \| "H" \| "M"` | omitted (all) | Filters to a single MARD series (trimmed, case-insensitive); illegal values fail and list valid series. |

#### 3. `create_canvas` (create canvas & lock palette)

Creates a new canvas, locks the color-card pack, clears undo history, and starts a fresh session drawing log. If creation fails (e.g. bad color or invalid `ops`), any existing canvas, undo history, and log remain untouched.

| Parameter | Required | Type & constraints | Default | Behavior |
| --- | :---: | --- | --- | --- |
| `width` | Yes | integer `1..=128` | — | Canvas width in cells. |
| `height` | Yes | integer `1..=128` | — | Canvas height in cells. |
| `palette` | No | `"221"` | `"221"` | Locked at creation; cannot change mid-session (re-call `create_canvas` to replace). Passing `"24"` / `"144"` fails with a tool error. |
| `background` | No | `"white" \| "empty"` | `"white"` | `"white"` fills every cell with `H2` white beads; `"empty"` starts with no beads (transparent in pixel PNG export, excluded from bead counts). |
| `background_color` | No | Chinese name or MARD code | omitted | Initial full-canvas fill with that bead; **mutually exclusive with `background: "empty"`**. The canvas keeps no remembered background color — later ops overwrite cells normally. |
| `ops` | No | `DrawOp[]`, length `1..=1024` | omitted | Initial drawing pass sharing `draw_batch.ops`'s exact pre-checked atomic path; any invalid step fails the call without replacing the prior canvas. Initial `ops` define the initial picture (`undo` starts at 0 steps). |
| `sprites` | No | `Record<string, SpriteDef>`, max 64 entries | omitted | Request-scoped template dictionary (non-empty keys matched verbatim), identical to `draw_batch.sprites`; never stored on the canvas. |
| `preview` | No | `"pixel" \| "grid" \| "none"` | `"pixel"` when `ops` provided; text-only when `ops` omitted | `"pixel"` returns an 8× nearest-neighbor PNG; `"grid"` returns a PNG with 1px grid lines and 0-based edge coordinate labels; `"none"` returns text only without encoding PNG. |
| `context` | No | arbitrary JSON object (`Record<string, any>`) | omitted | Private creation metadata (e.g. `model`, `prompt`, `note`) written only to the session log header; does not affect drawing or replay. |

- **Returns:** Status text (embedding the canvas summary and warnings when `ops` are supplied) plus optional preview PNG.

#### 4. `draw_batch` (ordered atomic batch drawing)

Executes an ordered batch of drawing operations atomically and returns only the final state.

| Parameter | Required | Type & constraints | Default | Behavior |
| --- | :---: | --- | --- | --- |
| `ops` | Yes | `DrawOp[]`, length `1..=1024` | — | One of the 18 op types in [Section 6](#ai-ops). Pre-execution validation aggregates errors (up to first 10 with step numbers, total count noted when more; unknown colors list closest candidates). Any invalid step rejects the whole batch with canvas unchanged. A successful batch that writes at least one cell records **1 undo step** (no-op batches record no undo step). |
| `sprites` | No | `Record<string, SpriteDef>`, max 64 entries | omitted | Request-scoped template map: `{ "name": { "legend": { ... }, "rows": [...] } }`. Uses `grid` parsing rules; unused templates are still validated; valid for this call only and never persisted on the canvas (ADR-0001). |
| `preview` | No | `"pixel" \| "grid" \| "none"` | `"pixel"` | `"pixel"` (8× PNG), `"grid"` (1px grid lines + 0-based coordinates), or `"none"` (text only). |

- **Returns:** Canvas summary text, non-blocking warnings (if any), and the requested preview PNG.

#### 5. `undo` (one-way step reversal)

Reverts recent drawing batches.

| Parameter | Required | Type & constraints | Default | Behavior |
| --- | :---: | --- | --- | --- |
| `steps` | No | integer `>= 1` | `1` | Passing `0` returns an error; requesting more than available reverts all available steps; calling with 0 steps left returns a tool error. |

- **Semantics:** Each write-producing `draw_batch` is 1 step; `create_canvas` clears history and its initial `ops` do not count as a step. In-memory history retains at most **16 steps** (evicting oldest) and is **one-way (no redo)**. The session log is decoupled and retains all reverted draws.
- **Returns:** Status text and an 8× preview PNG.

#### 6. `save_image` (export data trio, pixel art, or pattern sheet)

Exports a single snapshot of the current canvas into the resolved save directory (missing directories are created automatically), **never overwriting existing files**.

| Parameter | Required | Type & constraints | Default | Behavior |
| --- | :---: | --- | --- | --- |
| `dir` | No | Non-empty relative or absolute directory path | `--output-dir` → `<root>/output` → `./output` | Optional target folder (created if missing). Relative paths resolve against `--output-dir` → MCP workspace root (`roots`) → `./output`; absolute paths write directly to that directory. |
| `filename` | No | ASCII safe filename (rules below) | timestamp auto-name | Filename only, never a path; omitting auto-names with up to 100 `-k` collision retries. |
| `output` | No | `"bfp" \| "pixel" \| "pattern" \| "both" \| "all"` | `"bfp"` | Export target set (see table below). Defaults to `"bfp"` since `0.3.0`; specify explicitly for PNG exports. |
| `return_preview` | No | `"pixel" \| "all" \| "none"` | `"pixel"` | Independent of `output`: `"pixel"` always attaches 1 dynamically upscaled pixel-art PNG matching disk scale (`8..=32×`, long side `<= 1024px`, never returning the pattern sheet); `"all"` attaches every PNG written by `output` (0 for `bfp`); `"none"` returns paths and stats only without encoding response PNGs. |
| `show_brand` | No | `boolean` | `true` | Toggles the top-right Xiaohongshu badge and `豆图工坊` mark on pattern sheets (`pattern` / `both` / `all`). **Keep `true` unless the user explicitly asks to remove it.** |

**`output` modes (using `filename: "cat"`):**

| `output` | Files written | Description |
| --- | --- | --- |
| `bfp` (default) | `cat.bfp`, `cat.bflog.jsonl.zst`, `cat.manifest.json` | `.bfp` data trio (canonical `BFP1` bead matrix + zstd session log + manifest). |
| `pixel` | `cat.png` | Dynamically upscaled nearest-neighbor pixel-art PNG (`8..=32×`, target long side `<= 1024px`), empty cells transparent. Do not generate `1×` raw pixel PNGs unless explicitly requested. |
| `pattern` | `cat.png` | Labelled bead pattern sheet PNG (1-based border indices, per-cell MARD codes, centered 5/10 counting lines, swatch legend). |
| `both` | `cat.png`, `cat-pattern.png` | Paired pixel-art PNG and pattern sheet from the same snapshot (`-pattern` inserted before `.png`). |
| `all` | All 5 files above | Data trio plus both PNGs sharing one stem. |

**Filename safety & atomic write rules:**
- Accepts ASCII letters, digits, `.`, `_`, and `-` only; every completed derived filename must be at most **200 bytes**.
- Rejects paths, empty names, trailing dots, empty stems (`.png`, `..png`), leading `.` or `-` (`.a.png`, `-a.png`), and Windows reserved device names; `cat`, `cat.png`, `cat.PNG`, `COM0.png`, and `LPT10.png` are valid.
- Extension may be omitted or match the chosen `output` (`.bfp`, `.bflog.jsonl.zst`, `.manifest.json`, `.png`, case-insensitive). A known extension from that vocabulary that conflicts with `output` is rejected; unrecognized tails like `cat.jpg` stay part of the stem.
- If any derived target already exists, the whole call is refused before writing anything. Auto-named collisions retry up to 100 numeric suffixes, always inserting `-k` before derived suffixes (`pixeldraw-<ts>-<k>.bfp`, `pixeldraw-<ts>-<k>.png` + `pixeldraw-<ts>-<k>-pattern.png`, never `-pattern-<k>`).
- Each file is written atomically, though multi-file exports are not a transaction: on a mid-export disk error or race, the error lists files already saved.
- Success text prints lowercase `output=bfp|pixel|pattern|both|all`, canvas size, used colors, total beads, low-frequency bead reference (when present), plus `canvas_sha256`, `bfp_sha256`, and `log_sha256` whenever a `.bfp` is written.

---

<a id="ai-ops"></a>

## 6. The 18 Drawing Operations (`ops`)

`draw_batch.ops` and `create_canvas.ops` share the exact same 18 operation types discriminated by `"type"`. Every `color` accepts a Chinese name or MARD code from the locked pack, or `"-"` (clear to empty, distinct from `H2` white beads); raw `#RRGGBB` is rejected.

### 6.1 Pixels & Geometric Primitives (10 ops)

| `type` | Parameters | Rasterization semantics & rules |
| --- | --- | --- |
| `pixels` | `pixels: string`, `brush?: 1\|2\|4\|8` | Whitespace- or newline-separated `x y color` triplets (e.g. `"0 0 正红 0 1 纯黑"`), signed coordinates `-128..=256`. Single payload max **1 MiB** (1,048,576 bytes) and **65,536** stamps. |
| `line` | `x0, y0, x1, y1, color`, `brush?` | Uniform-run symmetric pixel line (run-length diff `<= 1`, no L-corners, direction-independent, horizontally symmetric across slopes). |
| `rect` | `x0, y0, x1, y1, color, fill: bool`, `brush?` | Inclusive opposite corners (reversed corners auto-normalized). `fill: true` fills (ignores `brush`); `false` strokes. |
| `rounded_rect` | `x0, y0, x1, y1, radius: u32, color, fill: bool`, `brush?` | Inclusive opposite corners (auto-normalized). `radius: 0` matches `rect`; values above half the short side clamp silently; positive radii carve each corner with a Zingl pixel-circle arc of diameter `min(2*radius + 1, min(w, h))` (`radius: 1` rounds corners on `>= 3×3` boxes; full-radius squares match `circle`), strictly 4-fold symmetric with no L-corners. `fill: false` paints the 1-cell outline. |
| `triangle` | `x0, y0, x1, y1, x2, y2, color, fill: bool`, `brush?` | Non-collinear triangles use exact rational integer cell-center edge intersections with minimal symmetric diagonal gap bridging (vertex-permutation invariant, strictly symmetric for isosceles triangles); collinear triangles degrade to three symmetric lines. `fill: false` takes the 1-cell outline of that fill. |
| `circle` | `x, y, diameter: u32 (>=1), color, fill: bool`, `brush?` | Top-left `(x, y)` bounding box occupying `diameter×diameter` cells (values `> 512` clamp to `512`). Alois Zingl bounding-box integer midpoint algorithm (8-fold symmetric, zero L-corners, `diameter: 3` is a 5-cell cross). `fill: false` is the 1-cell outline. |
| `ellipse` | `x, y, width: u32 (>=1), height: u32 (>=1), color, fill: bool`, `brush?` | Top-left `(x, y)` bounding box occupying `width×height` cells (values `> 512` clamp to `512`). Canonicalized Zingl integer midpoint algorithm (strict 4-fold & transpose symmetry, touches all 4 edges, zero L-corners). Matches `circle` cell-for-cell when `width == height`. |
| `diamond` | `x, y, width: u32 (>=1), height: u32 (>=1), color, fill: bool`, `brush?` | Bounding-box anchored pixel diamond (values `> 512` clamp to `512`; supports odd and even sizes): apices touch all 4 sides (1-cell tips on odd sides, 2-cell tips on even sides), strictly 4-fold and transpose symmetric with zero L-corners. `fill: false` is the 1-cell outline. **Retired `cx`/`cy`/`rx`/`ry` parameters are strictly rejected.** |
| `polygon` | `points: [i32, i32][] (3..=1024), color, fill: bool`, `brush?` | Vertices are cell centers, auto-closed from last back to first. `fill: true` fills by boundary-inclusive integer cell-center parity rule (collinear rings return empty; self-intersecting bowties fill normally); `fill: false` strokes closed edges with symmetric lines. |
| `curve` | `points: [i32, i32][] (2..=1024), color`, `fill?: bool (default false)`, `brush?` | 2 pts = line; 3 pts = quadratic Bezier (middle control point); 4 pts = cubic Bezier (inner two control points); `>= 5` pts = centripetal Catmull-Rom spline (`α = 0.5`, overshoot-free) passing through every point, with direction canonicalization, symmetric rounding, and L-corner pruning. `fill: true` closes the sampled polyline and fills by boundary-inclusive cell-center parity while uniting the closed contour (requires `>= 3` points; ignores `brush`). |

### 6.2 Character Matrices & Templates (2 ops)

| `type` | Parameters | Semantics & rules |
| --- | --- | --- |
| `grid` | `x, y, rows: string[] (non-empty)`, `legend?: Record<char, color>`, `scale?: 1..=8 (default 1)`, `flip_x?: bool`, `flip_y?: bool` | Character matrix (unrelated to `preview: "grid"`). Each row strips ASCII whitespace before counting Unicode character columns (all rows must have equal width). `.` skips without overwriting; `-` clears to empty; `legend` keys must be single characters and cannot redefine `.`, `-`, or whitespace (omitting `legend` permits only `.`, `-`, and stripped whitespace). Applies `flip_x`/`flip_y` before expanding each cell into a `scale×scale` solid block at `(x, y)` with canvas clipping. |
| `sprite` | `name: string, x, y`, `rotate?: 0\|90\|180\|270 (default 0)`, `flip_x?: bool`, `flip_y?: bool`, `scale?: 1..=8 (default 1)`, `legend?: Record<char, color>` | Places a template matched verbatim from this call's `sprites` dictionary at `(x, y)`. Fixed transform order: **clockwise `rotate` → `flip_x`/`flip_y` (on rotated matrix) → `scale` expansion**. Optional `legend` overrides matching keys from the template legend. Shares `grid` parsing rules. |

### 6.3 Region Editing & Composition (6 ops)

| `type` | Parameters | Semantics & rules |
| --- | --- | --- |
| `flood_fill` | `x: u32, y: u32, color` | 4-connected replacement of the seed's bead code (seed must lie inside the canvas); empty cells stay distinct from `H2` white beads; `"-"` clears to empty. Ignores `brush`. |
| `replace_color` | (`from, to`) **or** `map: Record<color, color>` (mutually exclusive), optional `x0, y0, x1, y1` | Stateless single-pass atomic replacement (`A→B, B→C` never chains). Either `from`+`to` or non-empty `map` must be provided; conflicting aliases mapping one source to different targets are rejected. Optional inclusive region requires all 4 coords or none (must lie inside canvas, auto-normalized). Identity mappings or 0 matches write nothing and record no undo step. |
| `copy_region` | `x0, y0, x1, y1`, (`dx, dy` **or** `tx, ty` mutually exclusive), `skip_empty?: bool (default false)` | Copies an inclusive source rectangle (source endpoints must lie inside canvas, auto-normalized; source stays intact). Provide either relative offset `dx`/`dy` (may be negative) or absolute top-left `tx`/`ty`, never both. `skip_empty: false` overwrites whole block (including empties); `true` overlays non-empty beads only. Destination may overhang and clips to canvas (full clip warns and writes nothing); identical result records no undo step. |
| `mirror` | `axis: "horizontal"\|"vertical"`, optional `x0, y0, x1, y1`, `center?: f64`, `skip_empty?: bool (default true)` | Mirror-copies a source area across an axis while always preserving the source (never an in-place flip). `axis` (trimmed, case-insensitive): `horizontal` maps x left↔right across a vertical axis; `vertical` maps y top↔bottom across a horizontal axis. `center` must be a finite multiple of `0.5` in `0..=(w-1)` / `0..=(h-1)` (default geometric center `(w-1)/2.0` / `(h-1)/2.0`); with `center2 = round(center * 2)`, `(sx, sy)` maps to `(center2 - sx, sy)` or `(sx, center2 - sy)`. Omitting region defaults to `sx <= floor(center)` (left half) or `sy <= floor(center)` (top half). Overlapping source/target snapshots the full source before writing; overhang clips; no-op writes nothing. |
| `outline` | `color`, `connectivity?: 4\|8 (default 4)`, `background?: color (default "-")`, optional `x0, y0, x1, y1` | Wraps subjects in a 1-cell contour. Reads a pre-op full-canvas snapshot: any cell inside the scan region (default whole canvas; optional region needs all 4 in-bounds coords) equal to `background` (pass `"H2"` on a white-bead canvas) with at least one 4- or 8-connected neighbor not equal to `background` is rewritten to `color`. Two-phase write ensures exactly 1 cell width with zero cascading; neighbor checks see across region borders (clipped only by canvas bounds). |
| `symmetry` | `axis: "x"\|"y"\|"both"`, `center_x?: f64`, `center_y?: f64`, `ops: DrawOp[] (non-empty)` | Symmetric drawing scope (`axis` trimmed, case-insensitive; `center_x`/`center_y` multiples of `0.5`, default geometric center). Child ops run sequentially; every cell written by a child (including `"-"` clears) is synced immediately to symmetric positions (`x`: `(cx2-gx, gy)`, `y`: `(gx, cy2-gy)`, `both`: 4 quadrants; out-of-bounds clipped, axis cells written once). May nest 1 inner `symmetry` (max depth 2); expanded children count toward the 1024-step batch cap, and the whole batch is still 1 undo step. |

---

<a id="ai-rules"></a>

## 7. Shared Rules, Palette Pack & Budgets

### 7.1 Single frozen color-card pack (`mard-221`)

- The sole supported palette pack is standard MARD A–H + M (221 colors, excluding P/Q/R/T/Y/ZG): `pack_id = 1`, pack indices `1..=221` **permanently frozen and never renumbered**.
- Defined in [assets/mard-221.json](assets/mard-221.json) (embedded at compile time as the single source of truth), with line-ending-normalized `palette_sha256`:
  `a80c61bf07b171aa985b1d487f1033f5036cbb1e1c1d4fd982395c2a4bf2ce6a`.
- Every bead's stable identity is `(pack_id, color_idx)`; each MARD code permanently denotes that pack's Chinese name and RGB.
- Legacy 24- and 144-color modes have been removed: passing `"24"` or `"144"` returns a clear tool error and never falls back silently.
- Drawing `ops` accept only the locked pack's Chinese names, MARD codes, or `"-"` (empty); raw `#RRGGBB` is rejected; empty cells and `H2` white beads remain strictly distinct.

### 7.2 Coordinate system, brush & strict validation

- **Coordinates:** `(0, 0)` is top-left; `x` increases right, `y` increases downward.
- **Coordinate bounds:**
  - Geometry endpoints, vertices, curve points, `grid`/`sprite` anchors, and `pixels` stamps are bounded signed integers **`-128..=256`**: in-range overhang clips flush to the canvas edge (fully clipped steps raise a 1-based non-blocking warning rather than an error), while out-of-range coordinates reject the batch.
  - `flood_fill` seeds and region endpoints (`replace_color`, `copy_region`, `mirror`, `outline`) must lie inside the canvas; out-of-bounds values reject the batch.
- **Brush (`brush`):** Must be `1`, `2`, `4`, or `8` (default `1`). Expands as an `N×N` square toward the bottom-right from each raster point (no grid alignment needed, clips at edges). Applies to `pixels`, `line`, stroked `curve`, and `fill: false` primitives; ignored by fills and `flood_fill`.
- **Strict fields:** Every request and every op uses `deny_unknown_fields` (misspelled or retired arguments such as `diamond`'s `cx`/`cy`/`rx`/`ry` fail immediately).

### 7.3 Batch budgets (shared by `draw_batch` and `create_canvas.ops`)

All limits are enforced before the first op executes; exceeding any limit rejects the call with the canvas and undo history untouched:

| Limit | Cap | Notes |
| --- | --- | --- |
| Steps per batch | `1..=1024` | `symmetry` children count expanded |
| `symmetry` nesting depth | `<= 2` levels | Top-level `symmetry` is level 1 |
| Single `pixels` op | `<= 1 MiB` (1,048,576 bytes) / `<= 65,536` stamps | Either cap rejects the batch |
| Cumulative `pixels` per batch | `<= 2 MiB` (2,097,152 bytes) / `<= 65,536` stamps | Summed across all `pixels` ops in one call |
| `curve` points / `polygon` vertices | `<= 1024` points | `curve` stroke `>= 2`, fill `>= 3`; `polygon` `>= 3` |
| Single `grid` or `sprite` template | `<= 16,384` cells | Measured as `rows × cols` before `scale` (`.` included) |
| Total `grid` + `sprite` marks per batch | `<= 65,536` cells | Non-`.` cells summed before `scale` expansion |
| `sprites` dictionary entries | `<= 64` templates | Unused templates are still validated |

### 7.4 State model, preview scales & summary output

- **Single in-memory canvas:** One canvas lives in memory per server instance; restarting drops unsaved work. No import or `1×` native-size export is provided.
- **Decoupled histories:** Undo history is in-memory only (max 16 steps, one-way, cleared by `create_canvas`). The session drawing log is independent, records every effective step (including `undo` and reverted draws), and leaves the server only through `save_image`'s `.bfp` data trio.
- **Upscaling rules:** Previews from `create_canvas` / `draw_batch` / `undo` are always `8×` nearest-neighbor PNGs. Disk `pixel` exports and `save_image`'s default `return_preview: "pixel"` upscale dynamically by an integer factor (`8..=32×`, targeting a long side `<= 1024px`).
- **Canvas summary & low-frequency bead reference:** Success text from `create_canvas` (with `ops`) and `draw_batch` embeds the canvas summary (dimensions, locked pack, remaining undo steps, used colors, total beads excluding empties, and pack-ordered `code: count`); `save_image` prints compact stats. When any bead code appears `1..=3` times, all three append an advisory low-frequency bead note — **informational only, never auto-merged or blocking** (intentional highlights/accents should be kept; accidental stray beads can be merged via `replace_color`).

---

<a id="ai-export"></a>

## 8. Export Artifacts, Session Logs & Offline Verification

All exports share one canonical snapshot of bead codes and occupancy — never RGB-to-code inference. Overlapping strokes count only the final cells.

### 8.1 The `.bfp` data trio

| File | Purpose & guarantees |
| --- | --- |
| `<stem>.bfp` | `BFP1` canonical bead matrix binary: deterministic and compact, containing no RGB values, Chinese names, or full color table — only pack ID and per-pack indices. Because the canvas remembers no background color, `has_background` is always `0`, and `canvas_sha256` hashes only the final cell matrix so identical designs de-duplicate deterministically. |
| `<stem>.bflog.jsonl.zst` | zstd-compressed append-only session drawing log (UTF-8 + LF JSONL): every successful `create_canvas` starts a new `session_id` (`seq` starting at 1); never truncated by `undo` (reverted draws remain, and `undo` entries record effective step counts). Header locks `pixeldraw_version`, `git_commit`, pack metadata (including `palette_sha256`), and optional `context`; each step records normalized parameters and `after_sha256`. Exporting does not clear the in-memory log, so subsequent edits exported under a new stem yield another complete, independent log. |
| `<stem>.manifest.json` | Companion manifest recording `canvas_sha256`, `bfp_sha256`, `log_sha256`, dimensions, pack info, bead counts, version metadata, and the actual `bfp_file` / `log_file` filenames written. |

### 8.2 Bead pattern sheet PNG specification

- **Indices & counting lines:** Light-blue 1-based index bands line all four borders; occupied cells show their MARD code while empty cells stay blank. Counting lines center a parity-matched 5- and 10-bead grid per axis (equal 0–4 cell margins on both edges with no size-specific hacks, e.g. `52` → `1 + 50 + 1`, `104` → `2 + 100 + 2`, `50`/`100` exact multiples of 5 and 10). Minor 5-bead lines are 2 px black (`#000000`), major 10-bead lines are 4 px red (`#DC2626`, falling back to 2 px when `cell < 30px`), and the outer frame is 2 px black, drawn in priority order across grid and index bands.
- **Sizing, pixel fonts & PNG compression:** Sheets stay within `2048px` per side with cells up to `40px`. All text renders with built-in integer-scaled hard-edge 1-bit bitmap fonts (zero anti-aliasing fringe) measured against the locked pack's real widest 3-character code (`Regular5x7 @ 2×` on `cell >= 38px`, `Medium4x6 @ 2×` on `cell = 32..=37px`, and two-line stacked 3-character codes like `M` over `15` when `cell < 32px`). The header displays dimensions, palette, color count, bead count, and the default 2-color pixel badge (`show_brand: true`), staying on one row for wide sheets and wrapping cleanly to 2–3 rows on small sheets. Swatches below show two-line code and count (e.g. `H2` / `(12)`) without color names. PNGs encode as lossless automatic-depth indexed palettes (1/2/4/8-bit `PLTE`, trimmed `tRNS` when transparent, `Up` row filter, high compression, transparently falling back to RGB8/RGBA8 above 256 unique colors).
- **Scope:** PNG only — no SVG/PDF export, multi-page tiling, or physical 1:1 print templates. Drawing coordinates remain 0-based.

<a id="ai-verify"></a>

### 8.3 Offline verification CLI (`verify-log`)

```sh
pixeldraw verify-log cat.bflog.jsonl.zst --bfp cat.bfp
```

- Auto-detects compressed `.bflog.jsonl.zst` vs uncompressed `.bflog.jsonl` via zstd magic bytes.
- Verifies `log_body_sha256`, replays every step from scratch through the exact drawing engine, checks every `after_sha256` and the final `canvas_sha256`, and with `--bfp` also verifies the `.bfp` file hash and decoded matrix.
- Purely read-only and never touches the working directory. Exit code **`0`** on full verification; **`1`** on any failure with the reason (tampered logs identify the first diverging `seq`).

---

<a id="ai-troubleshooting"></a>

## 9. Troubleshooting

| Symptom | Cause & fix |
| --- | --- |
| Running `pixeldraw` directly in a terminal looks hung | **Expected behavior.** The server waits for MCP JSON-RPC messages on `stdin` and prints `pixeldraw mcp ready` to `stderr`. Launch it via your MCP client, or test the binary with `--help` / `--version`. |
| Exported files are missing or fail with permission errors | Without `--output-dir`, exports default to `./output` relative to the server's working directory. Pass an explicit, writable absolute path via `--output-dir` in your MCP config. |
| `save_image` rejects the filename or reports an existing file | Existing files are never overwritten; pick a new name or omit `filename` for auto-naming. Names must use safe ASCII characters, have no path/leading `.` or `-`, stay `<= 200` bytes with derived extensions, and match the chosen `output` mode. |
| Color rejected or invalid `palette` error | Only `mard-221` (`"221"`) is supported (`"24"` / `"144"` were removed), and `ops` reject `#RRGGBB`. Use `match_colors` or `list_colors` to find valid codes. |
| Client does not display preview images | Ensure neither `preview: "none"` nor `return_preview: "none"` was passed, and confirm your MCP client supports rendering PNG image tool results. |
| Need verbose diagnostic logs | Set `RUST_LOG=debug` in the MCP server environment and inspect the client's `stderr` log output. |

---

<a id="license"></a>

## 📄 Additional Info, Contributing & Licensing

### Development & related docs

Before submitting changes, run the full local check suite from [CONTRIBUTING.md](CONTRIBUTING.md) (Rust 1.96.1+):

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

- Agent drawing conventions & summary: [AGENTS.md](AGENTS.md)
- Domain glossary & ADRs: [GLOSSARY.md](GLOSSARY.md) · [docs/adr/](docs/adr/)
- Release history: [CHANGELOG.md](CHANGELOG.md)
- Gallery inventory: [docs/images/README.md](docs/images/README.md)

### Copyright & license

- Source code is licensed under the **[MIT License](LICENSE)** (Copyright © 2026 HHpetra).
- **Third-party data, fonts, dependencies & trademarks** are documented in [THIRD_PARTY.md](THIRD_PARTY.md):
  - `mard-221` color names and HEX values are sourced from [beiyapd.com](https://beiyapd.com/zh-CN/bead-tools#mard) (provenance only; not a claim that upstream charts or names fall under this repository's MIT license).
  - The 12 px CJK header glyph subset on pattern sheets is extracted from **Fusion Pixel Font 12px Proportional zh_hans** under **SIL Open Font License 1.1** (full text in [assets/FUSION_PIXEL_OFL.txt](assets/FUSION_PIXEL_OFL.txt)); ASCII bitmap tables and the 2-color header badge are original to PixelDraw (MIT).
  - The "小红书" name and mark appearing in the default pattern badge remain a third-party trademark outside this repository's MIT license.
  - Rust dependencies retain their own licenses (exact versions in `Cargo.lock`; `zstd` / `zstd-sys` use the BSD-licensed path).
  - Only the selected showcase images in `docs/images/` are included in the repository; local reference photos, screenshots, and the rest of `output/` remain excluded, and inclusion grants no rights to any underlying third-party reference material.
