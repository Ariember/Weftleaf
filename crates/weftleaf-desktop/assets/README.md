# Weftleaf app icon

- `weftleaf-source.svg` / `weftleaf-small-source.svg` — editable sources: the 「笺」 glyph on an
  indigo basket-weave tile (small variant for 16–32 px drops the texture and enlarges the glyph).
- `weftleaf.svg` / `weftleaf-small.svg` — the same artwork with text flattened to paths, so
  rendering does not depend on installed fonts.
- `weftleaf.ico` — 16/20/24/32/40/48/64/128/256 px PNG frames; `build.rs` embeds it as the
  executable's icon resource (ID 1, which GPUI loads for the window and taskbar).
- `weftleaf-128.png` — in-app logo (top bar and empty state).

The glyph outline comes from Noto Serif SC (Black), licensed under the SIL Open Font License 1.1.

# Weftleaf UI icon set (`assets/icons/`)

All 50 UI icons used across `weftleaf-desktop` (including overrides for internal `gpui-component` input/editor search controls) are custom-designed in the **Weftleaf Line-Duotone** style:

- 24×24 optical grid, `1.65px` rounded stroke weight (`stroke="currentColor"`).
- Subtle ink-wash duotone fills (`fill="currentColor" fill-opacity="0.08"–"0.22"`) that adapt automatically to light/dark themes and semantic accent/status colors via GPUI's monochrome SVG tinting.
- Embedded directly into the desktop binary via `src/icons.rs` (`WeftleafIcon` & `WeftleafAssets`).
