//! T2.6 自测（`--test t26`，store + direct）：候选窗行为。
//!
//! 覆盖：显示/隐藏时机（组合显示、Esc/清空/切英文/只读隐藏）、`ITfContextView::GetTextExt`
//! 光标定位（`StoreInner::text_ext` 可控锚点）下方优先、近底翻转上方、靠右/越界夹取工作区、
//! 鼠标点选候选提交（数字键等价）、滚轮翻页 + 点选第二页、右箭头点击翻页、不抢焦点、
//! `WM_DISPLAYCHANGE`/`WM_DPICHANGED` 消息进入窗口过程并在下次刷新重排定位。

use super::*;
use pp_ui::work_area_for_rect;
use windows::core::w;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetCursorPos, GetWindowRect, IsWindowVisible, SendMessageW, SetCursorPos,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

fn find_candidate_window() -> Option<HWND> {
    unsafe {
        FindWindowW(pp_ui::CANDIDATE_WINDOW_CLASS, w!(""))
            .ok()
            .filter(|h| !h.0.is_null())
    }
}

fn visible_candidate_window() -> Option<HWND> {
    find_candidate_window().filter(|h| unsafe { IsWindowVisible(*h).as_bool() })
}

fn window_rect_of(h: HWND) -> Option<RECT> {
    let mut rc = RECT::default();
    unsafe { GetWindowRect(h, &mut rc).ok()? };
    Some(rc)
}

fn click_window(h: HWND, x: i32, y: i32) {
    let lp = ((y as isize) << 16) | ((x as isize) & 0xFFFF);
    unsafe {
        SendMessageW(h, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(lp)));
    }
}

fn wheel_window(h: HWND, delta: i16) {
    let wp = (delta as u16 as usize) << 16;
    unsafe {
        SendMessageW(h, WM_MOUSEWHEEL, Some(WPARAM(wp)), Some(LPARAM(0)));
    }
}

