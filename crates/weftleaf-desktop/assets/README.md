# Weftleaf app icon

Brand mark: **Folded Ivory Paper-Leaf & Indigo Weave** (素纸靛青 · 折笺织叶) — sculpted ivory paper pages folded into a botanical leaf silhouette with champagne-gold and sky-blue woven threads on a continuous-curvature deep indigo squircle.

- `weftleaf-512.png` — 512×512 transparent RGBA master artwork.
- `weftleaf-256.png` — 256×256 transparent RGBA in-app logo (HiDPI-ready for settings panel and empty state) and README emblem.
- `weftleaf.ico` — 16/20/24/32/40/48/64/128/256 px PNG frames (16–32 px lightly sharpened with tighter margin for taskbar legibility); `build.rs` embeds it as the executable's icon resource (ID 1, which GPUI loads for the window and taskbar).

# Weftleaf UI icon set (`assets/icons/`)

All 59 UI icons used across `weftleaf-desktop` (including overrides for internal `gpui-component` input/editor search controls) are custom-designed in the **Weftleaf Line-Duotone** style:

- 24×24 optical grid, `1.65px` rounded stroke weight (`stroke="currentColor"`).
- Subtle ink-wash duotone fills (`fill="currentColor" fill-opacity="0.08"–"0.22"`) that adapt automatically to light/dark themes and semantic accent/status colors via GPUI's monochrome SVG tinting.
- Embedded directly into the desktop binary via `src/icons.rs` (`WeftleafIcon` & `WeftleafAssets`).
