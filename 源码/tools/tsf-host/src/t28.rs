//! T2.8 自测（`--test t28`，store + direct）：混输接入界面与模式。
//!
//! 需 `PP_PPY_PATH` 指向真实 `pppy` 词典（`dict-builder build-pppy` 产物；缺失/损坏降级由
//! `check_t28.py` 另起进程验证）；`PP_CONFIG_PATH` 由 `main()` 指向临时隔离配置（初始混输开）。
//!
//! 覆盖：
//! - 混输组合 `nihao` → 候选窗显示，首候选红、其余拼音候选蓝（`pinyin_color`），`(全码)` 提示
//!   来自引擎补全的 `wubi_code`；空格提交「你好」；
//! - 五笔页 `wq` 候选窗无拼音蓝像素（来源标识：五笔/拼音）；Esc 取消；
//! - `'` 音节分隔：`xi'an ` → 西安；`wq'`（末段非完整音节）回退第三候选「您」；
//! - 混输组合中标点自动上屏 `nihao,` → `你好，`；
//! - `zgrm` 五笔 Z 通配 4 条 + 拼音 1 条同页（混合来源红/蓝像素），空格提交五笔首位「寶」；
//! - 输入长度上限：混输 32 字符（第 33 个被忽略 + 蜂鸣）、缓冲保持 32；Esc 取消；
//! - 外部改 `config.ini` → 2s 节流重载关闭混输 → 纯五笔（`nihao` 第 5 码忽略，空格提交原码 `niha`）；
//!   再改回开启 → 混输恢复（`nihao ` → 你好）；
//! - 标点/全半角经引擎统一输出：半角中文逗号 `，`、半角 `-` 直通；`Shift+Space` 切全角
//!   （compartment FULLSHAPE 位）→ `-` → `－`、空格 → U+3000；英文半角 `,` 直通 →
//!   英文全角 `,` → `，`；`CtrlLeft` 单按切中/英写回 compartment。
//!
//! 截图（可选 `PP_T28_OUT=<dir>`）：保存 `t28_{nihao,wq,apostrophe,zgrm}.bmp` 供独立脚本核对像素。

use super::*;
use pp_core::{Config, IniDoc};
use std::path::Path;
use windows::core::w;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_LCONTROL, VK_LSHIFT, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PLUS, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect, IsWindowVisible};

const FULLSHAPE_BIT: i32 = 0x8;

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

/// 屏幕截取（RGB 顶向下；同 t27 的 32 位 DIB 截屏）。
struct Shot {
    w: i32,
    h: i32,
    px: Vec<[u8; 4]>,
}

impl Shot {
    fn count_red(&self) -> usize {
        self.px
            .iter()
            .filter(|p| {
                let [r, g, b, _] = **p;
                r > 180 && g < 140 && b < 140 && r > b + 60
            })
            .count()
    }

    fn count_blue(&self) -> usize {
        self.px
            .iter()
            .filter(|p| {
                let [r, g, b, _] = **p;
                r < 50 && b > 150 && (70..140).contains(&g)
            })
            .count()
    }
}

