//! T4.4 性能与资源验收自测（`--test t44`，store + direct，需 `PP_PPY_PATH` 指向真实 pppy）。
//!
//! 测量项（对应计划第 2 章指标与 `docs/perf-final.md`）：
//! - 冷态首键：TIP 已创建/激活（DLL 已加载、内嵌字表已解码、拼音词典尚未映射）后，第一次
//!   按键（`n`，触发 `LazyPinyin` → `PppyDict::open` mmap + 全量校验 + 混输候选 + 候选窗）
//!   的 `OnTestKeyDown + OnKeyDown` 耗时；
//! - 热态按键：确定性键序列（五笔/混输/数字选词/翻页/退格/Esc/标点，约 2400 键）逐键耗时
//!   P50 / P99 / max（含候选窗刷新）；同时统计 Test/Exec 不一致数；
//! - 候选窗首帧绘制：独立 `pp-ui::Renderer` 首次构建 + `build_frame` + `render_frame` 耗时
//!   （含 D2D/DirectWrite 初始化、首帧 DIB 绘制）与第二帧重绘耗时；
//! - 资源阶段快照：`procstat::print_stage` 在 `test_start` / `after_cold` / `after_warm` 打印，
//!   与 main.rs 的 `pre_dll` / `post_activate`（DLL 加载 + 实例创建）连起来由外部脚本核对
//!   增量私有工作集、共享词库物理内存、句柄/GDI/USER。
//!
//! 输出行：`t44.<name>=ok|FAIL ...`、`t44.mem stage=...`、`t44.summary pass=.. fail=..`、
//! `RESULT=PASS|FAIL`（退出码 0/1；缺参数 2）。

use super::*;
use crate::procstat;
use pp_core::{Candidate, CandidatePage, Config, Source};
use pp_ui::{CandidateBar, CandidateWindow, Renderer, Theme};
use std::time::Instant;
use windows::core::w;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};

const COLD_KEY_VK: u16 = 0x4E; // 'n'
const COLD_BUDGET_US: u64 = 30_000;
const WARM_P50_BUDGET_US: u64 = 500;
const WARM_P99_BUDGET_US: u64 = 3_000;
const FRAME_BUDGET_US: u64 = 16_000;

fn candidate_visible() -> bool {
    unsafe {
        FindWindowW(pp_ui::CANDIDATE_WINDOW_CLASS, w!(""))
            .ok()
            .is_some_and(|h| !h.0.is_null() && IsWindowVisible(h).as_bool())
    }
}

/// 直连按键（与 T23Drive 相同门控）：返回 `(test, eaten, OnTestKeyDown+OnKeyDown 耗时 µs)`。
fn timed_key_down(ks: &ITfKeyEventSink, ctx: &ITfContext, vk: u16) -> (bool, bool, u64) {
    let scan = (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xff) as isize;
    let lp = LPARAM(1isize | (scan << 16));
    let t0 = Instant::now();
    let test = unsafe { ks.OnTestKeyDown(ctx, WPARAM(vk as usize), lp) }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    let eaten = if test {
        unsafe { ks.OnKeyDown(ctx, WPARAM(vk as usize), lp) }
            .map(|b| b.as_bool())
            .unwrap_or(false)
    } else {
        false
    };
    let us = t0.elapsed().as_micros() as u64;
    (test, eaten, us)
}

/// 分段计时版本：返回 `(test, eaten, test_us, key_us)`（`OnTestKeyDown` 与 `OnKeyDown` 分别计时）。
fn timed_key_down_split(ks: &ITfKeyEventSink, ctx: &ITfContext, vk: u16) -> (bool, bool, u64, u64) {
    let scan = (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xff) as isize;
    let lp = LPARAM(1isize | (scan << 16));
    let t0 = Instant::now();
    let test = unsafe { ks.OnTestKeyDown(ctx, WPARAM(vk as usize), lp) }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    let t_test = t0.elapsed().as_micros() as u64;
    let t1 = Instant::now();
    let eaten = if test {
        unsafe { ks.OnKeyDown(ctx, WPARAM(vk as usize), lp) }
            .map(|b| b.as_bool())
            .unwrap_or(false)
    } else {
        false
    };
    let t_key = t1.elapsed().as_micros() as u64;
    (test, eaten, t_test, t_key)
}

