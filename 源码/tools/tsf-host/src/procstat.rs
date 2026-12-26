//! 进程资源快照（T4.4）：工作集 / 私有字节 / PSS / 私有工作集 / 共享工作集 / 句柄 / GDI / USER。
//!
//! 只依赖 Win32（`windows` crate）：
//! - `GetProcessMemoryInfo(PROCESS_MEMORY_COUNTERS_EX)` → `WorkingSetSize`、`PrivateUsage`；
//! - `VirtualQueryEx` 枚举已提交区域，按 4 KB 页批量 `QueryWorkingSetEx`：
//!   `PSAPI_WORKING_SET_EX_BLOCK.Flags` 的 bit0=Valid、bits1..3=ShareCount、bit15=Shared；
//!   共享页按 `1/ShareCount` 计入 PSS，非共享页整页计入；私有/共享工作集分别累计；
//! - `GetProcessHandleCount`；`GetGuiResources(GR_GDIOBJECTS/GR_USEROBJECTS)`。
//!
//! 用途：`--test t44` 在 DLL 加载前、激活后、冷首键后、热按键序列后各打一份快照，
//! 以及独立脚本对同一进程交叉核对。

use std::mem::size_of;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Memory::{VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, QueryWorkingSetEx, PROCESS_MEMORY_COUNTERS_EX,
    PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS, GR_USEROBJECTS,
};

const PAGE: u64 = 4096;
const WS_BATCH_PAGES: usize = 4096;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ProcStat {
    pub(crate) ws_kb: u64,
    pub(crate) private_kb: u64,
    pub(crate) pss_kb: u64,
    pub(crate) priv_ws_kb: u64,
    pub(crate) shared_ws_kb: u64,
    pub(crate) handles: u32,
    pub(crate) gdi: u32,
    pub(crate) user: u32,
}

impl ProcStat {
    /// 形如 `ws_kb=.. private_kb=.. pss_kb=.. priv_ws_kb=.. shared_ws_kb=.. handles=.. gdi=.. user=..`
    pub(crate) fn fields(&self) -> String {
        format!(
            "ws_kb={} private_kb={} pss_kb={} priv_ws_kb={} shared_ws_kb={} handles={} gdi={} user={}",
            self.ws_kb,
            self.private_kb,
            self.pss_kb,
            self.priv_ws_kb,
            self.shared_ws_kb,
            self.handles,
            self.gdi,
            self.user
        )
    }
}

fn flush_batch(
    h: HANDLE,
    batch: &mut Vec<PSAPI_WORKING_SET_EX_INFORMATION>,
    pss_units: &mut u64,
    priv_pages: &mut u64,
    shared_pages: &mut u64,
) {
    if batch.is_empty() {
        return;
    }
    let cb = (batch.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
    let ok =
        unsafe { QueryWorkingSetEx(h, batch.as_mut_ptr() as *mut core::ffi::c_void, cb) }.is_ok();
    if ok {
        for info in batch.iter() {
            // SAFETY: PSAPI_WORKING_SET_EX_BLOCK 是 usize 位域 union。
            let flags = unsafe { info.VirtualAttributes.Flags } as u64;
            if flags & 1 == 0 {
                continue; // 不在工作集
            }
            let shared = (flags >> 15) & 1 != 0;
            let sc = (flags >> 1) & 7;
            if shared && sc > 0 {
                *shared_pages += 1;
                *pss_units += 1024u64.div_ceil(sc); // 向上取整（1/1024 页单位）
            } else {
                *priv_pages += 1;
                *pss_units += 1024;
            }
        }
    }
    batch.clear();
}

/// 采集当前进程资源快照。
pub(crate) fn snapshot() -> ProcStat {
    unsafe {
        let h = GetCurrentProcess();
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let _ = GetProcessMemoryInfo(
            h,
            &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX
                as *mut windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS,
            pmc.cb,
        );
        let mut handles = 0u32;
        let _ = GetProcessHandleCount(h, &mut handles);
        let gdi = GetGuiResources(h, GR_GDIOBJECTS);
        let user = GetGuiResources(h, GR_USEROBJECTS);

        let mut pss_units: u64 = 0;
        let mut priv_pages: u64 = 0;
        let mut shared_pages: u64 = 0;
        let mut batch: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = Vec::with_capacity(WS_BATCH_PAGES);
        let mut addr: u64 = 0;
        const MAX_USER_ADDR: u64 = 0x7FFF_FFFF_0000;
        while addr < MAX_USER_ADDR {
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let got = VirtualQueryEx(
                h,
                Some(addr as *const core::ffi::c_void),
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            );
            if got == 0 {
                break;
            }
            let base = mbi.BaseAddress as usize as u64;
            let size = mbi.RegionSize as u64;
            if size == 0 {
                break;
            }
            if mbi.State == MEM_COMMIT {
                let end = base.saturating_add(size);
                let mut p = (base + PAGE - 1) & !(PAGE - 1);
                while p < end {
                    batch.push(PSAPI_WORKING_SET_EX_INFORMATION {
                        VirtualAddress: p as *mut core::ffi::c_void,
                        VirtualAttributes: Default::default(),
                    });
                    p += PAGE;
                    if batch.len() >= WS_BATCH_PAGES {
                        flush_batch(
                            h,
                            &mut batch,
                            &mut pss_units,
                            &mut priv_pages,
                            &mut shared_pages,
                        );
                    }
                }
            }
            addr = base.saturating_add(size);
        }
        flush_batch(
            h,
            &mut batch,
            &mut pss_units,
            &mut priv_pages,
            &mut shared_pages,
        );

        ProcStat {
            ws_kb: (pmc.WorkingSetSize as u64) / 1024,
            private_kb: (pmc.PrivateUsage as u64) / 1024,
            pss_kb: pss_units.saturating_mul(PAGE) / (1024 * 1024),
            priv_ws_kb: priv_pages.saturating_mul(PAGE) / 1024,
            shared_ws_kb: shared_pages.saturating_mul(PAGE) / 1024,
            handles,
            gdi,
            user,
        }
    }
}

/// 打印一行 `t44.mem stage=<stage> ...`。
pub(crate) fn print_stage(stage: &str) {
    let s = snapshot();
    println!("t44.mem stage={stage} {}", s.fields());
}
