//! 显示属性 provider（T2.4）：组合串虚线下划线。
//!
//! TSF 显示属性链路：
//! - `ITfDisplayAttributeProvider`（文本服务对象实现，类厂 QI 白名单暴露；安装器注册
//!   `GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER` 类别）→ `ITfDisplayAttributeInfo`（GUID + `TF_DISPLAYATTRIBUTE`）；
//! - 激活时用 `ITfCategoryMgr::RegisterGUID(GUID_DISPLAY_ATTRIBUTE_INPUT)` 换 `TfGuidAtom`；
//! - 组合串范围上 `ITfProperty(GUID_PROP_ATTRIBUTE).SetValue(ec, range, VT_I4 atom)` 设置下划线；
//!   提交/取消/终止时 `Clear` 清除。
//!
//! 属性值：文本/背景 `TF_CT_NONE`（沿用宿主默认配色），下划线 `TF_LS_DOT`（点状）、非粗线、
//! 线色 `RGB(0,0,0)`、`TF_ATTR_INPUT`。

use crate::factory::ObjectGuard;
use crate::guids::GUID_DISPLAY_ATTRIBUTE_INPUT;
use std::cell::Cell;
use windows::core::{implement, Error, Result, BSTR, GUID};
use windows::Win32::Foundation::{COLORREF, E_INVALIDARG, E_NOTIMPL, S_FALSE};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, IEnumTfDisplayAttributeInfo, IEnumTfDisplayAttributeInfo_Impl,
    ITfCategoryMgr, ITfDisplayAttributeInfo, ITfDisplayAttributeInfo_Impl, TF_ATTR_INPUT,
    TF_CT_COLORREF, TF_CT_NONE, TF_DA_COLOR, TF_DA_COLOR_0, TF_DISPLAYATTRIBUTE, TF_LS_DOT,
};

/// 显示属性描述（`ITfDisplayAttributeInfo::GetDescription`）。
pub(crate) const ATTR_DESCRIPTION: &str = "鹏派五笔 组合串";

/// 组合串显示属性值：点状下划线（`TF_LS_DOT`）+ `TF_ATTR_INPUT`。
pub(crate) fn display_attribute_value() -> TF_DISPLAYATTRIBUTE {
    let none = TF_DA_COLOR {
        r#type: TF_CT_NONE,
        Anonymous: TF_DA_COLOR_0 { nIndex: 0 },
    };
    let line = TF_DA_COLOR {
        r#type: TF_CT_COLORREF,
        Anonymous: TF_DA_COLOR_0 {
            cr: COLORREF(0x0000_0000),
        },
    };
    TF_DISPLAYATTRIBUTE {
        crText: none,
        crBk: none,
        lsStyle: TF_LS_DOT,
        fBoldLine: false.into(),
        crLine: line,
        bAttr: TF_ATTR_INPUT,
    }
}

/// 用 `GUID_DISPLAY_ATTRIBUTE_INPUT` 向 TSF 类别管理器换取 `TfGuidAtom`。
/// L-04：ITfCategoryMgr 没有 UnregisterGUID；改为进程级缓存只注册一次，
/// 避免每次 Activate/多实例重复注册类别表 atom（进程退出由 TSF 统一回收）。
pub(crate) fn register_atom() -> Result<u32> {
    static ATOM: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);
    let mut cached = ATOM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(atom) = *cached {
        return Ok(atom);
    }
    let atom = unsafe {
        let cat: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        cat.RegisterGUID(&GUID_DISPLAY_ATTRIBUTE_INPUT)?
    };
    *cached = Some(atom);
    Ok(atom)
}

/// 按 GUID 返回显示属性信息对象（仅本输入法的一项；其它 GUID → `E_INVALIDARG`）。
pub(crate) fn get_info(guid: *const GUID) -> Result<ITfDisplayAttributeInfo> {
    if guid.is_null() {
        return Err(E_INVALIDARG.into());
    }
    let g = unsafe { *guid };
    if g == GUID_DISPLAY_ATTRIBUTE_INPUT {
        Ok(InputDisplayAttributeInfo::new().into())
    } else {
        Err(E_INVALIDARG.into())
    }
}

/// 新建枚举器（当前仅 1 项显示属性）。
pub(crate) fn new_enum() -> IEnumTfDisplayAttributeInfo {
    DisplayAttributeEnum::new(0).into()
}

#[implement(ITfDisplayAttributeInfo)]
pub(crate) struct InputDisplayAttributeInfo {
    _guard: ObjectGuard,
}

impl InputDisplayAttributeInfo {
    pub(crate) fn new() -> Self {
        Self {
            _guard: ObjectGuard::new(),
        }
    }
}

