//! 屏幕软键盘（`PengPaiSettings.exe --keyboard`）：无激活 Win32 弹窗，点击按键用 SendInput
//! 把字符发送到当前前台宿主，不抢输入焦点。适用于普通桌面会话中的密码/登录输入框；
//! Windows 登录/锁屏安全桌面不会加载第三方 TSF，请使用系统自带的辅助功能屏幕键盘。

use std::mem::size_of;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    FrameRect, GetStockObject, InvalidateRect, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_NORMAL, HBRUSH, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, TRANSPARENT, WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetClientRect, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, LoadCursorW, PostQuitMessage, RegisterClassExW,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    IDC_ARROW, MA_NOACTIVATE, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNA, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_PAINT,
    WNDCLASSEXW, WS_CAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_SYSMENU,
};

const CLASS: PCWSTR = w!("PengPaiSoftKeyboardWnd");

#[derive(Clone, Copy)]
enum Action {
    Char(char, Option<char>),
    Shift,
    Caps,
    Back,
    Tab,
    Enter,
    Esc,
    Space,
    Delete,
    Insert,
}

#[derive(Clone)]
struct Key {
    label: String,
    action: Action,
    weight: f32,
}

fn char_key(base: char, shifted: Option<char>, weight: f32) -> Key {
    let label = match shifted {
        Some(s) => format!("{base}{s}"),
        None => base.to_string(),
    };
    Key {
        label,
        action: Action::Char(base, shifted),
        weight,
    }
}
fn special(label: &str, action: Action, weight: f32) -> Key {
    Key {
        label: label.to_string(),
        action,
        weight,
    }
}

fn build_rows() -> Vec<Vec<Key>> {
    let mut rows = Vec::new();
    let mut r1 = Vec::new();
    for (b, s) in [
        ('`', '~'),
        ('1', '!'),
        ('2', '@'),
        ('3', '#'),
        ('4', '$'),
        ('5', '%'),
        ('6', '^'),
        ('7', '&'),
        ('8', '*'),
        ('9', '('),
        ('0', ')'),
        ('-', '_'),
        ('=', '+'),
    ] {
        r1.push(char_key(b, Some(s), 1.0));
    }
    r1.push(special("退格", Action::Back, 2.0));
    rows.push(r1);
    let mut r2 = vec![special("Tab", Action::Tab, 1.5)];
    for b in ['q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p'] {
        r2.push(char_key(b, Some(b.to_ascii_uppercase()), 1.0));
    }
    r2.push(char_key('[', Some('{'), 1.0));
    r2.push(char_key(']', Some('}'), 1.0));
    r2.push(char_key('\u{5c}', Some('|'), 1.0));
    rows.push(r2);
    let mut r3 = vec![special("Caps", Action::Caps, 1.8)];
    for b in ['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l'] {
        r3.push(char_key(b, Some(b.to_ascii_uppercase()), 1.0));
    }
    r3.push(char_key(';', Some(':'), 1.0));
    r3.push(char_key('\u{27}', Some('\u{22}'), 1.0));
    r3.push(special("Enter", Action::Enter, 2.2));
    rows.push(r3);
    let mut r4 = vec![special("Shift", Action::Shift, 2.2)];
    for b in ['z', 'x', 'c', 'v', 'b', 'n', 'm'] {
        r4.push(char_key(b, Some(b.to_ascii_uppercase()), 1.0));
    }
    r4.push(char_key(',', Some('<'), 1.0));
    r4.push(char_key('.', Some('>'), 1.0));
    r4.push(char_key('/', Some('?'), 1.0));
    r4.push(special("Shift", Action::Shift, 2.2));
    rows.push(r4);
    rows.push(vec![
        special("Ins", Action::Insert, 1.2),
        special("Del", Action::Delete, 1.2),
        special("空格", Action::Space, 6.0),
        special("Esc", Action::Esc, 1.2),
    ]);
    rows
}

struct KeyRect {
    action: Action,
    rc: RECT,
}

struct State {
    rows: Vec<Vec<Key>>,
    rects: Vec<KeyRect>,
    shift: bool,
    caps: bool,
}

fn resolved_char(base: char, shifted: Option<char>, shift: bool, caps: bool) -> char {
    if base.is_ascii_alphabetic() {
        if shift ^ caps {
            base.to_ascii_uppercase()
        } else {
            base
        }
    } else if shift {
        shifted.unwrap_or(base)
    } else {
        base
    }
}

fn display_label(key: &Key, shift: bool, caps: bool) -> String {
    if let Action::Char(base, shifted) = key.action {
        if base.is_ascii_alphabetic() {
            return resolved_char(base, shifted, shift, caps).to_string();
        }
    }
    key.label.clone()
}
impl State {
    fn new() -> Self {
        Self {
            rows: build_rows(),
            rects: Vec::new(),
            shift: false,
            caps: false,
        }
    }
    fn apply(&mut self, action: Action) {
        match action {
            Action::Char(base, shifted) => {
                send_unicode(resolved_char(base, shifted, self.shift, self.caps));
                self.shift = false;
            }
            Action::Shift => self.shift = !self.shift,
            Action::Caps => self.caps = !self.caps,
            Action::Back => send_vk(0x08),
            Action::Tab => send_vk(0x09),
            Action::Enter => send_vk(0x0D),
            Action::Esc => send_vk(0x1B),
            Action::Space => {
                send_unicode(' ');
                self.shift = false;
            }
            Action::Delete => send_vk(0x2E),
            Action::Insert => send_vk(0x2D),
        }
    }
}

