//! 鹏派五笔 TSF 文本服务（cdylib：pp_tsf.dll，打包后改名 PengPaiTSF.dll）。
//!
//! T0.4 最小闭环 → **T2.1 COM 基础设施加固**：
//! - 导出 `DllGetClassObject` / `DllCanUnloadNow` / `DllRegisterServer` / `DllUnregisterServer`；
//! - `IClassFactory`（类厂 + `OBJECT_COUNT`/`LOCK_COUNT` 计数，`DllCanUnloadNow` 依据）；
//! - 所有导出与 COM 接口方法经 `ffi_catch!`/`ffi_catch_com!` 边界捕获 panic → `E_FAIL`；
//! - 失败路径不泄漏/不双减对象计数（T2.1 修复）；错误参数返回 `E_POINTER` / `E_NOINTERFACE` /
//!   `CLASS_E_NOAGGREGATION` / `CLASS_E_CLASSNOTAVAILABLE` 且输出指针置 NULL。
//!
//! T2.2：`ITfThreadMgrEventSink`/`ITfTextEditSink`/`ITfCompositionSink`/`ITfCompartmentEventSink`
//! 生命周期与 TSF 事件（焦点绑定编辑 sink、中英/全半角/标点/简繁 compartment 监听与写回），
//! `Activate/Deactivate` 幂等且释放全部 advise。
//!
//! T2.3：按键管线接 `pp-core::Engine`（`OnTestKeyDown/Up` 与 `OnKeyDown/Up` 共用
//! `Engine::predict_event` 纯判定、`process_event` 真正执行；`keymap` 做 `lParam`/修饰键跟踪/
//! `ToUnicodeEx` VK 字符映射/单按识别；引擎输出驱动组合串与上屏，模式变化写回 compartment）。

#![allow(non_snake_case)]

#[macro_use]
mod ffi;
mod candidate;
mod compartment;
mod config_runtime;
mod custom_dicts;
mod dict_runtime;
mod display_attr;
mod edit;
mod factory;
mod guids;
mod keymap;
mod langbar;
mod phrase_panel;
mod status_bar;
mod text_service;
mod trace;

/// L-13：PP_* 测试路径/日志覆盖只在 test 或显式 `test-overrides` feature 构建生效；发布构建忽略。
pub(crate) fn test_env_override(name: &str) -> Option<std::ffi::OsString> {
    #[cfg(any(test, feature = "test-overrides"))]
    {
        let v = std::env::var_os(name)?;
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    }
    #[cfg(not(any(test, feature = "test-overrides")))]
    {
        let _ = name;
        None
    }
}
mod user_runtime;

use std::ffi::c_void;
use windows::core::{IUnknown, Interface, GUID, HRESULT};
use windows::Win32::Foundation::{E_POINTER, S_FALSE, S_OK};
use windows::Win32::System::Com::IClassFactory;

/// 导出：取得类厂（由 COM/TSF 调用）。
// COM 导出签名固定为 safe extern；指针由调用方（COM）保证有效，内部先做空指针检查。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    ffi_catch!({
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return Ok(E_POINTER);
        }
        // COM 约定：失败时输出指针为 NULL。
        unsafe { *ppv = std::ptr::null_mut() };
        if unsafe { *rclsid } != guids::CLSID_TEXT_SERVICE {
            return Err(factory::class_not_available_err());
        }
        let want = unsafe { *riid };
        trace::trace!(
            "DllGetClassObject riid_is_icf={} riid_is_unk={}",
            want == IClassFactory::IID,
            want == IUnknown::IID
        );
        let factory: IClassFactory = factory::ClassFactory::new().into();
        let unk: IUnknown = factory.cast()?;
        // 注意：必须按请求的接口分别取出接口指针再 into_raw。
        // 若让 if/else 统一推断为 IUnknown，会把 IUnknown 身份指针（vtable 无 CreateInstance 槽）返回给 COM。
        let raw = if want == IClassFactory::IID {
            let icf: IClassFactory = unk.cast()?;
            icf.into_raw()
        } else if want == IUnknown::IID {
            unk.into_raw()
        } else {
            return Ok(windows::Win32::Foundation::E_NOINTERFACE);
        };
        unsafe { *ppv = raw };
        trace::trace!("DllGetClassObject ok ptr={raw:?}");
        Ok(S_OK)
    })
}

