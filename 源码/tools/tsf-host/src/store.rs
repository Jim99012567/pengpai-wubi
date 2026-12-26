//! 最小 `ITextStoreACP` 实现（tsf-host「免桌面直连通道」用）。
//!
//! 只实现验证组合开始/更新/提交/取消所需的方法：文本读写、选区、`RequestLock`
//! （同步调用 TSF 的 `ITextStoreACPSink::OnLockGranted`）、`InsertTextAtSelection`。
//! 文本缓冲按 UTF-16 码元存储，ACP 偏移即下标。属性/嵌入对象等接口返回 `E_NOTIMPL`。

use std::cell::RefCell;
use std::rc::Rc;

use std::mem::ManuallyDrop;

use windows::core::{implement, IUnknown, Interface, Ref, Result, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, HWND, POINT, RECT, S_OK};
use windows::Win32::System::Com::{IDataObject, FORMATETC};
use windows::Win32::System::Variant::{VARIANT, VT_UNKNOWN};
use windows::Win32::UI::TextServices::{
    ITextStoreACP, ITextStoreACPSink, ITextStoreACP_Impl, GUID_PROP_INPUTSCOPE,
    INSERT_TEXT_AT_SELECTION_FLAGS, TEXT_STORE_LOCK_FLAGS, TEXT_STORE_TEXT_CHANGE_FLAGS,
    TF_SD_READONLY, TS_AE_END, TS_ATTRVAL, TS_DEFAULT_SELECTION, TS_E_NOLOCK, TS_E_SYNCHRONOUS,
    TS_LF_SYNC, TS_RUNINFO, TS_SELECTIONSTYLE, TS_SELECTION_ACP, TS_STATUS, TS_STRF_END,
    TS_STRF_START, TS_TEXTCHANGE,
};

/// 共享的文本存储状态；host 侧通过它读回最终文本。
pub struct StoreInner {
    pub text: Vec<u16>,
    pub sel_start: i32,
    pub sel_end: i32,
    /// T2.4 自测：拒绝同步锁请求（`TS_LF_SYNC`）→ 模拟 Word 类宿主，触发 TIP 的异步降级。
    pub deny_sync: bool,
    /// T2.4 自测：文档只读（`GetStatus` 返回 `TF_SD_READONLY`）。
    pub readonly: bool,
    /// T2.4 自测：模拟 Win11 打包记事本等宿主——`SetText` 后选区回到被替换范围起点，
    /// 不自动推进到新文本末尾（验证 TIP 在 Commit 后必须显式把光标放到提交文本末尾）。
    pub reset_selection_on_settext: bool,
    /// T2.4 自测：应用提供的输入范围对象（`GUID_PROP_INPUTSCOPE` 属性，`VT_UNKNOWN`）。
    pub input_scope: Option<IUnknown>,
    /// T2.6 自测：`GetTextExt` 返回的光标矩形（`None` 用默认 0,0 起 18px 高）。
    pub text_ext: Option<RECT>,
    /// 最近一次属性请求的过滤表（`RequestSupportedAttrs` 等）。
    pending_attrs: Vec<GUID>,
    sink: Option<ITextStoreACPSink>,
    cookie: u32,
    hwnd: HWND,
}

#[implement(ITextStoreACP)]
pub struct TestStore {
    inner: Rc<RefCell<StoreInner>>,
}

fn acp_end(len: usize, acp: i32) -> usize {
    if acp < 0 {
        len
    } else {
        (acp as usize).min(len)
    }
}

impl TestStore {
    pub fn new(hwnd: HWND) -> (Self, Rc<RefCell<StoreInner>>) {
        let inner = Rc::new(RefCell::new(StoreInner {
            text: Vec::new(),
            sel_start: 0,
            sel_end: 0,
            deny_sync: false,
            readonly: false,
            reset_selection_on_settext: false,
            input_scope: None,
            text_ext: None,
            pending_attrs: Vec::new(),
            sink: None,
            cookie: 0,
            hwnd,
        }));
        (
            Self {
                inner: inner.clone(),
            },
            inner,
        )
    }
}