/// 直连抬起（不计时；供下一次按键门控/修饰键单按状态正确）。
fn key_up(ks: &ITfKeyEventSink, ctx: &ITfContext, vk: u16) {
    let scan = (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xff) as isize;
    let lp = LPARAM(0xC000_0001u32 as isize | (scan << 16));
    let test = unsafe { ks.OnTestKeyUp(ctx, WPARAM(vk as usize), lp) }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    if test {
        let _ = unsafe { ks.OnKeyUp(ctx, WPARAM(vk as usize), lp) };
    }
}

fn quantile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * pct).div_ceil(100).saturating_sub(1);
    sorted[idx.min(sorted.len() - 1)]
}

#[allow(clippy::type_complexity)]
fn frame_bench() -> (u64, u64, String, (i32, i32), [u64; 4], [u64; 4], u64) {
    let theme = Theme::from_config(&Config::default());
    let make_page = |shift: usize| {
        let items = vec![
            Candidate::new("你好", Source::WubiFull).with_wubi_code("wqiy"),
            Candidate::new("拟好", Source::WubiFull).with_wubi_code("wqiy"),
            Candidate::new("尼好", Source::User).with_wubi_code("wqiy"),
            Candidate::new("你", Source::WubiPrefix).with_wubi_code("wqiy"),
            Candidate::new("泥", Source::WubiPrefix).with_wubi_code("wqiy"),
        ];
        let items = if shift == 0 {
            items
        } else {
            vec![
                Candidate::new("中国", Source::PinyinMixed).with_wubi_code("khlg"),
                Candidate::new("世界", Source::WubiFull).with_wubi_code("anlj"),
                Candidate::new("时间", Source::WubiFull).with_wubi_code("jfuj"),
                Candidate::new("是", Source::PinyinFull),
            ]
        };
        let total = items.len();
        CandidatePage {
            items,
            page: 0,
            page_size: 8,
            total,
            has_prev: false,
            has_next: false,
        }
    };
    let bar1 = CandidateBar::from_page("wqiy", Some(4), &make_page(0), true);
    let bar2 = CandidateBar::from_page("shijie", Some(6), &make_page(1), true);

    // 首帧分解：Renderer::new（D2D/DWrite 工厂/目标）→ build_frame（测量/版面）→ render_frame → 第二帧。
    // 计时只包住纯操作（快照调用不计入耗时）。
    let p0 = procstat::snapshot().private_kb;
    let t0 = Instant::now();
    let mut renderer = Renderer::new_gdi(theme.clone());
    let t_new = t0.elapsed().as_micros() as u64;
    let p1 = procstat::snapshot().private_kb;
    let t1 = Instant::now();
    let frame = pp_ui::build_frame(&bar1, &theme, 96, f32::INFINITY, &mut renderer);
    let t_layout = t1.elapsed().as_micros() as u64;
    let p2 = procstat::snapshot().private_kb;
    let t2 = Instant::now();
    renderer.render_frame(&frame);
    let t_render = t2.elapsed().as_micros() as u64;
    let p3 = procstat::snapshot().private_kb;
    let cold_us = t_new + t_layout + t_render;
    let size = (frame.width, frame.height);
    let backend = renderer.backend().label().to_string();

    // 第二帧：已有工厂/目标/DIB，换内容重排重绘（热态典型路径）。
    let t3 = Instant::now();
    let frame2 = pp_ui::build_frame(&bar2, &theme, 96, f32::INFINITY, &mut renderer);
    let t_layout2 = t3.elapsed().as_micros() as u64;
    let p4 = procstat::snapshot().private_kb;
    let t4 = Instant::now();
    renderer.render_frame(&frame2);
    let t_render2 = t4.elapsed().as_micros() as u64;
    let p5 = procstat::snapshot().private_kb;
    let warm_us = t_layout2 + t_render2;
    (
        cold_us,
        warm_us,
        backend,
        size,
        [t_new, t_layout, t_render, t_layout2],
        [
            p1.saturating_sub(p0),
            p2.saturating_sub(p1),
            p3.saturating_sub(p2),
            p5.saturating_sub(p4),
        ],
        t_render2,
    )
}

