//! T2.7 语言栏项（`ITfLangBarItemButton` + `ITfLangBarItem` + `ITfSource`）。
//!
//! - 项 GUID 用系统预定义 `GUID_LBI_INPUTMODE`（`docs/ids.md` §8），样式
//!   `TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU | TF_LBI_STYLE_SHOWNINTRAY`：
//!   左键点击切中/英（与 Ctrl 单按/状态条按钮同一条引擎事件路径），右键弹菜单；
//!   `InitMenu`/`OnMenuSelect` 同时按 `ITfMenu` 协议提供同一份菜单（TSF 菜单样式回退）。
//! - 图标：运行时用 GDI 在 8× 超采样画布绘制 A 方案「中」/「EN」圆角方标（铺满图标的品牌蓝
//!   `#2F347E` 底 + 放大的白色微软雅黑粗体/黑体字），按面积平均缩回 16×16（随 `SM_CXSMICON`）；
//!   `CreateIconIndirect` 生成 HICON 并缓存，
//!   `GetIcon` 返回 `CopyIcon` 副本（调用方负责 `DestroyIcon`）。
//! - 变更通知：语言栏安装 `ITfLangBarItemSink`（`ITfSource::AdviseSink`），中/英切换后调用
//!   `OnUpdate(TF_LBI_ICON | TF_LBI_STATUS | TF_LBI_TOOLTIP)` 让语言栏重取图标/提示。
//! - 菜单：`设置…`（`--page=settings`）、`词库管理…`（`--page=dict`）、`关于`（`--page=about`）、
//!   分隔线、`显示状态栏`（勾选态）；命令由 `CreateProcessW` 启动 `PengPaiSettings.exe`
//!   （`PP_SETTINGS_EXE` 覆盖 → DLL 同目录 → `%ProgramFiles%\PengPaiWubi\`）。

use crate::factory::ObjectGuard;
use crate::text_service::State;
use crate::trace;
use pp_core::InputEvent;
use std::cell::{Cell, RefCell};
use std::ffi::{c_void, OsStr};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use windows::core::{
    implement, Error, Interface, Ref, Result as WinResult, BOOL, BSTR, GUID, PCWSTR, PWSTR,
};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, E_POINTER, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, GetStockObject, RoundRect, SelectObject, SetBkMode, SetTextColor,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_BOLD, HBITMAP, HBRUSH, HFONT, HGDIOBJ,
    NULL_PEN, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::Ole::{
    CONNECT_E_ADVISELIMIT, CONNECT_E_CANNOTCONNECT, CONNECT_E_NOCONNECTION,
};
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::TextServices::{
    ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItemMgr,
    ITfLangBarItemSink, ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl, TfLBIClick,
    TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT, TF_LBI_CLK_RIGHT, TF_LBI_ICON, TF_LBI_STATUS,
    TF_LBI_STATUS_HIDDEN, TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_BTN_MENU, TF_LBI_STYLE_SHOWNINTRAY,
    TF_LBI_TOOLTIP, TF_LBMENUF_CHECKED, TF_LBMENUF_SEPARATOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetForegroundWindow, GetSystemMetrics,
    TrackPopupMenuEx, HICON, MF_CHECKED, MF_SEPARATOR, MF_STRING, SM_CXSMICON, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

/// 菜单命令 ID。
pub(crate) const MENU_SETTINGS: u32 = 1;
pub(crate) const MENU_DICT: u32 = 2;
pub(crate) const MENU_ABOUT: u32 = 3;
pub(crate) const MENU_STATUS_TOGGLE: u32 = 4;

/// 菜单项（语言栏右键弹出菜单与 TSF `ITfMenu` 共用同一份定义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuEntry {
    Item {
        id: u32,
        label: &'static str,
        checked: bool,
    },
    Separator,
}

/// 语言栏/状态条菜单项列表（`status_visible` 决定「显示状态栏」勾选态）。
pub(crate) fn menu_entries(status_visible: bool) -> Vec<MenuEntry> {
    vec![
        MenuEntry::Item {
            id: MENU_SETTINGS,
            label: "设置…",
            checked: false,
        },
        MenuEntry::Item {
            id: MENU_DICT,
            label: "词库管理…",
            checked: false,
        },
        MenuEntry::Item {
            id: MENU_ABOUT,
            label: "关于",
            checked: false,
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            id: MENU_STATUS_TOGGLE,
            label: "显示状态栏",
            checked: status_visible,
        },
    ]
}

/// 执行菜单命令（语言栏 `OnMenuSelect`、右键弹出菜单、状态条右键菜单共用）。
pub(crate) fn run_menu_command(st: &State, id: u32, tag: &str) {
    match id {
        MENU_SETTINGS => {
            launch_settings(st, "--page=settings", tag);
        }
        MENU_DICT => {
            launch_settings(st, "--page=dict", tag);
        }
        MENU_ABOUT => {
            launch_settings(st, "--page=about", tag);
        }
        MENU_STATUS_TOGGLE => {
            trace::trace!("{tag} cmd=statusbar-toggle svc={}", st.svc_id);
            crate::status_bar::toggle_statusbar(st);
        }
        _ => trace::trace!("{tag} unknown cmd={id} svc={}", st.svc_id),
    }
}

