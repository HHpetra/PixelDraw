# Third-party material

## Palette data

Names and HEX values for the 24-, 144-, and 221-color MARD tables come from
the MARD section of <https://beiyapd.com/zh-CN/bead-tools#mard>. The smaller
tables are subsets: a shared code uses the same name and RGB in every table.

This records the source used for the color data. It is not a claim that the
upstream chart, names, or artwork are covered by this repository's MIT license.

## Pattern sheet font and mark

The compact ASCII pixel bitmap tables (`Tiny3x5`, `Medium4x6`, and `Regular5x7`
in `src/pixel_font.rs`) used for bead codes, ring index numbers, legend
swatches, and `inspect_canvas` coordinate labels are original to PixelDraw and
covered by this repository's MIT license.

The 12 px header bitmap subset in `src/pixel_font.rs` (the Chinese phrases,
`×`, `/`, digits, and `MARD` label on pattern sheets) is extracted from
**Fusion Pixel Font 12px Proportional zh_hans** (`v2026.11.10`,
<https://github.com/TakWolf/fusion-pixel-font>), Copyright (c) 2022 TakWolf
(incorporating glyphs from Ark Pixel Font, Cubic 11, and Galmuri under SIL OFL
1.1). It replaces the earlier proprietary SimHei subset (`assets/SheetFont.ttf`,
now removed) and remains licensed under the **SIL Open Font License 1.1**
(no Reserved Font Name); the full license text is included in
`assets/FUSION_PIXEL_OFL.txt`.

`assets/xiaohongshu-logo.png` is the Xiaohongshu mark shown beside 豆图工坊 on
pattern sheets, copied from the same local project. It is a third-party
trademark and is not covered by this repository's MIT license.

## Dependencies and images

Rust dependencies retain their own licenses; exact versions are in Cargo.lock.
Selected existing output images are included in docs/images at the maintainer's
request for README galleries. Their original paths and export dimensions are
listed in docs/images/README.md. This does not grant rights to any underlying
third-party reference material. Local reference photographs, screenshots, and
the rest of the output directory remain excluded.
