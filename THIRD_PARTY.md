# Third-party material

## Palette data

Names and HEX values for the single frozen `mard-221` pack — the only supported
color card (`pack_id = 1`, pack indices `1..=221`) — come from the MARD section
of <https://beiyapd.com/zh-CN/bead-tools#mard>. They are stored in the external
pack file `assets/mard-221.json`, which is embedded at compile time as the
single source of truth.

This records the source used for the color data. It is not a claim that the
upstream chart, names, or artwork are covered by this repository's MIT license.

## Pattern sheet font and mark

The compact ASCII pixel bitmap tables (`Tiny3x5`, `Medium4x6`, and `Regular5x7`
in `src/pixel_font.rs`) and the 2-color pixel header badge bitmap
(`draw_xhs_badge` in `src/pixel_font.rs`) are original to PixelDraw and covered
by this repository's MIT license.

The 12 px header bitmap subset in `src/pixel_font.rs` (the Chinese phrases,
`×`, `/`, digits, and `MARD` label on pattern sheets) is extracted from
**Fusion Pixel Font 12px Proportional zh_hans** (`v2026.11.10`,
<https://github.com/TakWolf/fusion-pixel-font>), Copyright (c) 2022 TakWolf
(incorporating glyphs from Ark Pixel Font, Cubic 11, and Galmuri under SIL OFL
1.1). It replaces the earlier proprietary SimHei subset (`assets/SheetFont.ttf`,
now removed) and remains licensed under the **SIL Open Font License 1.1**
(no Reserved Font Name); the full license text is included in
`assets/FUSION_PIXEL_OFL.txt`.

The `[小红书]` header badge rendered beside 豆图工坊 on pattern sheets uses a
built-in 2-color (`#FF2442` / `#FFFFFF`) pixel-font bitmap (replacing the
earlier raster `assets/xiaohongshu-logo.png`, now removed). The "小红书"
name and mark remain a third-party trademark and are not covered by this
repository's MIT license.

## Dependencies and images

Rust dependencies retain their own licenses; exact versions are in Cargo.lock.
The data-export work of 0.3.0 introduces three crates worth naming explicitly:

- **sha2** (0.10.x) computes the `canvas_sha256` / `palette_sha256` content
  hashes and the `.bfp` / log / manifest file hashes. Copyright (c) 2016-2024
  The RustCrypto Project Developers, dual-licensed under **MIT OR Apache-2.0**.
- **zstd** (0.13.6) compresses and decompresses the session drawing log
  (`.bflog.jsonl.zst`). Copyright (c) 2026, Alexandre Bury, licensed under
  **BSD-3-Clause**. It links **zstd-sys** (2.2.0+zstd.1.6.0), which is
  **BSD-3-Clause AND BSD-2-Clause** and vendors the reference **zstd** C
  library (v1.6.0) from Facebook / Meta; those bundled C sources are
  dual-licensed under the **BSD 3-Clause License OR GPL-2.0** (see the license
  header of each vendored source in the `zstd-sys` crate). PixelDraw builds the
  BSD-licensed path of that dual license.
- **serde_json** (1.0.x), promoted from a dev-dependency in 0.3.0, serializes
  the session log and manifest JSON. Copyright (c) 2017 Serde Contributors,
  dual-licensed under **MIT OR Apache-2.0**.
- **png** (0.18.x), already present transitively via `image`, writes lossless
  1/2/4/8-bit indexed PNGs (`PLTE` / trimmed `tRNS`, `Compression::High`,
  `Filter::Up`) with automatic 24/32-bit fallback. Dual-licensed under
  **MIT OR Apache-2.0**.

Selected existing output images are included in docs/images at the maintainer's
request for README galleries. Their original paths and export dimensions are
listed in docs/images/README.md. This does not grant rights to any underlying
third-party reference material. Local reference photographs, screenshots, and
the rest of the output directory remain excluded.
