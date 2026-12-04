# Weftleaf 应用图标重设计验证报告

- 日期：2026-12-04
- 变更范围：重新设计 Weftleaf（笺织）软件主图标，替换原朴素蓝底汉字图标。

## 设计与资产清单

- 设计主题：**素纸靛青 · 折笺织叶（Folded Ivory Paper-Leaf & Indigo Weave）**
  - 底座：连续曲率超椭圆（squircle）深邃靛青渐变，顶部叠加柔和内高光描边以适配浅/深色任务栏。
  - 图形：无文字纯图形徽标，两片温润象牙白宣纸曲面卷折为舒展叶片，叶脉中以香槟金与天青丝线交织，呼应 **Weft（织纬）+ Leaf（笺叶）**。
- 更新与新增文件：
  - `crates/weftleaf-desktop/assets/weftleaf-512.png`（512×512 透明底母版）
  - `crates/weftleaf-desktop/assets/weftleaf-256.png`（256×256 透明底高 DPI 应用内 Logo 与 README 展示图）
  - `crates/weftleaf-desktop/assets/weftleaf.ico`（16/20/24/32/40/48/64/128/256 px 共 9 帧 PNG-in-ICO，16–32 px 收紧至 2% 留白并轻度锐化）
  - `fixtures/demo-vault/assets/weftleaf-mark.png`（同步更新为 256×256 新版标识）
  - `crates/weftleaf-desktop/src/views.rs`（`APP_LOGO` 改为嵌入 `weftleaf-256.png`）
  - `README.md` 与 `crates/weftleaf-desktop/assets/README.md`
- 清理废弃旧资产：移除 `weftleaf-source.svg`、`weftleaf-small-source.svg`、`weftleaf.svg`、`weftleaf-small.svg`、`weftleaf-128.png`。

## 验证结果

1. **视觉与多尺寸检查**：已生成浅色（`#F6F7FB`）与深色（`#161822`）双背景 `16/24/32/48/64/128 px` 预览拼图并逐尺寸审阅，确认边缘透明抗锯齿干净无白边、超椭圆圆角平滑、16 px 任务栏尺寸下叶片轮廓清晰可辨。
2. **可执行文件资源嵌入与编译**：
   - `cargo build -p weftleaf-desktop --locked`：通过（零 `cargo:warning`，`build.rs` 正常解析 9 帧 ICO 并链接至 `weftleaf.exe` 资源 ID 1）。
3. **单元测试**：
   - `cargo test -p weftleaf-desktop --locked`：通过（42 passed, 0 failed, 1 ignored）。

## 待人工真机复核项

- Windows 11 资源管理器、任务栏（浅/深色主题）与窗口标题栏在 100% / 150% / 200% DPI 下的实际图标观感（未真机目视复核）。
- 应用内设置面板关于页（`48 px`）与空状态页（`72 px`）实机渲染效果。