impl ITfDisplayAttributeInfo_Impl for InputDisplayAttributeInfo_Impl {
    fn GetGUID(&self) -> Result<GUID> {
        ffi_catch_com!(Ok(GUID_DISPLAY_ATTRIBUTE_INPUT))
    }

    fn GetDescription(&self) -> Result<BSTR> {
        ffi_catch_com!(Ok(BSTR::from(ATTR_DESCRIPTION)))
    }

    fn GetAttributeInfo(&self, pda: *mut TF_DISPLAYATTRIBUTE) -> Result<()> {
        ffi_catch_com!({
            if pda.is_null() {
                return Err(E_INVALIDARG.into());
            }
            unsafe { *pda = display_attribute_value() };
            Ok(())
        })
    }

    fn SetAttributeInfo(&self, _pda: *const TF_DISPLAYATTRIBUTE) -> Result<()> {
        ffi_catch_com!(Err(Error::from(E_NOTIMPL)))
    }

    fn Reset(&self) -> Result<()> {
        ffi_catch_com!(Ok(()))
    }
}

#[implement(IEnumTfDisplayAttributeInfo)]
pub(crate) struct DisplayAttributeEnum {
    index: Cell<u32>,
    _guard: ObjectGuard,
}

impl DisplayAttributeEnum {
    pub(crate) fn new(index: u32) -> Self {
        Self {
            index: Cell::new(index),
            _guard: ObjectGuard::new(),
        }
    }
}

impl IEnumTfDisplayAttributeInfo_Impl for DisplayAttributeEnum_Impl {
    fn Clone(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        ffi_catch_com!(Ok(DisplayAttributeEnum::new(self.index.get()).into()))
    }

    fn Next(
        &self,
        ulcount: u32,
        rginfo: *mut Option<ITfDisplayAttributeInfo>,
        pcfetched: *mut u32,
    ) -> Result<()> {
        ffi_catch_com!({
            // COM 枚举器契约：celt=0 合法（即使 rgelt=NULL），pceltFetched 写 0，返回 S_OK。
            if ulcount == 0 {
                if !pcfetched.is_null() {
                    unsafe { *pcfetched = 0 };
                }
                return Ok(());
            }
            if rginfo.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let start = self.index.get();
            let mut fetched = 0u32;
            // 仅 1 项：index 0 → 输出；index >= 1 → 取不到。
            if start == 0 {
                let info: ITfDisplayAttributeInfo = InputDisplayAttributeInfo::new().into();
                unsafe { rginfo.write(Some(info)) };
                fetched = 1;
            }
            self.index.set(start.saturating_add(fetched));
            if !pcfetched.is_null() {
                unsafe { *pcfetched = fetched };
            }
            if fetched == ulcount {
                Ok(())
            } else {
                // 不足请求数返回 S_FALSE（仍输出已取得的项并写 fetched）。
                Err(Error::from_hresult(S_FALSE))
            }
        })
    }

    fn Reset(&self) -> Result<()> {
        ffi_catch_com!({
            self.index.set(0);
            Ok(())
        })
    }

