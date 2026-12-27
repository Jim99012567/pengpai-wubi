//! 编辑会话封装（T2.4）：同步优先、`TF_E_SYNCHRONOUS` 时降级异步；组合串显示属性与光标回退。
//!
//! - `request_edit`：先 `TF_ES_SYNC | TF_ES_READWRITE`（按键处理路径期望同步成功）；若 TSF 返回
//!   `TF_E_SYNCHRONOUS`（宿主不允许同步锁，如 Word 类文本存储 / 正在回调中），改用
//!   `TF_ES_ASYNC | TF_ES_READWRITE` 重试：TSF 排队并返回 `TF_S_ASYNC`（`AsyncPending`），调用方按
//!   op 乐观更新组合逻辑状态，待 TSF 之后在 `DoEditSession` 执行；失败时回滚引擎输入与宿主组合；
//! - `request_edit_sync`：仅同步（失焦提交等离开旧上下文的场景不排队异步）；
//! - `apply_edit`：`Start/Update/Commit/Insert/Cancel` 的具体文档操作：
//!   - 开始/更新：`StartComposition` → `SetText(raw)` → 设置 `GUID_PROP_ATTRIBUTE`（下划线 atom）与
//!     `GUID_PROP_LANGID` → 选区折叠到组合串末尾；
//!   - 提交：先清除显示属性 → `SetText(final)` → `EndComposition` → **显式把选区折叠到提交文本末尾**
//!     （`caret_back>0` 时则回退 `caret_back` 个 UTF-16 单元，标点自动配对 `（）` 等）→ 可选立即开启
//!     下一段组合（`then`）；不能依赖宿主在 `EndComposition` 后自动推进光标：Win11 打包记事本等
//!     原生 RichEdit 宿主会把光标留在提交范围起点，导致下一次提交插到前面（“我们”→“们我”）；
//!   - 直接插入（空闲标点/全角空格）：`InsertTextAtSelection` + 同样的 `caret_back`；
//!   - 取消：清除显示属性 → `SetText("")` → `EndComposition`；
//!   - 任一失败：`rollback_failed_edit` 清除残留组合/属性并复位引擎输入（状态与宿主文档保持一致）。

use crate::factory::ObjectGuard;
use crate::text_service::{EditOp, State};
use crate::trace;
use pp_installer::ids::LANGID_ZH_CN;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use windows::core::{implement, Interface, Result, BOOL, HRESULT};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_I4};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_LEFT,
};
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfContext, ITfContextComposition, ITfEditSession,
    ITfEditSession_Impl, ITfInsertAtSelection, ITfRange, GUID_PROP_ATTRIBUTE, GUID_PROP_LANGID,
    INSERT_TEXT_AT_SELECTION_FLAGS, TF_AE_NONE, TF_ANCHOR_END, TF_ANCHOR_START, TF_ES_ASYNC,
    TF_ES_READWRITE, TF_ES_SYNC, TF_E_SYNCHRONOUS, TF_IAS_QUERYONLY, TF_SELECTION,
    TF_SELECTIONSTYLE, TF_S_ASYNC,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// `request_edit*` 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestStatus {
    /// 同步执行完成（`DoEditSession` 已在本调用内运行并成功）。
    SyncDone,
    /// TSF 接受异步排队（`TF_S_ASYNC`）：稍后执行 `DoEditSession`。
    AsyncPending,
    /// 请求/执行失败（若编辑会话运行过，已由 `DoEditSession` 内回滚）。
    Failed,
}

fn variant_i4(value: i32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    var
}

