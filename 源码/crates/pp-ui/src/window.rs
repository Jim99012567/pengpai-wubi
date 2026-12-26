//! 候选窗分层窗口（T2.5）：`PengPaiCandidateWnd` + `UpdateLayeredWindow`。
//!
//! - 窗口样式：`WS_POPUP` + `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE`，
//!   不抢焦点、不进任务栏/Alt-Tab（`WM_MOUSEACTIVATE` 返回 `MA_NOACTIVATE`、`WM_ERASEBKGND`
//!   返回 1、`WM_PAINT` 空处理，像素全部由 `UpdateLayeredWindow(ULW_ALPHA)` 提交）。
//! - 变化才画：`set_model` 只在模型/主题/DPI/最大宽度变化时重排帧并重绘 DIB；
//!   相同模型重复调用直接返回 `Ok(false)`，不重绘、不调用 `UpdateLayeredWindow`。
//! - 显示/移动/隐藏：`show_at` 首次提交并用 `SW_SHOWNA` 显示（不激活）；`move_to` 仅把已有
//!   位图提交到新位置；`hide` 用 `SW_HIDE`。
//! - DPI：创建时取 `GetDpiForWindow`，`set_dpi` 改变后按新 DPI 重排（150% → 84px 高）。
//! - 定位（光标矩形/翻转/工作区夹取）、鼠标点选/滚轮、`WM_DPICHANGED`/`WM_DISPLAYCHANGE`
//!   处理在 T2.6 接入 `pp-tsf` 时完成；本模块先提供窗口与提交能力。

use crate::layout::{build_frame, Frame, HitArea, HitKind};
use crate::model::CandidateBar;
use crate::render::{Backend, Renderer};
use crate::theme::Theme;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::mem::size_of;
use std::rc::Rc;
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
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    IsWindow, IsWindowVisible, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW,
    SetWindowLongPtrW, ShowWindow, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    GWL_EXSTYLE, GWL_STYLE, IDC_ARROW, MA_NOACTIVATE, SW_HIDE, SW_SHOWNA, ULW_ALPHA,
    WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// 异步刷新消息（`WM_APP + 1`）：窗口过程收到后派发 [`WindowEvent::Refresh`]。
const REFRESH_MSG: u32 = 0x8000 + 1;

/// 候选窗窗口类名（开发文档 §7.2）。
pub const CANDIDATE_WINDOW_CLASS: PCWSTR = w!("PengPaiCandidateWnd");

/// 错误类型。
#[derive(Debug)]
pub enum UiError {
    /// `RegisterClassExW` 失败（GetLastError）。
    RegisterClass(u32),
    /// Win32 API 调用失败。
    Win32(windows::core::Error),
    /// 尚未设置任何内容（模型）就调用 `show_at`。
    NoContent,
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UiError::RegisterClass(code) => write!(f, "RegisterClassExW failed: {code}"),
            UiError::Win32(e) => write!(f, "Win32 error: {e}"),
            UiError::NoContent => write!(f, "candidate window has no content"),
        }
    }
}

impl std::error::Error for UiError {}

impl From<windows::core::Error> for UiError {
    fn from(e: windows::core::Error) -> Self {
        UiError::Win32(e)
    }
}

/// DIB 快照（BGRA 预乘，顶向下，4 字节/像素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

/// 候选窗交互/环境事件（T2.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowEvent {
    /// 鼠标左键点选当前页第 `index` 项（0 起；对应显示序号 `index+1`）。
    Select(usize),
    /// 请求上一页（鼠标点击左箭头或向上滚轮）。
    PrevPage,
    /// 请求下一页（鼠标点击右箭头或向下滚轮）。
    NextPage,
    /// 窗口 DPI 已变化并已按新 DPI 重排重绘（参数为新的 DPI）。
    DpiChanged(u32),
    /// 显示器配置变化（`WM_DISPLAYCHANGE`）：调用方应重新取光标矩形并重定位。
    DisplayChanged,
    /// 异步刷新请求（`post_refresh` 投递 `WM_APP + 1` 后由窗口过程派发）：调用方应用挂起的最新模型。
    Refresh,
    /// 鼠标左键拖动候选窗：移动到新左上角（屏幕物理像素；不写配置）。
    DragTo(i32, i32),
    /// 拖动结束（位移超过阈值）：最终左上角（屏幕物理像素）；调用方夹取并持久化固定位置。
    DragEnd { left: i32, top: i32 },
    /// 候选窗上右键抬起：在屏幕坐标 `(x, y)` 弹出输入法配置菜单。
    ContextMenu(i32, i32),
}