pub(crate) fn run_t26(h: &T22Host<'_>) -> i32 {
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
            println!("t26.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(120);
    let mut d = T23Drive::new(ks, ctx1);
    let text = || store_text(store1);
    let anchor = RECT {
        left: 400,
        top: 300,
        right: 418,
        bottom: 318,
    };
    store1.borrow_mut().text_ext = Some(anchor);
    let work = work_area_for_rect(anchor);
    println!(
        "t26.info work=({},{})-({},{}) host={top:?}",
        work.left, work.top, work.right, work.bottom
    );
    let fg_before = unsafe { GetForegroundWindow() };
    let commit_base = text();

    // A) 初始无可见候选窗
    let init = visible_candidate_window();
    check!(
        "no_visible_window_initially",
        init.is_none(),
        "visible={init:?}"
    );

    // B) 输入 wq → 显示在锚点下方（GetTextExt 路径）
    d.press(0x57); // w
    d.press(0x51); // q
    pump_for(100);
    let cand = match visible_candidate_window() {
        Some(h) => h,
        None => {
            check!("show_on_composition", false, "候选窗未显示");
            println!("t26.summary pass={pass} fail={fail}");
            println!("RESULT=FAIL");
            return 1;
        }
    };
    let r1 = window_rect_of(cand).unwrap_or_default();
    let w_wq = r1.right - r1.left;
    check!(
        "show_below_anchor",
        r1.left == 400 && r1.top == 320 && r1.bottom - r1.top == 56 && w_wq > 0,
        "rect=({},{},{},{}) want left=400 top=320 h=56",
        r1.left,
        r1.right,
        r1.top,
        r1.bottom
    );
    let fg_shown = unsafe { GetForegroundWindow() };
    check!(
        "no_focus_steal_on_show",
        Some(fg_shown) != Some(cand),
        "fg_shown={fg_shown:?} cand={cand:?}"
    );

    // C) 输入 wqiy → 仍显示且宽度随候选数变化
    d.press(0x49); // i
    d.press(0x59); // y
    pump_for(100);
    let r2 = window_rect_of(cand).unwrap_or_default();
    let w_wqiy = r2.right - r2.left;
    check!(
        "show_wqiy",
        visible_candidate_window() == Some(cand)
            && r2.left == 400
            && r2.top == 320
            && r2.bottom - r2.top == 56
            && w_wqiy > 0,
        "rect=({},{},{},{}) w_wq={w_wq} w_wqiy={w_wqiy}",
        r2.left,
        r2.right,
        r2.top,
        r2.bottom
    );

    // D) 锚点移近工作区底部 → 翻转到上方
    let bottom_anchor = RECT {
        left: 400,
        top: work.bottom - 40,
        right: 418,
        bottom: work.bottom - 22,
    };
    store1.borrow_mut().text_ext = Some(bottom_anchor);
    d.press(0x08); // backspace
    d.press(0x59); // y
    pump_for(100);
    let r3 = window_rect_of(cand).unwrap_or_default();
    let h3 = r3.bottom - r3.top;
    let want_y = bottom_anchor.top - 2 - h3;
    check!(
        "flip_above_near_bottom",
        r3.top == want_y && r3.top >= work.top && r3.left == 400,
        "rect=({},{},{},{}) want_y={want_y}",
        r3.left,
        r3.right,
        r3.top,
        r3.bottom
    );

    // E) 锚点靠右越出工作区 → 右夹取
    let right_anchor = RECT {
        left: work.right - 10,
        top: anchor.top,
        right: work.right + 8,
        bottom: anchor.bottom,
    };
    store1.borrow_mut().text_ext = Some(right_anchor);
    d.press(0x08);
    d.press(0x59);
    pump_for(100);
    let r4 = window_rect_of(cand).unwrap_or_default();
    check!(
        "clamp_right_to_work",
        r4.right == work.right && r4.left >= work.left && r4.top == 320,
        "rect=({},{},{},{}) work.right={}",
        r4.left,
        r4.right,
        r4.top,
        r4.bottom,
        work.right
    );

    // F) 点输入行空白无动作；点第一候选项 → 提交「你」并隐藏
    store1.borrow_mut().text_ext = Some(anchor);
    d.press(0x08);
    d.press(0x59);
    pump_for(100);
    let before = text();
    click_window(cand, 20, 10);
    pump_for(40);
    let still = visible_candidate_window() == Some(cand);
    check!(
        "click_input_row_noop",
        still && text() == before,
        "visible={still} text_changed={}",
        text() != before
    );
    click_window(cand, 22, 40);
    pump_for(140);
    let after = text();
    check!(
        "click_first_commits_and_hides",
        after == format!("{commit_base}你") && visible_candidate_window().is_none(),
        "base={commit_base:?} after={after:?} visible={}",
        visible_candidate_window().is_some()
    );

    // G) 滚轮翻页 + 点选第二页首项（与第一页首项「工」不同）
    let base_g = text();
    d.press(0x41); // a
    pump_for(100);
    let cand_a = match visible_candidate_window() {
        Some(h) => h,
        None => cand,
    };
    let ra = window_rect_of(cand_a).unwrap_or_default();
    let w_a = ra.right - ra.left;
    wheel_window(cand_a, -120);
    pump_for(80);
    click_window(cand_a, 22, 40);
    pump_for(140);
    let after_p2 = text();
    let page2_first = after_p2.strip_prefix(&base_g).unwrap_or("").to_string();
    check!(
        "wheel_next_then_click",
        !page2_first.is_empty() && page2_first != "工" && visible_candidate_window().is_none(),
        "w_a={w_a} page2_first={page2_first:?} visible={}",
        visible_candidate_window().is_some()
    );

    // H) 点右箭头翻页 + 点选（同样得到非「工」结果）
    store1.borrow_mut().text_ext = Some(anchor);
    let base_h = text();
    d.press(0x41); // a
    pump_for(100);
    let cand_a2 = match visible_candidate_window() {
        Some(h) => h,
        None => cand,
    };
    let ra2 = window_rect_of(cand_a2).unwrap_or_default();
    let w_a2 = ra2.right - ra2.left;
    click_window(cand_a2, w_a2 - 16, 40);
    pump_for(80);
    click_window(cand_a2, 22, 40);
    pump_for(140);
    let after_arrow = text();
    let arrow_first = after_arrow.strip_prefix(&base_h).unwrap_or("").to_string();
    check!(
        "arrow_next_then_click",
        !arrow_first.is_empty() && arrow_first != "工",
        "w_a2={w_a2} arrow_first={arrow_first:?}"
    );

    // I) Esc 隐藏；清空退格隐藏
    store1.borrow_mut().text_ext = Some(anchor);
    d.press(0x57);
    d.press(0x51);
    pump_for(80);
    let shown = visible_candidate_window().is_some();
    d.press(0x1B); // Esc
    pump_for(80);
    check!(
        "esc_hides",
        shown && visible_candidate_window().is_none(),
        "shown={shown} hidden={}",
        visible_candidate_window().is_none()
    );
    d.press(0x57);
    d.press(0x51);
    pump_for(80);
    let shown2 = visible_candidate_window().is_some();
    d.press(0x08);
    pump_for(50);
    let mid_visible = visible_candidate_window().is_some();
    d.press(0x08);
    pump_for(80);
    check!(
        "clear_buffer_hides",
        shown2 && mid_visible && visible_candidate_window().is_none(),
        "shown2={shown2} mid={mid_visible} end_hidden={}",
        visible_candidate_window().is_none()
    );

    // J) Ctrl 单按切英文：提交首选并隐藏；再切回中文
    let base_j = text();
    d.press(0x57);
    d.press(0x51);
    pump_for(80);
    let shown3 = visible_candidate_window().is_some();
    d.tap(VK_LCONTROL.0);
    pump_for(100);
    let after_ctrl = text();
    check!(
        "ctrl_tap_commits_and_hides",
        shown3 && after_ctrl == format!("{base_j}你") && visible_candidate_window().is_none(),
        "shown3={shown3} base={base_j:?} after={after_ctrl:?} visible={}",
        visible_candidate_window().is_some()
    );
    d.tap(VK_LCONTROL.0); // 切回中文
    pump_for(60);

    // K) 只读文档：按键放行且候选窗不显示
    store1.borrow_mut().readonly = true;
    d.press(0x57);
    d.press(0x51);
    pump_for(80);
    let ro_visible = visible_candidate_window().is_some();
    store1.borrow_mut().readonly = false;
    check!("readonly_no_window", !ro_visible, "visible={ro_visible}");

    // L) 不抢焦点（窗口句柄绝不应成为前台窗口；允许测试环境里前台被其它窗口合法切换）
    let fg_after = unsafe { GetForegroundWindow() };
    let cand_now = find_candidate_window();
    check!(
        "no_focus_steal",
        Some(fg_after) != cand_now && Some(fg_after) != visible_candidate_window(),
        "fg_before={fg_before:?} fg_after={fg_after:?} cand={cand_now:?}"
    );

    // M) WM_DISPLAYCHANGE + WM_DPICHANGED 消息进入窗口过程，下次刷新重排（位置回到锚点下方）
    store1.borrow_mut().text_ext = Some(anchor);
    d.press(0x57);
    d.press(0x51);
    d.press(0x49);
    d.press(0x59);
    pump_for(80);
    let cand_m = match visible_candidate_window() {
        Some(h) => h,
        None => cand,
    };
    let sug = RECT {
        left: 10,
        top: 10,
        right: 110,
        bottom: 66,
    };
    unsafe {
        SendMessageW(cand_m, WM_DISPLAYCHANGE, Some(WPARAM(0)), Some(LPARAM(0)));
        SendMessageW(
            cand_m,
            WM_DPICHANGED,
            Some(WPARAM((144usize << 16) | 144)),
            Some(LPARAM(&sug as *const RECT as isize)),
        );
    }
    d.press(0x08);
    d.press(0x59);
    pump_for(120);
    let r_m = window_rect_of(cand_m).unwrap_or_default();
    check!(
        "display_dpi_refresh_repositions",
        visible_candidate_window() == Some(cand_m)
            && r_m.left == 400
            && r_m.top == 320
            && r_m.bottom - r_m.top == 56,
        "rect=({},{},{},{})",
        r_m.left,
        r_m.right,
        r_m.top,
        r_m.bottom
    );
    d.press(0x1B);
    pump_for(80);
    check!(
        "final_hidden",
        visible_candidate_window().is_none(),
        "visible={}",
        visible_candidate_window().is_some()
    );

    // N) 鼠标拖动候选窗：移动到 (+60,+40) → candidate.x/y 写回配置；
    //    锚点改变后再次组合仍固定在同一位置（不跟随光标）。
    store1.borrow_mut().text_ext = Some(anchor);
    d.press(0x57); // w
    d.press(0x51); // q
    pump_for(100);
    if let Some(cand_n) = visible_candidate_window() {
        let r0 = window_rect_of(cand_n).unwrap_or_default();
        let mut old_pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut old_pt);
        }
        let start = (r0.left + 20, r0.top + 10);
        unsafe {
            let _ = SetCursorPos(start.0, start.1);
        }
        let mut cur = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cur);
        }
        if (cur.x, cur.y) == start {
            let lp = (10isize << 16) | 20;
            unsafe {
                SendMessageW(cand_n, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(lp)));
                let _ = SetCursorPos(start.0 + 60, start.1 + 40);
                SendMessageW(cand_n, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
            }
            pump_for(40);
            unsafe {
                SendMessageW(cand_n, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
                let _ = SetCursorPos(old_pt.x, old_pt.y);
            }
            pump_for(180);
            let r1 = window_rect_of(cand_n).unwrap_or_default();
            let drag_ok = (r1.left - r0.left - 60).abs() <= 3 && (r1.top - r0.top - 40).abs() <= 3;
            check!(
                "drag_moves_candidate_window",
                drag_ok,
                "before=({},{}) after=({},{}) want=(+60,+40)",
                r0.left,
                r0.top,
                r1.left,
                r1.top
            );
            let cfg_text = std::env::var("PP_CONFIG_PATH")
                .ok()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .unwrap_or_default();
            let has_xy = cfg_text.contains("x =") && cfg_text.contains("y =");
            check!(
                "drag_persists_candidate_xy",
                has_xy,
                "cfg_len={}",
                cfg_text.len()
            );
            // 取消当前组合 → 换锚点到 (700,200) → 再次组合；仍应固定在拖动后的位置。
            d.press(0x1B);
            pump_for(60);
            store1.borrow_mut().text_ext = Some(RECT {
                left: 700,
                top: 200,
                right: 718,
                bottom: 218,
            });
            d.press(0x57);
            d.press(0x51);
            pump_for(120);
            let r2 = visible_candidate_window()
                .and_then(window_rect_of)
                .unwrap_or_default();
            check!(
                "pinned_position_ignores_anchor",
                drag_ok && r2.left == r1.left && r2.top == r1.top,
                "pinned=({},{}) second=({},{})",
                r1.left,
                r1.top,
                r2.left,
                r2.top
            );
            d.press(0x1B);
            pump_for(60);
        } else {
            println!("t26.drag_skipped=1 (SetCursorPos unavailable)");
            d.press(0x1B);
            pump_for(60);
        }
    } else {
        check!("drag_show_candidate", false, "候选窗未显示");
    }

    println!("t26.summary pass={pass} fail={fail}");
    println!("RESULT={}", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 {
        0
    } else {
        1
    }
}