pub(crate) fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[implement(ITfEditSession)]
struct EditSession {
    st: Rc<State>,
    ctx: ITfContext,
    op: EditOp,
    sink: ITfCompositionSink,
    generation: u64,
    _guard: ObjectGuard,
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        ffi_catch_com!({
            // H-07：异步会话延迟执行前必须仍属于同一代次/上下文；旧会话只安全丢弃，
            // 不得改/清当前新组合（包括不触发 rollback）。
            if !self.st.edit_session_valid(self.generation, &self.ctx) {
                trace::trace!(
                    "DoEditSession stale svc={} op={} gen={} cur={}",
                    self.st.svc_id,
                    self.op.label(),
                    self.generation,
                    self.st.edit_session_generation()
                );
                return Ok(());
            }
            let comp_present = self.st.composition.borrow().is_some();
            let owned = composition_in_ctx(&self.st, &self.ctx);
            let comp_ok = match &self.op {
                EditOp::Start { .. } | EditOp::Insert { .. } => true,
                EditOp::Update(_) | EditOp::Commit { .. } => owned,
                EditOp::Cancel => !comp_present || owned,
            };
            if !comp_ok {
                trace::trace!(
                    "DoEditSession stale-composition svc={} op={} gen={} present={} owned={}",
                    self.st.svc_id,
                    self.op.label(),
                    self.generation,
                    u8::from(comp_present),
                    u8::from(owned)
                );
                return Ok(());
            }
            let r = apply_edit(&self.st, ec, &self.ctx, &self.op, &self.sink);
            if let Err(e) = &r {
                trace::trace!(
                    "DoEditSession failed svc={} op={} {e:?}",
                    self.st.svc_id,
                    self.op.label()
                );
                rollback_failed_edit(&self.st, ec, &self.ctx, self.generation);
            }
            r
        })
    }
}

fn composition_in_ctx(st: &State, ctx: &ITfContext) -> bool {
    let comp = st.composition.borrow();
    let Some(comp) = comp.as_ref() else {
        return false;
    };
    unsafe {
        comp.GetRange()
            .ok()
            .and_then(|r| r.GetContext().ok())
            .is_some_and(|c| c.as_raw() == ctx.as_raw())
    }
}

/// M-02：失焦/切换/反激活/阻止场景同步提交或取消失败后，独立排队的旧上下文收尾会话。
/// 它持有旧组合与旧 ctx 的 COM 引用，不依赖/不修改 State 已切换到新上下文的全局组合。
/// M-02：DeferredEdit 被释放（执行完成/TSF 丢弃队列）时移除在飞键，避免旧键长期阻塞后续排队。
struct DeferredPendingGuard {
    st: Rc<State>,
    key: (usize, usize),
}

impl Drop for DeferredPendingGuard {
    fn drop(&mut self) {
        self.st.deferred_pending.borrow_mut().remove(&self.key);
    }
}

#[implement(ITfEditSession)]
struct DeferredEdit {
    st: Rc<State>,
    ctx: ITfContext,
    comp: ITfComposition,
    text: Option<String>, // Some=提交文本；None=取消并清空旧组合
    _pending: DeferredPendingGuard,
    _guard: ObjectGuard,
}

impl ITfEditSession_Impl for DeferredEdit_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        ffi_catch_com!({
            unsafe {
                let range = self.comp.GetRange()?;
                if !range_matches_ctx(&range, &self.ctx) {
                    trace::trace!(
                        "DeferredEdit: old composition no longer in ctx svc={}",
                        self.st.svc_id
                    );
                    return Ok(());
                }
                let kept = if self.text.is_some() {
                    range.Clone().ok()
                } else {
                    None
                };
                clear_display_attrs(&self.st, ec, &self.ctx, &range);
                let text_ok = match &self.text {
                    Some(t) => range.SetText(ec, 0, &utf16(t)),
                    None => range.SetText(ec, 0, &[]),
                };
                let end_ok = self.comp.EndComposition(ec);
                if text_ok.is_ok() && end_ok.is_ok() {
                    if let Some(kept) = kept.as_ref() {
                        move_caret_to_range_end(ec, &self.ctx, kept);
                    }
                }
                match (text_ok, end_ok) {
                    (Ok(()), Ok(())) => {
                        trace::trace!(
                            "DeferredEdit ok svc={} commit={}",
                            self.st.svc_id,
                            u8::from(self.text.is_some())
                        );
                        Ok(())
                    }
                    (Err(e), _) => {
                        trace::trace!("DeferredEdit SetText failed svc={} {e:?}", self.st.svc_id);
                        Err(e)
                    }
                    (_, Err(e)) => {
                        trace::trace!(
                            "DeferredEdit EndComposition failed svc={} {e:?}",
                            self.st.svc_id
                        );
                        Err(e)
                    }
                }
            }
        })
    }
}

