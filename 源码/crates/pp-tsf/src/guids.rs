//! 固定 GUID 常量（与 `docs/ids.md` 同步；统一在 `pp-installer::ids` 定义，避免 DLL/安装器不一致）。
//! Profile GUID / LANGID 由 `pp-installer` 注册侧直接引用；本模块重导出 DLL 侧用到的 GUID。
pub use pp_installer::ids::{
    CLSID_TEXT_SERVICE, GUID_COMPARTMENT_PP_TRADITIONAL, GUID_DISPLAY_ATTRIBUTE_INPUT,
    GUID_LBI_INPUTMODE,
};

/// 私有 compartment GUID：简繁状态（T2.2；`VT_I4`，0=简体，1=繁体）。
pub const GUID_COMPARTMENT_TRADITIONAL: windows::core::GUID = GUID_COMPARTMENT_PP_TRADITIONAL;