    fn Skip(&self, ulcount: u32) -> Result<()> {
        ffi_catch_com!({
            // Skip(0) 必须 S_OK；只有 1 项：足够跳过返回 S_OK，越过末尾到末尾并返回 S_FALSE。
            if ulcount == 0 {
                return Ok(());
            }
            let cur = self.index.get();
            if cur >= 1 {
                return Err(Error::from_hresult(S_FALSE));
            }
            self.index.set(1);
            if ulcount <= 1 {
                Ok(())
            } else {
                Err(Error::from_hresult(S_FALSE))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_attribute_value_is_dotted_underline() {
        let v = display_attribute_value();
        assert_eq!(v.lsStyle, TF_LS_DOT);
        assert_eq!(v.bAttr, TF_ATTR_INPUT);
        assert!(!v.fBoldLine.as_bool());
        assert_eq!(v.crText.r#type, TF_CT_NONE);
        assert_eq!(v.crBk.r#type, TF_CT_NONE);
        assert_eq!(v.crLine.r#type, TF_CT_COLORREF);
        assert_eq!(unsafe { v.crLine.Anonymous.cr }, COLORREF(0));
    }

    #[test]
    fn display_enum_next_skip_follow_com_contract() {
        let _g = crate::factory::TEST_COUNT_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use windows::core::Interface;
        use windows::Win32::Foundation::S_OK;
        let en = new_enum();
        unsafe {
            let vt = en.vtable();
            assert_eq!((vt.Skip)(en.as_raw(), 0), S_OK, "Skip(0) 必须 S_OK");
            // celt=0 且 rgelt/pceltFetched 均为 NULL：必须 S_OK。
            assert_eq!(
                (vt.Next)(en.as_raw(), 0, std::ptr::null_mut(), std::ptr::null_mut()),
                S_OK
            );
            let mut zero: [Option<ITfDisplayAttributeInfo>; 0] = [];
            let mut fetched = 99u32;
            assert_eq!(
                (vt.Next)(en.as_raw(), 0, zero.as_mut_ptr().cast(), &mut fetched),
                S_OK
            );
            assert_eq!(fetched, 0);
            let mut dropped = 0u32;
            // Skip 越过末尾：到末尾且返回 S_FALSE
            assert_eq!((vt.Skip)(en.as_raw(), 2), S_FALSE);
            let mut arr: [Option<ITfDisplayAttributeInfo>; 1] = [None];
            assert_eq!(
                (vt.Next)(en.as_raw(), 1, arr.as_mut_ptr().cast(), &mut dropped),
                S_FALSE
            );
            assert_eq!(dropped, 0);
            assert!(arr[0].is_none());
            assert_eq!((vt.Reset)(en.as_raw()), S_OK);
            assert_eq!((vt.Skip)(en.as_raw(), 1), S_OK, "恰好跳过 1 项应 S_OK");
            assert_eq!(
                (vt.Next)(en.as_raw(), 1, arr.as_mut_ptr().cast(), &mut dropped),
                S_FALSE
            );
            assert_eq!(dropped, 0);
            assert_eq!((vt.Reset)(en.as_raw()), S_OK);
            let mut two: [Option<ITfDisplayAttributeInfo>; 2] = [None, None];
            assert_eq!(
                (vt.Next)(en.as_raw(), 2, two.as_mut_ptr().cast(), &mut dropped),
                S_FALSE,
                "只要到 1 项应 S_FALSE"
            );
            assert_eq!(dropped, 1, "S_FALSE 前仍应输出已有项");
            assert!(two[0].is_some());
            assert!(two[1].is_none());
            let mut arr2: [Option<ITfDisplayAttributeInfo>; 1] = [None];
            assert_eq!(
                (vt.Next)(en.as_raw(), 1, arr2.as_mut_ptr().cast(), &mut dropped),
                S_FALSE
            );
            assert_eq!(dropped, 0);
        }
    }

    #[test]
    fn provider_direct_from_factory_and_via_qi() {
        use crate::factory::ClassFactory;
        use windows::core::{IUnknown, Interface};
        use windows::Win32::System::Com::IClassFactory;
        use windows::Win32::UI::TextServices::ITfDisplayAttributeProvider;
        let _g = crate::factory::TEST_COUNT_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 客户按 IID_ITfDisplayAttributeProvider 直接创建：CreateInstance 必须返回 provider 接口指针
        // （而非 IUnknown 身份指针，否则方法的 vtable 槽位错误）。
        let f: IClassFactory = ClassFactory::new().into();
        let prov: ITfDisplayAttributeProvider =
            unsafe { f.CreateInstance::<Option<&IUnknown>, ITfDisplayAttributeProvider>(None) }
                .expect("CreateInstance(provider)");
        let g = GUID_DISPLAY_ATTRIBUTE_INPUT;
        let info = unsafe { prov.GetDisplayAttributeInfo(&g) }.unwrap();
        let got = unsafe { info.GetGUID() }.unwrap();
        assert_eq!(got, GUID_DISPLAY_ATTRIBUTE_INPUT);
        let desc = unsafe { info.GetDescription() }.unwrap();
        assert!(!desc.to_string().is_empty());
        let mut da = TF_DISPLAYATTRIBUTE::default();
        unsafe { info.GetAttributeInfo(&mut da) }.unwrap();
        assert_eq!(da.lsStyle, TF_LS_DOT);
        assert_eq!(da.bAttr, TF_ATTR_INPUT);
        // 未知 GUID → E_INVALIDARG
        let bad = unsafe { prov.GetDisplayAttributeInfo(&crate::guids::CLSID_TEXT_SERVICE) };
        assert!(bad.is_err());
        // IUnknown 创建后 QI 同样可用
        let unk: IUnknown =
            unsafe { f.CreateInstance::<Option<&IUnknown>, IUnknown>(None) }.unwrap();
        let prov2: ITfDisplayAttributeProvider = unk.cast().unwrap();
        let info2 = unsafe { prov2.GetDisplayAttributeInfo(&g) }.unwrap();
        assert_eq!(
            unsafe { info2.GetGUID() }.unwrap(),
            GUID_DISPLAY_ATTRIBUTE_INPUT
        );
        drop(info2);
        drop(prov2);
        drop(unk);
        drop(info);
        drop(prov);
        drop(f);
    }

    #[test]
    fn guid_matches_ids_doc_value() {
        // 与 docs/ids.md §7 登记值一致
        assert_eq!(
            pp_installer::register::guid_string(&GUID_DISPLAY_ATTRIBUTE_INPUT),
            "{9F3C2A71-6B4D-4E8A-B2C5-7D1E9F3A6B80}"
        );
    }
}
