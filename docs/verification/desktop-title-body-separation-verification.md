# 桌面端笔记标题与正文解耦修复验证报告

> 日期：2026-12-08
> 对应改动：彻底解耦顶部无源码笔记标题与正文第一行 Markdown 内容，消除自动保存改名、改标题覆写正文 `#` 标题、预览隐藏顶部标题、标题输入框尺寸溢出及点击正文丢弃未提交标题等冲突。

## 问题根因与修复范围

1. **自动保存回写文件名/笔记标题（[config.rs](../../crates/weftleaf-core/src/config.rs)、[views.rs](../../crates/weftleaf-desktop/src/views.rs)、[settings_panel.rs](../../crates/weftleaf-desktop/src/settings_panel.rs)）**
   - 原实现中 `UserConfig::default().sync_filename_with_title` 默认为 `true`，且桌面端 `save_active_document` 直接透传该配置，导致正文第一行输入 `# ...` 后 200ms 自动保存会把顶部笔记标题和磁盘文件名改写为正文一级标题（即使旧 `config.toml` 已落盘该值也会持续触发）。
   - 修复：将 `UserConfig::default().sync_filename_with_title` 默认改为 `false`（保留配置键兼容既有 `config.toml`），桌面端保存固定传 `false` 禁止正文改写标题，并移除设置面板中会引发冲突的旧「文件名与主标题保持同步」开关。
2. **编辑顶部标题或重命名覆写正文首行 `#`（[tabs_ui.rs](../../crates/weftleaf-desktop/src/tabs_ui.rs)、[overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs)）**
   - 原实现中 `execute_rename_document` 固定传入 `sync_primary_heading: is_md`，修改顶部无源码标题或执行普通笔记重命名时会同步覆写正文第一个 `#` 标题并重载正文缓冲区。
   - 修复：普通笔记改为 `sync_primary_heading: is_md && is_memory_vault`（仅记忆库保留结构化 `#` 头部同步），同步更新重命名弹窗提示文案；普通笔记修改标题不再触碰正文。
3. **预览模式与 PDF 隐藏顶部无源码标题（[preview.rs](../../crates/weftleaf-desktop/src/preview.rs)、[pdf_export.rs](../../crates/weftleaf-desktop/src/pdf_export.rs)、[view_models.rs](../../crates/weftleaf-desktop/src/view_models.rs)）**
   - 原 `compute_display_title` 在无 frontmatter 且正文首块为同名 `# H1` 时返回 `None`，导致预览模式顶部无源码标题突然消失、最上面一行退化为带 `# ` 源码的正文块；同时新建命名笔记（如未解析双链创建）仍会往正文首行插入 `# 标题`。
   - 修复：`compute_display_title` 始终独立依据文件名返回顶部标题，不再因正文首行是否为 `# ...` 而隐藏；所有普通新建笔记（未命名与命名）统一保持空正文，仅记忆库保留结构化模板。
4. **顶部标题输入框布局、焦点切换与空正文编辑（[inline_edit.rs](../../crates/weftleaf-desktop/src/inline_edit.rs)、[split_panes_ui.rs](../../crates/weftleaf-desktop/src/split_panes_ui.rs)、[render.rs](../../crates/weftleaf-markdown/src/render.rs)）**
   - 原 `render_inline_title_editor` 未覆写 `gpui-component` `Input` 默认的固定高度与左右内边距，大字号标题编辑时会水平偏移并向下裁切/溢出影响正文第一行；点击正文块时直接 `self.inline_title_edit = None` 会丢弃刚输入的标题；仅含 frontmatter 的空正文在预览模式下无法点击输入正文。
   - 修复：为标题 `Input` 显式设置 `.px_0().py_0().h(px((font_size * 1.28).ceil()))`，并对齐分屏非活动源码窗格顶部标题排版；`activate_inline_block_edit` 先提交未落盘的顶部标题再进入正文编辑；预览模式下标题按 Enter 确认后若正文为空自动进入正文首行；支持仅含 frontmatter 的空正文点击输入并自动补齐分隔空行不破坏 `---`。

5. **双栏右栏渲染隔离与单栏预览按回车即时切分渲染（[preview.rs](../../crates/weftleaf-desktop/src/preview.rs)、[inline_edit.rs](../../crates/weftleaf-desktop/src/inline_edit.rs)）**
   - 原 `render_markdown_preview_with` 在双栏模式（`ViewMode::Split`）下仍然绑定 `on_block_activate` 并挂载 `inline_edit` `Textarea`，且点击双栏右侧标题按回车会把焦点送入右栏就地源码框，导致双栏右栏变成未渲染源码输入框；同时单栏预览模式在 `inline_edit` 中按回车不会切分已完成的标题/块，导致 `# 标题\n` 立刻触发 `!text.contains('\n')` 退化为小字且长期遮盖 `MarkdownView` 不渲染。
   - 修复：双栏模式右栏严格保持纯实时渲染预览（不绑定正文 `on_block_activate`、不挂载正文 `inline_edit`，顶部标题回车统一聚焦左侧源码编辑器）；单栏预览模式新增 `compute_inline_block_split`，在非组合态、非表格单元格下按回车完成 ATX 标题（`#`..`######`）或空行结束普通块/闭合代码块/公式块/frontmatter 时，立即释放前置已完成块交由 `MarkdownView` 实时渲染，光标留在后续新行无缝继续输入。

## 自动化验证记录（`--locked`）

| 命令 | 结果 |
| --- | --- |
| `cargo test --locked -p weftleaf-core -p weftleaf-markdown --lib` | 52 passed, 0 failed |
| `cargo test --locked -p weftleaf-storage --lib` | 78 passed, 0 failed |
| `cargo test --locked -p weftleaf-desktop --bin weftleaf` | 150 passed, 0 failed, 1 ignored |
| `cargo clippy --locked -p weftleaf-markdown -p weftleaf-desktop --all-targets --no-deps -- -D warnings` | 通过（0 warnings） |

## 待 Windows 真机前台复核项

- 在 Windows 真机（100% / 150% DPI）下分别验证源码、分屏、预览三种模式：
  - 新建笔记后点击顶部无源码标题输入标题、按 Enter 或直接点击正文首行输入 `# 同名标题` / `# 其他一级标题` / 普通文本：标题与正文互不改写、互不消失、不丢弃标题改动；
  - 双栏模式下点击右栏标题按 Enter 聚焦左侧源码编辑器，左侧输入 `# 数字信号` 并连续回车，右侧始终实时渲染为一级标题而不退化为源码输入框；
  - 单栏预览模式下输入 `# 数字信号` 按回车立即渲染为一级标题、输入段落后双回车立即渲染为段落，代码块/公式块内部空行不误切分、闭合后空行即时渲染；
  - 点击编辑顶部大标题时输入框无横向跳动、无高度裁切或与正文第一行重叠，中文 IME 组合态输入正常；
  - 仅含 YAML 属性（无正文）的笔记在预览模式点击下方提示区可正常开始输入正文且不破坏 frontmatter `---`。
