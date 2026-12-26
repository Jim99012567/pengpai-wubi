//! T2.7 自测（`--test t27`，store + direct）：语言栏与状态条。
//!
//! 覆盖：
//! - 配置隔离：`PP_CONFIG_PATH` 指向临时文件（初始 `statusbar.show=false`，含注释）；
//! - 状态条：初始隐藏 → `Ctrl+Shift+S` 显示（默认停靠工作区右下角、208×28（LOGO+5按钮）、不抢焦点）→
//!   实屏截取验证边框/背景/正文色与 4 个按钮 → 点击 中/英、全/半、标点、设置 →
//!   拖动移动并在松手后写回 `statusbar.x/y`（保留注释）→ `Ctrl+Shift+S` 隐藏 →
//!   外部改 `config.ini` 后焦点切换触发热重载并回到新坐标；
//! - 语言栏项（`ITfLangBarItemMgr::GetItem(GUID_LBI_INPUTMODE)`）：`GetInfo`/`GetIcon`
//!   （中红/英蓝灰像素与白色字形）/`GetText`/`GetTooltipString`/`InitMenu`（4 项+分隔线）/
//!   `OnClick(LEFT)` 切换 compartment 且直接实例状态条同步 → `OnMenuSelect`（设置/词库/关于
//!   启动 `PengPaiSettings.exe`、显示状态栏切换）；
//! - 反激活清理：`Deactivate` 后状态条窗口销毁、语言栏项移除。

use super::*;
use pp_core::{Config, IniDoc};
use pp_ui::{dpi_for_rect, status_position, work_area_for_rect, STATUS_WINDOW_CLASS};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use windows::core::{implement, OutRef, PCWSTR};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetObjectW, ReleaseDC, SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LSHIFT, VK_RCONTROL};
use windows::Win32::UI::TextServices::{
    ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemMgr, ITfMenu, ITfMenu_Impl,
    GUID_LBI_INPUTMODE, TF_LBI_CLK_LEFT, TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_BTN_MENU,
    TF_LBI_STYLE_SHOWNINTRAY, TF_LBMENUF_SEPARATOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, FindWindowW, GetCursorPos, GetIconInfo, GetWindowRect, HICON, ICONINFO,
    SM_CXSMICON, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

const VK_S: u16 = 0x53;

fn find_status_window() -> Option<HWND> {
    unsafe {
        FindWindowW(STATUS_WINDOW_CLASS, w!(""))
            .ok()
            .filter(|h| !h.0.is_null())
    }
}

/// 枚举桌面上全部状态条窗口（PengPaiStatusWnd）。
fn all_status_windows() -> Vec<HWND> {
    let mut out = Vec::new();
    let mut prev: Option<HWND> = None;
    loop {
        let next = unsafe {
            windows::Win32::UI::WindowsAndMessaging::FindWindowExW(
                None,
                prev,
                STATUS_WINDOW_CLASS,
                w!(""),
            )
        }
        .ok()
        .filter(|h| !h.0.is_null());
        match next {
            Some(h) => {
                out.push(h);
                prev = Some(h);
            }
            None => break,
        }
    }
    out
}

fn visible_status_window() -> Option<HWND> {
    find_status_window().filter(|h| unsafe {
        windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(*h).as_bool()
    })
}

fn window_rect_of(h: HWND) -> Option<RECT> {
    let mut rc = RECT::default();
    unsafe { GetWindowRect(h, &mut rc).ok()? };
    Some(rc)
}

fn lp_xy(x: i32, y: i32) -> isize {
    (((y as usize) & 0xFFFF) << 16 | ((x as usize) & 0xFFFF)) as isize
}

fn click_client(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        SendMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            Some(WPARAM(0)),
            Some(LPARAM(lp_xy(x, y))),
        );
        SendMessageW(
            hwnd,
            WM_LBUTTONUP,
            Some(WPARAM(0)),
            Some(LPARAM(lp_xy(x, y))),
        );
    }
}

fn read_config(path: &Path) -> Option<(Config, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let cfg = Config::from_text(&text);
    Some((cfg, text))
}

/// 外部写入（模拟设置程序/用户手改 `config.ini`）：保留注释与其它键。
fn write_config_external(path: &Path, show: bool, x: Option<i32>, y: Option<i32>) -> bool {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut doc = IniDoc::parse(&text);
    let xs = x.map(|v| v.to_string()).unwrap_or_default();
    let ys = y.map(|v| v.to_string()).unwrap_or_default();
    let ok = doc
        .set("statusbar.show", if show { "true" } else { "false" })
        .is_ok()
        && doc.set("statusbar.x", &xs).is_ok()
        && doc.set("statusbar.y", &ys).is_ok();
    ok && std::fs::write(path, doc.to_text()).is_ok()
}

