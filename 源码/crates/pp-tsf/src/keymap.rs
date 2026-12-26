//! T2.3 按键映射与修饰键跟踪（纯逻辑，无 COM 调用，可单测/在直连通道无物理键盘状态时使用）。
//!
//! - [`KeyMeta`]：从 `lParam` 解析重复位（bit 30）、扫描码（bits 16..23）、扩展位（bit 24）；
//! - [`modifier_slot`]：虚拟键 → 修饰键槽（左右 Ctrl/Shift 区分，供单按切换；Alt/Win 仅用于过滤）；
//! - [`KeyTracker`]：维护按下的修饰键与「单按候选」：按下 → 期间没有其它键/修饰键 → 抬起 =
//!   `pp_core::ModifierKey` 单按事件（`CtrlLeft` 默认切中/英，见 `pp-core` 状态机）；
//! - [`overlay_mods`]：把跟踪到的修饰键叠加进 `GetKeyboardState` 表，供 `ToUnicodeEx` 合成
//!   与布局一致的可打印字符（Shift+数字/标点等；直连通道无物理按键状态时同样有效）。

use pp_core::{ModifierKey, Modifiers};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};

/// `lParam` 中与按键语义相关的位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct KeyMeta {
    /// bit 30：前一次按键状态（1 = 按住不放的自动重复）。
    pub repeat: bool,
    /// bits 16..23：扫描码。
    pub scan: u8,
    /// bit 24：扩展键（右 Ctrl/Alt 等）。
    pub extended: bool,
}

impl KeyMeta {
    pub(crate) fn from_lparam(lparam: isize) -> Self {
        let v = lparam as usize;
        Self {
            repeat: ((v >> 30) & 1) != 0,
            scan: ((v >> 16) & 0xff) as u8,
            extended: ((v >> 24) & 1) != 0,
        }
    }
}

/// 修饰键槽。左右 Ctrl/Shift 区分（单按切换可只认左 Ctrl）；Alt/Win 仅用于组合过滤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModSlot {
    CtrlLeft,
    CtrlRight,
    ShiftLeft,
    ShiftRight,
    Alt,
    Win,
}

impl ModSlot {
    const fn bit(self) -> u8 {
        match self {
            ModSlot::CtrlLeft => 1 << 0,
            ModSlot::CtrlRight => 1 << 1,
            ModSlot::ShiftLeft => 1 << 2,
            ModSlot::ShiftRight => 1 << 3,
            ModSlot::Alt => 1 << 4,
            ModSlot::Win => 1 << 5,
        }
    }

    /// 该槽位单按对应的 `ModifierKey`（Alt/Win 不参与中英切换）。
    pub(crate) const fn tap_key(self) -> Option<ModifierKey> {
        match self {
            ModSlot::CtrlLeft => Some(ModifierKey::CtrlLeft),
            ModSlot::CtrlRight => Some(ModifierKey::CtrlRight),
            ModSlot::ShiftLeft => Some(ModifierKey::ShiftLeft),
            ModSlot::ShiftRight => Some(ModifierKey::ShiftRight),
            ModSlot::Alt | ModSlot::Win => None,
        }
    }
}

fn is(vk: u32, k: VIRTUAL_KEY) -> bool {
    vk == k.0 as u32
}