/// 解析设置程序路径（可单测的纯函数）：`PP_SETTINGS_EXE` 非空优先 → DLL 同目录/
/// 安装根目录（DLL 位于 `x64`/`x86` 子目录时取父目录，兼容自定义盘符安装）
/// 存在 `PengPaiSettings.exe` → `%ProgramW6432%`/`%ProgramFiles%\PengPaiWubi\PengPaiSettings.exe`
/// 存在 → 回退 DLL 同目录路径（可能不存在，`CreateProcessW` 会失败并记录 trace）。
fn resolve_settings_exe(
    override_exe: Option<&OsStr>,
    module_dir: Option<&Path>,
    program_files: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(v) = override_exe {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    if let Some(dir) = module_dir {
        for cand in [dir.join("PengPaiSettings.exe")]
            .into_iter()
            .chain(dir.parent().map(|p| p.join("PengPaiSettings.exe")))
        {
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    if let Some(pf) = program_files {
        if !pf.is_empty() {
            let p = PathBuf::from(pf)
                .join("PengPaiWubi")
                .join("PengPaiSettings.exe");
            if p.exists() {
                return Some(p);
            }
        }
    }
    module_dir.map(|d| d.join("PengPaiSettings.exe"))
}

/// 当前环境下的设置程序路径。
pub(crate) fn settings_exe_path() -> Option<PathBuf> {
    let ov = crate::test_env_override("PP_SETTINGS_EXE");
    let module_dir = pp_installer::current_module_path()
        .ok()
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let pf = std::env::var_os("ProgramW6432")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("ProgramFiles"));
    resolve_settings_exe(ov.as_deref(), module_dir.as_deref(), pf.as_deref())
}

/// 命令行（`"<exe>" --page=...`）。
fn build_cmdline(exe: &Path, page: &str) -> String {
    format!("\"{}\" {page}", exe.display())
}

/// `CreateProcessW` 启动设置程序（不常驻；关闭即退出）。成功/失败都写 trace。
pub(crate) fn launch_settings(st: &State, page: &'static str, tag: &str) -> bool {
    let Some(exe) = settings_exe_path() else {
        trace::trace!(
            "settings launch tag={tag} svc={} page={page} ok=0 err=no-exe",
            st.svc_id
        );
        return false;
    };
    use std::os::windows::ffi::OsStrExt;
    let mut exe_wide: Vec<u16> = exe.as_os_str().encode_wide().collect();
    exe_wide.push(0);
    let cmd = build_cmdline(&exe, page);
    let mut cmd_wide: Vec<u16> = cmd.encode_utf16().collect();
    cmd_wide.push(0);
    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let res = unsafe {
        CreateProcessW(
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            // CREATE_NO_WINDOW：控制台子系统的程序（当前 pp-settings 占位可执行文件）不弹控制台窗口
            // 抢前台/焦点（实测新控制台窗口会让后续宿主进程的 TIP 激活后立即被反激活）；
            // GUI 子系统程序（正式设置程序）忽略该标志，正常显示自己的窗口。
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    };
    match res {
        Ok(()) => {
            let pid = pi.dwProcessId;
            unsafe {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
            }
            trace::trace!(
                "settings launch tag={tag} svc={} page={page} ok=1 pid={pid}",
                st.svc_id
            );
            true
        }
        Err(e) => {
            trace::trace!(
                "settings launch tag={tag} svc={} page={page} ok=0 err={e}",
                st.svc_id
            );
            false
        }
    }
}

/// 弹出菜单的宿主窗口：焦点上下文视图 `GetWnd` → 前台窗口。
fn menu_owner_window(st: &Rc<State>) -> HWND {
    if let Some(ctx) = crate::candidate::current_context(st) {
        if let Ok(view) = unsafe { ctx.GetActiveView() } {
            if let Ok(wnd) = unsafe { view.GetWnd() } {
                if !wnd.0.is_null() {
                    return wnd;
                }
            }
        }
    }
    unsafe { GetForegroundWindow() }
}

/// 弹出右键菜单（`TrackPopupMenuEx`，`TPM_RETURNCMD | TPM_NONOTIFY`）并分派命令。
/// `owner` 为 `None` 时用焦点上下文窗口/前台窗口；状态条右键传入状态条窗口。
pub(crate) fn show_context_menu(
    st: &Rc<State>,
    x: i32,
    y: i32,
    owner: Option<HWND>,
    tag: &str,
) -> bool {
    let visible = crate::status_bar::status_visible(st);
    let entries = menu_entries(visible);
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        trace::trace!("{tag} popup create-menu failed svc={}", st.svc_id);
        return false;
    };
    for e in &entries {
        let res = match e {
            MenuEntry::Separator => unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) },
            MenuEntry::Item { id, label, checked } => {
                // AppendMenuW 要求 NUL 结尾（先前缺结尾会把堆上后续内存当菜单文本，出现「到翻」等乱码）。
                let mut wide: Vec<u16> = label.encode_utf16().collect();
                wide.push(0);
                let flags = windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS(
                    MF_STRING.0 | if *checked { MF_CHECKED.0 } else { 0 },
                );
                unsafe { AppendMenuW(menu, flags, *id as usize, PCWSTR(wide.as_ptr())) }
            }
        };
        if let Err(e) = res {
            trace::trace!("{tag} popup append failed err={e}");
        }
    }
    let owner = owner
        .filter(|h| !h.0.is_null())
        .unwrap_or_else(|| menu_owner_window(st));
    if owner.0.is_null() {
        unsafe {
            let _ = DestroyMenu(menu);
        }
        trace::trace!("{tag} popup no-owner svc={}", st.svc_id);
        return false;
    }
    trace::trace!(
        "{tag} popup show svc={} pos=({x},{y}) owner=0x{:x} items={}",
        st.svc_id,
        owner.0 as usize,
        entries.len()
    );
    let cmd = unsafe {
        TrackPopupMenuEx(
            menu,
            TPM_RETURNCMD.0 | TPM_NONOTIFY.0 | TPM_RIGHTBUTTON.0,
            x,
            y,
            owner,
            None,
        )
    };
    let cmd = cmd.0 as u32;
    unsafe {
        let _ = DestroyMenu(menu);
    }
    trace::trace!("{tag} popup chosen svc={} cmd={cmd}", st.svc_id);
    if cmd != 0 {
        run_menu_command(st, cmd, tag);
    }
    true
}

