//! 嵌入品牌应用图标（同 `pp-settings/build.rs`：`assets/brand/pengpai_icon_{x64,x86}.obj`）。

fn main() {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let file = match arch.as_str() {
        "x86_64" => "pengpai_icon_x64.obj",
        "x86" => "pengpai_icon_x86.obj",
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
