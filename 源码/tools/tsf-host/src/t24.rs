//! T2.4 自测（`--test t24`，store + direct）：组合串与编辑会话。
//!
//! 覆盖：显示属性 provider/枚举/属性解析（`ITfDisplayAttributeProvider` +
//! `ITfDisplayAttributeMgr`）、组合中 `GUID_PROP_ATTRIBUTE` 设置与提交/取消清除、
//! `Update` 同文本去重（翻页）、`caret_back` 光标回退（空闲 `（）` 与组合中 `(` 自动配对）、
//! 失焦（`SetFocus(None)` 终止/提交首选）与反激活组合提交、只读文档 / 上下文禁用
//! （`GUID_COMPARTMENT_KEYBOARD_DISABLED`）/ 密码输入范围（`GUID_PROP_INPUTSCOPE`）、
//! 同步编辑会话被拒（`TS_E_SYNCHRONOUS`）→ 异步降级。

use super::*;

use crate::store::StoreInner;
use pp_installer::ids::GUID_DISPLAY_ATTRIBUTE_INPUT;
use std::cell::{Cell, RefCell};
use std::mem::ManuallyDrop;
use std::rc::Rc;
use windows::core::{
    implement, Error as WinError, Interface, Result as WinResult, BOOL, BSTR, GUID,
};
use windows::Win32::Foundation::{E_NOTIMPL, E_OUTOFMEMORY};
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows::Win32::System::Variant::{VariantClear, VT_I4};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LSHIFT;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_DisplayAttributeMgr, ITfCategoryMgr, ITfCompartmentMgr,
    ITfCompositionView, ITfContext, ITfContextOwnerCompositionServices, ITfDisplayAttributeInfo,
    ITfDisplayAttributeMgr, ITfDisplayAttributeProvider, ITfEditSession, ITfEditSession_Impl,
    ITfInputScope, ITfInputScope_Impl, InputScope, GUID_COMPARTMENT_KEYBOARD_DISABLED,
    GUID_PROP_ATTRIBUTE, GUID_PROP_COMPOSING, IS_DEFAULT, IS_PASSWORD, TF_AE_END, TF_ANCHOR_START,
    TF_ATTR_INPUT, TF_DEFAULT_SELECTION, TF_DISPLAYATTRIBUTE, TF_ES_READ, TF_ES_READWRITE,
    TF_ES_SYNC, TF_LS_DOT, TF_SELECTION, TF_SELECTIONSTYLE,
};

/// 组合范围属性快照（`back` 为选区前覆盖的 UTF-16 单元数）。
#[derive(Debug, Clone, Copy, Default)]
struct AttrSnapshot {
    comp: Option<i32>,
    attr: Option<i32>,
}

#[implement(ITfEditSession)]
struct AttrProbe {
    ctx: ITfContext,
    back: i32,
    out: Rc<RefCell<Option<AttrSnapshot>>>,
}

impl ITfEditSession_Impl for AttrProbe_Impl {
    fn DoEditSession(&self, ec: u32) -> WinResult<()> {
        unsafe {
            let mut snap = AttrSnapshot::default();
            let mut sel = [TF_SELECTION {
                range: ManuallyDrop::new(None),
                style: TF_SELECTIONSTYLE::default(),
            }];
            let mut fetched = 0u32;
            if self
                .ctx
                .GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched)
                .is_ok()
                && fetched > 0
            {
                if let Some(r) = (*sel[0].range).clone() {
                    if self.back > 0 {
                        let mut moved = 0i32;
                        let _ = r.ShiftStart(ec, -self.back, &mut moved, std::ptr::null());
                    }
                    if let Ok(p) = self.ctx.GetProperty(&GUID_PROP_COMPOSING) {
                        if let Ok(mut v) = p.GetValue(ec, &r) {
                            if v.Anonymous.Anonymous.vt == VT_I4 {
                                snap.comp = Some(v.Anonymous.Anonymous.Anonymous.lVal);
                            }
                            let _ = VariantClear(&mut v);
                        }
                    }
                    if let Ok(p) = self.ctx.GetProperty(&GUID_PROP_ATTRIBUTE) {
                        if let Ok(mut v) = p.GetValue(ec, &r) {
                            if v.Anonymous.Anonymous.vt == VT_I4 {
                                snap.attr = Some(v.Anonymous.Anonymous.Anonymous.lVal);
                            }
                            let _ = VariantClear(&mut v);
                        }
                    }
                }
            }
            ManuallyDrop::drop(&mut sel[0].range);
            *self.out.borrow_mut() = Some(snap);
        }
        Ok(())
    }
}

