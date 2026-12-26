//! 鹏派五笔设置程序（PengPaiSettings.exe，T3.2 主体）。
//!
//! 5 页（常规/候选/按键/词库/关于）；`--page general|candidate|keys|dict|about`（也接受
//! `--page=<name>` 及中文名，语言栏菜单 `--page=settings|dict|about` 兼容）。
//! GUI 子系统（`windows_subsystem = "windows"`，不弹控制台）；DPI 感知 PMv2。

#![cfg_attr(not(test), windows_subsystem = "windows")]
#![allow(non_snake_case)]

mod dictmgr;
mod keyboard;
mod settings;
mod ui;

use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--keyboard") {
        std::process::exit(keyboard::run());
    }
    let mut page = 0usize;
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--page" {
            if i + 1 < args.len() {
                page = ui::parse_page(&args[i + 1]);
                i += 2;
                continue;
            }
        } else if let Some(v) = a.strip_prefix("--page=") {
            page = ui::parse_page(v);
        }
        i += 1;
    }
    let code = ui::run(page);
    std::process::exit(code);
}