/// T2.4 自测：切换只读状态并通知 TSF（`ITextStoreACPSink::OnStatusChange`）。
pub fn set_readonly(inner: &Rc<RefCell<StoreInner>>, ro: bool) {
    let sink = {
        let mut i = inner.borrow_mut();
        i.readonly = ro;
        i.sink.clone()
    };
    if let Some(sink) = sink {
        let _ = unsafe { sink.OnStatusChange(0) };
    }
}

/// T2.4 自测：设置/清除应用输入范围（`GUID_PROP_INPUTSCOPE` 属性）并通知 TSF 属性变化。
pub fn set_input_scope(inner: &Rc<RefCell<StoreInner>>, scope: Option<IUnknown>) {
    let (sink, len) = {
        let mut i = inner.borrow_mut();
        i.input_scope = scope;
        (i.sink.clone(), i.text.len() as i32)
    };
    if let Some(sink) = sink {
        let _ = unsafe { sink.OnAttrsChange(0, len, &[GUID_PROP_INPUTSCOPE]) };
    }
}

impl ITextStoreACP_Impl for TestStore_Impl {
    fn AdviseSink(
        &self,
        riid: *const GUID,
        punk: Ref<'_, windows::core::IUnknown>,
        _dwmask: u32,
    ) -> Result<()> {
        if riid.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let unk = punk.ok()?;
        if unsafe { *riid } == ITextStoreACPSink::IID {
            let sink: ITextStoreACPSink = unk.cast()?;
            let mut inner = self.inner.borrow_mut();
            inner.sink = Some(sink);
            inner.cookie = 0x5050_0001;
            Ok(())
        } else {
            Err(windows::Win32::Foundation::E_NOINTERFACE.into())
        }
    }

    fn UnadviseSink(&self, _punk: Ref<'_, windows::core::IUnknown>) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.sink = None;
        inner.cookie = 0;
        Ok(())
    }

    fn RequestLock(&self, dwlockflags: u32) -> Result<HRESULT> {
        let (sink, deny_sync) = {
            let inner = self.inner.borrow();
            (inner.sink.clone(), inner.deny_sync)
        };
        if deny_sync && (dwlockflags & TS_LF_SYNC) != 0 {
            // 同步锁被拒：TSF 对 TF_ES_SYNC 的编辑会话请求返回 TF_E_SYNCHRONOUS。
            return Ok(TS_E_SYNCHRONOUS);
        }
        let Some(sink) = sink else {
            return Ok(TS_E_NOLOCK);
        };
        // 同步锁：直接调用 TSF 的 OnLockGranted，它会运行排队的编辑会话（DoEditSession）。
        // 返回值作为 *phrSession 交回 TSF。
        match unsafe { sink.OnLockGranted(TEXT_STORE_LOCK_FLAGS(dwlockflags)) } {
            Ok(()) => Ok(S_OK),
            Err(e) => Ok(e.code()),
        }
    }

    fn GetStatus(&self) -> Result<TS_STATUS> {
        let readonly = self.inner.borrow().readonly;
        Ok(TS_STATUS {
            dwDynamicFlags: if readonly { TF_SD_READONLY } else { 0 },
            dwStaticFlags: 0,
        })
    }

    fn QueryInsert(
        &self,
        acpteststart: i32,
        acptestend: i32,
        _cch: u32,
        pacpresultstart: *mut i32,
        pacpresultend: *mut i32,
    ) -> Result<()> {
        let len = self.inner.borrow().text.len() as i32;
        if acpteststart < 0 || acptestend < acpteststart || acptestend > len {
            return Err(E_INVALIDARG.into());
        }
        if !pacpresultstart.is_null() {
            unsafe { *pacpresultstart = acpteststart };
        }
        if !pacpresultend.is_null() {
            unsafe { *pacpresultend = acptestend };
        }
        Ok(())
    }

