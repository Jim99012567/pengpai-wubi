//! 鹏派五笔系统托盘图标（`PengPaiTray.exe`，T4.6 品牌/托盘补全）。
//!
//! - 通知区域图标：用户 `logo/` 派生的应用图标（嵌入资源 ID 1，`SM_CXSMICON` 尺寸）；
//!   tooltip「鹏派五笔…」；Explorer 重启后由 `TaskbarCreated` 自动重新添加。
//! - 单击左键打开设置；右键菜单：打开设置 / 词库管理（`--page=dict`）/ 关于（`--page=about`）/ 退出托盘。
//! - 单实例互斥体（`Local\PengPaiWubiTray-…`）；`--exit` 通知已运行实例退出（安装器卸载/重装用）。
//! - 隐藏消息窗口类 `PengPaiTrayWnd`；不抢焦点、无网络/遥测。

#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CopyIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW,
    GetSystemMetrics, LoadIconW, LoadImageW, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenuEx, TranslateMessage, HICON,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, MF_SEPARATOR, MF_STRING, MSG, SM_CXSMICON,
    SM_CYSMICON, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_ENDSESSION, WM_LBUTTONUP, WM_NULL, WM_QUERYENDSESSION,
    WM_RBUTTONUP, WNDCLASSEXW, WS_OVERLAPPED,
};

const TRAY_CLASS: PCWSTR = w!("PengPaiTrayWnd");
const TRAY_TITLE: PCWSTR = w!("鹏派五笔托盘");
const TRAY_UID: u32 = 1;
const WM_TRAY: u32 = WM_APP + 0x51;
const ID_SETTINGS: u32 = 40001;
const ID_DICT: u32 = 40002;
const ID_ABOUT: u32 = 40003;
const ID_EXIT: u32 = 40004;
/// 进程内唯一的托盘图标（随托盘窗口销毁；TaskbarCreated 只复用不重载）。
static TRAY_ICON: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// 打开设置程序对应页（`""` 常规页、`--page=dict`、`--page=about`）；与 tray 同目录。
fn spawn_settings(page: &str) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let settings = dir.join("PengPaiSettings.exe");
    if !settings.is_file() {
        return;
    }
    let mut cmd = std::process::Command::new(settings);
    if !page.is_empty() {
        cmd.arg(page);
    }
    let _ = cmd.spawn();
}

/// 当前进程 exe 目录（供测试断言资源/同目录设置解析）。
#[allow(dead_code)]
fn settings_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("PengPaiSettings.exe"))
}

/// 运行期配置路径：`PP_CONFIG_PATH` 非空优先，否则 `%APPDATA%\PengPaiWubi\config.ini`。
fn config_path_from_env() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PP_CONFIG_PATH") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let appdata = std::env::var_os("APPDATA")?;
    if appdata.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(appdata)
            .join("PengPaiWubi")
            .join("config.ini"),
    )
}

/// 只读解析 `[tray] enabled`（默认 true；缺文件/缺键/非法值保持 true）。
fn parse_tray_enabled(text: &str) -> bool {
    let mut in_tray = false;
    let mut enabled = true;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_tray = line[1..line.len() - 1].trim().eq_ignore_ascii_case("tray");
            continue;
        }
        if !in_tray {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("enabled") {
            continue;
        }
        let v = value
            .split(['#', ';'])
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if matches!(v.as_str(), "false" | "0" | "off" | "no") {
            enabled = false;
        } else if matches!(v.as_str(), "true" | "1" | "on" | "yes") {
            enabled = true;
        }
    }
    enabled
}