/// 虚拟键 → 修饰键槽；普通键返回 `None`。
///
/// 通用 `VK_SHIFT`/`VK_CONTROL` 按扫描码/扩展位区分左右；明确的 `VK_L*/VK_R*` 直接用。
pub(crate) fn modifier_slot(vk: u32, meta: KeyMeta) -> Option<ModSlot> {
    if is(vk, VK_LSHIFT) {
        return Some(ModSlot::ShiftLeft);
    }
    if is(vk, VK_RSHIFT) {
        return Some(ModSlot::ShiftRight);
    }
    if is(vk, VK_SHIFT) {
        return Some(if meta.scan == 0x36 {
            ModSlot::ShiftRight
        } else {
            ModSlot::ShiftLeft
        });
    }
    if is(vk, VK_LCONTROL) {
        return Some(ModSlot::CtrlLeft);
    }
    if is(vk, VK_RCONTROL) {
        return Some(ModSlot::CtrlRight);
    }
    if is(vk, VK_CONTROL) {
        return Some(if meta.extended {
            ModSlot::CtrlRight
        } else {
            ModSlot::CtrlLeft
        });
    }
    if is(vk, VK_LMENU) || is(vk, VK_RMENU) || is(vk, VK_MENU) {
        return Some(ModSlot::Alt);
    }
    if is(vk, VK_LWIN) || is(vk, VK_RWIN) {
        return Some(ModSlot::Win);
    }
    None
}

/// 修饰键跟踪器 + 单按候选。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct KeyTracker {
    down: u8,
    pending_tap: Option<ModifierKey>,
}

impl KeyTracker {
    pub(crate) fn is_down(&self, slot: ModSlot) -> bool {
        self.down & slot.bit() != 0
    }

    #[cfg(test)]
    pub(crate) fn any_down(&self) -> bool {
        self.down != 0
    }

    #[cfg(test)]
    pub(crate) fn pending_tap(&self) -> Option<ModifierKey> {
        self.pending_tap
    }

    /// 非修饰键按下：取消单按候选（修饰键按住期间按了别的键 = 组合键）。
    pub(crate) fn other_key(&mut self) {
        self.pending_tap = None;
    }

    /// 修饰键按下（幂等）：只在「该槽此前未按下、非自动重复、且当前没有任何修饰键按下」时
    /// 记为单按候选；否则清除候选（组合键 / 长按重复不触发切换）。
    pub(crate) fn modifier_down(&mut self, slot: ModSlot, repeat: bool) {
        let was_down = self.is_down(slot);
        self.down |= slot.bit();
        if was_down || repeat {
            return;
        }
        let only = self.down == slot.bit();
        self.pending_tap = if only { slot.tap_key() } else { None };
    }

    /// 修饰键抬起（幂等）：清按下位；若抬起的是当前单按候选且已无任何修饰键按着 → 返回单按。
    pub(crate) fn modifier_up(&mut self, slot: ModSlot) -> Option<ModifierKey> {
        let was_down = self.is_down(slot);
        self.down &= !slot.bit();
        if !was_down {
            return None;
        }
        let tap = self.pending_tap.take();
        match tap {
            Some(k) if slot.tap_key() == Some(k) && self.down == 0 => Some(k),
            _ => None,
        }
    }

