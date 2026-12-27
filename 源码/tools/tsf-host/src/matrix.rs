//! T2.9 TSF e2e 矩阵（`--matrix --host edit|richedit|webview2 [--only <case>]`）。
//!
//! 每个宿主进程内顺序执行 20+ 场景（空格/数字/翻页/标点/回车/Esc/退格/Shift 全半/失焦/
//! 组合中切输入法/密码框/只读/混输/`'`/Z/鼠标点选 等），每例前重置文本/焦点/输入模式：
//! - `edit` / `richedit`：真实 Win32 控件（EDIT / RICHEDIT50W）+ 辅助控件（焦点切换 / ES_PASSWORD /
//!   只读），走 `SendInput`；线程 compartment 复位中英/全半/标点。
//! - `webview2`：Chromium/Edge 页面（`#pp` textarea + `#pw` password + `#ro` readonly + `#alt`）。
//!
//! 输出：`CASE <host>/<name> status=PASS|FAIL text="..." expect="..."`、
//! `MATRIX summary host=.. total=.. pass=.. fail=..`、`RESULT=PASS|FAIL`。
//! 前台被抢占导致按键未发出时（`fg_skips` 增加）该例自动重试一次；仍失败记 FAIL。

use super::*;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_ThreadMgr, ITfCompartmentMgr, ITfThreadMgr,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, FindWindowW, GetClientRect, GetForegroundWindow, SendMessageW,
    SetWindowTextW, WINDOW_STYLE, WM_LBUTTONUP, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE,
};

const ES_PASSWORD: u32 = 0x0020;
const ES_READONLY: u32 = 0x0800;
const EM_SETPASSWORDCHAR: u32 = 0x00CC;
const EM_SETREADONLY: u32 = 0x00CF;

/// 每键间隔（SendInput 到 TSF 路由处理需要一点时间；矩阵内场景多，取 55ms 平衡稳定性与时长）。
const KEY_STEP_MS: u64 = 55;
const HOST_EDIT: u8 = 1;
const HOST_RICH: u8 = 2;
const HOST_WV: u8 = 4;
const HOST_ALL: u8 = HOST_EDIT | HOST_RICH | HOST_WV;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    Main,
    Alt,
    Pw,
    Ro,
}

