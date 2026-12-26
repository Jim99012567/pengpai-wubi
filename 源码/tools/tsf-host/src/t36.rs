//! T3.6 自测（`--test t36`，store + direct）：造词面板（Ctrl+Shift+Z 无激活分层面板）。
//!
//! 覆盖：
//! - `Ctrl+Shift+Z` 打开 `PengPaiPhraseWnd`（可见、`WS_EX_NOACTIVATE`、前台仍为宿主/不抢焦点）；
//! - 词条字段本地混输组合：`wq ` → 你、`a ` → 工 → 词条「你工」；`wei`+6 → 微、`bo`+3 → 博 →
//!   词条「微博」自动编码 `tmfg`（真实拼音词典），宿主文档无文本/组合写入；
//! - 编码留空 + Enter 保存：自动编码 `wqaa`/`tmfg`、写入用户词库（`user.ppjb` + 间接派发落盘 `user.ppwb`），
//!   宿主随后直接输入 `wqaa` 四码自动上屏「你工」；`tmfg` 空格/`weibo`+5 均可选出「微博」；
//! - `-`/`=`/PgUp/PgDn 翻页与页标（候选行 `[n/m]`）；右上角 × 关闭按钮命中隐藏并由下个热键清理重开；
//! - 光标闪烁与关闭按钮由 `pp-ui` 单测覆盖渲染指令/定时消息；
//! - 查重：系统五笔字库已有的「你」、用户词库刚保存的「你工」再次造词均被拒绝（面板保持打开/不写库/不关面板）；
//! - Tab 切编码字段 + 退格删词条 + 手动编码：`a ` `wq ` `wq ` → 工你你 → 退格 → 工你，Tab 输入 `abcd` → Enter 保存，
//!   宿主输入 `abcd` 上屏「工你」；
//! - 空词条 Enter：面板保持打开并提示错误（不写词库/不关面板）；Esc 关闭面板；
//! - 再次按快捷键关闭面板；面板打开期间所有非修饰键均被面板消费、宿主文本不变；
//! - 门控 Test/Exec 不一致=0。
//!
//! 配置隔离：`PP_CONFIG_PATH`（`main()` 为 t36 写入 `mixed_pinyin=false` 纯五笔）；
//! 用户词库：`PP_USER_DIR`（`main()` 默认进程临时目录；check_t36 显式共用目录做重启保留验证）。

use super::*;
use pp_ui::PHRASE_WINDOW_CLASS;
use windows::core::w;
use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_ESCAPE, VK_LCONTROL, VK_LSHIFT, VK_RETURN, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsWindowVisible,
    SendMessageW, GWL_EXSTYLE, WM_LBUTTONDOWN, WM_LBUTTONUP,
};

fn letter_vk(c: char) -> u16 {
    c.to_ascii_uppercase() as u16
}

fn panel_hotkey(d: &mut T23Drive<'_>) -> bool {
    d.key_down(VK_LCONTROL.0, false);
    d.key_down(VK_LSHIFT.0, false);
    let eaten = d.press(letter_vk('z'));
    let _ = d.key_up(VK_LSHIFT.0);
    let _ = d.key_up(VK_LCONTROL.0);
    eaten
}

fn visible_panel() -> Option<HWND> {
    unsafe {
        FindWindowW(PHRASE_WINDOW_CLASS, w!(""))
            .ok()
            .filter(|h| !h.0.is_null() && IsWindowVisible(*h).as_bool())
    }
}

fn panel_type(d: &mut T23Drive<'_>, s: &str) {
    for c in s.chars() {
        if c == ' ' {
            d.press(VK_SPACE.0);
        } else {
            d.press(letter_vk(c));
        }
    }
}

