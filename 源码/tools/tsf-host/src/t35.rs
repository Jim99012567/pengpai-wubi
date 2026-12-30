//! T3.5 自测（`--test t35`，store + direct）：标点表/全半角/简繁输出与状态条一致。
//!
//! 覆盖：
//! - 中文标点 `Ctrl+.` 切换（SYMBOL 位）→ 状态条标点按钮像素变化；英文标点态标点直通；
//! - 点击状态条标点按钮 → 引擎模式与输出行为一致（直通 ↔ `，`）；再次点击恢复；
//! - `Shift+Space` 切全角（FULLSHAPE 位）→ 状态条全角按钮像素变化；`-` → `－`、空格 → U+3000；
//! - 英文态 + 全角：字母 → 全角字母、数字 → 全角数字、空格 → U+3000、标点 → 全角；
//! - 点击状态条中/英按钮 → OPENCLOSE 切换；状态条按钮与引擎模式保持同步；
//! - 中文标点表关键项（配对 `()`、`——`、`……`、`￥`、`·`、`、`）与数字后句号变点；
//! - 组合中标点自动上屏（`wq,` → `你，`）；
//! - `config.ini` 热重载：关闭自动配对/数字后句号变点/标点自动上屏，验证输出变化；恢复默认；
//! - 简繁：配置热重载切换模式位/compartment，输出 `国→國`、`Ctrl+Shift+F` 热切换并可恢复简体；
//! - 按键门控 Test/Exec 不一致=0。
//!
//! 需要 `PP_CONFIG_PATH`（`main()` 为 t35 写入 `statusbar.show=true` 与默认标点配置）。

use super::*;
use pp_core::{Config, IniDoc};
use std::path::Path;
use windows::core::w;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_ESCAPE, VK_LCONTROL, VK_LSHIFT, VK_OEM_3, VK_OEM_5, VK_OEM_COMMA, VK_OEM_MINUS,
    VK_OEM_PERIOD, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClientRect, GetWindowRect, IsWindowVisible, SendMessageW, WM_LBUTTONDOWN,
    WM_LBUTTONUP,
};

const OPENCLOSE: GUID = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;
const CONVERSION: GUID = GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION;
const TRAD: GUID = GUID_COMPARTMENT_PP_TRADITIONAL;
const FULLSHAPE_BIT: i32 = 0x8;
const SYMBOL_BIT: i32 = 0x400;
const NATIVE_BIT: i32 = 0x1;

fn letter_vk(c: char) -> u16 {
    c.to_ascii_uppercase() as u16
}

fn digit_vk(c: char) -> u16 {
    c as u16
}

/// 期望文本（按光标位置插入；自动配对 `caret_back=1` 时光标回到开符号后，后续提交插在闭符号前）。
struct Expect {
    chars: Vec<char>,
    cur: usize,
}

impl Expect {
    fn new(s: &str) -> Self {
        let chars: Vec<char> = s.chars().collect();
        let cur = chars.len();
        Self { chars, cur }
    }

    fn commit(&mut self, s: &str, back: usize) {
        for (i, ch) in s.chars().enumerate() {
            self.chars.insert(self.cur + i, ch);
        }
        self.cur += s.chars().count();
        self.cur = self.cur.saturating_sub(back);
    }

    fn push(&mut self, ch: char) {
        self.commit(&ch.to_string(), 0);
    }

    fn push_str(&mut self, s: &str) {
        self.commit(s, 0);
    }

    fn text(&self) -> String {
        self.chars.iter().collect()
    }
}

impl std::fmt::Debug for Expect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.text())
    }
}

fn find_status_window() -> Option<HWND> {
    unsafe {
        FindWindowW(pp_ui::STATUS_WINDOW_CLASS, w!(""))
            .ok()
            .filter(|h| !h.0.is_null())
    }
}

fn visible_candidate_window() -> Option<HWND> {
    unsafe {
        FindWindowW(pp_ui::CANDIDATE_WINDOW_CLASS, w!(""))
            .ok()
            .filter(|h| !h.0.is_null() && IsWindowVisible(*h).as_bool())
    }
}

fn window_rect_of(h: HWND) -> Option<RECT> {
    let mut rc = RECT::default();
    unsafe { GetWindowRect(h, &mut rc).ok()? };
    Some(rc)
}

struct Shot {
    w: i32,
    h: i32,
    px: Vec<[u8; 4]>,
}

