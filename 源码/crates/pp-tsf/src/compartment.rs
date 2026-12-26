//! 输入模式 compartment（T2.2）：中/英、全/半角、标点、简繁。
//!
//! 绑定在 `ITfThreadMgr` 的 `ITfCompartmentMgr` 上（线程级，与 Windows 自带 TSF 示例一致；
//! 实测线程管理器 compartment 有真实初值且 `SetValue` 同步回调 `ITfCompartmentEventSink::OnChange`，
//! 见 `docs/tsf-notes.md` §11）：
//!
//! - 中/英：系统标准 `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE`（`VT_I4`，1=开/中文态，0=关/英文态）；
//! - 全/半角与标点：系统标准 `GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION`（`VT_I4` 位掩码）：
//!   `TF_CONVERSIONMODE_FULLSHAPE`（0x8）= 全角、`TF_CONVERSIONMODE_SYMBOL`（0x400）= 中文标点，
//!   并保证 `TF_CONVERSIONMODE_NATIVE`（0x1）恒置位；其余位（如 CHARCODE/NOCONVERSION）原样保留；
//! - 简繁：系统无标准项 → 私有 `GUID_COMPARTMENT_TRADITIONAL`（`VT_I4`，0=简体，1=繁体）。
//!
//! `SetValue` 会**同步**回调本服务的 `OnChange`，因此 [`CompartmentSet::initialize`] 只在
//! `State` 尚未持有该集合时调用（回调侧看到未绑定则忽略），避免重入问题；`OnChange` 只读不写，
//! 不存在写回递归。
//!
//! 注意事项：
//! - `VARIANT` 的 `ManuallyDrop<VARIANT_0_0>` 字段不能直接赋值（clippy/rustc 拒绝自动 DerefMut），
//!   写入需 `let inner = &mut *var.Anonymous.Anonymous;`；读取后可 `VariantClear` 释放非平凡值。
//! - `i32::from(bool)` 给 `VT_I4`；`OPENCLOSE` 实测初值为 0（关），故激活时由输入法写回默认中文态。

use crate::trace;
use std::fmt;
use windows::core::{Interface, Result, GUID};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_I4};
use windows::Win32::UI::TextServices::{
    ITfCompartment, ITfCompartmentEventSink, ITfCompartmentMgr, ITfSource, ITfThreadMgr,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    TF_CONVERSIONMODE_FULLSHAPE, TF_CONVERSIONMODE_NATIVE, TF_CONVERSIONMODE_SYMBOL,
};

/// 输入模式快照（TSF 层；T2.3 起映射到 `pp-core` 引擎的 `State`/`ModeFlags`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Modes {
    /// 中文态（`OPENCLOSE`=1）；false=英文态，按键一律放行。
    pub(crate) chinese: bool,
    /// 全角（`CONVERSION` FULLSHAPE 位）。
    pub(crate) full_width: bool,
    /// 中文标点（`CONVERSION` SYMBOL 位）。
    pub(crate) chinese_punct: bool,
    /// 简繁（私有 compartment；0=简体，1=繁体）。
    pub(crate) traditional: bool,
}

impl Default for Modes {
    /// 与 `pp-core::Config::default().input` 一致：中文、半角、中文标点、简体。
    fn default() -> Self {
        Self {
            chinese: true,
            full_width: false,
            chinese_punct: true,
            traditional: false,
        }
    }
}

impl Modes {
    /// 从配置（`pp-core::InputConfig`）取激活默认模式；`chinese` 遵循 `input.initial_mode`
    /// （默认 English → 英文直通；Chinese → 中文组合）。
    pub(crate) fn from_config(input: &pp_core::InputConfig) -> Self {
        Self {
            chinese: input.initial_mode == pp_core::InitialMode::Chinese,
            full_width: input.full_width,
            chinese_punct: input.chinese_punct,
            traditional: input.traditional,
        }
    }

    /// 从引擎输出（`pp_core::ModeFlags`）取模式快照（T2.3 引擎切换中英/标点/全角后写回）。
    pub(crate) fn from_flags(f: &pp_core::ModeFlags) -> Self {
        Self {
            chinese: f.chinese,
            full_width: f.full_width,
            chinese_punct: f.chinese_punct,
            traditional: f.traditional,
        }
    }

