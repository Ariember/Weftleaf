//! Native Windows system tray controller hosted directly inside lightweight `weftleafd`.
//!
//! Design goals:
//! - Zero GPUI / GPU / WebView dependencies: closing `weftleaf.exe` releases 100% of UI & VRAM,
//!   leaving only `weftleafd.exe` resident in the notification area.
//! - Uses `windows-sys` (`Shell_NotifyIconW` + hidden message window + native `TrackPopupMenuEx`)
//!   on a dedicated low-overhead thread (`weftleafd-tray`).
//! - Handles `TaskbarCreated` (Explorer restart recovery), `WM_CLOSE`, and `WM_ENDSESSION`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tracing::{info, warn};
use weftleaf_core::{
    CoreError, DEFAULT_GLOBAL_QUICK_CAPTURE_HOTKEY, ErrorCode, format_keystroke_compact,
    normalize_global_hotkey, parse_keystroke,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    OpenMainWindow,
    OpenQuickCapture,
    QuitAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayHotkeyConfig {
    pub enabled: bool,
    pub keystroke: String,
}

impl Default for TrayHotkeyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            keystroke: DEFAULT_GLOBAL_QUICK_CAPTURE_HOTKEY.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayStatusSnapshot {
    pub desktop_window_open: bool,
    pub active_clients: u32,
}

pub fn format_tray_open_label(desktop_window_open: bool) -> &'static str {
    if desktop_window_open {
        "显示 Weftleaf 主界面"
    } else {
        "打开 Weftleaf 主界面"
    }
}

pub fn format_tray_quick_capture_label(hotkey: Option<&str>) -> String {
    match hotkey
        .and_then(normalize_global_hotkey)
        .map(|k| format_keystroke_compact(&k))
        .filter(|s| !s.is_empty())
    {
        Some(hint) => format!("快速记录闪念…\t{hint}"),
        None => "快速记录闪念…".to_string(),
    }
}

/// Parses a canonical keystroke string (e.g. `"alt-shift-n"`) into Win32 `(modifiers, virtual_key)`
/// suitable for `RegisterHotKey`.
///
/// Modifier bits match Win32 constants: `MOD_ALT=0x0001`, `MOD_CONTROL=0x0002`, `MOD_SHIFT=0x0004`,
/// `MOD_NOREPEAT=0x4000`.
pub fn parse_win32_hotkey(raw: &str) -> Option<(u32, u32)> {
    let canon = normalize_global_hotkey(raw)?;
    let parsed = parse_keystroke(&canon)?;
    let mut mods = 0x4000u32; // MOD_NOREPEAT
    if parsed.alt {
        mods |= 0x0001; // MOD_ALT
    }
    if parsed.ctrl {
        mods |= 0x0002; // MOD_CONTROL
    }
    if parsed.shift {
        mods |= 0x0004; // MOD_SHIFT
    }
    if mods == 0x4000 {
        return None;
    }

    let key = parsed.key.as_str();
    let vk: u32 = if key == "space" {
        0x20
    } else if key.len() == 1 {
        let b = key.as_bytes()[0];
        if b.is_ascii_lowercase() {
            (b - b'a' + b'A') as u32
        } else if b.is_ascii_uppercase() || b.is_ascii_digit() {
            b as u32
        } else {
            return None;
        }
    } else {
        let rest = key.strip_prefix('f')?;
        let num: u32 = rest.parse().ok()?;
        if (1..=12).contains(&num) {
            0x70 + (num - 1) // VK_F1..VK_F12
        } else {
            return None;
        }
    };
    Some((mods, vk))
}

pub fn format_tray_status_label(active_clients: u32) -> String {
    if active_clients > 0 {
        format!("AI 记忆服务运行中（{active_clients} 个活跃连接）")
    } else {
        "AI 记忆服务后台待命中".to_string()
    }
}

pub fn tray_tooltip_text() -> &'static str {
    "Weftleaf · 笺织\nAI 记忆服务后台运行中"
}

