//! T4.5 长稳 soak（`--test t45`，store + direct，需 TSF 已注册）：
//! - 预热后按确定性 LCG 随机键入混合键序列（五笔/混输/数字选词/翻页/退格/取消/标点），
//!   周期性切换焦点（`SetFocus(None)` ↔ `dm1`）并清空测试宿主文本以隔离宿主自身增长；
//! - 定时采样 `procstat::snapshot()`（WS/Private/PSS/PrivWS/SharedWS/Handles/GDI/USER），
//!   可选写 CSV 曲线（`PP_T45_CURVE`）；打印汇总并校验无 Test/Exec 不一致、句柄/GDI/USER
//!   无持续增长、私有内存无持续增长（长时 soak 额外检查线性斜率）；
//! - 时长由 `PP_T45_SOAK_SECS` 指定（默认 8 秒，供快速回归；8h 长稳传 28800），
//!   采样间隔 `PP_T45_SAMPLE_MS`（默认 1000）。
//!
//! 输出行：`t45.sample ...`、`t45.soak_summary ...`、`t45.<check>=ok|FAIL ...`、
//! `t45.summary pass=.. fail=..`、`RESULT=PASS|FAIL`（退出码 0/1/2）。

use super::*;
use crate::procstat;
use std::io::Write;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};

fn direct_down(ks: &ITfKeyEventSink, ctx: &ITfContext, vk: u16) -> (bool, bool) {
    let scan = (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xff) as isize;
    let lp = LPARAM(1isize | (scan << 16));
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
    (test, eaten)
}

fn direct_up(ks: &ITfKeyEventSink, ctx: &ITfContext, vk: u16) {
    let scan = (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xff) as isize;
    let lp = LPARAM(0xC000_0001u32 as isize | (scan << 16));
    let test = unsafe { ks.OnTestKeyUp(ctx, WPARAM(vk as usize), lp) }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    if test {
        let _ = unsafe { ks.OnKeyUp(ctx, WPARAM(vk as usize), lp) };
    }
}

fn candidate_visible() -> bool {
    unsafe {
        FindWindowW(pp_ui::CANDIDATE_WINDOW_CLASS, w!(""))
            .ok()
            .is_some_and(|h| !h.0.is_null() && IsWindowVisible(h).as_bool())
    }
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() as usize) % n.max(1)
    }
}

/// 线性回归斜率（KB / 小时）。
fn slope_kb_per_hour(samples: &[(f64, f64)]) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let n = samples.len() as f64;
    let sx: f64 = samples.iter().map(|s| s.0).sum();
    let sy: f64 = samples.iter().map(|s| s.1).sum();
    let sxx: f64 = samples.iter().map(|s| s.0 * s.0).sum();
    let sxy: f64 = samples.iter().map(|s| s.0 * s.1).sum();
    let denom = n * sxx - sx * sx;
    if denom.abs() < f64::EPSILON {
        return 0.0;
    }
    let slope_per_s = (n * sxy - sx * sy) / denom;
    slope_per_s * 3600.0
}

