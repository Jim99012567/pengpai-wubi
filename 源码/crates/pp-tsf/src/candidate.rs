//! T2.6 候选窗 UI 控制（`pp-tsf` 侧）：把引擎输出同步到 `pp_ui::CandidateWindow`，
//! 负责显示/隐藏时机、光标矩形定位（`ITfContextView::GetTextExt` → `GetGUIThreadInfo` 回退）、
//! 上下翻转/工作区夹取/多屏 DPI、鼠标点选（换算为当前页数字键事件）与滚轮翻页
//! （换算为 PgUp/PgDn 事件），复用与键盘相同的引擎/编辑会话路径。

use crate::factory::ObjectGuard;
use crate::text_service::{dispatch_edit, now_secs, State};
use crate::trace;
use pp_core::{vk, EngineOutput, InputEvent, KeyEvent, Modifiers};
use pp_ui::{
    dpi_for_rect, pinned_popup_position, place_popup, popup_config_pos, work_area_for_rect,
    CandidateBar, CandidateWindow, Theme, WindowEvent,
};
use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::rc::{Rc, Weak};
use windows::core::{implement, Ref, Result as WinResult, BOOL};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext, ITfEditSession,
    ITfEditSession_Impl, TF_DEFAULT_SELECTION, TF_ES_ASYNCDONTCARE, TF_ES_READ, TF_ES_SYNC,
    TF_SELECTION, TF_SELECTIONSTYLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCaretPos, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
};

/// 候选窗与光标矩形的垂直间距（物理像素）。
const POPUP_GAP: i32 = 2;

/// T4.4：挂起的候选窗刷新内容（按键线程写入最新一份；消息循环中合并应用）。
pub(crate) enum PendingUiRefresh {
    Show {
        bar: CandidateBar,
        anchor: RECT,
        /// 仅当所用锚点是主屏左上兜底（同步/异步/GUI/上次锚点全缺失）时，界面线程再试一次
        /// 同步探测；正常路径不额外请求编辑会话（避免每键重复探测拖慢热路径）。
        retry_anchor: bool,
    },
    Hide,
}

/// 每个 `TextService` 实例的候选窗 UI 状态。
pub(crate) struct CandidateUi {
    pub(crate) window: CandidateWindow,
    /// 最近一次使用的锚点矩形（GetTextExt 与 GUI 光标都取不到时回退）。
    pub(crate) last_anchor: Option<RECT>,
    /// 当前显示模型的候选项数（鼠标点选越界保护）。
    pub(crate) page_items: usize,
}

impl CandidateUi {
    fn new(window: CandidateWindow) -> Self {
        Self {
            window,
            last_anchor: None,
            page_items: 0,
        }
    }
}

/// 鼠标触发的 Update/Commit 不需要宿主终止组合回调（Start 组合仍由键盘路径的
/// `TextService` sink 承接；窗口仅在已有组合时显示，鼠标操作不会产生新 Start）。
#[implement(ITfCompositionSink)]
pub(crate) struct UiCompositionSink {
    _guard: ObjectGuard,
}

impl UiCompositionSink {
    pub(crate) fn new() -> Self {
        Self {
            _guard: ObjectGuard::new(),
        }
    }
}

impl ITfCompositionSink_Impl for UiCompositionSink_Impl {
    fn OnCompositionTerminated(
        &self,
        _ecwrite: u32,
        _pcomposition: Ref<'_, ITfComposition>,
    ) -> WinResult<()> {
        Ok(())
    }
}

/// 同步只读编辑会话探测当前选区/组合光标矩形：`ITfContextView::GetTextExt`。
#[implement(ITfEditSession)]
struct CaretProbe {
    ctx: ITfContext,
    out: Rc<Cell<Option<RECT>>>,
    _guard: ObjectGuard,
}

impl ITfEditSession_Impl for CaretProbe_Impl {
    fn DoEditSession(&self, ec: u32) -> WinResult<()> {
        ffi_catch_com!({
            self.out.set(caret_rect_in_session(ec, &self.ctx));
            Ok(())
        })
    }
}