/// 窗口事件处理器（在窗口过程内同步调用；未设置时事件进入队列由 `poll_event` 取出）。
pub type EventHandler = Rc<dyn Fn(WindowEvent)>;

/// 窗口过程与 `CandidateWindow` 之间共享的轻量数据（堆分配，地址稳定，供 `GWLP_USERDATA` 引用；
/// 窗口过程只访问它、不直接访问 `CandidateWindow`，避免别名/借用冲突）。
/// 拖动起点快照（与状态条拖动同口径：GetCursorPos 位移 + 窗口左上角）。
#[derive(Debug, Clone, Copy)]
struct PressState {
    start_cursor: (i32, i32),
    start_left: i32,
    start_top: i32,
    last_left: i32,
    last_top: i32,
    down_x: i32,
    down_y: i32,
    moved: bool,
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

fn lparam_client(lparam: LPARAM) -> (i32, i32) {
    let x = i32::from((lparam.0 & 0xFFFF) as u16 as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
    (x, y)
}

struct EventSink {
    hits: RefCell<Vec<HitArea>>,
    handler: RefCell<Option<EventHandler>>,
    queue: RefCell<VecDeque<WindowEvent>>,
    pending_dpi: Cell<Option<(u32, RECT)>>,
    display_changed: Cell<bool>,
    press: Cell<Option<PressState>>,
}

impl EventSink {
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

    fn dispatch(&self, ev: WindowEvent) {
        let handler = self.handler.borrow().clone();
        match handler {
            Some(h) => h(ev),
            None => self.queue.borrow_mut().push_back(ev),
        }
    }

    fn click(&self, x: i32, y: i32) {
        let kind = self
            .hits
            .borrow()
            .iter()
            .find(|h| h.contains(x, y))
            .map(|h| h.kind);
        match kind {
            Some(HitKind::Item(i)) => self.dispatch(WindowEvent::Select(i)),
            Some(HitKind::PrevPage) => self.dispatch(WindowEvent::PrevPage),
            Some(HitKind::NextPage) => self.dispatch(WindowEvent::NextPage),
            Some(HitKind::Close) => {}
            None => {}
        }
    }

    fn wheel(&self, delta: i16) {
        if delta > 0 {
            self.dispatch(WindowEvent::PrevPage);
        } else if delta < 0 {
            self.dispatch(WindowEvent::NextPage);
        }
    }
}

/// 候选窗统计（用于自测/诊断）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowStats {
    /// 重排并重绘 DIB 的次数。
    pub renders: u64,
    /// `UpdateLayeredWindow` 调用次数。
    pub updates: u64,
    /// 当前生效的绘制后端。
    pub backend: Backend,
    /// D2D 设备丢失重建次数。
    pub rebuilds: u64,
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
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(hmodule.0),
            hIcon: Default::default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: CANDIDATE_WINDOW_CLASS,
            hIconSm: Default::default(),
        };
        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError().0;
            // 同一进程内重复注册（如多实例/测试）视为已注册。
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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sink_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const EventSink;
        match msg {
            // 鼠标点击不激活窗口。
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // 背景由 UpdateLayeredWindow 提供，不擦除。
            WM_ERASEBKGND => LRESULT(1),
            // 分层窗口不通过 WM_PAINT 绘制，仅验证区域避免无效重绘循环。
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            // 鼠标左键按下：记录拖动起点并捕获鼠标（拖动超过阈值才移动窗口，否则抬起仍按点选处理）。
            WM_LBUTTONDOWN => {
                if !sink_ptr.is_null() {
                    let sink = &*sink_ptr;
                    if sink.press.get().is_none() {
                        let (dx, dy) = lparam_client(lparam);
                        let start_cursor = cursor_pos();
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        sink.press.set(Some(PressState {
                            start_cursor,
                            start_left: rc.left,
                            start_top: rc.top,
                            last_left: rc.left,
                            last_top: rc.top,
                            down_x: dx,
                            down_y: dy,
                            moved: false,
                        }));
                        SetCapture(hwnd);
                    }
                }
                LRESULT(0)
            }
            // 拖动中：按光标位移派发 DragTo（窗口过程不直接改窗口位置，由事件处理器移动并同步内部状态）。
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
                            sink.dispatch(WindowEvent::DragTo(p.last_left, p.last_top));
                        }
                    }
                }
                LRESULT(0)
            }
            // 左键抬起：未拖动按按下位置点选（保持只发 WM_LBUTTONUP 的测试/旧语义）；拖动则派发 DragEnd。
            WM_LBUTTONUP => {
                if !sink_ptr.is_null() {
                    let sink = &*sink_ptr;
                    if let Some(p) = sink.press.take() {
                        let _ = ReleaseCapture();
                        if p.moved {
                            sink.dispatch(WindowEvent::DragEnd {
                                left: p.last_left,
                                top: p.last_top,
                            });
                        } else {
                            sink.click(p.down_x, p.down_y);
                        }
                    } else {
                        let (x, y) = lparam_client(lparam);
                        sink.click(x, y);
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
            // 滚轮：上滚上一页、下滚下一页（HIGHORD(wParam) 为有符号增量）。
            WM_MOUSEWHEEL => {
                if !sink_ptr.is_null() {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                    (*sink_ptr).wheel(delta);
                }
                LRESULT(0)
            }
            // 右键：在光标处请求弹出与语言栏同口径的输入法菜单（候选窗本身不抢焦点）。
            WM_RBUTTONUP => {
                if !sink_ptr.is_null() {
                    let (x, y) = cursor_pos();
                    (*sink_ptr).dispatch(WindowEvent::ContextMenu(x, y));
                }
                LRESULT(0)
            }
            // DPI 变化：记录新 DPI 与系统建议矩形，由 `pump_pending` 按新 DPI 重排重绘并重定位。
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
            // 显示器配置变化：标记待重新定位（`pump_pending` 产生 `DisplayChanged`）。
            WM_DISPLAYCHANGE => {
                if !sink_ptr.is_null() {
                    (*sink_ptr).display_changed.set(true);
                }
                LRESULT(0)
            }
            // 异步刷新：按键线程只投递消息，重排/绘制/提交/显示在消息循环中执行（可合并多次按键）。
            m if m == REFRESH_MSG => {
                if !sink_ptr.is_null() {
                    (*sink_ptr).dispatch(WindowEvent::Refresh);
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

/// 无激活分层候选窗。
pub struct CandidateWindow {
    hwnd: HWND,
    theme: Theme,
    renderer: Renderer,
    model: Option<CandidateBar>,
    dpi: u32,
    max_width: f32,
    pos: (i32, i32),
    committed_pos: Option<(i32, i32)>,
    size: (i32, i32),
    visible: bool,
    rendered: bool,
    layered_dirty: bool,
    renders: u64,
    updates: u64,
    frame: Option<Frame>,
    /// 窗口过程共享数据（堆分配；`GWLP_USERDATA` 指向它）。
    sink: Box<EventSink>,
}

impl CandidateWindow {
    /// 创建隐藏的候选窗（T4.4 起生产默认 GDI 后端：私有内存/冷启动最优，见 docs/perf-final.md）。
    pub fn new(theme: Theme) -> Result<Self, UiError> {
        let t = theme.clone();
        Self::with_renderer(theme, Renderer::new_gdi(t))
    }

    /// 创建隐藏的候选窗（Direct2D + DirectWrite 后端：T2.5 主渲染路径；单测与 t25 用）。
    pub fn new_direct2d(theme: Theme) -> Result<Self, UiError> {
        let t = theme.clone();
        Self::with_renderer(theme, Renderer::new(t))
    }

    fn with_renderer(theme: Theme, renderer: Renderer) -> Result<Self, UiError> {
        ensure_class().map_err(UiError::RegisterClass)?;
        let hmodule = unsafe { GetModuleHandleW(None) }.map_err(UiError::Win32)?;
        let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        // 先创建共享事件数据并借 `lpCreateParams` 语义之外的方式挂到 GWLP_USERDATA：
        // 窗口创建后再写入即可（创建期间的 WM_CREATE/WM_GETMINMAXINFO 等由 DefWindowProc 处理）。
        let sink = Box::new(EventSink::new());
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                CANDIDATE_WINDOW_CLASS,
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
                &*sink as *const EventSink as isize as _,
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
            max_width: f32::INFINITY,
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

    /// 当前渲染 DPI（96 = 100%）。
    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    /// 是否已处于显示状态。
    pub fn is_visible(&self) -> bool {
        self.visible && unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    /// 是否已有可显示内容。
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

    /// 复制当前 DIB 像素快照（诊断/测试）。
    pub fn snapshot(&self) -> Option<Snapshot> {
        let px = self.renderer.pixels()?;
        let (w, h) = self.renderer.surface_size()?;
        Some(Snapshot {
            width: w,
            height: h,
            pixels: px.to_vec(),
        })
    }

    /// 最近一帧的绘制指令（诊断/测试）。
    pub fn frame(&self) -> Option<&Frame> {
        self.frame.as_ref()
    }

    /// 设置窗口交互事件处理器（鼠标点选/滚轮等，在窗口过程内同步调用）；
    /// `None` 时事件进入队列由 [`Self::poll_event`] 取出。
    pub fn set_event_handler(&mut self, handler: Option<EventHandler>) {
        *self.sink.handler.borrow_mut() = handler;
    }

    /// 取出一个排队事件（未设置处理器时使用）。
    pub fn poll_event(&mut self) -> Option<WindowEvent> {
        self.sink.queue.borrow_mut().pop_front()
    }

    /// 处理窗口过程记录的 DPI/显示器变化：按新 DPI 重排重绘、按系统建议矩形重定位
    /// （夹到工作区），并返回 `DpiChanged`/`DisplayChanged` 事件供调用方重新取光标矩形/布局。
    pub fn pump_pending(&mut self) -> Vec<WindowEvent> {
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
                out.push(WindowEvent::DpiChanged(new_dpi));
            }
        }
        if self.sink.display_changed.replace(false) {
            out.push(WindowEvent::DisplayChanged);
        }
        out
    }

    /// 设置显示模型。内容/主题/DPI/最大宽度均未变时返回 `Ok(false)`：不重排、不重绘、不提交。
    pub fn set_model(&mut self, model: &CandidateBar) -> Result<bool, UiError> {
        if self.rendered && self.model.as_ref() == Some(model) {
            return Ok(false);
        }
        self.model = Some(model.clone());
        self.rebuild()?;
        Ok(true)
    }

    /// 设置 DPI（96–480）。改变且已有内容时立即按新 DPI 重排重绘并提交（可见时）。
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

    /// 设置窗口最大宽度（像素；`<= 0` 表示不限制）。
    pub fn set_max_width(&mut self, max_width_px: i32) -> Result<bool, UiError> {
        let next = if max_width_px <= 0 {
            f32::INFINITY
        } else {
            max_width_px as f32
        };
        if next == self.max_width {
            return Ok(false);
        }
        self.max_width = next;
        if self.rendered {
            self.rebuild()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 更换主题（字体/配色变化）：立即用新主题重建渲染器并重排。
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

    /// 在屏幕坐标 `(x, y)` 显示（物理像素）。已有内容但从未提交/移动后提交时调用
    /// `UpdateLayeredWindow`，随后 `ShowWindow(SW_SHOWNA)`（不抢占焦点）。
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

    /// 移动到新位置：可见时立即用已有位图重新提交（不重绘）；隐藏时仅记录，下次显示提交。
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

    /// 投递一次异步刷新（不阻塞调用线程；窗口过程收到后派发 [`WindowEvent::Refresh`]）。
    /// 多次投递由调用方用最新模型覆盖合并；窗口已销毁/投递失败返回 `false`。
    pub fn post_refresh(&self) -> bool {
        unsafe { PostMessageW(Some(self.hwnd), REFRESH_MSG, WPARAM(0), LPARAM(0)).is_ok() }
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
        let Some(model) = self.model.clone() else {
            return Ok(());
        };
        let frame = build_frame(
            &model,
            &self.theme,
            self.dpi,
            self.max_width,
            &mut self.renderer,
        );
        self.renderer.render_frame(&frame);
        self.size = (frame.width, frame.height);
        *self.sink.hits.borrow_mut() = frame.hits.clone();
        self.frame = Some(frame);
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

impl Drop for CandidateWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                // 先清掉窗口过程共享数据指针，避免销毁期间消息访问已释放的 sink。
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// 读取窗口样式/扩展样式（供测试与诊断）。
pub fn window_styles(hwnd: HWND) -> (u32, u32) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        (style, ex)
    }
}

/// 读取窗口屏幕矩形。
pub fn window_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut rc = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rc).ok()? };
    Some((rc.left, rc.top, rc.right, rc.bottom))
}

/// 显式释放窗口句柄是否有效（Drop 后验证用）。
pub fn window_alive(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

/// 读取 `WM_MOUSEACTIVATE` 的处理结果（应为 `MA_NOACTIVATE`）。
pub fn mouse_activate_result(hwnd: HWND) -> isize {
    unsafe { SendMessageW(hwnd, WM_MOUSEACTIVATE, Some(WPARAM(0)), Some(LPARAM(0))).0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CandidateItem;
    use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;

    fn sample_model(input: &str, n: usize, has_next: bool) -> CandidateBar {
        let items = (0..n)
            .map(|i| CandidateItem {
                number: i as u32 + 1,
                text: format!("词{}", i + 1),
                hint: if i % 2 == 0 {
                    Some("ab".to_string())
                } else {
                    None
                },
                pinyin: i % 3 == 2,
                first: i == 0,
            })
            .collect();
        CandidateBar::new(input, items, false, has_next)
    }

    fn make_window() -> CandidateWindow {
        let mut w = CandidateWindow::new(Theme::default()).expect("创建候选窗");
        let _ = w.set_dpi(96);
        w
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
    fn change_detection_and_layered_updates() {
        let mut w = make_window();
        let m1 = sample_model("wqiy", 3, true);
        let m2 = sample_model("nihao", 6, false);

        assert!(w.set_model(&m1).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (1, 0), "隐藏时不提交");
        assert_eq!(w.size().1, 56);
        assert!(w.size().0 > 0);
        assert_eq!(w.dpi(), 96);

        // 相同模型重复设置：不重绘、不提交。
        assert!(!w.set_model(&m1).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (1, 0));

        // 首次显示：提交 + 显示（不激活）。
        w.show_at(120, 140).unwrap();
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (1, 1));
        assert!(w.is_visible());
        assert_eq!(
            window_rect(w.hwnd()),
            Some((120, 140, 120 + w.size().0, 140 + w.size().1))
        );

        // 显示后相同模型：仍不重绘不提交。
        assert!(!w.set_model(&m1).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (1, 1));

        // 换模型：重绘 + 提交。
        assert!(w.set_model(&m2).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (2, 2));
        assert_eq!(w.size().1, 56);

        // 移动：不重绘，只重新提交。
        w.move_to(200, 220).unwrap();
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (2, 3));
        assert_eq!(
            window_rect(w.hwnd()),
            Some((200, 220, 200 + w.size().0, 220 + w.size().1))
        );
        // 相同位置：无操作。
        w.move_to(200, 220).unwrap();
        assert_eq!(w.stats().updates, 3);

        // 隐藏后换模型：只重绘不提交；再次显示时提交。
        w.hide();
        assert!(!w.is_visible());
        assert!(w.set_model(&m1).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (3, 3));
        w.show_at(200, 220).unwrap();
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (3, 4));
        assert!(w.is_visible());
    }

    #[test]
    fn dpi_theme_and_max_width_rerender() {
        let mut w = make_window();
        let m = sample_model("wqiy", 6, false);
        assert!(w.set_model(&m).unwrap());
        w.show_at(40, 40).unwrap();
        let width_96 = w.size().0;
        assert_eq!(w.size().1, 56);

        // 150% DPI：重绘 + 提交，高度 84。
        assert!(w.set_dpi(144).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (2, 2));
        assert_eq!(w.dpi(), 144);
        assert_eq!(w.size().1, 84);
        assert!(w.size().0 > width_96);
        assert_eq!(
            window_rect(w.hwnd()).unwrap().3 - window_rect(w.hwnd()).unwrap().1,
            84
        );
        // 相同 DPI：无操作。
        assert!(!w.set_dpi(144).unwrap());
        assert_eq!(w.stats().renders, 2);

        // 回到 100%。
        assert!(w.set_dpi(96).unwrap());
        assert_eq!(w.size().1, 56);
        assert_eq!(w.size().0, width_96);

        // 最大宽度夹取：第 4 次重绘。
        assert!(w.set_max_width(180).unwrap());
        assert_eq!(w.size().0, 180);
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (4, 4));
        assert!(!w.set_max_width(180).unwrap());
        // <=0 取消限制：第 5 次重绘。
        assert!(w.set_max_width(0).unwrap());
        assert_eq!(w.size().0, width_96);
        assert_eq!((w.stats().renders, w.stats().updates), (5, 5));

        // 换主题（字号 20）：第 6 次重排并提交。
        let theme = Theme {
            font_size: 20.0,
            ..Theme::default()
        };
        assert!(w.set_theme(theme.clone()).unwrap());
        assert_eq!(w.size().1, 56);
        assert!(!w.set_theme(theme).unwrap());
        let s = w.stats();
        assert_eq!((s.renders, s.updates), (6, 6));
        assert_eq!(s.updates, s.renders, "可见时每次重绘都提交");
    }

    #[test]
    fn show_without_content_errors() {
        let mut w = make_window();
        assert!(matches!(w.show_at(10, 10), Err(UiError::NoContent)));
        w.hide(); // 未显示时 hide 无操作
        assert!(!w.is_visible());
        // 无内容时改 DPI 只记录值不重绘。
        assert!(!w.set_dpi(144).unwrap());
        assert_eq!(w.dpi(), 144);
    }

    #[test]
    fn snapshot_pixels_match_frame_size_and_border() {
        let mut w = make_window();
        let m = sample_model("nihao", 6, false);
        w.set_model(&m).unwrap();
        let snap = w.snapshot().expect("快照");
        let (fw, fh) = (w.frame().unwrap().width, w.frame().unwrap().height);
        assert_eq!((snap.width, snap.height), (fw, fh));
        assert_eq!(snap.pixels.len(), (fw * fh * 4) as usize);
        // 左上角 = 边框色（BGR：D2  C5  B5），alpha 255。
        assert_eq!(&snap.pixels[0..4], &[0xD2, 0xC5, 0xB5, 0xFF]);
        // 快照尺寸与窗口逻辑尺寸一致。
        assert_eq!(w.size(), (fw, fh));
    }

    fn send_click(hwnd: HWND, x: i32, y: i32) {
        let lp = ((y as isize) << 16) | ((x as isize) & 0xFFFF);
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(lp)));
        }
    }

    fn send_wheel(hwnd: HWND, delta: i16) {
        let wp = ((delta as u16 as usize) << 16) & 0xFFFF_0000usize;
        unsafe {
            SendMessageW(hwnd, WM_MOUSEWHEEL, Some(WPARAM(wp)), Some(LPARAM(0)));
        }
    }

    fn center(h: &HitArea) -> (i32, i32) {
        (h.x + h.w / 2, h.y + h.h / 2)
    }

    #[test]
    fn mouse_hits_and_wheel_queue_events() {
        let mut w = make_window();
        let m = sample_model("wqiy", 4, true);
        w.set_model(&m).unwrap();
        w.show_at(80, 80).unwrap();
        let hits = w.frame().unwrap().hits.clone();
        assert_eq!(hits.len(), 5, "4 项 + NextPage");
        assert_eq!(hits[4].kind, HitKind::NextPage);

        // 点选第 2 项（页序号 1）。
        let (x, y) = center(&hits[1]);
        send_click(w.hwnd(), x, y);
        assert_eq!(w.poll_event(), Some(WindowEvent::Select(1)));
        assert_eq!(w.poll_event(), None);

        // 点第 1 项。
        let (x, y) = center(&hits[0]);
        send_click(w.hwnd(), x, y);
        assert_eq!(w.poll_event(), Some(WindowEvent::Select(0)));

        // 点可用右箭头 → NextPage；点禁用左箭头（不在 hits）→ 无事件。
        let (x, y) = center(&hits[4]);
        send_click(w.hwnd(), x, y);
        assert_eq!(w.poll_event(), Some(WindowEvent::NextPage));
        send_click(w.hwnd(), 4, 40);
        assert_eq!(w.poll_event(), None);

        // 滚轮：向下（-120）下一页，向上（+120）上一页。
        send_wheel(w.hwnd(), -120);
        assert_eq!(w.poll_event(), Some(WindowEvent::NextPage));
        send_wheel(w.hwnd(), 120);
        assert_eq!(w.poll_event(), Some(WindowEvent::PrevPage));
        send_wheel(w.hwnd(), 0);
        assert_eq!(w.poll_event(), None);

        // 点输入行空白处 → 无事件。
        send_click(w.hwnd(), 40, 8);
        assert_eq!(w.poll_event(), None);
    }

    #[test]
    fn right_click_queues_context_menu_at_cursor() {
        let mut w = make_window();
        let mut old = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut old);
            let _ = SetCursorPos(321, 234);
            SendMessageW(w.hwnd(), WM_RBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
            let mut actual = POINT::default();
            let _ = GetCursorPos(&mut actual);
            let _ = SetCursorPos(old.x, old.y);
            assert_eq!(
                w.poll_event(),
                Some(WindowEvent::ContextMenu(actual.x, actual.y))
            );
        }
        assert_eq!(w.poll_event(), None);
    }

    #[test]
    fn drag_emits_drag_to_and_drag_end_without_click() {
        let mut w = make_window();
        let m = sample_model("wqiy", 4, true);
        w.set_model(&m).unwrap();
        w.show_at(500, 400).unwrap();
        let hwnd = w.hwnd();
        let mut old = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut old);
        }
        let start_screen = (520, 410);
        unsafe {
            let _ = SetCursorPos(start_screen.0, start_screen.1);
        }
        let mut cur = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cur);
        }
        if (cur.x, cur.y) != start_screen {
            eprintln!("skip drag test: SetCursorPos unavailable ({cur:?})");
            return;
        }
        let lp_down = (10isize << 16) | 20;
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp_down)));
            let _ = SetCursorPos(start_screen.0 + 30, start_screen.1 + 20);
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(w.poll_event(), Some(WindowEvent::DragTo(530, 420)));
        unsafe {
            let _ = SetCursorPos(start_screen.0 + 45, start_screen.1 + 28);
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(w.poll_event(), Some(WindowEvent::DragTo(545, 428)));
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(
            w.poll_event(),
            Some(WindowEvent::DragEnd {
                left: 545,
                top: 428
            })
        );
        assert_eq!(w.poll_event(), None, "拖动不应再产生点选");

        // 小于阈值（<=3px）的抖动仍按按下位置点选（第 1 项）。
        let hits = w.frame().unwrap().hits.clone();
        let (hx, hy) = center(&hits[0]);
        unsafe {
            let _ = SetCursorPos(start_screen.0, start_screen.1);
            let lp = ((hy as isize) << 16) | ((hx as isize) & 0xFFFF);
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp)));
            let _ = SetCursorPos(start_screen.0 + 2, start_screen.1 + 1);
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(w.poll_event(), Some(WindowEvent::Select(0)));
        assert_eq!(w.poll_event(), None);
        unsafe {
            let _ = SetCursorPos(old.x, old.y);
        }
    }

    #[test]
    fn event_handler_is_invoked_synchronously() {
        let mut w = make_window();
        let m = sample_model("nihao", 3, false);
        let calls: Rc<RefCell<Vec<WindowEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let calls2 = calls.clone();
        w.set_event_handler(Some(Rc::new(move |ev| calls2.borrow_mut().push(ev))));
        w.set_model(&m).unwrap();
        w.show_at(10, 10).unwrap();
        let hits = w.frame().unwrap().hits.clone();
        let (x, y) = center(&hits[2]);
        send_click(w.hwnd(), x, y);
        assert_eq!(*calls.borrow(), vec![WindowEvent::Select(2)]);
        // 设置处理器时事件不入队列。
        assert_eq!(w.poll_event(), None);
    }

    #[test]
    fn dpi_changed_and_display_change_messages_apply_on_pump() {
        let mut w = make_window();
        let m = sample_model("wqiy", 4, false);
        w.set_model(&m).unwrap();
        w.show_at(100, 100).unwrap();
        let (w96, _) = w.size();
        let s0 = w.stats();

        // 模拟系统发 WM_DPICHANGED（144 DPI + 建议矩形 150,140）。
        let suggested = RECT {
            left: 150,
            top: 140,
            right: 150 + w96,
            bottom: 140 + 56,
        };
        unsafe {
            SendMessageW(
                w.hwnd(),
                WM_DPICHANGED,
                Some(WPARAM((144usize << 16) | 144)),
                Some(LPARAM(&suggested as *const RECT as isize)),
            );
        }
        // 消息只记录，未直接改状态；pump_pending 应用。
        assert_eq!(w.dpi(), 96);
        let events = w.pump_pending();
        assert_eq!(events, vec![WindowEvent::DpiChanged(144)]);
        assert_eq!(w.dpi(), 144);
        assert_eq!(w.size().1, 84);
        assert_eq!(w.position(), (150, 140));
        assert!(w.is_visible());
        let s1 = w.stats();
        assert_eq!(s1.renders, s0.renders + 1, "DPI 变化重排重绘一次");
        assert!(s1.updates >= s0.updates + 2, "重绘提交 + 新位置提交");
        let rc = window_rect(w.hwnd()).unwrap();
        assert_eq!(rc, (150, 140, 150 + w.size().0, 140 + 84));
        // 再 pump 无事件。
        assert!(w.pump_pending().is_empty());

        // 建议矩形越界 → 夹到所在显示器工作区。
        let wild = RECT {
            left: 99999,
            top: 99999,
            right: 99999 + 300,
            bottom: 99999 + 60,
        };
        unsafe {
            SendMessageW(
                w.hwnd(),
                WM_DPICHANGED,
                Some(WPARAM((120usize << 16) | 120)),
                Some(LPARAM(&wild as *const RECT as isize)),
            );
        }
        let ev = w.pump_pending();
        assert_eq!(ev, vec![WindowEvent::DpiChanged(120)]);
        assert_eq!(w.dpi(), 120);
        let work = crate::placement::work_area_for_rect(wild);
        let (px, py) = w.position();
        assert!(px + w.size().0 <= work.right && py + w.size().1 <= work.bottom);
        assert!(px >= work.left && py >= work.top);

        // WM_DISPLAYCHANGE → 产生 DisplayChanged。
        unsafe {
            SendMessageW(w.hwnd(), WM_DISPLAYCHANGE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(w.pump_pending(), vec![WindowEvent::DisplayChanged]);
        assert!(w.pump_pending().is_empty());
    }
}