// ---------------------------------------------------------------------------
// 中/英图标（运行时 GDI 绘制 + CreateIconIndirect）
// ---------------------------------------------------------------------------

/// 图标边长：系统小图标尺寸（100% 为 16，随 DPI 放大），夹在 16–48。
fn icon_size() -> i32 {
    let s = unsafe { GetSystemMetrics(SM_CXSMICON) };
    s.clamp(16, 48)
}

/// 绘制中/EN HICON（保留 A 方案：品牌蓝 `#2F347E` 圆角方底 + 白色粗体字，仅字形区分；
/// 8× 超采样放大字形与圆角后按面积平均缩回目标尺寸，白字更大更平滑、蓝底保留）。
fn make_mode_icon(chinese: bool) -> Option<HICON> {
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    let n = icon_size();
    let ss = 8i32;
    let s = n * ss;
    // 中文「中」微软雅黑粗体；英文模式改更简洁的「EN」字样（黑体加粗，笔画与「中」接近）。
    let (glyph, face_name, weight, em_ratio) = if chinese {
        ("中", "Microsoft YaHei", FW_BOLD.0 as i32, 0.78f32)
    } else {
        ("EN", "SimHei", FW_BOLD.0 as i32, 0.75f32)
    };
    let make_bmi = |w: i32, h: i32| BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return None;
        }
        // 1) 8× 画布：透明黑底 + 品牌蓝圆角方块（铺满整个图标，不再内缩成小色块）。
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp_hi = match CreateDIBSection(
            Some(dc),
            &make_bmi(s, s),
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) {
            Ok(h) => h,
            Err(_) => {
                let _ = DeleteDC(dc);
                return None;
            }
        };
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbmp_hi.0));
            let _ = DeleteDC(dc);
            return None;
        }
        std::ptr::write_bytes(bits as *mut u8, 0, (s * s * 4) as usize);
        let old_bmp = SelectObject(dc, HGDIOBJ(hbmp_hi.0));
        let brush: HBRUSH = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x007E_342Fu32));
        let old_brush = SelectObject(dc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let radius = ((s as f32) * 0.24).round() as i32;
        let _ = RoundRect(dc, 0, 0, s, s, radius * 2, radius * 2);
        let _ = SelectObject(dc, old_pen);
        let _ = SelectObject(dc, old_brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        // 2) 白色粗体字形居中（放大的字号，填满方标主要区域）。
        let face: Vec<u16> = face_name.encode_utf16().chain(std::iter::once(0)).collect();
        let em = ((s as f32) * em_ratio).round() as i32;
        let font: HFONT = CreateFontW(
            -em,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(face.as_ptr()),
        );
        if font.0.is_null() {
            let _ = SelectObject(dc, old_bmp);
            let _ = DeleteObject(HGDIOBJ(hbmp_hi.0));
            let _ = DeleteDC(dc);
            return None;
        }
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let _ = SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x00FF_FFFF));
        let _ = SetBkMode(dc, TRANSPARENT);
        let mut text: Vec<u16> = glyph.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: s,
            bottom: s,
        };
        let _ = DrawTextW(
            dc,
            &mut text,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        let _ = SelectObject(dc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = SelectObject(dc, old_bmp);
        let raw_hi = std::slice::from_raw_parts(bits as *const u8, (s * s * 4) as usize);
        // 3) 面积平均缩回最终尺寸：圆角外黑色像素透明，其余按预乘覆盖平均。
        let mut fbits: *mut c_void = std::ptr::null_mut();
        let hbmp = match CreateDIBSection(
            Some(dc),
            &make_bmi(n, n),
            DIB_RGB_COLORS,
            &mut fbits,
            None,
            0,
        ) {
            Ok(h) => h,
            Err(_) => {
                let _ = DeleteObject(HGDIOBJ(hbmp_hi.0));
                let _ = DeleteDC(dc);
                return None;
            }
        };
        if fbits.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            let _ = DeleteObject(HGDIOBJ(hbmp_hi.0));
            let _ = DeleteDC(dc);
            return None;
        }
        let _ = DeleteDC(dc);
        let px = std::slice::from_raw_parts_mut(fbits as *mut u8, (n * n * 4) as usize);
        for y in 0..n {
            for x in 0..n {
                let (mut sb, mut sg, mut sr, mut cnt) = (0u32, 0u32, 0u32, 0u32);
                for yy in 0..ss {
                    for xx in 0..ss {
                        let i = (((y * ss + yy) * s + x * ss + xx) * 4) as usize;
                        let (b, g, r) = (raw_hi[i], raw_hi[i + 1], raw_hi[i + 2]);
                        if (r | g | b) != 0 {
                            sr += u32::from(r);
                            sg += u32::from(g);
                            sb += u32::from(b);
                            cnt += 1;
                        }
                    }
                }
                let off = ((y * n + x) * 4) as usize;
                let Some(nz) = std::num::NonZeroU32::new(cnt) else {
                    px[off..off + 4].fill(0);
                    continue;
                };
                let c = nz.get();
                px[off] = ((sb + c / 2) / c) as u8;
                px[off + 1] = ((sg + c / 2) / c) as u8;
                px[off + 2] = ((sr + c / 2) / c) as u8;
                px[off + 3] = ((c * 255 + 32) / 64) as u8;
            }
        }
        let _ = DeleteObject(HGDIOBJ(hbmp_hi.0));
        let mask_bmp = CreateBitmap(n, n, 1, 1, None);
        let info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: hbmp,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        icon
    }
}

// ---------------------------------------------------------------------------
// 共享控制块（状态持有 + 语言栏对象持有）
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Icons {
    zh: Option<HICON>,
    en: Option<HICON>,
}

