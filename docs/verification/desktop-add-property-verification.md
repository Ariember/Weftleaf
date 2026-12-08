# 桌面端「增加笔记属性」功能验证报告

> 日期：2026-12-08
> 对应改动：实现 YAML frontmatter 无损局部属性编辑内核，并启用笔记页眉「更多」菜单与标签页右键菜单中原先置灰的「增加笔记属性」入口，同时联动右侧属性面板、预览区属性卡片与命令面板/可自定义快捷键。

## 实现范围

1. **无损 YAML Frontmatter 编辑引擎（`weftleaf-core`）**
   - 新增 [frontmatter.rs](../../crates/weftleaf-core/src/frontmatter.rs) 并在 [lib.rs](../../crates/weftleaf-core/src/lib.rs) 导出。
   - 支持四类值：`Text`（文本，按 YAML 1.2 规则对特殊字符/布尔数字关键字自动安全加引号）、`List`（列表，支持中英文逗号/分号/换行拆分、`tags` 自动去除 `#` 并去重）、`Boolean`（布尔）与 `Number`（有限数字校验）。
   - `plan_upsert_frontmatter_property` 仅输出精确 UTF-8 字节区间 `FrontmatterEdit`，严格保留前导 UTF-8 BOM、原有 LF/CRLF 换行、关闭分隔符（`---` / `...`）、既有注释、未知嵌套字段与全文正文；已存在列表属性支持「去重追加（保留行内 `[...]` 或块状 `- ` 原缩进）」与「覆盖原列表」两种模式。
2. **原生 GPUI 弹窗与多入口联动（`weftleaf-desktop` + `weftleaf-markdown`）**
   - [view_models.rs](../../crates/weftleaf-desktop/src/view_models.rs) 新增 `PropertyValueKind`、`AddPropertyModalState` 与 `ActiveOverlay::AddProperty`。
   - [doc_ops.rs](../../crates/weftleaf-desktop/src/doc_ops.rs) 与 [overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs) 实现「增加笔记属性」居中弹窗：包含 6 项常用属性快捷预设（`tags` / `aliases` / `description` / `date`（自动填入当天 `YYYY-MM-DD`）/ `author` / `status`）、输入 `tags`/`aliases` 自动切为列表类型、既有属性实时检测与追加/覆盖切换、实时等宽 YAML 写入预览及内联错误提示。
   - 写入经 `EditorAdapter::replace_byte_range` + `flush_active_document_if_dirty` 走统一编辑器缓冲与 daemon IPC 安全落盘链路，天然支持 `Ctrl+Z` 一键撤销、只读/混合换行保护以及分栏/预览/右侧属性面板即时刷新。
   - 全入口打通：
     - 笔记页眉 `⋮` 更多菜单（[tabs_ui.rs](../../crates/weftleaf-desktop/src/tabs_ui.rs) `NoteMoreMenuState::can_add_property`）
     - 标签页右键菜单（[tabs_ui.rs](../../crates/weftleaf-desktop/src/tabs_ui.rs) `TabContextMenuState::can_add_property`）
     - 右侧栏「属性」面板顶部工具栏 `+` 按钮与空态 CTA（[outline.rs](../../crates/weftleaf-desktop/src/outline.rs)）
     - 预览区「笔记属性」卡片右侧 `+ 添加属性` 按钮（[render.rs](../../crates/weftleaf-markdown/src/render.rs) & [preview.rs](../../crates/weftleaf-desktop/src/preview.rs)）
     - 命令面板与可自定义快捷键目录 `AddNoteProperty`（[commands.rs](../../crates/weftleaf-desktop/src/commands.rs) & [views.rs](../../crates/weftleaf-desktop/src/views.rs)）

## 自动化验证记录（`--locked`）

| 命令 | 结果 |
| --- | --- |
| `cargo test --locked -p weftleaf-core` | 61 passed, 0 failed（含 7 项 `frontmatter::tests`：空/非空文档创建、UTF-8 BOM + CRLF 保真、注释/未知嵌套字段/`...` 结束符保留、块状与行内列表去重追加、标量/布尔覆盖、YAML 特殊字符引号与键值校验、既有属性探测） |
| `cargo test --locked -p weftleaf-markdown` | 52 passed, 0 failed |
| `cargo test --locked -p weftleaf-desktop` | 144 passed, 0 failed, 1 ignored（含 `tab_context_menu_state` 与 `note_more_menu_state` 对 `can_add_property` 在普通/只读/空标签态的门控断言） |

## 待 Windows 真机前台复核项

- 「增加笔记属性」弹窗在 100% / 150% / 200% DPI 与浅/深色主题下的布局间距、预设标签折行与实时 YAML 预览显示（尚未人工前台目视验证）。
- 在属性名与属性值输入框中使用中文拼音 IME 组合态输入时按 Enter / Esc 的防误触表现（已接入 `is_composing()` 门控，待 Windows 真机 IME 实测确认）。
- 在预览模式、分栏模式与源码模式下点击「增加笔记属性」添加/追加属性后，按 `Ctrl+Z` 撤销及自动保存落盘的实际交互体验。
