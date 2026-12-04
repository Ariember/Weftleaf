# 编辑器图片粘贴支持验证报告

- 日期：2026-12-04
- 范围：`weftleaf-core`（`file_preview.rs`、`index.rs`、`ports.rs`、`lib.rs`）、`weftleaf-protocol`（`messages.rs`、`client.rs`、`lib.rs`）、`weftleaf-storage`（`storage.rs`）、`weftleaf-daemon`（`main.rs`、`tests/s2_integration.rs`）、`weftleaf-desktop`（新增 `image_paste.rs`，改动 `Cargo.toml`、`main.rs`、`editor_adapter.rs`、`inline_edit.rs`、`preview.rs`、`service_client.rs`、`views.rs`）、工作区 `Cargo.toml` / `Cargo.lock`

## 改动摘要

1. **核心领域与安全协议（`weftleaf-core` + `weftleaf-protocol`）**
   - 新增 `detect_image_format_strict`：严格按文件头魔数校验位图格式（PNG/JPEG/GIF/WebP/BMP/ICO/TIFF），SVG 仅在显式允许且验证 UTF-8 `<svg` 头部时通过，拒绝以伪造扩展名绕过校验。
   - 新增 `LocalImageFormat::extension`、`SaveLocalImageRequest`、`SavedLocalImage` 与 `VaultStoragePort::save_local_image`。
   - 协议新增 `CAPABILITY_ATTACHMENTS`（`"attachments"`）能力声明与 `ServiceRequest::SaveLocalImage` / `ServiceResponse::LocalImageSaved`，桌面端 `DESKTOP_REQUIRED_CAPABILITIES` 同步接入旧版 `weftleafd` 能力协商提示。
2. **后端存储与 Daemon IPC（`weftleaf-storage` + `weftleaf-daemon`）**
   - `LocalVaultStorage::save_local_image` 严格在服务端执行 vault 授权、10 MiB 体积上限、严格魔数校验与 `validate_image_dimensions` 解压炸弹拦截。
   - 根据 `from_relative_path` 计算当前笔记同目录下的 `assets/` 目录（根目录笔记为 `assets`，子目录笔记如 `notes/design/arch.md` 为 `notes/design/assets`），若不存在则自动创建，全程经 `resolve_within_vault` 阻断路径穿越与越界 symlink/junction，并拒绝同路径已存在非目录文件。
   - 文件名安全清洗：保留 Unicode（含中文）文件名，替换空白、Windows 禁用字符与破坏 Markdown 链接的字符（`()[]#%`）为 `-`，为 Windows 保留设备名（如 `CON`）加安全前缀；无建议文件名时自动生成 UTC 时间戳 `paste-YYYYMMDD-HHMMSS.<ext>`；通过 `OpenOptions::create_new(true)` 原子防重名创建（`-1`、`-2`… 递增或短哈希兜底），写入并 `sync_all` 落盘，失败时清理残留文件。
   - 返回相对路径 `markdown_relative_path = "assets/<file>"`，可直接被 `read_local_image` 与常见 Markdown 工具相对解析。
3. **桌面端剪贴板粘贴接入（`weftleaf-desktop`）**
   - 新增 `image_paste.rs` 并将 `gpui-kit 0.12.0` 原生 `on_paste` 钩子同时接入主源码编辑器（`Editor`）与预览区行内块编辑器（`Textarea`），拦截 `Ctrl+V` / `Cmd+V` 与右键「粘贴」。
   - 焦点与模式保护：验证实际编辑区焦点（避免劫持 `Ctrl+F` 编辑器内搜索框）、跳过只读文档/图谱/非 Markdown 文件预览；纯文本优先（剪贴板同时含非空文本与位图如 Excel/Word 复制单元格时保留纯文本粘贴，忽略仅含空白或 `\u{FFFC}` 占位符的富文本单图复制）。
   - 支持两种 Windows 剪贴板图片来源：内存图片（截图/浏览器复制图片）与资源管理器复制的图片文件（`ExternalPaths`，单次上限 10 张，文件不可读时自动回退至并存的内存位图）。
   - 后台线程处理（离开 UI 线程）：`CF_DIB` 转换来的 BMP 截图经已锁定在 `Cargo.lock` 的 `image 0.25.10`（仅启用 `bmp` + `png`，零新增第三方 crate）转码为紧凑 PNG 后经 daemon IPC 落盘；并发粘贴任务上限 4。
   - 防过期异步应用：校验完成时仍处于同一 vault、同一可编辑文档（及同一行内编辑块）后，以单步原子撤销（`EditorState::replace` / `TextareaState::replace`）在光标/选区处插入 `![alt](assets/...)`，同步预热 `ImageCache` 立即渲染预览并刷新左侧文件树；若期间已切换文档则不误写入新文档并给出状态提示。

## 自动化验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo test --workspace --exclude weftleaf-daemon --locked` | 通过：164/164（`weftleaf-core` 29、`weftleaf-desktop` 73 + 1 项联网测试 ignored、`weftleaf-markdown` 32 + 1 项 doctest ignored、`weftleaf-protocol` 6、`weftleaf-storage` 24、`weftleaf-cli` 0） |
| `cargo build -p weftleaf-cli --locked --target-dir <temp>` + `cargo test -p weftleaf-daemon --locked --target-dir <temp>` | 通过：16/16（`s0_s1_integration` 7 + `s2_integration` 9，含新增跨进程 `daemon_save_local_image_creates_sibling_assets_and_serves_preview`） |
| `git diff Cargo.lock` | 仅在 `weftleaf-desktop` 依赖列表复用已锁定的 `image 0.25.10`，零新增 crate |
| `cargo tree -p weftleaf-cli --locked --depth 2` & `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过：`weftleaf-cli` 保持零 GPUI/image/SQLite 依赖，`weftleaf-markdown` 仅依赖 `gpui-kit` 与 `pulldown-cmark` |

> 注：测试期间检测到桌面已有正在运行的 `weftleaf.exe` 与 `weftleafd.exe` 占用 `target\debug\weftleafd.exe`，未强行中断用户进程，而是使用独立临时 `--target-dir` 完成 `weftleaf-daemon` 全量跨进程集成测试并在结束后清理临时目录。如需在桌面上体验新功能，请关闭旧的 `weftleaf.exe` 与 `weftleafd.exe` 后重新编译运行工作区二进制。

## 尚未真机验证项

- **Windows 真实剪贴板交互未真机验证**：`Win+Shift+S` / `PrintScreen` 截图粘贴（`CF_DIB` → PNG）、浏览器「复制图片」、微信/QQ 图片复制、Windows 资源管理器 `Ctrl+C` 复制单张/多张图片文件在源码模式、分栏模式与预览行内编辑模式下的实际 `Ctrl+V` 体验、撤销（`Ctrl+Z`）与预览即时渲染需人工真机复核。
- **IME / DPI / 视觉交互未真机验证**：中文输入法切换状态下的 `Ctrl+V`、编辑器内 `Ctrl+F` 搜索框粘贴不误触发图片粘贴、100%–200% 多档 DPI 下的预览显示需人工真机复核。