    fn GetSelection(
        &self,
        ulindex: u32,
        ulcount: u32,
        pselection: *mut TS_SELECTION_ACP,
        pcfetched: *mut u32,
    ) -> Result<()> {
        if pselection.is_null() || pcfetched.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let want = ulcount > 0 && (ulindex == TS_DEFAULT_SELECTION || ulindex == 0);
        if !want {
            unsafe { *pcfetched = 0 };
            return Ok(());
        }
        let inner = self.inner.borrow();
        unsafe {
            *pselection = TS_SELECTION_ACP {
                acpStart: inner.sel_start,
                acpEnd: inner.sel_end,
                style: TS_SELECTIONSTYLE {
                    ase: TS_AE_END,
                    fInterimChar: false.into(),
                },
            };
            *pcfetched = 1;
        }
        Ok(())
    }

    fn SetSelection(&self, ulcount: u32, pselection: *const TS_SELECTION_ACP) -> Result<()> {
        if ulcount != 1 || pselection.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let s = unsafe { *pselection };
        let sink = {
            let mut inner = self.inner.borrow_mut();
            let len = inner.text.len() as i32;
            let a = s.acpStart.clamp(0, len);
            let b = s.acpEnd.clamp(0, len);
            inner.sel_start = a.min(b);
            inner.sel_end = a.max(b);
            inner.sink.clone()
        };
        if let Some(sink) = sink {
            let _ = unsafe { sink.OnSelectionChange() };
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn GetText(
        &self,
        acpstart: i32,
        acpend: i32,
        pchplain: PWSTR,
        cchplainreq: u32,
        pcchplainret: *mut u32,
        prgruninfo: *mut TS_RUNINFO,
        cruninforeq: u32,
        pcruninforet: *mut u32,
        pacpnext: *mut i32,
    ) -> Result<()> {
        let inner = self.inner.borrow();
        let len = inner.text.len();
        let start = (acpstart.max(0) as usize).min(len);
        let end = acp_end(len, acpend).max(start);
        let slice = &inner.text[start..end];
        let n = slice.len().min(cchplainreq as usize);
        if n > 0 && !pchplain.is_null() {
            unsafe { std::ptr::copy_nonoverlapping(slice.as_ptr(), pchplain.0, n) };
        }
        if !pcchplainret.is_null() {
            unsafe { *pcchplainret = n as u32 };
        }
        if !prgruninfo.is_null() && !pcruninforet.is_null() {
            let mut runs = 0u32;
            if cruninforeq >= 1 {
                unsafe {
                    *prgruninfo = TS_RUNINFO {
                        uCount: n as u32,
                        r#type: windows::Win32::UI::TextServices::TsRunType(TS_STRF_START as i32),
                    }
                };
                runs = 1;
            }
            if cruninforeq >= 2 {
                unsafe {
                    *prgruninfo.add(1) = TS_RUNINFO {
                        uCount: 0,
                        r#type: windows::Win32::UI::TextServices::TsRunType(TS_STRF_END as i32),
                    }
                };
                runs = 2;
            }
            unsafe { *pcruninforet = runs };
        }
        if !pacpnext.is_null() {
            unsafe { *pacpnext = (start + n) as i32 };
        }
        Ok(())
    }

    fn SetText(
        &self,
        _dwflags: u32,
        acpstart: i32,
        acpend: i32,
        pchtext: &PCWSTR,
        cch: u32,
    ) -> Result<TS_TEXTCHANGE> {
        let new: Vec<u16> = if cch == 0 || pchtext.0.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) }.to_vec()
        };
        let (change, sink) = {
            let mut inner = self.inner.borrow_mut();
            let len = inner.text.len();
            let start = (acpstart.max(0) as usize).min(len);
            let end = acp_end(len, acpend).max(start);
            inner.text.splice(start..end, new.iter().copied());
            let new_end = (start + new.len()) as i32;
            if inner.reset_selection_on_settext {
                inner.sel_start = start as i32;
                inner.sel_end = start as i32;
            } else {
                inner.sel_start = new_end;
                inner.sel_end = new_end;
            }
            let ch = TS_TEXTCHANGE {
                acpStart: start as i32,
                acpOldEnd: end as i32,
                acpNewEnd: new_end,
            };
            (ch, inner.sink.clone())
        };
        if let Some(sink) = sink {
            let _ = unsafe { sink.OnTextChange(TEXT_STORE_TEXT_CHANGE_FLAGS(0), &change) };
            let _ = unsafe { sink.OnSelectionChange() };
        }
        Ok(change)
    }

    fn InsertTextAtSelection(
        &self,
        dwflags: u32,
        pchtext: &PCWSTR,
        cch: u32,
        pacpstart: *mut i32,
        pacpend: *mut i32,
        pchange: *mut TS_TEXTCHANGE,
    ) -> Result<()> {
        let query_only = (dwflags & INSERT_TEXT_AT_SELECTION_FLAGS(2).0) != 0;
        let (start, end) = {
            let inner = self.inner.borrow();
            (inner.sel_start, inner.sel_end)
        };
        if query_only {
            if !pacpstart.is_null() {
                unsafe { *pacpstart = start };
            }
            if !pacpend.is_null() {
                unsafe { *pacpend = end };
            }
            if !pchange.is_null() {
                unsafe { *pchange = TS_TEXTCHANGE::default() };
            }
            return Ok(());
        }
        let new: Vec<u16> = if cch == 0 || pchtext.0.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) }.to_vec()
        };
        let (change, sink) = {
            let mut inner = self.inner.borrow_mut();
            let len = inner.text.len();
            let s = (start.max(0) as usize).min(len);
            let e = (end.max(0) as usize).min(len).max(s);
            inner.text.splice(s..e, new.iter().copied());
            let new_end = (s + new.len()) as i32;
            if inner.reset_selection_on_settext {
                inner.sel_start = s as i32;
                inner.sel_end = s as i32;
            } else {
                inner.sel_start = new_end;
                inner.sel_end = new_end;
            }
            let ch = TS_TEXTCHANGE {
                acpStart: s as i32,
                acpOldEnd: e as i32,
                acpNewEnd: new_end,
            };
            (ch, inner.sink.clone())
        };
        if let Some(sink) = sink {
            let _ = unsafe { sink.OnTextChange(TEXT_STORE_TEXT_CHANGE_FLAGS(0), &change) };
            let _ = unsafe { sink.OnSelectionChange() };
        }
        if !pacpstart.is_null() {
            unsafe { *pacpstart = change.acpStart };
        }
        if !pacpend.is_null() {
            unsafe { *pacpend = change.acpNewEnd };
        }
        if !pchange.is_null() {
            unsafe { *pchange = change };
        }
        Ok(())
    }

    fn GetEndACP(&self) -> Result<i32> {
        Ok(self.inner.borrow().text.len() as i32)
    }

    fn GetActiveView(&self) -> Result<u32> {
        Ok(0)
    }

    fn GetWnd(&self, _vcview: u32) -> Result<HWND> {
        Ok(self.inner.borrow().hwnd)
    }

    fn GetTextExt(
        &self,
        _vcview: u32,
        acpstart: i32,
        acpend: i32,
        prc: *mut RECT,
        pfclipped: *mut windows::core::BOOL,
    ) -> Result<()> {
        if !prc.is_null() {
            let configured = self.inner.borrow().text_ext;
            let w = ((acpend - acpstart).max(0) * 8).min(400);
            unsafe {
                *prc = configured.unwrap_or(RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: 18,
                })
            };
        }
        if !pfclipped.is_null() {
            unsafe { *pfclipped = false.into() };
        }
        Ok(())
    }

    fn GetScreenExt(&self, _vcview: u32) -> Result<RECT> {
        Ok(RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 18,
        })
    }

    fn RequestSupportedAttrs(
        &self,
        _dwflags: u32,
        cfilterattrs: u32,
        pafilterattrs: *const GUID,
    ) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.pending_attrs.clear();
        if cfilterattrs > 0 && !pafilterattrs.is_null() {
            let s = unsafe { std::slice::from_raw_parts(pafilterattrs, cfilterattrs as usize) };
            inner.pending_attrs.extend_from_slice(s);
        }
        Ok(())
    }

    fn RequestAttrsAtPosition(
        &self,
        _acppos: i32,
        cfilterattrs: u32,
        pafilterattrs: *const GUID,
        _dwflags: u32,
    ) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.pending_attrs.clear();
        if cfilterattrs > 0 && !pafilterattrs.is_null() {
            let s = unsafe { std::slice::from_raw_parts(pafilterattrs, cfilterattrs as usize) };
            inner.pending_attrs.extend_from_slice(s);
        }
        Ok(())
    }

    fn RequestAttrsTransitioningAtPosition(
        &self,
        _acppos: i32,
        cfilterattrs: u32,
        pafilterattrs: *const GUID,
        _dwflags: u32,
    ) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.pending_attrs.clear();
        if cfilterattrs > 0 && !pafilterattrs.is_null() {
            let s = unsafe { std::slice::from_raw_parts(pafilterattrs, cfilterattrs as usize) };
            inner.pending_attrs.extend_from_slice(s);
        }
        Ok(())
    }

    fn FindNextAttrTransition(
        &self,
        acpstart: i32,
        _acphalt: i32,
        _cfilterattrs: u32,
        _pafilterattrs: *const GUID,
        _dwflags: u32,
        pacpnext: *mut i32,
        pffound: *mut windows::core::BOOL,
        plfoundoffset: *mut i32,
    ) -> Result<()> {
        if !pacpnext.is_null() {
            unsafe { *pacpnext = acpstart };
        }
        if !pffound.is_null() {
            unsafe { *pffound = false.into() };
        }
        if !plfoundoffset.is_null() {
            unsafe { *plfoundoffset = -1 };
        }
        Ok(())
    }

    fn RetrieveRequestedAttrs(
        &self,
        ulcount: u32,
        paattrvals: *mut TS_ATTRVAL,
        pcfetched: *mut u32,
    ) -> Result<()> {
        let inner = self.inner.borrow();
        let mut n = 0u32;
        if !paattrvals.is_null() && ulcount > 0 {
            if let Some(scope) = &inner.input_scope {
                let wanted = inner.pending_attrs.is_empty()
                    || inner.pending_attrs.contains(&GUID_PROP_INPUTSCOPE);
                if wanted {
                    let mut var = VARIANT::default();
                    unsafe {
                        let v = &mut *var.Anonymous.Anonymous;
                        v.vt = VT_UNKNOWN;
                        v.Anonymous.punkVal = ManuallyDrop::new(Some(scope.clone()));
                        *paattrvals = TS_ATTRVAL {
                            idAttr: GUID_PROP_INPUTSCOPE,
                            dwOverlapId: 0,
                            varValue: var,
                        };
                    }
                    n = 1;
                }
            }
        }
        if !pcfetched.is_null() {
            unsafe { *pcfetched = n };
        }
        Ok(())
    }

    fn GetFormattedText(&self, _acpstart: i32, _acpend: i32) -> Result<IDataObject> {
        Err(E_NOTIMPL.into())
    }

    fn GetEmbedded(
        &self,
        _acppos: i32,
        _rguidservice: *const GUID,
        _riid: *const GUID,
    ) -> Result<windows::core::IUnknown> {
        Err(E_NOTIMPL.into())
    }

    fn QueryInsertEmbedded(
        &self,
        _pguidservice: *const GUID,
        _pformatetc: *const FORMATETC,
    ) -> Result<windows::core::BOOL> {
        Ok(false.into())
    }

    fn InsertEmbedded(
        &self,
        _dwflags: u32,
        _acpstart: i32,
        _acpend: i32,
        _pdataobject: Ref<'_, IDataObject>,
    ) -> Result<TS_TEXTCHANGE> {
        Err(E_NOTIMPL.into())
    }

    fn InsertEmbeddedAtSelection(
        &self,
        _dwflags: u32,
        _pdataobject: Ref<'_, IDataObject>,
        _pacpstart: *mut i32,
        _pacpend: *mut i32,
        _pchange: *mut TS_TEXTCHANGE,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetACPFromPoint(&self, _vcview: u32, _ptscreen: *const POINT, _dwflags: u32) -> Result<i32> {
        Err(E_NOTIMPL.into())
    }
}
