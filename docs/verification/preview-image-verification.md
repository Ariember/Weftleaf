# 预览图片显示改版与远程图片按需加载验证报告

- 日期：2026-12-04
- 范围：`weftleaf-desktop`（`preview.rs`、新增 `remote_image.rs`、`settings_panel.rs`、`views.rs`）、`weftleaf-markdown`（`parser.rs`）、`weftleaf-core`（`config.rs`）、`weftleaf-storage`（`config_store.rs`）

## 改动摘要

1. **图片显示改版**（`preview.rs::image_frame`）
   - 去掉原来的“灰底大卡片 + 路径 + 点击查看大图”包装，图片直接内联显示：按原始尺寸展示，超出阅读宽度时按比例缩小；高图按 560 px 高度上限等比限宽，不留空白也不变形（基于头部解析出的像素尺寸设置 `aspect_ratio`，没有尺寸信息的 SVG 回退为 `ObjectFit::Contain`）。
   - 10 px 圆角、低透明度描边（白底图片也能看清边界），悬停时描边变为主题强调色；本地图片点击打开内置大图预览。
   - 只有 alt 文本既不等于目标路径、也不等于文件名时才在图下显示弱化说明文字；解码失败显示“图片解码失败”。
   - 其余所有状态（远程未加载 / 加载中 / 失败 / 已释放 / 等待加载 / 不支持的嵌入）统一为最大宽度 520 px 的紧凑卡片：左侧图标块，中间标题加一行副标题（主机名与状态），右侧操作按钮。
2. **远程图片加载**
   - 新增设置项 `preview_load_remote_images`（默认 `false`），位于 **设置 → 阅读与预览 → 图片与外部资源 → 自动加载远程图片**，描述中写明会向图片服务器暴露 IP。
   - 预览中任意图片均可右键：远程图片有「加载此图片 / 重新加载此图片」「始终自动加载远程图片」（勾选状态与设置同步）、「在浏览器中打开」「复制图片地址」；本地图片有「查看大图」「重新加载」（仅失败或已释放时出现）、「复制图片路径」。未加载卡片上另有「加载图片」按钮和外链按钮。
   - 单张手动加载不改变全局设置；加载状态只在本次运行中有效，切换笔记库时随缓存一起清空。
3. **网络与资源边界**（`remote_image.rs`）
   - 只允许 `http/https`；拒绝内嵌用户名密码、控制字符、空白和超过 4096 字节的地址。
   - 使用系统 WinHTTP（遵循系统代理，TLS 由 Schannel 提供），没有新增第三方 crate，只给 `windows-sys` 增加 `Win32_Networking_WinHttp` feature；不发送 Cookie 和 `Referer`，禁止 HTTPS 降级到 HTTP，最多跟随 5 次重定向，超时为 8/8/10/15 s。
   - 首次需要时才启动 2 个工作线程，队列上限 24；队列满时不记失败，之后渲染时自动重试，手动触发时给出提示。
   - 响应体上限 10 MiB（检查 `Content-Length`，读取过程中也检查）。位图格式必须通过魔数识别（避免把 404 HTML 当作 `.png`），SVG 按文本识别；复用 `validate_image_dimensions` 防止解压炸弹。
   - 非 Windows 平台明确返回“当前平台暂未实现远程图片加载”。
4. **缓存**：`LocalImageCache` 改为 `ImageCache`，本地和远程图片共用 16 MiB 预算，按 LRU 淘汰（每次渲染会刷新当前文档图片的使用顺序）。
   - 被淘汰的图片标记为“已释放”且不自动重新加载，避免一篇文档的图片总量超过预算时反复加载和淘汰；这类标记最多保留 256 个。
   - 每个异步结果都带 token，重试或清空缓存后，过期结果不会写入。
5. `MarkdownDocument::collect_remote_image_targets()`：去重收集段落、列表、引用、Callout、表格和脚注中的远程图片地址。

## 自动化验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo test --workspace --no-fail-fast` | 全部通过（`weftleaf-desktop` 39 通过、1 项联网测试默认忽略；新增 URL 校验、主机名/文件名显示、魔数/SVG/HTML/解压炸弹识别、请求路径编码、缓存 token 过期、超预算标记已释放、LRU 保护和图片说明文字等单测；`weftleaf-markdown` 新增本地/远程目标拆分去重单测；配置 TOML 往返测试覆盖新键） |
| `cargo test -p weftleaf-desktop fetches_real_remote_png -- --ignored` | 通过：经 WinHTTP 真实拉取 `https://www.rust-lang.org/static/images/rust-logo-blk.svg` 并识别为 SVG |

> 注：`s2_cli_index_rebuild...` 集成测试依赖先构建出 `weftleaf-cli.exe`，执行 `cargo build -p weftleaf-cli` 后通过；这是已有的测试前置条件，与本次改动无关。

## 尚未真机验证项

- **窗口视觉未核验**：本轮执行环境中 `weftleaf.exe` 可以启动（GPU 设备创建成功），但所在会话枚举不到可见窗口（`EnumWindows` 返回 0，`GetCursorPos` 被拒绝访问），无法用 `PrintWindow` 截图。以下项目需要人工在 Windows 真机复核：亮色/暗色主题下的图片描边、圆角和悬停效果，小图/大图/高图的缩放，状态卡片布局，右键菜单的弹出位置与勾选状态，设置开关与右键“始终自动加载”之间的联动，以及 100%/150%/200% DPI。
- 公司代理或 PAC 环境下的系统代理行为尚未实测。
