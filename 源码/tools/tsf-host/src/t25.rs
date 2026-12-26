//! T2.5（T4.4 起显式用 Direct2D 构造器保留 D2D 路径验证） 自测（`--test t25`）：`pp-ui` 候选窗渲染器实屏验证。
//!
//! 不依赖 TSF 注册/注入：直接创建 `CandidateWindow`，用真实屏幕坐标显示，
//! 逐场景检查窗口样式/尺寸/DPI/像素颜色/变化才画（统计计数），并用屏幕 `BitBlt`
//! 截取窗口区域与 DIB 快照逐像素比对（验证 `UpdateLayeredWindow` 真正提交了画面且未抢焦点）。
//! 同时把实屏截图保存为 32 位 BMP（默认 `target/t25/t25_*.bmp`，可用 `PP_T25_OUT` 覆盖）
//! 供目视审查与独立脚本校验。

use pp_core::{Candidate, CandidatePage, Config, Source};
use pp_ui::{
    mouse_activate_result, window_rect, window_styles, Backend, CandidateBar, CandidateWindow,
    Theme,
};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, IsWindowVisible, PeekMessageW, TranslateMessage,
    MA_NOACTIVATE, MSG, PM_REMOVE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

struct Report {
    pass: u32,
    fail: u32,
}

impl Report {
    fn new() -> Self {
        Self { pass: 0, fail: 0 }
    }

    fn check(&mut self, name: &str, cond: bool, detail: impl AsRef<str>) {
        if cond {
            println!("t25.{name}=ok");
            self.pass += 1;
        } else {
            println!("t25.{name}=FAIL {}", detail.as_ref());
            self.fail += 1;
        }
    }
}

fn bgr(color: u32) -> [u8; 3] {
    [
        (color & 0xFF) as u8,
        ((color >> 8) & 0xFF) as u8,
        ((color >> 16) & 0xFF) as u8,
    ]
}

fn pixel(px: &[u8], width: i32, x: i32, y: i32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

fn count_region(
    px: &[u8],
    width: i32,
    rect: (i32, i32, i32, i32),
    pred: impl Fn(u8, u8, u8) -> bool,
) -> usize {
    let (x0, y0, x1, y1) = rect;
    let mut n = 0;
    for y in y0.max(0)..y1 {
        for x in x0.max(0)..x1 {
            let p = pixel(px, width, x, y);
            if pred(p[0], p[1], p[2]) {
                n += 1;
            }
        }
    }
    n
}

fn is_redish(b: u8, g: u8, r: u8) -> bool {
    r > 180 && g < 140 && b < 140 && u32::from(r) > u32::from(b) + 60
}

fn is_blueish(b: u8, g: u8, r: u8) -> bool {
    // 拼音色 #0562B9：红通道极低、蓝通道高；正文 #4A5061（R=74）的 ClearType 边缘不会误计。
    r < 50 && b > 150 && (70..140).contains(&g)
}

fn pump(ms: u64) {
    let start = Instant::now();
    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if start.elapsed() >= Duration::from_millis(ms) {
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}

/// 截取屏幕矩形（BGRA，顶向下，4 字节/像素）。
fn capture_screen(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        if mem.0.is_null() {
            ReleaseDC(None, screen);
            return None;
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..std::mem::zeroed()
        };
        let mut bits: *mut c_void = null_mut();
        let bmp = match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(_) => {
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                return None;
            }
        };
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_ok();
        let out = if ok && !bits.is_null() {
            let n = (w as usize) * (h as usize) * 4;
            Some(std::slice::from_raw_parts(bits as *const u8, n).to_vec())
        } else {
            None
        };
        let _ = SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        out
    }
}

fn mismatch_rgb(a: &[u8], b: &[u8]) -> usize {
    let mut n = 0;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        if pa[0] != pb[0] || pa[1] != pb[1] || pa[2] != pb[2] {
            n += 1;
        }
    }
    n
}

struct Capture {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    mismatches: usize,
}