impl Shot {
    fn diff_count(&self, other: &Shot, x0: i32, x1: i32) -> usize {
        if self.w != other.w || self.h != other.h {
            return usize::MAX;
        }
        let x0 = x0.max(0).min(self.w);
        let x1 = x1.max(0).min(self.w);
        let mut n = 0usize;
        for y in 0..self.h {
            for x in x0..x1 {
                if self.px[(y * self.w + x) as usize] != other.px[(y * other.w + x) as usize] {
                    n += 1;
                }
            }
        }
        n
    }
}

fn capture_rect(rc: RECT) -> Option<Shot> {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return None;
        };
        let old = SelectObject(mem, HGDIOBJ(hbmp.0));
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), rc.left, rc.top, SRCCOPY).is_ok();
        let mut px = Vec::with_capacity((w * h) as usize);
        if ok && !bits.is_null() {
            let slice = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            for c in slice.as_chunks::<4>().0 {
                px.push([c[2], c[1], c[0], c[3]]);
            }
        }
        let _ = SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if ok && px.len() == (w * h) as usize {
            Some(Shot { w, h, px })
        } else {
            None
        }
    }
}

fn capture_status(sw: HWND) -> Option<Shot> {
    capture_rect(window_rect_of(sw)?)
}

fn click_status(sw: HWND, button: i32) {
    let mut rc = RECT::default();
    unsafe { GetClientRect(sw, &mut rc) }.ok();
    let w = rc.right.max(1);
    let h = rc.bottom.max(1);
    // 四个按钮中心（158 逻辑宽下约 20/59/98/137），按实际客户区宽度换算。
    let center = [20i64, 59, 98, 137][button as usize];
    let x = (i64::from(w) * center / 158) as i32;
    let y = h / 2;
    let lp = (((y as usize) & 0xFFFF) << 16 | ((x as usize) & 0xFFFF)) as isize;
    unsafe {
        SendMessageW(sw, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp)));
        SendMessageW(sw, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(lp)));
    }
}

fn read_config(path: &Path) -> Option<Config> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(Config::from_text(&text))
}

fn write_config_opts(path: &Path, entries: &[(&str, &str)]) -> bool {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut doc = IniDoc::parse(&text);
    for (k, v) in entries {
        if doc.set(k, v).is_err() {
            return false;
        }
    }
    std::fs::write(path, doc.to_text()).is_ok()
}

fn shift_space(d: &mut T23Drive<'_>) -> bool {
    d.key_down(VK_LSHIFT.0, false);
    let eaten = d.press(VK_SPACE.0);
    d.key_up(VK_LSHIFT.0);
    eaten
}

fn shift_digit(d: &mut T23Drive<'_>, c: char) -> bool {
    d.key_down(VK_LSHIFT.0, false);
    let eaten = d.press(digit_vk(c));
    d.key_up(VK_LSHIFT.0);
    eaten
}