/// 排队旧上下文的异步收尾；返回是否被 TSF 接受（接受后由 DeferredEdit 持有旧组合直至完成）。
fn queue_deferred(
    st: &Rc<State>,
    ctx: &ITfContext,
    comp: ITfComposition,
    text: Option<String>,
) -> bool {
    let key = (ctx.as_raw() as usize, comp.as_raw() as usize);
    if !st.deferred_pending.borrow_mut().insert(key) {
        trace::trace!(
            "DeferredEdit already pending svc={} ctx=0x{:x} comp=0x{:x}",
            st.svc_id,
            key.0,
            key.1
        );
        return true;
    }
    let pending = DeferredPendingGuard {
        st: st.clone(),
        key,
    };
    let sess: ITfEditSession = DeferredEdit {
        st: st.clone(),
        ctx: ctx.clone(),
        comp,
        text,
        _pending: pending,
        _guard: ObjectGuard::new(),
    }
    .into();
    match unsafe { ctx.RequestEditSession(st.tid.get(), &sess, TF_ES_ASYNC | TF_ES_READWRITE) } {
        Ok(_) => {
            trace::trace!(
                "DeferredEdit queued svc={} ctx=0x{:x}",
                st.svc_id,
                ctx.as_raw() as usize
            );
            true
        }
        Err(e) => {
            trace::trace!("DeferredEdit queue failed svc={} {e:?}", st.svc_id);
            false
        }
    }
}

/// M-02：旧上下文失焦/切换提交失败时排队异步提交（管理旧文档不丢字）。
pub(crate) fn request_deferred_commit(
    st: &Rc<State>,
    ctx: &ITfContext,
    comp: ITfComposition,
    text: String,
) -> bool {
    queue_deferred(st, ctx, comp, Some(text))
}

/// M-02：只读/禁用/password等阻止接管时同步取消失败，排队异步取消并清空旧组合。
pub(crate) fn request_deferred_cancel(
    st: &Rc<State>,
    ctx: &ITfContext,
    comp: ITfComposition,
) -> bool {
    queue_deferred(st, ctx, comp, None)
}

fn make_session(
    st: &Rc<State>,
    ctx: &ITfContext,
    op: &EditOp,
    sink: &ITfCompositionSink,
) -> ITfEditSession {
    let generation = st.begin_edit_request(ctx, op);
    EditSession {
        st: st.clone(),
        ctx: ctx.clone(),
        op: op.clone(),
        sink: sink.clone(),
        generation,
        _guard: ObjectGuard::new(),
    }
    .into()
}

/// 请求编辑会话：同步优先，遇到 `TF_E_SYNCHRONOUS` 降级 `TF_ES_ASYNC`。
pub(crate) fn request_edit(
    st: &Rc<State>,
    ctx: &ITfContext,
    op: EditOp,
    sink: ITfCompositionSink,
) -> RequestStatus {
    let tid = st.tid.get();
    let sync_session = make_session(st, ctx, &op, &sink);
    let sync_res =
        unsafe { ctx.RequestEditSession(tid, &sync_session, TF_ES_SYNC | TF_ES_READWRITE) };
    match classify_sync_result(&sync_res, &op, st.svc_id) {
        SyncOutcome::Async => RequestStatus::AsyncPending,
        SyncOutcome::Denied => request_async(st, ctx, op, sink),
        SyncOutcome::Done => RequestStatus::SyncDone,
        SyncOutcome::Failed => RequestStatus::Failed,
    }
}