/// 反复等待桌面合成后截取窗口矩形，直到与 DIB 快照 RGB 完全一致（最多 8 次）。
fn capture_window(win: &CandidateWindow) -> Option<Capture> {
    let snap = win.snapshot()?;
    let (x, y) = win.position();
    let (cw, ch) = win.size();
    let mut best: Option<Capture> = None;
    for _ in 0..8 {
        pump(60);
        let Some(px) = capture_screen(x, y, cw, ch) else {
            continue;
        };
        let mismatches = mismatch_rgb(&snap.pixels, &px);
        if mismatches == 0 {
            return Some(Capture {
                pixels: px,
                width: cw,
                height: ch,
                mismatches: 0,
            });
        }
        if best.as_ref().is_none_or(|b| mismatches < b.mismatches) {
            best = Some(Capture {
                pixels: px,
                width: cw,
                height: ch,
                mismatches,
            });
        }
    }
    best
}

fn save_bmp(path: &PathBuf, w: i32, h: i32, px: &[u8]) -> bool {
    let size = 54 + (w as usize) * (h as usize) * 4;
    let mut bmp = Vec::with_capacity(size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(size as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&w.to_le_bytes());
    bmp.extend_from_slice(&(-h).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    for chunk in px.as_chunks::<4>().0 {
        bmp.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
    }
    std::fs::write(path, &bmp).is_ok()
}

fn make_page(
    items: Vec<Candidate>,
    page: usize,
    total: usize,
    prev: bool,
    next: bool,
) -> CandidatePage {
    CandidatePage {
        items,
        page,
        page_size: 8,
        total,
        has_prev: prev,
        has_next: next,
    }
}

fn wubi_model() -> CandidateBar {
    let items = vec![
        Candidate::new("你", Source::WubiJian2).with_wubi_code("wqiy"),
        Candidate::new("仰泳", Source::WubiFull).with_wubi_code("wqiy"),
        Candidate::new("为企业", Source::WubiPrefix).with_wubi_code("wqiyab"),
        Candidate::new("未启用", Source::WubiPrefix).with_wubi_code("wqiycd"),
    ];
    CandidateBar::from_page("wqiy", None, &make_page(items, 0, 4, false, false), true)
}

fn mixed_model() -> CandidateBar {
    let items = vec![
        Candidate::new("你好", Source::WubiFull).with_wubi_code("wqvb"),
        Candidate::new("你号", Source::WubiPrefix),
        Candidate::new("泥蒿", Source::PinyinMixed),
        Candidate::new("拟好", Source::PinyinFull).with_wubi_code("rnvb"),
        Candidate::new("妮", Source::PinyinInitial),
        Candidate::new("袅", Source::PinyinMixed),
    ];
    CandidateBar::from_page("nihao", None, &make_page(items, 0, 6, false, false), true)
}

fn paging_model(prev: bool, next: bool) -> CandidateBar {
    let items = vec![
        Candidate::new("工", Source::WubiJian1).with_wubi_code("aaaa"),
        Candidate::new("阿", Source::PinyinMixed).with_wubi_code("bskg"),
        Candidate::new("啊", Source::PinyinMixed).with_wubi_code("kbsk"),
        Candidate::new("吖", Source::PinyinMixed).with_wubi_code("kuhh"),
        Candidate::new("嘎", Source::PinyinMixed).with_wubi_code("kdht"),
        Candidate::new("锕", Source::PinyinMixed).with_wubi_code("qbsk"),
        Candidate::new("锏", Source::WubiJian3).with_wubi_code("tujf"),
        Candidate::new("腌", Source::PinyinMixed).with_wubi_code("edjn"),
    ];
    CandidateBar::from_page(
        "a",
        None,
        &make_page(items, if prev { 1 } else { 0 }, 16, prev, next),
        true,
    )
}

struct Expect {
    height: i32,
    red: bool,
    blue: bool,
    left_on: bool,
    right_on: bool,
}

fn verify_scenario(
    rep: &mut Report,
    name: &str,
    win: &CandidateWindow,
    cap: &Capture,
    theme: &Theme,
    exp: &Expect,
) {
    let (fw, fh) = win.size();
    rep.check(
        &format!("{name}.size"),
        cap.width == fw && cap.height == fh && fh == exp.height,
        format!(
            "cap={}x{} win={fw}x{fh} want_h={}",
            cap.width, cap.height, exp.height
        ),
    );
    rep.check(
        &format!("{name}.screen_eq_snapshot"),
        cap.mismatches == 0,
        format!("mismatches={}", cap.mismatches),
    );
    let (x, y) = win.position();
    let rect = window_rect(win.hwnd());
    rep.check(
        &format!("{name}.window_rect"),
        rect == Some((x, y, x + fw, y + fh)),
        format!("rect={rect:?} pos=({x},{y}) size=({fw},{fh})"),
    );
    let Some(frame) = win.frame() else {
        rep.check(&format!("{name}.frame"), false, "no frame");
        return;
    };
    let px = &cap.pixels;
    let (w, h) = (cap.width, cap.height);

    // 边框：四角 == #B5C5D2；150% 时 2px 边框，第 3 像素不是边框色。
    let border = bgr(theme.border);
    let corner_ok = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)]
        .iter()
        .all(|&(cx, cy)| pixel(px, w, cx, cy)[..3] == border);
    rep.check(
        &format!("{name}.border"),
        corner_ok,
        format!("border={border:?}"),
    );
    if fh == 84 {
        let p1 = pixel(px, w, 1, 1);
        let p2 = pixel(px, w, 2, 2);
        rep.check(
            &format!("{name}.border2px"),
            p1[..3] == border && p2[..3] != border,
            format!("p(1,1)={p1:?} p(2,2)={p2:?}"),
        );
    }
    // 分隔线、光标（渲染帧几何 + 屏幕像素）。
    let div = frame.rects[4];
    let dp = pixel(px, w, w / 2, div.y);
    rep.check(
        &format!("{name}.divider"),
        dp[..3] == bgr(theme.divider),
        format!("y={} got={dp:?}", div.y),
    );
    let caret = frame.rects[5];
    let cp = pixel(px, w, caret.x + caret.w / 2, caret.y + caret.h / 2);
    rep.check(
        &format!("{name}.caret"),
        cp[..3] == bgr(theme.caret),
        format!(
            "rect=({},{},{},{}) got={cp:?}",
            caret.x, caret.y, caret.w, caret.h
        ),
    );
    // 候选行区域：首候选红色、拼音候选蓝色。
    let cy0 = div.y + div.h;
    let cy1 = h - frame.rects[0].h;
    let red = count_region(px, w, (0, cy0, w, cy1), is_redish);
    let blue = count_region(px, w, (0, cy0, w, cy1), is_blueish);
    rep.check(
        &format!("{name}.first_red"),
        (red > 0) == exp.red,
        format!("red_pixels={red} want={}", exp.red),
    );
    rep.check(
        &format!("{name}.pinyin_blue"),
        (blue > 0) == exp.blue,
        format!("blue_pixels={blue} want={}", exp.blue),
    );
    // 翻页箭头：取三角内部像素与期望色（可用 #4A5061 / 禁用 #DBE4EB）。
    let mut pager_ok = frame.tris.len() == 2;
    let mut pager_detail = String::new();
    if pager_ok {
        for (i, tri) in frame.tris.iter().enumerate() {
            let want_on = if i == 0 { exp.left_on } else { exp.right_on };
            let want = if want_on {
                theme.pager_on
            } else {
                theme.pager_off
            };
            let (tx, ty) = if tri.point_left {
                (tri.x + tri.w - 2, tri.y + tri.h / 2)
            } else {
                (tri.x + 2, tri.y + tri.h / 2)
            };
            let got = pixel(px, w, tx, ty);
            if tri.color != want || got[..3] != bgr(want) {
                pager_ok = false;
                pager_detail = format!(
                    "tri{i} color={:06x} want={want:06x} px={got:?} at({tx},{ty})",
                    tri.color
                );
                break;
            }
        }
    }
    rep.check(&format!("{name}.pager"), pager_ok, pager_detail);
}