pub(crate) fn run_t36(h: &T22Host<'_>) -> i32 {
    let T22Host {
        tm,
        tid: _,
        top,
        dm1,
        ctx1,
        store1,
        tip,
        ks,
    } = *h;
    let mut pass = 0usize;
    let mut fail = 0usize;
    macro_rules! check {
        ($name:expr, $cond:expr, $($arg:tt)*) => {{
            let ok = $cond;
            if ok { pass += 1; } else { fail += 1; }
            println!("t36.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }
    let cfg_path = match std::env::var_os("PP_CONFIG_PATH") {
        Some(p) => std::path::PathBuf::from(p),
        None => {
            println!("ERROR: --test t36 需要 PP_CONFIG_PATH");
            return 2;
        }
    };
    let user_dir = std::env::var_os("PP_USER_DIR").map(std::path::PathBuf::from);
    let fg_before = unsafe { GetForegroundWindow() };
    let fg_ok = ensure_foreground(top, top);
    pump_for(150);
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(140);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(190);
    check!("host_foreground", fg_ok, "ensure_foreground={fg_ok}");

    let anchor = RECT {
        left: 400,
        top: 300,
        right: 418,
        bottom: 318,
    };
    store1.borrow_mut().text_ext = Some(anchor);
    let mut d = T23Drive::new(ks, ctx1);
    let mut expected = store_text(store1);
    let text = || store_text(store1);

    // ---- A) 快捷键打开面板：可见、不抢焦点、NOACTIVATE ----
    check!(
        "panel_initially_closed",
        visible_panel().is_none(),
        "panel={:?}",
        visible_panel()
    );
    let open1 = panel_hotkey(&mut d);
    pump_for(220);
    let panel = visible_panel();
    let ex_style = panel
        .map(|p| unsafe { GetWindowLongPtrW(p, GWL_EXSTYLE) as u32 })
        .unwrap_or(0);
    let fg_now = unsafe { GetForegroundWindow() };
    check!(
        "hotkey_opens_visible_panel",
        open1 && panel.is_some() && (ex_style & 0x0800_0000) != 0,
        "eaten={open1} panel={:?} ex=0x{ex_style:x}",
        panel
    );
    check!(
        "panel_no_activate_keeps_host_focus",
        fg_now == top && text() == expected,
        "fg={fg_now:?} top={top:?} text={:?}",
        text()
    );

    // ---- B) 词条本地五笔组合：wq → 你；a → 工 → 词条 你工（宿主文本不变） ----
    panel_type(&mut d, "wq ");
    pump_for(60);
    panel_type(&mut d, "a ");
    pump_for(80);
    check!(
        "panel_composes_word_without_host_text",
        visible_panel().is_some() && text() == expected,
        "panel={:?} text={:?} expect={:?}",
        visible_panel(),
        text(),
        expected
    );
    // Enter 保存（编码留空 → 自动编码 wqaa）
    let save1 = d.press(VK_RETURN.0);
    pump_for(160);
    check!(
        "enter_saves_and_closes_panel",
        save1 && visible_panel().is_none() && text() == expected,
        "eaten={save1} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    // 等短命落盘线程写出快照（最多 ~2.5s）
    let ppwb = user_dir.as_ref().map(|d| d.join("user.ppwb"));
    let mut flushed = false;
    for _ in 0..50 {
        if let Some(p) = &ppwb {
            if p.is_file() {
                flushed = true;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    check!(
        "phrase_flush_snapshot_written",
        flushed,
        "user_dir={:?} ppwb={:?}",
        user_dir,
        ppwb
    );
    // 宿主立即输入 wqaa：基础无同码候选，用户词唯一 → 四码自动上屏 你工
    let mut eaten_ok = true;
    for c in "wqaa".chars() {
        eaten_ok &= d.press(letter_vk(c));
    }
    pump_for(60);
    pump_for(100);
    expected.push_str("你工");
    check!(
        "saved_phrase_immediately_selectable",
        eaten_ok && text() == expected,
        "eaten={eaten_ok} text={:?} expect={:?}",
        text(),
        expected
    );

    // ---- B2) 造词查重：系统已有「你」→ 拒绝；用户刚保存「你工」→ 拒绝；均保留面板不写库 ----
    let dup_base_open = panel_hotkey(&mut d);
    pump_for(160);
    panel_type(&mut d, "wq ");
    pump_for(60);
    let dup_base_enter = d.press(VK_RETURN.0);
    pump_for(120);
    check!(
        "duplicate_base_word_keeps_panel_open",
        dup_base_open && dup_base_enter && visible_panel().is_some() && text() == expected,
        "open={dup_base_open} enter={dup_base_enter} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    let dup_base_esc = d.press(VK_ESCAPE.0);
    pump_for(140);
    let dup_user_open = panel_hotkey(&mut d);
    pump_for(160);
    panel_type(&mut d, "wq ");
    pump_for(50);
    panel_type(&mut d, "a ");
    pump_for(60);
    let dup_user_enter = d.press(VK_RETURN.0);
    pump_for(120);
    check!(
        "duplicate_user_word_keeps_panel_open",
        dup_base_esc
            && dup_user_open
            && dup_user_enter
            && visible_panel().is_some()
            && text() == expected,
        "esc={dup_base_esc} open={dup_user_open} enter={dup_user_enter} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    let _ = d.press(VK_ESCAPE.0);
    pump_for(140);

    // ---- C) Tab 切编码字段 + 退格删词条 + 手动编码（新词「工你」，非系统已有词） ----
    let open2 = panel_hotkey(&mut d);
    pump_for(160);
    panel_type(&mut d, "a ");
    pump_for(50);
    panel_type(&mut d, "wq ");
    pump_for(50);
    panel_type(&mut d, "wq ");
    pump_for(60);
    let del = d.press(VK_BACK.0);
    pump_for(50);
    let tab = d.press(VK_TAB.0);
    pump_for(60);
    panel_type(&mut d, "abcd");
    pump_for(50);
    let save2 = d.press(VK_RETURN.0);
    pump_for(160);
    check!(
        "tab_backspace_manual_code_and_save",
        open2 && del && tab && save2 && visible_panel().is_none() && text() == expected,
        "open={open2} del={del} tab={tab} save={save2} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    let mut e2 = true;
    for c in "abcd".chars() {
        e2 &= d.press(letter_vk(c));
    }
    pump_for(100);
    expected.push_str("工你");
    check!(
        "manual_code_phrase_selectable",
        e2 && text() == expected,
        "eaten={e2} text={:?} expect={:?}",
        text(),
        expected
    );

    // ---- C2) 造词面板混输拼音选字（wei+6 → 微，bo+3 → 博），自动生成五笔码 tmfg；
    //          主输入 tmfg（空格）与拼音 weibo+4 都能选出「微博」 ----
    let open_py = panel_hotkey(&mut d);
    pump_for(160);
    panel_type(&mut d, "wei");
    pump_for(80);
    let pick_wei = d.press(b'6' as u16);
    pump_for(50);
    panel_type(&mut d, "bo");
    pump_for(80);
    let pick_bo = d.press(b'3' as u16);
    pump_for(60);
    let save_py = d.press(VK_RETURN.0);
    pump_for(180);
    check!(
        "pinyin_panel_selects_weibo_and_saves",
        open_py
            && pick_wei
            && pick_bo
            && save_py
            && visible_panel().is_none()
            && text() == expected,
        "open={open_py} wei={pick_wei} bo={pick_bo} save={save_py} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    // 主输入纯拼音 weibo：空开放种子/基础词典当前候选序为 1.微波 2.微薄 3.韦伯 4.微博 5.微波炉 → 4 上屏 微博。
    let mut py_eaten = true;
    for c in "weibo".chars() {
        py_eaten &= d.press(letter_vk(c));
    }
    pump_for(80);
    py_eaten &= d.press(b'4' as u16);
    pump_for(120);
    expected.push_str("微博");
    check!(
        "saved_phrase_selectable_via_pinyin",
        py_eaten && text() == expected,
        "eaten={py_eaten} text={:?} expect={:?}",
        text(),
        expected
    );
    // 主输入五笔全码 tmfg：手工造词多字词在系统词组候选前（即便系统词近期用过）→ 空格上屏 微博。
    let mut wb_eaten = true;
    for c in "tmfg".chars() {
        wb_eaten &= d.press(letter_vk(c));
    }
    pump_for(80);
    wb_eaten &= d.press(VK_SPACE.0);
    pump_for(120);
    expected.push_str("微博");
    check!(
        "saved_phrase_selectable_via_wubi_even_with_recent_base",
        wb_eaten && text() == expected,
        "eaten={wb_eaten} text={:?} expect={:?}",
        text(),
        expected
    );

    // ---- D) 空词条 Enter：保持打开并报错；Esc 关闭；快捷键再按关闭 ----
    let open3 = panel_hotkey(&mut d);
    pump_for(160);
    let enter_empty = d.press(VK_RETURN.0);
    pump_for(100);
    check!(
        "empty_word_enter_keeps_panel_open",
        open3 && enter_empty && visible_panel().is_some() && text() == expected,
        "open={open3} enter={enter_empty} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    let esc = d.press(VK_ESCAPE.0);
    pump_for(140);
    check!(
        "esc_closes_panel",
        esc && visible_panel().is_none() && text() == expected,
        "esc={esc} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    let open4 = panel_hotkey(&mut d);
    pump_for(140);
    let was_visible = visible_panel().is_some();
    let close_hotkey = panel_hotkey(&mut d);
    pump_for(140);
    check!(
        "hotkey_toggles_panel_closed",
        open4 && was_visible && close_hotkey && visible_panel().is_none(),
        "open={open4} was_visible={was_visible} close={close_hotkey} panel={:?}",
        visible_panel()
    );

    // ---- D2) 右上角 × 关闭按钮：点击立即隐藏；下一次热键轮询清理旧面板并重新打开 ----
    let open_close = panel_hotkey(&mut d);
    pump_for(160);
    let close_clicked = if let Some(panel) = visible_panel() {
        let mut rc = RECT::default();
        let rect_ok = unsafe { GetWindowRect(panel, &mut rc) }.is_ok();
        let dpi = unsafe { GetDpiForWindow(panel) }.max(96) as f32 / 96.0;
        let cx = ((480.0 - 23.0) * dpi).round() as i32;
        let cy = (14.0 * dpi).round() as i32;
        let lp = LPARAM((((cy as isize) & 0xFFFF) << 16) | ((cx as isize) & 0xFFFF));
        unsafe {
            SendMessageW(panel, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(lp));
            SendMessageW(panel, WM_LBUTTONUP, Some(WPARAM(0)), Some(lp));
        }
        pump_for(100);
        rect_ok
    } else {
        false
    };
    check!(
        "close_button_hides_panel",
        open_close && close_clicked && visible_panel().is_none(),
        "open={open_close} rect={close_clicked} panel={:?}",
        visible_panel()
    );
    let reopen_after_x = panel_hotkey(&mut d);
    pump_for(160);
    check!(
        "hotkey_reopens_after_close_button",
        reopen_after_x && visible_panel().is_some(),
        "hotkey={reopen_after_x} panel={:?}",
        visible_panel()
    );
    let esc_after_x = d.press(VK_ESCAPE.0);
    pump_for(120);
    check!(
        "esc_closes_reopened_panel",
        esc_after_x && visible_panel().is_none() && text() == expected,
        "esc={esc_after_x} panel={:?} text={:?}",
        visible_panel(),
        text()
    );

    // ---- E) 面板打开时按键不进宿主（字母/空格/数字均由面板消费） ----
    let open5 = panel_hotkey(&mut d);
    pump_for(140);
    let mut consumed = true;
    for c in ['w', '1', ' ', 'q'] {
        let vk = if c == ' ' {
            VK_SPACE.0
        } else if c.is_ascii_digit() {
            c as u16
        } else {
            letter_vk(c)
        };
        consumed &= d.press(vk);
    }
    pump_for(80);
    check!(
        "panel_consumes_keys_and_host_unchanged",
        open5 && consumed && visible_panel().is_some() && text() == expected,
        "open={open5} consumed={consumed} panel={:?} text={:?}",
        visible_panel(),
        text()
    );
    let _ = d.press(VK_ESCAPE.0);
    pump_for(80);
    let _ = d.press(VK_ESCAPE.0);
    pump_for(100);
    check!(
        "panel_escape_cleanup",
        visible_panel().is_none() && text() == expected,
        "panel={:?} text={:?}",
        visible_panel(),
        text()
    );

    check!(
        "key_gate_mismatches_zero",
        d.mismatches == 0,
        "downs={} eaten={} mismatches={}",
        d.downs,
        d.eaten,
        d.mismatches
    );

    // ---- 清理：还原前台/反激活（shutdown 同步 flush）/恢复 profile ----
    if !fg_before.0.is_null() {
        let _ = unsafe { SetForegroundWindow(fg_before) };
        pump_for(120);
    }
    // 显式 Deactivate 直连 TSF 实例：触发 RuntimeUser::shutdown 同步 flush（最新快照+压缩日志）。
    let tip_deact = unsafe { tip.Deactivate() }.is_ok();
    pump_for(220);
    let _ = tip_deact;
    let _ = t27::deactivate_our_profile();
    pump_for(220);
    let _ = activate_profile(None);
    pump_for(150);
    let _ = std::fs::remove_file(&cfg_path);

    println!(
        "t36.summary pass={pass} fail={fail} downs={} eaten={} mismatches={}",
        d.downs, d.eaten, d.mismatches
    );
    println!("RESULT={}", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 {
        0
    } else {
        1
    }
}