/// 仅同步请求（失焦提交/反激活：不向即将离开的上下文排队异步会话）。
pub(crate) fn request_edit_sync(
    st: &Rc<State>,
    ctx: &ITfContext,
    op: EditOp,
    sink: ITfCompositionSink,
) -> RequestStatus {
    let tid = st.tid.get();
    let session = make_session(st, ctx, &op, &sink);
    let res = unsafe { ctx.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) };
    match res {
        Ok(hr) if hr == TF_S_ASYNC => RequestStatus::AsyncPending,
        Ok(hr) => {
            if hr.ok().is_ok() {
                RequestStatus::SyncDone
            } else {
                let e = hr.ok().err();
                trace::trace!(
                    "edit request svc={} op={} mode=sync-only failed hr={hr:?} err={e:?}",
                    st.svc_id,
                    op.label()
                );
                RequestStatus::Failed
            }
        }
        Err(e) => {
            trace::trace!(
                "edit request svc={} op={} mode=sync-only call failed {e:?}",
                st.svc_id,
                op.label()
            );
            RequestStatus::Failed
        }
    }
}

enum SyncOutcome {
    Done,
    Async,
    Denied,
    Failed,
}

fn classify_sync_result(res: &Result<HRESULT>, op: &EditOp, svc_id: u32) -> SyncOutcome {
    match res {
        // H-07：TF_S_ASYNC 是“已排队”，不是同步完成；不得按 SyncDone 推进调用方状态。
        Ok(hr) if *hr == TF_S_ASYNC => SyncOutcome::Async,
        Ok(hr) if *hr == TF_E_SYNCHRONOUS => SyncOutcome::Denied,
        Ok(hr) => match hr.ok() {
            Ok(()) => SyncOutcome::Done,
            Err(e) if e.code() == TF_E_SYNCHRONOUS => SyncOutcome::Denied,
            Err(e) => {
                trace::trace!(
                    "edit request svc={svc_id} op={} mode=sync failed hr={hr:?} err={e:?}",
                    op.label()
                );
                SyncOutcome::Failed
            }
        },
        Err(e) if e.code() == TF_E_SYNCHRONOUS => SyncOutcome::Denied,
        Err(e) => {
            trace::trace!(
                "edit request svc={svc_id} op={} mode=sync call failed {e:?}",
                op.label()
            );
            SyncOutcome::Failed
        }
    }
}

fn request_async(
    st: &Rc<State>,
    ctx: &ITfContext,
    op: EditOp,
    sink: ITfCompositionSink,
) -> RequestStatus {
    let tid = st.tid.get();
    let session = make_session(st, ctx, &op, &sink);
    let res = unsafe { ctx.RequestEditSession(tid, &session, TF_ES_ASYNC | TF_ES_READWRITE) };
    match res {
        Ok(hr) if hr == TF_S_ASYNC => RequestStatus::AsyncPending,
        Ok(hr) => match hr.ok() {
            Ok(()) => RequestStatus::SyncDone,
            Err(e) => {
                trace::trace!(
                    "edit request svc={} op={} mode=async failed hr={hr:?} err={e:?}",
                    st.svc_id,
                    op.label()
                );
                RequestStatus::Failed
            }
        },
        Err(e) => {
            trace::trace!(
                "edit request svc={} op={} mode=async call failed {e:?}",
                st.svc_id,
                op.label()
            );
            RequestStatus::Failed
        }
    }
}

/// 在 `ec` 下开启组合并写入初始原文 + 显示属性 + 选区到末尾。
fn range_matches_ctx(range: &ITfRange, ctx: &ITfContext) -> bool {
    unsafe {
        range
            .GetContext()
            .ok()
            .is_some_and(|c| c.as_raw() == ctx.as_raw())
    }
}

