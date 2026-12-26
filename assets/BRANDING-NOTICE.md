# WADlock branding and third-party notice

## WADlock icon

The WADlock application icon (`assets/wadlock.svg`, `assets/wadlock.png`,
`assets/wadlock.ico`, the embedded window icon and the brand mark painted by
`paint_logo` in `crates/wadlock-app/src/widgets.rs`) is original WADlock
artwork: a chunky, pixel-built cyan **W** on a deep-teal rounded tile with a
cyan rim.

It uses the cyan (`#2EEDFC`), deep-teal (`#033F53`) and pale-cyan (`#A8F8FF`)
colours of WADlock's theme, which is inspired by UZDoom's official palette. The
current icon contains no UZDoom emblem artwork. The WADlock icon and the rest of
WADlock's source code and documentation are licensed under the MIT License (see
`LICENSE`).

Keep `paint_logo`, `assets/wadlock.svg`, `assets/wadlock.png` and
`assets/wadlock.ico` in sync when changing the mark: the SVG geometry is a
512×512 rounded tile (`rx=128`) with the 9×11 pixel-W grid encoded by
`PIXEL_W_ROWS` in `widgets.rs`, the PNG is rasterized from the SVG with
`rsvg-convert -w 512 -h 512`, and the multi-size ICO is generated from the PNG
for Windows shortcuts and the Windows application installer.

## UZDoom

WADlock is an independent project and is not affiliated with, sponsored by or
endorsed by the UZDoom Team. "UZDoom" is used only to identify the engine that
WADlock manages and launches. UZDoom's name and palette are credited as design
lineage; no UZDoom logo artwork is included in the current icon.

## Fonts

Barlow and Barlow Condensed are bundled under the SIL Open Font License 1.1;
see `crates/wadlock-app/assets/fonts/OFL.txt`.
