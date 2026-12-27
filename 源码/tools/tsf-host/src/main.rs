//! TSF 自测宿主 v0（T0.6）。
//!
//! 用法：
//!   tsf-host [--host edit|richedit|store|webview2] [--inject auto|sendinput|keymgr|direct|post]
//!            [--keys "wqiy vbg "] [--expect 你好] [--timeout 5000]
//!            [--profile <clsid>:<guid>] [--linger 0] [--test t22|t23|t24]
//!
//! 自测（T2.2）：`--host store --inject direct --test t22` 运行生命周期/compartment/焦点/编辑 sink
//! 自测（32 项检查，`RESULT=PASS` 退出 0；输出 `t22.<name>=ok|FAIL` 与 `t22.summary pass=.. fail=..`）。
//! 自测（T2.3）：`--host store --inject direct --test t23` 运行按键管线自测（TestKeyDown 与 OnKeyDown
//! 门控一致计数 + 五笔上屏/标点/数字/翻页/退格/取消/长按重复/修饰键组合/单按切中英写回 compartment，
//! 输出 `t23.<name>=ok|FAIL` 与 `t23.summary pass=.. fail=.. mismatches=..`）。
//! 诊断：环境变量 `PP_WV2_FOCUS_CYCLE=1` 在 WebView2 发键前做一次页面 blur→focus（模拟 Chromium 焦点切换）。
//!
//! 诊断扩展（2026-12-19，T0.7 用）：
//! - `--profile <clsid>:<guid>`：激活指定 TIP profile（默认激活鹏派五笔自身）；
//!   用于对比/截取其它 TSF 输入法的界面。
//! - `--linger <ms>`：按键发完并等 settle 后，再保持窗口 N 毫秒（供外部截图/观察候选窗）。
//! - 键串新增转义 `\c` = 单击左 Ctrl（如 `--keys "\cnihao"` 先切中文再输入）。
//!
//! 宿主类型：
//! - `edit` / `richedit`：真实窗口 + 标准 EDIT / RICHEDIT50W 子控件（桌面可用时走 `SendInput` 真机链路）；
//! - `store`：自建 `ITextStoreACP` + `ITfDocumentMgr`/`ITfContext`（TSF 自定义控件标准流程），
//!   配合 `keymgr`（`ITfKeystrokeMgr::KeyDown`）或 `direct`（进程内直调 `ITfKeyEventSink::OnKeyDown`），
//!   在锁屏/无输入桌面时也能完成真实 TSF 组合编辑的端到端验证。
//! - `webview2`（T0.6b）：顶层窗口 + Chromium/Edge WebView2（`src/webview2.rs`，静态链接 WebView2Loader，
//!   需系统已装 WebView2 Runtime）；载入内置 textarea 页，`SendInput` 发键，读回 textarea.value。
//!
//! 键串约定: a-z 0-9 与空格为字面键；可直接写 `, . ; ' - = [ ] /`（映射 OEM 虚拟键）；
//! 转义 \n=Enter \e=Esc \b=Backspace \s=空格 \c=左Ctrl 单击 \t=Tab \u=PgUp \d=PgDn。
//! 退出码：0=PASS（文本等于期望值）、1=FAIL（文本不符）、2=参数/初始化错误。

mod matrix;
mod procstat;
mod store;
mod t24;
mod t25;
mod t26;
mod t27;
mod t28;
mod t30;
mod t35;
mod t36;
mod t44;
mod t45;
mod webview2;

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use pp_installer::ids::{
    CLSID_TEXT_SERVICE, GUID_COMPARTMENT_PP_TRADITIONAL, GUID_PROFILE, LANGID_ZH_CN,
};
use store::TestStore;
use windows::core::{w, IUnknown, Interface, GUID, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_I4};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ActivateKeyboardLayout, GetFocus, LoadKeyboardLayoutW, MapVirtualKeyW, SendInput,
    SetActiveWindow, SetFocus, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KLF_NOTELLSHELL, KLF_SETFORPROCESS, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_BACK,
    VK_ESCAPE, VK_LCONTROL, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_4, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_InputProcessorProfiles, CLSID_TF_ThreadMgr, ITextStoreACP, ITfCompartmentMgr,
    ITfContext, ITfDocumentMgr, ITfInputProcessorProfileMgr, ITfKeyEventSink, ITfKeystrokeMgr,
    ITfTextInputProcessorEx, ITfThreadMgr, GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, GUID_TFCAT_TIP_KEYBOARD, TF_INPUTPROCESSORPROFILE,
    TF_PROFILETYPE_INPUTPROCESSOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, MoveWindow,
    PeekMessageW, PostMessageW, RegisterClassExW, SendMessageW, SetForegroundWindow, ShowWindow,
    SwitchToThisWindow, TranslateMessage, MSG, PM_REMOVE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_GETTEXT, WM_GETTEXTLENGTH, WM_KEYDOWN, WM_KEYUP, WNDCLASSEXW, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE, WS_VSCROLL,
};

const ES_MULTILINE: u32 = 0x0004;
const ES_AUTOVSCROLL: u32 = 0x0040;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostKind {
    Edit,
    RichEdit,
    Store,
    WebView2,
}

impl HostKind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "edit" => Some(Self::Edit),
            "richedit" | "richedit50" => Some(Self::RichEdit),
            "store" => Some(Self::Store),
            "webview2" | "webview" | "edge" | "chromium" => Some(Self::WebView2),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::RichEdit => "richedit",
            Self::Store => "store",
            Self::WebView2 => "webview2",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InjectMode {
    Auto,
    SendInput,
    KeyMgr,
    Direct,
    Post,
}

impl InjectMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "sendinput" => Some(Self::SendInput),
            "keymgr" => Some(Self::KeyMgr),
            "direct" => Some(Self::Direct),
            "post" => Some(Self::Post),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::SendInput => "sendinput",
            Self::KeyMgr => "keymgr",
            Self::Direct => "direct",
            Self::Post => "post",
        }
    }
}

struct Args {
    host: HostKind,
    inject: InjectMode,
    keys: Vec<u16>,
    expect: Option<String>,
    timeout_ms: u64,
    /// 激活指定 TIP profile（None = 默认激活鹏派五笔自身）。
    profile: Option<(GUID, GUID)>,
    /// 按键后额外停留毫秒（供外部截图/观察候选窗）。
    linger_ms: u64,
    /// 自测模式（`--test t22`：T2.2 生命周期/TSF 事件/compartment 自测，仅 store+direct）。
    test: Option<String>,
    /// T2.9 e2e 矩阵模式（`--matrix --host edit|richedit|webview2 [--only <case>]`）。
    matrix: bool,
    only: Option<String>,
}

fn usage() -> String {
    "用法: tsf-host [--host edit|richedit|store|webview2] [--inject auto|sendinput|keymgr|direct|post] \
     [--keys \"wqiy vbg \"] [--expect 你好] [--timeout 5000] [--profile <clsid>:<guid>] [--linger 0] [--test t22|t23|t24|t25|t26|t27|t28|t30|t35|t36|t44|t45]\n\
     --matrix [--host edit|richedit|webview2] [--only <case>]: T2.9 每宿主 20+ 场景 e2e 矩阵（真实 SendInput）\n\
     键串约定: a-z 0-9 与空格为字面键；转义 \\n=Enter \\e=Esc \\b=Backspace \\s=空格 \\c=左Ctrl\n\
     --test t22: T2.2 生命周期/compartment/焦点；t23: T2.3 按键管线；t24: T2.4 编辑会话/显示属性/失焦/禁用；\n\
     --test t25: T2.5 候选窗渲染器实屏验证（pp-ui，无需 TSF 注册/注入）；\n\
     --test t26: T2.6 候选窗行为（显示/隐藏、GetTextExt 定位/翻转/夹取、鼠标点选/滚轮/箭头、DPI/显示器消息）；\n\
     --test t27: T2.7 语言栏与状态条；t28: T2.8 混输接入界面与模式（需 PP_PPY_PATH 指向 pppy 词典）；\n\
     --test t30: T2.10 用户词库持久化/工作线程落盘/跨进程合并/保存中强杀/重启保留（需 PP_USER_DIR+PP_PPY_PATH）；\n\
     --test t35: T3.5 标点表/全半角/简繁模式位与状态条按钮一致（需 PP_CONFIG_PATH）；\n\
     --test t36: T3.6 造词面板（Ctrl+Shift+Z 无激活面板：本地五笔组合/Tab 编码/保存即时可选/落盘）；\n\
     --test t44: T4.4 性能与资源验收（冷首键/热键 P50·P99/候选窗首帧/阶段内存·句柄·GDI；需 PP_PPY_PATH）；
     --test t45: T4.5 长稳 soak（随机五笔/混输/标点/焦点切换；PP_T45_SOAK_SECS 秒/PP_T45_SAMPLE_MS 毫秒/PP_T45_CURVE CSV；句柄·GDI·私有内存趋势校验）；\n\
     --test t30-helper / t30-writer: t30 内部子进程辅助模式"
        .to_string()
}

fn parse_guid(s: &str) -> Option<GUID> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return None;
    }
    let h = |a: usize, b: usize| u32::from_str_radix(&hex[a..b], 16).ok();
    let mut d4 = [0u8; 8];
    for (i, b) in d4.iter_mut().enumerate() {
        *b = h(16 + i * 2, 18 + i * 2)? as u8;
    }
    Some(GUID {
        data1: h(0, 8)?,
        data2: h(8, 12)? as u16,
        data3: h(12, 16)? as u16,
        data4: d4,
    })
}

fn parse_profile_arg(s: &str) -> Option<(GUID, GUID)> {
    let (a, b) = s.split_once(':').or_else(|| s.split_once(','))?;
    Some((parse_guid(a)?, parse_guid(b)?))
}