impl Target {
    fn idx(self) -> usize {
        match self {
            Target::Main => 0,
            Target::Alt => 1,
            Target::Pw => 2,
            Target::Ro => 3,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Target::Main => "pp",
            Target::Alt => "alt",
            Target::Pw => "pw",
            Target::Ro => "ro",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Act {
    Key(u16),
    /// 修饰键按住 + 普通键单击 + 修饰键抬起（Shift+Space 切全半角）。
    Chord(u16, u16),
    Focus(Target),
    /// 在候选窗客户区坐标 (x, y) 点选（WM_LBUTTONUP）。
    ClickCand(i32, i32),
    /// 组合中切输入法（edit/richedit：反激活再激活本 TIP profile；webview2：DOM 焦点切走再切回）。
    SwitchProfile,
}

pub(crate) struct Case {
    pub name: &'static str,
    pub target: Target,
    hosts: u8,
    actions: Vec<Act>,
    pub expect: &'static str,
}

fn keys(spec: &str) -> Vec<Act> {
    parse_keys(spec)
        .unwrap_or_else(|e| panic!("case keys 解析失败: {spec:?}: {e}"))
        .into_iter()
        .map(Act::Key)
        .collect()
}

fn case(
    name: &'static str,
    target: Target,
    hosts: u8,
    actions: Vec<Act>,
    expect: &'static str,
) -> Case {
    Case {
        name,
        target,
        hosts,
        actions,
        expect,
    }
}

/// 矩阵用例表（每个宿主至少 20 例）。VK 数值直接对应 Win32（字母=0x41..、空格=0x20、,=0xBC、
/// .=0xBE、;=0xBA、'=0xDE、-=0xBD、==0xBB、[=0xDB、Enter=0x0D、Esc=0x1B、Backspace=0x08、
/// LCtrl=0xA2、LShift=0xA0）。`parse_keys` 解析 a-z/0-9/空格/标点与转义（\n \e \b \c）。
// 用例表按场景顺序逐条 push，保持可读性（clippy 的 vec_init_then_push 不适用于此长表）。
#[allow(clippy::vec_init_then_push)]
fn cases() -> Vec<Case> {
    let mut v = Vec::new();
    // ---- 五笔基础（空格/数字/翻页/标点/回车/Esc/退格/数字后句点） ----
    v.push(case(
        "wubi-full",
        Target::Main,
        HOST_ALL,
        keys("wqiy "),
        "你",
    ));
    v.push(case(
        "wubi-two-words",
        Target::Main,
        HOST_ALL,
        keys("wqiy vbg "),
        "你好",
    ));
    v.push(case(
        "jian2-code",
        Target::Main,
        HOST_ALL,
        keys("wq "),
        "你",
    ));
    v.push(case(
        "digit-select",
        Target::Main,
        HOST_ALL,
        keys("wq2"),
        "您",
    ));
    v.push(case(
        "page-next",
        Target::Main,
        HOST_ALL,
        keys("wq= "),
        "仰",
    ));
    v.push(case(
        "page-prev",
        Target::Main,
        HOST_ALL,
        keys("wq=- "),
        "你",
    ));
    v.push(case(
        "digit-then-dot",
        Target::Main,
        HOST_ALL,
        keys("5."),
        "5.",
    ));
    v.push(case(
        "punct-auto-commit",
        Target::Main,
        HOST_ALL,
        keys("wqiy,"),
        "你，",
    ));
    v.push(case(
        "punct-auto-pair",
        Target::Main,
        HOST_ALL,
        keys("wqiy[5"),
        "你【5】",
    ));
    v.push(case(
        "enter-cancel",
        Target::Main,
        HOST_ALL,
        keys("wqiy\\n"),
        "",
    ));
    v.push(case(
        "esc-cancel",
        Target::Main,
        HOST_ALL,
        keys("wqiy\\e"),
        "",
    ));
    v.push(case(
        "backspace-edit",
        Target::Main,
        HOST_ALL,
        keys("wqiy\\b "),
        "你",
    ));
    v.push(case(
        "single-bs-cancel",
        Target::Main,
        HOST_ALL,
        keys("n\\b"),
        "",
    ));
    // ---- 修饰键 / Shift 全半角 ----
    // Ctrl 单按切英文后 wqiy 直通；末尾再单按一次 Ctrl 切回中文（不产生字符），避免影响后续用例。
    v.push(case(
        "ctrl-tap-english",
        Target::Main,
        HOST_ALL,
        keys("wqiy \\cwqiy \\c"),
        "你wqiy ",
    ));
    // Shift+Space 切全角：空闲空格输出 U+3000；再切回半角后 wqiy+空格 正常上屏「你」。
    v.push(case(
        "shift-space-fullwidth",
        Target::Main,
        HOST_ALL,
        vec![
            Act::Chord(0xA0, 0x20),
            Act::Key(0x20),
            Act::Chord(0xA0, 0x20),
            Act::Key(0x57),
            Act::Key(0x51),
            Act::Key(0x49),
            Act::Key(0x59),
            Act::Key(0x20),
        ],
        "\u{3000}你",
    ));
    // ---- 失焦 / 组合中切输入法 ----
    // EDIT/RichEdit：失焦时 TIP 用同步编辑会话把首选写入旧上下文（不丢字）。
    let mut lost = keys("wqiy");
    lost.push(Act::Focus(Target::Alt));
    v.push(case(
        "lost-focus-commits-first",
        Target::Main,
        HOST_EDIT | HOST_RICH,
        lost,
        "你",
    ));
    // WebView2：Chromium 在 blur 时先把组合原码落入 textarea；TIP 的 OnCompositionTerminated(ecWrite)
    // 写回首选返回成功但渲染器不采用（宿主限制，锁定实际行为防回归）。
    let mut lost_wv = keys("wqiy");
    lost_wv.push(Act::Focus(Target::Alt));
    v.push(case(
        "lost-focus-webview2-keeps-raw",
        Target::Main,
        HOST_WV,
        lost_wv,
        "wqiy",
    ));
    // EDIT/RichEdit：组合中反激活/重激活本 TIP profile（真实切换输入法）→ Deactivate 提交首选「你」。
    let mut sw = keys("wqiy");
    sw.push(Act::SwitchProfile);
    v.push(case(
        "switch-ime-composing",
        Target::Main,
        HOST_EDIT | HOST_RICH,
        sw,
        "你",
    ));
    // ---- 混输 / ' 分隔与回退 / Z 通配 ----
    v.push(case(
        "mixed-full-pinyin",
        Target::Main,
        HOST_ALL,
        keys("nihao "),
        "你好",
    ));
    v.push(case(
        "mixed-apostrophe-split",
        Target::Main,
        HOST_ALL,
        keys("xi'an "),
        "西安",
    ));
    // wq 后 ' 不是合法音节分隔（末段 wq 非完整音节）→ 回退第三候选「低」。
    v.push(case(
        "apostrophe-fallback-third",
        Target::Main,
        HOST_ALL,
        keys("wq'"),
        "低",
    ));
    v.push(case(
        "z-wildcard-first",
        Target::Main,
        HOST_ALL,
        keys("zgrm "),
        "寶",
    ));
    v.push(case(
        "z-wildcard-digit2",
        Target::Main,
        HOST_ALL,
        keys("zgrm2"),
        "研制",
    ));
    // ---- 鼠标点选候选窗首项 ----
    let mut click = keys("wqiy");
    click.push(Act::ClickCand(22, 40));
    v.push(case(
        "mouse-click-first-candidate",
        Target::Main,
        HOST_ALL,
        click,
        "你",
    ));
    // ---- 密码框 / 只读控件 ----
    // 密码框：TSF 输入范围 IS_PASSWORD → 不组字，字母原样直通。
    // EDIT：TSF 对 ES_PASSWORD 控件直接绕过 TIP，字母原样进入控件；
    // WebView2：Chromium 向 TSF 报告 IS_PASSWORD，TIP 拦截放行；
    // RichEdit：msftedit 不经 GUID_PROP_INPUTSCOPE 暴露密码范围（scope probe password=0），
    // TIP 无法识别（平台限制，记录观察项，不列入矩阵）。
    v.push(case(
        "password-box-passthrough",
        Target::Pw,
        HOST_EDIT | HOST_WV,
        keys("wqiy "),
        "wqiy ",
    ));
    // 只读控件：不产生任何文本。
    v.push(case(
        "readonly-no-input",
        Target::Ro,
        HOST_ALL,
        keys("wqiy "),
        "",
    ));
    // ---- 组合串显示（真实宿主差异） ----
    // RichEdit / WebView2 组合中控件文本可见原码（EDIT 的 WM_GETTEXT 在组合中为空，另列用例）。
    v.push(case(
        "composing-visible",
        Target::Main,
        HOST_RICH | HOST_WV,
        keys("wqiy"),
        "wqiy",
    ));
    v.push(case(
        "composing-edit-gettext-internal",
        Target::Main,
        HOST_EDIT,
        keys("wqiy"),
        "",
    ));
    v
}

fn host_bit(host: HostKind) -> u8 {
    match host {
        HostKind::Edit => HOST_EDIT,
        HostKind::RichEdit => HOST_RICH,
        HostKind::WebView2 => HOST_WV,
        HostKind::Store => 0,
    }
}

unsafe fn send_vk(vk: u16, up: bool) -> bool {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
    let flags = if up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
}

struct Runner {
    host: HostKind,
    top: HWND,
    controls: [HWND; 4],
    wv: Option<webview2::WebView2>,
    comp_mgr: Option<ITfCompartmentMgr>,
    tid: u32,
    fg_skips: usize,
}

impl Runner {
    fn is_wv(&self) -> bool {
        self.wv.is_some()
    }

    fn ensure_fg(&mut self) -> bool {
        if unsafe { GetForegroundWindow() } == self.top {
            return true;
        }
        for _ in 0..8 {
            let ok = match &self.wv {
                Some(w) => w.refocus(),
                None => ensure_foreground(self.top, self.controls[Target::Main.idx()]),
            };
            if ok {
                return true;
            }
            pump_for(80);
        }
        self.fg_skips += 1;
        false
    }

    fn tap(&mut self, vk: u16) -> bool {
        if !self.ensure_fg() {
            return false;
        }
        let ok = unsafe { send_vk(vk, false) && send_vk(vk, true) };
        if ok {
            pump_for(KEY_STEP_MS);
        }
        ok
    }

    fn chord(&mut self, modifier: u16, vk: u16) -> bool {
        if !self.ensure_fg() {
            return false;
        }
        let ok = unsafe {
            send_vk(modifier, false)
                && send_vk(vk, false)
                && send_vk(vk, true)
                && send_vk(modifier, true)
        };
        if ok {
            pump_for(KEY_STEP_MS);
        }
        ok
    }

    fn focus(&mut self, t: Target) {
        match &self.wv {
            Some(w) => {
                let js = format!("document.getElementById('{}').focus(); 'ok'", t.id());
                let _ = w.eval(&js);
            }
            None => unsafe {
                let _ = SetFocus(Some(self.controls[t.idx()]));
            },
        }
        pump_for(70);
    }

    fn reset(&mut self, target: Target) {
        if let Some(w) = self.wv.clone() {
            let _ = w.eval(
                "document.activeElement && document.activeElement.blur(); document.getElementById('alt').focus();",
            );
            pump_for(50);
            let _ = w.eval(
                "for (const id of ['pp','pw','ro','alt']) document.getElementById(id).value='';",
            );
            let js = format!("document.getElementById('{}').focus(); 'ok'", target.id());
            let _ = w.eval(&js);
            pump_for(60);
            if unsafe { GetForegroundWindow() } != self.top {
                let _ = w.refocus();
            }
            pump_for(40);
            return;
        }
        // EDIT / RichEdit：先切到 alt 让上一组合提交/清理，再清文本/模式/焦点。
        unsafe {
            let _ = SetFocus(Some(self.controls[Target::Alt.idx()]));
        }
        pump_for(45);
        for h in self.controls {
            unsafe {
                let _ = SetWindowTextW(h, w!(""));
            }
        }
        if let Some(mgr) = self.comp_mgr.clone() {
            let _ = comp_set(&mgr, self.tid, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, 1);
            let _ = comp_set(
                &mgr,
                self.tid,
                &GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
                0x401,
            );
        }
        let h = self.controls[target.idx()];
        unsafe {
            let _ = SetFocus(Some(h));
        }
        pump_for(50);
        if unsafe { GetForegroundWindow() } != self.top {
            let _ = ensure_foreground(self.top, h);
        }
        pump_for(40);
    }

    fn switch_profile(&mut self, target: Target) {
        if let Some(w) = self.wv.clone() {
            // WebView2 的 TIP 跑在浏览器进程内，宿主侧 profile 切换不可达：用 DOM 焦点切走再切回
            // 模拟输入法上下文切换（组合同样会结束）。
            let _ = w.eval("document.getElementById('alt').focus(); 'ok'");
            pump_for(120);
            let js = format!("document.getElementById('{}').focus(); 'ok'", target.id());
            let _ = w.eval(&js);
            pump_for(80);
            let _ = w.refocus();
            pump_for(60);
            return;
        }
        let deact = t27::deactivate_our_profile();
        pump_for(160);
        let react = match activate_profile(None) {
            Ok(_m) => true,
            Err(e) => {
                println!("MATRIX profile_reactivate_error={e}");
                false
            }
        };
        println!("MATRIX switch_profile deact={deact} react={react}");
        pump_for(160);
        let h = self.controls[target.idx()];
        unsafe {
            let _ = SetFocus(Some(h));
        }
        pump_for(60);
        if unsafe { GetForegroundWindow() } != self.top {
            let _ = ensure_foreground(self.top, h);
        }
        pump_for(40);
    }

    fn click_cand(&mut self, x: i32, y: i32) {
        pump_for(70);
        let h = unsafe { FindWindowW(pp_ui::CANDIDATE_WINDOW_CLASS, w!("")) }
            .ok()
            .filter(|h| !h.0.is_null());
        let Some(h) = h else {
            println!("MATRIX click_cand window_missing");
            return;
        };
        let lp = ((y as isize) << 16) | ((x as isize) & 0xFFFF);
        unsafe {
            SendMessageW(h, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(lp)));
        }
        pump_for(120);
    }

    fn read(&self, t: Target) -> String {
        match &self.wv {
            Some(w) => w
                .read_value(t.id())
                .unwrap_or_else(|e| format!("<read_error:{e}>")),
            None => read_text(self.controls[t.idx()]),
        }
    }

    fn run_case(&mut self, c: &Case) -> (bool, String, bool) {
        let mut last = String::new();
        for attempt in 0..2 {
            let fg_before = self.fg_skips;
            self.reset(c.target);
            let mut aborted = false;
            for a in &c.actions {
                match *a {
                    Act::Key(vk) => {
                        if !self.tap(vk) {
                            aborted = true;
                            break;
                        }
                    }
                    Act::Chord(m, vk) => {
                        if !self.chord(m, vk) {
                            aborted = true;
                            break;
                        }
                    }
                    Act::Focus(t) => self.focus(t),
                    Act::ClickCand(x, y) => self.click_cand(x, y),
                    Act::SwitchProfile => self.switch_profile(c.target),
                }
            }
            pump_for(120);
            let text = self.read(c.target);
            let ok = !aborted && text == c.expect;
            last = text;
            let fg_lost = self.fg_skips > fg_before;
            if ok || attempt == 1 || !fg_lost {
                return (ok, last, attempt > 0);
            }
            println!(
                "CASE_RETRY {}/{} fg_skips={}",
                self.host.label(),
                c.name,
                self.fg_skips - fg_before
            );
        }
        (false, last, true)
    }
}

fn create_aux_control(
    top: HWND,
    class: PCWSTR,
    extra_style: u32,
    readonly: bool,
) -> Result<HWND, String> {
    let hmod = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinst = HINSTANCE(hmod.0);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(top, &mut rc);
    }
    let style = WS_CHILD
        | WS_VISIBLE
        | WINDOW_STYLE(super::ES_MULTILINE | super::ES_AUTOVSCROLL | extra_style);
    let h = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            class,
            w!(""),
            style,
            0,
            0,
            rc.right.max(1),
            rc.bottom.max(1),
            Some(top),
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(aux): {e}"))?;
    if readonly {
        unsafe {
            SendMessageW(h, EM_SETREADONLY, Some(WPARAM(1)), Some(LPARAM(0)));
        }
    }
    if extra_style & ES_PASSWORD != 0 {
        unsafe {
            SendMessageW(
                h,
                EM_SETPASSWORDCHAR,
                Some(WPARAM(b'*' as usize)),
                Some(LPARAM(0)),
            );
        }
    }
    Ok(h)
}

pub(crate) fn run_matrix(host: HostKind, only: Option<&str>) -> i32 {
    if host == HostKind::Store {
        eprintln!("--matrix 仅支持 edit|richedit|webview2");
        return 2;
    }
    let (top, main) = match unsafe { create_host_window(host) } {
        Ok(v) => v,
        Err(e) => {
            eprintln!("HOST_INIT_FAIL: {e}");
            return 2;
        }
    };
    println!("MATRIX host={} top={top:?}", host.label());
    let mut controls = [main; 4];
    let mut wv: Option<webview2::WebView2> = None;
    if host == HostKind::WebView2 {
        let udf = std::env::temp_dir().join("pp_tsf_host_wv2");
        let _ = std::fs::create_dir_all(&udf);
        match webview2::WebView2::create(top, &udf) {
            Ok(w) => {
                if let Err(e) = w.navigate_and_wait() {
                    eprintln!("HOST_INIT_FAIL: webview2 页面载入失败: {e}");
                    return 2;
                }
                println!("MATRIX webview2_ready=true version={}", w.version);
                wv = Some(w);
            }
            Err(e) => {
                eprintln!("HOST_INIT_FAIL: webview2 初始化失败: {e}");
                return 2;
            }
        }
    } else {
        let class: PCWSTR = if host == HostKind::RichEdit {
            unsafe {
                let _ = LoadLibraryW(w!("Msftedit.dll"));
            }
            w!("RICHEDIT50W")
        } else {
            w!("EDIT")
        };
        let alt = match create_aux_control(top, class, 0, false) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("HOST_INIT_FAIL: alt: {e}");
                return 2;
            }
        };
        let pw = match create_aux_control(top, class, ES_PASSWORD, false) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("HOST_INIT_FAIL: pw: {e}");
                return 2;
            }
        };
        let ro = match create_aux_control(top, class, ES_READONLY, true) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("HOST_INIT_FAIL: ro: {e}");
                return 2;
            }
        };
        controls[Target::Alt.idx()] = alt;
        controls[Target::Pw.idx()] = pw;
        controls[Target::Ro.idx()] = ro;
    }

    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let com_ok = com.is_ok();
    let mut exit = 2;
    let result = (|| -> Result<i32, String> {
        let tm: ITfThreadMgr =
            unsafe { CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance(ITfThreadMgr): {e}"))?;
        let tid = unsafe { tm.Activate() }.map_err(|e| format!("ITfThreadMgr::Activate: {e}"))?;
        let comp_mgr: ITfCompartmentMgr = tm
            .cast()
            .map_err(|e| format!("QI ITfCompartmentMgr: {e}"))?;
        let _mgr = activate_profile(None)?;
        println!("MATRIX tid={tid}");
        // 激活后等 TSF 绑定焦点/初始化 TIP；窗口抢前台可能受前台锁影响，循环重试。
        pump_for(250);
        if unsafe { GetForegroundWindow() } != top {
            for _ in 0..10 {
                let ok = match &wv {
                    Some(w) => w.refocus(),
                    None => ensure_foreground(top, controls[Target::Main.idx()]),
                };
                if ok {
                    break;
                }
                pump_for(100);
            }
        }
        println!(
            "MATRIX foreground_ok={}",
            unsafe { GetForegroundWindow() } == top
        );

        let mut runner = Runner {
            host,
            top,
            controls,
            wv: wv.clone(),
            comp_mgr: Some(comp_mgr),
            tid,
            fg_skips: 0,
        };
        let all = cases();
        let bit = host_bit(host);
        let mut pass = 0usize;
        let mut fail = 0usize;
        let mut total = 0usize;
        let mut retries = 0usize;
        for c in &all {
            if c.hosts & bit == 0 {
                continue;
            }
            if let Some(o) = only {
                if o != c.name {
                    continue;
                }
            }
            if !runner.is_wv() {
                // 每例前确保主窗口在前台
                runner.ensure_fg();
            }
            let (ok, text, retried) = runner.run_case(c);
            if retried {
                retries += 1;
            }
            println!(
                "CASE {}/{} status={} text={:?} expect={:?}{}",
                host.label(),
                c.name,
                if ok { "PASS" } else { "FAIL" },
                text,
                c.expect,
                if retried { " retried=1" } else { "" }
            );
            total += 1;
            if ok {
                pass += 1;
            } else {
                fail += 1;
            }
        }
        println!(
            "MATRIX summary host={} total={total} pass={pass} fail={fail} retries={retries} fg_skips={}",
            host.label(),
            runner.fg_skips
        );
        println!(
            "RESULT={}",
            if fail == 0 && total > 0 {
                "PASS"
            } else {
                "FAIL"
            }
        );
        Ok(if fail == 0 && total > 0 { 0 } else { 1 })
    })();

    match result {
        Ok(code) => exit = code,
        Err(e) => eprintln!("ERROR: {e}"),
    }
    if let Some(w) = &wv {
        let _ = w.eval("document.getElementById('pp').blur(); 'ok'");
        drop(w.clone());
    }
    unsafe {
        let _ = DestroyWindow(top);
    }
    if com_ok {
        unsafe { CoUninitialize() };
    }
    exit
}
