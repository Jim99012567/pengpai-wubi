//! 状态条分层窗口（T2.7）：`PengPaiStatusWnd` + `UpdateLayeredWindow`。
//!
//! - 窗口样式与候选窗一致：`WS_POPUP` + `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST |
//!   WS_EX_NOACTIVATE`，`WM_MOUSEACTIVATE` 返回 `MA_NOACTIVATE`，不抢焦点、不进任务栏/Alt-Tab。
//! - 品牌 LOGO + 5 个按钮（中/英、全/半、标点、软键盘、设置）由 [`crate::status`] 排版；鼠标左键抬起命中按钮 →
//!   [`StatusEvent::Click`]；按住拖动（位移 > 3px）→ 拖动中发 [`StatusEvent::DragTo`]（调用方
//!   移动窗口），松开发 [`StatusEvent::DragEnd`]；右键抬起 → [`StatusEvent::ContextMenu`]（屏幕坐标）。
//! - `set_model` 只在模型/主题/DPI 变化时重排重绘；相同模型返回 `Ok(false)`（变化才画）。
//! - `WM_DPICHANGED`/`WM_DISPLAYCHANGE` 由 `pump_pending` 在调用方下次刷新时应用（重排 + 夹到
//!   工作区 + 产出事件）。

use crate::layout::Frame;
use crate::render::{Backend, Renderer};
use crate::status::{build_status_layout, StatusButton, StatusHit, StatusModel};
use crate::theme::Theme;
use crate::window::{UiError, WindowStats};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::OnceLock;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    IsWindowVisible, LoadCursorW, RegisterClassExW, SetWindowLongPtrW, ShowWindow,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, MA_NOACTIVATE, SW_HIDE,
    SW_SHOWNA, ULW_ALPHA, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// 状态条窗口类名（开发文档 §7.2）。
pub const STATUS_WINDOW_CLASS: PCWSTR = w!("PengPaiStatusWnd");

/// 视图快照（BGRA 预乘，顶向下，4 字节/像素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSnapshot {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

/// 状态条交互/环境事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusEvent {
    /// 左键点击某个按钮（在按钮内按下并松开，且未拖动）。
    Click(StatusButton),
    /// 拖动中：窗口应移动到屏幕左上角 `(x, y)`（物理像素）。
    DragTo(i32, i32),
    /// 拖动结束：最终屏幕左上角（物理像素）。
    DragEnd { left: i32, top: i32 },
    /// 右键菜单请求（屏幕坐标，物理像素）。
    ContextMenu(i32, i32),
    /// 窗口 DPI 已变化并已按新 DPI 重排重绘。
    DpiChanged(u32),
    /// 显示器配置变化：调用方应重新夹取位置。
    DisplayChanged,
}

/// 状态条事件处理器（窗口过程内同步调用；未设置时事件入队由 `poll_event` 取出）。
pub type StatusEventHandler = Rc<dyn Fn(StatusEvent)>;

/// 拖动起点快照。
#[derive(Debug, Clone, Copy)]
struct PressState {
    start_cursor: (i32, i32),
    start_left: i32,
    start_top: i32,
    last_left: i32,
    last_top: i32,
    moved: bool,
    button: Option<StatusButton>,
}

struct StatusSink {
    hits: RefCell<Vec<StatusHit>>,
    handler: RefCell<Option<StatusEventHandler>>,
    queue: RefCell<VecDeque<StatusEvent>>,
    pending_dpi: Cell<Option<(u32, RECT)>>,
    display_changed: Cell<bool>,
    press: Cell<Option<PressState>>,
}

impl StatusSink {
    fn new() -> Self {
        Self {
            hits: RefCell::new(Vec::new()),
            handler: RefCell::new(None),
            queue: RefCell::new(VecDeque::new()),
            pending_dpi: Cell::new(None),
            display_changed: Cell::new(false),
            press: Cell::new(None),
        }
    }

    fn dispatch(&self, ev: StatusEvent) {
        let handler = self.handler.borrow().clone();
        match handler {
            Some(h) => h(ev),
            None => self.queue.borrow_mut().push_back(ev),
        }
    }