fn frame_has_text(win: &CandidateWindow, s: &str) -> bool {
    win.frame()
        .is_some_and(|f| f.texts.iter().any(|t| t.text == s))
}

pub fn run_t25() -> i32 {
    let theme = Theme::from_config(&Config::default());
    let mut rep = Report::new();
    let out_dir = std::env::var("PP_T25_OUT").unwrap_or_else(|_| "target/t25".to_string());
    let out_dir = PathBuf::from(out_dir);
    let _ = std::fs::create_dir_all(&out_dir);

    let mut win = match CandidateWindow::new_direct2d(theme.clone()) {
        Ok(w) => w,
        Err(e) => {
            println!("ERROR: 创建候选窗失败: {e}");
            println!("t25.summary pass=0 fail=1");
            println!("RESULT=FAIL");
            return 1;
        }
    };
    let _ = win.set_dpi(96);
    let hwnd: HWND = win.hwnd();
    rep.check(
        "backend_direct2d",
        win.stats().backend == Backend::Direct2D,
        format!("backend={:?}", win.stats().backend),
    );

    // 样式/无激活：分层 + 工具窗 + 置顶 + 不激活；WM_MOUSEACTIVATE → MA_NOACTIVATE。
    let (style, ex) = window_styles(hwnd);
    rep.check(
        "style_popup",
        style & WS_POPUP.0 != 0,
        format!("style={style:#x}"),
    );
    let want_ex = WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0;
    rep.check(
        "exstyle_layered_topmost_tool_noactivate",
        ex & want_ex == want_ex,
        format!("ex={ex:#x} want_bits={want_ex:#x}"),
    );
    rep.check(
        "mouse_activate_noactivate",
        mouse_activate_result(hwnd) == MA_NOACTIVATE as isize,
        format!("ret={}", mouse_activate_result(hwnd)),
    );

    let fg_before = unsafe { GetForegroundWindow() };
    let wubi = wubi_model();
    let mixed = mixed_model();
    let page1 = paging_model(false, true);
    let page2 = paging_model(true, false);

    // ---- 1) 隐藏时 set_model：只重绘不提交；相同模型不重绘 ----
    let r1 = win.set_model(&wubi);
    let s = win.stats();
    rep.check(
        "set_model_first",
        matches!(r1, Ok(true)) && s.renders == 1 && s.updates == 0 && !win.is_visible(),
        format!(
            "r1={r1:?} renders={} updates={} visible={}",
            s.renders,
            s.updates,
            win.is_visible()
        ),
    );
    rep.check(
        "wubi_hint_suffix",
        frame_has_text(&win, "ab") && frame_has_text(&win, "cd") && !frame_has_text(&win, "wqiyab"),
        "候选 3/4 应显示剩余编码后缀 ab/cd",
    );
    let r_dup = win.set_model(&wubi);
    let s = win.stats();
    rep.check(
        "same_model_noop",
        matches!(r_dup, Ok(false)) && s.renders == 1 && s.updates == 0,
        format!(
            "r_dup={r_dup:?} renders={} updates={}",
            s.renders, s.updates
        ),
    );

    // ---- 2) 显示：首次提交 + 不抢焦点 + 实屏截图校验 ----
    let _ = win.show_at(160, 160);
    pump(120);
    let s = win.stats();
    let fg_after = unsafe { GetForegroundWindow() };
    rep.check(
        "show_commits_once",
        win.is_visible() && s.renders == 1 && s.updates == 1,
        format!(
            "renders={} updates={} visible={}",
            s.renders,
            s.updates,
            win.is_visible()
        ),
    );
    rep.check(
        "no_focus_steal",
        fg_after != hwnd && fg_after == fg_before,
        format!("fg_before={fg_before:?} fg_after={fg_after:?} hwnd={hwnd:?}"),
    );

    if let Some(cap) = capture_window(&win) {
        verify_scenario(
            &mut rep,
            "wubi4",
            &win,
            &cap,
            &theme,
            &Expect {
                height: 56,
                red: true,
                blue: false,
                left_on: false,
                right_on: false,
            },
        );
        let saved = save_bmp(
            &out_dir.join("t25_wubi4.bmp"),
            cap.width,
            cap.height,
            &cap.pixels,
        );
        rep.check(
            "wubi4.bmp_saved",
            saved,
            format!("dir={}", out_dir.display()),
        );
    } else {
        rep.check("wubi4.capture", false, "屏幕截取失败");
    }

    // ---- 3) 换模型（可见）：重绘 + 提交；混输蓝色候选 ----
    let r2 = win.set_model(&mixed);
    let s = win.stats();
    rep.check(
        "set_model_visible_redraw",
        matches!(r2, Ok(true)) && s.renders == 2 && s.updates == 2,
        format!("r2={r2:?} renders={} updates={}", s.renders, s.updates),
    );
    let mixed_width_96 = win.size().0;
    if let Some(cap) = capture_window(&win) {
        verify_scenario(
            &mut rep,
            "mixed6",
            &win,
            &cap,
            &theme,
            &Expect {
                height: 56,
                red: true,
                blue: true,
                left_on: false,
                right_on: false,
            },
        );
        let saved = save_bmp(
            &out_dir.join("t25_mixed6.bmp"),
            cap.width,
            cap.height,
            &cap.pixels,
        );
        rep.check(
            "mixed6.bmp_saved",
            saved,
            format!("dir={}", out_dir.display()),
        );
    } else {
        rep.check("mixed6.capture", false, "屏幕截取失败");
    }

    // ---- 4) 移动：只重新提交，不重绘 ----
    let _ = win.move_to(260, 210);
    pump(80);
    let s = win.stats();
    let moved_rect = window_rect(hwnd);
    rep.check(
        "move_recommit_no_redraw",
        s.renders == 2
            && s.updates == 3
            && moved_rect == Some((260, 210, 260 + win.size().0, 210 + win.size().1)),
        format!(
            "renders={} updates={} rect={moved_rect:?}",
            s.renders, s.updates
        ),
    );
    if let Some(cap) = capture_window(&win) {
        rep.check(
            "moved.screen_eq_snapshot",
            cap.mismatches == 0,
            format!("mismatches={}", cap.mismatches),
        );
    } else {
        rep.check("moved.capture", false, "屏幕截取失败");
    }

    // ---- 5) 隐藏后换模型：只重绘不提交；再次显示时提交 ----
    win.hide();
    let hidden_ok = !win.is_visible();
    let r3 = win.set_model(&page1);
    let s = win.stats();
    rep.check(
        "hidden_redraw_no_commit",
        hidden_ok && matches!(r3, Ok(true)) && s.renders == 3 && s.updates == 3,
        format!("r3={r3:?} renders={} updates={}", s.renders, s.updates),
    );
    let _ = win.show_at(200, 190);
    pump(100);
    let s = win.stats();
    rep.check(
        "reshow_commits",
        win.is_visible() && s.renders == 3 && s.updates == 4,
        format!("renders={} updates={}", s.renders, s.updates),
    );
    if let Some(cap) = capture_window(&win) {
        verify_scenario(
            &mut rep,
            "page1",
            &win,
            &cap,
            &theme,
            &Expect {
                height: 56,
                red: true,
                blue: true,
                left_on: false,
                right_on: true,
            },
        );
        let saved = save_bmp(
            &out_dir.join("t25_page1.bmp"),
            cap.width,
            cap.height,
            &cap.pixels,
        );
        rep.check(
            "page1.bmp_saved",
            saved,
            format!("dir={}", out_dir.display()),
        );
    } else {
        rep.check("page1.capture", false, "屏幕截取失败");
    }

    // ---- 6) 第 2 页：左箭头可用、右箭头禁用 ----
    let r4 = win.set_model(&page2);
    let page2_width_96 = win.size().0;
    let s = win.stats();
    rep.check(
        "page2_redraw",
        matches!(r4, Ok(true)) && s.renders == 4 && s.updates == 5,
        format!("r4={r4:?} renders={} updates={}", s.renders, s.updates),
    );
    if let Some(cap) = capture_window(&win) {
        verify_scenario(
            &mut rep,
            "page2",
            &win,
            &cap,
            &theme,
            &Expect {
                height: 56,
                red: true,
                blue: true,
                left_on: true,
                right_on: false,
            },
        );
        let saved = save_bmp(
            &out_dir.join("t25_page2.bmp"),
            cap.width,
            cap.height,
            &cap.pixels,
        );
        rep.check(
            "page2.bmp_saved",
            saved,
            format!("dir={}", out_dir.display()),
        );
    } else {
        rep.check("page2.capture", false, "屏幕截取失败");
    }

    // ---- 7) 150% DPI：高 84px、边框 2px、放大不模糊 ----
    let r5 = win.set_dpi(144);
    let s = win.stats();
    rep.check(
        "dpi150_redraw",
        matches!(r5, Ok(true))
            && win.dpi() == 144
            && win.size().1 == 84
            && s.renders == 5
            && s.updates == 6,
        format!(
            "r5={r5:?} dpi={} h={} renders={} updates={}",
            win.dpi(),
            win.size().1,
            s.renders,
            s.updates
        ),
    );
    rep.check(
        "dpi150_width_grows",
        win.size().0 > page2_width_96,
        format!("width150={} width96={page2_width_96}", win.size().0),
    );
    if let Some(cap) = capture_window(&win) {
        verify_scenario(
            &mut rep,
            "dpi150",
            &win,
            &cap,
            &theme,
            &Expect {
                height: 84,
                red: true,
                blue: true,
                left_on: true,
                right_on: false,
            },
        );
        let saved = save_bmp(
            &out_dir.join("t25_dpi150.bmp"),
            cap.width,
            cap.height,
            &cap.pixels,
        );
        rep.check(
            "dpi150.bmp_saved",
            saved,
            format!("dir={}", out_dir.display()),
        );
    } else {
        rep.check("dpi150.capture", false, "屏幕截取失败");
    }

    // ---- 8) 回到 100% + 最大宽度夹取 ----
    let r6 = win.set_dpi(96);
    let s = win.stats();
    rep.check(
        "dpi_back_96",
        matches!(r6, Ok(true))
            && win.size().1 == 56
            && win.size().0 == page2_width_96
            && s.renders == 6
            && s.updates == 7,
        format!(
            "r6={r6:?} size={:?} want_w={page2_width_96} renders={} updates={}",
            win.size(),
            s.renders,
            s.updates
        ),
    );
    let r7 = win.set_max_width(180);
    let s = win.stats();
    rep.check(
        "max_width_clamp",
        matches!(r7, Ok(true)) && win.size().0 == 180 && s.renders == 7 && s.updates == 8,
        format!(
            "r7={r7:?} size={:?} renders={} updates={}",
            win.size(),
            s.renders,
            s.updates
        ),
    );
    let r8 = win.set_max_width(0);
    let s = win.stats();
    rep.check(
        "max_width_reset",
        matches!(r8, Ok(true))
            && win.size().0 == page2_width_96
            && s.renders == 8
            && s.updates == 9,
        format!(
            "r8={r8:?} size={:?} want_w={page2_width_96} renders={} updates={}",
            win.size(),
            s.renders,
            s.updates
        ),
    );

    // ---- 9) 隐藏 ----
    win.hide();
    rep.check(
        "hide",
        !win.is_visible() && unsafe { !IsWindowVisible(hwnd).as_bool() },
        "窗口应隐藏",
    );
    let fg_final = unsafe { GetForegroundWindow() };
    rep.check(
        "no_focus_steal_final",
        fg_final != hwnd && fg_final == fg_before,
        format!("fg_before={fg_before:?} fg_final={fg_final:?}"),
    );

    println!(
        "t25.summary pass={} fail={} backend={} renders={} updates={} width96={}",
        rep.pass,
        rep.fail,
        win.stats().backend.label(),
        win.stats().renders,
        win.stats().updates,
        mixed_width_96
    );
    println!("t25.bmp_dir={}", out_dir.display());
    println!("RESULT={}", if rep.fail == 0 { "PASS" } else { "FAIL" });
    if rep.fail == 0 {
        0
    } else {
        1
    }
}