/// 屏幕截图（RGB 顶向下）。
struct Shot {
    w: i32,
    h: i32,
    px: Vec<[u8; 4]>,
}

impl Shot {
    fn at(&self, x: i32, y: i32) -> [u8; 4] {
        self.px[(y * self.w + x) as usize]
    }

    fn ink_count(&self, x0: i32, x1: i32, rgb: [u8; 3]) -> usize {
        let mut n = 0;
        for y in 1..self.h - 1 {
            for x in x0..x1 {
                let p = self.at(x, y);
                if [p[0], p[1], p[2]] == rgb {
                    n += 1;
                }
            }
        }
        n
    }

    /// 两个同尺寸截图的指定列区间内 RGB 不同像素数。
    fn diff_count(&self, other: &Shot, x0: i32, x1: i32) -> usize {
        let mut n = 0;
        for y in 0..self.h.min(other.h) {
            for x in x0..x1.min(self.w).min(other.w) {
                let a = self.at(x, y);
                let b = other.at(x, y);
                if a[0..3] != b[0..3] {
                    n += 1;
                }
            }
        }
        n
    }
}

/// 可选：`PP_T27_OUT=<dir>` 时把实屏截图存为 32 位顶向下 BMP（仓库外，目视/存档用）。
fn maybe_save_shot(name: &str, shot: &Option<Shot>) {
    let Some(dir) = std::env::var_os("PP_T27_OUT") else {
        return;
    };
    let Some(s) = shot else {
        return;
    };
    let path = std::path::PathBuf::from(dir).join(format!("t27_{name}.bmp"));
    let size = 54 + s.px.len() * 4;
    let mut bmp = Vec::with_capacity(size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(size as u32).to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&s.w.to_le_bytes());
    bmp.extend_from_slice(&(-s.h).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&[0u8; 24]);
    for p in &s.px {
        bmp.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    let _ = std::fs::write(&path, &bmp);
}

fn capture_screen(rc: RECT) -> Option<Shot> {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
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
        let mut bits: *mut std::ffi::c_void = null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return None;
        };
        let old = SelectObject(mem, HGDIOBJ(hbmp.0));
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), rc.left, rc.top, SRCCOPY).is_ok();
        let mut px = Vec::with_capacity((w * h) as usize);
        if ok && !bits.is_null() {
            let slice = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            for c in slice.as_chunks::<4>().0 {
                px.push([c[2], c[1], c[0], c[3]]); // BGRX → RGBX
            }
        }
        let _ = SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if ok && px.len() == (w * h) as usize {
            Some(Shot { w, h, px })
        } else {
            None
        }
    }
}

/// 读取 HICON 颜色位图（宽, 高, RGBA）。
fn icon_rgba(hicon: HICON) -> Option<(i32, i32, Vec<[u8; 4]>)> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(hicon, &mut info).ok()?;
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            HGDIOBJ(info.hbmColor.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut std::ffi::c_void),
        );
        if got <= 0 {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight);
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
            Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        if lines != h {
            return None;
        }
        let px = buf
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| [c[2], c[1], c[0], c[3]])
            .collect();
        Some((w, h, px))
    }
}

#[implement(ITfMenu)]
struct MockMenu {
    items: Rc<RefCell<Vec<(u32, u32, String)>>>,
}

impl ITfMenu_Impl for MockMenu_Impl {
    fn AddMenuItem(
        &self,
        uid: u32,
        dwflags: u32,
        _hbmp: windows::Win32::Graphics::Gdi::HBITMAP,
        _hbmpmask: windows::Win32::Graphics::Gdi::HBITMAP,
        pch: &PCWSTR,
        cch: u32,
        _ppmenu: OutRef<ITfMenu>,
    ) -> windows::core::Result<()> {
        let text = if cch == 0 || pch.is_null() {
            String::new()
        } else {
            let slice = unsafe { std::slice::from_raw_parts(pch.0, cch as usize) };
            String::from_utf16_lossy(slice)
        };
        self.items.borrow_mut().push((uid, dwflags, text));
        Ok(())
    }
}

fn acquire_langbar_item(bar_mgr: &ITfLangBarItemMgr) -> Option<ITfLangBarItem> {
    for attempt in 0..3 {
        if let Ok(item) = unsafe { bar_mgr.GetItem(&GUID_LBI_INPUTMODE) } {
            return Some(item);
        }
        if attempt < 2 {
            let _ = activate_profile(None);
            pump_for(160);
        }
    }
    None
}

/// 反激活本输入法 profile（TSF 随之调用 TIP 的 `Deactivate`，移除语言栏项/销毁状态条）。
pub(crate) fn deactivate_our_profile() -> bool {
    let mgr: ITfInputProcessorProfileMgr = match unsafe {
        CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
    } {
        Ok(m) => m,
        Err(_) => return false,
    };
    unsafe {
        mgr.DeactivateProfile(
            TF_PROFILETYPE_INPUTPROCESSOR,
            LANGID_ZH_CN,
            &CLSID_TEXT_SERVICE,
            &GUID_PROFILE,
            HKL(null_mut()),
            0,
        )
        .is_ok()
    }
}