/// 导出：模块是否可卸载（无存活类厂/文本服务对象且无 LockServer 锁时返回 S_OK）。
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    ffi_catch!({
        if factory::object_count() == 0 && factory::lock_count() == 0 {
            Ok(S_OK)
        } else {
            Ok(S_FALSE)
        }
    })
}

/// 导出：regsvr32 调用 —— 写 COM 注册（CLSID -> 当前 DLL 路径）；按 DLL 自身位数写入对应注册表视图。
#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    ffi_catch!({
        let dll = pp_installer::current_module_path()?;
        let view = if cfg!(target_pointer_width = "64") {
            pp_installer::register::RegView::Native64
        } else {
            pp_installer::register::RegView::Wow32
        };
        pp_installer::register::register_com_server_view(view, &dll)?;
        Ok(S_OK)
    })
}

/// 导出：regsvr32 /u 调用 —— 删除本 DLL 位数对应视图的 COM 注册键。
#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    ffi_catch!({
        let view = if cfg!(target_pointer_width = "64") {
            pp_installer::register::RegView::Native64
        } else {
            pp_installer::register::RegView::Wow32
        };
        pp_installer::register::unregister_com_server_view(view)?;
        Ok(S_OK)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factory::{lock_count, object_count, ClassFactory, TEST_COUNT_LOCK};
    use std::ptr;
    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOINTERFACE,
    };
    use windows::Win32::UI::TextServices::ITfTextInputProcessorEx;

    const BAD_IID: GUID = GUID::from_u128(0x1111_1111_2222_3333_4444_5555_6666_7777);

    fn lock_counts() -> std::sync::MutexGuard<'static, ()> {
        TEST_COUNT_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 直接走 `IClassFactory` vtable（绕过 windows-rs 包装）以覆盖错误参数路径。
    fn raw_create(
        f: &IClassFactory,
        outer: *mut c_void,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        unsafe { (f.vtable().CreateInstance)(f.as_raw(), outer, riid, ppv) }
    }

    #[test]
    fn factory_create_instance_and_qi() {
        let _g = lock_counts();
        let f: IClassFactory = ClassFactory::new().into();
        let unk: IUnknown = unsafe { f.CreateInstance::<Option<&IUnknown>, IUnknown>(None) }
            .expect("CreateInstance");
        let tip: ITfTextInputProcessorEx = unk.cast().expect("QI ITfTextInputProcessorEx");
        let key: windows::Win32::UI::TextServices::ITfKeyEventSink =
            unk.cast().expect("QI ITfKeyEventSink");
        let thread_sink: windows::Win32::UI::TextServices::ITfThreadMgrEventSink =
            unk.cast().expect("QI ITfThreadMgrEventSink");
        let edit_sink: windows::Win32::UI::TextServices::ITfTextEditSink =
            unk.cast().expect("QI ITfTextEditSink");
        let comp_sink: windows::Win32::UI::TextServices::ITfCompartmentEventSink =
            unk.cast().expect("QI ITfCompartmentEventSink");
        let composition_sink: windows::Win32::UI::TextServices::ITfCompositionSink =
            unk.cast().expect("QI ITfCompositionSink");
        let attr_provider: windows::Win32::UI::TextServices::ITfDisplayAttributeProvider =
            unk.cast().expect("QI ITfDisplayAttributeProvider");
        assert!(!tip.as_raw().is_null());
        assert!(!key.as_raw().is_null());
        assert!(!thread_sink.as_raw().is_null());
        assert!(!edit_sink.as_raw().is_null());
        assert!(!comp_sink.as_raw().is_null());
        assert!(!composition_sink.as_raw().is_null());
        assert!(!attr_provider.as_raw().is_null());
        drop(attr_provider);
        drop(composition_sink);
        drop(comp_sink);
        drop(edit_sink);
        drop(thread_sink);
        drop(key);
        drop(tip);
        drop(unk);
        drop(f);
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn dll_get_class_object_roundtrip() {
        let _g = lock_counts();
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);

        // 请求 IClassFactory
        let mut ppv: *mut c_void = ptr::null_mut();
        let hr = DllGetClassObject(&guids::CLSID_TEXT_SERVICE, &IClassFactory::IID, &mut ppv);
        assert_eq!(hr, S_OK, "DllGetClassObject hr");
        assert!(!ppv.is_null());
        assert_eq!(object_count(), 1);
        assert_eq!(DllCanUnloadNow(), S_FALSE, "类厂存活时不可卸载");
        let f: IClassFactory = unsafe { IClassFactory::from_raw(ppv) };
        let unk: IUnknown = unsafe { f.CreateInstance::<Option<&IUnknown>, IUnknown>(None) }
            .expect("CreateInstance via DllGetClassObject");
        assert!(!unk.as_raw().is_null());
        assert_eq!(object_count(), 2, "类厂 + 文本服务");
        drop(unk);
        drop(f);
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);

        // 请求 IUnknown -> 可 QI 回 IClassFactory
        let mut ppv2: *mut c_void = ptr::null_mut();
        let hr = DllGetClassObject(&guids::CLSID_TEXT_SERVICE, &IUnknown::IID, &mut ppv2);
        assert_eq!(hr, S_OK);
        let unk2: IUnknown = unsafe { IUnknown::from_raw(ppv2) };
        let f2: IClassFactory = unk2.cast().expect("QI IClassFactory from IUnknown");
        drop(f2);
        drop(unk2);
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn dll_get_class_object_errors_and_no_leak() {
        let _g = lock_counts();

        // 空指针 -> E_POINTER
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            DllGetClassObject(ptr::null(), &IClassFactory::IID, &mut out),
            E_POINTER
        );
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            DllGetClassObject(&guids::CLSID_TEXT_SERVICE, ptr::null(), &mut out),
            E_POINTER
        );
        assert_eq!(
            DllGetClassObject(
                &guids::CLSID_TEXT_SERVICE,
                &IClassFactory::IID,
                ptr::null_mut()
            ),
            E_POINTER
        );

        // 未知 CLSID -> CLASS_E_CLASSNOTAVAILABLE，输出指针置 NULL
        let bad_clsid = GUID::from_u128(0xdead_beef_dead_beef_dead_beef_dead_beef);
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            DllGetClassObject(&bad_clsid, &IClassFactory::IID, &mut out),
            CLASS_E_CLASSNOTAVAILABLE
        );
        assert!(out.is_null());

        // 不支持的 IID -> E_NOINTERFACE，输出指针置 NULL，计数归零
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            DllGetClassObject(&guids::CLSID_TEXT_SERVICE, &BAD_IID, &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn factory_create_instance_rejects_bad_args_without_leak() {
        let _g = lock_counts();
        let f: IClassFactory = ClassFactory::new().into();
        assert_eq!(object_count(), 1);

        // 有效 riid，但 ppv 为空 -> E_POINTER
        assert_eq!(
            raw_create(
                &f,
                ptr::null_mut(),
                &ITfTextInputProcessorEx::IID,
                ptr::null_mut()
            ),
            E_POINTER
        );
        assert_eq!(object_count(), 1);

        // riid 为空 -> E_NOINTERFACE，不构造对象
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            raw_create(&f, ptr::null_mut(), ptr::null(), &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(object_count(), 1);

        // 不支持接口 -> E_NOINTERFACE；文本服务对象已构造后失败也必须归还计数（T2.1 修复点）
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            raw_create(&f, ptr::null_mut(), &BAD_IID, &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(object_count(), 1, "失败路径不得残留/双减对象计数");

        // 聚合（punkouter 非空）-> CLASS_E_NOAGGREGATION
        let outer: IUnknown = ClassFactory::new().into();
        assert_eq!(object_count(), 2);
        let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            raw_create(&f, outer.as_raw(), &ITfTextInputProcessorEx::IID, &mut out),
            CLASS_E_NOAGGREGATION
        );
        assert!(out.is_null());
        assert_eq!(object_count(), 2);
        drop(outer);
        drop(f);
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn factory_counts_and_lockserver_transitions() {
        let _g = lock_counts();
        assert_eq!(object_count(), 0);
        assert_eq!(lock_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);

        let f: IClassFactory = ClassFactory::new().into();
        assert_eq!(object_count(), 1);
        assert_eq!(DllCanUnloadNow(), S_FALSE);

        // LockServer 计数与饱和减（多余 FALSE 不应减成负数）
        unsafe {
            f.LockServer(true).unwrap();
            f.LockServer(true).unwrap();
            assert_eq!(lock_count(), 2);
            assert_eq!(DllCanUnloadNow(), S_FALSE);
            f.LockServer(false).unwrap();
            assert_eq!(lock_count(), 1);
            f.LockServer(false).unwrap();
            f.LockServer(false).unwrap();
            f.LockServer(false).unwrap();
        }
        assert_eq!(lock_count(), 0, "LockServer(FALSE) 需饱和减");
        assert_eq!(DllCanUnloadNow(), S_FALSE, "类厂本身仍存活");

        // 创建文本服务对象 -> 计数 2；释放对象与类厂后回到 0
        let tip: ITfTextInputProcessorEx =
            unsafe { f.CreateInstance::<Option<&IUnknown>, ITfTextInputProcessorEx>(None) }
                .unwrap();
        assert_eq!(object_count(), 2);
        drop(tip);
        assert_eq!(object_count(), 1);
        drop(f);
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn secondary_com_objects_keep_dll_alive_until_all_released() {
        let _g = lock_counts();
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
        let info = crate::display_attr::get_info(&guids::GUID_DISPLAY_ATTRIBUTE_INPUT).unwrap();
        assert_eq!(object_count(), 1, "显示属性信息对象需计数");
        let en = crate::display_attr::new_enum();
        assert_eq!(object_count(), 2, "显示属性枚举器需计数");
        let sink: windows::Win32::UI::TextServices::ITfCompositionSink =
            crate::candidate::UiCompositionSink::new().into();
        assert_eq!(object_count(), 3, "候选 UI sink 需计数");
        let ctl = crate::langbar::LangBarCtl::new(std::rc::Weak::new(), true);
        let item: windows::Win32::UI::TextServices::ITfLangBarItemButton =
            crate::langbar::LangBarItem::new(ctl).into();
        assert_eq!(object_count(), 4, "语言栏条目需计数");
        let probe_guard = crate::factory::ObjectGuard::new();
        assert_eq!(object_count(), 5, "异步探测/会话守卫需计数");
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        drop(info);
        assert_eq!(object_count(), 4);
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        drop(en);
        assert_eq!(object_count(), 3);
        drop(sink);
        assert_eq!(object_count(), 2);
        drop(item);
        assert_eq!(object_count(), 1);
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        drop(probe_guard);
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn drop_order_text_service_cleans_state_before_count_release() {
        let _g = lock_counts();
        assert_eq!(object_count(), 0);
        let svc = crate::text_service::TextService::new();
        let weak_st = svc.state_weak();
        assert!(weak_st.upgrade().is_some());
        assert_eq!(object_count(), 1);
        drop(svc);
        assert!(
            weak_st.upgrade().is_none(),
            "State 必须随 TextService 一同释放"
        );
        assert_eq!(object_count(), 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn guid_constants_match_docs() {
        use pp_installer::register::{guid_string, keyboard_list_value_name, layout_or_tip_string};
        assert_eq!(
            guid_string(&guids::CLSID_TEXT_SERVICE),
            "{7B1E9C2A-4D6F-4E8B-9C3A-6F2D8E1B4A70}"
        );
        assert_eq!(
            guid_string(&pp_installer::ids::GUID_PROFILE),
            "{3F5A8C41-9D2E-4B7A-8F6C-1A2D3E4F5B60}"
        );
        assert_eq!(pp_installer::ids::LANGID_ZH_CN, 0x0804);
        assert_eq!(pp_installer::ids::TEXT_SERVICE_DESC, "鹏派五笔");
        assert_eq!(
            layout_or_tip_string(),
            "0x0804:{7B1E9C2A-4D6F-4E8B-9C3A-6F2D8E1B4A70}{3F5A8C41-9D2E-4B7A-8F6C-1A2D3E4F5B60}"
        );
        assert_eq!(
            keyboard_list_value_name(),
            "0804:{7B1E9C2A-4D6F-4E8B-9C3A-6F2D8E1B4A70}{3F5A8C41-9D2E-4B7A-8F6C-1A2D3E4F5B60}"
        );
    }

    // 注：Activate/Deactivate 需真实 TSF 宿主线程（窗口消息循环 + TSF 唤醒）。裸测试线程里
    // ITfKeystrokeMgr::AdviseKeyEventSink 稳定返回 E_INVALIDARG（fForeground true/false 均如此），
    // 故 Activate 路径由真实宿主（记事本）e2e 验证（T0.4 复验 / T0.6 自测宿主）。
}