/// 在给定编辑会话中探测光标矩形（`GetTextExt`，屏幕坐标）。
fn caret_rect_in_session(ec: u32, ctx: &ITfContext) -> Option<RECT> {
    let mut found: Option<RECT> = None;
    unsafe {
        if let Ok(view) = ctx.GetActiveView() {
            let mut sel = [TF_SELECTION {
                range: ManuallyDrop::new(None),
                style: TF_SELECTIONSTYLE::default(),
            }];
            let mut fetched = 0u32;
            if ctx
                .GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched)
                .is_ok()
                && fetched > 0
            {
                if let Some(range) = (*sel[0].range).as_ref() {
                    let mut rc = RECT::default();
                    let mut clipped = BOOL(0);
                    if view.GetTextExt(ec, range, &mut rc, &mut clipped).is_ok()
                        && rc.right > rc.left
                        && rc.bottom > rc.top
                    {
                        found = Some(rc);
                    }
                }
                ManuallyDrop::drop(&mut sel[0].range);
            }
        }
    }
    found
}

/// 通过只读同步编辑会话取光标矩形（失败返回 `None`，由调用方回退异步探测/GUI 光标/上次位置）。
fn caret_rect_via_tsf(ctx: &ITfContext, tid: u32) -> Option<RECT> {
    let out = Rc::new(Cell::new(None));
    let session: ITfEditSession = CaretProbe {
        ctx: ctx.clone(),
        out: out.clone(),
        _guard: ObjectGuard::new(),
    }
    .into();
    match unsafe { ctx.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READ) } {
        Ok(hr) => {
            if hr.ok().is_ok() {
                out.get()
            } else {
                None
            }
        }
        Err(_) => None,
    }
}

/// 异步只读编辑会话探测光标矩形：Chromium/Electron 等宿主可能拒绝同步只读会话或返回
/// `TF_S_ASYNC`，此时在 TSF 稍后回调的 `DoEditSession`（仍在 UI 线程）取得真实光标矩形并重定位候选窗。
#[implement(ITfEditSession)]
struct AsyncCaretProbe {
    st: Weak<State>,
    ctx: ITfContext,
    _guard: ObjectGuard,
}

impl ITfEditSession_Impl for AsyncCaretProbe_Impl {
    fn DoEditSession(&self, ec: u32) -> WinResult<()> {
        ffi_catch_com!({
            let rect = caret_rect_in_session(ec, &self.ctx);
            if let Some(st) = self.st.upgrade() {
                st.anchor_probe_inflight.set(false);
                if let Some(rc) = rect {
                    apply_async_anchor(&st, rc);
                }
            }
            Ok(())
        })
    }
}

fn request_async_anchor(st: &Rc<State>, ctx: &ITfContext) {
    // 新组合首键（last=None）立即探测；同一次组合内每键只做同步路径，异步兜底按 100ms 节流。
    // 避免 Chromium/TestStore 等每键都排队一次编辑会话把热路径拖慢（t44 P50）。
    let now = std::time::Instant::now();
    if let Some(t) = *st.anchor_probe_last.borrow() {
        if now.duration_since(t).as_millis() < 100 {
            return;
        }
    }
    if st.anchor_probe_inflight.replace(true) {
        return;
    }
    *st.anchor_probe_last.borrow_mut() = Some(now);
    let session: ITfEditSession = AsyncCaretProbe {
        st: Rc::downgrade(st),
        ctx: ctx.clone(),
        _guard: ObjectGuard::new(),
    }
    .into();
    let res =
        unsafe { ctx.RequestEditSession(st.tid.get(), &session, TF_ES_ASYNCDONTCARE | TF_ES_READ) };
    if res.is_err() {
        st.anchor_probe_inflight.set(false);
        trace::trace!("ui async anchor request failed");
    }
}

/// 异步探测到光标矩形：缓存并（候选窗可见时）立即重定位；未显示的第一帧更新挂起锚点。
fn apply_async_anchor(st: &Rc<State>, rect: RECT) {
    *st.async_anchor.borrow_mut() = Some(rect);
    if !st.has_composition() {
        return;
    }
    if let Some(PendingUiRefresh::Show {
        anchor,
        retry_anchor,
        ..
    }) = st.ui_pending.borrow_mut().as_mut()
    {
        *anchor = rect;
        *retry_anchor = false;
    }
    if st.ui_disabled.get() {
        return;
    }
    let Some(mut ui) = st.ui.borrow_mut().take() else {
        return;
    };
    let visible = ui.window.is_visible();
    if visible {
        place_and_show(st, &mut ui, rect);
    }
    ui.last_anchor = Some(rect);
    *st.ui.borrow_mut() = Some(ui);
}