pub(crate) fn run_t45(h: &T22Host<'_>) -> i32 {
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
    let soak_secs: u64 = std::env::var("PP_T45_SOAK_SECS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(8)
        .max(1);
    let sample_ms: u64 = std::env::var("PP_T45_SAMPLE_MS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(1000)
        .max(100);
    let curve = std::env::var_os("PP_T45_CURVE").map(std::path::PathBuf::from);
    let throttle_ms: u64 = std::env::var("PP_T45_THROTTLE_MS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
        .min(5000);
    println!(
        "t45.info soak_secs={soak_secs} sample_ms={sample_ms} throttle_ms={throttle_ms} curve={:?} arch={}",
        curve.as_ref().map(|p| p.display().to_string()),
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
            println!("t45.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }

    // ---- 焦点与中文态（同 t44）----
    // T4.5：不抢前台。直连通道不依赖前台；若把测试窗带到前台，系统当前第三方输入法的 TIP
    // 可能被加载进本进程，额外引入数百句柄/数十 MB 共享内存与每键延迟噪声。
    pump_for(150);
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(140);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(170);
    store1.borrow_mut().text_ext = Some(RECT {
        left: 400,
        top: 300,
        right: 418,
        bottom: 318,
    });
    let mgr: ITfCompartmentMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: QI ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    if comp_get(&mgr, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) != Some(1) {
        let _ = direct_down(ks, ctx1, VK_LCONTROL.0);
        direct_up(ks, ctx1, VK_LCONTROL.0);
        pump_for(120);
    }
    println!(
        "t45.mode openclose={:?}",
        comp_get(&mgr, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
    );

    // 键序列池（parse_keys 规格；含五笔/混输/数字/翻页/退格/取消/标点）。
    let token_specs = [
        "wqiy ",
        "vbg ",
        "sg ",
        "fghy ",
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
    let parsed: Vec<Vec<u16>> = token_specs
        .iter()
        .filter_map(|s| parse_keys(s).ok())
        .filter(|v| !v.is_empty())
        .collect();
    let esc = [VK_ESCAPE.0];

    // ---- 预热：让 DLL/拼音词典/候选窗/用户词库/字体缓存进入稳态 ----
    let mut keys: u64 = 0;
    let mut mismatches: u64 = 0;
    let mut eaten_n: u64 = 0;
    let mut test_n: u64 = 0;
    for spec in [
        "wqiy ",
        "nihao ",
        "vbg ",
        "wqiy1",
        "sg-",
        "zhongguo1",
        "wqiy\\e",
    ] {
        if let Ok(seq) = parse_keys(spec) {
            for &vk in &seq {
                let (t, e) = direct_down(ks, ctx1, vk);
                if t {
                    test_n += 1;
                    if e {
                        eaten_n += 1;
                    } else {
                        mismatches += 1;
                    }
                }
                direct_up(ks, ctx1, vk);
                keys += 1;
                unsafe { pump_messages() };
            }
        }
    }
    for &vk in &esc {
        let _ = direct_down(ks, ctx1, vk);
        direct_up(ks, ctx1, vk);
        unsafe { pump_messages() };
    }
    pump_for(60);
    {
        let mut s = store1.borrow_mut();
        s.text.clear();
        s.sel_start = 0;
        s.sel_end = 0;
    }
    let _vis_warm = candidate_visible();

    // ---- 采样文件 ----
    let mut curve_file = curve.as_ref().and_then(|p| {
        std::fs::File::create(p).ok().map(|f| {
            let mut w = std::io::BufWriter::new(f);
            let _ = writeln!(
                w,
                "elapsed_s,keys,ws_kb,private_kb,pss_kb,priv_ws_kb,shared_ws_kb,handles,gdi,user"
            );
            let _ = w.flush();
            w
        })
    });

    let base = procstat::snapshot();
    let mut samples: Vec<procstat::ProcStat> = Vec::new();
    let mut slope_pts: Vec<(f64, f64)> = Vec::new();
    let started = Instant::now();
    let mut next_sample = Instant::now();
    let mut idx: u64 = 0;
    let mut rng = Lcg(0x9E37_79B9_7F4A_7C15);
    let mut focus_switches: u64 = 0;
    let mut ui_shows_seen = 0u64;
    let mut last_ui_check = Instant::now();

    println!("t45.sample idx=0 elapsed_s=0 keys={keys} {}", base.fields());
    samples.push(base);

    while started.elapsed() < Duration::from_secs(soak_secs) {
        let tk = rng.pick(parsed.len());
        for &vk in &parsed[tk] {
            let (t, e) = direct_down(ks, ctx1, vk);
            if t {
                test_n += 1;
                if e {
                    eaten_n += 1;
                } else {
                    mismatches += 1;
                }
            }
            direct_up(ks, ctx1, vk);
            keys += 1;
            unsafe { pump_messages() };
        }
        // 随机周期性插入取消/焦点切换（含保存/合并/UI 隐藏与重建路径）。
        if rng.next().is_multiple_of(9) {
            for &vk in &esc {
                let _ = direct_down(ks, ctx1, vk);
                direct_up(ks, ctx1, vk);
            }
            unsafe { pump_messages() };
            if rng.next().is_multiple_of(3) {
                unsafe { tm.SetFocus(None) }.ok();
                for _ in 0..3 {
                    unsafe { pump_messages() };
                    std::thread::sleep(Duration::from_millis(2));
                }
                unsafe { tm.SetFocus(dm1) }.ok();
                for _ in 0..5 {
                    unsafe { pump_messages() };
                    std::thread::sleep(Duration::from_millis(2));
                }
                focus_switches += 1;
                // 清空测试宿主文本（避免 8h 宿主自身文本增长干扰私有内存曲线）。
                let mut s = store1.borrow_mut();
                s.text.clear();
                s.sel_start = 0;
                s.sel_end = 0;
            }
        }
        if throttle_ms > 0 {
            std::thread::sleep(Duration::from_millis(throttle_ms));
        }
        if last_ui_check.elapsed() >= Duration::from_millis(500) {
            if candidate_visible() {
                ui_shows_seen += 1;
            }
            last_ui_check = Instant::now();
        }
        let elapsed = started.elapsed();
        if Instant::now() >= next_sample || elapsed >= Duration::from_secs(soak_secs) {
            let snap = procstat::snapshot();
            let secs = elapsed.as_secs_f64();
            if let Some(w) = curve_file.as_mut() {
                let _ = writeln!(
                    w,
                    "{:.1},{keys},{},{},{},{},{},{},{},{}",
                    secs,
                    snap.ws_kb,
                    snap.private_kb,
                    snap.pss_kb,
                    snap.priv_ws_kb,
                    snap.shared_ws_kb,
                    snap.handles,
                    snap.gdi,
                    snap.user
                );
                let _ = w.flush();
            }
            println!(
                "t45.sample idx={} elapsed_s={:.1} keys={keys} {}",
                samples.len(),
                secs,
                snap.fields()
            );
            slope_pts.push((secs, snap.private_kb as f64));
            samples.push(snap);
            idx += 1;
            next_sample = Instant::now() + Duration::from_millis(sample_ms);
            // 防止极短时长内重复采样过密。
            if idx > 100_000 {
                break;
            }
        }
    }
    // 结束收尾：取消可能残留组合并泵消息。
    for &vk in &esc {
        let _ = direct_down(ks, ctx1, vk);
        direct_up(ks, ctx1, vk);
    }
    pump_for(80);
    let last = procstat::snapshot();
    if let Some(w) = curve_file.as_mut() {
        let _ = w.flush();
    }

    let elapsed_s = started.elapsed().as_secs_f64();
    let min_of = |f: fn(&procstat::ProcStat) -> u64| samples.iter().map(f).min().unwrap_or(0);
    let max_of = |f: fn(&procstat::ProcStat) -> u64| samples.iter().map(f).max().unwrap_or(0);
    let h_min = min_of(|s| u64::from(s.handles));
    let h_max = max_of(|s| u64::from(s.handles));
    let g_min = min_of(|s| u64::from(s.gdi));
    let g_max = max_of(|s| u64::from(s.gdi));
    let u_min = min_of(|s| u64::from(s.user));
    let u_max = max_of(|s| u64::from(s.user));
    let priv_max = max_of(|s| s.private_kb);
    let priv_first = samples.first().map_or(0, |s| s.private_kb);
    let priv_last = samples.last().map_or(0, |s| s.private_kb);
    // T4.5：私有内存上偏判定用 p95 而非原始 max——短命落盘线程在 flush 时读取 4.2MB 快照/构建
    // ppwb（进程内线程）会让 10s 采样偶发抓到 1–2 个 +3–6MB 的瞬时尖峰，回到平台后并非泄漏。
    // 原始 max 仍打印在 summary 供人工判断；判定看首末增长（≤4096KB）、p95 上偏（≤6144KB）与尾部斜率。
    let priv_p95 = {
        let mut v: Vec<u64> = samples.iter().map(|s| s.private_kb).collect();
        v.sort_unstable();
        v.get(((v.len().saturating_sub(1)) * 95) / 100)
            .copied()
            .unwrap_or(0)
    };
    let pss_first = samples.first().map_or(0, |s| s.pss_kb);
    let pss_last = samples.last().map_or(0, |s| s.pss_kb);
    // 斜率取去除起始稳态瞬态后的尾部样本（跳过前 3 个点；绝对增长仍按首末全量约束），
    // 避免懒加载/字体缓存一次性分配被误判为持续增长。
    let skip = if samples.len() > 6 {
        3.min(samples.len() / 4)
    } else {
        0
    };
    let tail_from = skip.min(slope_pts.len().saturating_sub(1));
    let slope = slope_kb_per_hour(&slope_pts[tail_from..]);
    let priv_growth = priv_last as i64 - priv_first as i64;
    let priv_span = priv_max.saturating_sub(priv_first);
    let priv_span_p95 = priv_p95.saturating_sub(priv_first);
    let slope_limit = if soak_secs >= 3600 {
        256.0
    } else {
        f64::INFINITY
    };

    println!(
        "t45.soak_summary secs={elapsed_s:.1} keys={keys} tested={test_n} eaten={eaten_n} mismatches={mismatches} focus_switches={focus_switches} ui_visible_samples={ui_shows_seen} samples={} handles={h_min}..{h_max} gdi={g_min}..{g_max} user={u_min}..{u_max} private_kb={priv_first}->{priv_last} growth_kb={priv_growth} max_span_kb={priv_span} p95_span_kb={priv_span_p95} pss_kb={pss_first}->{pss_last} final_private_kb={} final_handles={} final_gdi={} slope_kb_per_h={slope:.1}",
        samples.len(),
        last.private_kb,
        last.handles,
        last.gdi
    );
    check!(
        "soak_ran",
        keys >= soak_secs * 2 && samples.len() >= 2,
        "keys={keys} secs={elapsed_s:.1} samples={}",
        samples.len()
    );
    check!(
        "soak_no_mismatch",
        mismatches == 0 && test_n > 0,
        "mismatches={mismatches} tested={test_n} eaten={eaten_n} keys={keys}"
    );
    check!(
        "soak_handles_stable",
        h_max.saturating_sub(h_min) <= 32 && u64::from(last.handles) <= h_max,
        "handles={h_min}..{h_max} final={}",
        last.handles
    );
    check!(
        "soak_gdi_stable",
        g_max.saturating_sub(g_min) <= 16,
        "gdi={g_min}..{g_max} final={}",
        last.gdi
    );
    check!(
        "soak_user_stable",
        u_max.saturating_sub(u_min) <= 16,
        "user={u_min}..{u_max} final={}",
        last.user
    );
    check!(
        "soak_private_stable",
        priv_growth <= 4096 && priv_span_p95 <= 6144 && slope <= slope_limit,
        "private_kb={priv_first}->{priv_last} growth={priv_growth} p95_span={priv_span_p95} max_span={priv_span} slope_kb_per_h={slope:.1} slope_limit={slope_limit:.1}"
    );

    let summary_ok = fail == 0;
    println!("t45.summary pass={pass} fail={fail}");
    println!("RESULT={}", if summary_ok { "PASS" } else { "FAIL" });
    if summary_ok {
        0
    } else {
        1
    }
}