struct LangBarCtlInner {
    st: Weak<State>,
    chinese: Cell<bool>,
    visible: Cell<bool>,
    sink: RefCell<Option<ITfLangBarItemSink>>,
    cookie: Cell<u32>,
    next_cookie: Cell<u32>,
    icons: RefCell<Icons>,
}

impl Drop for LangBarCtlInner {
    fn drop(&mut self) {
        let icons = self.icons.borrow();
        for h in [icons.zh, icons.en].into_iter().flatten() {
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
    }
}

/// 语言栏项的控制句柄（`State.langbar` 与 COM 对象共享）。
#[derive(Clone)]
pub(crate) struct LangBarCtl(Rc<LangBarCtlInner>);

impl LangBarCtl {
    pub(crate) fn new(st: Weak<State>, chinese: bool) -> Self {
        Self(Rc::new(LangBarCtlInner {
            st,
            chinese: Cell::new(chinese),
            visible: Cell::new(true),
            sink: RefCell::new(None),
            cookie: Cell::new(0),
            next_cookie: Cell::new(0x4C42_0000),
            icons: RefCell::new(Icons::default()),
        }))
    }

    pub(crate) fn chinese(&self) -> bool {
        self.0.chinese.get()
    }

    /// 更新中/英态；变化时通过语言栏 sink `OnUpdate(ICON|STATUS|TOOLTIP)` 通知刷新。
    pub(crate) fn set_chinese(&self, chinese: bool) -> bool {
        if self.0.chinese.replace(chinese) == chinese {
            return false;
        }
        trace::trace!("langbar update chinese={} notify=1", u8::from(chinese));
        self.notify(TF_LBI_ICON | TF_LBI_STATUS | TF_LBI_TOOLTIP);
        true
    }

    fn notify(&self, flags: u32) {
        // 先取 sink 再调用，避免持有 RefCell 借用跨 COM 回调。
        let sink = self.0.sink.borrow().clone();
        if let Some(sink) = sink {
            let _ = unsafe { sink.OnUpdate(flags) };
        }
    }

    /// 取当前模式图标副本（调用方负责 `DestroyIcon`）。
    fn icon(&self, chinese: bool) -> Option<HICON> {
        let mut icons = self.0.icons.borrow_mut();
        let slot = if chinese {
            &mut icons.zh
        } else {
            &mut icons.en
        };
        if slot.is_none() {
            *slot = make_mode_icon(chinese);
        }
        let master = (*slot)?;
        unsafe { windows::Win32::UI::WindowsAndMessaging::CopyIcon(master).ok() }
    }
}

/// 语言栏中/英按钮对象。
#[implement(ITfLangBarItemButton, ITfSource)]
pub(crate) struct LangBarItem {
    ctl: LangBarCtl,
    _guard: ObjectGuard,
}

impl LangBarItem {
    pub(crate) fn new(ctl: LangBarCtl) -> Self {
        Self {
            ctl,
            _guard: ObjectGuard::new(),
        }
    }
}

impl ITfLangBarItem_Impl for LangBarItem_Impl {
    fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> WinResult<()> {
        ffi_catch_com!({
            if pinfo.is_null() {
                return Err(Error::from(E_POINTER));
            }
            let mut info = TF_LANGBARITEMINFO {
                clsidService: crate::guids::CLSID_TEXT_SERVICE,
                guidItem: crate::guids::GUID_LBI_INPUTMODE,
                dwStyle: TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU | TF_LBI_STYLE_SHOWNINTRAY,
                ulSort: 0,
                szDescription: [0u16; 32],
            };
            let desc: Vec<u16> = "鹏派五笔".encode_utf16().take(31).collect();
            info.szDescription[..desc.len()].copy_from_slice(&desc);
            unsafe {
                *pinfo = info;
            }
            Ok(())
        })
    }

    fn GetStatus(&self) -> WinResult<u32> {
        ffi_catch_com!({
            Ok(if self.ctl.0.visible.get() {
                0
            } else {
                TF_LBI_STATUS_HIDDEN
            })
        })
    }

    fn Show(&self, fshow: BOOL) -> WinResult<()> {
        ffi_catch_com!({
            let v = fshow.as_bool();
            if self.ctl.0.visible.replace(v) != v {
                trace::trace!("langbar show visible={}", u8::from(v));
                self.ctl.notify(TF_LBI_STATUS);
            }
            Ok(())
        })
    }

    fn GetTooltipString(&self) -> WinResult<BSTR> {
        ffi_catch_com!({
            let mode = if self.ctl.chinese() {
                "中文"
            } else {
                "英文"
            };
            Ok(BSTR::from(format!(
                "鹏派五笔（当前：{mode}；左键切换中/英，右键菜单）"
            )))
        })
    }
}

impl ITfLangBarItemButton_Impl for LangBarItem_Impl {
    fn OnClick(&self, click: TfLBIClick, pt: &POINT, _prcarea: *const RECT) -> WinResult<()> {
        ffi_catch_com!({
            if click.0 == TF_LBI_CLK_LEFT.0 {
                trace::trace!("langbar click button=left");
                if let Some(st) = self.ctl.0.st.upgrade() {
                    trace::trace!("langbar click left svc={}", st.svc_id);
                    crate::text_service::toggle_input_mode(
                        &st,
                        InputEvent::ToggleChinese,
                        "LangBarClick",
                    );
                }
            } else if click.0 == TF_LBI_CLK_RIGHT.0 {
                trace::trace!("langbar click button=right");
                if let Some(st) = self.ctl.0.st.upgrade() {
                    show_context_menu(&st, pt.x, pt.y, None, "LangBarMenu");
                }
            }
            Ok(())
        })
    }