pub(crate) fn run_t35(h: &T22Host<'_>) -> i32 {
    let T22Host {
        tm,
        tid: _,
        top,
        dm1,
        ctx1,
        store1,
        tip: _,
        ks,
    } = *h;
    let mut pass = 0usize;
    let mut fail = 0usize;
    macro_rules! check {
        ($name:expr, $cond:expr, $($arg:tt)*) => {{
            let ok = $cond;
            if ok { pass += 1; } else { fail += 1; }
            println!("t35.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }
    let mgr: ITfCompartmentMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: --test t35 QI ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    let cfg_path = match std::env::var_os("PP_CONFIG_PATH") {
        Some(p) => std::path::PathBuf::from(p),
        None => {
            println!("ERROR: --test t35 需要 PP_CONFIG_PATH");
            return 2;
        }
    };
    let fg_before = unsafe { GetForegroundWindow() };
    let fg_ok = ensure_foreground(top, top);
    pump_for(150);
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(140);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(200);
    check!("host_foreground", fg_ok, "ensure_foreground={fg_ok}");

    let anchor = RECT {
        left: 400,
        top: 300,
        right: 418,
        bottom: 318,
    };
    store1.borrow_mut().text_ext = Some(anchor);
    let mut d = T23Drive::new(ks, ctx1);
    let mut expected = Expect::new(&store_text(store1));
    let text = || store_text(store1);
    let conv = || comp_get(&mgr, &CONVERSION).unwrap_or(0);
    let oc = || comp_get(&mgr, &OPENCLOSE);

    // ---- A) 初始模式与状态条可见 ----
    let init_conv = conv();
    check!(
        "initial_chinese_symbol_halfwidth",
        oc() == Some(1)
            && (init_conv & SYMBOL_BIT) != 0
            && (init_conv & FULLSHAPE_BIT) == 0
            && (init_conv & NATIVE_BIT) != 0,
        "openclose={:?} conversion=0x{init_conv:x}",
        oc()
    );
    let sw = match find_status_window() {
        Some(w) => w,
        None => {
            check!("status_window_visible", false, "未找到 PengPaiStatusWnd");
            println!(
                "t35.summary pass={pass} fail={fail} downs={} eaten={} mismatches={}",
                d.downs, d.eaten, d.mismatches
            );
            println!("RESULT=FAIL");
            return 1;
        }
    };
    let vis_now = unsafe { IsWindowVisible(sw).as_bool() };
    pump_for(120);
    let shot0 = capture_status(sw);
    check!(
        "status_window_visible",
        vis_now && shot0.is_some(),
        "visible={vis_now} shot={}",
        shot0.is_some()
    );
    let (sw_w, sw_h) = shot0.as_ref().map(|s| (s.w, s.h)).unwrap_or((158, 24));
    let region = |b: i32| -> (i32, i32) {
        let (a, c) = match b {
            0 => (0i64, 39),
            1 => (39, 78),
            2 => (78, 118),
            _ => (118, 158),
        };
        (
            (i64::from(sw_w) * a / 158) as i32,
            (i64::from(sw_w) * c / 158) as i32,
        )
    };
    let _ = sw_h;

    // ---- B) Ctrl+. 切标点（引擎）→ SYMBOL 位清除、状态条标点按钮像素变化、标点直通 ----
    let ctrl_dot = d.chord(VK_LCONTROL.0, VK_OEM_PERIOD.0);
    pump_for(180);
    let conv1 = conv();
    let shot1 = capture_status(sw);
    let (p0, p1) = region(2);
    let punct_diff = match (&shot0, &shot1) {
        (Some(a), Some(b)) => a.diff_count(b, p0, p1),
        _ => 0,
    };
    check!(
        "ctrl_dot_clears_symbol",
        ctrl_dot && (conv1 & SYMBOL_BIT) == 0 && oc() == Some(1),
        "eaten={ctrl_dot} conversion=0x{conv1:x} openclose={:?}",
        oc()
    );
    check!(
        "status_punct_label_changed_by_keyboard",
        punct_diff > 0,
        "diff_px={punct_diff} region=({p0}..{p1})"
    );
    let comma_pass_en = d.press(VK_OEM_COMMA.0);
    pump_for(80);
    check!(
        "english_punct_halfwidth_passes_through",
        !comma_pass_en && text() == expected.text(),
        "eaten={comma_pass_en} text={:?}",
        text()
    );
    let ctrl_dot2 = d.chord(VK_LCONTROL.0, VK_OEM_PERIOD.0);
    pump_for(120);
    check!(
        "ctrl_dot_restores_symbol",
        ctrl_dot2 && (conv() & SYMBOL_BIT) != 0,
        "eaten={ctrl_dot2} conversion=0x{:x}",
        conv()
    );

    // ---- C) 点击状态条标点按钮：直通 ↔ 输出「，」与引擎模式一致 ----
    click_status(sw, 2);
    pump_for(140);
    let conv_click_off = conv();
    let comma_after_click = d.press(VK_OEM_COMMA.0);
    pump_for(60);
    check!(
        "status_click_punct_affects_engine",
        (conv_click_off & SYMBOL_BIT) == 0 && !comma_after_click && text() == expected.text(),
        "conversion=0x{conv_click_off:x} eaten={comma_after_click} text={:?}",
        text()
    );
    click_status(sw, 2);
    pump_for(140);
    let conv_click_on = conv();
    let comma_after_click2 = d.press(VK_OEM_COMMA.0);
    pump_for(80);
    expected.push('，');
    check!(
        "status_click_punct_restores_engine_output",
        (conv_click_on & SYMBOL_BIT) != 0 && comma_after_click2 && text() == expected.text(),
        "conversion=0x{conv_click_on:x} eaten={comma_after_click2} text={:?} expect={expected:?}",
        text()
    );

    // ---- D) Shift+Space 全角：状态条全角按钮像素变化；`-`/空格/标点输出全角 ----
    let fs_on = shift_space(&mut d);
    pump_for(180);
    let conv_fs = conv();
    let shot_fs = capture_status(sw);
    let (f0, f1) = region(1);
    let fs_diff = match (&shot1, &shot_fs) {
        (Some(a), Some(b)) => a.diff_count(b, f0, f1),
        _ => 0,
    };
    check!(
        "shift_space_sets_fullshape",
        fs_on && (conv_fs & FULLSHAPE_BIT) != 0 && (conv_fs & SYMBOL_BIT) != 0,
        "eaten={fs_on} conversion=0x{conv_fs:x}"
    );
    check!(
        "status_fullwidth_label_changed_by_keyboard",
        fs_diff > 0,
        "diff_px={fs_diff} region=({f0}..{f1})"
    );
    let minus_fw = d.press(VK_OEM_MINUS.0);
    pump_for(60);
    expected.push('－');
    let space_fw = d.press(VK_SPACE.0);
    pump_for(60);
    expected.push('\u{3000}');
    check!(
        "chinese_fullwidth_minus_and_space",
        minus_fw && space_fw && text() == expected.text(),
        "minus={minus_fw} space={space_fw} text={:?}",
        text()
    );
    // 点击状态条全/半角按钮关闭全角
    click_status(sw, 1);
    pump_for(140);
    let conv_half = conv();
    let minus_half = d.press(VK_OEM_MINUS.0);
    pump_for(60);
    check!(
        "status_click_fullwidth_off_affects_engine",
        (conv_half & FULLSHAPE_BIT) == 0 && !minus_half && text() == expected.text(),
        "conversion=0x{conv_half:x} eaten={minus_half} text={:?}",
        text()
    );

    // ---- E) 英文 + 全角：字母/数字/空格/标点全角；状态条按钮切换中/英 ----
    let fs_on2 = shift_space(&mut d);
    pump_for(100);
    click_status(sw, 0); // 状态条中/英按钮 → 英文
    pump_for(140);
    let oc_en = oc();
    let en_fs = conv();
    check!(
        "status_click_mode_english_with_fullwidth",
        fs_on2 && oc_en == Some(0) && (en_fs & FULLSHAPE_BIT) != 0,
        "fs={fs_on2} openclose={oc_en:?} conversion=0x{en_fs:x}"
    );
    let a_en = d.press(letter_vk('a'));
    pump_for(60);
    expected.push('ａ');
    let d1_en = d.press(digit_vk('1'));
    pump_for(60);
    expected.push('１');
    let sp_en = d.press(VK_SPACE.0);
    pump_for(60);
    expected.push('\u{3000}');
    let cm_en = d.press(VK_OEM_COMMA.0);
    pump_for(60);
    expected.push('，');
    check!(
        "english_fullwidth_letters_digits_space_punct",
        a_en && d1_en && sp_en && cm_en && text() == expected.text(),
        "eaten={a_en}/{d1_en}/{sp_en}/{cm_en} text={:?} expect={expected:?}",
        text()
    );
    click_status(sw, 0); // 回到中文
    pump_for(140);
    check!(
        "status_click_mode_back_chinese",
        oc() == Some(1),
        "openclose={:?}",
        oc()
    );
    let fs_off = shift_space(&mut d);
    pump_for(100);
    check!(
        "shift_space_clears_fullshape",
        fs_off && (conv() & FULLSHAPE_BIT) == 0,
        "eaten={fs_off} conversion=0x{:x}",
        conv()
    );

    // ---- F) 中文标点关键映射 / 数字后句号 / 组合自动上屏 ----
    // 配对：「(」→「（）」，随后「)」→「）」（Shift+9 / Shift+0）
    let open_p = shift_digit(&mut d, '9');
    pump_for(60);
    expected.commit("（）", 1);
    let close_p = shift_digit(&mut d, '0');
    pump_for(60);
    expected.push('）');
    check!(
        "punct_auto_pair_parentheses",
        open_p && close_p && text() == expected.text(),
        "open={open_p} close={close_p} text={:?}",
        text()
    );
    // Shift+- → ——；` → ·；\ → 、；Shift+6 → ……；Shift+4 → ￥
    let mut key_ok = true;
    d.key_down(VK_LSHIFT.0, false);
    key_ok &= d.press(VK_OEM_MINUS.0);
    d.key_up(VK_LSHIFT.0);
    pump_for(40);
    expected.push_str("——");
    key_ok &= d.press(VK_OEM_3.0);
    pump_for(40);
    expected.push('·');
    key_ok &= d.press(VK_OEM_5.0);
    pump_for(40);
    expected.push('、');
    key_ok &= shift_digit(&mut d, '6');
    pump_for(40);
    expected.push_str("……");
    key_ok &= shift_digit(&mut d, '4');
    pump_for(40);
    expected.push('￥');
    check!(
        "punct_table_key_samples",
        key_ok && text() == expected.text(),
        "keys_ok={key_ok} text={:?} expect={expected:?}",
        text()
    );
    // 数字直通（不吞）后 `.` → "."
    let dig_pass = d.press(digit_vk('5'));
    pump_for(40);
    let dot1 = d.press(VK_OEM_PERIOD.0);
    pump_for(50);
    expected.push('.');
    let dot2 = d.press(VK_OEM_PERIOD.0);
    pump_for(50);
    expected.push('。');
    check!(
        "digit_then_period_as_dot",
        !dig_pass && dot1 && dot2 && text() == expected.text(),
        "digit_pass={dig_pass} dot1={dot1} dot2={dot2} text={:?}",
        text()
    );
    // 组合中标点自动上屏首选：`wq,` → 你，
    d.press(letter_vk('w'));
    d.press(letter_vk('q'));
    pump_for(60);
    let comma_comp = d.press(VK_OEM_COMMA.0);
    pump_for(80);
    expected.push_str("你，");
    check!(
        "composing_punct_auto_commits_first",
        comma_comp && text() == expected.text(),
        "eaten={comma_comp} text={:?} expect={expected:?}",
        text()
    );

    // ---- G) 配置热重载：关闭自动配对/数字句号/标点自动上屏 ----
    let wrote = write_config_opts(
        &cfg_path,
        &[
            ("input.punct_auto_pair", "false"),
            ("input.digit_period_as_dot", "false"),
            ("input.punct_auto_commit", "false"),
        ],
    );
    pump_for(2300);
    t27::poke_reload(&mut d);
    pump_for(120);
    let cfg1 = read_config(&cfg_path);
    check!(
        "config_reload_punct_options_off",
        wrote
            && cfg1.as_ref().is_some_and(|c| {
                !c.input.punct_auto_pair
                    && !c.input.digit_period_as_dot
                    && !c.input.punct_auto_commit
            }),
        "wrote={wrote} cfg={:?}",
        cfg1.as_ref().map(|c| (
            c.input.punct_auto_pair,
            c.input.digit_period_as_dot,
            c.input.punct_auto_commit
        ))
    );
    // 自动配对关闭：`(` → 单个「（」
    let open_np = shift_digit(&mut d, '9');
    pump_for(60);
    expected.push('（');
    check!(
        "config_auto_pair_off_single_open",
        open_np && text() == expected.text(),
        "eaten={open_np} text={:?}",
        text()
    );
    // 数字后句号关闭：5 直通后 `.` → 「。」
    let dig_pass2 = d.press(digit_vk('5'));
    pump_for(40);
    let dot_off = d.press(VK_OEM_PERIOD.0);
    pump_for(60);
    expected.push('。');
    check!(
        "config_digit_period_off_outputs_cn_period",
        !dig_pass2 && dot_off && text() == expected.text(),
        "digit_pass={dig_pass2} dot={dot_off} text={:?}",
        text()
    );
    // 标点自动上屏关闭：组合 `wq` + `,` → 取消组合仅上屏「，」
    d.press(letter_vk('w'));
    d.press(letter_vk('q'));
    pump_for(60);
    let comma_no_auto = d.press(VK_OEM_COMMA.0);
    pump_for(80);
    expected.push('，');
    check!(
        "config_auto_commit_off_emits_punct_only",
        comma_no_auto && text() == expected.text() && visible_candidate_window().is_none(),
        "eaten={comma_no_auto} text={:?} expect={expected:?}",
        text()
    );
    // 恢复默认
    let wrote_back = write_config_opts(
        &cfg_path,
        &[
            ("input.punct_auto_pair", "true"),
            ("input.digit_period_as_dot", "true"),
            ("input.punct_auto_commit", "true"),
        ],
    );
    pump_for(2300);
    t27::poke_reload(&mut d);
    pump_for(120);
    let open_pair_again = shift_digit(&mut d, '9');
    pump_for(60);
    expected.commit("（）", 1);
    check!(
        "config_restore_auto_pair",
        wrote_back && open_pair_again && text() == expected.text(),
        "wrote={wrote_back} eaten={open_pair_again} text={:?}",
        text()
    );

    // ---- H) 简繁输出：配置/快捷键切换模式位，候选与上屏按 OpenCC 表转换 ----
    let wrote_trad = write_config_opts(&cfg_path, &[("input.traditional", "true")]);
    pump_for(2300);
    t27::poke_reload(&mut d);
    pump_for(120);
    let cfg_trad = read_config(&cfg_path);
    let trad_on = comp_get(&mgr, &TRAD);
    let l_eaten = d.press(letter_vk('l'));
    pump_for(60);
    let space_eaten = d.press(VK_SPACE.0);
    pump_for(80);
    expected.push('國');
    check!(
        "traditional_config_enables_conversion",
        wrote_trad
            && cfg_trad.as_ref().is_some_and(|c| c.input.traditional)
            && trad_on == Some(1)
            && l_eaten
            && space_eaten
            && text() == expected.text(),
        "wrote={wrote_trad} cfg_trad={:?} trad={trad_on:?} eaten={l_eaten}/{space_eaten} text={:?}",
        cfg_trad.as_ref().map(|c| c.input.traditional),
        text()
    );
    // Ctrl+Shift+F 切回简体：compartment=0，`l`+空格输出「国」
    d.key_down(VK_LCONTROL.0, false);
    d.key_down(VK_LSHIFT.0, false);
    let chord_off = d.press(letter_vk('f'));
    d.key_up(VK_LSHIFT.0);
    d.key_up(VK_LCONTROL.0);
    pump_for(120);
    let trad_off = comp_get(&mgr, &TRAD);
    d.press(letter_vk('l'));
    pump_for(60);
    d.press(VK_SPACE.0);
    pump_for(80);
    expected.push('国');
    check!(
        "traditional_hotkey_toggles_off",
        chord_off && trad_off == Some(0) && text() == expected.text(),
        "eaten={chord_off} trad={trad_off:?} text={:?} expect={expected:?}",
        text()
    );
    // 再次 Ctrl+Shift+F 开启：compartment=1，`l`+空格输出「國」
    d.key_down(VK_LCONTROL.0, false);
    d.key_down(VK_LSHIFT.0, false);
    let chord_on = d.press(letter_vk('f'));
    d.key_up(VK_LSHIFT.0);
    d.key_up(VK_LCONTROL.0);
    pump_for(120);
    let trad_on2 = comp_get(&mgr, &TRAD);
    d.press(letter_vk('l'));
    pump_for(60);
    d.press(VK_SPACE.0);
    pump_for(80);
    expected.push('國');
    check!(
        "traditional_hotkey_toggles_on",
        chord_on && trad_on2 == Some(1) && text() == expected.text(),
        "eaten={chord_on} trad={trad_on2:?} text={:?} expect={expected:?}",
        text()
    );
    let _ = write_config_opts(&cfg_path, &[("input.traditional", "false")]);
    pump_for(2300);
    t27::poke_reload(&mut d);
    pump_for(120);
    let cfg_off = read_config(&cfg_path);
    let trad_off2 = comp_get(&mgr, &TRAD);
    check!(
        "traditional_config_reload_disables_mode",
        cfg_off.as_ref().is_some_and(|c| !c.input.traditional) && trad_off2 == Some(0),
        "cfg_trad={:?} trad={trad_off2:?}",
        cfg_off.as_ref().map(|c| c.input.traditional)
    );

    // ---- I) Esc 清理残留组合；门控不一致=0 ----
    let _ = d.press(VK_ESCAPE.0);
    pump_for(60);
    check!(
        "key_gate_mismatches_zero",
        d.mismatches == 0,
        "downs={} eaten={} mismatches={}",
        d.downs,
        d.eaten,
        d.mismatches
    );

    // ---- 清理 ----
    if !fg_before.0.is_null() {
        let _ = unsafe { SetForegroundWindow(fg_before) };
        pump_for(120);
    }
    let _ = t27::deactivate_our_profile();
    pump_for(200);
    let _ = activate_profile(None);
    pump_for(150);
    let _ = std::fs::remove_file(&cfg_path);

    println!(
        "t35.summary pass={pass} fail={fail} downs={} eaten={} mismatches={}",
        d.downs, d.eaten, d.mismatches
    );
    println!("RESULT={}", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 {
        0
    } else {
        1
    }
}