fn start_composition(
    st: &State,
    ec: u32,
    ctx: &ITfContext,
    raw: &str,
    sink: &ITfCompositionSink,
) -> Result<()> {
    if st.composition.borrow().is_some() {
        return Err(E_FAIL.into());
    }
    unsafe {
        let ias: ITfInsertAtSelection = ctx.cast()?;
        let range: ITfRange = ias.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &[])?;
        let comp_mgr: ITfContextComposition = ctx.cast()?;
        let composition = comp_mgr.StartComposition(ec, &range, sink)?;
        if let Err(e) = range.SetText(ec, 0, &utf16(raw)) {
            let _ = composition.EndComposition(ec);
            return Err(e);
        }
        *st.composition.borrow_mut() = Some(composition);
        st.note_composition_text(raw);
        apply_display_attrs(st, ec, ctx, &range);
        move_caret_to_range_end(ec, ctx, &range);
        Ok(())
    }
}

pub(crate) fn apply_edit(
    st: &State,
    ec: u32,
    ctx: &ITfContext,
    op: &EditOp,
    sink: &ITfCompositionSink,
) -> Result<()> {
    unsafe {
        match op {
            EditOp::Start { raw } => start_composition(st, ec, ctx, raw, sink),
            EditOp::Update(raw) => {
                let comp = st.composition.borrow().clone();
                let Some(comp) = comp else {
                    return Err(E_FAIL.into());
                };
                let range = comp.GetRange()?;
                if !range_matches_ctx(&range, ctx) {
                    return Err(E_FAIL.into());
                }
                range.SetText(ec, 0, &utf16(raw))?;
                apply_display_attrs(st, ec, ctx, &range);
                move_caret_to_range_end(ec, ctx, &range);
                st.note_composition_text(raw);
                Ok(())
            }
            EditOp::Commit {
                text,
                caret_back,
                then,
            } => {
                let comp = st.composition.borrow().clone();
                let Some(comp) = comp else {
                    return Err(E_FAIL.into());
                };
                let range = comp.GetRange()?;
                if !range_matches_ctx(&range, ctx) {
                    return Err(E_FAIL.into());
                }
                let _ = st.composition.borrow_mut().take();
                let kept = range.Clone().ok();
                clear_display_attrs(st, ec, ctx, &range);
                let r = range.SetText(ec, 0, &utf16(text));
                let end = comp.EndComposition(ec);
                st.note_composition_ended();
                r?;
                end?;
                if let Some(kept) = kept.as_ref() {
                    if *caret_back > 0 && then.is_none() && should_use_synthetic_left() {
                        // CUAS/Chromium 等宿主不持久化 TSF 光标回退（或下一键按 DOM 选区复位）：
                        // 先把 TSF 选区放到插入末尾，再向系统输入队列投递左方向键。
                        // 左键在本次 OnKeyDown 返回后处理，早于用户的下一次真实按键。
                        move_caret_to_range_end(ec, ctx, kept);
                        schedule_left_arrow(*caret_back);
                    } else if *caret_back > 0 {
                        move_caret_back(ec, ctx, kept, *caret_back);
                    } else {
                        // 提交后光标必须在插入文本之后，否则下一次提交会插到本次文本前面。
                        move_caret_to_range_end(ec, ctx, kept);
                    }
                }
                if let Some(raw) = then {
                    start_composition(st, ec, ctx, raw, sink)?;
                }
                Ok(())
            }
            EditOp::Insert { text, caret_back } => {
                let ias: ITfInsertAtSelection = ctx.cast()?;
                let range =
                    ias.InsertTextAtSelection(ec, INSERT_TEXT_AT_SELECTION_FLAGS(0), &utf16(text))?;
                if *caret_back > 0 {
                    if should_use_synthetic_left() {
                        move_caret_to_range_end(ec, ctx, &range);
                        schedule_left_arrow(*caret_back);
                    } else {
                        move_caret_back(ec, ctx, &range, *caret_back);
                    }
                } else {
                    // Win11 打包记事本等宿主不会自动推进插入后的光标，显式放到插入文本末尾。
                    move_caret_to_range_end(ec, ctx, &range);
                }
                Ok(())
            }
            EditOp::Cancel => {
                let comp = st.composition.borrow().clone();
                let Some(comp) = comp else {
                    st.note_composition_ended();
                    return Ok(());
                };
                if let Ok(range) = comp.GetRange() {
                    if !range_matches_ctx(&range, ctx) {
                        return Err(E_FAIL.into());
                    }
                    let _ = st.composition.borrow_mut().take();
                    clear_display_attrs(st, ec, ctx, &range);
                    let _ = range.SetText(ec, 0, &[]);
                }
                let _ = comp.EndComposition(ec);
                st.note_composition_ended();
                Ok(())
            }
        }
    }
}