    fn InitMenu(&self, pmenu: Ref<ITfMenu>) -> WinResult<()> {
        ffi_catch_com!({
            let Some(menu) = pmenu.as_ref() else {
                return Ok(());
            };
            let visible = self
                .ctl
                .0
                .st
                .upgrade()
                .map(|st| crate::status_bar::status_visible(&st))
                .unwrap_or(false);
            let entries = menu_entries(visible);
            for e in &entries {
                match e {
                    MenuEntry::Separator => {
                        let _ = unsafe {
                            menu.AddMenuItem(
                                0,
                                TF_LBMENUF_SEPARATOR,
                                HBITMAP(std::ptr::null_mut()),
                                HBITMAP(std::ptr::null_mut()),
                                &[],
                                std::ptr::null_mut(),
                            )
                        };
                    }
                    MenuEntry::Item { id, label, checked } => {
                        // AddMenuItem 的缓冲区须 NUL 结尾（长度参数不含结尾 NUL），避免 TSF 越界读到堆垃圾。
                        let mut wide: Vec<u16> = label.encode_utf16().collect();
                        wide.push(0);
                        let text = &wide[..wide.len() - 1];
                        let flags = if *checked { TF_LBMENUF_CHECKED } else { 0 };
                        let _ = unsafe {
                            menu.AddMenuItem(
                                *id,
                                flags,
                                HBITMAP(std::ptr::null_mut()),
                                HBITMAP(std::ptr::null_mut()),
                                text,
                                std::ptr::null_mut(),
                            )
                        };
                    }
                }
            }
            trace::trace!("langbar initmenu items={}", entries.len());
            Ok(())
        })
    }

    fn OnMenuSelect(&self, wid: u32) -> WinResult<()> {
        ffi_catch_com!({
            trace::trace!("langbar menuselect cmd={wid}");
            if let Some(st) = self.ctl.0.st.upgrade() {
                run_menu_command(&st, wid, "LangBarMenu");
            }
            Ok(())
        })
    }

    fn GetIcon(&self) -> WinResult<HICON> {
        ffi_catch_com!({
            let chinese = self.ctl.chinese();
            self.ctl
                .icon(chinese)
                .ok_or_else(|| Error::new(E_FAIL, "create langbar icon failed"))
        })
    }

    fn GetText(&self) -> WinResult<BSTR> {
        ffi_catch_com!({ Ok(BSTR::from("鹏派五笔")) })
    }
}

impl ITfSource_Impl for LangBarItem_Impl {
    fn AdviseSink(&self, riid: *const GUID, punk: Ref<windows::core::IUnknown>) -> WinResult<u32> {
        ffi_catch_com!({
            if riid.is_null() || unsafe { *riid } != ITfLangBarItemSink::IID {
                return Err(Error::from(CONNECT_E_CANNOTCONNECT));
            }
            let Some(unk) = punk.as_ref() else {
                return Err(Error::from(E_POINTER));
            };
            if self.ctl.0.sink.borrow().is_some() {
                return Err(Error::from(CONNECT_E_ADVISELIMIT));
            }
            let sink: ITfLangBarItemSink = unk.cast()?;
            let cookie = self.ctl.0.next_cookie.get();
            self.ctl
                .0
                .next_cookie
                .set(cookie.wrapping_add(1).max(0x4C42_0000));
            *self.ctl.0.sink.borrow_mut() = Some(sink);
            self.ctl.0.cookie.set(cookie);
            trace::trace!("langbar sink advised cookie=0x{cookie:x}");
            Ok(cookie)
        })
    }

    fn UnadviseSink(&self, dwcookie: u32) -> WinResult<()> {
        ffi_catch_com!({
            if self.ctl.0.sink.borrow().is_none() || self.ctl.0.cookie.get() != dwcookie {
                return Err(Error::from(CONNECT_E_NOCONNECTION));
            }
            self.ctl.0.sink.borrow_mut().take();
            self.ctl.0.cookie.set(0);
            trace::trace!("langbar sink unadvised");
            Ok(())
        })
    }
}

/// `State` 持有的语言栏项（COM 引用 + 控制块）。
pub(crate) struct LangBarEntry {
    pub(crate) item: ITfLangBarItemButton,
    pub(crate) ctl: LangBarCtl,
}

/// `Activate`/获焦时创建并 `AddItem`（失败只记 trace，不影响输入；首次失败后获焦时静默重试）。
pub(crate) fn create_langbar(st: &State) {
    if st.langbar.borrow().is_some() || !st.is_active() {
        return;
    }
    let Some(tm) = st.thread_mgr_handle() else {
        return;
    };
    let first_attempt = !st.langbar_attempted.replace(true);
    let mgr: ITfLangBarItemMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            if first_attempt {
                trace::trace!("langbar mgr unavailable svc={} err={e:?}", st.svc_id);
            }
            return;
        }
    };
    let ctl = LangBarCtl::new(st.weak(), st.modes().chinese);
    let item: ITfLangBarItemButton = LangBarItem::new(ctl.clone()).into();
    let lang_item: ITfLangBarItem = match item.cast() {
        Ok(i) => i,
        Err(e) => {
            if first_attempt {
                trace::trace!("langbar cast base failed svc={} err={e:?}", st.svc_id);
            }
            return;
        }
    };
    match unsafe { mgr.AddItem(&lang_item) } {
        Ok(()) => {
            trace::trace!(
                "langbar add svc={} ok=1 chinese={}",
                st.svc_id,
                u8::from(ctl.chinese())
            );
            *st.langbar.borrow_mut() = Some(LangBarEntry { item, ctl });
        }
        Err(e) => {
            if first_attempt {
                trace::trace!("langbar add svc={} ok=0 err={e:?}", st.svc_id);
            }
        }
    }
}