fn probe_attr(ctx: &ITfContext, tid: u32, back: i32) -> Option<AttrSnapshot> {
    let out = Rc::new(RefCell::new(None));
    let session: ITfEditSession = AttrProbe {
        ctx: ctx.clone(),
        back,
        out: out.clone(),
    }
    .into();
    match unsafe { ctx.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READ) } {
        Ok(hr) if hr.ok().is_ok() => *out.borrow(),
        Ok(hr) => {
            println!("t24.info attr_probe hr={hr:?}");
            None
        }
        Err(e) => {
            println!("t24.info attr_probe err={e}");
            None
        }
    }
}

#[implement(ITfEditSession)]
struct CaretEnd {
    ctx: ITfContext,
    ok: Rc<Cell<bool>>,
}

impl ITfEditSession_Impl for CaretEnd_Impl {
    fn DoEditSession(&self, ec: u32) -> WinResult<()> {
        unsafe {
            let end = self.ctx.GetEnd(ec)?;
            let _ = end.Collapse(ec, TF_ANCHOR_START);
            let mut sel = [TF_SELECTION {
                range: ManuallyDrop::new(Some(end)),
                style: TF_SELECTIONSTYLE {
                    ase: TF_AE_END,
                    fInterimChar: BOOL(0),
                },
            }];
            let r = self.ctx.SetSelection(ec, &sel);
            ManuallyDrop::drop(&mut sel[0].range);
            self.ok.set(r.is_ok());
        }
        Ok(())
    }
}

pub(crate) fn set_caret_end(ctx: &ITfContext, tid: u32) -> bool {
    let ok = Rc::new(Cell::new(false));
    let session: ITfEditSession = CaretEnd {
        ctx: ctx.clone(),
        ok: ok.clone(),
    }
    .into();
    match unsafe { ctx.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) } {
        Ok(hr) => hr.ok().is_ok() && ok.get(),
        Err(e) => {
            println!("t24.info caret_end request err={e}");
            false
        }
    }
}

/// 测试用密码输入范围对象：`GetInputScopes` 返回 `[IS_PASSWORD, IS_DEFAULT]`。
#[implement(ITfInputScope)]
struct PasswordScope;

impl ITfInputScope_Impl for PasswordScope_Impl {
    fn GetInputScopes(
        &self,
        pprginputscopes: *mut *mut InputScope,
        pccount: *mut u32,
    ) -> WinResult<()> {
        unsafe {
            let n = 2usize;
            let mem = CoTaskMemAlloc(n * std::mem::size_of::<InputScope>()) as *mut InputScope;
            if mem.is_null() {
                return Err(WinError::from(E_OUTOFMEMORY));
            }
            *mem = IS_PASSWORD;
            *mem.add(1) = IS_DEFAULT;
            *pprginputscopes = mem;
            *pccount = n as u32;
        }
        Ok(())
    }

