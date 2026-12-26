//! 造词面板分层窗口（T3.6）：`PengPaiPhraseWnd` + `UpdateLayeredWindow`。
//!
//! 与候选窗/状态条一致：`WS_POPUP` + `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST |
//! WS_EX_NOACTIVATE`，`WM_MOUSEACTIVATE` 返回 `MA_NOACTIVATE`，不抢宿主焦点、不进任务栏/Alt-Tab。
//! 键盘输入由 `pp-tsf` 按键管线拦截并写入 [`PhrasePanelModel`]；模型/主题/DPI/光标闪烁才重排重绘。
//! 右上角 × 按钮命中后立即隐藏并通过 `take_close_request` 供控制器清理；光标由 530ms 定时器切换。

use crate::layout::{Frame, HitKind};
use crate::phrase::{build_phrase_layout_measured, PhrasePanelModel};
use crate::render::{Backend, Renderer};
use crate::theme::Theme;
use crate::window::{UiError, WindowStats};
use std::cell::Cell;
use std::mem::size_of;
use std::sync::OnceLock;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, GetWindowRect,
    IsWindowVisible, KillTimer, LoadCursorW, RegisterClassExW, SetTimer, SetWindowLongPtrW,
    ShowWindow, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW,
    MA_NOACTIVATE, SW_HIDE, SW_SHOWNA, ULW_ALPHA, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// 造词面板窗口类名。
pub const PHRASE_WINDOW_CLASS: PCWSTR = w!("PengPaiPhraseWnd");
const PHRASE_TIMER_ID: usize = 1;
const CARET_BLINK_MS: u32 = 530;

/// 面板视图快照（BGRA 预乘，顶向下，4 字节/像素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhraseSnapshot {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

fn ensure_class() -> Result<(), u32> {
    static ONCE: OnceLock<Result<(), u32>> = OnceLock::new();
    *ONCE.get_or_init(|| unsafe {
        let hmodule = match GetModuleHandleW(None) {
            Ok(m) => m,
            Err(_) => return Err(GetLastError().0),
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(phrase_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(hmodule.0),
            hIcon: Default::default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PHRASE_WINDOW_CLASS,
            hIconSm: Default::default(),
        };
        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError().0;
            const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
            if err == ERROR_CLASS_ALREADY_EXISTS {
                Ok(())
            } else {
                Err(err)
            }
        } else {
            Ok(())
        }
    })
}

struct PhraseSink {
    inner: Cell<*mut PhraseInner>,
    close_requested: Cell<bool>,
}

