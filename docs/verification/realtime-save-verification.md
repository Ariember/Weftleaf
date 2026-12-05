# 实时自动保存与会话内撤销保留验证报告

- 日期：2026-12-03
- 工具链：`rust-toolchain.toml` 锁定版本，全量 `--locked` 校验

2026-12-05 更新：有未保存修改且自动保存受阻时，关闭窗口会等待用户处理。保存重试和退出行为见[审计修复验证记录](code-audit-repairs.md)。

## 改动摘要

1. **默认并持续开启实时自动保存**
   - `crates/weftleaf-core/src/config.rs`：`UserConfig::default()` 将 `auto_save_file` 默认为 `true`、`auto_save_delay_ms` 默认为 `200ms`（`AUTO_SAVE_DELAY_MS_MIN = 100`）；`UserConfig::sanitize()` 强制 `auto_save_file = true`，确保旧版 `config.toml` 自动升级到实时保存。
   - `crates/weftleaf-desktop/src/settings_panel.rs`：将「文件与保存」中的自动保存分组更新为「实时保存」，提供 `200 ms / 500 ms / 1 秒 / 3 秒` 防抖档位并说明未退出前可随时 `Ctrl+Z` / `Ctrl+Y` / `Ctrl+Shift+Z` 回退。
2. **串行无竞争落盘与防误报保护**
   - `crates/weftleaf-desktop/src/views.rs`：
     - `save_active_document` 在 `SaveState::Saving` 期间不再取消或并发覆盖进行中的保存任务，改为记录待续导航/关闭标记并在返回 `new_revision` 后紧接着补写最新内容，避免旧 `expected_revision` 触发误报 `RevisionConflict`。
     - `check_active_document_external_state` 忽略与进行中保存重叠或 `observed_revision == base_revision` 的过期检查结果，防止自身实时保存触发外部修改横幅或重载清空撤销栈。
     - 编辑器失焦（`InputEvent::Blur`）、窗口失焦（`observe_window_activation`）、切换笔记/附件/目录/前进后退历史及关闭窗口（`window.on_window_should_close`）均在可安全保存时自动立即落盘；若处于只读保护、IME 组合态或外部冲突/错误状态，则保持显式提示不静默覆盖且不阻塞用户关闭。
3. **退出前完整可回退（含跨文件切换）**
   - `crates/weftleaf-desktop/src/editor_adapter.rs`：`EditorAdapter` 维护上限 `32` 篇的每 `SourceId` `EditorState` 会话 LRU 缓存；实时保存不调用 `set_value`，切换至其他笔记再返回同一未在外部变动的笔记时复用原 `EditorState`，完整保留原生撤销/重做栈与光标位置，直到应用退出或切换笔记库。
   - `crates/weftleaf-desktop/src/commands.rs`：非 macOS 平台补充绑定 `Ctrl+Shift+Z` 至 `Redo`（与原生 `Ctrl+Z` / `Ctrl+Y` 并存）。

4. **可关闭恢复记录与提示横幅**
   - `crates/weftleaf-core/src/ports.rs`、`crates/weftleaf-storage/src/{state_db.rs,storage.rs}`、`crates/weftleaf-protocol/src/{messages.rs,client.rs}`、`crates/weftleaf-daemon/src/main.rs`、`crates/weftleaf-desktop/src/{service_client.rs,views.rs,settings_panel.rs}`：新增 `ResolveRecoveries` RPC（支持单条或整库标记 `resolved = 1`），为文档顶部的「存在恢复记录」横幅、左侧栏底部的「N 个未处理的恢复草稿」提示、设置面板待处理草稿徽标，以及 `degraded_notice` / `config_warnings` 横幅全部补齐「关闭/清除」按钮。

## 自动化验证

| 检查项 | 命令 | 结果 |
| --- | --- | --- |
| Workspace Clippy | `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings / 0 errors） |
| 核心 / 协议 / 存储 / 桌面单测 | `cargo test -p weftleaf-core -p weftleaf-protocol -p weftleaf-storage -p weftleaf-desktop --locked` | 通过（25 + 6 + 18 + 25 = 74/74 passed） |
| `weftleaf-daemon` 跨进程集成测试 | `cargo test --workspace --locked` | **未运行**：当前环境存在用户正在运行的 `target/debug/weftleaf.exe` 与 `target/debug/weftleafd.exe`，导致链接 `target/debug/weftleafd.exe` 返回 `os error 5 (拒绝访问)`；需关闭正在运行的旧实例后重跑确认 |

## 真机人工验证项（未验证）

- 真机编辑后立即关闭窗口（`X` / `Alt+F4`）、切换笔记、Alt-Tab 失焦与 `Ctrl+Z` / `Ctrl+Y` / `Ctrl+Shift+Z` 连续回退并复核磁盘内容。
- 中文 IME 拼音输入组合态与实时保存防抖配合体验。