/// 回退：GUI 线程光标矩形（`GetGUIThreadInfo().rcCaret` / `GetCaretPos`，屏幕坐标）。
/// 先查当前线程，再查前台窗口线程；Chromium 自绘光标时可能都取不到（由异步 TSF 探测兜底）。
fn gui_caret_rect() -> Option<RECT> {
    unsafe fn caret_of_thread(tid: u32) -> Option<RECT> {
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut info).is_ok()
            && info.rcCaret.right > info.rcCaret.left
            && info.rcCaret.bottom > info.rcCaret.top
        {
            return Some(info.rcCaret);
        }
        None
    }
    unsafe {
        let cur = GetCurrentThreadId();
        if let Some(rc) = caret_of_thread(cur) {
            return Some(rc);
        }
        let fg = GetForegroundWindow();
        if !fg.0.is_null() {
            let mut fg_pid = 0u32;
            let fg_tid = GetWindowThreadProcessId(fg, Some(&mut fg_pid));
            if fg_tid != 0 && fg_tid != cur {
                if let Some(rc) = caret_of_thread(fg_tid) {
                    return Some(rc);
                }
            }
        }
        let hwnd = GetFocus();
        let mut pt = POINT::default();
        if GetCaretPos(&mut pt).is_ok()
            && !hwnd.0.is_null()
            && ClientToScreen(hwnd, &mut pt).as_bool()
        {
            return Some(RECT {
                left: pt.x,
                top: pt.y,
                right: pt.x + 1,
                bottom: pt.y + 18,
            });
        }
        None
    }
}

fn primary_fallback_anchor() -> RECT {
    let work = work_area_for_rect(RECT {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    });
    RECT {
        left: work.left + 16,
        top: work.top + 16,
        right: work.left + 16,
        bottom: work.top + 16,
    }
}

/// 当前焦点上下文；缺失时回退最近一次按键上下文（语言栏/状态条/鼠标回调共用）。
pub(crate) fn current_context(st: &State) -> Option<ITfContext> {
    st.focus_ctx
        .borrow()
        .clone()
        .or_else(|| st.last_ctx.borrow().clone())
}

/// 取锚点矩形：TSF `GetTextExt` → 异步探测缓存 → GUI 线程光标 → 上次锚点 → 主屏工作区左上角兜底。
/// 同步探测失败时发起异步只读编辑会话探测（结果到达后 `apply_async_anchor` 重定位）。
fn anchor_rect(st: &Rc<State>, ctx: &ITfContext) -> (RECT, bool) {
    if let Some(rc) = caret_rect_via_tsf(ctx, st.tid.get()) {
        return (rc, false);
    }
    request_async_anchor(st, ctx);
    let cached = *st.async_anchor.borrow();
    let last = st.ui.borrow().as_ref().and_then(|u| u.last_anchor);
    if let Some(rc) = cached.or_else(gui_caret_rect).or(last) {
        return (rc, false);
    }
    (primary_fallback_anchor(), true)
}

/// 创建候选窗并安装事件处理器（懒创建；失败后本实例禁用 UI，不再重试/崩溃）。
fn create_ui(st: &Rc<State>) -> Option<CandidateUi> {
    let theme = Theme::from_config(st.engine.borrow().config());
    let mut window = match CandidateWindow::new(theme) {
        Ok(w) => w,
        Err(e) => {
            trace::trace!("ui create failed svc={} err={e}", st.svc_id);
            st.ui_disabled.set(true);
            return None;
        }
    };
    let weak = Rc::downgrade(st);
    window.set_event_handler(Some(Rc::new(move |ev| {
        if let Some(st) = weak.upgrade() {
            on_window_event(&st, ev);
        }
    })));
    Some(CandidateUi::new(window))
}

