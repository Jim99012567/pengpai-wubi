//! FFI / COM 边界统一 panic 捕获（T2.1）。
//!
//! COM vtable 回调与 DLL 导出均由外部（宿主 / TSF / regsvr32 / 安装器）调用；Rust 1.8x 起
//! panic 跨 `extern "system"` 会直接 abort 宿主进程。此处在每个边界用：
//! - [`ffi_catch!`]：返回 `HRESULT` 的导出函数（`DllGetClassObject` / `DllCanUnloadNow` /
//!   `DllRegisterServer` / `DllUnregisterServer`）；
//! - [`ffi_catch_com!`]：返回 `windows::core::Result<T>` 的 COM 接口方法（`IClassFactory`、
//!   `ITfTextInputProcessorEx`、sink、`ITfEditSession` 等）。
//!
//! 所有边界统一包一层 `catch_unwind`，把 panic 转为 `E_FAIL`，保证输入法不因内部错误崩溃宿主。

/// 导出函数边界：闭包返回 `windows::core::Result<HRESULT>`；panic 统一转 `E_FAIL`。
macro_rules! ffi_catch {
    ($body:expr) => {{
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> windows::core::Result<windows::core::HRESULT> { $body },
        )) {
            Ok(Ok(hr)) => hr,
            Ok(Err(e)) => e.code(),
            Err(_) => windows::Win32::Foundation::E_FAIL,
        }
    }};
}

/// COM 接口方法边界：闭包返回 `windows::core::Result<T>`；panic 统一转 `E_FAIL`。
macro_rules! ffi_catch_com {
    ($body:expr) => {{
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)) {
            Ok(r) => r,
            Err(_) => Err(windows::core::Error::from(
                windows::Win32::Foundation::E_FAIL,
            )),
        }
    }};
}

#[cfg(test)]
mod tests {
    use windows::core::{implement, IUnknown, Ref, Result, BOOL, GUID, HRESULT};
    use windows::Win32::Foundation::{E_FAIL, E_POINTER, S_FALSE, S_OK};
    use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};

    #[test]
    fn ffi_catch_converts_panic_and_passes_results() {
        assert_eq!(ffi_catch!(Ok(S_OK)), S_OK);
        assert_eq!(ffi_catch!(Ok(S_FALSE)), S_FALSE);
        assert_eq!(ffi_catch!(Ok(E_POINTER)), E_POINTER);
        assert_eq!(
            ffi_catch!(Err(windows::core::Error::from(E_POINTER))),
            E_POINTER
        );
        assert_eq!(ffi_catch!(panic!("export boom")), E_FAIL);
    }

    #[test]
    fn ffi_catch_com_converts_panic() {
        let ok: windows::core::Result<bool> = ffi_catch_com!({ Ok(true) });
        assert!(ok.unwrap());
        let bad: windows::core::Result<()> = ffi_catch_com!({ panic!("com boom") });
        assert_eq!(bad.unwrap_err().code(), E_FAIL);
        let hr: windows::core::Result<HRESULT> = ffi_catch_com!({ Ok(S_OK) });
        assert_eq!(hr.unwrap(), S_OK);
    }

    #[implement(IClassFactory)]
    struct PanicFactory;

    impl IClassFactory_Impl for PanicFactory_Impl {
        fn CreateInstance(
            &self,
            _punkouter: Ref<'_, IUnknown>,
            _riid: *const GUID,
            _ppvobject: *mut *mut core::ffi::c_void,
        ) -> Result<()> {
            ffi_catch_com!({ panic!("simulated COM impl panic") })
        }

        fn LockServer(&self, _flock: BOOL) -> Result<()> {
            ffi_catch_com!({ Ok(()) })
        }
    }

    #[test]
    fn ffi_catch_com_converts_panic_across_vtable() {
        // 真实经过 windows-rs 生成的 vtable 调用：若未捕获 panic 会跨 extern "system" abort。
        let f: IClassFactory = PanicFactory.into();
        let r: windows::core::Result<IUnknown> =
            unsafe { f.CreateInstance::<Option<&IUnknown>, IUnknown>(None) };
        let e = r.expect_err("panic 应被捕获并转成 Err(E_FAIL)");
        assert_eq!(e.code(), E_FAIL);
    }
}