    pub(crate) fn mods(&self) -> Modifiers {
        Modifiers {
            ctrl: self.down & (ModSlot::CtrlLeft.bit() | ModSlot::CtrlRight.bit()) != 0,
            alt: self.down & ModSlot::Alt.bit() != 0,
            win: self.down & ModSlot::Win.bit() != 0,
            shift: self.down & (ModSlot::ShiftLeft.bit() | ModSlot::ShiftRight.bit()) != 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// 把跟踪到的修饰键按位（0x80）写入 256 字节键盘状态表（`ToUnicodeEx` 用）；不清 toggled 位
/// （CapsLock 等保持 `GetKeyboardState` 读到的真实状态）。
pub(crate) fn overlay_mods(state: &mut [u8; 256], mods: Modifiers) {
    fn set(state: &mut [u8; 256], vk: VIRTUAL_KEY, down: bool) {
        let i = vk.0 as usize;
        if down {
            state[i] |= 0x80;
        } else {
            state[i] &= !0x80;
        }
    }
    set(state, VK_SHIFT, mods.shift);
    set(state, VK_LSHIFT, mods.shift);
    set(state, VK_RSHIFT, false);
    set(state, VK_CONTROL, mods.ctrl);
    set(state, VK_LCONTROL, mods.ctrl);
    set(state, VK_RCONTROL, false);
    set(state, VK_MENU, mods.alt);
    set(state, VK_LMENU, mods.alt);
    set(state, VK_RMENU, false);
}

/// 配置弦（如 `Ctrl+Shift+Z`）匹配：修饰键集合须完全一致；键支持字母/数字与常用符号/命名键。
/// 解析失败/未知键返回 `false`（不吞键）。
pub(crate) fn chord_matches_spec(spec: &str, vk_code: u32, mods: Modifiers) -> bool {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut win = false;
    let mut key: Option<&str> = None;
    for raw in spec.split('+') {
        let t = raw.trim();
        if t.is_empty() {
            return false;
        }
        match t.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" | "menu" => alt = true,
            "win" | "super" | "meta" => win = true,
            _ => {
                if key.is_some() {
                    return false;
                }
                key = Some(t);
            }
        }
    }
    if (ctrl, shift, alt, win) != (mods.ctrl, mods.shift, mods.alt, mods.win) {
        return false;
    }
    let Some(key) = key else {
        return false;
    };
    let up = key.to_ascii_uppercase();
    let kb = up.as_bytes();
    let want: Option<u32> =
        if kb.len() == 1 && (kb[0].is_ascii_uppercase() || kb[0].is_ascii_digit()) {
            Some(u32::from(kb[0]))
        } else {
            match key.to_ascii_lowercase().as_str() {
                "space" => Some(0x20),
                "enter" | "return" => Some(0x0D),
                "esc" | "escape" => Some(0x1B),
                "tab" => Some(0x09),
                "backspace" | "back" => Some(0x08),
                "." => Some(0xBE),
                "," => Some(0xBC),
                ";" => Some(0xBA),
                "'" => Some(0xDE),
                "/" => Some(0xBF),
                "[" => Some(0xDB),
                "]" => Some(0xDD),
                "\\" => Some(0xDC),
                "-" => Some(0xBD),
                "=" => Some(0xBB),
                "`" => Some(0xC0),
                _ => None,
            }
        };
    want == Some(vk_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lparam(repeat: bool, scan: u8, extended: bool) -> isize {
        let mut v = 1usize | ((scan as usize) << 16);
        if extended {
            v |= 1 << 24;
        }
        if repeat {
            v |= 1 << 30;
        }
        v as isize
    }

    #[test]
    fn key_meta_bits() {
        let m = KeyMeta::from_lparam(lparam(false, 0x1e, false));
        assert!(!m.repeat && !m.extended && m.scan == 0x1e);
        let m = KeyMeta::from_lparam(lparam(true, 0x2a, true));
        assert!(m.repeat && m.extended && m.scan == 0x2a);
        // 真实 WM_KEYUP lParam（0xC0000001 + scan）：previous-state 位也是 1
        let up = 0xC000_0001u32 as isize | (0x1e << 16);
        let m = KeyMeta::from_lparam(up);
        assert!(m.repeat);
    }

    #[test]
    fn modifier_slot_left_right() {
        let plain = KeyMeta::default();
        let ext = KeyMeta {
            extended: true,
            ..plain
        };
        let right_shift_scan = KeyMeta {
            scan: 0x36,
            ..plain
        };
        assert_eq!(
            modifier_slot(VK_LCONTROL.0 as u32, plain),
            Some(ModSlot::CtrlLeft)
        );
        assert_eq!(
            modifier_slot(VK_RCONTROL.0 as u32, plain),
            Some(ModSlot::CtrlRight)
        );
        assert_eq!(
            modifier_slot(VK_CONTROL.0 as u32, plain),
            Some(ModSlot::CtrlLeft)
        );
        assert_eq!(
            modifier_slot(VK_CONTROL.0 as u32, ext),
            Some(ModSlot::CtrlRight)
        );
        assert_eq!(
            modifier_slot(VK_LSHIFT.0 as u32, plain),
            Some(ModSlot::ShiftLeft)
        );
        assert_eq!(
            modifier_slot(VK_RSHIFT.0 as u32, plain),
            Some(ModSlot::ShiftRight)
        );
        assert_eq!(
            modifier_slot(VK_SHIFT.0 as u32, plain),
            Some(ModSlot::ShiftLeft)
        );
        assert_eq!(
            modifier_slot(VK_SHIFT.0 as u32, right_shift_scan),
            Some(ModSlot::ShiftRight)
        );
        assert_eq!(modifier_slot(VK_MENU.0 as u32, plain), Some(ModSlot::Alt));
        assert_eq!(modifier_slot(VK_LMENU.0 as u32, plain), Some(ModSlot::Alt));
        assert_eq!(modifier_slot(VK_RMENU.0 as u32, plain), Some(ModSlot::Alt));
        assert_eq!(modifier_slot(VK_LWIN.0 as u32, plain), Some(ModSlot::Win));
        assert_eq!(modifier_slot(VK_RWIN.0 as u32, plain), Some(ModSlot::Win));
        // 普通键
        for vk in [0x41u32, 0x20, 0x0D, 0x1B, 0x08, 0xBF, 0xBD] {
            assert_eq!(modifier_slot(vk, plain), None);
        }
    }

    #[test]
    fn tracker_single_tap_ctrl_left() {
        let mut t = KeyTracker::default();
        t.modifier_down(ModSlot::CtrlLeft, false);
        assert!(t.any_down());
        assert_eq!(t.mods(), Modifiers::CTRL);
        assert_eq!(t.pending_tap(), Some(ModifierKey::CtrlLeft));
        assert_eq!(
            t.modifier_up(ModSlot::CtrlLeft),
            Some(ModifierKey::CtrlLeft)
        );
        assert!(!t.any_down());
        // 重复 keyup 幂等
        assert_eq!(t.modifier_up(ModSlot::CtrlLeft), None);
        // 右 Ctrl 单按也是单按（是否切换由引擎配置决定）
        t.modifier_down(ModSlot::CtrlRight, false);
        assert_eq!(t.pending_tap(), Some(ModifierKey::CtrlRight));
        assert_eq!(
            t.modifier_up(ModSlot::CtrlRight),
            Some(ModifierKey::CtrlRight)
        );
        // Alt/Win 不产生单按
        t.modifier_down(ModSlot::Alt, false);
        assert_eq!(t.pending_tap(), None);
        assert_eq!(t.modifier_up(ModSlot::Alt), None);
        t.modifier_down(ModSlot::Win, false);
        assert_eq!(t.modifier_up(ModSlot::Win), None);
    }

    #[test]
    fn tracker_other_key_or_combo_cancels_tap() {
        let mut t = KeyTracker::default();
        // Ctrl 按下 → 其它键按下 → 取消单按
        t.modifier_down(ModSlot::CtrlLeft, false);
        t.other_key();
        assert_eq!(t.pending_tap(), None);
        assert_eq!(t.modifier_up(ModSlot::CtrlLeft), None);
        // Ctrl+Shift：先按 Ctrl 再按 Shift → 取消；两个都抬起都不产生单按
        t.modifier_down(ModSlot::CtrlLeft, false);
        t.modifier_down(ModSlot::ShiftLeft, false);
        assert_eq!(t.pending_tap(), None);
        assert!(t.mods().ctrl && t.mods().shift);
        assert_eq!(t.modifier_up(ModSlot::ShiftLeft), None);
        assert_eq!(t.modifier_up(ModSlot::CtrlLeft), None);
        // Shift 先按再按 Ctrl → 同样取消
        t.modifier_down(ModSlot::ShiftLeft, false);
        t.modifier_down(ModSlot::CtrlLeft, false);
        assert_eq!(t.pending_tap(), None);
        assert_eq!(t.modifier_up(ModSlot::CtrlLeft), None);
        assert_eq!(t.modifier_up(ModSlot::ShiftLeft), None);
        // 单按候选存在但其间又按下别的修饰键（未按普通键）→ 抬起第一个时若还有别的键按着 → 不触发
        t.modifier_down(ModSlot::CtrlLeft, false);
        t.modifier_down(ModSlot::Alt, false);
        // 此时 pending 已被清除（按下 Alt 时 only=false）
        assert_eq!(t.modifier_up(ModSlot::Alt), None);
        assert_eq!(t.modifier_up(ModSlot::CtrlLeft), None);
    }

    #[test]
    fn tracker_repeat_does_not_rearm_and_reset() {
        let mut t = KeyTracker::default();
        t.modifier_down(ModSlot::CtrlLeft, false);
        assert_eq!(t.pending_tap(), Some(ModifierKey::CtrlLeft));
        // 自动重复按下不清除候选（长按 Ctrl 后抬起仍是一次单按）
        t.modifier_down(ModSlot::CtrlLeft, true);
        assert_eq!(t.pending_tap(), Some(ModifierKey::CtrlLeft));
        // 已抬起后带 repeat 的按下不重开候选
        assert_eq!(
            t.modifier_up(ModSlot::CtrlLeft),
            Some(ModifierKey::CtrlLeft)
        );
        t.modifier_down(ModSlot::CtrlLeft, true);
        assert_eq!(t.pending_tap(), None);
        assert_eq!(t.modifier_up(ModSlot::CtrlLeft), None);
        // Shift+letter：Shift 保持按下期间普通键按下 → other_key 取消
        t.modifier_down(ModSlot::ShiftLeft, false);
        assert!(t.mods().shift);
        t.other_key();
        assert_eq!(t.modifier_up(ModSlot::ShiftLeft), None);
        // reset
        t.modifier_down(ModSlot::CtrlLeft, false);
        t.reset();
        assert!(!t.any_down() && t.mods() == Modifiers::NONE);
    }

    #[test]
    fn chord_spec_matches_modifiers_and_keys() {
        let m = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::NONE
        };
        assert!(chord_matches_spec("Ctrl+Shift+Z", 'Z' as u32, m));
        assert!(chord_matches_spec("ctrl+shift+z", 0x5A, m));
        assert!(!chord_matches_spec("Ctrl+Shift+Z", 0x5A, Modifiers::CTRL));
        assert!(!chord_matches_spec("Ctrl+Shift+S", 0x5A, m));
        assert!(chord_matches_spec("Ctrl+.", 0xBE, Modifiers::CTRL));
        assert!(chord_matches_spec(
            "Alt+Space",
            0x20,
            Modifiers {
                alt: true,
                ..Modifiers::NONE
            }
        ));
        assert!(!chord_matches_spec("Ctrl+Shift", 0x5A, m));
        assert!(!chord_matches_spec("Ctrl+Shift+Z+Q", 0x5A, m));
        assert!(!chord_matches_spec("Ctrl+Bogus", 0x5A, m));
        assert!(!chord_matches_spec("", 0x5A, m));
    }

    #[test]
    fn overlay_mods_sets_and_clears_high_bits() {
        let mut st = [0u8; 256];
        // CapsLock toggled 位保留
        st[0x14] = 0x01;
        overlay_mods(&mut st, Modifiers::SHIFT);
        assert_eq!(st[VK_SHIFT.0 as usize] & 0x80, 0x80);
        assert_eq!(st[VK_LSHIFT.0 as usize] & 0x80, 0x80);
        assert_eq!(st[VK_CONTROL.0 as usize] & 0x80, 0);
        overlay_mods(&mut st, Modifiers::CTRL);
        assert_eq!(st[VK_SHIFT.0 as usize] & 0x80, 0);
        assert_eq!(st[VK_LCONTROL.0 as usize] & 0x80, 0x80);
        assert_eq!(st[0x14], 0x01);
        overlay_mods(&mut st, Modifiers::NONE);
        assert_eq!(st[VK_LCONTROL.0 as usize] & 0x80, 0);
    }
}