    fn GetPhrase(&self, _ppbstrphrases: *mut *mut BSTR, _pccount: *mut u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetRegularExpression(&self) -> WinResult<BSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetSRGS(&self) -> WinResult<BSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetXML(&self) -> WinResult<BSTR> {
        Err(E_NOTIMPL.into())
    }
}

fn check_display_attr_mgr(atom: u32) -> bool {
    unsafe {
        // atom → GUID（类别管理器）→ 显示属性信息（显示属性管理器，需读取 provider 类别）。
        let cat: ITfCategoryMgr =
            match CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER) {
                Ok(c) => c,
                Err(e) => {
                    println!("t24.info attr_mgr category err={e}");
                    return false;
                }
            };
        let glyph = match cat.GetGUID(atom) {
            Ok(g) => g,
            Err(e) => {
                println!("t24.info attr_mgr atom->guid err={e}");
                return false;
            }
        };
        if glyph != GUID_DISPLAY_ATTRIBUTE_INPUT {
            println!("t24.info attr_mgr atom guid mismatch");
            return false;
        }
        let dam: ITfDisplayAttributeMgr =
            match CoCreateInstance(&CLSID_TF_DisplayAttributeMgr, None, CLSCTX_INPROC_SERVER) {
                Ok(d) => d,
                Err(e) => {
                    println!("t24.info attr_mgr create err={e}");
                    return false;
                }
            };
        let mut infos: Option<ITfDisplayAttributeInfo> = None;
        let mut owner = GUID::from_u128(0);
        if let Err(e) = dam.GetDisplayAttributeInfo(&glyph, &mut infos, &mut owner) {
            println!("t24.info attr_mgr get err={e}");
            return false;
        }
        let Some(info) = infos else {
            println!("t24.info attr_mgr no info");
            return false;
        };
        let guid = info.GetGUID().unwrap_or(GUID::from_u128(0));
        let mut da = TF_DISPLAYATTRIBUTE::default();
        if let Err(e) = info.GetAttributeInfo(&mut da) {
            println!("t24.info attr_mgr GetAttributeInfo err={e}");
            return false;
        }
        println!(
            "t24.info attr_mgr atom=0x{atom:08x} guid_match={} ls={} attr={} owner_match={}",
            u8::from(guid == GUID_DISPLAY_ATTRIBUTE_INPUT),
            da.lsStyle.0,
            da.bAttr.0,
            u8::from(owner == CLSID_TEXT_SERVICE)
        );
        guid == GUID_DISPLAY_ATTRIBUTE_INPUT && da.lsStyle == TF_LS_DOT && da.bAttr == TF_ATTR_INPUT
    }
}

fn check_provider() -> (bool, String) {
    unsafe {
        let prov: ITfDisplayAttributeProvider =
            match CoCreateInstance(&CLSID_TEXT_SERVICE, None, CLSCTX_INPROC_SERVER) {
                Ok(p) => p,
                Err(e) => return (false, format!("CoCreateInstance(provider): {e}")),
            };
        let info = match prov.GetDisplayAttributeInfo(&GUID_DISPLAY_ATTRIBUTE_INPUT) {
            Ok(i) => i,
            Err(e) => return (false, format!("GetDisplayAttributeInfo: {e}")),
        };
        let guid = info.GetGUID().unwrap_or(GUID::from_u128(0));
        let desc = info
            .GetDescription()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let mut da = TF_DISPLAYATTRIBUTE::default();
        let info_ok = info.GetAttributeInfo(&mut da).is_ok()
            && da.lsStyle == TF_LS_DOT
            && da.bAttr == TF_ATTR_INPUT
            && guid == GUID_DISPLAY_ATTRIBUTE_INPUT
            && !desc.is_empty();
        // 未知 GUID 应失败（E_INVALIDARG）
        let unknown = prov.GetDisplayAttributeInfo(&GUID_PROFILE).is_err();
        let en = match prov.EnumDisplayAttributeInfo() {
            Ok(e) => e,
            Err(e) => return (false, format!("EnumDisplayAttributeInfo: {e}")),
        };
        let mut slots: [Option<ITfDisplayAttributeInfo>; 1] = [None];
        let mut fetched = 0u32;
        let r1 = en.Next(&mut slots, &mut fetched);
        let first_ok = r1.is_ok()
            && fetched == 1
            && slots[0]
                .as_ref()
                .and_then(|i| i.GetGUID().ok())
                .is_some_and(|g| g == GUID_DISPLAY_ATTRIBUTE_INPUT);
        slots[0] = None;
        let mut slots2: [Option<ITfDisplayAttributeInfo>; 1] = [None];
        let mut fetched2 = 99u32;
        let r2 = en.Next(&mut slots2, &mut fetched2);
        // next 在耗尽时返回 S_FALSE（vtable 层）；经 windows-rs `Result<()>` 包装为 Ok，
        // 以 fetched==0 且无对象判定耗尽。
        let end_ok = r2.is_ok() && fetched2 == 0 && slots2[0].is_none();
        let _ = en.Reset();
        let mut slots3: [Option<ITfDisplayAttributeInfo>; 1] = [None];
        let mut fetched3 = 0u32;
        let third_ok = en.Next(&mut slots3, &mut fetched3).is_ok() && fetched3 == 1;
        let ok = info_ok && unknown && first_ok && end_ok && third_ok;
        (
            ok,
            format!(
                "info={info_ok} unknown_err={unknown} enum_first={first_ok} enum_end_sfalse={end_ok} after_reset={third_ok} desc_len={}",
                desc.len()
            ),
        )
    }
}