fn parse_keys(spec: &str) -> Result<Vec<u16>, String> {
    let mut out = Vec::new();
    let mut chars = spec.chars();
    while let Some(c) = chars.next() {
        let vk = match c {
            'a'..='z' => 0x41 + (c as u16 - 'a' as u16),
            '0'..='9' => 0x30 + (c as u16 - '0' as u16),
            ' ' => VK_SPACE.0,
            ',' => VK_OEM_COMMA.0,
            '.' => VK_OEM_PERIOD.0,
            ';' => VK_OEM_1.0,
            '\'' => VK_OEM_7.0,
            '-' => VK_OEM_MINUS.0,
            '=' => VK_OEM_PLUS.0,
            '[' => VK_OEM_4.0,
            ']' => VK_OEM_6.0,
            '/' => VK_OEM_2.0,
            '\\' => match chars.next() {
                Some('n') => VK_RETURN.0,
                Some('e') => VK_ESCAPE.0,
                Some('c') => VK_LCONTROL.0,
                Some('b') => VK_BACK.0,
                Some('s') => VK_SPACE.0,
                Some('t') => VK_TAB.0,
                Some('u') => VK_PRIOR.0,
                Some('d') => VK_NEXT.0,
                other => return Err(format!("不支持的转义: \\{other:?}")),
            },
            other => return Err(format!("不支持的键字符: {other:?}")),
        };
        out.push(vk);
    }
    Ok(out)
}

fn parse_args() -> Result<Args, String> {
    let mut host = HostKind::Edit;
    let mut inject = InjectMode::Auto;
    let mut keys_raw = "wqiy vbg ".to_string();
    let mut expect: Option<String> = None;
    let mut timeout_ms = 6000u64;
    let mut profile: Option<(GUID, GUID)> = None;
    let mut linger_ms = 0u64;
    let mut test: Option<String> = None;
    let mut matrix = false;
    let mut only: Option<String> = None;

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].clone();
        let mut take = |name: &str| -> Result<String, String> {
            i += 1;
            argv.get(i)
                .cloned()
                .ok_or_else(|| format!("{name} 缺少参数"))
        };
        match a.as_str() {
            "--host" => {
                host = HostKind::parse(&take("--host")?)
                    .ok_or("--host 仅支持 edit|richedit|store|webview2")?
            }
            "--inject" => {
                inject = InjectMode::parse(&take("--inject")?)
                    .ok_or("--inject 仅支持 auto|sendinput|keymgr|direct|post")?
            }
            "--keys" => keys_raw = take("--keys")?,
            "--expect" => expect = Some(take("--expect")?),
            "--timeout" => {
                timeout_ms = take("--timeout")?
                    .parse()
                    .map_err(|_| "--timeout 需为毫秒整数")?
            }
            "--profile" => {
                profile = Some(
                    parse_profile_arg(&take("--profile")?)
                        .ok_or("--profile 需为 <clsid>:<guid>（各 32 位十六进制）")?,
                )
            }
            "--linger" => {
                linger_ms = take("--linger")?
                    .parse()
                    .map_err(|_| "--linger 需为毫秒整数")?
            }
            "--test" => test = Some(take("--test")?),
            "--matrix" => matrix = true,
            "--only" => only = Some(take("--only")?),
            "-h" | "--help" => return Err(usage()),
            other => return Err(format!("未知参数: {other}\n{}", usage())),
        }
        i += 1;
    }
    let keys = parse_keys(&keys_raw)?;
    if expect.is_none() && keys_raw == "wqiy vbg " {
        expect = Some("你好".to_string());
    }
    Ok(Args {
        host,
        inject,
        keys,
        expect,
        timeout_ms,
        profile,
        linger_ms,
        test,
        matrix,
        only,
    })
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn create_host_window(kind: HostKind) -> Result<(HWND, HWND), String> {
    let hmod = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinst = HINSTANCE(hmod.0);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
        lpszClassName: w!("PengPaiTsfHost"),
        ..Default::default()
    };
    // 同进程重复注册会返回 0（ERROR_CLASS_ALREADY_EXISTS），可忽略。
    let _ = RegisterClassExW(&wc);

    // T2.10 子进程辅助（`PP_TSF_HOST_HIDDEN=1`）：不显示窗口，避免抢父测试宿主前台/焦点。
    let hidden = std::env::var_os("PP_TSF_HOST_HIDDEN").is_some();
    let top_style = WS_OVERLAPPEDWINDOW | if hidden { WINDOW_STYLE(0) } else { WS_VISIBLE };
    let top = CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        w!("PengPaiTsfHost"),
        w!("PengPai TSF Host"),
        top_style,
        80,
        80,
        720,
        420,
        None,
        None,
        Some(hinst),
        None,
    )
    .map_err(|e| format!("CreateWindowExW(top): {e}"))?;

    if matches!(kind, HostKind::Store | HostKind::WebView2) {
        // store 宿主不需要子控件（文本由 TestStore 承载）；webview2 由 WebView2 控制器填满客户区。
        if !hidden {
            let _ = ShowWindow(top, SW_SHOW);
        }
        return Ok((top, HWND::default()));
    }

    let class: PCWSTR = match kind {
        HostKind::RichEdit => {
            let _ = LoadLibraryW(w!("Msftedit.dll"))
                .map_err(|e| format!("LoadLibraryW(Msftedit): {e}"))?;
            w!("RICHEDIT50W")
        }
        _ => w!("EDIT"),
    };
    let style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(ES_MULTILINE | ES_AUTOVSCROLL);
    let edit = CreateWindowExW(
        WS_EX_CLIENTEDGE,
        class,
        w!(""),
        style,
        0,
        0,
        100,
        100,
        Some(top),
        None,
        Some(hinst),
        None,
    )
    .map_err(|e| format!("CreateWindowExW(control): {e}"))?;

    let mut rc = RECT::default();
    let _ = GetClientRect(top, &mut rc);
    let _ = MoveWindow(edit, 0, 0, rc.right, rc.bottom, true);
    if !hidden {
        let _ = ShowWindow(top, SW_SHOW);
    }
    Ok((top, edit))
}