pub fn resolve_adjacent_desktop_exe_from(current_exe: &Path) -> Result<PathBuf, CoreError> {
    let dir = current_exe.parent().ok_or_else(|| {
        CoreError::new(
            ErrorCode::Internal,
            "current daemon executable has no parent directory",
        )
    })?;

    let direct = dir.join("weftleaf.exe");
    if direct.is_file() {
        return Ok(direct);
    }

    if let Some(parent_dir) = dir.parent() {
        let parent_candidate = parent_dir.join("weftleaf.exe");
        if parent_candidate.is_file() {
            return Ok(parent_candidate);
        }
    }

    Err(CoreError::new(
        ErrorCode::NotFound,
        format!(
            "adjacent desktop executable not found at {}; build the full workspace first",
            direct.display()
        ),
    ))
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, DispatchMessageW, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWLP_USERDATA,
        GetCursorPos, GetMessageW, GetSystemMetrics, GetWindow, GetWindowLongPtrW,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HICON, IDI_APPLICATION,
        IMAGE_ICON, IsIconic, IsWindowVisible, LR_DEFAULTCOLOR, LoadIconW, LoadImageW, MF_DISABLED,
        MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
        RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SW_RESTORE, SW_SHOW, SetForegroundWindow,
        SetMenuDefaultItem, SetWindowLongPtrW, ShowWindow, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
        WM_DESTROY, WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCDESTROY,
        WM_NULL, WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
    };

    const TRAY_ICON_ID: u32 = 1;
    const HOTKEY_QUICK_CAPTURE_ID: i32 = 1;
    const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 1;
    const WM_APP_TRAY_QUIT: u32 = WM_APP + 2;
    const WM_APP_TRAY_RECONFIGURE_HOTKEY: u32 = WM_APP + 3;

    const CMD_OPEN_MAIN: usize = 1001;
    const CMD_QUICK_CAPTURE: usize = 1004;
    const CMD_STATUS_INFO: usize = 1002;
    const CMD_QUIT_ALL: usize = 1003;

    const OPEN_CLICK_DEBOUNCE: Duration = Duration::from_millis(500);

    fn encode_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn write_tip_buffer(buf: &mut [u16; 128], text: &str) {
        buf.fill(0);
        for (slot, code_unit) in buf.iter_mut().take(127).zip(OsStr::new(text).encode_wide()) {
            *slot = code_unit;
        }
    }

    struct TrayWindowState {
        action_tx: mpsc::UnboundedSender<TrayAction>,
        status_provider: Arc<dyn Fn() -> TrayStatusSnapshot + Send + Sync>,
        hotkey_config: Arc<std::sync::Mutex<TrayHotkeyConfig>>,
        hotkey_registered: bool,
        taskbar_created_msg: u32,
        icon: HICON,
        owns_icon: bool,
        icon_added: bool,
        last_open_click: Option<Instant>,
        last_quick_capture: Option<Instant>,
    }

    impl TrayWindowState {
        fn build_nid(&self, hwnd: HWND) -> NOTIFYICONDATAW {
            let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_ID;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_APP_TRAY_CALLBACK;
            nid.hIcon = self.icon;
            write_tip_buffer(&mut nid.szTip, tray_tooltip_text());
            nid
        }

        fn add_icon(&mut self, hwnd: HWND) {
            let nid = self.build_nid(hwnd);
            // SAFETY: `nid` is properly initialized with `cbSize` and valid `hwnd` / `hIcon`.
            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) } != 0;
            if added {
                self.icon_added = true;
            } else {
                warn!("Shell_NotifyIconW(NIM_ADD) returned false (headless session or shell busy)");
            }
        }

        fn remove_icon(&mut self, hwnd: HWND) {
            if !self.icon_added {
                return;
            }
            let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_ID;
            // SAFETY: Removes the icon previously registered on `hwnd` with `TRAY_ICON_ID`.
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.icon_added = false;
        }

        fn apply_hotkey(&mut self, hwnd: HWND) {
            if self.hotkey_registered {
                unsafe {
                    UnregisterHotKey(hwnd, HOTKEY_QUICK_CAPTURE_ID);
                }
                self.hotkey_registered = false;
            }
            let cfg = self
                .hotkey_config
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            if !cfg.enabled {
                return;
            }
            let Some((mods, vk)) = parse_win32_hotkey(&cfg.keystroke) else {
                warn!(hotkey = %cfg.keystroke, "skipping invalid global quick-capture hotkey");
                return;
            };
            let ok = unsafe { RegisterHotKey(hwnd, HOTKEY_QUICK_CAPTURE_ID, mods, vk) } != 0;
            if ok {
                self.hotkey_registered = true;
                info!(
                    hotkey = %cfg.keystroke,
                    "registered Windows global quick-capture hotkey"
                );
            } else {
                let err = unsafe { GetLastError() };
                warn!(
                    hotkey = %cfg.keystroke,
                    os_error = err,
                    "failed to register Windows global quick-capture hotkey (likely occupied by another app)"
                );
            }
        }

        fn clear_hotkey(&mut self, hwnd: HWND) {
            if self.hotkey_registered {
                unsafe {
                    UnregisterHotKey(hwnd, HOTKEY_QUICK_CAPTURE_ID);
                }
                self.hotkey_registered = false;
            }
        }

        fn trigger_open_debounced(&mut self) {
            let now = Instant::now();
            if let Some(prev) = self.last_open_click
                && now.duration_since(prev) < OPEN_CLICK_DEBOUNCE
            {
                return;
            }
            self.last_open_click = Some(now);
            let _ = self.action_tx.send(TrayAction::OpenMainWindow);
        }

        fn trigger_quick_capture_debounced(&mut self) {
            let now = Instant::now();
            if let Some(prev) = self.last_quick_capture
                && now.duration_since(prev) < OPEN_CLICK_DEBOUNCE
            {
                return;
            }
            self.last_quick_capture = Some(now);
            let _ = self.action_tx.send(TrayAction::OpenQuickCapture);
        }

        fn show_context_menu(&self, hwnd: HWND) {
            // SAFETY: Standard Win32 popup menu creation and synchronous TrackPopupMenuEx lifecycle.
            unsafe {
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return;
                }

                let snap = (self.status_provider)();
                let hk_cfg = self
                    .hotkey_config
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                let open_label = encode_wide_null(format_tray_open_label(snap.desktop_window_open));
                let quick_capture_label = encode_wide_null(&format_tray_quick_capture_label(
                    hk_cfg.enabled.then_some(hk_cfg.keystroke.as_str()),
                ));
                let status_label = encode_wide_null(&format_tray_status_label(snap.active_clients));
                let quit_label = encode_wide_null("退出 Weftleaf");

                AppendMenuW(menu, MF_STRING, CMD_OPEN_MAIN, open_label.as_ptr());
                SetMenuDefaultItem(menu, CMD_OPEN_MAIN as u32, 0);
                AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_QUICK_CAPTURE,
                    quick_capture_label.as_ptr(),
                );
                AppendMenuW(
                    menu,
                    MF_STRING | MF_DISABLED | MF_GRAYED,
                    CMD_STATUS_INFO,
                    status_label.as_ptr(),
                );
                AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
                AppendMenuW(menu, MF_STRING, CMD_QUIT_ALL, quit_label.as_ptr());

                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                SetForegroundWindow(hwnd);
                let chosen = TrackPopupMenuEx(
                    menu,
                    TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                    pt.x,
                    pt.y,
                    hwnd,
                    ptr::null(),
                );
                PostMessageW(hwnd, WM_NULL, 0, 0);
                DestroyMenu(menu);

                match chosen as usize {
                    CMD_OPEN_MAIN => {
                        let _ = self.action_tx.send(TrayAction::OpenMainWindow);
                    }
                    CMD_QUICK_CAPTURE => {
                        let _ = self.action_tx.send(TrayAction::OpenQuickCapture);
                    }
                    CMD_QUIT_ALL => {
                        let _ = self.action_tx.send(TrayAction::QuitAll);
                    }
                    _ => {}
                }
            }
        }
    }

    impl Drop for TrayWindowState {
        fn drop(&mut self) {
            if self.owns_icon && !self.icon.is_null() {
                // SAFETY: `self.icon` was created via `LoadImageW` with `owns_icon = true`.
                unsafe {
                    DestroyIcon(self.icon);
                }
                self.icon = ptr::null_mut();
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayWindowState };

        if msg == WM_APP_TRAY_QUIT {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                state.clear_hotkey(hwnd);
                state.remove_icon(hwnd);
            }
            unsafe {
                DestroyWindow(hwnd);
            }
            return 0;
        }

        if msg == WM_APP_TRAY_RECONFIGURE_HOTKEY {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                state.apply_hotkey(hwnd);
            }
            return 0;
        }

        if msg == WM_HOTKEY && wparam as i32 == HOTKEY_QUICK_CAPTURE_ID {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                state.trigger_quick_capture_debounced();
            }
            return 0;
        }

        if msg == WM_QUERYENDSESSION {
            return 1;
        }

        if msg == WM_CLOSE || (msg == WM_ENDSESSION && wparam != 0) {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                let _ = state.action_tx.send(TrayAction::QuitAll);
            }
            return 0;
        }

        if msg == WM_DESTROY {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                state.clear_hotkey(hwnd);
                state.remove_icon(hwnd);
            }
            unsafe {
                PostQuitMessage(0);
            }
            return 0;
        }

        if msg == WM_NCDESTROY {
            if !state_ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state_ptr));
                }
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
                info!("Windows taskbar recreated; restoring Weftleaf tray icon");
                state.add_icon(hwnd);
                return 0;
            }
            if msg == WM_APP_TRAY_CALLBACK {
                let event = (lparam as u32) & 0xFFFF;
                match event {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        state.trigger_open_debounced();
                        return 0;
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        state.show_context_menu(hwnd);
                        return 0;
                    }
                    _ => {}
                }
            }
        }

        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn load_tray_icon(hinstance: *mut core::ffi::c_void) -> (HICON, bool) {
        unsafe {
            let cx = GetSystemMetrics(SM_CXSMICON).max(16);
            let cy = GetSystemMetrics(SM_CYSMICON).max(16);
            // MAKEINTRESOURCEW(1): ordinal resource ID 1 embedded by build.rs.
            let custom = LoadImageW(
                hinstance,
                ptr::without_provenance::<u16>(1),
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            );
            if !custom.is_null() {
                return (custom as HICON, true);
            }
            let fallback = LoadIconW(ptr::null_mut(), IDI_APPLICATION);
            (fallback, false)
        }
    }

    pub struct TrayHandle {
        hwnd: isize,
        hotkey_config: Arc<std::sync::Mutex<TrayHotkeyConfig>>,
        join_handle: Option<std::thread::JoinHandle<()>>,
    }

    impl TrayHandle {
        pub fn start(
            instance_key: &str,
            action_tx: mpsc::UnboundedSender<TrayAction>,
            status_provider: Arc<dyn Fn() -> TrayStatusSnapshot + Send + Sync>,
            initial_hotkey: TrayHotkeyConfig,
        ) -> Result<Self, String> {
            let class_name = format!("WeftleafDaemonTray_{instance_key}");
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<isize, String>>(1);
            let hotkey_config = Arc::new(std::sync::Mutex::new(initial_hotkey));
            let hotkey_for_thread = Arc::clone(&hotkey_config);

            let join_handle = std::thread::Builder::new()
                .name("weftleafd-tray".to_string())
                .spawn(move || {
                    run_tray_thread(
                        &class_name,
                        action_tx,
                        status_provider,
                        hotkey_for_thread,
                        ready_tx,
                    );
                })
                .map_err(|err| format!("failed to spawn tray thread: {err}"))?;

            match ready_rx.recv() {
                Ok(Ok(hwnd)) => Ok(Self {
                    hwnd,
                    hotkey_config,
                    join_handle: Some(join_handle),
                }),
                Ok(Err(err)) => {
                    let _ = join_handle.join();
                    Err(err)
                }
                Err(_) => {
                    let _ = join_handle.join();
                    Err("tray thread exited before initialization completed".to_string())
                }
            }
        }

        pub fn update_global_hotkey(&self, config: TrayHotkeyConfig) {
            {
                let mut guard = self.hotkey_config.lock().unwrap_or_else(|p| p.into_inner());
                *guard = config;
            }
            if self.hwnd != 0 {
                unsafe {
                    PostMessageW(self.hwnd as HWND, WM_APP_TRAY_RECONFIGURE_HOTKEY, 0, 0);
                }
            }
        }

        pub fn stop(&mut self) {
            if self.hwnd != 0 {
                // SAFETY: `self.hwnd` was created on the tray thread and handles `WM_APP_TRAY_QUIT`.
                unsafe {
                    PostMessageW(self.hwnd as HWND, WM_APP_TRAY_QUIT, 0, 0);
                }
                self.hwnd = 0;
            }
            if let Some(handle) = self.join_handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for TrayHandle {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn run_tray_thread(
        class_name: &str,
        action_tx: mpsc::UnboundedSender<TrayAction>,
        status_provider: Arc<dyn Fn() -> TrayStatusSnapshot + Send + Sync>,
        hotkey_config: Arc<std::sync::Mutex<TrayHotkeyConfig>>,
        ready_tx: std::sync::mpsc::SyncSender<Result<isize, String>>,
    ) {
        let class_wide = encode_wide_null(class_name);
        let window_title = encode_wide_null("Weftleaf Background Service");
        let taskbar_created_name = encode_wide_null("TaskbarCreated");

        unsafe {
            let hinstance = GetModuleHandleW(ptr::null());
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(tray_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: class_wide.as_ptr(),
                hIconSm: ptr::null_mut(),
            };
            // Ignore ERROR_CLASS_ALREADY_EXISTS if tray was previously stopped and restarted.
            let _ = RegisterClassExW(&wc);

            let hwnd = CreateWindowExW(
                0,
                class_wide.as_ptr(),
                window_title.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            );
            if hwnd.is_null() {
                let code = GetLastError();
                let _ = ready_tx.send(Err(format!("CreateWindowExW failed (OS error {code})")));
                return;
            }

            let (icon, owns_icon) = load_tray_icon(hinstance);
            let taskbar_created_msg = RegisterWindowMessageW(taskbar_created_name.as_ptr());

            let state = Box::new(TrayWindowState {
                action_tx,
                status_provider,
                hotkey_config,
                hotkey_registered: false,
                taskbar_created_msg,
                icon,
                owns_icon,
                icon_added: false,
                last_open_click: None,
                last_quick_capture: None,
            });
            let state_ptr = Box::into_raw(state);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

            (*state_ptr).add_icon(hwnd);
            (*state_ptr).apply_hotkey(hwnd);

            let _ = ready_tx.send(Ok(hwnd as isize));

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    struct EnumTarget<'a> {
        pids: &'a [u32],
        found: Vec<(bool, HWND)>,
    }

    unsafe extern "system" fn enum_windows_for_pids(hwnd: HWND, lparam: LPARAM) -> i32 {
        let target = unsafe { &mut *(lparam as *mut EnumTarget<'_>) };
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if pid != 0 && target.pids.contains(&pid) {
            let visible = unsafe { IsWindowVisible(hwnd) } != 0;
            let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
            let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
            let is_tool = (ex_style & WS_EX_TOOLWINDOW) != 0;
            // Exclude invisible/owned/tool windows and Windows 11 IME/UAC input overlay windows
            // (which are visible, unowned, and have empty titles).
            let title_len = unsafe { GetWindowTextLengthW(hwnd) };
            if visible && owner.is_null() && !is_tool && title_len > 0 {
                let mut buf = vec![0u16; (title_len as usize).min(256) + 1];
                let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
                let title = if copied > 0 {
                    String::from_utf16_lossy(&buf[..copied as usize])
                } else {
                    String::new()
                };
                let is_weftleaf_title = title.contains("Weftleaf") || title.contains("笺织");
                target.found.push((is_weftleaf_title, hwnd));
            }
        }
        1
    }

    fn find_top_level_windows_for_pids(pids: &[u32]) -> Vec<HWND> {
        if pids.is_empty() {
            return Vec::new();
        }
        let mut target = EnumTarget {
            pids,
            found: Vec::new(),
        };
        // SAFETY: `target` stays alive for the synchronous `EnumWindows` callback traversal.
        unsafe {
            EnumWindows(
                Some(enum_windows_for_pids),
                (&mut target as *mut EnumTarget<'_>) as LPARAM,
            );
        }
        // Prefer windows explicitly titled Weftleaf / 笺织 first.
        target.found.sort_by_key(|(is_primary, _)| !*is_primary);
        target.found.into_iter().map(|(_, hwnd)| hwnd).collect()
    }

    /// Restores and brings an already-open desktop window for one of `pids` to the foreground.
    /// Returns `true` if a live visible window was found and activated.
    pub fn focus_desktop_windows(pids: &[u32]) -> bool {
        let windows = find_top_level_windows_for_pids(pids);
        let Some(&hwnd) = windows.first() else {
            return false;
        };
        // SAFETY: `hwnd` was just enumerated as a visible top-level window belonging to a tracked desktop PID.
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            SetForegroundWindow(hwnd);
        }
        true
    }

    /// Sends `WM_CLOSE` to visible top-level windows belonging to `pids` so `weftleaf.exe`
    /// executes its normal `on_window_should_close` save-and-exit path.
    pub fn request_close_desktop_windows(pids: &[u32]) -> usize {
        let windows = find_top_level_windows_for_pids(pids);
        for &hwnd in &windows {
            // SAFETY: Asynchronous `WM_CLOSE` allows the desktop window to flush dirty edits safely.
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        windows.len()
    }

    /// Launches the adjacent `weftleaf.exe` pointing at `profile_dir`.
    pub fn launch_desktop_ui(profile_dir: &Path) -> Result<u32, CoreError> {
        launch_desktop_ui_with_args(profile_dir, &[])
    }

    /// Launches the adjacent `weftleaf.exe` pointing at `profile_dir` with optional extra flags.
    pub fn launch_desktop_ui_with_args(
        profile_dir: &Path,
        extra_args: &[&str],
    ) -> Result<u32, CoreError> {
        let current = std::env::current_exe().map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to determine weftleafd executable path: {err}"),
            )
        })?;
        let desktop_exe = resolve_adjacent_desktop_exe_from(&current)?;
        let mut args = vec![
            "--profile-dir".to_string(),
            profile_dir.to_string_lossy().into_owned(),
        ];
        args.extend(extra_args.iter().map(|s| (*s).to_string()));
        let (pid, _broke_away) =
            weftleaf_protocol::win_ipc::spawn_detached_no_inherit(&desktop_exe, &args)?;
        Ok(pid)
    }
}

#[cfg(windows)]
pub use win_impl::{
    TrayHandle, focus_desktop_windows, launch_desktop_ui, launch_desktop_ui_with_args,
    request_close_desktop_windows,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_labels_reflect_live_state() {
        assert_eq!(format_tray_open_label(false), "打开 Weftleaf 主界面");
        assert_eq!(format_tray_open_label(true), "显示 Weftleaf 主界面");
        assert_eq!(
            format_tray_quick_capture_label(Some("alt-shift-n")),
            "快速记录闪念…\tAlt+Shift+N"
        );
        assert_eq!(format_tray_quick_capture_label(None), "快速记录闪念…");
        assert_eq!(format_tray_status_label(0), "AI 记忆服务后台待命中");
        assert_eq!(
            format_tray_status_label(2),
            "AI 记忆服务运行中（2 个活跃连接）"
        );
        assert!(tray_tooltip_text().encode_utf16().count() < 128);
    }

    #[test]
    fn parse_win32_hotkey_maps_modifiers_and_keys() {
        assert_eq!(
            parse_win32_hotkey("alt-shift-n"),
            Some((0x4000 | 0x0001 | 0x0004, b'N' as u32))
        );
        assert_eq!(
            parse_win32_hotkey("ctrl-alt-space"),
            Some((0x4000 | 0x0002 | 0x0001, 0x20))
        );
        assert_eq!(
            parse_win32_hotkey("ctrl-f9"),
            Some((0x4000 | 0x0002, 0x70 + 8))
        );
        assert_eq!(parse_win32_hotkey("n"), None);
    }

    #[test]
    fn resolve_adjacent_desktop_exe_checks_same_dir_and_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let deps = tmp.path().join("deps");
        std::fs::create_dir_all(&deps).unwrap();

        let desktop = tmp.path().join("weftleaf.exe");
        std::fs::write(&desktop, b"stub").unwrap();

        let direct_daemon = tmp.path().join("weftleafd.exe");
        assert_eq!(
            resolve_adjacent_desktop_exe_from(&direct_daemon).unwrap(),
            desktop
        );

        let deps_daemon = deps.join("weftleafd-test.exe");
        assert_eq!(
            resolve_adjacent_desktop_exe_from(&deps_daemon).unwrap(),
            desktop
        );
    }
}
