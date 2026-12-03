# ADR-001：采用 Rust + GPUI Kit 默认后端（`gpui-pre`）

- **状态**：已采纳并完成 S0/S1 编译与 Windows 11 真机窗口验证
- **问题**：桌面端需要低资源占用、一致的排版和亮暗主题表现，且不能演变为重型浏览器容器。
- **决策**：采用 Rust + `gpui-kit = "=0.12.0"` 默认 `gpui-pre 0.3.15` 后端，通过 `gpui_kit` 门面重导出使用全部 GPUI API，并固定工具链为 `rustc 1.100.1-x86_64-pc-windows-msvc`。
- **替代方案**：Electron / Tauri WebView（违背低占用与原生自绘路线）；`gpui-fast`（首轮不启用，待独立性能与兼容性对比后再评估）。
- **影响**：需要 Rust 1.100.1+ 工具链以兼容 `gpui-pre-macros 0.3.15`；Windows IME、高 DPI 与可访问性必须真机逐项验证。
- **回退/重评条件**：若 Windows 真机中文输入、高 DPI 候选窗或长期稳定性出现无法合理修复的阻塞，再记录证据重新评估。