/// 按锚点/工作区/DPI 定位并显示（或更新）候选窗。
///
/// 位置规则：`candidate.x/y` 都非空 → 固定位置（`pinned_popup_position`，夹回所在显示器工作区）；
/// 否则光标跟随（`place_popup`）。DPI：`candidate.hidpi=true` 取锚点所在显示器有效 DPI，
/// 否则固定 96 DPI。
fn place_and_show(st: &Rc<State>, ui: &mut CandidateUi, anchor: RECT) {
    let (pin_x, pin_y, hidpi) = {
        let cfg = st.config.borrow();
        let c = cfg.config();
        (c.candidate.x, c.candidate.y, c.candidate.hidpi)
    };
    let dpi = if hidpi { dpi_for_rect(anchor) } else { 96 };
    let probe = match (pin_x, pin_y) {
        (Some(lx), Some(ly)) => {
            let s = dpi as f32 / 96.0;
            let px = (lx as f32 * s).round() as i32;
            let py = (ly as f32 * s).round() as i32;
            RECT {
                left: px,
                top: py,
                right: px + 1,
                bottom: py + 1,
            }
        }
        _ => anchor,
    };
    let work = work_area_for_rect(probe);
    let w = &mut ui.window;
    let _ = w.pump_pending();
    let _ = w.set_dpi(dpi);
    let _ = w.set_max_width(work.right - work.left);
    let size = w.size();
    let (x, y) = pinned_popup_position(pin_x, pin_y, size, dpi)
        .unwrap_or_else(|| place_popup(anchor, size, work, POPUP_GAP));
    if let Err(e) = w.show_at(x, y) {
        trace::trace!("ui show failed svc={} err={e}", st.svc_id);
        return;
    }
    ui.last_anchor = Some(anchor);
}

/// 每次引擎/编辑会话事件后刷新候选窗：组合态且有候选显示/更新；否则隐藏。
pub(crate) fn refresh_ui(st: &Rc<State>, ctx: &ITfContext, out: &EngineOutput) {
    let show = out.composition.is_some() && !out.candidates.items.is_empty() && out.mode.chinese;
    if !show {
        hide_ui(st, "no-candidates");
        return;
    }
    if st.ui_disabled.get() {
        return;
    }
    let Some(comp) = out.composition.as_ref() else {
        hide_ui(st, "no-candidates");
        return;
    };
    let show_hint = st.engine.borrow().config().candidate.show_hint;
    let bar = CandidateBar::from_page(&comp.text, Some(comp.caret), &out.candidates, show_hint);
    let (anchor, retry_anchor) = anchor_rect(st, ctx);
    let existing = st.ui.borrow_mut().take();
    let ui = match existing {
        Some(u) => u,
        None => {
            // 先在无 UI 借用状态下创建窗口（创建过程可能派发窗口消息）；首帧重排/绘制/显示同样
            // 走异步消息（冷首键不再含 ~4 ms 绘制与首显，按 docs/perf-final.md 拆分计量）。
            let Some(created) = create_ui(st) else {
                return;
            };
            *st.ui_pending.borrow_mut() = Some(PendingUiRefresh::Show {
                bar,
                anchor,
                retry_anchor,
            });
            let posted = created.window.post_refresh();
            *st.ui.borrow_mut() = Some(created);
            if !posted {
                apply_pending_ui(st);
            }
            return;
        }
    };
    // T4.4：热路径不同步重排/绘制/提交（GDI 绘制+UpdateLayeredWindow 约 0.75 ms，含首显 ShowWindow
    // 尖峰）；把最新模型与锚点挂起并投递 `WM_APP+1`，由窗口过程在消息循环中合并应用（多次按键
    // 只画最后一帧，绘制帧预算仍 ≤16 ms 见 docs/perf-final.md）。
    *st.ui_pending.borrow_mut() = Some(PendingUiRefresh::Show {
        bar,
        anchor,
        retry_anchor,
    });
    if !ui.window.post_refresh() {
        // 投递失败（窗口已销毁等）：同步兜底应用。
        *st.ui.borrow_mut() = Some(ui);
        apply_pending_ui(st);
        return;
    }
    *st.ui.borrow_mut() = Some(ui);
}