    /// 紧凑日志串（trace/诊断用）。
    pub(crate) fn label(&self) -> String {
        format!(
            "chinese={} full={} punct={} trad={}",
            u8::from(self.chinese),
            u8::from(self.full_width),
            u8::from(self.chinese_punct),
            u8::from(self.traditional)
        )
    }
}

/// 关心的三个 compartment 种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompartmentKind {
    /// 中/英开合。
    OpenClose,
    /// 转换模式（全半角 + 标点位）。
    Conversion,
    /// 简繁（私有）。
    Traditional,
}

impl CompartmentKind {
    pub(crate) const ALL: [Self; 3] = [Self::OpenClose, Self::Conversion, Self::Traditional];

    pub(crate) fn guid(self) -> GUID {
        match self {
            Self::OpenClose => GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
            Self::Conversion => GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
            Self::Traditional => crate::guids::GUID_COMPARTMENT_TRADITIONAL,
        }
    }

    pub(crate) fn from_guid(g: &GUID) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.guid() == *g)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::OpenClose => "openclose",
            Self::Conversion => "conversion",
            Self::Traditional => "traditional",
        }
    }
}

impl fmt::Display for CompartmentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// 构造 `VT_I4` 的 `VARIANT`（零初始化后写 `vt` 与 `lVal`）。
pub(crate) fn variant_i4(value: i32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        // ManuallyDrop 不能自动 DerefMut 赋值，显式解引用。
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    var
}

/// 取 `VT_I4` 值；非 `VT_I4`（含 `VT_EMPTY`）返回 `None`。
pub(crate) fn variant_i4_value(var: &VARIANT) -> Option<i32> {
    unsafe {
        let inner = &*var.Anonymous.Anonymous;
        if inner.vt == VT_I4 {
            Some(inner.Anonymous.lVal)
        } else {
            None
        }
    }
}

/// 合并转换模式位：保留 `old` 中未管理的位，清除并重设 FULLSHAPE / SYMBOL，恒置 NATIVE。
pub(crate) fn merge_conversion(old: i32, full_width: bool, chinese_punct: bool) -> i32 {
    let managed = (TF_CONVERSIONMODE_FULLSHAPE | TF_CONVERSIONMODE_SYMBOL) as i32;
    let mut v = (old & !managed) | TF_CONVERSIONMODE_NATIVE as i32;
    if full_width {
        v |= TF_CONVERSIONMODE_FULLSHAPE as i32;
    }
    if chinese_punct {
        v |= TF_CONVERSIONMODE_SYMBOL as i32;
    }
    v
}

/// 从转换模式原始值解析全半角与标点位（其余字段保持 `base`）。
pub(crate) fn modes_from_conversion(raw: i32, base: Modes) -> Modes {
    let bits = raw as u32;
    Modes {
        full_width: (bits & TF_CONVERSIONMODE_FULLSHAPE) != 0,
        chinese_punct: (bits & TF_CONVERSIONMODE_SYMBOL) != 0,
        ..base
    }
}

struct Entry {
    kind: CompartmentKind,
    comp: ITfCompartment,
    source: ITfSource,
    cookie: u32,
}

/// 已绑定的三个 compartment 及其 `ITfCompartmentEventSink` cookie。
pub(crate) struct CompartmentSet {
    entries: Vec<Entry>,
}

impl CompartmentSet {
    /// 从线程管理器取 `ITfCompartmentMgr`，逐个取 compartment 并挂 `OnChange` sink；
    /// 任何一步失败都会回滚已挂的 sink 并返回错误（调用方可降级到默认模式继续激活）。
    pub(crate) fn bind(tm: &ITfThreadMgr, sink: &windows::core::IUnknown) -> Result<Self> {
        let mgr: ITfCompartmentMgr = tm.cast()?;
        let mut set = Self {
            entries: Vec::with_capacity(CompartmentKind::ALL.len()),
        };
        let r = (|| -> Result<()> {
            for kind in CompartmentKind::ALL {
                let comp = unsafe { mgr.GetCompartment(&kind.guid()) }?;
                let source: ITfSource = comp.cast()?;
                let cookie = unsafe { source.AdviseSink(&ITfCompartmentEventSink::IID, sink) }?;
                set.entries.push(Entry {
                    kind,
                    comp,
                    source,
                    cookie,
                });
            }
            Ok(())
        })();
        if let Err(e) = r {
            trace::trace!("CompartmentSet::bind failed: {e:?}; rollback");
            set.unadvise();
            return Err(e);
        }
        Ok(set)
    }

