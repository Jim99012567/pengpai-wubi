//! `IClassFactory` 与进程内对象计数（`DllCanUnloadNow` 依据）。
//!
//! 计数口径（T2.1 加固）：
//! - `OBJECT_COUNT` = 存活的类厂对象 + 文本服务对象 + 全部次级 COM 对象（显示属性/枚举器、
//!   异步编辑/探测会话、语言栏条目、候选 UI 组合 sink 等，统一经 `ObjectGuard` 构造 +1、Drop -1）；
//!   `TextService` 的 State 字段声明在计数守卫之前，确保先完成 State/窗口/线程清理再减计数；
//! - `LOCK_COUNT` = `IClassFactory::LockServer(TRUE)` 次数（`FALSE` 饱和减，非法多余调用不产生负数）；
//! - `DllCanUnloadNow` 仅在两者都为 0 时返回 `S_OK`，否则 `S_FALSE` 阻止卸载。
use crate::text_service::TextService;
use std::sync::atomic::{AtomicI32, Ordering};
use windows::core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_POINTER,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::TextServices::{
    ITfCompartmentEventSink, ITfCompositionSink, ITfDisplayAttributeProvider, ITfKeyEventSink,
    ITfTextEditSink, ITfTextInputProcessor, ITfTextInputProcessorEx, ITfThreadMgrEventSink,
};

/// 存活的对象数（类厂 + 文本服务实例）。
pub static OBJECT_COUNT: AtomicI32 = AtomicI32::new(0);
/// `LockServer(TRUE)` 计数。
pub static LOCK_COUNT: AtomicI32 = AtomicI32::new(0);

/// 测试用互斥：对象计数是进程级全局量，Rust 单测默认并行执行，所有触及 COM 对象的测试需先持有该锁。
#[cfg(test)]
pub(crate) static TEST_COUNT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 计数 +1（`Relaxed` 足够：只用于 0/非 0 判定与测试观测，不参与内存可见性同步；用 SeqCst 保持确定性）。
pub(crate) fn count_inc(counter: &AtomicI32) {
    counter.fetch_add(1, Ordering::SeqCst);
}

/// 计数饱和 -1（防止异常/多余调用把计数减成负数导致 `DllCanUnloadNow` 永不返回 S_OK）。
pub(crate) fn count_dec(counter: &AtomicI32) {
    // 注意：i32::saturating_sub 饱和到 i32::MIN 而非 0；这里钳制到 0。
    let _ = counter.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
        Some(if v > 0 { v - 1 } else { 0 })
    });
}

pub(crate) fn object_count() -> i32 {
    OBJECT_COUNT.load(Ordering::SeqCst)
}

pub(crate) fn lock_count() -> i32 {
    LOCK_COUNT.load(Ordering::SeqCst)
}

/// H-08：任一外部可见 COM 对象持有的对象计数守卫；构造 +1，最终 Drop 饱和 -1。
/// 字段名 `_guard` 用于随宿主接口生命周期自动释放。
pub(crate) struct ObjectGuard;

impl ObjectGuard {
    pub(crate) fn new() -> Self {
        count_inc(&OBJECT_COUNT);
        Self
    }
}

impl Drop for ObjectGuard {
    fn drop(&mut self) {
        count_dec(&OBJECT_COUNT);
    }
}

#[implement(IClassFactory)]
pub(crate) struct ClassFactory;

impl ClassFactory {
    pub(crate) fn new() -> Self {
        count_inc(&OBJECT_COUNT);
        Self
    }
}

impl Drop for ClassFactory {
    fn drop(&mut self) {
        count_dec(&OBJECT_COUNT);
    }
}

/// 按请求的 IID 返回文本服务对象上的对应接口（返回拥有 +1 引用的裸接口指针）；
/// 未知 IID / 空指针返回 `E_NOINTERFACE`。
///
/// 注意：必须按具体接口类型 `cast` 后 `into_raw`——若统一推断为 `IUnknown`，
/// `cast::<IUnknown>()` 会返回对象身份指针（`IInspectable` vtable：槽 3+ 是 GetIids/…），
/// 直接调用请求接口的方法会落错槽位（T2.4 修复：provider 请求直接调用 GetDisplayAttributeInfo
/// 落到 GetRuntimeClassName 崩溃；TSF 客户端因先 QI 而此前未暴露）。
pub(crate) fn query_service_raw(
    unk: &IUnknown,
    riid: *const GUID,
) -> Result<*mut core::ffi::c_void> {
    if riid.is_null() {
        return Err(E_NOINTERFACE.into());
    }
    let iid = unsafe { *riid };
    if iid == IUnknown::IID {
        return Ok(unk.clone().into_raw());
    }
    if iid == ITfTextInputProcessorEx::IID {
        let p: ITfTextInputProcessorEx = unk.cast()?;
        return Ok(p.into_raw());
    }
    if iid == ITfTextInputProcessor::IID {
        let p: ITfTextInputProcessor = unk.cast()?;
        return Ok(p.into_raw());
    }
    if iid == ITfThreadMgrEventSink::IID {
        let p: ITfThreadMgrEventSink = unk.cast()?;
        return Ok(p.into_raw());
    }
    if iid == ITfKeyEventSink::IID {
        let p: ITfKeyEventSink = unk.cast()?;
        return Ok(p.into_raw());
    }
    if iid == ITfCompositionSink::IID {
        let p: ITfCompositionSink = unk.cast()?;
        return Ok(p.into_raw());
    }
    if iid == ITfTextEditSink::IID {
        let p: ITfTextEditSink = unk.cast()?;
        return Ok(p.into_raw());
    }
    if iid == ITfCompartmentEventSink::IID {
        let p: ITfCompartmentEventSink = unk.cast()?;
        return Ok(p.into_raw());
    }
    if iid == ITfDisplayAttributeProvider::IID {
        let p: ITfDisplayAttributeProvider = unk.cast()?;
        return Ok(p.into_raw());
    }
    Err(E_NOINTERFACE.into())
}

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut core::ffi::c_void,
    ) -> Result<()> {
        ffi_catch_com!({
            if ppvobject.is_null() {
                return Err(E_POINTER.into());
            }
            // COM 约定：失败时输出指针必须为 NULL（防止调用方误用未初始化值）。
            unsafe { *ppvobject = std::ptr::null_mut() };
            if riid.is_null() {
                return Err(E_NOINTERFACE.into());
            }
            if !punkouter.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            crate::trace::trace!(
                "IClassFactory::CreateInstance riid_is_unk={} riid_is_tip={}",
                unsafe { *riid } == IUnknown::IID,
                unsafe { *riid } == ITfTextInputProcessor::IID
            );
            // TextService::new 计入 OBJECT_COUNT，Drop 归还；任何失败路径随 unk 释放自动归零。
            let unk: IUnknown = TextService::new().into();
            let raw = query_service_raw(&unk, riid)?;
            unsafe { *ppvobject = raw };
            crate::trace::trace!("IClassFactory::CreateInstance ok");
            Ok(())
        })
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        ffi_catch_com!({
            if flock.as_bool() {
                count_inc(&LOCK_COUNT);
            } else {
                count_dec(&LOCK_COUNT);
            }
            Ok(())
        })
    }
}

pub(crate) fn class_not_available_err() -> windows::core::Error {
    CLASS_E_CLASSNOTAVAILABLE.into()
}