    /// 客户区坐标处的按钮。
    fn hit(&self, x: i32, y: i32) -> Option<StatusButton> {
        self.hits
            .borrow()
            .iter()
            .find(|h| h.contains(x, y))
            .map(|h| h.button)
    }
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
            lpfnWndProc: Some(status_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(hmodule.0),
            hIcon: Default::default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: STATUS_WINDOW_CLASS,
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

/// 从 lParam 取客户区坐标（低 16 位 x、高 16 位 y，有符号）。
fn lparam_client(lparam: LPARAM) -> (i32, i32) {
    let x = i32::from((lparam.0 & 0xFFFF) as u16 as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
    (x, y)
}

fn cursor_pos() -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_ok() {
            (pt.x, pt.y)
        } else {
            (0, 0)
        }
    }
}

unsafe extern "system" fn status_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sink_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const StatusSink;
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if !sink_ptr.is_null() {
                    let sink = &*sink_ptr;
                    if sink.press.get().is_none() {
                        let (cx, cy) = lparam_client(lparam);
                        let start_cursor = cursor_pos();
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        let button = sink.hit(cx, cy);
                        sink.press.set(Some(PressState {
                            start_cursor,
                            start_left: rc.left,
                            start_top: rc.top,
                            last_left: rc.left,
                            last_top: rc.top,
                            moved: false,
                            button,
                        }));
                        SetCapture(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if !sink_ptr.is_null() {
                    let sink = &*sink_ptr;
                    if let Some(mut p) = sink.press.get() {
                        let cur = cursor_pos();
                        let dx = cur.0 - p.start_cursor.0;
                        let dy = cur.1 - p.start_cursor.1;
                        if !p.moved && (dx.abs() > 3 || dy.abs() > 3) {
                            p.moved = true;
                        }
                        if p.moved {
                            p.last_left = p.start_left + dx;
                            p.last_top = p.start_top + dy;
                            sink.press.set(Some(p));
                            sink.dispatch(StatusEvent::DragTo(p.last_left, p.last_top));
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if !sink_ptr.is_null() {
                    let sink = &*sink_ptr;
                    if let Some(p) = sink.press.take() {
                        let _ = ReleaseCapture();
                        if p.moved {
                            sink.dispatch(StatusEvent::DragEnd {
                                left: p.last_left,
                                top: p.last_top,
                            });
                        } else if let Some(b) = p.button {
                            sink.dispatch(StatusEvent::Click(b));
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                if !sink_ptr.is_null() {
                    (*sink_ptr).press.set(None);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                if !sink_ptr.is_null() {
                    let sink = &*sink_ptr;
                    let (cx, cy) = lparam_client(lparam);
                    let mut pt = POINT { x: cx, y: cy };
                    let _ = ClientToScreen(hwnd, &mut pt);
                    sink.dispatch(StatusEvent::ContextMenu(pt.x, pt.y));
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                if !sink_ptr.is_null() {
                    let dpi = (wparam.0 & 0xFFFF) as u32;
                    if dpi >= 48 && lparam.0 != 0 {
                        let suggested = *(lparam.0 as *const RECT);
                        (*sink_ptr).pending_dpi.set(Some((dpi, suggested)));
                    }
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                if !sink_ptr.is_null() {
                    (*sink_ptr).display_changed.set(true);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    })) {
        Ok(v) => v,
        Err(_) => LRESULT(0),
    }
}

/// 无激活分层状态条窗口。
pub struct StatusWindow {
    hwnd: HWND,
    theme: Theme,
    renderer: Renderer,
    model: Option<StatusModel>,
    dpi: u32,
    pos: (i32, i32),
    committed_pos: Option<(i32, i32)>,
    size: (i32, i32),
    visible: bool,
    rendered: bool,
    layered_dirty: bool,
    renders: u64,
    updates: u64,
    frame: Option<Frame>,
    sink: Box<StatusSink>,
}

impl StatusWindow {
    /// 创建隐藏的状态条窗口（调用线程须为后续显示/提交的同一线程）。
    /// 创建隐藏窗口（T4.4 起生产默认 GDI 后端：低资源占用；D2D 路径保留在 `new_direct2d`）。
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
        let sink = Box::new(StatusSink::new());
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                STATUS_WINDOW_CLASS,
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
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                &*sink as *const StatusSink as isize as _,
            );
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let dpi = if dpi == 0 { 96 } else { dpi.clamp(96, 480) };
        Ok(Self {
            hwnd,
            theme,
            renderer,
            model: None,
            dpi,
            pos: (0, 0),
            committed_pos: None,
            size: (1, 1),
            visible: false,
            rendered: false,
            layered_dirty: false,
            renders: 0,
            updates: 0,
            frame: None,
            sink,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// 当前窗口像素尺寸（宽, 高）。
    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    /// 当前逻辑位置（物理像素，屏幕坐标左上角）。
    pub fn position(&self) -> (i32, i32) {
        self.pos
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    pub fn is_visible(&self) -> bool {
        self.visible && unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn is_rendered(&self) -> bool {
        self.rendered
    }

    pub fn stats(&self) -> WindowStats {
        let r = self.renderer.stats();
        WindowStats {
            renders: self.renders,
            updates: self.updates,
            backend: self.renderer.backend(),
            rebuilds: r.rebuilds,
        }
    }

    pub fn snapshot(&self) -> Option<StatusSnapshot> {
        let px = self.renderer.pixels()?;
        let (w, h) = self.renderer.surface_size()?;
        Some(StatusSnapshot {
            width: w,
            height: h,
            pixels: px.to_vec(),
        })
    }

    pub fn frame(&self) -> Option<&Frame> {
        self.frame.as_ref()
    }

    pub fn set_event_handler(&mut self, handler: Option<StatusEventHandler>) {
        *self.sink.handler.borrow_mut() = handler;
    }

    pub fn poll_event(&mut self) -> Option<StatusEvent> {
        self.sink.queue.borrow_mut().pop_front()
    }

    /// 处理窗口过程记录的 DPI/显示器变化：按新 DPI 重排重绘、按系统建议矩形夹取重定位，
    /// 并返回 `DpiChanged`/`DisplayChanged` 事件。
    pub fn pump_pending(&mut self) -> Vec<StatusEvent> {
        let mut out = Vec::new();
        if let Some((dpi, suggested)) = self.sink.pending_dpi.take() {
            let new_dpi = dpi.clamp(96, 480);
            let old = self.dpi;
            self.dpi = new_dpi;
            if self.model.is_some() {
                let _ = self.rebuild();
            }
            if self.rendered {
                let work = crate::placement::work_area_for_rect(suggested);
                let max_x = (work.right - self.size.0).max(work.left);
                let max_y = (work.bottom - self.size.1).max(work.top);
                let pos = (
                    suggested.left.clamp(work.left, max_x),
                    suggested.top.clamp(work.top, max_y),
                );
                if pos != self.pos {
                    self.pos = pos;
                    if self.visible {
                        let _ = self.commit();
                    }
                }
            }
            if new_dpi != old {
                out.push(StatusEvent::DpiChanged(new_dpi));
            }
        }
        if self.sink.display_changed.replace(false) {
            out.push(StatusEvent::DisplayChanged);
        }
        out
    }

    /// 设置模型（中/英、全/半、标点）；相同模型返回 `Ok(false)` 不重绘不提交。
    pub fn set_model(&mut self, model: &StatusModel) -> Result<bool, UiError> {
        if self.rendered && self.model.as_ref() == Some(model) {
            return Ok(false);
        }
        self.model = Some(*model);
        self.rebuild()?;
        Ok(true)
    }

    /// 设置 DPI（96–480）。改变且已有内容时立即重排重绘并提交（可见时）。
    pub fn set_dpi(&mut self, dpi: u32) -> Result<bool, UiError> {
        let dpi = dpi.clamp(96, 480);
        if dpi == self.dpi {
            return Ok(false);
        }
        self.dpi = dpi;
        if self.rendered {
            self.rebuild()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 更换主题（字体/配色变化）：重建渲染器并重排。
    pub fn set_theme(&mut self, theme: Theme) -> Result<bool, UiError> {
        if theme == self.theme {
            return Ok(false);
        }
        self.theme = theme.clone();
        self.renderer = if self.renderer.backend() == Backend::Direct2D {
            Renderer::new(theme)
        } else {
            Renderer::new_gdi(theme)
        };
        if self.rendered {
            self.rebuild()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 在屏幕坐标 `(x, y)` 显示（物理像素）；需要时提交位图并 `ShowWindow(SW_SHOWNA)`。
    pub fn show_at(&mut self, x: i32, y: i32) -> Result<(), UiError> {
        if !self.rendered {
            return Err(UiError::NoContent);
        }
        self.pos = (x, y);
        if self.layered_dirty || self.committed_pos != Some(self.pos) {
            self.commit()?;
        }
        if !self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            }
            self.visible = true;
        }
        Ok(())
    }

    /// 移动到新位置：可见时用已有位图重新提交（不重绘）；隐藏时仅记录。
    pub fn move_to(&mut self, x: i32, y: i32) -> Result<(), UiError> {
        if self.pos == (x, y) {
            return Ok(());
        }
        self.pos = (x, y);
        if self.rendered && self.visible {
            self.commit()?;
        }
        Ok(())
    }

    /// 隐藏窗口。
    pub fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    fn rebuild(&mut self) -> Result<(), UiError> {
        let Some(model) = self.model else {
            return Ok(());
        };
        let layout = build_status_layout(&model, &self.theme, self.dpi, &mut self.renderer);
        self.renderer.render_frame(&layout.frame);
        self.size = (layout.frame.width, layout.frame.height);
        *self.sink.hits.borrow_mut() = layout.hits.to_vec();
        self.frame = Some(layout.frame);
        self.renders += 1;
        self.rendered = true;
        self.layered_dirty = true;
        if self.visible {
            self.commit()?;
        }
        Ok(())
    }

    fn commit(&mut self) -> Result<(), UiError> {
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
                self.hwnd,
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

impl Drop for StatusWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// 当前生效的绘制后端（诊断/测试）。
pub fn status_window_backend(w: &StatusWindow) -> Backend {
    w.stats().backend
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placement::work_area_for_rect;
    use crate::window::{mouse_activate_result, window_alive, window_rect, window_styles};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, SetCursorPos, WM_DISPLAYCHANGE};

    fn make_window() -> StatusWindow {
        let mut w = StatusWindow::new_direct2d(Theme::default()).expect("创建状态条");
        let _ = w.set_dpi(96);
        w
    }

    fn click(hwnd: HWND, x: i32, y: i32) {
        let lp = ((y as isize) << 16) | ((x as isize) & 0xFFFF);
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp)));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(lp)));
        }
    }

    #[test]
    fn window_class_styles_and_no_activate() {
        let w = make_window();
        let (style, ex) = window_styles(w.hwnd());
        assert_ne!(style & WS_POPUP.0, 0, "WS_POPUP");
        assert_ne!(ex & WS_EX_LAYERED.0, 0, "WS_EX_LAYERED");
        assert_ne!(ex & WS_EX_TOOLWINDOW.0, 0, "WS_EX_TOOLWINDOW");
        assert_ne!(ex & WS_EX_TOPMOST.0, 0, "WS_EX_TOPMOST");
        assert_ne!(ex & WS_EX_NOACTIVATE.0, 0, "WS_EX_NOACTIVATE");
        assert_eq!(mouse_activate_result(w.hwnd()), MA_NOACTIVATE as isize);
        assert!(!w.is_visible());
        assert!(!w.is_rendered());
        let hwnd = w.hwnd();
        drop(w);
        assert!(!window_alive(hwnd), "Drop 应销毁窗口");
    }

    #[test]
    fn change_detection_and_updates() {
        let mut w = make_window();
        let m1 = StatusModel::default();
        let m2 = StatusModel {
            chinese: false,
            ..m1
        };
        assert!(w.set_model(&m1).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (1, 0), "隐藏时不提交");
        assert_eq!(w.size(), (208, 28));
        assert_eq!(w.dpi(), 96);

        // 相同模型：不重绘不提交。
        assert!(!w.set_model(&m1).unwrap());
        assert_eq!((w.stats().renders, w.stats().updates), (1, 0));

        // 首次显示：提交 + 显示。
        w.show_at(120, 140).unwrap();
        assert_eq!((w.stats().renders, w.stats().updates), (1, 1));
        assert!(w.is_visible());
        assert_eq!(w.position(), (120, 140));
        let (l, t, r, b) = window_rect(w.hwnd()).unwrap();
        assert_eq!((l, t, r - l, b - t), (120, 140, 208, 28));

        // 换模型（切英文）：重排重绘并提交。
        assert!(w.set_model(&m2).unwrap());
        assert_eq!((w.stats().renders, w.stats().updates), (2, 2));

        // 移动：只提交不重绘。
        w.move_to(130, 150).unwrap();
        assert_eq!((w.stats().renders, w.stats().updates), (2, 3));
        w.move_to(130, 150).unwrap();
        assert_eq!(w.stats().updates, 3);
        assert_eq!(w.position(), (130, 150));

        // 150% DPI：重排为 312×42。
        assert!(w.set_dpi(144).unwrap());
        assert_eq!(w.size(), (312, 42));
        assert_eq!(w.stats().renders, 3);
        assert!(!w.set_dpi(144).unwrap());

        // 换主题（字体变化）：重建渲染器并重排。
        let theme = Theme {
            font_zh: "Microsoft YaHei UI".to_string(),
            ..Theme::default()
        };
        assert!(w.set_theme(theme.clone()).unwrap());
        assert!(!w.set_theme(theme).unwrap());
        assert_eq!(w.stats().renders, 4);

        // 隐藏：不重绘不提交。
        let before_hide = w.stats();
        w.hide();
        assert!(!w.is_visible());
        assert_eq!(w.stats(), before_hide);
        assert_eq!(w.stats().renders, 4);
        let snap = w.snapshot().unwrap();
        assert_eq!((snap.width, snap.height), w.size());
        // 顶部边框像素 #B5C5D2（BGRA 预乘、不透明）。
        assert_eq!(&snap.pixels[0..4], &[0xD2, 0xC5, 0xB5, 0xFF]);
        assert_eq!(status_window_backend(&w), Backend::Direct2D);
    }

    #[test]
    fn frame_pixels_match_layout() {
        let mut w = make_window();
        w.set_model(&StatusModel::default()).unwrap();
        w.show_at(200, 200).unwrap();
        let snap = w.snapshot().unwrap();
        let px = |x: i32, y: i32| -> [u8; 4] {
            let i = ((y * snap.width + x) * 4) as usize;
            [
                snap.pixels[i],
                snap.pixels[i + 1],
                snap.pixels[i + 2],
                snap.pixels[i + 3],
            ]
        };
        // 边框：四角与四边 #B5C5D2。
        for (x, y) in [
            (0, 0),
            (207, 0),
            (0, 27),
            (207, 27),
            (50, 0),
            (50, 27),
            (0, 10),
            (207, 10),
        ] {
            assert_eq!(px(x, y), [0xD2, 0xC5, 0xB5, 0xFF], "边框 ({x},{y})");
        }
        // 背景白（无文字处）；#FFFFFF → BGRA [FF,FF,FF,FF]。
        for (x, y) in [(2, 2), (23, 2), (80, 2), (180, 2), (205, 2)] {
            assert_eq!(px(x, y), [0xFF, 0xFF, 0xFF, 0xFF], "背景 ({x},{y})");
        }
        // 每个按钮内都有正文色 #4A5061 的墨迹像素（B=0x61,G=0x50,R=0x4A）。
        let mut ink: Vec<i32> = Vec::new();
        for (x, y) in (1..207).flat_map(|x| (1..27).map(move |y| (x, y))) {
            let p = px(x, y);
            if p[0] == 0x61 && p[1] == 0x50 && p[2] == 0x4A {
                ink.push(x);
            }
        }
        for (i, h) in [25..61, 61..98, 98..134, 134..171, 171..207]
            .into_iter()
            .enumerate()
        {
            let n = ink.iter().filter(|&&x| h.contains(&x)).count();
            assert!(n >= 4, "按钮 {i} 缺少正文色像素: {n}");
        }
        // 切英文后「中」→「英」：按钮 0 区域像素应有变化。
        let before: Vec<u8> = snap.pixels.clone();
        w.set_model(&StatusModel {
            chinese: false,
            ..StatusModel::default()
        })
        .unwrap();
        let snap2 = w.snapshot().unwrap();
        let region_changed = (1..27)
            .flat_map(|y| (25..61).map(move |x| (x, y)))
            .any(|(x, y)| {
                let i = ((y * snap2.width + x) * 4) as usize;
                snap2.pixels[i..i + 3] != before[i..i + 3]
            });
        assert!(region_changed, "切换中/英后按钮区应有变化");
    }

    #[test]
    fn clicks_dispatch_buttons() {
        let mut w = make_window();
        w.set_model(&StatusModel::default()).unwrap();
        w.show_at(300, 300).unwrap();
        let hwnd = w.hwnd();
        // 5 个按钮中心（各自命中区中心）。
        for (i, btn) in StatusButton::ALL.into_iter().enumerate() {
            let x = [43, 79, 116, 152, 189][i];
            click(hwnd, x, 14);
            assert_eq!(w.poll_event(), Some(StatusEvent::Click(btn)), "按钮 {i}");
            assert_eq!(w.poll_event(), None);
        }
        // 边框/外部点击不产生事件。
        click(hwnd, 0, 12);
        click(hwnd, 207, 14);
        click(hwnd, 50, 0);
        assert_eq!(w.poll_event(), None);
        // 按下在按钮 0、抬起在按钮 2：按按下位置判定（未拖动）。
        unsafe {
            let lp0 = (14isize << 16) | 43;
            let lp2 = (14isize << 16) | 110;
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp0)));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(lp2)));
        }
        assert_eq!(w.poll_event(), Some(StatusEvent::Click(StatusButton::Mode)));
    }

    #[test]
    fn right_click_emits_context_menu_with_screen_coords() {
        let mut w = make_window();
        w.set_model(&StatusModel::default()).unwrap();
        w.show_at(400, 500).unwrap();
        let lp = (12isize << 16) | 137;
        unsafe {
            SendMessageW(w.hwnd(), WM_RBUTTONUP, Some(WPARAM(0)), Some(LPARAM(lp)));
        }
        assert_eq!(w.poll_event(), Some(StatusEvent::ContextMenu(537, 512)));
    }

    #[test]
    fn drag_emits_drag_to_and_drag_end() {
        let mut w = make_window();
        w.set_model(&StatusModel::default()).unwrap();
        w.show_at(500, 400).unwrap();
        let hwnd = w.hwnd();
        // 保存并设置真实光标位置（拖动用 GetCursorPos 计算位移）。
        let mut old = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut old);
        }
        let start_screen = (500 + 20, 400 + 12);
        unsafe {
            let _ = SetCursorPos(start_screen.0, start_screen.1);
        }
        let mut cur = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cur);
        }
        if (cur.x, cur.y) != start_screen {
            // 锁定/无输入桌面：跳过拖动位移断言（交互式桌面下正常运行）。
            eprintln!("skip drag test: SetCursorPos unavailable ({cur:?})");
            return;
        }
        let lp_down = (12isize << 16) | 43;
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp_down)));
            let _ = SetCursorPos(start_screen.0 + 30, start_screen.1 + 20);
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(w.poll_event(), Some(StatusEvent::DragTo(530, 420)));
        unsafe {
            let _ = SetCursorPos(start_screen.0 + 45, start_screen.1 + 28);
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(w.poll_event(), Some(StatusEvent::DragTo(545, 428)));
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(
            w.poll_event(),
            Some(StatusEvent::DragEnd {
                left: 545,
                top: 428
            })
        );
        assert_eq!(w.poll_event(), None, "拖动不应再产生 Click");

        // 小于阈值（<=3px）的抖动仍算点击。
        unsafe {
            let _ = SetCursorPos(start_screen.0, start_screen.1);
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp_down)));
            let _ = SetCursorPos(start_screen.0 + 2, start_screen.1 + 1);
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(w.poll_event(), Some(StatusEvent::Click(StatusButton::Mode)));
        assert_eq!(w.poll_event(), None);
        // 还原光标位置。
        unsafe {
            let _ = SetCursorPos(old.x, old.y);
        }
    }

    #[test]
    fn handler_called_synchronously() {
        let mut w = make_window();
        w.set_model(&StatusModel::default()).unwrap();
        let got = Rc::new(RefCell::new(Vec::new()));
        let g = got.clone();
        w.set_event_handler(Some(Rc::new(move |ev| g.borrow_mut().push(ev))));
        w.show_at(10, 10).unwrap();
        click(w.hwnd(), 43, 14);
        assert_eq!(*got.borrow(), vec![StatusEvent::Click(StatusButton::Mode)]);
        assert_eq!(w.poll_event(), None, "有处理器时不入队");
    }

    #[test]
    fn dpi_and_display_messages_pumped() {
        let mut w = make_window();
        w.set_model(&StatusModel::default()).unwrap();
        w.show_at(1790, 1020).unwrap();
        let work = work_area_for_rect(RECT {
            left: 1790,
            top: 1020,
            right: 1998,
            bottom: 1048,
        });
        let suggested = RECT {
            left: work.right - 312 - 10,
            top: work.bottom - 42 - 10,
            right: work.right - 10,
            bottom: work.bottom - 10,
        };
        unsafe {
            SendMessageW(
                w.hwnd(),
                WM_DPICHANGED,
                Some(WPARAM(144)),
                Some(LPARAM(&suggested as *const RECT as isize)),
            );
            SendMessageW(w.hwnd(), WM_DISPLAYCHANGE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        let evs = w.pump_pending();
        assert_eq!(
            evs,
            vec![StatusEvent::DpiChanged(144), StatusEvent::DisplayChanged]
        );
        assert_eq!(w.size(), (312, 42));
        assert_eq!(w.dpi(), 144);
        assert_eq!(w.position(), (suggested.left, suggested.top));
        assert!(w.is_visible());
        assert!(w.pump_pending().is_empty());
    }
}