fn send_key_sendinput(vk: u16) -> bool {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
    let mk = |flags: KEYBD_EVENT_FLAGS| INPUT {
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
    let inputs = [mk(KEYBD_EVENT_FLAGS(0)), mk(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

/// 构造 KEYDOWN/KEYUP 的 lParam（重复计数 1 + 扫描码；抬起时带前态位与切换位）。
fn key_lparams(vk: u16) -> (isize, isize) {
    let scan = (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xff) as isize;
    let down = 1isize | (scan << 16);
    let up = 0xC000_0001u32 as isize | (scan << 16);
    (down, up)
}

fn post_key(edit: HWND, vk: u16) -> bool {
    let (down, up) = key_lparams(vk);
    let a = unsafe { PostMessageW(Some(edit), WM_KEYDOWN, WPARAM(vk as usize), LPARAM(down)) };
    let b = unsafe { PostMessageW(Some(edit), WM_KEYUP, WPARAM(vk as usize), LPARAM(up)) };
    a.is_ok() && b.is_ok()
}

fn create_direct(
    tm: &ITfThreadMgr,
    tid: u32,
) -> Result<(ITfTextInputProcessorEx, ITfKeyEventSink), String> {
    unsafe {
        // 不能用 CoCreateInstance(IClassFactory)：ole32 会把 IID_IClassFactory 当成要创建的接口传给
        // CreateInstance，得到 E_NOINTERFACE。直接按 IUnknown 创建（工厂的 CreateInstance 支持 IID_IUnknown）。
        let unk: IUnknown = CoCreateInstance(&CLSID_TEXT_SERVICE, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(CLSID_TEXT_SERVICE): {e}"))?;
        let tip: ITfTextInputProcessorEx = unk
            .cast()
            .map_err(|e| format!("QI ITfTextInputProcessorEx: {e}"))?;
        tip.Activate(tm, tid)
            .map_err(|e| format!("ITfTextInputProcessorEx::Activate: {e}"))?;
        let ks: ITfKeyEventSink = unk.cast().map_err(|e| format!("QI ITfKeyEventSink: {e}"))?;
        Ok((tip, ks))
    }
}

/// 抢占前台：`SendInput` 的按键只进前台窗口，若本宿主不在前台，按键会落进别的应用。
/// 依次尝试 `SetForegroundWindow` → 附加到当前前台线程再抢 → `SwitchToThisWindow`；返回最终是否前台。
fn ensure_foreground(top: HWND, edit: HWND) -> bool {
    unsafe {
        let _ = SetForegroundWindow(top);
        let _ = SetActiveWindow(top);
        let _ = SetFocus(Some(edit));
        if GetForegroundWindow() == top {
            return true;
        }
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let cur_tid = GetCurrentThreadId();
        if fg_tid != 0 && fg_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, fg_tid, true);
            let _ = BringWindowToTop(top);
            let _ = SetForegroundWindow(top);
            let _ = SetActiveWindow(top);
            let _ = SetFocus(Some(edit));
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
            if GetForegroundWindow() == top {
                return true;
            }
        }
        SwitchToThisWindow(top, true);
        let _ = SetFocus(Some(edit));
        GetForegroundWindow() == top
    }
}

/// 按键注入器：统一封装 SendInput / ITfKeystrokeMgr / 直调 ITfKeyEventSink / PostMessage。
struct Injector {
    mode: InjectMode,
    is_store: bool,
    top: HWND,
    edit: HWND,
    km: Option<ITfKeystrokeMgr>,
    tm: Option<ITfThreadMgr>,
    tid: u32,
    ctx: Option<ITfContext>,
    direct: Option<(ITfTextInputProcessorEx, ITfKeyEventSink)>,
    /// `--host webview2` 时的 WebView2 句柄（抢前台后靠 `MoveFocus` 把焦点交还网页控件）。
    wv: Option<webview2::WebView2>,
}

impl Injector {
    fn keymgr(&self, vk: u16) -> bool {
        let Some(km) = &self.km else {
            return false;
        };
        let (down, up) = key_lparams(vk);
        let consumed = unsafe { km.KeyDown(WPARAM(vk as usize), LPARAM(down)) }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let _ = unsafe { km.KeyUp(WPARAM(vk as usize), LPARAM(up)) };
        consumed
    }

    fn direct_call(&mut self, vk: u16) -> bool {
        if self.direct.is_none() {
            let (Some(tm), Some(_ctx)) = (self.tm.clone(), self.ctx.clone()) else {
                println!("direct_init_error=store_host_only");
                return false;
            };
            match create_direct(&tm, self.tid) {
                Ok(session) => self.direct = Some(session),
                Err(e) => {
                    println!("direct_init_error={e}");
                    return false;
                }
            }
        }
        let (_, ks) = self.direct.as_ref().expect("direct session");
        let Some(ctx) = self.ctx.as_ref() else {
            return false;
        };
        let (down, up) = key_lparams(vk);
        // 与真实 TSF 一致：OnTestKeyDown 返回 TRUE 才调用 OnKeyDown；OnTestKeyUp 返回 TRUE 才 OnKeyUp。
        unsafe {
            let want = ks
                .OnTestKeyDown(ctx, WPARAM(vk as usize), LPARAM(down))
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let mut consumed = false;
            if want {
                consumed = ks
                    .OnKeyDown(ctx, WPARAM(vk as usize), LPARAM(down))
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
            }
            let want_up = ks
                .OnTestKeyUp(ctx, WPARAM(vk as usize), LPARAM(up))
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if want_up {
                let _ = ks.OnKeyUp(ctx, WPARAM(vk as usize), LPARAM(up));
            }
            consumed
        }
    }

    fn send(&mut self, vk: u16) -> bool {
        // 安全护栏：SendInput 走系统输入队列，只应发给自己处于前台的宿主窗口；
        // 否则按键会进入其它应用（实测曾因前台未抢到而把键打进别的窗口）。
        if !self.is_store
            && matches!(self.mode, InjectMode::SendInput | InjectMode::Auto)
            && unsafe { GetForegroundWindow() } != self.top
        {
            let refocused = match &self.wv {
                Some(wv) => wv.refocus(),
                None => ensure_foreground(self.top, self.edit),
            };
            if !refocused {
                println!("inject_skipped=foreground_not_host");
                return false;
            }
        }
        match self.mode {
            InjectMode::SendInput => send_key_sendinput(vk),
            InjectMode::KeyMgr => self.keymgr(vk),
            InjectMode::Direct => {
                // 直连通道：按键是否被输入法消费不影响“注入成功”；未消费键（如空闲数字）也要继续发后续键。
                let _ = self.direct_call(vk);
                true
            }
            InjectMode::Post => post_key(self.edit, vk),
            InjectMode::Auto => {
                if self.is_store {
                    if self.keymgr(vk) {
                        true
                    } else {
                        println!("inject_fallback=keymgr_unconsumed->direct");
                        self.mode = InjectMode::Direct;
                        let _ = self.direct_call(vk);
                        true
                    }
                } else if send_key_sendinput(vk) {
                    true
                } else if self.keymgr(vk) {
                    println!("inject_fallback=sendinput_unavailable->keymgr");
                    self.mode = InjectMode::KeyMgr;
                    true
                } else {
                    // 锁屏/无输入桌面：消息不会进入 TSF 按键路由（PostMessage 只会被控件直接吃掉），
                    // 明确报不可用，由 e2e.sh 标记 SKIP；确需诊断时显式 --inject post。
                    println!("inject_unavailable=desktop_input_required");
                    false
                }
            }
        }
    }
}

unsafe fn pump_messages() {
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

/// 按计划注入按键：先等 450ms 稳定，再每 90ms 一键，发完等 500ms 由调用方读结果。
fn drive_keys(args: &Args, inj: &mut Injector) -> (usize, &'static str) {
    let keys = &args.keys;
    let mut idx = 0usize;
    let mut sent = 0usize;
    let start = Instant::now();
    // 首键延时 450ms：给 TSF/输入法首次加载留足余量（曾观测到一次注册后首次运行偶发失败，见 docs/tsf-notes.md）
    let mut next_at = start + Duration::from_millis(450);
    let step = Duration::from_millis(90);
    let settle = Duration::from_millis(500);
    let deadline = start + Duration::from_millis(args.timeout_ms.max(500));
    let mut read_at: Option<Instant> = None;

    while Instant::now() < deadline {
        unsafe { pump_messages() };
        let now = Instant::now();
        if idx < keys.len() {
            if now >= next_at {
                let vk = keys[idx];
                if inj.send(vk) {
                    sent += 1;
                } else {
                    println!("inject_error=vk_0x{vk:02x}");
                    break;
                }
                idx += 1;
                next_at = now + step;
                if idx == keys.len() {
                    read_at = Some(now + settle);
                }
            }
        } else if read_at.is_none() {
            read_at = Some(now + settle);
        }
        if let Some(t) = read_at {
            if now >= t {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    (sent, inj.mode.label())
}

fn read_text(hwnd: HWND) -> String {
    unsafe {
        let len = SendMessageW(hwnd, WM_GETTEXTLENGTH, None, None).0.max(0) as usize;
        let mut buf = vec![0u16; len + 2];
        let n = SendMessageW(
            hwnd,
            WM_GETTEXT,
            Some(WPARAM(buf.len())),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
        .0
        .clamp(0, buf.len() as isize) as usize;
        buf.truncate(n);
        String::from_utf16_lossy(&buf)
    }
}

fn guid_hex(g: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

/// 激活指定 TIP profile（缺省为鹏派五笔自身；`--profile` 可改为其它输入法作对照）。
fn activate_profile(profile: Option<(GUID, GUID)>) -> Result<ITfInputProcessorProfileMgr, String> {
    let (want_clsid, want_guid) = profile.unwrap_or((CLSID_TEXT_SERVICE, GUID_PROFILE));
    let mgr: ITfInputProcessorProfileMgr =
        unsafe { CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("CoCreateInstance(ITfInputProcessorProfileMgr): {e}"))?;
    let mut res = unsafe {
        mgr.ActivateProfile(
            TF_PROFILETYPE_INPUTPROCESSOR,
            LANGID_ZH_CN,
            &want_clsid,
            &want_guid,
            HKL(null_mut()),
            0,
        )
    };
    if res.is_err() {
        // T4.4/T4.5：基准隔离把线程切到 en-US 后再激活中文 profile 会 E_INVALIDARG；
        // TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE(4) 允许忽略当前输入语言差异。
        res = unsafe {
            mgr.ActivateProfile(
                TF_PROFILETYPE_INPUTPROCESSOR,
                LANGID_ZH_CN,
                &want_clsid,
                &want_guid,
                HKL(null_mut()),
                4,
            )
        };
    }
    res.map_err(|e| format!("ActivateProfile: {e}"))?;
    let mut active: TF_INPUTPROCESSORPROFILE = unsafe { zeroed() };
    let active_res = unsafe { mgr.GetActiveProfile(&GUID_TFCAT_TIP_KEYBOARD, &mut active) };
    let active_match =
        active_res.is_ok() && active.clsid == want_clsid && active.guidProfile == want_guid;
    println!("active_profile_ok={active_match}");
    if active_res.is_ok() {
        println!(
            "active_profile={}/{}",
            guid_hex(&active.clsid),
            guid_hex(&active.guidProfile)
        );
    }
    Ok(mgr)
}

fn print_text(args: &Args, text: &str, sent: usize, mode_label: &str) -> bool {
    println!("inject_mode={mode_label}");
    println!("keys_sent={sent}/{}", args.keys.len());
    println!("text={text}");
    println!(
        "text_hex={}",
        text.encode_utf16()
            .map(|u| format!("{u:04x}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let pass = match &args.expect {
        Some(exp) => text == *exp,
        None => !text.is_empty() && sent == args.keys.len(),
    };
    println!("RESULT={}", if pass { "PASS" } else { "FAIL" });
    pass
}

// ---------------------------------------------------------------------------
// T2.2 自测（`--test t22`，store + direct）：生命周期/compartment/焦点/编辑事件
// ---------------------------------------------------------------------------

fn comp_get(mgr: &ITfCompartmentMgr, g: &GUID) -> Option<i32> {
    unsafe {
        let c = mgr.GetCompartment(g).ok()?;
        let mut v = c.GetValue().ok()?;
        let inner = &*v.Anonymous.Anonymous;
        let out = if inner.vt == VT_I4 {
            Some(inner.Anonymous.lVal)
        } else {
            None
        };
        let _ = VariantClear(&mut v);
        out
    }
}

fn comp_set(mgr: &ITfCompartmentMgr, tid: u32, g: &GUID, val: i32) -> Result<(), String> {
    unsafe {
        let c = mgr
            .GetCompartment(g)
            .map_err(|e| format!("GetCompartment: {e}"))?;
        let mut v = VARIANT::default();
        {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = val;
        }
        c.SetValue(tid, &v).map_err(|e| format!("SetValue: {e}"))
    }
}

fn pump_for(ms: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(ms) {
        unsafe { pump_messages() };
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn store_text(inner: &std::rc::Rc<std::cell::RefCell<store::StoreInner>>) -> String {
    String::from_utf16_lossy(&inner.borrow().text)
}

fn type_direct_keys(ks: &ITfKeyEventSink, ctx: &ITfContext, spec: &str) -> usize {
    let keys = match parse_keys(spec) {
        Ok(k) => k,
        Err(_) => return 0,
    };
    let mut sent = 0usize;
    for vk in keys {
        let (down, up) = key_lparams(vk);
        unsafe {
            // 与真实 TSF 一致：Test 返回 TRUE 才调用对应 On*（OnTestKeyDown→OnKeyDown、OnTestKeyUp→OnKeyUp）
            let want = ks
                .OnTestKeyDown(ctx, WPARAM(vk as usize), LPARAM(down))
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if want {
                let _ = ks.OnKeyDown(ctx, WPARAM(vk as usize), LPARAM(down));
            }
            let want_up = ks
                .OnTestKeyUp(ctx, WPARAM(vk as usize), LPARAM(up))
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if want_up {
                let _ = ks.OnKeyUp(ctx, WPARAM(vk as usize), LPARAM(up));
            }
        }
        sent += 1;
        unsafe { pump_messages() };
    }
    sent
}

#[derive(Clone, Copy)]
struct T22Host<'a> {
    tm: &'a ITfThreadMgr,
    tid: u32,
    top: HWND,
    dm1: &'a ITfDocumentMgr,
    ctx1: &'a ITfContext,
    store1: &'a std::rc::Rc<std::cell::RefCell<store::StoreInner>>,
    tip: &'a ITfTextInputProcessorEx,
    ks: &'a ITfKeyEventSink,
}

fn run_t22(h: &T22Host<'_>) -> i32 {
    let T22Host {
        tm,
        tid,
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
            if ok {
                pass += 1;
            } else {
                fail += 1;
            }
            println!(
                "t22.{}={} {}",
                $name,
                if ok { "ok" } else { "FAIL" },
                format_args!($($arg)*)
            );
        }};
    }
    let mgr: ITfCompartmentMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: --test t22 QI ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    // store 宿主无真实窗口焦点：首次 tm.SetFocus(&dm) 在部分系统状态下不触发 OnSetFocus；
    // 先切到 TSF 空文档管理器再切回 dm1，强制 TSF 走一次完整的焦点切换通知。
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(150);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(150);
    const OPENCLOSE: GUID = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;
    const CONVERSION: GUID = GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION;
    const TRAD: GUID = GUID_COMPARTMENT_PP_TRADITIONAL;
    pump_for(200);

    // A) 激活初始化：写回默认模式（中文开、NATIVE|SYMBOL、简体）
    let oc = comp_get(&mgr, &OPENCLOSE);
    let conv = comp_get(&mgr, &CONVERSION);
    let trad = comp_get(&mgr, &TRAD);
    println!("t22.init.openclose={oc:?} conversion={conv:?} traditional={trad:?}");
    check!("openclose_init", oc == Some(1), "openclose={oc:?}");
    check!(
        "conversion_init",
        conv.is_some_and(|v| (v & 0x409) == 0x401),
        "conversion={conv:?} expect managed=0x401"
    );
    check!("traditional_init", trad == Some(0), "traditional={trad:?}");

    // B) 中文态：OnTestKeyDown 与 OnKeyDown 一致（消费），输入上屏「你好」
    let test_cn = unsafe { ks.OnTestKeyDown(ctx1, WPARAM(0x4e), LPARAM(0)) }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    check!("testkey_cn_consumes", test_cn, "OnTestKeyDown('n') chinese");
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(120);
    let t1 = store_text(store1);
    check!("typing_cn", t1 == "你好", "text1={t1:?}");

    // C) 外部切英文（OPENCLOSE=0）→ OnChange 生效，测试/执行均放行
    if let Err(e) = comp_set(&mgr, tid, &OPENCLOSE, 0) {
        println!("t22.comp_set_en_err={e}");
    }
    pump_for(150);
    let test_en = unsafe { ks.OnTestKeyDown(ctx1, WPARAM(0x4e), LPARAM(0)) }
        .map(|b| b.as_bool())
        .unwrap_or(true);
    check!("testkey_en_passes", !test_en, "OnTestKeyDown('n') english");
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(120);
    let t2 = store_text(store1);
    check!("typing_en_ignored", t2 == "你好", "text1={t2:?}");

    // D) 外部切回中文（OPENCLOSE=1）
    let _ = comp_set(&mgr, tid, &OPENCLOSE, 1);
    pump_for(150);
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(120);
    let t3 = store_text(store1);
    check!("typing_cn_again", t3 == "你好你好", "text1={t3:?}");

    // D2) M-15：组合中外部把 OPENCLOSE 切 0 → 应取消旧组合并清缓冲；切回中文输入不得复活旧码
    type_direct_keys(ks, ctx1, "yi");
    pump_for(120);
    let t_pre = store_text(store1);
    check!(
        "compose_before_external_en",
        t_pre == "你好你好yi",
        "text1={t_pre:?}"
    );
    if let Err(e) = comp_set(&mgr, tid, &OPENCLOSE, 0) {
        println!("t22.m15_comp_set_en_err={e}");
    }
    pump_for(180);
    let t_cut = store_text(store1);
    check!(
        "external_en_cancels_composition",
        t_cut == "你好你好",
        "text1={t_cut:?}"
    );
    let _ = comp_set(&mgr, tid, &OPENCLOSE, 1);
    pump_for(150);
    type_direct_keys(ks, ctx1, "yi ");
    pump_for(120);
    let t_after = store_text(store1);
    check!(
        "retype_yi_after_external_en",
        t_after == "你好你好就",
        "text1={t_after:?}"
    );

    // E) 转换模式（全半角/标点）与私有简繁：外部写入 → 读回（TSF 可能附加内部位，按受管位判定）
    let _ = comp_set(&mgr, tid, &CONVERSION, 0x9); // NATIVE|FULLSHAPE
    pump_for(120);
    let conv1 = comp_get(&mgr, &CONVERSION);
    check!(
        "conversion_fullshape",
        conv1.is_some_and(|v| (v & 0x409) == 0x009),
        "conversion={conv1:?}"
    );
    let _ = comp_set(&mgr, tid, &CONVERSION, 0x401); // NATIVE|SYMBOL
    pump_for(120);
    let conv2 = comp_get(&mgr, &CONVERSION);
    check!(
        "conversion_symbol",
        conv2.is_some_and(|v| (v & 0x409) == 0x401),
        "conversion={conv2:?}"
    );
    let _ = comp_set(&mgr, tid, &TRAD, 1);
    pump_for(120);
    let trad1 = comp_get(&mgr, &TRAD);
    check!("traditional_1", trad1 == Some(1), "traditional={trad1:?}");
    let _ = comp_set(&mgr, tid, &TRAD, 0);
    pump_for(120);
    let trad0 = comp_get(&mgr, &TRAD);
    check!("traditional_0", trad0 == Some(0), "traditional={trad0:?}");

    // F) 生命周期：重复 Activate/ActivateEx 幂等；Deactivate 幂等且停用后按键放行；再激活写回默认并重新监听
    let r1 = unsafe { tip.Activate(tm, tid) };
    check!("activate_idempotent", r1.is_ok(), "{r1:?}");
    let r2 = unsafe { tip.ActivateEx(tm, tid, 0) };
    check!("activateex_idempotent", r2.is_ok(), "{r2:?}");
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(120);
    let t4 = store_text(store1);
    check!(
        "typing_after_idempotent",
        t4 == "你好你好就你好",
        "text1={t4:?}"
    );

    let d1 = unsafe { tip.Deactivate() };
    check!("deactivate_1", d1.is_ok(), "{d1:?}");
    let test_off = unsafe { ks.OnTestKeyDown(ctx1, WPARAM(0x4e), LPARAM(0)) }
        .map(|b| b.as_bool())
        .unwrap_or(true);
    check!(
        "testkey_inactive_passes",
        !test_off,
        "OnTestKeyDown after deactivate"
    );
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(120);
    let t5 = store_text(store1);
    check!(
        "typing_inactive_ignored",
        t5 == "你好你好就你好",
        "text1={t5:?}"
    );
    let d2 = unsafe { tip.Deactivate() };
    check!("deactivate_idempotent", d2.is_ok(), "{d2:?}");

    // 停用窗口内外部切换 compartment：不应再触发本实例 OnChange（trace 校验）
    let _ = comp_set(&mgr, tid, &OPENCLOSE, 0);
    pump_for(120);
    let _ = comp_set(&mgr, tid, &OPENCLOSE, 1);
    pump_for(120);

    let a2 = unsafe { tip.Activate(tm, tid) };
    check!("reactivate", a2.is_ok(), "{a2:?}");
    // 模拟 TSF 重新激活后的焦点通知：SetFocus(None) → dm1，触发 OnSetFocus 重绑与模式写回
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(100);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(150);
    let oc2 = comp_get(&mgr, &OPENCLOSE);
    let conv3 = comp_get(&mgr, &CONVERSION);
    let trad3 = comp_get(&mgr, &TRAD);
    check!(
        "reactivate_defaults",
        oc2 == Some(1) && conv3.is_some_and(|v| (v & 0x409) == 0x401) && trad3 == Some(0),
        "oc={oc2:?} conv={conv3:?} trad={trad3:?}"
    );
    let _ = comp_set(&mgr, tid, &OPENCLOSE, 0);
    pump_for(120);
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(120);
    let t6 = store_text(store1);
    check!("relisten_en", t6 == "你好你好就你好", "text1={t6:?}");
    let _ = comp_set(&mgr, tid, &OPENCLOSE, 1);
    pump_for(120);
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(120);
    let t7 = store_text(store1);
    check!("relisten_cn", t7 == "你好你好就你好你好", "text1={t7:?}");

    // G) 焦点切换：新文档管理器 dm2 独立接收输入；失焦（SetFocus(None) → TSF 空 dm）后切回 dm1 仍可用
    let (ts2, inner2) = TestStore::new(top);
    let store2: ITextStoreACP = ts2.into();
    let unk2: IUnknown = match store2.cast() {
        Ok(u) => u,
        Err(e) => {
            println!("ERROR: t22 store2 cast IUnknown: {e}");
            return 2;
        }
    };
    let dm2: ITfDocumentMgr = match unsafe { tm.CreateDocumentMgr() } {
        Ok(d) => d,
        Err(e) => {
            println!("ERROR: t22 CreateDocumentMgr(dm2): {e}");
            return 2;
        }
    };
    let mut ctx2_opt: Option<ITfContext> = None;
    let mut ec2: u32 = 0;
    unsafe { dm2.CreateContext(tid, 0, &unk2, &mut ctx2_opt, &mut ec2) }.ok();
    let Some(ctx2) = ctx2_opt else {
        println!("ERROR: t22 CreateContext(dm2) 未返回上下文");
        return 2;
    };
    unsafe { dm2.Push(&ctx2) }.ok();
    unsafe { tm.SetFocus(&dm2) }.ok();
    pump_for(200);
    let before1 = store_text(store1);
    type_direct_keys(ks, &ctx2, "wqiy vbg ");
    pump_for(150);
    let t_store2 = store_text(&inner2);
    let t_store1 = store_text(store1);
    check!(
        "focus_dm2_typing",
        t_store2 == "你好" && t_store1 == before1,
        "store1={t_store1:?} store2={t_store2:?}"
    );

    unsafe { tm.SetFocus(None) }.ok();
    pump_for(150);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(200);
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(150);
    let t8 = store_text(store1);
    check!(
        "focus_back_dm1",
        t8 == "你好你好就你好你好你好",
        "store1={t8:?}"
    );

    // G2) 组合中切换焦点：TSF 先回调 OnCompositionTerminated；T2.4 用 ecWrite 把组合串写回首选
    //     （wqi → 你，不丢字）并清显示属性、清空缓冲；切回后按空格不提交残留。
    type_direct_keys(ks, ctx1, "wqi");
    pump_for(120);
    let mid = store_text(store1);
    check!(
        "mid_composition_text",
        mid.ends_with("wqi"),
        "store1={mid:?}"
    );
    unsafe { tm.SetFocus(&dm2) }.ok();
    pump_for(250);
    let after_switch = store_text(store1);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(250);
    type_direct_keys(ks, ctx1, " ");
    pump_for(150);
    let after_space = store_text(store1);
    let base = mid.strip_suffix("wqi").unwrap_or(&mid).to_string();
    let want_committed = format!("{base}你");
    check!(
        "focus_mid_composition_commit_first",
        after_space == after_switch && after_switch == want_committed,
        "mid={mid:?} after_switch={after_switch:?} after_space={after_space:?} want={want_committed:?}"
    );
    type_direct_keys(ks, ctx1, "wqiy vbg ");
    pump_for(150);
    let after_retype = store_text(store1);
    check!(
        "typing_after_mid_reset",
        after_retype == format!("{want_committed}你好"),
        "store1={after_retype:?}"
    );

    // H) 清理：停用
    let d3 = unsafe { tip.Deactivate() };
    check!("deactivate_end", d3.is_ok(), "{d3:?}");

    println!("t22.summary pass={pass} fail={fail}");
    println!("RESULT={}", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 {
        0
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// T2.3 自测（`--test t23`，store + direct）：按键管线
// ---------------------------------------------------------------------------

/// 直连驱动的按键管线测试器：按真实 TSF 门控发送（OnTestKeyDown 为 TRUE 才 OnKeyDown，
/// OnTestKeyUp 为 TRUE 才 OnKeyUp），统计 Test/Exec 不一致次数。
struct T23Drive<'a> {
    ks: &'a ITfKeyEventSink,
    ctx: &'a ITfContext,
    mismatches: usize,
    downs: usize,
    eaten: usize,
}

impl<'a> T23Drive<'a> {
    fn new(ks: &'a ITfKeyEventSink, ctx: &'a ITfContext) -> Self {
        Self {
            ks,
            ctx,
            mismatches: 0,
            downs: 0,
            eaten: 0,
        }
    }

    fn scan(vk: u16) -> u16 {
        (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xff) as u16
    }

    fn lp_down(vk: u16, repeat: bool) -> isize {
        let mut v = 1isize | ((Self::scan(vk) as isize) << 16);
        if repeat {
            v |= 1 << 30;
        }
        v
    }

    fn lp_up(vk: u16) -> isize {
        0xC000_0001u32 as isize | ((Self::scan(vk) as isize) << 16)
    }

    fn key_down(&mut self, vk: u16, repeat: bool) -> bool {
        let lp = LPARAM(Self::lp_down(vk, repeat));
        let test = unsafe { self.ks.OnTestKeyDown(self.ctx, WPARAM(vk as usize), lp) }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if test {
            let eaten = unsafe { self.ks.OnKeyDown(self.ctx, WPARAM(vk as usize), lp) }
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if !eaten {
                self.mismatches += 1;
                println!("t23.mismatch down vk=0x{vk:02x} test=true exec=false");
            }
            self.eaten += 1;
        }
        self.downs += 1;
        unsafe { pump_messages() };
        test
    }

    fn key_up(&mut self, vk: u16) -> bool {
        let lp = LPARAM(Self::lp_up(vk));
        let test = unsafe { self.ks.OnTestKeyUp(self.ctx, WPARAM(vk as usize), lp) }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if test {
            let eaten = unsafe { self.ks.OnKeyUp(self.ctx, WPARAM(vk as usize), lp) }
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if !eaten {
                self.mismatches += 1;
                println!("t23.mismatch up vk=0x{vk:02x} test=true exec=false");
            }
        }
        unsafe { pump_messages() };
        test
    }

    /// 单击（down + up），返回按下是否被消费。
    fn press(&mut self, vk: u16) -> bool {
        let d = self.key_down(vk, false);
        self.key_up(vk);
        d
    }

    /// 长按重复（lParam bit30）按下 + 抬起。
    fn press_repeat(&mut self, vk: u16) -> bool {
        let d = self.key_down(vk, true);
        self.key_up(vk);
        d
    }

    /// 修饰键单按（down + up），返回抬起（单按事件）是否被消费。
    fn tap(&mut self, mod_vk: u16) -> bool {
        self.key_down(mod_vk, false);
        self.key_up(mod_vk)
    }

    /// 组合键：按下修饰键 → 按普通键（down+up）→ 松开修饰键；返回普通键按下是否被消费。
    fn chord(&mut self, mod_vk: u16, key_vk: u16) -> bool {
        self.key_down(mod_vk, false);
        let eaten = self.press(key_vk);
        let _ = self.key_up(mod_vk);
        eaten
    }

    /// 逐键发送 spec，返回被消费（OnTestKeyDown 为 TRUE）的按键数。
    fn type_spec(&mut self, spec: &str) -> usize {
        let keys = match parse_keys(spec) {
            Ok(k) => k,
            Err(_) => return 0,
        };
        let mut eaten = 0usize;
        for vk in keys {
            if self.press(vk) {
                eaten += 1;
            }
        }
        eaten
    }
}

fn run_t23(h: &T22Host<'_>) -> i32 {
    let T22Host {
        tm,
        tid,
        top: _top,
        dm1,
        ctx1,
        store1,
        tip: _tip,
        ks,
    } = *h;
    let mut pass = 0usize;
    let mut fail = 0usize;
    macro_rules! check {
        ($name:expr, $cond:expr, $($arg:tt)*) => {{
            let ok = $cond;
            if ok {
                pass += 1;
            } else {
                fail += 1;
            }
            println!(
                "t23.{}={} {}",
                $name,
                if ok { "ok" } else { "FAIL" },
                format_args!($($arg)*)
            );
        }};
    }
    let mgr: ITfCompartmentMgr = match tm.cast() {
        Ok(m) => m,
        Err(e) => {
            println!("ERROR: --test t23 QI ITfCompartmentMgr: {e}");
            return 2;
        }
    };
    const VK_LCTRL: u16 = 0xA2;
    const VK_RCTRL: u16 = 0xA3;
    const VK_LSHIFT: u16 = 0xA0;
    const VK_PLUS: u16 = VK_OEM_PLUS.0;
    const VK_COMMA: u16 = VK_OEM_COMMA.0;
    const VK_PERIOD: u16 = VK_OEM_PERIOD.0;
    const VK_ESC: u16 = VK_ESCAPE.0;
    const VK_ENTER: u16 = VK_RETURN.0;
    const VK_BKSP: u16 = VK_BACK.0;
    const VK_TABK: u16 = VK_TAB.0;
    const VK_SP: u16 = VK_SPACE.0;
    const VK_LEFT: u16 = 0x25;
    const OPENCLOSE: GUID = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;
    const CONVERSION: GUID = GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION;
    const TRAD: GUID = GUID_COMPARTMENT_PP_TRADITIONAL;

    // 与 t22 相同：先切空 dm 再回 dm1，强制 TSF 走一次完整焦点切换（绑定编辑 sink + 写回模式）。
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(150);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(150);

    let oc0 = comp_get(&mgr, &OPENCLOSE);
    let conv0 = comp_get(&mgr, &CONVERSION);
    let trad0 = comp_get(&mgr, &TRAD);
    println!("t23.init openclose={oc0:?} conversion={conv0:?} traditional={trad0:?}");
    check!(
        "init_modes",
        oc0 == Some(1) && conv0.is_some_and(|v| (v & 0x409) == 0x401) && trad0 == Some(0),
        "oc={oc0:?} conv={conv0:?} trad={trad0:?}"
    );

    let mut d = T23Drive::new(ks, ctx1);
    let mut expected = String::new();

    // 1) 全码 + 空格：wqiy → 你
    let n = d.type_spec("wqiy ");
    pump_for(20);
    expected.push('你');
    check!(
        "type_full_code",
        n == 5 && store_text(store1) == expected,
        "keys={n} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 2) 连续两词：wqiy vbg → 你好（两次组合提交）
    d.type_spec("wqiy vbg ");
    pump_for(20);
    expected.push_str("你好");
    check!(
        "type_two_words",
        store_text(store1) == expected,
        "text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 3) 二级简码：wq + 空格 → 你
    d.type_spec("wq ");
    pump_for(20);
    expected.push('你');
    check!(
        "type_jian2",
        store_text(store1) == expected,
        "text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 4) 组合内退格：wqiy + 退格 → wqi，空格 → 你
    d.type_spec("wqiy");
    d.press(VK_BKSP);
    d.press(VK_SP);
    pump_for(20);
    expected.push('你');
    check!(
        "backspace_in_composition",
        store_text(store1) == expected,
        "text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 5) 数字选词：wq + 2 → 您（当前页第 2 项）
    d.type_spec("wq");
    let eaten2 = d.press(0x32);
    pump_for(20);
    expected.push('您');
    check!(
        "digit_select",
        eaten2 && store_text(store1) == expected,
        "eaten={eaten2} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 6) 数字超出当前页（每页 8 条）：wq + 9 不消费、组合保持；随后空格 → 你
    d.type_spec("wq");
    let eaten9 = d.press(0x39);
    pump_for(20);
    let text_mid = store_text(store1);
    let kept = text_mid == format!("{expected}wq");
    d.press(VK_SP);
    pump_for(20);
    expected.push('你');
    check!(
        "digit_out_of_page_passes",
        !eaten9 && kept && store_text(store1) == expected,
        "eaten9={eaten9} mid={text_mid:?} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 7) 翻页：wq + '=' 到第 2 页 + 空格 → 爷（当前候选序；旧基线曾为仰）
    d.type_spec("wq");
    let pg = d.press(VK_PLUS);
    d.press(VK_SP);
    pump_for(20);
    expected.push('爷');
    check!(
        "page_flip_then_commit",
        pg && store_text(store1) == expected,
        "pg={pg} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 8) 组合中标点自动上屏：wqiy + ',' → 你，
    d.type_spec("wqiy");
    let pc = d.press(VK_COMMA);
    pump_for(20);
    expected.push_str("你，");
    check!(
        "punct_auto_commit",
        pc && store_text(store1) == expected,
        "eaten={pc} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 9) 空闲中文标点：',' → ， ； '.' → 。（Shift+9 自动配对与 caret_back 见 21b）
    let c1 = d.press(VK_COMMA);
    pump_for(20);
    expected.push('，');
    let c2 = d.press(VK_PERIOD);
    pump_for(20);
    expected.push('。');
    check!(
        "idle_puncts",
        c1 && c2 && store_text(store1) == expected,
        "c1={c1} c2={c2} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 10) 数字后「。」→「.」（空闲数字直通但引擎仍观察 last_digit）：5 然后 '.' → .
    let e5 = d.press(0x35);
    let e_dot = d.press(VK_PERIOD);
    pump_for(20);
    expected.push('.');
    check!(
        "digit_then_period_as_dot",
        !e5 && e_dot && store_text(store1) == expected,
        "e5={e5} e_dot={e_dot} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 11) Esc 取消 / Enter 取消 / Tab 上屏原码
    let base = expected.clone();
    d.type_spec("wqiy");
    let composed = store_text(store1); // 组合中：文档显示组合串
    let esc = d.press(VK_ESC);
    pump_for(20);
    let after_esc = store_text(store1);
    d.type_spec("wq");
    let enter = d.press(VK_ENTER);
    pump_for(20);
    let after_enter = store_text(store1);
    d.type_spec("wq");
    let tab = d.press(VK_TABK);
    pump_for(20);
    expected.push_str("wq");
    check!(
        "esc_enter_tab",
        esc && enter
            && tab
            && composed == format!("{base}wqiy")
            && after_esc == base
            && after_enter == base
            && store_text(store1) == expected,
        "composed={composed:?} esc={after_esc:?} enter={after_enter:?} text={:?}",
        store_text(store1)
    );

    // 12) 长按重复（lParam bit30）：w 后重复 q 同首次；空格 → 你
    d.press(0x57);
    let rep = d.press_repeat(0x51);
    d.press(VK_SP);
    pump_for(20);
    expected.push('你');
    check!(
        "repeat_key_same_as_first",
        rep && store_text(store1) == expected,
        "rep={rep} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 13) Shift+字母：Shift 按住按 w 进组合（小写）→ 继续 qiy + 空格 → 你；Shift 抬起不切换模式
    d.key_down(VK_LSHIFT, false);
    let sw = d.press(0x57);
    d.key_up(VK_LSHIFT);
    d.type_spec("qiy ");
    pump_for(20);
    expected.push('你');
    check!(
        "shift_letter_then_commit",
        sw && store_text(store1) == expected && comp_get(&mgr, &OPENCLOSE) == Some(1),
        "sw={sw} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 14) 其它直通键（方向键空闲）
    let left = d.press(VK_LEFT);
    check!(
        "idle_arrow_passes",
        !left && store_text(store1) == expected,
        "left={left}"
    );

    // 15) CtrlLeft 单按：切英文（OPENCLOSE=0）；英文态字母/空格全部放行不产生文本
    let tap1 = d.tap(VK_LCTRL);
    pump_for(150);
    let oc_en = comp_get(&mgr, &OPENCLOSE);
    let en_keys = d.type_spec("wqiy ");
    pump_for(20);
    let en_text_ok = store_text(store1) == expected;
    check!(
        "ctrl_tap_to_english",
        tap1 && oc_en == Some(0) && en_keys == 0 && en_text_ok,
        "tap_eaten={tap1} oc={oc_en:?} en_keys={en_keys} text={:?}",
        store_text(store1)
    );

    // 16) CtrlLeft 再单按切回中文（OPENCLOSE=1），继续可输入
    let tap2 = d.tap(VK_LCTRL);
    pump_for(150);
    let oc_cn = comp_get(&mgr, &OPENCLOSE);
    d.type_spec("wq ");
    pump_for(20);
    expected.push('你');
    check!(
        "ctrl_tap_back_to_chinese",
        tap2 && oc_cn == Some(1) && store_text(store1) == expected,
        "tap_eaten={tap2} oc={oc_cn:?} text={:?} expect={expected:?}",
        store_text(store1)
    );

    // 17) CtrlRight 单按不切中英（默认 toggle_mode_key=ctrl_left）
    let tap_r = d.tap(VK_RCTRL);
    pump_for(120);
    check!(
        "ctrl_right_tap_no_toggle",
        !tap_r && comp_get(&mgr, &OPENCLOSE) == Some(1),
        "tap_eaten={tap_r} oc={:?}",
        comp_get(&mgr, &OPENCLOSE)
    );

    // 18) Ctrl+字母 组合：不消费、不启动组合、不切中英（单按候选被组合取消）
    let comb = d.chord(VK_LCTRL, 0x43); // Ctrl+C
    pump_for(120);
    check!(
        "ctrl_letter_combo_passes",
        !comb && store_text(store1) == expected && comp_get(&mgr, &OPENCLOSE) == Some(1),
        "eaten={comb} text={:?} oc={:?}",
        store_text(store1),
        comp_get(&mgr, &OPENCLOSE)
    );

    // 19) Ctrl+. 弦：切中文标点（CONVERSION SYMBOL 位翻转），再按切回
    let dot1 = d.chord(VK_LCTRL, VK_PERIOD);
    pump_for(120);
    let conv_no_sym = comp_get(&mgr, &CONVERSION);
    let dot2 = d.chord(VK_LCTRL, VK_PERIOD);
    pump_for(120);
    let conv_sym = comp_get(&mgr, &CONVERSION);
    check!(
        "ctrl_dot_toggles_punct",
        dot1 && dot2
            && conv_no_sym.is_some_and(|v| (v & 0x409) == 0x001)
            && conv_sym.is_some_and(|v| (v & 0x409) == 0x401),
        "eaten={dot1}/{dot2} conv1={conv_no_sym:?} conv2={conv_sym:?}"
    );

    // 20) Shift+Space 切全/半角：CONVERSION FULLSHAPE 位置位/复位；不切中英
    let fs1 = d.chord(VK_LSHIFT, VK_SP);
    pump_for(120);
    let conv_full = comp_get(&mgr, &CONVERSION);
    let oc_after_fs = comp_get(&mgr, &OPENCLOSE);
    let fs2 = d.chord(VK_LSHIFT, VK_SP);
    pump_for(120);
    let conv_half = comp_get(&mgr, &CONVERSION);
    check!(
        "shift_space_toggles_fullshape",
        fs1 && fs2
            && conv_full.is_some_and(|v| (v & 0x409) == 0x409)
            && conv_half.is_some_and(|v| (v & 0x409) == 0x401)
            && oc_after_fs == Some(1),
        "eaten={fs1}/{fs2} full={conv_full:?} half={conv_half:?} oc={oc_after_fs:?}"
    );

    // 21) 全角态空闲空格输出全角空格 U+3000
    d.chord(VK_LSHIFT, VK_SP);
    pump_for(120);
    let fw_text_ok = comp_get(&mgr, &CONVERSION).is_some_and(|v| (v & 0x409) == 0x409);
    d.press(VK_SP);
    pump_for(20);
    expected.push('\u{3000}');
    let fw_space_ok = store_text(store1) == expected;
    d.chord(VK_LSHIFT, VK_SP);
    pump_for(120);
    check!(
        "fullwidth_space_commit",
        fw_text_ok
            && fw_space_ok
            && comp_get(&mgr, &CONVERSION).is_some_and(|v| (v & 0x409) == 0x401),
        "full={fw_text_ok} text={:?} expect={expected:?} conv={:?}",
        store_text(store1),
        comp_get(&mgr, &CONVERSION)
    );

    // 21b) T2.4 caret_back：空闲 Shift+9 → （） 光标落在括号间；输入落在括号内；
    //      组合中标点自动上屏（wqiy + ( → 你（））同样回退光标
    let base_len = expected.encode_utf16().count() as i32;
    let c_pair = d.chord(VK_LSHIFT, 0x39);
    pump_for(20);
    let want_pair = format!("{expected}（）");
    let sel_pair = {
        let b = store1.borrow();
        b.sel_start == base_len + 1 && b.sel_end == base_len + 1
    };
    check!(
        "caret_back_idle_pair",
        c_pair && store_text(store1) == want_pair && sel_pair,
        "eaten={c_pair} text={:?} expect={want_pair:?} sel=({},{})",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    d.type_spec("wqiy ");
    pump_for(20);
    let want_in = format!("{expected}（你）");
    let sel_in = {
        let b = store1.borrow();
        b.sel_start == base_len + 2 && b.sel_end == base_len + 2
    };
    check!(
        "caret_back_type_inside",
        store_text(store1) == want_in && sel_in,
        "text={:?} expect={want_in:?} sel=({},{})",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    let moved_end = t24::set_caret_end(ctx1, tid);
    pump_for(20);
    let len_in = want_in.encode_utf16().count() as i32;
    let sel_end_ok = {
        let b = store1.borrow();
        b.sel_start == len_in && b.sel_end == len_in
    };
    check!(
        "caret_end_helper",
        moved_end && sel_end_ok,
        "moved={moved_end} sel=({},{}) end={len_in}",
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    d.type_spec("wqiy");
    d.chord(VK_LSHIFT, 0x39);
    pump_for(20);
    let want_commit = format!("{want_in}你（）");
    let pos_c = want_commit.encode_utf16().count() as i32 - 1;
    let sel_c = {
        let b = store1.borrow();
        b.sel_start == pos_c && b.sel_end == pos_c
    };
    check!(
        "caret_back_on_commit_punct",
        store_text(store1) == want_commit && sel_c,
        "text={:?} expect={want_commit:?} sel=({},{}) want={pos_c}",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    d.type_spec("vbg ");
    pump_for(20);
    let want_final = format!("{want_in}你（好）");
    let pos_f = want_final.encode_utf16().count() as i32 - 1;
    let sel_f = {
        let b = store1.borrow();
        b.sel_start == pos_f && b.sel_end == pos_f
    };
    check!(
        "caret_back_composition_inside",
        store_text(store1) == want_final && sel_f,
        "text={:?} expect={want_final:?} sel=({},{})",
        store_text(store1),
        store1.borrow().sel_start,
        store1.borrow().sel_end
    );
    expected = want_final;

    // 22) Test/Exec 一致性总校验
    check!(
        "test_exec_consistent",
        d.mismatches == 0 && d.downs >= 90 && d.eaten >= 45,
        "mismatches={} downs={} eaten={}",
        d.mismatches,
        d.downs,
        d.eaten
    );

    // 23) 最终文本完全一致
    let final_text = store_text(store1);
    check!(
        "final_text",
        final_text == expected,
        "text={final_text:?} expect={expected:?} len={}",
        expected.chars().count()
    );

    println!(
        "t23.summary pass={pass} fail={fail} mismatches={} downs={} eaten={}",
        d.mismatches, d.downs, d.eaten
    );
    println!(
        "RESULT={}",
        if fail == 0 && d.mismatches == 0 {
            "PASS"
        } else {
            "FAIL"
        }
    );
    if fail == 0 && d.mismatches == 0 {
        0
    } else {
        1
    }
}

/// T4.4/T4.5 基准隔离：把当前线程（进程）键盘布局切到 en-US（00000409）。
///
/// 见 [`run`] 开头说明；`ActivateProfile` 后也需调用一次以撤销其切到 zh-CN 的副作用。
fn activate_isolated_layout() {
    if let Ok(hkl) = unsafe { LoadKeyboardLayoutW(w!("00000409"), KLF_NOTELLSHELL) } {
        let _ = unsafe { ActivateKeyboardLayout(hkl, KLF_SETFORPROCESS) };
    }
}

fn run(args: Args) -> i32 {
    // T4.4/T4.5 基准隔离：**必须在创建宿主窗口之前**把线程键盘布局切到 en-US（00000409）。
    // 窗口创建时若线程布局为中文，宿主机默认 IME 可能被 IMM32 载入本进程，
    // 引入额外句柄、内存与每键延迟，且随用户当前输入法状态漂移，污染资源/延迟基准。
    // 直连通道与 ActivateProfile 不依赖线程 HKL。
    let bench_iso =
        args.host == HostKind::Store && matches!(args.test.as_deref(), Some("t44" | "t45"));
    if bench_iso {
        activate_isolated_layout();
    }
    let (top, edit) = match unsafe { create_host_window(args.host) } {
        Ok(v) => v,
        Err(e) => {
            eprintln!("HOST_INIT_FAIL: {e}");
            return 2;
        }
    };
    println!("host={}", args.host.label());

    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let com_ok = com.is_ok();

    let mut exit = 2;
    let result = (|| -> Result<i32, String> {
        let tm: ITfThreadMgr =
            unsafe { CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance(ITfThreadMgr): {e}"))?;
        let tid = unsafe { tm.Activate() }.map_err(|e| format!("ITfThreadMgr::Activate: {e}"))?;
        println!("tid={tid}");
        println!("thread_id={}", unsafe { GetCurrentThreadId() });
        let km: ITfKeystrokeMgr = tm.cast().map_err(|e| format!("QI ITfKeystrokeMgr: {e}"))?;

        // T4.4/T4.5 基准隔离见 [`activate_isolated_layout`]（必须在建窗前调用）。
        let bench_iso = args.host == HostKind::Store
            && matches!(args.test.as_deref(), Some("t44" | "t45"))
            && matches!(args.inject, InjectMode::Auto | InjectMode::Direct);

        if args.host == HostKind::Store {
            // ---- store 宿主：自建文档管理器 + 上下文（TSF 自定义控件流程）----
            // 直连通道：先用本线程的 tid 激活一份自己的 TIP 实例（key sink 暂未被 TSF 其它实例占用），
            // 之后由 host 直接调用它的 ITfKeyEventSink::OnKeyDown（不依赖硬件输入队列）。
            let t44_on = args.test.as_deref() == Some("t44");
            if t44_on {
                crate::procstat::print_stage("pre_dll");
            }
            let mut direct = None;
            if matches!(args.inject, InjectMode::Auto | InjectMode::Direct) {
                // 必须在 SetFocus/ActivateProfile 触发 TSF 自动激活之前完成，否则 tid 校验失败。
                let t_act = Instant::now();
                match create_direct(&tm, tid) {
                    Ok(s) => {
                        direct = Some(s);
                        println!("direct_ready=true");
                    }
                    Err(e) => println!("direct_init_error={e}"),
                }
                if t44_on {
                    println!("t44.activate_us={}", t_act.elapsed().as_micros());
                    crate::procstat::print_stage("post_activate");
                }
            }
            let (ts, inner) = TestStore::new(top);
            let store_acp: ITextStoreACP = ts.into();
            let unk: IUnknown = store_acp
                .cast()
                .map_err(|e| format!("store cast IUnknown: {e}"))?;
            let dm: ITfDocumentMgr = unsafe { tm.CreateDocumentMgr() }
                .map_err(|e| format!("ITfThreadMgr::CreateDocumentMgr: {e}"))?;
            let mut ctx_opt: Option<ITfContext> = None;
            let mut ec: u32 = 0;
            unsafe { dm.CreateContext(tid, 0, &unk, &mut ctx_opt, &mut ec) }
                .map_err(|e| format!("ITfDocumentMgr::CreateContext: {e}"))?;
            let ctx = ctx_opt.ok_or_else(|| "CreateContext 未返回上下文".to_string())?;
            println!("edit_cookie={ec}");
            unsafe { dm.Push(&ctx) }.map_err(|e| format!("ITfDocumentMgr::Push: {e}"))?;
            // T2.9：t22/t23/t26 依赖 compartment 焦点事件；实测当本进程窗口不在前台时，TSF 对
            // `SetFocus(&dm)` 只回调 OnInitDocumentMgr/OnPushContext、不派发 OnSetFocus（与系统当前
            // 默认输入法是否为非本 TIP 相关），外部切中英/标点等 OnChange 被 `ignored (no focus)`。
            // 桌面可用时把测试宿主短暂带到前台即可稳定派发；锁屏/前台被拒时保持原样（不致命）。
            if matches!(args.test.as_deref(), Some("t22" | "t23" | "t26")) {
                let fg = ensure_foreground(top, top);
                println!("store_host_foreground={fg}");
                pump_for(80);
            }
            unsafe { tm.SetFocus(&dm) }.map_err(|e| format!("ITfThreadMgr::SetFocus: {e}"))?;
            println!("focus_set=true");

            if let Some(t) = args.test.as_deref() {
                if !matches!(
                    t,
                    "t22"
                        | "t23"
                        | "t24"
                        | "t26"
                        | "t27"
                        | "t28"
                        | "t30"
                        | "t35"
                        | "t36"
                        | "t44"
                        | "t45"
                        | "t30-helper"
                ) {
                    return Err(format!(
                        "未知 --test 名称: {t}（仅支持 t22/t23/t24/t26/t27/t28/t30/t35/t36/t44/t45/t30-helper）"
                    ));
                }
                let Some((tip, ks)) = direct.as_ref() else {
                    return Err(format!("--test {t} 需要 --inject direct（直连通道）"));
                };
                // 让 TSF 线程真正激活本输入法 profile：部分系统状态下（当前键盘布局不是本输入法）
                // 直连实例收不到 OnSetFocus，激活 profile 后焦点/compartment 事件才完整。
                let _mgr = activate_profile(args.profile)?;
                if bench_iso {
                    // `ActivateProfile` 把线程 HKL 切到 zh-CN；立即切回 en-US，避免泵消息/焦点事件时
                    // IMM32 加载中文默认 IME。
                    activate_isolated_layout();
                }
                pump_for(200);
                let h = T22Host {
                    tm: &tm,
                    tid,
                    top,
                    dm1: &dm,
                    ctx1: &ctx,
                    store1: &inner,
                    tip,
                    ks,
                };
                return Ok(match t {
                    "t22" => run_t22(&h),
                    "t23" => run_t23(&h),
                    "t26" => t26::run_t26(&h),
                    "t27" => t27::run_t27(&h),
                    "t28" => t28::run_t28(&h),
                    "t30" => t30::run_t30(&h),
                    "t35" => t35::run_t35(&h),
                    "t36" => t36::run_t36(&h),
                    "t44" => t44::run_t44(&h),
                    "t45" => t45::run_t45(&h),
                    "t30-helper" => t30::run_helper(&h),
                    _ => t24::run_t24(&h),
                });
            }

            let _mgr = activate_profile(args.profile)?;

            let mode = match args.inject {
                InjectMode::Auto if direct.is_some() => InjectMode::Direct,
                other => other,
            };
            let mut inj = Injector {
                mode,
                is_store: true,
                top,
                edit,
                km: Some(km),
                tm: Some(tm),
                tid,
                ctx: Some(ctx),
                direct,
                wv: None,
            };
            let (sent, mode_label) = drive_keys(&args, &mut inj);
            std::thread::sleep(Duration::from_millis(60));
            let text = String::from_utf16_lossy(&inner.borrow().text);
            let pass = print_text(&args, &text, sent, mode_label);
            return Ok(if pass { 0 } else { 1 });
        }

        // ---- 真实控件宿主（EDIT / RichEdit / WebView2）----
        // WebView2（T0.6b）：先起环境+控制器+页面（等待 DOM 就绪），再切 profile/抢前台发键。
        let wv = if args.host == HostKind::WebView2 {
            let udf = std::env::temp_dir().join("pp_tsf_host_wv2");
            let _ = std::fs::create_dir_all(&udf);
            let w = webview2::WebView2::create(top, &udf)
                .map_err(|e| format!("webview2 初始化失败: {e}"))?;
            w.navigate_and_wait()
                .map_err(|e| format!("webview2 页面载入失败: {e}"))?;
            println!("webview2_ready=true");
            if !w.version.is_empty() {
                println!("webview2_version={}", w.version);
            }
            if !w.browser_args.is_empty() {
                println!("webview2_args={}", w.browser_args);
            }
            Some(w)
        } else {
            None
        };

        let _mgr = activate_profile(args.profile)?;

        let (foreground_ok, focus_ok) = match &wv {
            Some(w) => {
                let fg = w.refocus();
                (fg, fg)
            }
            None => {
                let fg = ensure_foreground(top, edit);
                let f = unsafe { GetFocus() == edit };
                (fg, f)
            }
        };
        println!("focus_ok={focus_ok}");
        println!("foreground_ok={foreground_ok}");

        let mut inj = Injector {
            mode: args.inject,
            is_store: false,
            top,
            edit,
            km: Some(km),
            tm: None,
            tid: 0,
            ctx: None,
            direct: None,
            wv: wv.clone(),
        };
        // 诊断（`PP_WV2_FOCUS_CYCLE=1`）：发键前先在页面里 blur → focus 一次，模拟 Chromium
        // 文本域失焦/重新聚焦（T2.2 排查宿主重置线程 compartment 的行为，见 docs/tsf-notes.md §11）。
        if let Some(w) = &wv {
            if std::env::var("PP_WV2_FOCUS_CYCLE").is_ok() {
                let _ = w.eval("document.getElementById('pp').blur()");
                std::thread::sleep(Duration::from_millis(150));
                let _ = w.refocus();
                let _ = w.eval("document.getElementById('pp').focus()");
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let (sent, mode_label) = drive_keys(&args, &mut inj);
        if args.linger_ms > 0 {
            // 供外部脚本截图/检查候选窗：保持窗口与组合状态。
            let until = Instant::now() + Duration::from_millis(args.linger_ms);
            while Instant::now() < until {
                unsafe { pump_messages() };
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        std::thread::sleep(Duration::from_millis(60));
        let text = match &wv {
            Some(w) => w
                .read_text()
                .map_err(|e| format!("webview2 读文本失败: {e}"))?,
            None => read_text(edit),
        };
        let pass = print_text(&args, &text, sent, mode_label);

        let mut title = vec![0u16; 256];
        let n = unsafe { GetWindowTextW(top, &mut title) };
        title.truncate(n.max(0) as usize);
        println!("foreground_is_host={}", unsafe {
            GetForegroundWindow() == top
        });
        println!("window_title={}", String::from_utf16_lossy(&title));
        Ok(if pass { 0 } else { 1 })
    })();

    match result {
        Ok(code) => exit = code,
        Err(e) => eprintln!("ERROR: {e}"),
    }

    unsafe {
        let _ = DestroyWindow(top);
    }
    if com_ok {
        unsafe { CoUninitialize() };
    }
    exit
}

fn main() {
    // 按显示器 DPI 感知（PMv2）：真实宿主（记事本 / Chrome / Word）均为 DPI 感知。
    // 若进程不声明感知，150% 缩放下会被 DWM 按位图拉伸（96 dpi 布局 ×1.5 模糊放大），
    // 宿主窗口与输入法候选窗都拿不到原生高 DPI 渲染（T0.7 实测：nihao 候选窗 683×84 插值色
    // vs 感知后 608×87 清晰原生色）。设置失败（如兼容层已预设）不致命，继续运行。
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    // 自动配对光标修正：真实窗口宿主/矩阵（Edit/RichEdit/WebView2）走合成 VK_LEFT；
    // store TestStore 直连自测继续走 TSF 选区回退（由 pp-tsf 的 test-overrides 开关读取）。
    if args.host == HostKind::Store || (args.test.is_some() && !args.matrix) {
        std::env::set_var("PP_TSF_SYNTH_LEFT", "0");
    } else {
        std::env::remove_var("PP_TSF_SYNTH_LEFT");
    }
    // T2.5 候选窗渲染器自测独立于 TSF（不创建宿主窗口/不连 TSF），在 run() 之前直接执行。
    if args.test.as_deref() == Some("t25") {
        std::process::exit(t25::run_t25());
    }
    // T2.10 保存中强杀测试的写盘 writer 子进程（独立于 TSF；由 t30 父进程启动并强杀）。
    if args.test.as_deref() == Some("t30-writer") {
        std::process::exit(t30::run_writer());
    }
    // T2.7 配置隔离：测试宿主进程默认指向临时配置文件（不读写真实 %APPDATA% 配置），
    // 避免宿主机上的用户配置（字号/候选数/状态条等）让自测与 e2e 结果不确定。
    if std::env::var_os("PP_CONFIG_PATH").is_none() {
        let p = std::env::temp_dir().join(format!("pp_tsf_host_cfg_{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&p);
        // M-16：自测默认从中文初始模式开始（产品默认 initial_mode=english 是用户配置默认，
        // 自测用例假定中文组字；此前 t22/t23/t24/t26 等 7 项因空配置全失败）。
        // L-10：--keys store 免桌面按键矩阵（args.test=None）同样需要中文初始态，否则产品默认
        // initial_mode=english 下 text 为空，全部 store 用例失败。
        if args.test.is_none()
            || matches!(
                args.test.as_deref(),
                Some("t22" | "t23" | "t24" | "t26" | "t28" | "t30" | "t35" | "t36" | "t44" | "t45")
            )
        {
            let _ = std::fs::write(&p, "# test config\n[input]\ninitial_mode = chinese\n");
        }
        if args.test.as_deref() == Some("t27") {
            // L-10：t27 也假设中文初始态（旧产品默认 chinese；现产品默认 english 需显式写入）。
            let _ = std::fs::write(
                &p,
                "# T2.7 test config\n[statusbar]\nshow = false\n[input]\ninitial_mode = chinese\n",
            );
        }
        if matches!(args.test.as_deref(), Some("t28" | "t44" | "t45")) {
            // T2.8：初始混输开启（默认值也如此）；外部写入/重载场景会改此文件。
            let _ = std::fs::write(
                &p,
                "# T2.8 test config\n[input]\nmixed_pinyin = true\ninitial_mode = chinese\n",
            );
        }
        if args.matrix {
            // 动态调频会在用例间改变同码候选顺序（如 page-next 选中「仰」后影响后续 wq' 第三候选），
            // 矩阵用例验证基础按键语义 → 关闭动态调频保持确定性；其独立行为由单测/t28 覆盖。
            let _ = std::fs::write(
                &p,
                "# T2.9 matrix config\n[input]\nmixed_pinyin = true\ndynamic_freq = false\n",
            );
        }
        if args.test.as_deref() == Some("t30") {
            // T2.10：混输 + 自动造词开启（t30 场景需要自动造词生成用户词）。
            let _ = std::fs::write(
                &p,
                "# T2.10 test config\n[input]\nmixed_pinyin = true\nauto_phrase = true\ninitial_mode = chinese\n",
            );
        }
        if args.test.as_deref() == Some("t35") {
            // T3.5：状态条显示 + 默认中文标点/半角/自动配对/数字句号/标点自动上屏（外部重载会改此文件）。
            let _ = std::fs::write(
                &p,
                "# T3.5 test config\n[statusbar]\nshow = true\n[input]\ninitial_mode = chinese\nchinese_punct = true\nfull_width = false\npunct_auto_pair = true\ndigit_period_as_dot = true\npunct_auto_commit = true\n",
            );
        }
        if args.test.as_deref() == Some("t36") {
            // T3.6：造词面板与主输入均支持五笔/拼音混输（自动造词关闭保持确定性）；
            // 面板词条输入经真实词典（PP_PPY_PATH / 安装目录）验证拼音选字与自动五笔编码。
            let _ = std::fs::write(
                &p,
                "# T3.6 test config\n[input]\ninitial_mode = chinese\nmixed_pinyin = true\nauto_phrase = false\n[keys]\nphrase_panel = Ctrl+Shift+Z\n",
            );
        }
        std::env::set_var("PP_CONFIG_PATH", &p);
    }
    // T2.10 用户词库隔离：测试宿主进程默认指向进程专属临时用户目录（不读写真实
    // %APPDATA%\PengPaiWubi\user）；t30/跨进程场景显式传入 PP_USER_DIR 时沿用。
    if std::env::var_os("PP_USER_DIR").is_none() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p =
            std::env::temp_dir().join(format!("pp_tsf_host_user_{}_{}", std::process::id(), stamp));
        std::env::set_var("PP_USER_DIR", &p);
    }
    if args.test.as_deref() == Some("t27") && std::env::var_os("PP_SETTINGS_EXE").is_none() {
        // T3.2 起 PengPaiSettings.exe 为真实 GUI 程序：t27 语言栏/状态条菜单自测若直接启动会弹窗
        // 并抢前台，干扰当前进程的焦点/像素断言。T27 只验证「成功启动进程 + 传参」路径，默认改用
        // 系统 cmd.exe（CREATE_NO_WINDOW 下立即退出、无窗口）；真实设置程序由 check_t32.py 验证。
        let fake = std::env::var_os("ComSpec")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                let cmd = std::path::PathBuf::from(r"C:\Windows\System32\cmd.exe");
                cmd.is_file().then_some(cmd)
            });
        if let Some(cmd) = fake {
            std::env::set_var("PP_SETTINGS_EXE", cmd);
        } else if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                std::env::set_var("PP_SETTINGS_EXE", dir.join("PengPaiSettings.exe"));
            }
        }
    }
    if args.matrix {
        std::process::exit(matrix::run_matrix(args.host, args.only.as_deref()));
    }
    std::process::exit(run(args));
}
