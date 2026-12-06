# 自定义快捷键、扩展命令目录与全局开关验证报告

- 日期：2026-12-06
- 范围：
  1. `weftleaf-core::shortcuts` 与 `UserConfig.shortcuts`（`ShortcutSettings` 持久化模型、全局开关 `enabled` 默认开启、每命令自定义覆盖表 `overrides`、按键规范化/安全校验/格式化与收敛上限）
  2. `weftleaf-storage::config_store`（`KNOWN_CONFIG_KEYS` 接入 `"shortcuts"` 及 TOML 完整往返零未知键校验）
  3. `weftleaf-desktop::commands`（73 项真实命令目录：保留原 17 项默认快捷键 + 新增 56 项默认未设置快捷键；`gpui-kit` 基础按键快照 + `KeyBinding::load` 动态热键重绑、冲突检测与实时全局开关）
  4. `weftleaf-desktop::settings_panel`（Obsidian 风格「设置 → 快捷键」面板：全局开关卡片、状态统计与「恢复全部默认」、关键字搜索与按快捷键监听筛选、全部/已分配/未分配/自定义/冲突筛选胶囊、点击 `+` / `未设置` 实时按键录制（`cx.intercept_keystrokes` 拦截防误触，`Esc` 取消）、多组快捷键绑定/单条删除/单命令恢复默认与红色冲突高亮）
  5. `weftleaf-desktop::views` / `overlays` / `editor_adapter` / `canvas_view`（全部 56 项新增动作真实落地、UTF-8/CJK 安全 Markdown 选区包裹与行前缀切换、白板快捷键联动全局开关、命令面板与欢迎页快捷键提示动态同步）

## 自动化验证记录

| 检查项 | 命令 | 结果 |
| --- | --- | --- |
| 修改文件格式检查 | `rustfmt --edition 2024 --check`（全部 12 个改动文件） | 通过（0 差异） |
| 静态检查 | `cargo clippy --locked --no-deps -p weftleaf-core -p weftleaf-storage -p weftleaf-desktop --all-targets -- -D warnings` | 本轮 12 个改动文件零警告（未改动的 `inline_edit.rs` 存在历史 `collapsible_if` 4 处） |
| 核心单测 | `cargo test --locked -p weftleaf-core` | 48/48 通过（含新增按键规范化、安全组合键校验、显示格式、添加/移除/清空/恢复生命周期、异常配置收敛 5 项单测） |
| 存储单测 | `cargo test --locked -p weftleaf-storage` | 56/56 通过（含 `config_store` 完整 `UserConfig.shortcuts` TOML 往返零未知键测试） |
| 桌面端单测 | `cargo test --locked -p weftleaf-desktop` | 117/117 通过，1 ignored（联网图片测试；含新增 73 项命令目录唯一性与零冲突校验、自定义冲突检测、全局开关隐藏提示、Markdown 选区包裹/行前缀 Unicode 安全编辑、设置页五档筛选与按键筛选单测） |

## 未真机验证项（需 Windows 实机交互复核）

- Windows 真机窗口内点击 `+` /「未设置」录制各类组合键（含中文 IME 开启状态、AltGr、小键盘、功能键 `F1`–`F12` 及系统保留组合键）
- 关闭全局快捷键开关后在主窗口、源码编辑器与白板视图下实际按键行为与正常文字输入手感
- 100% / 125% / 150% / 200% 多档 DPI 下「设置 → 快捷键」面板滚动、胶囊换行、冲突提示 tooltip 与视觉对齐