/// 在窗口过程（`WindowEvent::Refresh`）中应用挂起的最新候选模型：重排 → 重绘 → 定位/显示。
fn apply_pending_ui(st: &Rc<State>) {
    let Some(mut ui) = st.ui.borrow_mut().take() else {
        let _ = st.ui_pending.borrow_mut().take();
        return;
    };
    let Some(p) = st.ui_pending.borrow_mut().take() else {
        *st.ui.borrow_mut() = Some(ui);
        return;
    };
    match p {
        PendingUiRefresh::Show {
            bar,
            anchor,
            retry_anchor,
        } => {
            ui.page_items = bar.items.len();
            let _ = ui.window.set_model(&bar);
            // 仅当按键回调内所有锚点来源均失败（落到主屏左上兜底）时，窗口过程再尝试一次同步只读
            // 会话（已离开 OnKeyDown 回调，Chromium/Electron 此时通常可成功）；正常每键不重复探测。
            let mut show_anchor = anchor;
            if retry_anchor && st.has_composition() {
                if let Some(ctx) = st.last_ctx.borrow().clone() {
                    if let Some(rc) = caret_rect_via_tsf(&ctx, st.tid.get()) {
                        show_anchor = rc;
                        *st.async_anchor.borrow_mut() = Some(rc);
                    }
                }
            }
            place_and_show(st, &mut ui, show_anchor);
        }
        PendingUiRefresh::Hide => {
            if ui.window.is_visible() {
                ui.window.hide();
            }
        }
    }
    *st.ui.borrow_mut() = Some(ui);
}

/// 隐藏候选窗（若存在且可见）；不销毁窗口（下次显示复用）。
/// T4.4：可见窗口的隐藏也走异步消息（`ShowWindow(SW_HIDE)` 实测 ~0.8 ms，避免空格提交等按键阻塞）。
pub(crate) fn hide_ui(st: &State, _reason: &str) {
    let mut slot = st.ui.borrow_mut();
    let Some(ui) = slot.as_mut() else {
        // 从未创建窗口：丢弃尚未应用的异步刷新，避免后续误显示。
        let _ = st.ui_pending.borrow_mut().take();
        return;
    };
    if !ui.window.is_visible() {
        let _ = st.ui_pending.borrow_mut().take();
        return;
    }
    {
        let mut pending = st.ui_pending.borrow_mut();
        // 已有挂起隐藏（如切英文触发 compartment-english 后同键提交又调 no-candidates）时保持幂等。
        if matches!(pending.as_ref(), Some(PendingUiRefresh::Hide)) {
            return;
        }
        *pending = Some(PendingUiRefresh::Hide);
    }
    if !ui.window.post_refresh() {
        // 投递失败（窗口已销毁等）：同步兜底隐藏。
        let _ = st.ui_pending.borrow_mut().take();
        ui.window.hide();
    }
}

/// 显示器配置变化：仍在组合态时重取光标矩形并重定位（DPI 变化由 `pump_pending` 重排）。
fn reanchor_ui(st: &Rc<State>, ctx: &ITfContext) {
    if !st.has_composition() {
        return;
    }
    let Some(mut ui) = st.ui.borrow_mut().take() else {
        return;
    };
    let (anchor, _) = anchor_rect(st, ctx);
    place_and_show(st, &mut ui, anchor);
    *st.ui.borrow_mut() = Some(ui);
}

/// 鼠标点选当前页第 `idx` 项（0 起）→ 合成数字键（`1+idx`）走与键盘相同的引擎/编辑会话路径。
fn select_item(st: &Rc<State>, ctx: &ITfContext, idx: usize) {
    if !st.has_composition() {
        return;
    }
    if let Some(reason) = st.block_reason(ctx) {
        trace::trace!(
            "ui select blocked svc={} idx={idx} reason={reason}",
            st.svc_id
        );
        hide_ui(st, "blocked");
        return;
    }
    let page_items = st.ui.borrow().as_ref().map(|u| u.page_items).unwrap_or(0);
    if idx >= page_items || idx > 8 {
        trace::trace!(
            "ui select ignored svc={} idx={idx} page_items={page_items}",
            st.svc_id
        );
        return;
    }
    let digit = (b'1' + idx as u8) as char;
    let ke = KeyEvent::new(
        Some(digit),
        vk::DIGIT0 + 1 + idx as u32,
        Modifiers::NONE,
        false,
    );
    let calc = st.calc_event(&InputEvent::Key(ke), true, now_secs());
    let sink: ITfCompositionSink = UiCompositionSink::new().into();
    let _ = dispatch_edit(st, ctx, calc, sink, "UISelect");
}