fn lparam_client(lparam: LPARAM) -> (i32, i32) {
    let x = i32::from((lparam.0 & 0xFFFF) as u16 as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
    (x, y)
}

unsafe extern "system" fn phrase_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sink_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PhraseSink;
        let sink = (!sink_ptr.is_null()).then(|| &*sink_ptr);
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // 定时切换活动字段末尾光标；仅在窗口可见时重绘一帧（无按键也持续闪烁）。
            WM_TIMER if wparam.0 == PHRASE_TIMER_ID => {
                if let Some(s) = sink {
                    let p = s.inner.get();
                    if !p.is_null() {
                        let inner = &mut *p;
                        if inner.visible && inner.rendered {
                            inner.caret_on = !inner.caret_on;
                            let _ = inner.rebuild(hwnd);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            // 关闭按钮：无激活窗口同样接收鼠标消息；命中 × 后立即隐藏，控制器下次按键/热键轮询清理。
            WM_LBUTTONDOWN => LRESULT(0),
            WM_LBUTTONUP => {
                if let Some(s) = sink {
                    let p = s.inner.get();
                    if !p.is_null() {
                        let (x, y) = lparam_client(lparam);
                        let inner = &*p;
                        let hit_close = inner
                            .frame
                            .as_ref()
                            .is_some_and(|f| f.hit_test(x, y) == Some(HitKind::Close));
                        if hit_close {
                            s.close_requested.set(true);
                            let _ = KillTimer(Some(hwnd), PHRASE_TIMER_ID);
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    })) {
        Ok(v) => v,
        Err(_) => LRESULT(0),
    }
}

struct PhraseInner {
    theme: Theme,
    renderer: Renderer,
    model: Option<PhrasePanelModel>,
    frame: Option<Frame>,
    dpi: u32,
    pos: (i32, i32),
    committed_pos: Option<(i32, i32)>,
    size: (i32, i32),
    visible: bool,
    rendered: bool,
    layered_dirty: bool,
    renders: u64,
    updates: u64,
    caret_on: bool,
}

impl PhraseInner {
    fn rebuild(&mut self, hwnd: HWND) -> Result<(), UiError> {
        let frame = {
            let PhraseInner {
                theme,
                renderer,
                model,
                dpi,
                caret_on,
                ..
            } = self;
            let Some(model) = model.as_ref() else {
                return Ok(());
            };
            build_phrase_layout_measured(model, theme, *dpi, renderer, *caret_on)
        };
        self.renderer.render_frame(&frame);
        self.size = (frame.width, frame.height);
        self.frame = Some(frame);
        self.renders += 1;
        self.rendered = true;
        self.layered_dirty = true;
        if self.visible {
            self.commit(hwnd)?;
        }
        Ok(())
    }

    fn commit(&mut self, hwnd: HWND) -> Result<(), UiError> {
        let hdc = self.renderer.hdc().ok_or(UiError::NoContent)?;
        let pt_dst = POINT {
            x: self.pos.0,
            y: self.pos.1,
        };
        let size = SIZE {
            cx: self.size.0,
            cy: self.size.1,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pt_dst),
                Some(&size),
                Some(hdc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
        }
        self.updates += 1;
        self.layered_dirty = false;
        self.committed_pos = Some(self.pos);
        Ok(())
    }
}

/// 无激活造词面板分层窗口。
pub struct PhraseWindow {
    hwnd: HWND,
    sink: Box<PhraseSink>,
    inner: Box<PhraseInner>,
}

impl PhraseWindow {
    /// 创建隐藏面板窗口（调用线程须为后续显示/提交的同一线程；默认 GDI 后端）。
    pub fn new(theme: Theme) -> Result<Self, UiError> {
        let t = theme.clone();
        Self::with_renderer(theme, Renderer::new_gdi(t))
    }

    /// 创建隐藏窗口（Direct2D + DirectWrite 后端；单测覆盖用）。
    pub fn new_direct2d(theme: Theme) -> Result<Self, UiError> {
        let t = theme.clone();
        Self::with_renderer(theme, Renderer::new(t))
    }

    fn with_renderer(theme: Theme, renderer: Renderer) -> Result<Self, UiError> {
        ensure_class().map_err(UiError::RegisterClass)?;
        let hmodule = unsafe { GetModuleHandleW(None) }.map_err(UiError::Win32)?;
        let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PHRASE_WINDOW_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(HINSTANCE(hmodule.0)),
                None,
            )
        }
        .map_err(UiError::Win32)?;
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let dpi = if dpi == 0 { 96 } else { dpi.clamp(96, 480) };
        let mut inner = Box::new(PhraseInner {
            theme,
            renderer,
            model: None,
            frame: None,
            dpi,
            pos: (0, 0),
            committed_pos: None,
            size: (1, 1),
            visible: false,
            rendered: false,
            layered_dirty: false,
            renders: 0,
            updates: 0,
            caret_on: true,
        });
        let sink = Box::new(PhraseSink {
            inner: Cell::new(&mut *inner as *mut PhraseInner),
            close_requested: Cell::new(false),
        });
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                &*sink as *const PhraseSink as isize as _,
            );
        }
        Ok(Self { hwnd, sink, inner })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn size(&self) -> (i32, i32) {
        self.inner.size
    }

    pub fn position(&self) -> (i32, i32) {
        self.inner.pos
    }

    pub fn dpi(&self) -> u32 {
        self.inner.dpi
    }

    pub fn is_visible(&self) -> bool {
        self.inner.visible && unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn is_rendered(&self) -> bool {
        self.inner.rendered
    }

    /// 右上角 × 是否被点击（控制器轮询后清理面板状态）。
    pub fn take_close_request(&self) -> bool {
        self.sink.close_requested.replace(false)
    }

    pub fn stats(&self) -> WindowStats {
        let r = self.inner.renderer.stats();
        WindowStats {
            renders: self.inner.renders,
            updates: self.inner.updates,
            backend: self.inner.renderer.backend(),
            rebuilds: r.rebuilds,
        }
    }

    /// 最近一帧绘制指令快照（测试/诊断）。
    pub fn frame(&self) -> Option<Frame> {
        self.inner.frame.clone()
    }

    pub fn snapshot(&self) -> Option<PhraseSnapshot> {
        let px = self.inner.renderer.pixels()?;
        let (w, h) = self.inner.renderer.surface_size()?;
        Some(PhraseSnapshot {
            width: w,
            height: h,
            pixels: px.to_vec(),
        })
    }

    /// 更新模型；相同模型返回 `Ok(false)` 不重绘不提交。
    pub fn set_model(&mut self, model: &PhrasePanelModel) -> Result<bool, UiError> {
        if self.inner.rendered && self.inner.model.as_ref() == Some(model) {
            return Ok(false);
        }
        self.inner.model = Some(model.clone());
        self.inner.caret_on = true;
        self.inner.rebuild(self.hwnd)?;
        Ok(true)
    }

    /// 设置 DPI（96–480）；已有内容时立即按新 DPI 重排重绘。
    pub fn set_dpi(&mut self, dpi: u32) -> Result<bool, UiError> {
        let dpi = dpi.clamp(96, 480);
        if dpi == self.inner.dpi {
            return Ok(false);
        }
        self.inner.dpi = dpi;
        if self.inner.rendered {
            self.inner.rebuild(self.hwnd)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 更换主题（字体/配色）：重建渲染器并重排。
    pub fn set_theme(&mut self, theme: Theme) -> Result<bool, UiError> {
        if theme == self.inner.theme {
            return Ok(false);
        }
        self.inner.theme = theme.clone();
        self.inner.renderer = if self.inner.renderer.backend() == Backend::Direct2D {
            Renderer::new(theme)
        } else {
            Renderer::new_gdi(theme)
        };
        if self.inner.rendered {
            self.inner.rebuild(self.hwnd)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 在屏幕坐标 `(x, y)` 显示（物理像素）；需要时提交位图、显示并启动光标闪烁定时器。
    pub fn show_at(&mut self, x: i32, y: i32) -> Result<(), UiError> {
        if !self.inner.rendered {
            return Err(UiError::NoContent);
        }
        self.inner.pos = (x, y);
        if self.inner.layered_dirty || self.inner.committed_pos != Some(self.inner.pos) {
            self.inner.commit(self.hwnd)?;
        }
        if !self.inner.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                let _ = SetTimer(Some(self.hwnd), PHRASE_TIMER_ID, CARET_BLINK_MS, None);
            }
            self.inner.visible = true;
        }
        Ok(())
    }

    /// 隐藏窗口并停止闪烁定时器。
    pub fn hide(&mut self) {
        if self.inner.visible {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), PHRASE_TIMER_ID);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.inner.visible = false;
        }
    }
}

impl Drop for PhraseWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), PHRASE_TIMER_ID);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// 当前绘制后端（诊断/测试）。
pub fn phrase_window_backend(w: &PhraseWindow) -> Backend {
    w.stats().backend
}

/// 窗口屏幕矩形（测试用）。
pub fn phrase_window_rect(w: &PhraseWindow) -> Option<(i32, i32, i32, i32)> {
    let mut rc = RECT::default();
    unsafe { GetWindowRect(w.hwnd, &mut rc).ok()? };
    Some((rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{mouse_activate_result, window_alive, window_styles};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, WS_EX_LAYERED as EX_LAYERED, WS_EX_NOACTIVATE as EX_NOACT,
        WS_EX_TOOLWINDOW as EX_TOOL, WS_EX_TOPMOST as EX_TOP, WS_POPUP as EX_POPUP,
    };

    #[test]
    fn phrase_window_styles_no_activate_and_render() {
        let mut w = PhraseWindow::new_direct2d(Theme::default()).expect("创建造词面板");
        let (style, ex) = window_styles(w.hwnd());
        assert_ne!(style & EX_POPUP.0, 0);
        assert_ne!(ex & EX_LAYERED.0, 0);
        assert_ne!(ex & EX_TOOL.0, 0);
        assert_ne!(ex & EX_TOP.0, 0);
        assert_ne!(ex & EX_NOACT.0, 0);
        assert_eq!(mouse_activate_result(w.hwnd()), MA_NOACTIVATE as isize);
        let m = PhrasePanelModel::default();
        assert!(w.set_model(&m).unwrap());
        assert!(!w.set_model(&m).unwrap());
        assert_eq!(w.size(), (480, 148));
        let frame = w.frame().unwrap();
        assert!(frame.hits.iter().any(|h| h.kind == HitKind::Close));
        assert!(frame
            .rects
            .iter()
            .any(|r| r.color == Theme::default().caret));
        w.show_at(100, 120).unwrap();
        assert!(w.is_visible());
        assert_eq!(w.stats().renders, 1);
        assert_eq!(w.stats().updates, 1);
        let snap = w.snapshot().unwrap();
        assert_eq!((snap.width, snap.height), (480, 148));
        assert_eq!(phrase_window_rect(&w), Some((100, 120, 480, 148)));
        assert_eq!(phrase_window_backend(&w), Backend::Direct2D);
        // 150% DPI 等比：720×222
        assert!(w.set_dpi(144).unwrap());
        assert_eq!(w.size(), (720, 222));
        let m2 = PhrasePanelModel {
            field: crate::phrase::PhraseField::Code,
            word: "你好".to_string(),
            code: "wqvb".to_string(),
            ..PhrasePanelModel::default()
        };
        assert!(w.set_model(&m2).unwrap());
        assert_eq!(w.stats().renders, 3);
        // WM_TIMER 切换光标显隐：一帧有光标色块、下一帧无。
        let caret = Theme::default().caret;
        unsafe {
            SendMessageW(
                w.hwnd(),
                WM_TIMER,
                Some(WPARAM(PHRASE_TIMER_ID)),
                Some(LPARAM(0)),
            );
        }
        assert!(!w.frame().unwrap().rects.iter().any(|r| r.color == caret));
        unsafe {
            SendMessageW(
                w.hwnd(),
                WM_TIMER,
                Some(WPARAM(PHRASE_TIMER_ID)),
                Some(LPARAM(0)),
            );
        }
        assert!(w.frame().unwrap().rects.iter().any(|r| r.color == caret));
        // 点击右上角关闭按钮：立即隐藏并置关闭请求。
        let close = w
            .frame()
            .unwrap()
            .hits
            .iter()
            .find(|h| h.kind == HitKind::Close)
            .copied()
            .unwrap();
        let lp =
            LPARAM(((close.y + close.h / 2) as isize) << 16 | (close.x + close.w / 2) as isize);
        unsafe {
            SendMessageW(w.hwnd(), WM_LBUTTONDOWN, Some(WPARAM(0)), Some(lp));
            SendMessageW(w.hwnd(), WM_LBUTTONUP, Some(WPARAM(0)), Some(lp));
        }
        assert!(w.take_close_request());
        assert!(!w.is_visible());
        w.hide();
        let hwnd = w.hwnd();
        drop(w);
        assert!(!window_alive(hwnd));
    }

    #[test]
    fn caret_timer_blinks_through_message_pump() {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };
        let mut w = PhraseWindow::new(Theme::default()).unwrap();
        w.set_model(&PhrasePanelModel::default()).unwrap();
        w.show_at(100, 120).unwrap();
        let caret = Theme::default().caret;
        assert!(w.frame().unwrap().rects.iter().any(|r| r.color == caret));
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(900);
        let mut off = false;
        let mut msg = MSG::default();
        while std::time::Instant::now() < deadline {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            if !w.frame().unwrap().rects.iter().any(|r| r.color == caret) {
                off = true;
                break;
            }
        }
        assert!(off, "SetTimer(530ms) 应经消息泵切换光标隐藏");
        w.hide();
    }
}
