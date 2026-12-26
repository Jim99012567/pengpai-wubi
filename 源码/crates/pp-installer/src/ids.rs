//! 固定 ID 常量（与 `docs/ids.md` 同步；T0.4 后不再变更）。
use windows::core::GUID;

/// 文本服务 CLSID（x64/x86 共用同一 CLSID）。
pub const CLSID_TEXT_SERVICE: GUID = GUID::from_u128(0x7b1e9c2a_4d6f_4e8b_9c3a_6f2d8e1b4a70);
/// Profile GUID（zh-CN 下唯一标识本输入法配置）。
pub const GUID_PROFILE: GUID = GUID::from_u128(0x3f5a8c41_9d2e_4b7a_8f6c_1a2d3e4f5b60);
/// 私有 compartment GUID：简繁状态（VT_I4，0=简体，1=繁体）。
/// 系统标准 compartment 没有简繁项（`GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` 中英、
/// `GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION` 的 FULLSHAPE/SYMBOL 位全半角与标点），
/// 故按 T2.2 约定登记一个私有 GUID；见 `docs/ids.md`。
pub const GUID_COMPARTMENT_PP_TRADITIONAL: GUID =
    GUID::from_u128(0x6b8f3c21_5a4d_4e7b_9c2f_1d3a8e5b6c47);
/// 组合串显示属性 GUID（T2.4）：`ITfDisplayAttributeProvider` 提供的虚线下划线属性
/// （`TF_LS_DOT`/`TF_ATTR_INPUT`），`GUID_PROP_ATTRIBUTE` 值使用 `ITfCategoryMgr::RegisterGUID` 得到的 atom。
pub const GUID_DISPLAY_ATTRIBUTE_INPUT: GUID =
    GUID::from_u128(0x9f3c2a71_6b4d_4e8a_b2c5_7d1e9f3a6b80);
/// 语言栏按钮 `guidItem`（系统预定义 `GUID_LBI_INPUTMODE`，T2.7）：`ITfLangBarItem::GetInfo`
/// 上报、`ITfLangBarItemMgr::AddItem`/`RemoveItem` 与 `GetItem` 用它标识本输入法的中/英按钮。
pub const GUID_LBI_INPUTMODE: GUID = GUID::from_u128(0x2c77a81e_41cc_4178_a3a7_5f8a987568e6);
/// 中文（简体）LANGID。
pub const LANGID_ZH_CN: u16 = 0x0804;
/// 显示名（语言列表 / TSF profile 描述）。
pub const TEXT_SERVICE_DESC: &str = "鹏派五笔";
