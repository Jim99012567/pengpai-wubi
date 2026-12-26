//! 嵌入品牌应用图标（`assets/brand/pengpai_icon_{x64,x86}.obj`，由 `pengpai_icon.res` 经 cvtres 生成）。
//!
//! 本机 SDK 未带 `rc.exe`，因此仓库只保存 cvtres 产出的 COFF 资源对象，构建期按目标架构选择并交给
//! MSVC 链接器，不依赖构建机上的资源编译器。资源 ID：`RT_GROUP_ICON` = 1（`LoadImageW(hinst, 1, ...)`）。

fn main() {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let file = match arch.as_str() {
        "x86_64" => "pp_settings_combined_x64.obj",
        "x86" => "pp_settings_combined_x86.obj",
        _ => return,
    };
    let manifest =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let obj = manifest.join("../../assets/brand").join(file);
    println!("cargo:rerun-if-changed={}", obj.display());
    if obj.is_file() {
        println!("cargo:rustc-link-arg={}", obj.display());
    }
    // 资源对象已合并应用清单（RT_MANIFEST，Common Controls v6 视觉样式 + PMv2 DPI 声明）；
    // 本机 MSVC 无 mt.exe，清单由 cvtres 与图标一起生成单一 COFF 资源对象。
}