fn colorref(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}
fn fill_color(hdc: windows::Win32::Graphics::Gdi::HDC, rc: &RECT, color: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(color);
        let _ = FillRect(hdc, rc, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}
fn frame_color(hdc: windows::Win32::Graphics::Gdi::HDC, rc: &RECT, color: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(color);
        let _ = FrameRect(hdc, rc, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

fn send_vk(vk: u16) {
    for up in [false, true] {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            SendInput(&[input], size_of::<INPUT>() as i32);
        }
    }
}
fn send_unicode(ch: char) {
    let mut buf = [0u16; 2];
    for u in ch.encode_utf16(&mut buf) {
        for up in [false, true] {
            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: *u,
                        dwFlags: if up {
                            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                        } else {
                            KEYEVENTF_UNICODE
                        },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            unsafe {
                SendInput(&[input], size_of::<INPUT>() as i32);
            }
        }
    }
}

unsafe fn paint(hwnd: HWND, st: &mut State) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let white = HBRUSH(GetStockObject(WHITE_BRUSH).0);
    let _ = FillRect(hdc, &rc, white);
    let s = (rc.bottom as f32 / 260.0).max(0.5);
    let margin = (10.0 * s).round() as i32;
    let gap = (6.0 * s).round() as i32;
    let row_h = ((rc.bottom - 2 * margin - 4 * gap).max(1) as f32 / 5.0).round() as i32;
    let font_h = ((row_h as f32) * 0.40).max(11.0) as i32;
    let face: Vec<u16> = "Microsoft YaHei UI"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let font: HFONT = CreateFontW(
        -font_h,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
        PCWSTR(face.as_ptr()),
    );
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, colorref(40, 48, 64));
    st.rects.clear();
    for (ri, row) in st.rows.iter().enumerate() {
        let y = margin + ri as i32 * (row_h + gap);
        let total: f32 = row.iter().map(|k| k.weight).sum();
        let avail = (rc.right - 2 * margin).max(1) as f32;
        let mut acc = 0.0f32;
        let mut x = margin;
        for key in row {
            acc += key.weight;
            let x2 = margin + (avail * acc / total).round() as i32;
            let kr = RECT {
                left: x,
                top: y,
                right: x2,
                bottom: y + row_h,
            };
            let active = (matches!(key.action, Action::Shift) && st.shift)
                || (matches!(key.action, Action::Caps) && st.caps);
            fill_color(
                hdc,
                &kr,
                if active {
                    colorref(205, 222, 255)
                } else {
                    colorref(246, 248, 251)
                },
            );
            frame_color(hdc, &kr, colorref(174, 184, 199));
            let label = display_label(key, st.shift, st.caps);
            let mut units: Vec<u16> = label.encode_utf16().collect();
            let mut tr = kr;
            let fmt = windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
            );
            let _ = DrawTextW(hdc, &mut units, &mut tr, fmt);
            st.rects.push(KeyRect {
                action: key.action,
                rc: kr,
            });
            x = x2;
        }
    }
    let _ = SelectObject(hdc, old);
    let _ = DeleteObject(HGDIOBJ(font.0));
    let _ = EndPaint(hwnd, &ps);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_CREATE => {
            let state = Box::new(State::new());
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize as _);
            LRESULT(0)
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_PAINT => {
            if !ptr.is_null() {
                paint(hwnd, &mut *ptr);
            } else {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let white = HBRUSH(GetStockObject(WHITE_BRUSH).0);
                let _ = FillRect(hdc, &rc, white);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let x = i32::from((lparam.0 & 0xFFFF) as u16 as i16);
                let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
                let st = &mut *ptr;
                if let Some(action) = st
                    .rects
                    .iter()
                    .find(|k| x >= k.rc.left && x < k.rc.right && y >= k.rc.top && y < k.rc.bottom)
                    .map(|k| k.action)
                {
                    st.apply(action);
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 启动软键盘并进入消息循环。
pub fn run() -> i32 {
    unsafe {
        let hinst = match GetModuleHandleW(None) {
            Ok(h) => HINSTANCE(h.0),
            Err(_) => return 1,
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        if let Ok(existing) = FindWindowW(CLASS, PCWSTR::null()) {
            if !existing.0.is_null() {
                let _ = ShowWindow(existing, SW_SHOWNA);
                return 0;
            }
        }
        let scale = (GetDpiForSystem().max(96) as f32) / 96.0;
        let w = (700.0 * scale) as i32;
        let h = (300.0 * scale) as i32;
        let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 2;
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0),
            CLASS,
            w!("鹏派软键盘"),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0),
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return 1,
        };
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rows_and_labels_cover_password_keys() {
        let r = build_rows();
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].len(), 14);
        assert_eq!(r[1].len(), 14);
        assert_eq!(r[2].len(), 13);
        assert_eq!(r[3].len(), 12);
        assert_eq!(r[4].len(), 4);
        assert!(r.iter().flatten().any(|k| k.label == "退格"));
        let a = r[2]
            .iter()
            .find(|k| matches!(k.action, Action::Char('a', _)))
            .unwrap();
        assert_eq!(display_label(a, false, false), "a");
        assert_eq!(display_label(a, true, false), "A");
        assert_eq!(display_label(a, false, true), "A");
        assert_eq!(display_label(a, true, true), "a");
        assert_eq!(resolved_char('1', Some('!'), false, true), '1');
        assert_eq!(resolved_char('1', Some('!'), true, false), '!');
    }
}