    /// 把 `modes` 写回线程级 compartment：中/英写 `OPENCLOSE`；转换模式保留未知位后写
    /// `NATIVE|FULLSHAPE/SYMBOL`；简繁写私有项。
    ///
    /// 注意：`SetValue` 会同步触发本服务的 `OnChange`（回调侧只读不写，不会递归）。
    pub(crate) fn write_modes(&self, tid: u32, modes: &Modes) {
        // 值未变时跳过 SetValue：避免每个 OnSetFocus 触发一串无意义的同步 OnChange。
        if let Some(comp) = self.comp(CompartmentKind::OpenClose) {
            let want = i32::from(modes.chinese);
            if self.value(CompartmentKind::OpenClose) != Some(want) {
                let var = variant_i4(want);
                if let Err(e) = unsafe { comp.SetValue(tid, &var) } {
                    trace::trace!("compartments: set openclose failed {e:?}");
                }
            }
        }
        if let Some(comp) = self.comp(CompartmentKind::Conversion) {
            let old = self.value(CompartmentKind::Conversion).unwrap_or(0);
            let v = merge_conversion(old, modes.full_width, modes.chinese_punct);
            if v != old {
                let var = variant_i4(v);
                if let Err(e) = unsafe { comp.SetValue(tid, &var) } {
                    trace::trace!("compartments: set conversion failed {e:?}");
                }
            }
        }
        if let Some(comp) = self.comp(CompartmentKind::Traditional) {
            let want = i32::from(modes.traditional);
            if self.value(CompartmentKind::Traditional) != Some(want) {
                let var = variant_i4(want);
                if let Err(e) = unsafe { comp.SetValue(tid, &var) } {
                    trace::trace!("compartments: set traditional failed {e:?}");
                }
            }
        }
    }

    /// 写入激活默认模式并返回生效的模式（`SetValue` 同步回调 `OnChange` 时 `State` 必须尚未保存
    /// 本集合——回调看到未绑定会忽略，返回后由调用方保存 `modes` 与集合）。
    pub(crate) fn initialize(&self, tid: u32, defaults: Modes) -> Modes {
        self.write_modes(tid, &defaults);
        trace::trace!(
            "compartments initialized write: {} | readback openclose={:?} conversion={:?} traditional={:?}",
            defaults.label(),
            self.value(CompartmentKind::OpenClose),
            self.value(CompartmentKind::Conversion),
            self.value(CompartmentKind::Traditional),
        );
        defaults
    }

    /// 某个 compartment 变化后重新读取并返回更新后的模式（只读，不写回）。
    pub(crate) fn apply_change(&self, kind: CompartmentKind, current: Modes) -> Modes {
        match kind {
            CompartmentKind::OpenClose => match self.value(kind) {
                Some(v) => Modes {
                    chinese: v != 0,
                    ..current
                },
                None => current,
            },
            CompartmentKind::Conversion => match self.value(kind) {
                Some(v) => modes_from_conversion(v, current),
                None => current,
            },
            CompartmentKind::Traditional => match self.value(kind) {
                Some(v) => Modes {
                    traditional: v != 0,
                    ..current
                },
                None => current,
            },
        }
    }

    /// 解绑全部 sink（幂等；`Drop` 兜底再调一次）。
    pub(crate) fn unadvise(&mut self) {
        for entry in self.entries.drain(..) {
            let _ = unsafe { entry.source.UnadviseSink(entry.cookie) };
        }
    }

    fn comp(&self, kind: CompartmentKind) -> Option<&ITfCompartment> {
        self.entries
            .iter()
            .find(|e| e.kind == kind)
            .map(|e| &e.comp)
    }

    fn value(&self, kind: CompartmentKind) -> Option<i32> {
        let comp = self.comp(kind)?;
        let mut var = unsafe { comp.GetValue().ok()? };
        let out = variant_i4_value(&var);
        let _ = unsafe { VariantClear(&mut var) };
        out
    }
}

