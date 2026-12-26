//! L-13：发布 DLL 默认完全关闭临时 trace；仅 test / `test-overrides` 测试构建在 `%TEMP%\pp_tsf_trace_on` 存在时写入 `%TEMP%\pp_tsf_trace.log`。
//! 不依赖环境变量继承（UWP/打包应用进程可能拿不到父进程环境变量）。M2 接入正式 `debug.log` 配置后移除。
//!
//! T4.4：首次调用时探测一次开关并缓存（`OnceLock<bool>`），热路径不再每次 `exists()` 触发文件系统
//! 查询；需要跟踪时请在**启动进程之前**创建标记文件（自测脚本均如此）。
//!
//! L-09：所有动态调用统一走 [`trace!`] 宏，先 `is_enabled()` 再形成 `fmt::Arguments`/写入；
//! 关闭跟踪时不构造参数表达式、不分配格式化字符串，只在启用时写文件（不在格式串展开处做 `format!`）。
use std::io::Write;
use std::path::PathBuf;
#[cfg(any(test, feature = "test-overrides"))]
use std::sync::OnceLock;

#[cfg(any(test, feature = "test-overrides"))]
static ENABLED: OnceLock<bool> = OnceLock::new();

fn enabled() -> bool {
    #[cfg(any(test, feature = "test-overrides"))]
    {
        *ENABLED.get_or_init(|| std::env::temp_dir().join("pp_tsf_trace_on").exists())
    }
    #[cfg(not(any(test, feature = "test-overrides")))]
    {
        false
    }
}

/// 跟踪是否开启（宏在求值参数前调用）。
pub(crate) fn is_enabled() -> bool {
    enabled()
}

fn trace_path() -> Option<PathBuf> {
    if enabled() {
        Some(std::env::temp_dir().join("pp_tsf_trace.log"))
    } else {
        None
    }
}

/// 仅已开启时调用：以 `fmt::Arguments` 直接写入日志，不额外构造 String。
pub(crate) fn write_fmt(args: std::fmt::Arguments<'_>) {
    if let Some(p) = trace_path() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            // 带进程号：TSF 宿主（tsf-host）与 WebView2/Chromium 进程会共写同一日志（同 TEMP）。
            let _ = write!(f, "[pid {}] ", std::process::id());
            let _ = f.write_fmt(args);
            let _ = f.write_all(b"\n");
        }
    }
}

/// 热路径惰性跟踪：关闭时跳过全部参数表达式，开启时零 String 分配直接格式化写入。
macro_rules! trace {
    ($($arg:tt)*) => {{
        if $crate::trace::is_enabled() {
            $crate::trace::write_fmt(format_args!($($arg)*));
        }
    }};
}
pub(crate) use trace;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_macro_evaluates_arguments_only_when_enabled() {
        let mut evaluated = false;
        trace!("value={}", {
            evaluated = true;
            7
        });
        assert_eq!(evaluated, is_enabled());
    }
}