/// 失败回滚（`DoEditSession` 内调用）：仅当前代次/上下文且组合属于该上下文时清理；
/// 旧会话或组合归属不确定时只记 trace，不触碰当前新组合/缓冲。
fn rollback_failed_edit(st: &State, ec: u32, ctx: &ITfContext, generation: u64) {
    if !st.edit_session_valid(generation, ctx) {
        trace::trace!("rollback skip stale svc={} gen={generation}", st.svc_id);
        return;
    }
    let comp = st.composition.borrow().clone();
    if let Some(comp) = comp {
        unsafe {
            if let Ok(range) = comp.GetRange() {
                if !range_matches_ctx(&range, ctx) {
                    trace::trace!("rollback skip foreign-composition svc={}", st.svc_id);
                    return;
                }
                let _ = st.composition.borrow_mut().take();
                clear_display_attrs(st, ec, ctx, &range);
                let _ = range.SetText(ec, 0, &[]);
            }
            let _ = comp.EndComposition(ec);
        }
    }
    st.rollback_edit_state();
}

/// 设置组合串显示属性（下划线 atom）与语言 ID（`GUID_PROP_LANGID`）；失败不阻塞组合。
pub(crate) fn apply_display_attrs(st: &State, ec: u32, ctx: &ITfContext, range: &ITfRange) {
    let atom = st.attr_atom.get();
    if atom != 0 {
        unsafe {
            if let Ok(prop) = ctx.GetProperty(&GUID_PROP_ATTRIBUTE) {
                let var = variant_i4(atom as i32);
                match prop.SetValue(ec, range, &var) {
                    Ok(()) => trace::trace!("edit attr set svc={} atom=0x{atom:08x}", st.svc_id),
                    Err(e) => {
                        trace::trace!("edit attr set failed svc={} {e:?}", st.svc_id)
                    }
                }
            }
        }
    }
    unsafe {
        if let Ok(prop) = ctx.GetProperty(&GUID_PROP_LANGID) {
            let var = variant_i4(i32::from(LANGID_ZH_CN));
            let _ = prop.SetValue(ec, range, &var);
        }
    }
}

/// 清除组合串显示属性（提交/取消/终止/回滚时）。
pub(crate) fn clear_display_attrs(_st: &State, ec: u32, ctx: &ITfContext, range: &ITfRange) {
    unsafe {
        if let Ok(prop) = ctx.GetProperty(&GUID_PROP_ATTRIBUTE) {
            let _ = prop.Clear(ec, range);
        }
    }
}

/// 选区折叠到 `range` 末尾（组合中光标保持在原文末尾）。
fn move_caret_to_range_end(ec: u32, ctx: &ITfContext, range: &ITfRange) {
    unsafe {
        if let Ok(sel) = range.Clone() {
            if sel.Collapse(ec, TF_ANCHOR_END).is_ok() {
                let _ = set_selection(ec, ctx, &sel);
            }
        }
    }
}

/// 把光标放到 `range` 结束位置往前 `n` 个 UTF-16 单元（自动配对 `（）` 等在括号内落点）。
/// 返回是否成功移动。
fn move_caret_back(ec: u32, ctx: &ITfContext, range: &ITfRange, n: u8) -> bool {
    unsafe {
        let Ok(sel) = range.Clone() else {
            return false;
        };
        if sel.Collapse(ec, TF_ANCHOR_END).is_err() {
            return false;
        }
        let mut moved = 0i32;
        if sel
            .ShiftStart(ec, -i32::from(n), &mut moved, std::ptr::null())
            .is_err()
        {
            return false;
        }
        if sel.Collapse(ec, TF_ANCHOR_START).is_err() {
            return false;
        }
        set_selection(ec, ctx, &sel).is_ok()
    }
}

