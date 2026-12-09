# 桌面端标签栏下拉菜单与按钮尺寸调整验证（2026-12-08）

## 改动

- `crates/weftleaf-desktop/assets/icons/layers.svg` & `crates/weftleaf-desktop/src/icons.rs`：按 24×24 Line-Duotone 规范新增 `WeftleafIcon::Layers` 图标。
- `crates/weftleaf-desktop/src/split_panes_ui.rs`：移除 `TabBar::menu(true)` 渲染的过小内置下拉按钮；在标签栏右侧 `right_controls` 中、右侧栏展开按钮旁新增 `28×28` 命中区、`20px`（`icon_size::TOOLBAR`）下拉箭头按钮，并在分屏各窗格同步提供。
- `crates/weftleaf-desktop/src/tabs_ui.rs` & `crates/weftleaf-desktop/src/views.rs`：新增 `TabListMenuState`、`build_pane_tab_list_menu` 与 `WeftleafApp::favorite_note_paths`，下拉菜单按分组展示：
  1. `堆叠标签页`（当前未实现，显式置灰不可用）与 `收藏当前 N 个标签页`（去重统计当前窗格未收藏的文件标签页并一键批量收藏，已全部收藏或无库/无文件标签页时置灰）。
  2. `全部关闭`（关闭当前窗格所有未锁定标签页，全部锁定时置灰）。
  3. 当前窗格已打开标签页列表（带类型图标，当前激活项右侧显示勾选，点击切换）。

## 自动化验证

- `cargo test --locked -p weftleaf-desktop --bin weftleaf`：152 passed，0 failed，1 ignored（包含新增 `tabs_ui::tests::tab_list_menu_state_tracks_bookmarks_close_all_and_active_tab` 与 `icons::tests::all_custom_icons_are_valid_svgs_and_loadable`）。
- `cargo clippy --locked -p weftleaf-desktop --all-targets`：`weftleaf-desktop` 零告警（仅既有 `weftleaf-core/src/frontmatter.rs` 的 `if_same_then_else` 告警，与本次无关）。

## 未验证

- Windows 真机多档 DPI（100% / 150% / 200%）下下拉箭头视觉比例、弹窗锚点定位与多标签滚动体验待人工前台复核。