#[allow(clippy::type_complexity)]
fn frame_bench_d2d() -> (u64, u64, [u64; 5], [u64; 5]) {
    let theme = Theme::from_config(&Config::default());
    let items = vec![
        Candidate::new("你好", Source::WubiFull).with_wubi_code("wqiy"),
        Candidate::new("拟好", Source::WubiFull).with_wubi_code("wqiy"),
        Candidate::new("尼好", Source::User).with_wubi_code("wqiy"),
        Candidate::new("你", Source::WubiPrefix).with_wubi_code("wqiy"),
    ];
    let page = CandidatePage {
        total: items.len(),
        items,
        page: 0,
        page_size: 8,
        has_prev: false,
        has_next: false,
    };
    let bar1 = CandidateBar::from_page("wqiy", Some(4), &page, true);
    let bar2 = CandidateBar::from_page("wqi", Some(3), &page, true);
    let p0 = procstat::snapshot().private_kb;
    let t0 = Instant::now();
    let mut renderer = Renderer::new(theme.clone());
    let t_new = t0.elapsed().as_micros() as u64;
    let p1 = procstat::snapshot().private_kb;
    let t1 = Instant::now();
    let frame = pp_ui::build_frame(&bar1, &theme, 96, f32::INFINITY, &mut renderer);
    let t_layout = t1.elapsed().as_micros() as u64;
    let p2 = procstat::snapshot().private_kb;
    let t2 = Instant::now();
    renderer.render_frame(&frame);
    let t_render = t2.elapsed().as_micros() as u64;
    let p3 = procstat::snapshot().private_kb;
    let t3 = Instant::now();
    let frame2 = pp_ui::build_frame(&bar2, &theme, 96, f32::INFINITY, &mut renderer);
    let t_layout2 = t3.elapsed().as_micros() as u64;
    let p4 = procstat::snapshot().private_kb;
    let t4 = Instant::now();
    renderer.render_frame(&frame2);
    let t_render2 = t4.elapsed().as_micros() as u64;
    let p5 = procstat::snapshot().private_kb;
    (
        t_new + t_layout + t_render,
        t_layout2 + t_render2,
        [t_new, t_layout, t_render, t_layout2, t_render2],
        [
            p1.saturating_sub(p0),
            p2.saturating_sub(p1),
            p3.saturating_sub(p2),
            p4.saturating_sub(p3),
            p5.saturating_sub(p4),
        ],
    )
}

/// 候选窗热更新微基准（不经 TSF）：返回 `(hidden_p50, hidden_p99, visible_p50, visible_p99)`，
/// 分别对应「重排+绘制但隐藏(不提交)」与「可见时重排+绘制+UpdateLayeredWindow」的每次按键耗时。
fn ui_update_bench() -> (u64, u64, u64, u64) {
    let theme = Theme::from_config(&Config::default());
    let mk = |text: &str, cand: &[(&str, Source)]| {
        let items: Vec<Candidate> = cand
            .iter()
            .enumerate()
            .map(|(i, &(t, src))| {
                if i % 2 == 0 {
                    Candidate::new(t, src).with_wubi_code("wqiy")
                } else {
                    Candidate::new(t, src)
                }
            })
            .collect();
        let total = items.len();
        let page = CandidatePage {
            items,
            page: 0,
            page_size: 8,
            total,
            has_prev: false,
            has_next: false,
        };
        CandidateBar::from_page(text, Some(text.chars().count()), &page, true)
    };
    let bars = [
        mk(
            "wqiy",
            &[
                ("你好", Source::WubiFull),
                ("拟好", Source::WubiFull),
                ("尼好", Source::User),
                ("你", Source::WubiPrefix),
                ("泥", Source::WubiPrefix),
            ],
        ),
        mk(
            "wqi",
            &[
                ("你", Source::WubiPrefix),
                ("妮", Source::WubiPrefix),
                ("拟", Source::WubiPrefix),
                ("逆", Source::WubiPrefix),
            ],
        ),
        mk(
            "nihao",
            &[
                ("你好", Source::PinyinFull),
                ("你", Source::PinyinFull),
                ("拟好", Source::PinyinMixed),
            ],
        ),
    ];
    const N: usize = 300;
    let mut hidden = Vec::with_capacity(N);
    let mut win = CandidateWindow::new(theme.clone()).expect("候选窗");
    let _ = win.set_dpi(96);
    // 先渲染一帧（隐藏态），保证后续都是热路径（已有尺寸/字体/画刷缓存）。
    let _ = win.set_model(&bars[1]);
    for i in 0..N {
        let t = Instant::now();
        let _ = win.set_model(&bars[i % bars.len()]);
        hidden.push(t.elapsed().as_micros() as u64);
    }
    win.show_at(100, 100).expect("show");
    let mut visible = Vec::with_capacity(N);
    for i in 0..N {
        let t = Instant::now();
        let _ = win.set_model(&bars[(i + 1) % bars.len()]);
        win.show_at(100 + (i % 2) as i32, 100).expect("show_at");
        visible.push(t.elapsed().as_micros() as u64);
    }
    hidden.sort_unstable();
    visible.sort_unstable();
    let q = |v: &[u64], pct: usize| {
        v[(v.len() * pct)
            .div_ceil(100)
            .saturating_sub(1)
            .min(v.len() - 1)]
    };
    (
        q(&hidden, 50),
        q(&hidden, 99),
        q(&visible, 50),
        q(&visible, 99),
    )
}