/// 滚轮/箭头翻页：合成 PgUp/PgDn 键事件（`next=false` 上一页）。
fn page_turn(st: &Rc<State>, ctx: &ITfContext, next: bool) {
    if !st.has_composition() {
        return;
    }
    if let Some(reason) = st.block_reason(ctx) {
        trace::trace!(
            "ui page blocked svc={} next={} reason={reason}",
            st.svc_id,
            u8::from(next)
        );
        return;
    }
    let vk_code = if next { vk::NEXT } else { vk::PRIOR };
    let ke = KeyEvent::new(None, vk_code, Modifiers::NONE, false);
    let calc = st.calc_event(&InputEvent::Key(ke), true, now_secs());
    let sink: ITfCompositionSink = UiCompositionSink::new().into();
    let _ = dispatch_edit(st, ctx, calc, sink, "UIPage");
}

/// 窗口交互/环境事件（由 `CandidateWindow` 的窗口过程在消息循环中同步回调）。
pub(crate) fn on_window_event(st: &Rc<State>, ev: WindowEvent) {
    match ev {
        WindowEvent::DpiChanged(_) => {}
        WindowEvent::DisplayChanged => {
            if let Some(ctx) = current_context(st) {
                reanchor_ui(st, &ctx);
            }
        }
        WindowEvent::DragTo(x, y) => {
            let taken = st.ui.borrow_mut().take();
            if let Some(mut ui) = taken {
                let _ = ui.window.move_to(x, y);
                *st.ui.borrow_mut() = Some(ui);
            }
        }
        WindowEvent::DragEnd { left, top } => {
            let info = st
                .ui
                .borrow()
                .as_ref()
                .map(|u| (u.window.size(), u.window.dpi()));
            let Some((size, dpi)) = info else {
                return;
            };
            let rect = RECT {
                left,
                top,
                right: left + size.0,
                bottom: top + size.1,
            };
            let work = work_area_for_rect(rect);
            let max_x = (work.right - size.0).max(work.left);
            let max_y = (work.bottom - size.1).max(work.top);
            let left = left.clamp(work.left, max_x);
            let top = top.clamp(work.top, max_y);
            let (lx, ly) = popup_config_pos(left, top, dpi);
            let _ = st
                .config
                .borrow_mut()
                .save_candidate_pos(Some(lx), Some(ly));
            let taken = st.ui.borrow_mut().take();
            if let Some(mut ui) = taken {
                let _ = ui.window.move_to(left, top);
                ui.last_anchor = Some(RECT {
                    left,
                    top,
                    right: left + size.0,
                    bottom: top + size.1,
                });
                *st.ui.borrow_mut() = Some(ui);
            }
        }
        WindowEvent::Refresh => apply_pending_ui(st),
        WindowEvent::Select(idx) => {
            if let Some(ctx) = current_context(st) {
                select_item(st, &ctx, idx);
            }
        }
        WindowEvent::PrevPage => {
            if let Some(ctx) = current_context(st) {
                page_turn(st, &ctx, false);
            }
        }
        WindowEvent::NextPage => {
            if let Some(ctx) = current_context(st) {
                page_turn(st, &ctx, true);
            }
        }
        WindowEvent::ContextMenu(x, y) => {
            let hwnd = st.ui.borrow().as_ref().map(|ui| ui.window.hwnd());
            crate::langbar::show_context_menu(st, x, y, hwnd, "CandidateMenu");
        }
    }
}

/// 配置重载后把新主题（字体族/字号）应用到已存在的候选窗。
pub(crate) fn apply_theme_from_config(st: &State) {
    let theme = Theme::from_config(st.engine.borrow().config());
    let mut slot = st.ui.borrow_mut();
    if let Some(ui) = slot.as_mut() {
        let _ = ui.window.set_theme(theme);
    }
}

/// 配置重载后按新位置/DPI 规则（`candidate.x/y/hidpi`）立即重定位正在显示的候选窗。
pub(crate) fn reposition_after_config(st: &State) {
    if !st.has_composition() {
        return;
    }
    let Some(st_rc) = st.weak().upgrade() else {
        return;
    };
    if let Some(ctx) = current_context(st) {
        reanchor_ui(&st_rc, &ctx);
    }
}

/// 供 `text_service` 在失焦/反激活/重置时清理 UI 引用（销毁窗口；下次激活重建）。
pub(crate) fn drop_ui(st: &State) {
    let _ = st.ui_pending.borrow_mut().take();
    let _ = st.ui.borrow_mut().take();
}
