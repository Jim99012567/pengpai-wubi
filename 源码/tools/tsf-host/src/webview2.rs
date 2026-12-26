//! T0.6b：`--host webview2`（Chromium / Edge WebView2 真实控件宿主）最小封装。
//!
//! 用 `webview2-com`（仅测试宿主依赖；`webview2-com-sys` 静态链接 `WebView2LoaderStatic.lib`，
//! 运行期不额外分发 DLL，只要求系统已安装 WebView2 Runtime）创建环境 → 控制器 → `ICoreWebView2`，
//! 载入内置 textarea 页面；按键走共享的 `SendInput` 注入，读回文本用 `ExecuteScript` 取 textarea.value。
//!
//! 线程模型：WebView2 的完成回调由消息泵投递，所有等待都经 `wait_for_async_operation`（内部 GetMessage 泵）。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    NavigationCompletedEventHandler,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_POINTER, HWND, RECT};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, DispatchMessageW, GetClientRect, GetForegroundWindow,
    GetWindowThreadProcessId, PeekMessageW, SetForegroundWindow, SwitchToThisWindow,
    TranslateMessage, MSG, PM_REMOVE,
};

/// 内置测试页：整窗 textarea（id=pp）自动聚焦；IME 组合/提交都落在 textarea.value 上。
/// T2.9：附加密码框 `pw`（type=password）、只读框 `ro`（readonly）、焦点切换框 `alt`（供矩阵套件用）。
const TEST_HTML: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>pp webview2 host</title>
<style>html,body{margin:0;height:100%;background:#fff}#pp{display:block;width:100%;height:100%;box-sizing:border-box;border:0;outline:0;resize:none;padding:8px;font:20px/1.4 "Microsoft YaHei",SimSun,monospace}
#pw,#ro,#alt{position:absolute;left:0;top:0;width:2px;height:2px;opacity:0.01;border:0;padding:0;z-index:2}</style>
</head><body><textarea id="pp" autofocus spellcheck="false"></textarea><input id="pw" type="password" autocomplete="off"><input id="ro" readonly><input id="alt"></body></html>"#;

#[derive(Clone)]
pub struct WebView2 {
    top: HWND,
    pub controller: ICoreWebView2Controller,
    pub webview: ICoreWebView2,
    pub version: String,
    /// 实际传给 WebView2 的附加浏览器参数（空 = 默认）。
    pub browser_args: String,
}

/// 当前进程是否处于提权（管理员）令牌。
fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 排障开关：设环境变量 `PP_WV2_TRACE=1` 时把 WebView2 各阶段打点到 stderr（默认静默）。
fn trace(msg: &str) {
    if std::env::var_os("PP_WV2_TRACE").is_some() {
        eprintln!("[wv2] {msg}");
    }
}

/// 自泵消息（不阻塞）：用于等待事件回调（如 NavigationCompleted）。
fn pump_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

impl WebView2 {
    /// 创建环境（用户数据目录 `udf`）+ 控制器（父窗口 `top`）+ WebView2，并返回运行时版本号。
    /// 诊断开关：`PP_WV2_ARGS` 追加浏览器参数（如 `--no-sandbox`）、`PP_WV2_TRACE=1` 打点 stderr。
    pub fn create(top: HWND, udf: &Path) -> Result<Self, String> {
        let udf_w = wide(udf.as_os_str().to_string_lossy().as_ref());

        let env_options = CoreWebView2EnvironmentOptions::default();
        // 浏览器参数：`PP_WV2_ARGS` 显式覆盖；缺省时若本进程是提权令牌（本机代理会话如此），
        // Chromium 渲染进程沙箱起不来（无 renderer 进程、页面白屏、ExecuteScript 永不回调），
        // 自动加 `--no-sandbox`（测试宿主只载入内置静态 HTML，不访问网络）。
        let browser_args = match std::env::var("PP_WV2_ARGS") {
            Ok(s) => s,
            Err(_) if is_elevated() => "--no-sandbox".to_string(),
            Err(_) => String::new(),
        };
        if !browser_args.is_empty() {
            trace(&format!("env: browser args = {browser_args}"));
            unsafe { env_options.set_additional_browser_arguments(browser_args.clone()) };
        }
        let env_options: ICoreWebView2EnvironmentOptions = env_options.into();

        let env: ICoreWebView2Environment = {
            let (tx, rx) = mpsc::channel::<Option<ICoreWebView2Environment>>();
            // 回调闭包要求 'static：把用到的局部（udf_w）move 进去。
            let udf_w = udf_w.clone();
            let env_options = env_options.clone();
            trace("env: request");
            CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    CreateCoreWebView2EnvironmentWithOptions(
                        PCWSTR::null(),
                        PCWSTR(udf_w.as_ptr()),
                        &env_options,
                        &handler,
                    )
                    .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |error_code, environment| {
                    trace(&format!("env: completed ok={}", error_code.is_ok()));
                    error_code?;
                    let _ = tx.send(environment);
                    Ok(())
                }),
            )
            .map_err(|e| format!("CreateCoreWebView2EnvironmentWithOptions: {e}"))?;
            rx.recv()
                .map_err(|_| "webview2 环境回调未返回".to_string())?
                .ok_or_else(|| windows::core::Error::from(E_POINTER).to_string())?
        };
        trace("env: ok");

        let mut ver_ptr = PWSTR::null();
        let version =
            if unsafe { env.BrowserVersionString(&mut ver_ptr) }.is_ok() && !ver_ptr.is_null() {
                let s = unsafe { ver_ptr.to_string() }.unwrap_or_default();
                unsafe { CoTaskMemFree(Some(ver_ptr.0 as _)) };
                s
            } else {
                String::new()
            };

        let controller: ICoreWebView2Controller = {
            let (tx, rx) = mpsc::channel::<Option<ICoreWebView2Controller>>();
            let env = env.clone();
            trace("controller: request");
            CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    env.CreateCoreWebView2Controller(top, &handler)
                        .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |error_code, controller| {
                    trace(&format!("controller: completed ok={}", error_code.is_ok()));
                    error_code?;
                    let _ = tx.send(controller);
                    Ok(())
                }),
            )
            .map_err(|e| format!("CreateCoreWebView2Controller: {e}"))?;
            rx.recv()
                .map_err(|_| "webview2 控制器回调未返回".to_string())?
                .ok_or_else(|| windows::core::Error::from(E_POINTER).to_string())?
        };
        trace("controller: ok");

        // 铺满宿主客户区并显示
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(top, &mut rc);
            controller
                .SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: rc.right.max(1),
                    bottom: rc.bottom.max(1),
                })
                .map_err(|e| format!("SetBounds: {e}"))?;
            controller
                .SetIsVisible(true)
                .map_err(|e| format!("SetIsVisible: {e}"))?;
        }

        let webview =
            unsafe { controller.CoreWebView2() }.map_err(|e| format!("CoreWebView2: {e}"))?;
        trace("webview: ok");
        // 测试宿主不需要右键菜单/DevTools/状态栏/缩放控件
        if let Ok(s) = unsafe { webview.Settings() } {
            unsafe {
                let _ = s.SetAreDefaultContextMenusEnabled(false);
                let _ = s.SetAreDevToolsEnabled(false);
                let _ = s.SetIsStatusBarEnabled(false);
                let _ = s.SetIsZoomControlEnabled(false);
            }
        }

        Ok(Self {
            top,
            controller,
            webview,
            version,
            browser_args,
        })
    }

    /// 同步执行脚本并返回 `ExecuteScript` 的 JSON 文本结果（字符串结果形如 `"..."`）。
    /// 自泵消息（PeekMessage + sleep）等回调并带 10s 超时——不用 `wait_for_async_operation`：
    /// 它内部的 `GetMessageA(NULL)` 阻塞在回调永不投递时会挂死（实测 ExecuteScript 即如此）。
    pub fn eval(&self, js: &str) -> Result<String, String> {
        let js_w = wide(js);
        let webview = self.webview.clone();
        let (tx, rx) = mpsc::channel::<std::result::Result<String, String>>();
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |error_code, json| {
            let r = match error_code {
                Ok(()) => Ok(json),
                Err(e) => Err(format!("{e}")),
            };
            let _ = tx.send(r);
            Ok(())
        }));
        unsafe { webview.ExecuteScript(PCWSTR(js_w.as_ptr()), &handler) }
            .map_err(|e| format!("ExecuteScript: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            pump_messages();
            match rx.try_recv() {
                Ok(r) => return r,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("ExecuteScript 回调通道断开".to_string())
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if Instant::now() >= deadline {
                return Err(format!("ExecuteScript 10s 超时: {js}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// NavigateToString 载入测试页：先等 `NavigationCompleted` 事件（自泵消息），再轮询 DOM 就绪并聚焦 textarea。
    /// 直接在导航完成前调 `ExecuteScript` 会卡住（T0.6b 实测：首次 eval 的完成回调永不投递，见 `docs/tsf-notes.md` §8）。
    pub fn navigate_and_wait(&self) -> Result<(), String> {
        let (tx, rx) = mpsc::channel::<()>();
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_sender, _args| {
            let _ = tx.send(());
            Ok(())
        }));
        let mut token = 0i64;
        unsafe { self.webview.add_NavigationCompleted(&handler, &mut token) }
            .map_err(|e| format!("add_NavigationCompleted: {e}"))?;
        let html_w = wide(TEST_HTML);
        trace("navigate: request");
        unsafe { self.webview.NavigateToString(PCWSTR(html_w.as_ptr())) }
            .map_err(|e| format!("NavigateToString: {e}"))?;
        trace("navigate: sent");
        // 自泵消息等 NavigationCompleted（不能阻塞在 GetMessage：用 PeekMessage + sleep 轮询，带超时）。
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut nav_done = false;
        while Instant::now() < deadline {
            pump_messages();
            if rx.try_recv().is_ok() {
                nav_done = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = unsafe { self.webview.remove_NavigationCompleted(token) };
        if !nav_done {
            return Err("webview2 NavigationCompleted 15s 内未触发".to_string());
        }
        trace("navigate: completed");
        let mut polls = 0u32;
        loop {
            polls += 1;
            let state = self.eval(
                "(document.readyState === 'complete' && !!document.getElementById('pp')) ? 'ready' : 'wait'",
            )?;
            if polls <= 3 {
                trace(&format!("poll #{polls}: {state}"));
            }
            if state == "\"ready\"" {
                trace("page: ready");
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!("webview2 页面 15s 内未就绪（最后返回 {state}）"));
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        self.eval("document.getElementById('pp').focus(); 'ok'")?;
        Ok(())
    }

    /// 读回 textarea.value（encodeURIComponent → 百分号解码，避开 JSON 转义细节）。
    pub fn read_text(&self) -> Result<String, String> {
        self.read_value("pp")
    }

    /// 读回任意元素（`pp`/`pw`/`ro`/`alt`）的 `value`（T2.9 矩阵：密码框/只读框/焦点切换）。
    pub fn read_value(&self, id: &str) -> Result<String, String> {
        let js = format!("encodeURIComponent(document.getElementById('{id}').value)");
        let json = self.eval(&js)?;
        let s = json.trim();
        let inner = s
            .strip_prefix('"')
            .and_then(|x| x.strip_suffix('"'))
            .unwrap_or(s);
        Ok(percent_decode(inner))
    }

    /// 抢前台并让 WebView2 拿焦点（`MoveFocus(PROGRAMMATIC)`，焦点回到上次 JS 聚焦的 textarea）。
    /// 与 `ensure_foreground()` 同样的三级策略，只是不 `SetFocus(edit)`（WebView2 没有独立 edit 子窗）。
    pub fn refocus(&self) -> bool {
        unsafe {
            let _ = SetForegroundWindow(self.top);
            let _ = SetActiveWindow(self.top);
            if GetForegroundWindow() != self.top {
                let fg = GetForegroundWindow();
                let fg_tid = if fg.0.is_null() {
                    0
                } else {
                    GetWindowThreadProcessId(fg, None)
                };
                let cur_tid = GetCurrentThreadId();
                if fg_tid != 0 && fg_tid != cur_tid {
                    let _ = AttachThreadInput(cur_tid, fg_tid, true);
                    let _ = BringWindowToTop(self.top);
                    let _ = SetForegroundWindow(self.top);
                    let _ = SetActiveWindow(self.top);
                    let _ = AttachThreadInput(cur_tid, fg_tid, false);
                }
                if GetForegroundWindow() != self.top {
                    SwitchToThisWindow(self.top, true);
                }
            }
            let fg_ok = GetForegroundWindow() == self.top;
            if fg_ok {
                let _ = self
                    .controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
            fg_ok
        }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hi = (b[i + 1] as char).to_digit(16);
            let lo = (b[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::percent_decode;

    #[test]
    fn percent_decode_utf8() {
        assert_eq!(percent_decode("%E4%BD%A0%E5%A5%BD"), "你好");
        assert_eq!(percent_decode("abcXYZ019-_.!~*'()"), "abcXYZ019-_.!~*'()");
        // 非法 % 序列按字面保留
        assert_eq!(percent_decode("a%zzb"), "a%zzb");
        assert_eq!(percent_decode("100%"), "100%");
    }
}
