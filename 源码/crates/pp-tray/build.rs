//! 嵌入托盘专用图标（用户选定 `logo/任务栏图标-背景色方案-2026-12-22/02-冰川蓝-D9EAFF.ico`，
//! 派生 `assets/brand/tray_icon_{x64,x86}.obj`；设置/安装器继续用透明 `pengpai.ico`）。

fn main() {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let file = match arch.as_str() {
        "x86_64" => "tray_icon_x64.obj",
        "x86" => "tray_icon_x86.obj",
        _ => return,
    };
    let manifest =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let obj = manifest.join("../../assets/brand").join(file);
    println!("cargo:rerun-if-changed={}", obj.display());
    if obj.is_file() {
        println!("cargo:rustc-link-arg={}", obj.display());
    }
}