/// `Deactivate` 时 `RemoveItem` 并释放项引用（先于线程管理器释放调用）。
pub(crate) fn remove_langbar(st: &State) {
    let entry = st.langbar.borrow_mut().take();
    let Some(entry) = entry else {
        return;
    };
    if let Some(tm) = st.thread_mgr_handle() {
        if let Ok(mgr) = tm.cast::<ITfLangBarItemMgr>() {
            if let Ok(lang_item) = entry.item.cast::<ITfLangBarItem>() {
                match unsafe { mgr.RemoveItem(&lang_item) } {
                    Ok(()) => trace::trace!("langbar remove svc={} ok=1", st.svc_id),
                    Err(e) => {
                        trace::trace!("langbar remove svc={} ok=0 err={e:?}", st.svc_id)
                    }
                }
            }
        }
    }
    // entry（item + ctl）在此释放：若语言栏仍持有引用，对象随后续 Release 释放。
    drop(entry);
}

/// 模式变化后同步语言栏图标/提示（`calc_event` / compartment `OnChange` 调用）。
pub(crate) fn update_langbar(st: &State) {
    let chinese = st.modes().chinese;
    // 先克隆控制块再通知，避免持有 `langbar` 借用跨 COM 回调。
    let ctl = {
        let lb = st.langbar.borrow();
        lb.as_ref().map(|entry| entry.ctl.clone())
    };
    if let Some(ctl) = ctl {
        ctl.set_chinese(chinese);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::core::{OutRef, HSTRING};
    use windows::Win32::Graphics::Gdi::{DeleteObject as GdiDelete, GetDIBits, GetObjectW, BITMAP};
    use windows::Win32::UI::TextServices::ITfLangBarItemSink_Impl;
    use windows::Win32::UI::TextServices::ITfMenu_Impl;
    use windows::Win32::UI::WindowsAndMessaging::GetIconInfo;

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!(
            "pp_tsf_langbar_{}_{}_{}",
            std::process::id(),
            tag,
            n
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn menu_entries_and_ids() {
        let m = menu_entries(false);
        assert_eq!(m.len(), 5);
        assert_eq!(
            m[0],
            MenuEntry::Item {
                id: MENU_SETTINGS,
                label: "设置…",
                checked: false
            }
        );
        assert_eq!(
            m[1],
            MenuEntry::Item {
                id: MENU_DICT,
                label: "词库管理…",
                checked: false
            }
        );
        assert_eq!(
            m[2],
            MenuEntry::Item {
                id: MENU_ABOUT,
                label: "关于",
                checked: false
            }
        );
        assert_eq!(m[3], MenuEntry::Separator);
        assert_eq!(
            m[4],
            MenuEntry::Item {
                id: MENU_STATUS_TOGGLE,
                label: "显示状态栏",
                checked: false
            }
        );
        let m = menu_entries(true);
        assert_eq!(
            m[4],
            MenuEntry::Item {
                id: MENU_STATUS_TOGGLE,
                label: "显示状态栏",
                checked: true
            }
        );
    }

    #[test]
    fn settings_exe_resolution_and_cmdline() {
        let dir = temp_dir("exe");
        let pf = temp_dir("pf");
        // 全部不存在：回退 DLL 同目录。
        let got = resolve_settings_exe(None, Some(&dir), Some(pf.as_os_str())).unwrap();
        assert_eq!(got, dir.join("PengPaiSettings.exe"));
        // ProgramFiles 下存在：优先于回退。
        let pf_exe = pf.join("PengPaiWubi").join("PengPaiSettings.exe");
        std::fs::create_dir_all(pf_exe.parent().unwrap()).unwrap();
        std::fs::write(&pf_exe, b"x").unwrap();
        let got = resolve_settings_exe(None, Some(&dir), Some(pf.as_os_str())).unwrap();
        assert_eq!(got, pf_exe);
        // DLL 同目录存在：优先于 ProgramFiles。
        let dir_exe = dir.join("PengPaiSettings.exe");
        std::fs::write(&dir_exe, b"x").unwrap();
        let got = resolve_settings_exe(None, Some(&dir), Some(pf.as_os_str())).unwrap();
        assert_eq!(got, dir_exe);
        // 安装布局 DLL 位于 <root>\x64：识别父目录 PengPaiSettings.exe（自定义盘符安装）。
        let root = temp_dir("root");
        let sub = root.join("x64");
        std::fs::create_dir_all(&sub).unwrap();
        let root_exe = root.join("PengPaiSettings.exe");
        std::fs::write(&root_exe, b"x").unwrap();
        assert_eq!(
            resolve_settings_exe(None, Some(&sub), Some(OsStr::new(r"Z:\no-such-pf"))).unwrap(),
            root_exe
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&dir_exe);
        // 显式覆盖优先。
        let ov = OsStr::new(r"E:\custom\MySettings.exe");
        let got = resolve_settings_exe(Some(ov), Some(&dir), Some(pf.as_os_str())).unwrap();
        assert_eq!(got, PathBuf::from(r"E:\custom\MySettings.exe"));
        // 空覆盖视为未设置。
        let got = resolve_settings_exe(Some(OsStr::new("")), Some(&dir), None).unwrap();
        assert_eq!(got, dir_exe);
        // 无模块目录：None。
        assert_eq!(resolve_settings_exe(None, None, None), None);
        // 命令行带引号。
        assert_eq!(
            build_cmdline(
                Path::new(r"C:\Program Files\PengPai\PengPaiSettings.exe"),
                "--page=dict"
            ),
            "\"C:\\Program Files\\PengPai\\PengPaiSettings.exe\" --page=dict"
        );
        if dir_exe.exists() {
            std::fs::remove_file(&dir_exe).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&pf);
    }

    /// 读取 HICON 的颜色位图（返回 (宽, 高, RGBA 顶向下)）。
    fn icon_rgba(hicon: HICON) -> (i32, i32, Vec<[u8; 4]>) {
        unsafe {
            let mut info = windows::Win32::UI::WindowsAndMessaging::ICONINFO::default();
            GetIconInfo(hicon, &mut info).expect("GetIconInfo");
            let mut bm = BITMAP::default();
            let got = GetObjectW(
                HGDIOBJ(info.hbmColor.0),
                size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut BITMAP as *mut c_void),
            );
            assert!(got > 0, "GetObjectW(hbmColor)");
            let (w, h) = (bm.bmWidth, bm.bmHeight);
            assert!(w > 0 && h > 0);
            let hdc = CreateCompatibleDC(None);
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let lines = GetDIBits(
                hdc,
                info.hbmColor,
                0,
                h as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            let _ = DeleteDC(hdc);
            let _ = GdiDelete(HGDIOBJ(info.hbmColor.0));
            let _ = GdiDelete(HGDIOBJ(info.hbmMask.0));
            assert_eq!(lines, h, "GetDIBits");
            let px = buf
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| [c[2], c[1], c[0], c[3]]) // BGRX → RGBA
                .collect();
            (w, h, px)
        }
    }

    #[test]
    fn icons_render_matching_colors_and_alpha() {
        for chinese in [true, false] {
            let icon = make_mode_icon(chinese).expect("icon");
            let (w, h, px) = icon_rgba(icon);
            assert_eq!((w, h), (icon_size(), icon_size()));
            let at = |x: i32, y: i32| px[(y * w + x) as usize];
            // A 方案保留品牌蓝圆角方底：四角透明，主体不透明，中/EN 同底色。
            assert_eq!(at(0, 0)[3], 0, "corner alpha 0");
            assert_eq!(at(w - 1, 0)[3], 0);
            // 字形在不同环境下可能回退到其他字体而略微变宽，背景色用整图计数校验，
            // 不绑定到可能被字形覆盖的单个边缘像素。
            let brand_blue = px
                .iter()
                .filter(|p| p[0] == 0x2F && p[1] == 0x34 && p[2] == 0x7E && p[3] == 0xFF)
                .count();
            assert!(
                brand_blue >= 24,
                "brand blue background pixels {brand_blue}"
            );
            let visible = px.iter().filter(|p| p[3] > 64).count();
            let total = (w * h) as usize;
            assert!(
                visible * 2 > total,
                "filled brand square covers most icon: {visible}/{total}"
            );
            // 放大的白色字形像素（不再是小字挤在中间）。
            let white = px
                .iter()
                .filter(|p| p[3] == 255 && p[0] > 200 && p[1] > 200 && p[2] > 200)
                .count();
            assert!(white >= 24, "large white glyph pixels {white}");
            // 深蓝底仍应占一定面积（不是全白/透明）。
            let navy = px
                .iter()
                .filter(|p| p[3] == 255 && p[0] < 110 && p[2] > p[0] + 20)
                .count();
            assert!(navy >= 24, "navy background pixels {navy}");
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        // 两个图标应当不同（中 vs EN）。
        let zh = make_mode_icon(true).unwrap();
        let en = make_mode_icon(false).unwrap();
        let (_, _, pz) = icon_rgba(zh);
        let (_, _, pe) = icon_rgba(en);
        assert_ne!(pz, pe);
        unsafe {
            let _ = DestroyIcon(zh);
            let _ = DestroyIcon(en);
        }
    }

    #[implement(ITfLangBarItemSink)]
    struct MockSink {
        calls: Rc<RefCell<Vec<u32>>>,
    }
    impl ITfLangBarItemSink_Impl for MockSink_Impl {
        fn OnUpdate(&self, dwflags: u32) -> WinResult<()> {
            self.calls.borrow_mut().push(dwflags);
            Ok(())
        }
    }

    #[test]
    fn item_info_text_tooltip_status_and_icon() {
        let _g = crate::factory::TEST_COUNT_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let st = Rc::new(State::new(1));
        let ctl = LangBarCtl::new(Rc::downgrade(&st), true);
        let button: ITfLangBarItemButton = LangBarItem::new(ctl.clone()).into();
        let base: ITfLangBarItem = button.cast().unwrap();
        let source: ITfSource = button.cast().unwrap();

        unsafe {
            let mut info = TF_LANGBARITEMINFO::default();
            base.GetInfo(&mut info).unwrap();
            assert_eq!(info.clsidService, crate::guids::CLSID_TEXT_SERVICE);
            assert_eq!(info.guidItem, crate::guids::GUID_LBI_INPUTMODE);
            assert_eq!(
                info.guidItem,
                windows::Win32::UI::TextServices::GUID_LBI_INPUTMODE,
                "与系统预定义 GUID 一致"
            );
            assert_ne!(info.dwStyle & TF_LBI_STYLE_BTN_BUTTON, 0);
            assert_ne!(info.dwStyle & TF_LBI_STYLE_BTN_MENU, 0);
            assert_ne!(info.dwStyle & TF_LBI_STYLE_SHOWNINTRAY, 0);
            let desc: String = info
                .szDescription
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| char::from_u32(c as u32).unwrap_or('?'))
                .collect();
            assert_eq!(desc, "鹏派五笔");
            assert_eq!(base.GetStatus().unwrap(), 0);
            assert!(base
                .GetTooltipString()
                .unwrap()
                .to_string()
                .contains("中文"));
            assert_eq!(button.GetText().unwrap().to_string(), "鹏派五笔");

            // 隐藏/显示状态位。
            base.Show(false).unwrap();
            assert_ne!(base.GetStatus().unwrap() & TF_LBI_STATUS_HIDDEN, 0);
            base.Show(true).unwrap();
            assert_eq!(base.GetStatus().unwrap(), 0);

            // 图标：GetIcon 返回独立副本（非空且可销毁）。
            let icon = button.GetIcon().unwrap();
            assert!(!icon.0.is_null());
            let _ = DestroyIcon(icon);

            // 切英文后提示与图标变化。
            ctl.set_chinese(false);
            assert!(base
                .GetTooltipString()
                .unwrap()
                .to_string()
                .contains("英文"));
            let en_icon = button.GetIcon().unwrap();
            assert!(!en_icon.0.is_null());
            let _ = DestroyIcon(en_icon);
        }
        let _ = source;
    }

    #[test]
    fn sink_advise_toggle_notifies_and_unadvise() {
        let _g = crate::factory::TEST_COUNT_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let st = Rc::new(State::new(2));
        let ctl = LangBarCtl::new(Rc::downgrade(&st), true);
        let button: ITfLangBarItemButton = LangBarItem::new(ctl.clone()).into();
        let source: ITfSource = button.cast().unwrap();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let sink_obj: ITfLangBarItemSink = MockSink {
            calls: calls.clone(),
        }
        .into();
        let sink_unk: windows::core::IUnknown = sink_obj.cast().unwrap();
        // 错误的 IID 被拒绝。
        let bad = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
        let err = unsafe { source.AdviseSink(&bad, &sink_unk) }.unwrap_err();
        assert_eq!(err.code(), CONNECT_E_CANNOTCONNECT);
        // 正确 IID：安装成功。
        let cookie = unsafe { source.AdviseSink(&ITfLangBarItemSink::IID, &sink_unk) }.unwrap();
        // 重复安装被拒绝。
        let err = unsafe { source.AdviseSink(&ITfLangBarItemSink::IID, &sink_unk) }.unwrap_err();
        assert_eq!(err.code(), CONNECT_E_ADVISELIMIT);
        // 状态不变不通知；变化通知 ICON|STATUS|TOOLTIP。
        assert!(!ctl.set_chinese(true));
        assert!(calls.borrow().is_empty());
        assert!(ctl.set_chinese(false));
        assert_eq!(
            *calls.borrow(),
            vec![TF_LBI_ICON | TF_LBI_STATUS | TF_LBI_TOOLTIP]
        );
        // Show 变化触发 STATUS 通知。
        let base: ITfLangBarItem = button.cast().unwrap();
        unsafe {
            base.Show(false).unwrap();
        }
        assert_eq!(calls.borrow().last().copied(), Some(TF_LBI_STATUS));
        // 错误的 cookie 解绑被拒绝；正确 cookie 成功且不再通知。
        let err = unsafe { source.UnadviseSink(cookie.wrapping_add(1)) }.unwrap_err();
        assert_eq!(err.code(), CONNECT_E_NOCONNECTION);
        unsafe {
            source.UnadviseSink(cookie).unwrap();
        }
        calls.borrow_mut().clear();
        assert!(ctl.set_chinese(true));
        assert!(calls.borrow().is_empty(), "解绑后不再通知");
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct MenuItemRec {
        uid: u32,
        flags: u32,
        text: String,
    }

    #[implement(ITfMenu)]
    struct MockMenu {
        items: Rc<RefCell<Vec<MenuItemRec>>>,
    }

    impl ITfMenu_Impl for MockMenu_Impl {
        fn AddMenuItem(
            &self,
            uid: u32,
            dwflags: u32,
            _hbmp: HBITMAP,
            _hbmpmask: HBITMAP,
            pch: &PCWSTR,
            cch: u32,
            _ppmenu: OutRef<ITfMenu>,
        ) -> WinResult<()> {
            let text = if cch == 0 || pch.is_null() {
                String::new()
            } else {
                let slice = unsafe { std::slice::from_raw_parts(pch.0, cch as usize) };
                String::from_utf16_lossy(slice)
            };
            self.items.borrow_mut().push(MenuItemRec {
                uid,
                flags: dwflags,
                text,
            });
            Ok(())
        }
    }

    #[test]
    fn init_menu_emits_expected_items() {
        let _g = crate::factory::TEST_COUNT_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let st = Rc::new(State::new(3));
        let ctl = LangBarCtl::new(Rc::downgrade(&st), true);
        let button: ITfLangBarItemButton = LangBarItem::new(ctl).into();
        let items = Rc::new(RefCell::new(Vec::new()));
        let menu: ITfMenu = MockMenu {
            items: items.clone(),
        }
        .into();
        unsafe {
            button.InitMenu(&menu).unwrap();
        }
        let got = items.borrow();
        assert_eq!(got.len(), 5, "3 项 + 分隔线 + 状态栏项");
        assert_eq!(
            got[0],
            MenuItemRec {
                uid: MENU_SETTINGS,
                flags: 0,
                text: "设置…".to_string()
            }
        );
        assert_eq!(
            got[1],
            MenuItemRec {
                uid: MENU_DICT,
                flags: 0,
                text: "词库管理…".to_string()
            }
        );
        assert_eq!(
            got[2],
            MenuItemRec {
                uid: MENU_ABOUT,
                flags: 0,
                text: "关于".to_string()
            }
        );
        assert_eq!(got[3].flags, TF_LBMENUF_SEPARATOR);
        assert_eq!(
            got[4],
            MenuItemRec {
                uid: MENU_STATUS_TOGGLE,
                flags: 0, // 状态条默认隐藏 → 未勾选
                text: "显示状态栏".to_string()
            }
        );
        // 未知菜单命令：忽略不 panic（无状态升级依靠 ctl.st 有效；此处只验证不崩溃）。
        unsafe {
            button.OnMenuSelect(999).unwrap();
        }
        // 防止未使用导入告警。
        let _ = HSTRING::new();
    }
}