pub(crate) fn run_t44(h: &T22Host<'_>) -> i32 {
    let T22Host {
        tm,
        tid: _,
        top: _,
        dm1,
        ctx1,
        store1,
        tip: _,
        ks,
    } = *h;
    let pppy = match std::env::var_os("PP_PPY_PATH") {
        Some(p) if !p.is_empty() => std::path::PathBuf::from(p),
        _ => {
            println!("ERROR: --test t44 需要 PP_PPY_PATH（pppy 词典路径）");
            return 2;
        }
    };
    if !pppy.is_file() {
        println!("ERROR: PP_PPY_PATH 不是文件: {}", pppy.display());
        return 2;
    }
    let cfg = std::env::var_os("PP_CONFIG_PATH").unwrap_or_default();
    println!(
        "t44.info pppy=\"{}\" cfg=\"{}\" arch={}",
        pppy.display(),
        std::path::PathBuf::from(&cfg).display(),
        if cfg!(target_pointer_width = "64") {
            "x64"
        } else {
            "x86"
        }
    );

    let mut pass = 0usize;
    let mut fail = 0usize;
    macro_rules! check {
        ($name:expr, $cond:expr, $($arg:tt)*) => {{
            let ok = $cond;
            if ok { pass += 1; } else { fail += 1; }
            println!("t44.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }

    // ---- 焦点（不抢前台；T4.5 起同口径：避免宿主第三方输入法 TIP 被加载进基准进程）----
    pump_for(150);
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(140);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(170);
    let anchor = RECT {
        left: 400,
        top: 300,
        right: 418,
        bottom: 318,
    };
    store1.borrow_mut().text_ext = Some(anchor);

    // ---- 确保中文态（OPENCLOSE=1）；若被系统默认置英文则单击左 Ctrl 切回（不计时）----
    let mgr: ITfCompartmentMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: QI ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    let mut d = T23Drive::new(ks, ctx1);
    if comp_get(&mgr, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) != Some(1) {
        let _ = d.tap(VK_LCONTROL.0);
        pump_for(120);
    }
    let oc_init = comp_get(&mgr, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE);
    println!("t44.mode openclose={oc_init:?}");

    procstat::print_stage("test_start");

    // ---- 冷态首键：n（触发拼音词典懒加载 mmap + 校验 + 候选输出 + 候选窗首显）----
    let before_cold = procstat::snapshot();
    let (test_c, eaten_c, cold_us) = timed_key_down(ks, ctx1, COLD_KEY_VK);
    key_up(ks, ctx1, COLD_KEY_VK);
    pump_for(90);
    let cold_vis = candidate_visible();
    let after_cold = procstat::snapshot();
    let shared_delta_kb = after_cold
        .shared_ws_kb
        .saturating_sub(before_cold.shared_ws_kb);
    check!(
        "cold_first_key",
        cold_us <= COLD_BUDGET_US && eaten_c && cold_vis,
        "key=n test={test_c} eaten={eaten_c} us={cold_us} budget={COLD_BUDGET_US} visible={cold_vis} shared_ws_delta_kb={shared_delta_kb}"
    );
    println!(
        "t44.cold key=n us={cold_us} eaten={eaten_c} visible={cold_vis} shared_ws_delta_kb={shared_delta_kb}"
    );
    procstat::print_stage("after_cold");

    // 取消冷首键组合，回到空闲。
    let _ = d.press(VK_ESCAPE.0);
    pump_for(50);

    // ---- 热态按键：确定性键序列（约 2400 键）----
    let token_specs = [
        "wqiy ",
        "vbg ",
        "sg ",
        "fghy ",
        "ww ",
        "q ",
        "r ",
        "e ",
        "y ",
        "u ",
        "i ",
        "o ",
        "p ",
        "a ",
        "b ",
        "v ",
        "nihao ",
        "xian ",
        "shijie ",
        "zhongguo ",
        "women ",
        "ni'hao ",
        "zgrm ",
        "wqiy1",
        "vbg2",
        "sg-",
        "fghy=",
        "wqiy\\e",
        "wq\\b\\b",
        "nihao\\e",
        "zhongguo1",
        "wqiy,",
        "women.",
        "xian\\b\\b ",
        "shijie3",
        "wqiy\\t",
        "nihao\\e",
    ];
    let mut seq: Vec<u16> = Vec::new();
    let parsed: Vec<Vec<u16>> = token_specs
        .iter()
        .map(|s| parse_keys(s).unwrap_or_default())
        .collect();
    let mut ti = 0usize;
    const WARM_TARGET_KEYS: usize = 2400;
    while seq.len() < WARM_TARGET_KEYS {
        if let Some(tok) = parsed.get(ti % parsed.len()) {
            seq.extend_from_slice(tok);
        }
        ti += 1;
    }
    seq.truncate(WARM_TARGET_KEYS);

    let mut durs: Vec<u64> = Vec::with_capacity(seq.len());
    let mut test_durs: Vec<u64> = Vec::with_capacity(seq.len());
    let mut key_durs: Vec<u64> = Vec::with_capacity(seq.len());
    let mut by_space: Vec<u64> = Vec::new();
    let mut by_letter: Vec<u64> = Vec::new();
    let mut by_other: Vec<u64> = Vec::new();
    let mut mismatches = 0usize;
    let mut eaten_n = 0usize;
    let mut test_n = 0usize;
    let mut slow: Vec<(u64, usize, u16)> = Vec::new();
    for (idx, &vk) in seq.iter().enumerate() {
        let (t, e, t_test, t_key) = timed_key_down_split(ks, ctx1, vk);
        let us = t_test + t_key;
        if t {
            test_n += 1;
            if e {
                eaten_n += 1;
            } else {
                mismatches += 1;
            }
        }
        key_up(ks, ctx1, vk);
        durs.push(us);
        test_durs.push(t_test);
        key_durs.push(t_key);
        if vk == 0x20 {
            by_space.push(us);
        } else if (0x41..=0x5A).contains(&vk) {
            by_letter.push(us);
        } else {
            by_other.push(us);
        }
        if us >= 5_000 {
            slow.push((us, idx, vk));
        }
        unsafe { pump_messages() };
    }
    slow.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
    for (us, idx, vk) in slow.iter().take(10) {
        println!("t44.slow idx={idx} vk=0x{vk:02x} us={us}");
    }
    println!(
        "t44.warm_hist slow5ms={} slow10ms={} slow20ms={}",
        slow.len(),
        slow.iter().filter(|x| x.0 >= 10_000).count(),
        slow.iter().filter(|x| x.0 >= 20_000).count()
    );
    // 收尾：取消可能残留的组合。
    let (_, _, _) = timed_key_down(ks, ctx1, VK_ESCAPE.0);
    key_up(ks, ctx1, VK_ESCAPE.0);
    pump_for(60);

    let n = durs.len();
    let mut sorted = durs.clone();
    sorted.sort_unstable();
    let p50 = quantile(&sorted, 50);
    let p99 = quantile(&sorted, 99);
    let max_us = *sorted.last().unwrap_or(&0);
    let sum: u64 = durs.iter().sum();
    let mean = if n > 0 { sum as f64 / n as f64 } else { 0.0 };
    println!(
        "t44.warm keys={n} tested={test_n} eaten={eaten_n} mismatches={mismatches} p50_us={p50} p99_us={p99} max_us={max_us} mean_us={mean:.1}"
    );
    test_durs.sort_unstable();
    key_durs.sort_unstable();
    println!(
        "t44.warm_split test_p50_us={} test_p99_us={} test_max_us={} key_p50_us={} key_p99_us={} key_max_us={}",
        quantile(&test_durs, 50),
        quantile(&test_durs, 99),
        test_durs.last().copied().unwrap_or(0),
        quantile(&key_durs, 50),
        quantile(&key_durs, 99),
        key_durs.last().copied().unwrap_or(0)
    );
    for (name, mut v) in [
        ("space", by_space),
        ("letter", by_letter),
        ("other", by_other),
    ] {
        let cnt = v.len();
        v.sort_unstable();
        println!(
            "t44.warm_cat {name} n={cnt} p50_us={} p90_us={} p99_us={} max_us={} mean_us={:.1}",
            quantile(&v, 50),
            quantile(&v, 90),
            quantile(&v, 99),
            v.last().copied().unwrap_or(0),
            if cnt > 0 {
                v.iter().sum::<u64>() as f64 / cnt as f64
            } else {
                0.0
            }
        );
    }
    check!(
        "warm_p50",
        p50 <= WARM_P50_BUDGET_US,
        "p50_us={p50} budget={WARM_P50_BUDGET_US}"
    );
    check!(
        "warm_p99",
        p99 <= WARM_P99_BUDGET_US,
        "p99_us={p99} budget={WARM_P99_BUDGET_US}"
    );
    check!(
        "warm_mismatches",
        mismatches == 0 && test_n > 0,
        "mismatches={mismatches} tested={test_n} keys={n}"
    );
    procstat::print_stage("after_warm");

    // ---- 候选窗首帧绘制（独立 Renderer，与 TSF 状态无关）----
    let (frame_cold_us, frame_warm_us, backend, size, ft, fp, t_render2) = frame_bench();
    println!(
        "t44.frame cold_us={frame_cold_us} warm_us={frame_warm_us} backend={backend} size={}x{} new_us={} layout_us={} render_us={} layout2_us={} render2_us={t_render2} new_priv_kb={} layout_priv_kb={} render_priv_kb={} layout2_priv_kb={}",
        size.0,
        size.1,
        ft[0],
        ft[1],
        ft[2],
        ft[3],
        fp[0],
        fp[1],
        fp[2],
        fp[3]
    );
    let (ui_hid_p50, ui_hid_p99, ui_vis_p50, ui_vis_p99) = ui_update_bench();
    println!(
        "t44.ui_update hidden_p50_us={ui_hid_p50} hidden_p99_us={ui_hid_p99} visible_p50_us={ui_vis_p50} visible_p99_us={ui_vis_p99}"
    );
    let (g_cold, g_warm, gt, gp) = frame_bench_d2d();
    println!(
        "t44.frame_d2d cold_us={g_cold} warm_us={g_warm} new_us={} layout_us={} render_us={} layout2_us={} render2_us={} new_priv_kb={} layout_priv_kb={} render_priv_kb={} layout2_priv_kb={} render2_priv_kb={}",
        gt[0], gt[1], gt[2], gt[3], gt[4], gp[0], gp[1], gp[2], gp[3], gp[4]
    );
    check!(
        "frame_first",
        frame_cold_us <= FRAME_BUDGET_US && backend == "gdi",
        "cold_us={frame_cold_us} budget={FRAME_BUDGET_US} backend={backend}"
    );

    procstat::print_stage("final");

    let summary_ok = fail == 0;
    println!("t44.summary pass={pass} fail={fail}");
    println!("RESULT={}", if summary_ok { "PASS" } else { "FAIL" });
    if summary_ok {
        0
    } else {
        1
    }
}
