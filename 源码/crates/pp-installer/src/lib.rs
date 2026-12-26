//! COM / profile / category / 键盘列表注册逻辑（库部分，可被 pp-tsf 复用）。
//!
//! T0.5：x64/x86 注册表视图（`KEY_WOW64_*`，进程位数无关）、`AddLanguageProfile`/`RegisterProfile`
//! 双 API、`InstallLayoutOrTip` 安装/移除（含 HKCU 值兜底）、幂等注册与完整清理；
//! 完整安装/卸载流程（文件复制、卸载页）在 T4.1 落地。

pub mod ids;
pub mod install;
pub mod register;

use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};

/// 当前模块（DLL 或 EXE）的绝对路径。
///
/// 本函数被静态链接进 `PengPaiTSF.dll` 与安装器 EXE：`GetModuleFileNameW(NULL)` 只返回宿主
/// 进程 EXE（如浏览器/tsf-host），会解析不到安装目录里的设置程序/词典。这里用函数地址所在
/// 模块句柄（`FROM_ADDRESS`），DLL 内调用得到 DLL 自身路径，EXE 内调用得到 EXE 自身路径。
pub fn current_module_path() -> Result<String> {
    let mut hmod = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(current_module_path as *const () as *const u16),
            &mut hmod,
        )?;
    }
    let mut buf = vec![0u16; 2048];
    let n = unsafe { GetModuleFileNameW(Some(hmod), &mut buf) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(String::from_utf16_lossy(&buf[..n]))
}