fn tray_enabled_from_config() -> bool {
    let Some(path) = config_path_from_env() else {
        return true;
    };
    std::fs::read_to_string(path)
        .map(|t| parse_tray_enabled(&t))
        .unwrap_or(true)
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS as usize, w!("打开设置(&O)"));
        let _ = AppendMenuW(menu, MF_STRING, ID_DICT as usize, w!("词库管理(&D)"));
        let _ = AppendMenuW(menu, MF_STRING, ID_ABOUT as usize, w!("关于鹏派五笔(&A)"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT as usize, w!("退出托盘(&X)"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenuEx(
            menu,
            (TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        // KB135788：TrackPopupMenu 返回后向属主投递 WM_NULL，避免菜单残留在前台。
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    }
}

/// 加载并缓存嵌入图标（资源 ID 1）；缺失时回退系统默认应用图标的自有副本。
fn tray_icon() -> HICON {
    let cached = TRAY_ICON.load(Ordering::Relaxed);
    if !cached.is_null() {
        return HICON(cached);
    }
    unsafe {
        let hinst = GetModuleHandleW(None)
            .map(|h| HINSTANCE(h.0))
            .unwrap_or_default();
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);
        let loaded = LoadImageW(
            Some(hinst),
            // 资源 ID 1（MAKEINTRESOURCE）不是有效内存指针，仅以指针位模式传递。
            PCWSTR(std::ptr::without_provenance(1usize)),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default();
        // LoadImage 与 CopyIcon 返回的都是调用方拥有的句柄，可统一 DestroyIcon；
        // LoadIconW 的共享系统图标不能销毁，故回退时先 CopyIcon。
        let icon = if loaded.0.is_null() {
            LoadIconW(None, IDI_APPLICATION)
                .ok()
                .and_then(|h| CopyIcon(h).ok())
                .unwrap_or_default()
        } else {
            loaded
        };
        if !icon.0.is_null() {
            TRAY_ICON.store(icon.0, Ordering::Relaxed);
        }
        icon
    }
}

fn destroy_tray_icon() {
    let ptr = TRAY_ICON.swap(std::ptr::null_mut(), Ordering::Relaxed);
    if !ptr.is_null() {
        unsafe {
            let _ = DestroyIcon(HICON(ptr));
        }
    }
}

fn add_tray(hwnd: HWND) {
    unsafe {
        let mut tip = [0u16; 128];
        for (dst, src) in tip
            .iter_mut()
            .zip("鹏派五笔（单击打开设置，右键菜单）".encode_utf16())
        {
            *dst = src;
        }
        // 结构字面量一次构造：x86 下 NOTIFYICONDATAW 为 packed(1)，避免字段引用/索引借用。
        let nid = NOTIFYICONDATAW {
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: tray_icon(),
            szTip: tip,
            ..notify_data(hwnd)
        };
        // Explorer 未就绪时 NIM_ADD 可能失败，后续 TaskbarCreated 到达会再次添加。
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray(hwnd: HWND) {
    unsafe {
        let nid = notify_data(hwnd);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn handle_command(hwnd: HWND, id: u32) {
    match id {
        ID_SETTINGS => spawn_settings(""),
        ID_DICT => spawn_settings("--page=dict"),
        ID_ABOUT => spawn_settings("--page=about"),
        ID_EXIT => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        _ => {}
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY {
        match lparam.0 as u32 {
            WM_LBUTTONUP => spawn_settings(""),
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == RegisterWindowMessageW(w!("TaskbarCreated")) {
        add_tray(hwnd);
        return LRESULT(0);
    }
    match msg {
        WM_COMMAND => {
            handle_command(hwnd, (wparam.0 & 0xFFFF) as u32);
            LRESULT(0)
        }
        WM_CLOSE => {
            remove_tray(hwnd);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        // 系统关机/注销与 RestartManager（Inno 覆盖升级）会发送会话结束消息：允许结束并退出，
        // 避免隐藏托盘窗口滞留导致升级中止或关机被阻塞。
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                remove_tray(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_tray(hwnd);
            destroy_tray_icon();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 通知已运行托盘实例退出并等待其隐藏窗口消失（`--exit`）。
fn request_exit() {
    unsafe {
        let Ok(hwnd) = FindWindowW(TRAY_CLASS, PCWSTR::null()) else {
            return;
        };
        if hwnd.0.is_null() {
            return;
        }
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        for _ in 0..100 {
            match FindWindowW(TRAY_CLASS, PCWSTR::null()) {
                Ok(h) if !h.0.is_null() => std::thread::sleep(Duration::from_millis(20)),
                _ => break,
            }
        }
    }
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    if std::env::args().skip(1).any(|a| a == "--exit") {
        request_exit();
        return 0;
    }
    if !tray_enabled_from_config() {
        return 0;
    }
    unsafe {
        let _mutex = match CreateMutexW(
            None,
            false,
            w!("Local\\PengPaiWubiTray-8E1B4F2A-7C3D-4A9E-B6F1-2D5C8E3A9B70"),
        ) {
            Ok(h) => h,
            Err(_) => return 1,
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return 0;
        }
        let hinst = match GetModuleHandleW(None) {
            Ok(h) => HINSTANCE(h.0),
            Err(_) => return 1,
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: Default::default(),
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: tray_icon(),
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: TRAY_CLASS,
            hIconSm: tray_icon(),
        };
        RegisterClassExW(&wc);
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            TRAY_CLASS,
            TRAY_TITLE,
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(_) => {
                destroy_tray_icon();
                return 1;
            }
        };
        add_tray(hwnd);
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        destroy_tray_icon();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_menu_ids_are_distinct_and_in_range() {
        let ids = [ID_SETTINGS, ID_DICT, ID_ABOUT, ID_EXIT];
        for (i, a) in ids.iter().enumerate() {
            assert!(*a >= 1 && *a <= 0xFFFF);
            for b in &ids[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn settings_lives_next_to_tray_exe() {
        let p = settings_path().expect("current_exe dir");
        assert_eq!(
            p.file_name().and_then(|s| s.to_str()),
            Some("PengPaiSettings.exe")
        );
    }

    #[test]
    fn tray_enabled_config_parser_defaults_true_and_honors_false() {
        assert!(parse_tray_enabled(""));
        assert!(parse_tray_enabled("[input]\ndynamic_freq = false\n"));
        assert!(parse_tray_enabled("[tray]\nenabled = true\n"));
        assert!(!parse_tray_enabled("[tray]\nenabled = false\n"));
        assert!(!parse_tray_enabled("[TRAY]\nEnabled = off ; comment\n"));
        assert!(parse_tray_enabled("[tray]\nenabled = bogus\n"));
        assert!(!parse_tray_enabled(
            "[tray]\nenabled = false\n[input]\ntray = true\n"
        ));
    }

    #[test]
    fn tray_icon_is_cached_and_released() {
        let first = tray_icon();
        let second = tray_icon();
        assert!(!first.0.is_null());
        assert_eq!(first.0, second.0);
        destroy_tray_icon();
        assert!(TRAY_ICON.load(Ordering::Relaxed).is_null());
        let third = tray_icon();
        assert!(!third.0.is_null());
        destroy_tray_icon();
    }
}