impl Drop for CompartmentSet {
    fn drop(&mut self) {
        self.unadvise();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_from_config_honors_initial_mode() {
        let cfg = pp_core::Config::default();
        // 默认配置 initial_mode=english → 激活默认英文态（全半角/标点/简繁仍取配置）
        let m = Modes::from_config(&cfg.input);
        assert!(!m.chinese);
        assert!(!m.full_width);
        assert!(m.chinese_punct);
        assert!(!m.traditional);
        // Modes::default 仍是未加载配置前的兜底中文占位（不参与按配置初始化）
        let m = Modes::default();
        assert!(m.chinese);
        let mut cfg_cn = cfg.input;
        cfg_cn.initial_mode = pp_core::InitialMode::Chinese;
        assert!(Modes::from_config(&cfg_cn).chinese);
    }

    #[test]
    fn modes_from_config_overrides_bits() {
        let mut input = pp_core::Config::default().input;
        input.full_width = true;
        input.chinese_punct = false;
        input.traditional = true;
        let m = Modes::from_config(&input);
        assert_eq!(
            m,
            Modes {
                chinese: false,
                full_width: true,
                chinese_punct: false,
                traditional: true
            }
        );
    }

    #[test]
    fn variant_i4_roundtrip_and_non_i4() {
        for v in [i32::MIN, -1, 0, 1, 0x409, i32::MAX] {
            let var = variant_i4(v);
            assert_eq!(variant_i4_value(&var), Some(v));
        }
        // 零初始化 VARIANT 是 VT_EMPTY（vt=0）→ 不是 VT_I4
        let empty = VARIANT::default();
        assert_eq!(variant_i4_value(&empty), None);
        // 其它 VT（如 VT_BOOL=11）不当作 i32
        let mut other = VARIANT::default();
        unsafe {
            (*other.Anonymous.Anonymous).vt = windows::Win32::System::Variant::VT_BOOL;
        }
        assert_eq!(variant_i4_value(&other), None);
    }

    #[test]
    fn merge_conversion_sets_native_and_preserves_foreign_bits() {
        // 全新线程默认 NATIVE(1) 且默认中文标点 → 1 | 0x400 = 0x401
        assert_eq!(merge_conversion(1, false, true), 0x401);
        // 全角 + 标点
        assert_eq!(merge_conversion(0, true, true), 0x409);
        // 仅全角（半角标点）
        assert_eq!(merge_conversion(0x400, true, false), 0x9);
        // 未知位（CHARCODE 0x20 / NOCONVERSION 0x100 / FIXED 0x800）保留
        assert_eq!(merge_conversion(0x920, false, true), 0xD21);
        // 旧 FULLSHAPE/SYMBOL 被新状态覆盖，不残留
        assert_eq!(merge_conversion(0x408, false, false), 1);
    }

    #[test]
    fn modes_from_conversion_reads_bits() {
        let base = Modes {
            chinese: false,
            full_width: true,
            chinese_punct: false,
            traditional: true,
        };
        let m = modes_from_conversion(0x1, base);
        assert!(!m.full_width);
        assert!(!m.chinese_punct);
        assert!(!m.chinese); // 其它字段保持不变
        assert!(m.traditional);
        let m = modes_from_conversion(0x409, base);
        assert!(m.full_width);
        assert!(m.chinese_punct);
    }

    #[test]
    fn compartment_kinds_guids_match_windows_and_ids() {
        assert_eq!(
            CompartmentKind::OpenClose.guid(),
            GUID_COMPARTMENT_KEYBOARD_OPENCLOSE
        );
        assert_eq!(
            CompartmentKind::Conversion.guid(),
            GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION
        );
        assert_eq!(
            CompartmentKind::Traditional.guid(),
            GUID::from_u128(0x6b8f3c21_5a4d_4e7b_9c2f_1d3a8e5b6c47)
        );
        assert_ne!(CompartmentKind::Traditional.guid(), GUID::zeroed());
        for kind in CompartmentKind::ALL {
            assert_eq!(CompartmentKind::from_guid(&kind.guid()), Some(kind));
            assert!(!kind.name().is_empty());
        }
        assert_eq!(
            CompartmentKind::from_guid(&GUID::from_u128(0x1234_5678_9abc_def0)),
            None
        );
    }
}