fn chord_ctrl_shift_s(d: &mut T23Drive<'_>) -> bool {
    let ctrl = VK_LCONTROL.0;
    let shift = VK_LSHIFT.0;
    d.key_down(ctrl, false);
    d.key_down(shift, false);
    let eaten = d.press(VK_S);
    d.key_up(shift);
    d.key_up(ctrl);
    eaten
}

fn focus_cycle(tm: &ITfThreadMgr, dm1: &ITfDocumentMgr) {
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(160);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(200);
}

/// 触发一次「按键时配置节流重载」（右 Ctrl 单按：不切中/英、不改文本，仅让 OnTestKeyDown
/// 走到 `reload_config_if_due`；不依赖焦点事件到达时机）。
pub(crate) fn poke_reload(d: &mut T23Drive<'_>) {
    let _ = d.key_down(VK_RCONTROL.0, false);
    let _ = d.key_up(VK_RCONTROL.0);
}

pub(crate) fn run_t27(h: &T22Host<'_>) -> i32 {
    let T22Host {
        tm,
        tid,
        top,
        dm1,
        ctx1,
        store1,
        tip,
        ks,
    } = *h;
    let mut pass = 0usize;
    let mut fail = 0usize;
    macro_rules! check {
        ($name:expr, $cond:expr, $($arg:tt)*) => {{
            let ok = $cond;
            if ok { pass += 1; } else { fail += 1; }
            println!("t27.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }
    let mgr: ITfCompartmentMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: --test t27 QI ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    let bar_mgr: ITfLangBarItemMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: --test t27 QI ITfLangBarItemMgr: {e}");
            return 2;
        }
    };
    let cfg_path = match std::env::var_os("PP_CONFIG_PATH") {
        Some(p) => std::path::PathBuf::from(p),
        None => {
            println!("ERROR: --test t27 需要 PP_CONFIG_PATH");
            return 2;
        }
    };
    let text = || store_text(store1);
    const OPENCLOSE: GUID = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;
    const CONVERSION: GUID = GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION;
    let probe_rect = RECT {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    };
    let work = work_area_for_rect(probe_rect);
    let dpi = dpi_for_rect(probe_rect);
    println!(
        "t27.info work=({},{})-({},{}) dpi={dpi}",
        work.left, work.top, work.right, work.bottom
    );

    // ---- A) 初始：配置隔离、状态条隐藏 ----
    let initial = read_config(&cfg_path);
    check!(
        "config_initial_state",
        matches!(&initial, Some((c, t)) if !c.statusbar.show && (c.statusbar.x, c.statusbar.y) == (None, None) && t.contains("# T2.7 test config")),
        "path={:?}",
        initial
            .as_ref()
            .map(|(c, _)| (c.statusbar.show, c.statusbar.x, c.statusbar.y))
    );
    check!(
        "statusbar_hidden_initially",
        visible_status_window().is_none(),
        "visible={:?}",
        visible_status_window()
    );

    // ---- B) 宿主前台化 + 焦点绑定（前台窗口线程才稳定收到 OnSetFocus；结束前还原前台）----
    let fg_before_t27 = unsafe { GetForegroundWindow() };
    let fg_ok = ensure_foreground(top, top);
    pump_for(150);
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(140);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(170);
    check!("host_foreground", fg_ok, "ensure_foreground={fg_ok}");
    let mut d = T23Drive::new(ks, ctx1);
    let base_text = text();

    // ---- C) Ctrl+Shift+S 显示状态条 ----
    let eaten_s = chord_ctrl_shift_s(&mut d);
    pump_for(160);
    check!("ctrl_shift_s_consumed", eaten_s, "eaten={eaten_s}");
    let st_win = visible_status_window();
    let Some(sw) = st_win else {
        check!("statusbar_shown_by_hotkey", false, "未找到可见状态条窗口");
        println!("t27.summary pass={pass} fail={fail}");
        println!("RESULT=FAIL");
        return 1;
    };
    check!(
        "statusbar_shown_by_hotkey",
        true,
        "hwnd=0x{:x}",
        sw.0 as usize
    );
    let rc1 = window_rect_of(sw).unwrap_or_default();
    let (w1, h1) = (rc1.right - rc1.left, rc1.bottom - rc1.top);
    println!(
        "t27.info status rect=({},{},{},{}) size={}x{}",
        rc1.left, rc1.right, rc1.top, rc1.bottom, w1, h1
    );
    let exp_pos = status_position(None, None, (w1, h1), work, dpi);
    // 当前状态条：左侧品牌 LOGO + 5 个按钮（中/英、全/半、标点、软键盘、设置）；旧基线为 4 按钮 158×24。
    let exp_w = (208.0 * dpi as f32 / 96.0).round() as i32;
    let exp_h = (28.0 * dpi as f32 / 96.0).round() as i32;
    check!(
        "statusbar_default_bottom_right",
        (rc1.left, rc1.top) == exp_pos
            && w1 == exp_w
            && h1 == exp_h
            && rc1.right == work.right
            && rc1.bottom == work.bottom,
        "rect=({},{},{},{}) exp_pos={exp_pos:?} exp_size=({exp_w}x{exp_h}) work=({},{},{},{})",
        rc1.left,
        rc1.right,
        rc1.top,
        rc1.bottom,
        work.left,
        work.top,
        work.right,
        work.bottom
    );
    let cfg1 = read_config(&cfg_path);
    check!(
        "config_show_persisted",
        matches!(&cfg1, Some((c, t)) if c.statusbar.show && t.contains("# T2.7 test config")),
        "show={:?}",
        cfg1.as_ref().map(|(c, _)| c.statusbar.show)
    );
    let fg_now = unsafe { GetForegroundWindow() };
    check!(
        "no_focus_steal_on_show",
        fg_now != sw,
        "fg=0x{:x} status=0x{:x}",
        fg_now.0 as usize,
        sw.0 as usize
    );

    // ---- D) 实屏像素：边框 #B5C5D2、白底、正文色 #4A5061 分布于 4 个按钮 ----
    let shot = capture_screen(rc1);
    maybe_save_shot("status_zh", &shot);
    let mut pixels_ok = false;
    if let Some(s) = &shot {
        let border = [0xB5u8, 0xC5, 0xD2];
        let white = [0xFFu8, 0xFF, 0xFF];
        let ink = [0x4Au8, 0x50, 0x61];
        let corner = s.at(0, 0);
        let corner_br = s.at(s.w - 1, s.h - 1);
        let bg = s.at(2 * (dpi as i32) / 96 + 1, s.h / 2 - 6);
        let bscale = (dpi as i32 / 96).max(1);
        let q1 = s.w / 4;
        let ink_counts = [
            s.ink_count(0, q1, ink),
            s.ink_count(q1, q1 * 2, ink),
            s.ink_count(q1 * 2, q1 * 3, ink),
            s.ink_count(q1 * 3, s.w, ink),
        ];
        pixels_ok = corner[0..3] == border
            && corner_br[0..3] == border
            && bg[0..3] == white
            && ink_counts.iter().all(|&n| n >= 4);
        println!(
            "t27.info pixels corner=#{:02X}{:02X}{:02X} bg=#{:02X}{:02X}{:02X} ink={:?} bscale={bscale}",
            corner[0], corner[1], corner[2], bg[0], bg[1], bg[2], ink_counts
        );
    }
    check!(
        "statusbar_pixels_border_bg_ink",
        pixels_ok,
        "见 t27.info pixels"
    );

    // ---- E) 点击状态条按钮：中/英、全/半、标点、设置 ----
    let oc0 = comp_get(&mgr, &OPENCLOSE);
    click_client(sw, 43, 12);
    pump_for(100);
    let oc1 = comp_get(&mgr, &OPENCLOSE);
    check!(
        "click_mode_to_english",
        oc0 == Some(1) && oc1 == Some(0),
        "openclose {oc0:?} -> {oc1:?}"
    );
    let shot_en = capture_screen(rc1);
    maybe_save_shot("status_en", &shot_en);
    let mode_diff = match (&shot, &shot_en) {
        (Some(a), Some(b)) => a.diff_count(b, 0, w1 / 4),
        _ => 0,
    };
    check!(
        "pixels_mode_label_changed",
        mode_diff > 0,
        "diff_px={mode_diff}"
    );
    click_client(sw, 43, 12);
    pump_for(100);
    check!(
        "click_mode_back_chinese",
        comp_get(&mgr, &OPENCLOSE) == Some(1),
        "openclose={:?}",
        comp_get(&mgr, &OPENCLOSE)
    );

    // 全/半角
    let conv0 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    click_client(sw, 80, 12);
    pump_for(100);
    let conv1 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    check!(
        "click_fullwidth_sets_fullshape",
        (conv0 & 0x8) == 0 && (conv1 & 0x8) != 0 && (conv1 & 0x401) == 0x401,
        "conversion 0x{conv0:x} -> 0x{conv1:x}"
    );
    click_client(sw, 80, 12);
    pump_for(100);
    let conv2 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    check!(
        "click_fullwidth_clears_fullshape",
        (conv2 & 0x8) == 0 && (conv2 & 0x401) == 0x401,
        "conversion 0x{conv2:x}"
    );

    // 标点
    click_client(sw, 116, 12);
    pump_for(100);
    let conv3 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    let shot_punct = capture_screen(rc1);
    maybe_save_shot("status_punct", &shot_punct);
    let punct_diff = match (&shot, &shot_punct) {
        (Some(a), Some(b)) => a.diff_count(b, w1 / 2, w1 * 3 / 4),
        _ => 0,
    };
    check!(
        "click_punct_clears_symbol",
        (conv2 & 0x400) != 0 && (conv3 & 0x400) == 0 && (conv3 & 0x1) != 0,
        "conversion 0x{conv2:x} -> 0x{conv3:x}"
    );
    check!(
        "pixels_punct_label_changed",
        punct_diff > 0,
        "diff_px={punct_diff}"
    );
    click_client(sw, 116, 12);
    pump_for(100);
    let conv4 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    check!(
        "click_punct_restores_symbol",
        (conv4 & 0x400) != 0,
        "conversion 0x{conv4:x}"
    );

    // 设置按钮：启动 PengPaiSettings.exe（trace 校验）
    click_client(sw, 189, 12);
    pump_for(120);
    check!(
        "click_settings_no_text_change",
        text() == base_text && comp_get(&mgr, &OPENCLOSE) == Some(1),
        "text_changed={}",
        text() != base_text
    );

    // ---- F) 拖动：实时移动，松手保存坐标（保留注释）----
    let mut old_cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut old_cursor);
    }
    let start_screen = (rc1.left + 20, rc1.top + 12);
    unsafe {
        let _ =
            windows::Win32::UI::WindowsAndMessaging::SetCursorPos(start_screen.0, start_screen.1);
    }
    // 等系统输入队列应用光标位置（SetCursorPos 异步生效，立即 GetCursorPos 可能读到旧值）。
    pump_for(40);
    unsafe {
        SendMessageW(
            sw,
            WM_LBUTTONDOWN,
            Some(WPARAM(0)),
            Some(LPARAM(lp_xy(20, 12))),
        );
        let _ = windows::Win32::UI::WindowsAndMessaging::SetCursorPos(
            start_screen.0 - 80,
            start_screen.1 - 60,
        );
    }
    pump_for(50);
    unsafe {
        SendMessageW(sw, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    pump_for(40);
    let rc_mid = window_rect_of(sw).unwrap_or_default();
    check!(
        "drag_moves_window_live",
        (rc_mid.left - (rc1.left - 80)).abs() <= 1 && (rc_mid.top - (rc1.top - 60)).abs() <= 1,
        "mid=({}, {}) want≈({}, {})",
        rc_mid.left,
        rc_mid.top,
        rc1.left - 80,
        rc1.top - 60
    );
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetCursorPos(
            start_screen.0 - 90,
            start_screen.1 - 50,
        );
    }
    pump_for(50);
    unsafe {
        SendMessageW(sw, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
        SendMessageW(sw, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
        let _ = windows::Win32::UI::WindowsAndMessaging::SetCursorPos(old_cursor.x, old_cursor.y);
    }
    pump_for(130);
    let rc_end = window_rect_of(sw).unwrap_or_default();
    let cfg_drag = read_config(&cfg_path);
    let (cfg_x, cfg_y) = match &cfg_drag {
        Some((c, t)) => {
            let txt_ok = t.contains("# T2.7 test config");
            println!(
                "t27.info drag cfg=({:?},{:?}) rect=({},{}) comment={}",
                c.statusbar.x, c.statusbar.y, rc_end.left, rc_end.top, txt_ok
            );
            (c.statusbar.x, c.statusbar.y)
        }
        None => (None, None),
    };
    check!(
        "drag_saved_position",
        cfg_x.is_some()
            && cfg_y.is_some()
            && cfg_drag
                .as_ref()
                .is_some_and(|(_, t)| t.contains("# T2.7 test config")),
        "cfg=({cfg_x:?},{cfg_y:?})"
    );
    if let (Some(cx), Some(cy)) = (cfg_x, cfg_y) {
        let dec = status_position(Some(cx), Some(cy), (w1, h1), work, dpi);
        check!(
            "drag_position_decode_matches",
            (rc_end.left, rc_end.top) == dec,
            "window=({},{}) decoded={dec:?} cfg=({cx},{cy})",
            rc_end.left,
            rc_end.top
        );
    } else {
        check!("drag_position_decode_matches", false, "无坐标");
    }
    check!(
        "drag_is_not_click",
        comp_get(&mgr, &OPENCLOSE) == Some(1) && text() == base_text,
        "openclose={:?} text_changed={}",
        comp_get(&mgr, &OPENCLOSE),
        text() != base_text
    );
    let fg_after_drag = unsafe { GetForegroundWindow() };
    check!(
        "no_focus_steal_after_drag",
        fg_after_drag != sw,
        "fg=0x{:x}",
        fg_after_drag.0 as usize
    );

    // ---- G) Ctrl+Shift+S 隐藏 → 外部改配置 + 焦点切换热重载显示（新坐标）----
    let eaten_hide = chord_ctrl_shift_s(&mut d);
    pump_for(140);
    let cfg_hidden = read_config(&cfg_path);
    check!(
        "ctrl_shift_s_hides",
        eaten_hide
            && visible_status_window().is_none()
            && matches!(&cfg_hidden, Some((c, _)) if !c.statusbar.show),
        "visible={:?} show={:?}",
        visible_status_window(),
        cfg_hidden.as_ref().map(|(c, _)| c.statusbar.show)
    );
    let wrote = write_config_external(&cfg_path, true, Some(10), Some(20));
    check!("external_config_written", wrote, "write={wrote}");
    pump_for(2200);
    // 按键（右 Ctrl 单按）触发 2 秒节流重载（不依赖 OnSetFocus 派发时机）。
    poke_reload(&mut d);
    pump_for(160);
    focus_cycle(tm, dm1);
    let st_reload = visible_status_window();
    let rc_reload = st_reload.and_then(window_rect_of).unwrap_or_default();
    let exp_reload = status_position(Some(10), Some(20), (w1, h1), work, dpi);
    println!(
        "t27.info reload rect=({},{}) exp={exp_reload:?}",
        rc_reload.left, rc_reload.top
    );
    check!(
        "external_config_reload_shows_at_saved_pos",
        st_reload.is_some() && (rc_reload.left, rc_reload.top) == exp_reload,
        "visible={} rect=({},{}) exp={exp_reload:?}",
        st_reload.is_some(),
        rc_reload.left,
        rc_reload.top
    );
    let sw2 = st_reload.unwrap_or(sw);
    let rc2 = window_rect_of(sw2).unwrap_or(rc_reload);
    let shot_cn = capture_screen(rc2);
    maybe_save_shot("status_reload", &shot_cn);

    // ---- H) 语言栏项：GetItem → 信息/图标/文本/菜单/点击 ----
    let item = acquire_langbar_item(&bar_mgr);
    let Some(item) = item else {
        check!("langbar_item_available", false, "GetItem 失败");
        println!("t27.summary pass={pass} fail={fail}");
        println!("RESULT=FAIL");
        return 1;
    };
    let mut info = windows::Win32::UI::TextServices::TF_LANGBARITEMINFO::default();
    let info_ok = unsafe { item.GetInfo(&mut info) }.is_ok();
    let desc: String = info
        .szDescription
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| char::from_u32(c as u32).unwrap_or('?'))
        .collect();
    let want_style = TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU | TF_LBI_STYLE_SHOWNINTRAY;
    check!(
        "langbar_item_info",
        info_ok
            && info.clsidService == CLSID_TEXT_SERVICE
            && info.guidItem == GUID_LBI_INPUTMODE
            && (info.dwStyle & want_style) == want_style
            && desc == "鹏派五笔",
        "ok={info_ok} desc={desc:?} style=0x{:x} guid_match={}",
        info.dwStyle,
        info.guidItem == GUID_LBI_INPUTMODE
    );
    let button: Option<ITfLangBarItemButton> = item.cast().ok();
    let Some(btn) = button else {
        check!(
            "langbar_item_available",
            false,
            "QI ITfLangBarItemButton 失败"
        );
        println!("t27.summary pass={pass} fail={fail}");
        println!("RESULT=FAIL");
        return 1;
    };
    let (text_ok, tooltip_zh) = unsafe {
        (
            btn.GetText().map(|b| b == "鹏派五笔").unwrap_or(false),
            item.GetTooltipString()
                .map(|b| b.to_string())
                .unwrap_or_default(),
        )
    };
    check!(
        "langbar_text_and_tooltip_zh",
        text_ok && tooltip_zh.contains("中文"),
        "text_ok={text_ok} tip={tooltip_zh:?}"
    );
    let icon_zh_ok = unsafe {
        btn.GetIcon().ok().and_then(|h| {
            let info = icon_rgba(h);
            let _ = DestroyIcon(h);
            info
        })
    };
    let zh_icon_red = match &icon_zh_ok {
        Some((w, h, px)) => {
            let at = |x: i32, y: i32| px[(y * w + x) as usize];
            let bg = at(1, h / 2);
            let white = px
                .iter()
                .filter(|p| p[3] == 255 && p[0] > 200 && p[1] > 200 && p[2] > 200)
                .count();
            let want = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(SM_CXSMICON).clamp(16, 48)
            };
            println!(
                "t27.info icon zh size={}x{} bg=#{:02X}{:02X}{:02X} white={white} want={want}",
                w, h, bg[0], bg[1], bg[2]
            );
            // 2026-12-22 语言栏图标已从旧红底/灰底改为品牌蓝 #2F347E 圆角底 + 白色粗体中/EN 字。
            *w == want && *h == want && bg[0..3] == [0x2F, 0x34, 0x7E] && bg[3] == 255 && white >= 8
        }
        None => false,
    };
    check!(
        "langbar_icon_zh_brand_blue",
        zh_icon_red,
        "icon={:?}",
        icon_zh_ok.as_ref().map(|(w, h, _)| (*w, *h))
    );

    // InitMenu（TSF ITfMenu 协议）：3 项 + 分隔线 + 显示状态栏
    let menu_items = Rc::new(RefCell::new(Vec::new()));
    let mock_menu: ITfMenu = MockMenu {
        items: menu_items.clone(),
    }
    .into();
    let init_ok = unsafe { btn.InitMenu(&mock_menu) }.is_ok();
    let items_now = menu_items.borrow();
    let labels: Vec<String> = items_now.iter().map(|(_, _, t)| t.clone()).collect();
    let ids: Vec<u32> = items_now.iter().map(|(id, _, _)| *id).collect();
    let sep_flags = items_now.get(3).map(|(_, f, _)| *f).unwrap_or(0);
    check!(
        "langbar_init_menu_items",
        init_ok
            && items_now.len() == 5
            && ids == vec![1, 2, 3, 0, 4]
            && labels == vec!["设置…", "词库管理…", "关于", "", "显示状态栏"]
            && sep_flags == TF_LBMENUF_SEPARATOR,
        "ok={init_ok} ids={ids:?} labels={labels:?} sep=0x{sep_flags:x}"
    );
    drop(items_now);

    // 左键点击：切到英文；compartment 同步（直连实例 OnChange → 状态条刷新）；图标变蓝灰。
    let before_click = comp_get(&mgr, &OPENCLOSE);
    let click_r = unsafe { btn.OnClick(TF_LBI_CLK_LEFT, POINT { x: 0, y: 0 }, std::ptr::null()) };
    let after_click = comp_get(&mgr, &OPENCLOSE);
    check!(
        "langbar_click_toggles_compartment",
        click_r.is_ok() && before_click == Some(1) && after_click == Some(0),
        "r={click_r:?} openclose {before_click:?} -> {after_click:?}"
    );
    let tip_en = unsafe {
        item.GetTooltipString()
            .map(|b| b.to_string())
            .unwrap_or_default()
    };
    let icon_en = unsafe {
        btn.GetIcon().ok().and_then(|h| {
            let info = icon_rgba(h);
            let _ = DestroyIcon(h);
            info
        })
    };
    let en_icon_slate = match &icon_en {
        Some((w, h, px)) => {
            let bg = px[(h / 2 * w + 1) as usize];
            bg[0..3] == [0x2F, 0x34, 0x7E] && bg[3] == 255
        }
        None => false,
    };
    check!(
        "langbar_icon_en_brand_blue_and_tooltip",
        en_icon_slate && tip_en.contains("英文"),
        "icon_slate={en_icon_slate} tip={tip_en:?}"
    );
    // 状态条（直连实例 svc）同步为英文：截屏按钮 0 区域应有变化。
    pump_for(120);
    let shot_lb_en = capture_screen(rc2);
    let lb_diff = match (&shot_cn, &shot_lb_en) {
        (Some(a), Some(b)) => a.diff_count(b, 0, w1 / 4),
        _ => 0,
    };
    check!(
        "langbar_click_syncs_statusbar",
        lb_diff > 0,
        "diff_px={lb_diff}"
    );
    // 再次左键：切回中文（若项在中途被 TSF 移除则重新获取）。
    let btn2 = match item.cast::<ITfLangBarItemButton>() {
        Ok(b) => {
            if unsafe { b.GetIcon() }.is_ok() {
                b
            } else if let Some(ni) = acquire_langbar_item(&bar_mgr) {
                ni.cast().unwrap_or(b)
            } else {
                b
            }
        }
        Err(_) => btn,
    };
    let click_r2 = unsafe { btn2.OnClick(TF_LBI_CLK_LEFT, POINT { x: 0, y: 0 }, std::ptr::null()) };
    let after_click2 = comp_get(&mgr, &OPENCLOSE);
    check!(
        "langbar_click_back_chinese",
        click_r2.is_ok() && after_click2 == Some(1),
        "r={click_r2:?} openclose={after_click2:?}"
    );
    // 若当前项所属实现在第二次点击时已失活（compartment 未变），不视为错误？——仍要求恢复中文。
    if after_click2 != Some(1) {
        let _ = comp_set(&mgr, tid, &OPENCLOSE, 1);
        pump_for(80);
    }

    // 菜单命令：设置/词库管理/关于（启动设置程序，trace 校验 ok=1）与显示状态栏切换（配置翻转）。
    unsafe {
        let _ = btn2.OnMenuSelect(1);
        let _ = btn2.OnMenuSelect(2);
        let _ = btn2.OnMenuSelect(3);
    }
    pump_for(140);
    let show_before_toggle = read_config(&cfg_path).map(|(c, _)| c.statusbar.show);
    let _ = unsafe { btn2.OnMenuSelect(4) };
    pump_for(140);
    let show_after_toggle = read_config(&cfg_path).map(|(c, _)| c.statusbar.show);
    let _ = unsafe { btn2.OnMenuSelect(4) };
    pump_for(140);
    let show_restored = read_config(&cfg_path).map(|(c, _)| c.statusbar.show);
    check!(
        "langbar_menu_toggles_statusbar_config",
        show_before_toggle.is_some()
            && show_after_toggle == show_before_toggle.map(|v| !v)
            && show_restored == show_before_toggle,
        "show {show_before_toggle:?} -> {show_after_toggle:?} -> {show_restored:?}"
    );
    // 保证进入反激活检查前配置为 show=true、坐标 (10,20)（菜单两次切换应已还原；
    // 若所在实例的配置缓存滞后导致最终为 false，则显式写回）。
    if show_restored != Some(true) {
        write_config_external(&cfg_path, true, Some(10), Some(20));
        poke_reload(&mut d);
        pump_for(140);
    }

    // ---- I) 反激活清理：直连实例窗口销毁；TSF 实例反激活后移除语言栏项并销毁其窗口 ----
    let before_deact = all_status_windows();
    let deact = unsafe { tip.Deactivate() };
    pump_for(160);
    let after_direct = all_status_windows();
    println!(
        "t27.info deactivate direct before={} after={}",
        before_deact.len(),
        after_direct.len()
    );
    check!(
        "deactivate_destroys_direct_statusbar",
        deact.is_ok() && !before_deact.is_empty() && after_direct.len() == before_deact.len() - 1,
        "deact={deact:?} windows {} -> {}",
        before_deact.len(),
        after_direct.len()
    );
    // 还原前台窗口 + 反激活本输入法 profile：TSF 反激活其自动实例，移除语言栏项并销毁状态条窗口。
    if !fg_before_t27.0.is_null() {
        let _ = unsafe { SetForegroundWindow(fg_before_t27) };
        pump_for(180);
    }
    let prof_deact = deactivate_our_profile();
    pump_for(300);
    let after_focus_lost = all_status_windows();
    let visible_final = visible_status_window();
    // 反激活后 `GUID_LBI_INPUTMODE` 可能落回系统预定义的输入模式项；只认「仍是本输入法的项」。
    let item_after_desc = unsafe { bar_mgr.GetItem(&GUID_LBI_INPUTMODE) }
        .ok()
        .map(|it| {
            let mut info = windows::Win32::UI::TextServices::TF_LANGBARITEMINFO::default();
            let _ = unsafe { it.GetInfo(&mut info) };
            let desc: String = info
                .szDescription
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| char::from_u32(c as u32).unwrap_or('?'))
                .collect();
            (info.clsidService == CLSID_TEXT_SERVICE, desc)
        });
    let item_after_ours = matches!(&item_after_desc, Some((true, d)) if d == "鹏派五笔");
    println!(
        "t27.info deactivate focus-lost windows={} visible={} item_after={:?}",
        after_focus_lost.len(),
        visible_final.is_some(),
        item_after_desc
    );
    check!(
        "deactivate_cleanup_tsf_instance",
        prof_deact && after_focus_lost.is_empty() && visible_final.is_none() && !item_after_ours,
        "prof_deact={prof_deact} windows={} visible={} item_after={:?}",
        after_focus_lost.len(),
        visible_final.is_some(),
        item_after_desc
    );
    let cfg_end = read_config(&cfg_path);
    check!(
        "deactivate_keeps_config",
        matches!(&cfg_end, Some((c, t)) if c.statusbar.show && (c.statusbar.x, c.statusbar.y) == (Some(10), Some(20)) && t.contains("# T2.7 test config")),
        "x/y={:?}",
        cfg_end
            .as_ref()
            .map(|(c, _)| (c.statusbar.x, c.statusbar.y, c.statusbar.show))
    );
    // 恢复本输入法为活动 profile（与其它自测/e2e 用例结束时的系统状态一致：
    // 否则后续窗口宿主用例在重新激活 profile 时首键可能未被 TIP 接收）。
    let _ = activate_profile(None);
    pump_for(260);
    // 清理本进程临时配置文件（避免临时目录残留）。
    let _ = std::fs::remove_file(&cfg_path);

    println!("t27.summary pass={pass} fail={fail}");
    println!("RESULT={}", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 {
        0
    } else {
        1
    }
}