fn capture_screen(rc: RECT) -> Option<Shot> {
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
                px.push([c[2], c[1], c[0], c[3]]); // BGRX → RGBX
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

/// 可选：`PP_T28_OUT=<dir>` 时把候选窗实屏截图存为 32 位顶向下 BMP（供 `check_t28.py` 独立核对）。
fn maybe_save_shot(name: &str, shot: &Shot) {
    let Some(dir) = std::env::var_os("PP_T28_OUT") else {
        return;
    };
    let path = std::path::PathBuf::from(dir).join(format!("t28_{name}.bmp"));
    let size = 54 + shot.px.len() * 4;
    let mut bmp = Vec::with_capacity(size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(size as u32).to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&shot.w.to_le_bytes());
    bmp.extend_from_slice(&(-shot.h).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&[0u8; 24]);
    for p in &shot.px {
        bmp.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    let _ = std::fs::write(&path, &bmp);
}

/// 截取当前可见候选窗并统计红/蓝像素；返回 `(w, h, red, blue)`。
fn capture_candidate(tag: &str) -> Option<(i32, i32, usize, usize)> {
    let hwnd = visible_candidate_window()?;
    let rc = window_rect_of(hwnd)?;
    let shot = capture_screen(rc)?;
    let out = (shot.w, shot.h, shot.count_red(), shot.count_blue());
    maybe_save_shot(tag, &shot);
    Some(out)
}

fn write_config_mixed(path: &Path, mixed: bool) -> bool {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let mut doc = IniDoc::parse(&existing);
    let ok = doc
        .set("input.mixed_pinyin", if mixed { "true" } else { "false" })
        .is_ok();
    ok && std::fs::write(path, doc.to_text()).is_ok()
}

fn read_config_mixed(path: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(Config::from_text(&text).input.mixed_pinyin)
}

fn letter_vk(c: char) -> u16 {
    c.to_ascii_uppercase() as u16
}

fn shift_space(d: &mut T23Drive<'_>) -> bool {
    d.key_down(VK_LSHIFT.0, false);
    let eaten = d.press(VK_SPACE.0);
    d.key_up(VK_LSHIFT.0);
    eaten
}

pub(crate) fn run_t28(h: &T22Host<'_>) -> i32 {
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
            println!("t28.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }
    let mgr: ITfCompartmentMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: --test t28 QI ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    let cfg_path = match std::env::var_os("PP_CONFIG_PATH") {
        Some(p) => std::path::PathBuf::from(p),
        None => {
            println!("ERROR: --test t28 需要 PP_CONFIG_PATH");
            return 2;
        }
    };
    let pppy = match std::env::var_os("PP_PPY_PATH") {
        Some(p) if !p.is_empty() => std::path::PathBuf::from(p),
        _ => {
            println!("ERROR: --test t28 需要 PP_PPY_PATH（pppy 词典路径）");
            return 2;
        }
    };
    if !pppy.is_file() {
        println!("ERROR: PP_PPY_PATH 不是文件: {}", pppy.display());
        return 2;
    }
    println!(
        "t28.info pppy=\"{}\" cfg=\"{}\"",
        pppy.display(),
        cfg_path.display()
    );
    const OPENCLOSE: GUID = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;
    const CONVERSION: GUID = GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION;

    // ---- A) 初始隔离配置（混输开）与焦点绑定 ----
    let init_mixed = read_config_mixed(&cfg_path);
    check!(
        "config_initial_mixed_on",
        init_mixed == Some(true),
        "path={:?} mixed={:?}",
        cfg_path,
        init_mixed
    );
    let fg_before = unsafe { GetForegroundWindow() };
    let fg_ok = ensure_foreground(top, top);
    pump_for(150);
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(140);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(170);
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

    // ---- B) nihao：混输拼音候选（首红 + 其余拼音蓝 + (wqvb) 提示）→ 空格提交「你好」 ----
    for c in "nihao".chars() {
        d.press(letter_vk(c));
    }
    pump_for(160);
    check!(
        "nihao_composing",
        text() == format!("{expected}nihao"),
        "text={:?} expect={:?}",
        text(),
        format!("{expected}nihao")
    );
    match capture_candidate("nihao") {
        Some((w, h, red, blue)) => {
            println!("t28.info shot nihao w={w} h={h} red={red} blue={blue}");
            check!(
                "nihao_candidates_red_and_pinyin_blue",
                red >= 3 && blue >= 3 && w > h,
                "w={w} h={h} red={red} blue={blue}"
            );
        }
        None => check!(
            "nihao_candidates_red_and_pinyin_blue",
            false,
            "no visible candidate window"
        ),
    }
    let fg_now = unsafe { GetForegroundWindow() };
    check!(
        "no_focus_steal_candidate",
        Some(fg_now) != visible_candidate_window(),
        "fg={fg_now:?} cand={:?}",
        visible_candidate_window()
    );
    d.press(VK_SPACE.0);
    pump_for(80);
    expected.push_str("你好");
    check!(
        "nihao_space_commits_pinyin",
        text() == expected && visible_candidate_window().is_none(),
        "text={:?} expect={expected:?} visible={:?}",
        text(),
        visible_candidate_window()
    );

    // ---- C) wq 五笔页（无拼音蓝像素）→ Esc 取消 ----
    d.press(letter_vk('w'));
    d.press(letter_vk('q'));
    pump_for(160);
    check!(
        "wq_composing",
        text() == format!("{expected}wq"),
        "text={:?}",
        text()
    );
    match capture_candidate("wq") {
        Some((w, h, red, blue)) => {
            println!("t28.info shot wq w={w} h={h} red={red} blue={blue}");
            check!(
                "wq_page_has_no_pinyin_blue",
                red >= 3 && blue == 0 && w > h,
                "w={w} h={h} red={red} blue={blue}"
            );
        }
        None => check!(
            "wq_page_has_no_pinyin_blue",
            false,
            "no visible candidate window"
        ),
    }
    let esc = d.press(VK_ESCAPE.0);
    pump_for(80);
    check!(
        "wq_esc_cancels",
        esc && text() == expected && visible_candidate_window().is_none(),
        "esc={esc} text={:?}",
        text()
    );

    // ---- D) xi'an：' 作音节分隔 → 空格提交「西安」 ----
    d.press(letter_vk('x'));
    d.press(letter_vk('i'));
    pump_for(80);
    d.press(VK_OEM_7.0);
    pump_for(140);
    check!(
        "apostrophe_inserted_as_separator",
        text() == format!("{expected}xi'"),
        "text={:?}",
        text()
    );
    match capture_candidate("apostrophe") {
        Some((w, h, red, blue)) => {
            println!("t28.info shot apostrophe w={w} h={h} red={red} blue={blue}");
            check!(
                "apostrophe_prefix_candidates_pinyin",
                red >= 3 && blue >= 3 && w > h,
                "w={w} h={h} red={red} blue={blue}"
            );
        }
        None => check!(
            "apostrophe_prefix_candidates_pinyin",
            false,
            "no visible candidate window"
        ),
    }
    d.press(letter_vk('a'));
    d.press(letter_vk('n'));
    pump_for(80);
    check!(
        "xian_apostrophe_composing",
        text() == format!("{expected}xi'an"),
        "text={:?}",
        text()
    );
    d.press(VK_SPACE.0);
    pump_for(80);
    expected.push_str("西安");
    check!(
        "xian_space_commits",
        text() == expected && visible_candidate_window().is_none(),
        "text={:?} expect={expected:?}",
        text()
    );

    // ---- E) wq' 非音节末段 → 回退第三候选「您」（当前空种子基线与隔离用户目录；旧基线曾为低/仰） ----
    d.press(letter_vk('w'));
    d.press(letter_vk('q'));
    pump_for(80);
    d.press(VK_OEM_7.0);
    pump_for(80);
    expected.push('您');
    check!(
        "apostrophe_fallback_third_candidate",
        text() == expected && visible_candidate_window().is_none(),
        "text={:?} expect={expected:?}",
        text()
    );

    // ---- F) 混输组合中标点自动上屏：nihao, → 你好， ----
    for c in "nihao".chars() {
        d.press(letter_vk(c));
    }
    pump_for(100);
    let comma = d.press(VK_OEM_COMMA.0);
    pump_for(80);
    expected.push_str("你好，");
    check!(
        "mixed_punct_auto_commit",
        comma && text() == expected && visible_candidate_window().is_none(),
        "eaten={comma} text={:?} expect={expected:?}",
        text()
    );

    // ---- G) zgrm：五笔 Z 通配（4 条）+ 拼音「中国人民」同页 → 红/蓝像素；空格提交五笔首位「寶」 ----
    for c in "zgrm".chars() {
        d.press(letter_vk(c));
    }
    pump_for(160);
    check!(
        "zgrm_composing_mixed_sources",
        text() == format!("{expected}zgrm"),
        "text={:?}",
        text()
    );
    // 词组表启用后 zgrm 五笔候选 12 条（8/页）：第 2 页含 4 条五笔词组 + 拼音「中国人民」→ 红/蓝同页。
    d.press(VK_OEM_PLUS.0);
    pump_for(100);
    match capture_candidate("zgrm") {
        Some((w, h, red, blue)) => {
            println!("t28.info shot zgrm w={w} h={h} red={red} blue={blue}");
            check!(
                "zgrm_mixed_page_red_and_blue",
                red >= 3 && blue >= 3 && w > h,
                "w={w} h={h} red={red} blue={blue}"
            );
        }
        None => check!(
            "zgrm_mixed_page_red_and_blue",
            false,
            "no visible candidate window"
        ),
    }
    d.press(VK_OEM_MINUS.0);
    pump_for(100);
    d.press(VK_SPACE.0);
    pump_for(80);
    expected.push('寶');
    check!(
        "zgrm_space_commits_wubi_first",
        text() == expected && visible_candidate_window().is_none(),
        "text={:?} expect={expected:?}",
        text()
    );

    // ---- H) 混输输入长度上限 32：第 33 个字母被忽略（+ 蜂鸣） ----
    let mut eaten32 = true;
    for _ in 0..32 {
        if !d.press(letter_vk('a')) {
            eaten32 = false;
        }
    }
    pump_for(80);
    let a32 = "a".repeat(32);
    check!(
        "mixed_buffer_holds_32",
        eaten32 && text() == format!("{expected}{a32}"),
        "eaten32={eaten32} len={}",
        text().chars().count()
    );
    let eaten33 = d.press(letter_vk('a'));
    pump_for(80);
    check!(
        "mixed_limit_33rd_ignored",
        eaten33 && text() == format!("{expected}{a32}"),
        "eaten33={eaten33} text={:?}",
        text()
    );
    let esc33 = d.press(VK_ESCAPE.0);
    pump_for(80);
    check!(
        "mixed_limit_esc_resets",
        esc33 && text() == expected && visible_candidate_window().is_none(),
        "esc={esc33} text={:?}",
        text()
    );

    // ---- I) 配置重载关闭混输 → 纯五笔（4 码上限 / 第 5 码忽略 / 空格提交原码 niha） ----
    let wrote_off = write_config_mixed(&cfg_path, false);
    check!(
        "config_write_mixed_off",
        wrote_off && read_config_mixed(&cfg_path) == Some(false),
        "wrote={wrote_off} read={:?}",
        read_config_mixed(&cfg_path)
    );
    pump_for(2300);
    t27::poke_reload(&mut d);
    pump_for(80);
    for c in "niha".chars() {
        d.press(letter_vk(c));
    }
    pump_for(80);
    check!(
        "wubi_only_buffer_4",
        text() == format!("{expected}niha"),
        "text={:?}",
        text()
    );
    let eaten5 = d.press(letter_vk('o'));
    pump_for(60);
    check!(
        "wubi_only_5th_ignored",
        eaten5 && text() == format!("{expected}niha"),
        "eaten={eaten5} text={:?}",
        text()
    );
    d.press(VK_SPACE.0);
    pump_for(80);
    expected.push_str("niha");
    check!(
        "wubi_only_space_commits_raw",
        text() == expected && visible_candidate_window().is_none(),
        "text={:?} expect={expected:?}",
        text()
    );

    // ---- J) 配置重载重新开启混输 → 即时生效（nihao → 你好） ----
    let wrote_on = write_config_mixed(&cfg_path, true);
    check!(
        "config_write_mixed_on",
        wrote_on && read_config_mixed(&cfg_path) == Some(true),
        "wrote={wrote_on} read={:?}",
        read_config_mixed(&cfg_path)
    );
    pump_for(2300);
    t27::poke_reload(&mut d);
    pump_for(80);
    for c in "nihao".chars() {
        d.press(letter_vk(c));
    }
    pump_for(100);
    check!(
        "mixed_reenabled_composing",
        text() == format!("{expected}nihao"),
        "text={:?}",
        text()
    );
    d.press(VK_SPACE.0);
    pump_for(80);
    expected.push_str("你好");
    check!(
        "mixed_reenabled_commits_pinyin",
        text() == expected && visible_candidate_window().is_none(),
        "text={:?} expect={expected:?} visible={:?}",
        text(),
        visible_candidate_window()
    );

    // ---- K) 标点自动上屏与全半角经引擎统一输出 ----
    if comp_get(&mgr, &OPENCLOSE) != Some(1) {
        d.tap(VK_LCONTROL.0);
        pump_for(60);
    }
    let conv0 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    check!(
        "mode_chinese_halfwidth_initially",
        comp_get(&mgr, &OPENCLOSE) == Some(1) && (conv0 & FULLSHAPE_BIT) == 0,
        "openclose={:?} conv=0x{conv0:x}",
        comp_get(&mgr, &OPENCLOSE)
    );
    let dash_half = d.press(VK_OEM_MINUS.0);
    pump_for(40);
    check!(
        "idle_halfwidth_dash_passthrough",
        !dash_half && text() == expected,
        "eaten={dash_half} text={:?}",
        text()
    );
    let comma_zh = d.press(VK_OEM_COMMA.0);
    pump_for(40);
    expected.push('，');
    check!(
        "idle_chinese_comma_insert",
        comma_zh && text() == expected,
        "eaten={comma_zh} text={:?} expect={expected:?}",
        text()
    );
    let fs_on = shift_space(&mut d);
    pump_for(60);
    let conv1 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    check!(
        "shift_space_fullwidth_on",
        fs_on && (conv1 & FULLSHAPE_BIT) != 0,
        "eaten={fs_on} conv=0x{conv1:x}"
    );
    let dash_full = d.press(VK_OEM_MINUS.0);
    pump_for(40);
    expected.push('－');
    check!(
        "idle_fullwidth_dash_output",
        dash_full && text() == expected,
        "eaten={dash_full} text={:?} expect={expected:?}",
        text()
    );
    let space_full = d.press(VK_SPACE.0);
    pump_for(40);
    expected.push('\u{3000}');
    check!(
        "idle_fullwidth_space_output",
        space_full && text() == expected,
        "eaten={space_full} text={:?} expect={expected:?}",
        text()
    );
    let fs_off = shift_space(&mut d);
    pump_for(60);
    let conv2 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    check!(
        "shift_space_fullwidth_off",
        fs_off && (conv2 & FULLSHAPE_BIT) == 0,
        "eaten={fs_off} conv=0x{conv2:x}"
    );
    let tap_en = d.tap(VK_LCONTROL.0);
    pump_for(60);
    check!(
        "ctrl_tap_toggles_english",
        tap_en && comp_get(&mgr, &OPENCLOSE) == Some(0),
        "eaten={tap_en} openclose={:?}",
        comp_get(&mgr, &OPENCLOSE)
    );
    let comma_en_half = d.press(VK_OEM_COMMA.0);
    pump_for(40);
    check!(
        "english_halfwidth_punct_passthrough",
        !comma_en_half && text() == expected,
        "eaten={comma_en_half} text={:?}",
        text()
    );
    let fs_en = shift_space(&mut d);
    pump_for(60);
    let conv3 = comp_get(&mgr, &CONVERSION).unwrap_or(0);
    let comma_en_full = d.press(VK_OEM_COMMA.0);
    pump_for(40);
    expected.push('，');
    check!(
        "english_fullwidth_punct_output",
        fs_en && (conv3 & FULLSHAPE_BIT) != 0 && comma_en_full && text() == expected,
        "fs={fs_en} conv=0x{conv3:x} eaten={comma_en_full} text={:?}",
        text()
    );
    let _ = shift_space(&mut d);
    pump_for(50);
    let _ = d.tap(VK_LCONTROL.0);
    pump_for(50);
    check!(
        "back_to_chinese_halfwidth",
        comp_get(&mgr, &OPENCLOSE) == Some(1)
            && (comp_get(&mgr, &CONVERSION).unwrap_or(0) & FULLSHAPE_BIT) == 0,
        "openclose={:?} conv={:?}",
        comp_get(&mgr, &OPENCLOSE),
        comp_get(&mgr, &CONVERSION)
    );

    check!(
        "key_gate_mismatches_zero",
        d.mismatches == 0,
        "downs={} eaten={} mismatches={}",
        d.downs,
        d.eaten,
        d.mismatches
    );

    // ---- 清理：还原前台、反激活/恢复 profile（避免影响后续窗口宿主 e2e） ----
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
        "t28.summary pass={pass} fail={fail} downs={} eaten={} mismatches={}",
        d.downs, d.eaten, d.mismatches
    );
    println!("RESULT={}", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 {
        0
    } else {
        1
    }
}