pub(crate) fn run_t24(h: &T22Host<'_>) -> i32 {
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
            if ok {
                pass += 1;
            } else {
                fail += 1;
            }
            println!(
                "t24.{}={} {}",
                $name,
                if ok { "ok" } else { "FAIL" },
                format_args!($($arg)*)
            );
        }};
    }
    // 与 t22/t23 相同：强制一次完整焦点切换（绑定编辑 sink + 写回模式）。
    // 说明：不依赖线程焦点事件（无前台焦点时 TSF 不派发 OnSetFocus）。直连实例经
    // `activate_profile` 激活后即可直接驱动各上下文；显示属性/分量/编辑会话均不依赖焦点回调。
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(150);
    println!("t24.info init text={:?}", store_text(store1));

    let mut d = T23Drive::new(ks, ctx1);
    let mut expected = String::new();
    let u16_len = |s: &str| s.encode_utf16().count() as i32;
    let sel_at = |inner: &Rc<RefCell<StoreInner>>, pos: i32| -> bool {
        let b = inner.borrow();
        b.sel_start == pos && b.sel_end == pos
    };

    // A) 显示属性 provider 对象 + 类别 atom
    let (prov_ok, prov_detail) = check_provider();
    check!("provider_object", prov_ok, "{prov_detail}");
    let host_atom: u32 = unsafe {
        match CoCreateInstance::<_, ITfCategoryMgr>(
            &CLSID_TF_CategoryMgr,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(cat) => cat.RegisterGUID(&GUID_DISPLAY_ATTRIBUTE_INPUT).unwrap_or(0),
            Err(_) => 0,
        }
    };
    check!(
        "category_atom",
        host_atom != 0,
        "host_atom=0x{host_atom:08x}"
    );

    // B) 组合中设置显示属性（下划线 atom），提交后清除
    d.type_spec("wq");
    pump_for(20);
    let snap1 = probe_attr(ctx1, tid, 2);
    check!(
        "attr_set_on_composition",
        store_text(store1) == "wq"
            && snap1.is_some_and(|s| s.comp == Some(1) && s.attr == Some(host_atom as i32)),
        "text={:?} snap={snap1:?} host_atom=0x{host_atom:08x}",
        store_text(store1)
    );

    // C) 翻页不改变组合串 → Update 同文本跳过编辑会话；空格选当前页首候选（wq 第 2 页首项 = 爷，当前候选序）
    let pg = d.press(VK_OEM_PLUS.0);
    pump_for(20);
    let snap2 = probe_attr(ctx1, tid, 2);
    check!(
        "page_flip_same_composition",
        pg && store_text(store1) == "wq"
            && snap2.is_some_and(|s| s.comp == Some(1) && s.attr == snap1.and_then(|x| x.attr)),
        "pg={pg} text={:?} snap={snap2:?}",
        store_text(store1)
    );
    d.press(VK_SPACE.0);
    pump_for(20);
    expected.push('爷');
    let snap3 = probe_attr(ctx1, tid, 1);
    check!(
        "commit_text_and_attr_cleared",
        store_text(store1) == expected
            && snap3.is_some_and(|s| s.comp.is_none() && s.attr.is_none()),
        "text={:?} expect={expected:?} snap={snap3:?}",
        store_text(store1)
    );
    if let Some(atom) = snap1.and_then(|s| s.attr) {
        let ok = check_display_attr_mgr(atom as u32);
        check!("attr_mgr_resolves", ok, "atom=0x{atom:08x}");
    } else {
        check!("attr_mgr_resolves", false, "no atom from composition");
    }

    // D) 取消（Esc）：组合串与属性清除，正文不变
    d.type_spec("wqiy");
    pump_for(20);
    let snap_c = probe_attr(ctx1, tid, 4);
    let esc = d.press(VK_ESCAPE.0);
    pump_for(20);
    let snap_c2 = probe_attr(ctx1, tid, 1);
    check!(
        "cancel_clears_attr",
        esc && store_text(store1) == expected
            && snap_c.is_some_and(|s| s.comp == Some(1) && s.attr == Some(host_atom as i32))
            && snap_c2.is_some_and(|s| s.comp.is_none() && s.attr.is_none()),
        "esc={esc} text={:?} before={snap_c:?} after={snap_c2:?}",
        store_text(store1)
    );

    // E) caret_back：空闲 Shift+9 → （） 光标落在括号间；随后输入落在括号内
    let c3 = d.chord(VK_LSHIFT.0, 0x39);
    pump_for(20);
    let want_pair = format!("{expected}（）");
    let pos_pair = u16_len(&expected) + 1;
    let sel_pair = sel_at(store1, pos_pair);
    check!(
        "caret_back_idle_pair",
        c3 && store_text(store1) == want_pair && sel_pair,
        "text={:?} expect={want_pair:?} sel=({},{}) want={pos_pair}",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    d.type_spec("wqiy ");
    pump_for(20);
    let want2 = format!("{expected}（你）");
    let pos2 = u16_len(&expected) + 2;
    check!(
        "type_inside_parens",
        store_text(store1) == want2 && sel_at(store1, pos2),
        "text={:?} expect={want2:?} sel=({},{}) want={pos2}",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );

    // F) 光标移到文末后：组合中标点自动上屏（wqiy + ( → 你（））光标回退到括号间，再输入落在括号内
    let moved = set_caret_end(ctx1, tid);
    pump_for(20);
    let end_pos = u16_len(&want2);
    check!(
        "caret_end_helper",
        moved && sel_at(store1, end_pos),
        "moved={moved} sel=({},{}) end={end_pos}",
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    d.type_spec("wqiy");
    d.chord(VK_LSHIFT.0, 0x39);
    pump_for(20);
    let want3 = format!("{want2}你（）");
    let pos3 = u16_len(&want3) - 1;
    check!(
        "caret_back_on_commit_with_punct",
        store_text(store1) == want3 && sel_at(store1, pos3),
        "text={:?} expect={want3:?} sel=({},{}) want={pos3}",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    d.type_spec("vbg ");
    pump_for(20);
    let want4 = format!("{want2}你（好）");
    check!(
        "type_inside_parens_after_commit",
        store_text(store1) == want4 && sel_at(store1, u16_len(&want4) - 1),
        "text={:?} expect={want4:?} sel=({},{})",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    // 光标移到文末（当前在括号间），准备失焦提交测试
    let moved_before_loss = set_caret_end(ctx1, tid);
    pump_for(20);
    check!(
        "caret_end_before_focus_loss",
        moved_before_loss && sel_at(store1, u16_len(&want4)),
        "moved={moved_before_loss} sel=({},{}) end={}",
        store1.borrow().sel_start,
        store1.borrow().sel_end,
        u16_len(&want4)
    );
    expected = want4;

    // G) 宿主终止组合（等价于宿主取消/焦点切换时 TSF 的终止回调 OnCompositionTerminated）：
    //    TIP 用 ecWrite 写回首选（不丢字）并清显示属性、清缓冲。用 ITfContextOwnerCompositionServices
    //    .TerminateComposition 主动触发，避免依赖线程焦点事件是否派发。
    d.type_spec("wqiy");
    pump_for(20);
    let mid = store_text(store1);
    check!(
        "host_terminate_pre",
        mid == format!("{expected}wqiy"),
        "text={mid:?}"
    );
    let term_svc: ITfContextOwnerCompositionServices = match ctx1.cast() {
        Ok(s) => s,
        Err(e) => {
            println!("ERROR: t24 QI ITfContextOwnerCompositionServices: {e}");
            return 2;
        }
    };
    let term_res = unsafe { term_svc.TerminateComposition(None::<&ITfCompositionView>) };
    pump_for(200);
    let after_loss = store_text(store1);
    let want_loss = format!("{expected}你");
    check!(
        "host_terminate_commits_first",
        term_res.is_ok() && after_loss == want_loss,
        "term={term_res:?} after={after_loss:?} expect={want_loss:?}"
    );
    expected = want_loss;

    // H) 反激活时仍在组合：同步提交首选后再释放
    d.type_spec("vbg");
    pump_for(20);
    let deact = unsafe { tip.Deactivate() };
    pump_for(150);
    let after_deact = store_text(store1);
    check!(
        "deactivate_commits_first",
        deact.is_ok() && after_deact == format!("{expected}好"),
        "deact={deact:?} text={after_deact:?}"
    );
    expected.push('好');
    let reac = unsafe { tip.Activate(tm, tid) };
    pump_for(150);
    check!("reactivate_after_deactivate", reac.is_ok(), "{reac:?}");

    // I) 只读文档：全部按键放行、不组字
    store::set_readonly(store1, true);
    pump_for(60);
    let ro_test = d.press(0x57); // 'w'
    pump_for(20);
    check!(
        "readonly_passes",
        !ro_test && store_text(store1) == expected,
        "eaten={ro_test} text={:?}",
        store_text(store1)
    );
    store::set_readonly(store1, false);
    pump_for(60);

    // J) 上下文禁用（GUID_COMPARTMENT_KEYBOARD_DISABLED）：放行、不组字；恢复 0 后可输入
    let ctx_mgr: ITfCompartmentMgr = match ctx1.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: t24 QI ctx ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    let dis_set = comp_set(&ctx_mgr, tid, &GUID_COMPARTMENT_KEYBOARD_DISABLED, 1);
    pump_for(80);
    let dis_test = d.press(0x57);
    pump_for(20);
    check!(
        "keyboard_disabled_passes",
        dis_set.is_ok() && !dis_test && store_text(store1) == expected,
        "set={dis_set:?} eaten={dis_test} text={:?}",
        store_text(store1)
    );
    let dis_clr = comp_set(&ctx_mgr, tid, &GUID_COMPARTMENT_KEYBOARD_DISABLED, 0);
    pump_for(80);
    d.type_spec("wqiy ");
    pump_for(20);
    expected.push('你');
    check!(
        "enabled_again_after_disabled",
        dis_clr.is_ok() && store_text(store1) == expected,
        "clr={dis_clr:?} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // K) 密码输入范围（GUID_PROP_INPUTSCOPE 含 IS_PASSWORD）：新上下文（新 TestStore/上下文，探测缓存
    //    未命中）全部按键放行、不组字；普通上下文（ctx1）不受影响。
    let (ts2, inner2) = TestStore::new(top);
    let store2_acp: ITextStoreACP = ts2.into();
    let unk2: IUnknown = match store2_acp.cast() {
        Ok(u) => u,
        Err(e) => {
            println!("ERROR: t24 store2 cast: {e}");
            return 2;
        }
    };
    let dm2: ITfDocumentMgr = match unsafe { tm.CreateDocumentMgr() } {
        Ok(dm) => dm,
        Err(e) => {
            println!("ERROR: t24 CreateDocumentMgr(dm2): {e}");
            return 2;
        }
    };
    let mut ctx2_opt: Option<ITfContext> = None;
    let mut ec2: u32 = 0;
    if let Err(e) = unsafe { dm2.CreateContext(tid, 0, &unk2, &mut ctx2_opt, &mut ec2) } {
        println!("ERROR: t24 CreateContext(dm2): {e}");
        return 2;
    }
    let Some(ctx2) = ctx2_opt else {
        println!("ERROR: t24 CreateContext(dm2) 未返回上下文");
        return 2;
    };
    unsafe { dm2.Push(&ctx2) }.ok();
    let scope: ITfInputScope = PasswordScope.into();
    let scope_unk: IUnknown = match scope.cast() {
        Ok(u) => u,
        Err(e) => {
            println!("ERROR: t24 password scope cast: {e}");
            return 2;
        }
    };
    // 应用经 ITextStoreACP 属性（GUID_PROP_INPUTSCOPE）提供输入范围（TSF 约定）。
    store::set_input_scope(&inner2, Some(scope_unk));
    pump_for(40);
    let mut d2 = T23Drive::new(ks, &ctx2);
    let pwd_test = d2.press(0x57);
    pump_for(20);
    check!(
        "password_scope_blocks",
        !pwd_test && store_text(&inner2).is_empty() && d2.mismatches == 0,
        "eaten={pwd_test} text2={:?} mismatches={}",
        store_text(&inner2),
        d2.mismatches
    );
    d.type_spec("vbg ");
    pump_for(20);
    expected.push('好');
    check!(
        "normal_ctx_after_password_scope",
        store_text(store1) == expected,
        "text={:?} expect={expected:?}",
        store_text(store1)
    );

    // K2) H-06：deny_sync 干净上下文首次探测未知 → fail-closed 不组字；异步只读探测确认后恢复组字。
    let (ts3, inner3) = TestStore::new(top);
    inner3.borrow_mut().deny_sync = true;
    let store3_acp: ITextStoreACP = ts3.into();
    let unk3: IUnknown = match store3_acp.cast() {
        Ok(u) => u,
        Err(e) => {
            println!("ERROR: t24 store3 cast: {e}");
            return 2;
        }
    };
    let dm3: ITfDocumentMgr = match unsafe { tm.CreateDocumentMgr() } {
        Ok(dm) => dm,
        Err(e) => {
            println!("ERROR: t24 CreateDocumentMgr(dm3): {e}");
            return 2;
        }
    };
    let mut ctx3_opt: Option<ITfContext> = None;
    let mut ec3: u32 = 0;
    if let Err(e) = unsafe { dm3.CreateContext(tid, 0, &unk3, &mut ctx3_opt, &mut ec3) } {
        println!("ERROR: t24 CreateContext(dm3): {e}");
        return 2;
    }
    let Some(ctx3) = ctx3_opt else {
        println!("ERROR: t24 ctx3 missing");
        return 2;
    };
    unsafe { dm3.Push(&ctx3) }.ok();
    let mut d3 = T23Drive::new(ks, &ctx3);
    let first_unknown = d3.press(0x57);
    pump_for(120);
    let unknown_empty = store_text(&inner3).is_empty();
    d3.type_spec("wq ");
    pump_for(120);
    let recovered3 = store_text(&inner3);
    check!(
        "deny_sync_unknown_fail_closed_then_async_clean",
        !first_unknown && unknown_empty && recovered3 == "你" && d3.mismatches == 0,
        "first={first_unknown} empty={unknown_empty} text={recovered3:?} mismatches={}",
        d3.mismatches
    );

    // L) 同步锁被拒（TS_E_SYNCHRONOUS）→ 异步降级：仍能完成输入
    store1.borrow_mut().deny_sync = true;
    pump_for(30);
    d.type_spec("wqiy ");
    let want_async = format!("{expected}你");
    let mut async_ok = false;
    for _ in 0..100 {
        pump_for(25);
        if store_text(store1) == want_async {
            async_ok = true;
            break;
        }
    }
    check!(
        "async_fallback_typing",
        async_ok,
        "text={:?} expect={want_async:?}",
        store_text(store1)
    );
    store1.borrow_mut().deny_sync = false;
    pump_for(60);
    if async_ok {
        expected.push('你');
    }
    d.type_spec("vbg ");
    pump_for(40);
    expected.push('好');
    check!(
        "sync_restored_after_async",
        store_text(store1) == expected,
        "text={:?} expect={expected:?}",
        store_text(store1)
    );

    // M2) M-02：同步锁被拒时反激活，旧组合由 DeferredEdit 独立异步提交（不依赖全局 State 已切走）。
    store1.borrow_mut().deny_sync = true;
    pump_for(30);
    d.type_spec("wqiy");
    pump_for(60);
    let before_def = store_text(store1);
    let deact_def = unsafe { tip.Deactivate() };
    let want_def = format!("{expected}你");
    let mut defer_ok = false;
    for _ in 0..100 {
        pump_for(25);
        if store_text(store1) == want_def {
            defer_ok = true;
            break;
        }
    }
    let after_def = store_text(store1);
    check!(
        "deactivate_deny_sync_deferred_commit",
        before_def == format!("{expected}wqiy") && deact_def.is_ok() && defer_ok,
        "before={before_def:?} deact={deact_def:?} after={after_def:?} expect={want_def:?}"
    );
    store1.borrow_mut().deny_sync = false;
    pump_for(60);
    expected = want_def;
    let reac_def = unsafe { tip.Activate(tm, tid) };
    pump_for(150);
    check!(
        "reactivate_after_deferred_deactivate",
        reac_def.is_ok(),
        "{reac_def:?}"
    );

    // N) 模拟 Win11 打包记事本：SetText/EndComposition 后宿主把选区放回被替换范围起点，
    //    TIP 必须在 Commit 后显式把光标放到提交文本末尾，否则第二次提交会插到第一次前面（你好→好你）。
    let moved_n = set_caret_end(ctx1, tid);
    pump_for(20);
    store1.borrow_mut().reset_selection_on_settext = true;
    pump_for(20);
    d.type_spec("wqiy ");
    pump_for(20);
    d.type_spec("vbg ");
    pump_for(40);
    let want_n = format!("{expected}你好");
    let end_n = u16_len(&want_n);
    check!(
        "notepad_style_commit_advances_caret",
        moved_n && store_text(store1) == want_n && sel_at(store1, end_n),
        "moved={moved_n} text={:?} expect={want_n:?} sel=({},{}) want_sel={end_n}",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    d.type_spec(",.;");
    pump_for(40);
    let want_p = format!("{want_n}，。；");
    let end_p = u16_len(&want_p);
    check!(
        "notepad_style_direct_punct_advances",
        store_text(store1) == want_p && sel_at(store1, end_p),
        "text={:?} expect={want_p:?} sel=({},{}) want_sel={end_p}",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    store1.borrow_mut().reset_selection_on_settext = false;

    // M) 结束：停用
    let d_end = unsafe { tip.Deactivate() };
    pump_for(100);
    check!("deactivate_end", d_end.is_ok(), "{d_end:?}");

    println!("t24.final text={:?}", store_text(store1));
    println!(
        "t24.summary pass={pass} fail={fail} mismatches={} downs={} eaten={}",
        d.mismatches, d.downs, d.eaten
    );
    println!(
        "RESULT={}",
        if fail == 0 && d.mismatches == 0 {
            "PASS"
        } else {
            "FAIL"
        }
    );
    if fail == 0 && d.mismatches == 0 {
        0
    } else {
        1
    }
}