/// 是否用合成 VK_LEFT 修正自动配对光标落点。
///
/// 发布版始终采用：先由宿主按普通插入把光标留在对末，再投递左方向键，避免依赖各 TSF 宿主
/// 对 `ITfContext::SetSelection` 的差异实现。测试/`test-overrides` 构建中默认同样启用；
/// `tsf-host` 的 store/自测模式通过 `PP_TSF_SYNTH_LEFT=0` 切回直接 TSF 选区回退，
/// 保证 store 直连自测可精确校验光标。
fn should_use_synthetic_left() -> bool {
    #[cfg(test)]
    {
        std::env::var("PP_TSF_SYNTH_LEFT").ok().as_deref() == Some("1")
    }
    #[cfg(all(not(test), feature = "test-overrides"))]
    {
        std::env::var("PP_TSF_SYNTH_LEFT").ok().as_deref() != Some("0")
    }
    #[cfg(not(any(test, feature = "test-overrides")))]
    {
        true
    }
}

/// 向系统输入队列投递 `n` 次左方向键（按下+抬起各一次），用于自动配对后把光标放进闭符号前。
fn inject_left_arrow(n: u8) -> bool {
    let mut all_ok = true;
    for _ in 0..n {
        let scan = unsafe { MapVirtualKeyW(u32::from(VK_LEFT.0), MAPVK_VK_TO_VSC) as u16 };
        let mk = |flags: KEYBD_EVENT_FLAGS| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(VK_LEFT.0),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [mk(KEYBD_EVENT_FLAGS(0)), mk(KEYEVENTF_KEYUP)];
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        all_ok &= sent == inputs.len() as u32;
    }
    trace::trace!("edit synthetic left n={} ok={}", n, all_ok);
    all_ok
}

/// 延后约 20ms 投递左方向键：必须等当前 TSF 编辑会话与宿主的组合提交完成后再注入，
/// 否则 WebView2/Chromium 可能在本轮 keydown 尚未收尾时吞掉方向键或按旧选区处理。
/// 投递前核对前台窗口未变化，避免用户已切换焦点时误把方向键发到别的应用。
fn schedule_left_arrow(n: u8) -> bool {
    let fg_raw = unsafe { GetForegroundWindow().0 as isize };
    let spawned = std::thread::Builder::new()
        .name("pengpai-pair-left".to_string())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            if fg_raw != 0 && unsafe { GetForegroundWindow().0 as isize } == fg_raw {
                let _ = inject_left_arrow(n);
            }
        });
    match spawned {
        Ok(_) => true,
        Err(_) => inject_left_arrow(n),
    }
}

/// 设置折叠选区（光标）到 `range`；`SetSelection` 不接管引用，调用后释放临时引用。
fn set_selection(ec: u32, ctx: &ITfContext, range: &ITfRange) -> Result<()> {
    unsafe {
        let mut tf = TF_SELECTION {
            range: ManuallyDrop::new(Some(range.clone())),
            style: TF_SELECTIONSTYLE {
                ase: TF_AE_NONE,
                fInterimChar: BOOL(0),
            },
        };
        let r = ctx.SetSelection(ec, std::slice::from_ref(&tf));
        ManuallyDrop::drop(&mut tf.range);
        r
    }
}

/// 释放 `VARIANT`（对 VT_UNKNOWN 等引用计数型值必须调用）。
pub(crate) fn clear_variant(var: &mut VARIANT) {
    unsafe {
        let _ = VariantClear(var);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_i4_value() {
        let v = variant_i4(0x401);
        unsafe {
            let inner = &*v.Anonymous.Anonymous;
            assert_eq!(inner.vt, VT_I4);
            assert_eq!(inner.Anonymous.lVal, 0x401);
        }
    }
}
