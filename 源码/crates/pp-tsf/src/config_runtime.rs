//! TSF 进程内配置运行时（T2.7）：加载/节流重载/状态条相关键的原子写回。
//!
//! - 路径：`%APPDATA%\PengPaiWubi\config.ini`（开发文档 §7.1）；环境变量 `PP_CONFIG_PATH`
//!   非空时优先（自测隔离/便携用：`tools/tsf-host` 的测试默认指向临时文件，避免污染真实配置）。
//! - 加载：`Activate` 时强读一次（`ConfigStore::load`）；失败保留默认配置（不阻塞激活）。
//! - 重载：按键/焦点切换时调用 [`RuntimeConfig::reload_if_due`]（`ConfigStore` 2 秒节流，
//!   `(mtime,len)` 变化才重读，失败保留旧配置）。重载/加载成功后由 `text_service` 把配置
//!   应用到引擎（`Engine::set_config`）与状态条/候选窗 UI（主题、显示与坐标）。
//! - 写回：状态条显隐/拖动坐标（`statusbar.show/x/y`）用 `IniDoc` 读原文件→只改改动键→
//!   同目录临时文件→`fs::rename` 原子替换（保留注释与未知键）。写失败时内存配置仍生效并返回错误。

use crate::trace;
use pp_core::config::{ConfigStore, ReloadResult};
use pp_core::Config;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

/// 加载/重载结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReloadOutcome {
    /// 未配置路径（无 `APPDATA` 且未设置 `PP_CONFIG_PATH`）。
    NoPath,
    /// 距上次检查不足节流间隔。
    NotDue,
    /// 查盘了但文件未变。
    Unchanged,
    /// 已成功加载/重载新配置。
    Reloaded,
    /// 读取/stat 失败（保留旧配置）。
    Failed,
}

impl ReloadOutcome {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NoPath => "no-path",
            Self::NotDue => "not-due",
            Self::Unchanged => "unchanged",
            Self::Reloaded => "reloaded",
            Self::Failed => "failed",
        }
    }
}

/// 解析配置文件路径（可单测的纯函数）：`override_val`（`PP_CONFIG_PATH`）非空优先，
/// 否则 `appdata\PengPaiWubi\config.ini`；两者都不可用返回 `None`。
pub(crate) fn resolve_config_path(
    override_val: Option<&OsStr>,
    appdata: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(v) = override_val {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    let appdata = appdata.filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(appdata)
            .join("PengPaiWubi")
            .join("config.ini"),
    )
}

/// TSF 侧配置运行时（每个 `TextService` 实例一份；同一进程多实例读同一文件）。
pub(crate) struct RuntimeConfig {
    path: Option<PathBuf>,
    store: ConfigStore,
    config: Config,
    last_error: Option<String>,
}

impl RuntimeConfig {
    /// 按环境解析路径（`PP_CONFIG_PATH` / `APPDATA`）。
    pub(crate) fn new() -> Self {
        let ov = crate::test_env_override("PP_CONFIG_PATH");
        let path = resolve_config_path(ov.as_deref(), std::env::var_os("APPDATA").as_deref());
        Self::with_path(path)
    }

    /// 指定路径构造（`None` = 不读写文件，只用默认配置）。
    pub(crate) fn with_path(path: Option<PathBuf>) -> Self {
        let store = match &path {
            Some(p) => ConfigStore::new(p.clone()),
            None => ConfigStore::new(PathBuf::new()),
        };
        Self {
            path,
            store,
            config: Config::default(),
            last_error: None,
        }
    }

    /// 测试用：自定义重载节流间隔。
    #[cfg(test)]
    pub(crate) fn with_interval(path: Option<PathBuf>, interval: Duration) -> Self {
        let mut s = Self::with_path(path);
        if let Some(p) = s.path.clone() {
            s.store = ConfigStore::with_interval(p, interval);
        }
        s
    }

    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    #[cfg(test)]
    pub(crate) fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 强读一次（`Activate` 调用）。失败保留旧配置（首次即默认配置）。
    pub(crate) fn load(&mut self, now: Instant) -> ReloadOutcome {
        let Some(_) = &self.path else {
            trace::trace!("config load result=no-path");
            return ReloadOutcome::NoPath;
        };
        match self.store.load(now) {
            Ok(()) => {
                self.config = self.store.config().clone();
                self.last_error = None;
                trace::trace!("config load result=ok {}", statusbar_summary(&self.config));
                ReloadOutcome::Reloaded
            }
            Err(e) => {
                let msg = e.to_string();
                self.last_error = Some(msg.clone());
                trace::trace!(
                    "config load result=failed err={} (keep defaults)",
                    sanitize(&msg)
                );
                ReloadOutcome::Failed
            }
        }
    }

    /// 节流重载（按键/焦点切换调用）。`Reloaded` 时更新内存配置；失败保留旧配置。
    pub(crate) fn reload_if_due(&mut self, now: Instant) -> ReloadOutcome {
        if self.path.is_none() {
            return ReloadOutcome::NoPath;
        }
        match self.store.reload_if_due(now) {
            ReloadResult::NotDue => ReloadOutcome::NotDue,
            ReloadResult::Unchanged => ReloadOutcome::Unchanged,
            ReloadResult::Reloaded => {
                self.config = self.store.config().clone();
                self.last_error = None;
                trace::trace!(
                    "config reload result=reloaded {}",
                    statusbar_summary(&self.config)
                );
                ReloadOutcome::Reloaded
            }
            ReloadResult::Failed => {
                self.last_error = Some("reload failed".to_string());
                trace::trace!("config reload result=failed (keep old)");
                ReloadOutcome::Failed
            }
        }
    }

    /// 写回 `statusbar.show`（同时更新内存配置；写盘失败回滚内存，避免与磁盘不一致）。
    pub(crate) fn save_status_show(&mut self, show: bool) -> Result<(), String> {
        let old = self.config.statusbar.show;
        self.config.statusbar.show = show;
        let value = if show { "true" } else { "false" }.to_string();
        let res = self.write_keys(&[("statusbar.show", value)]);
        if res.is_err() && self.path.is_some() {
            self.config.statusbar.show = old;
        }
        res
    }

    /// 写回 `statusbar.x/y`（`None` 写空值=未设置；同时更新内存配置，失败回滚）。
    pub(crate) fn save_status_pos(&mut self, x: Option<i32>, y: Option<i32>) -> Result<(), String> {
        let (old_x, old_y) = (self.config.statusbar.x, self.config.statusbar.y);
        self.config.statusbar.x = x;
        self.config.statusbar.y = y;
        let xs = x.map(|v| v.to_string()).unwrap_or_default();
        let ys = y.map(|v| v.to_string()).unwrap_or_default();
        let res = self.write_keys(&[("statusbar.x", xs), ("statusbar.y", ys)]);
        if res.is_err() && self.path.is_some() {
            self.config.statusbar.x = old_x;
            self.config.statusbar.y = old_y;
        }
        res
    }

    /// 写回 `candidate.x/y`（候选窗固定位置，96 DPI 逻辑屏幕坐标；`None` 写空值=跟随光标）。
    pub(crate) fn save_candidate_pos(
        &mut self,
        x: Option<i32>,
        y: Option<i32>,
    ) -> Result<(), String> {
        let (old_x, old_y) = (self.config.candidate.x, self.config.candidate.y);
        self.config.candidate.x = x;
        self.config.candidate.y = y;
        let xs = x.map(|v| v.to_string()).unwrap_or_default();
        let ys = y.map(|v| v.to_string()).unwrap_or_default();
        let res = self.write_keys(&[("candidate.x", xs), ("candidate.y", ys)]);
        if res.is_err() && self.path.is_some() {
            self.config.candidate.x = old_x;
            self.config.candidate.y = old_y;
        }
        res
    }

    fn write_keys(&mut self, entries: &[(&str, String)]) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            trace::trace!("config save result=no-path");
            return Err("no config path".to_string());
        };
        match write_status_keys_to(&path, entries) {
            Ok(()) => {
                for (k, v) in entries {
                    trace::trace!("config save key={k} value={v} ok=1");
                }
                // 同步 ConfigStore 的 stamp/config，避免随后的节流重载把刚写入的值当外部变更重读。
                let res = self.store.load(Instant::now());
                if res.is_ok() {
                    self.config = self.store.config().clone();
                    self.last_error = None;
                }
                Ok(())
            }
            Err(e) => {
                for (k, v) in entries {
                    trace::trace!("config save key={k} value={v} ok=0 err={}", sanitize(&e));
                }
                self.last_error = Some(e.clone());
                Err(e)
            }
        }
    }
}

fn statusbar_summary(cfg: &Config) -> String {
    let sb = &cfg.statusbar;
    format!(
        "statusbar_show={} x={:?} y={:?}",
        u8::from(sb.show),
        sb.x,
        sb.y
    )
}

/// trace 单行化（错误串里不出现换行）。
fn sanitize(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// 把若干 `section.key=value` 写入 ini 文件：在 pp-core 共享配置锁内读最新文件 →
/// `IniDoc::set` 只改本次键 → 唯一临时文件 fsync → 原子替换（保留注释/未知键/其它并发修改）。
pub(crate) fn write_status_keys_to(path: &Path, entries: &[(&str, String)]) -> Result<(), String> {
    pp_core::config::update_config_doc(path, |doc| {
        for (key, value) in entries {
            doc.set(key, value)?;
        }
        Ok(())
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_path(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "pp_tsf_cfg_{}_{}_{}.ini",
            std::process::id(),
            tag,
            n
        ))
    }

    struct TempFile(PathBuf);
    impl TempFile {
        fn new(tag: &str, content: &str) -> Self {
            let p = temp_path(tag);
            fs::write(&p, content).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn resolve_path_prefers_override_then_appdata() {
        let ov = OsStr::new(r"D:\tmp\custom.ini");
        let app = OsStr::new(r"C:\Users\u\AppData\Roaming");
        assert_eq!(
            resolve_config_path(Some(ov), Some(app)),
            Some(PathBuf::from(r"D:\tmp\custom.ini"))
        );
        assert_eq!(
            resolve_config_path(None, Some(app)),
            Some(PathBuf::from(app).join("PengPaiWubi").join("config.ini"))
        );
        assert_eq!(
            resolve_config_path(Some(OsStr::new("")), Some(app)),
            Some(PathBuf::from(app).join("PengPaiWubi").join("config.ini"))
        );
        assert_eq!(resolve_config_path(None, None), None);
        assert_eq!(
            resolve_config_path(Some(OsStr::new("")), Some(OsStr::new(""))),
            None
        );
    }

    #[test]
    fn load_missing_file_keeps_defaults() {
        let p = temp_path("missing");
        let mut rt = RuntimeConfig::with_path(Some(p.clone()));
        assert_eq!(rt.load(Instant::now()), ReloadOutcome::Failed);
        assert!(rt.last_error().is_some());
        assert_eq!(rt.config(), &Config::default());
        // 无路径：NoPath，不发 IO。
        let mut none = RuntimeConfig::with_path(None);
        assert_eq!(none.load(Instant::now()), ReloadOutcome::NoPath);
        assert_eq!(none.reload_if_due(Instant::now()), ReloadOutcome::NoPath);
        assert_eq!(
            none.save_status_show(true),
            Err("no config path".to_string())
        );
        assert!(none.config().statusbar.show, "无路径时内存配置仍更新");
    }

    #[test]
    fn load_reads_statusbar_and_other_keys() {
        let f = TempFile::new(
            "load",
            "# comment\r\n[statusbar]\r\nshow = true\r\nx = -158\r\ny = -24\r\n[candidate]\r\ncount = 5\r\n",
        );
        let mut rt = RuntimeConfig::with_path(Some(f.path().to_path_buf()));
        assert_eq!(rt.load(Instant::now()), ReloadOutcome::Reloaded);
        let cfg = rt.config();
        assert!(cfg.statusbar.show);
        assert_eq!((cfg.statusbar.x, cfg.statusbar.y), (Some(-158), Some(-24)));
        assert_eq!(cfg.candidate.count, 5);
        assert!(rt.last_error().is_none());
    }

    #[test]
    fn save_show_preserves_comments_and_unknown_keys() {
        let f = TempFile::new(
            "save_show",
            "# top comment\r\n[statusbar]\r\nshow = false ; keep me\r\nx = 10\r\n[custom]\r\nfoo = bar\r\n",
        );
        let mut rt = RuntimeConfig::with_path(Some(f.path().to_path_buf()));
        assert_eq!(rt.load(Instant::now()), ReloadOutcome::Reloaded);
        rt.save_status_show(true).unwrap();
        assert!(rt.config().statusbar.show);
        let text = fs::read_to_string(f.path()).unwrap();
        assert!(text.contains("# top comment"), "注释保留: {text}");
        assert!(
            text.contains("show = true ; keep me"),
            "行内注释保留: {text}"
        );
        assert!(text.contains("x = 10"), "其它键保留: {text}");
        assert!(text.contains("[custom]"), "未知 section 保留: {text}");
        assert!(text.contains("foo = bar"), "未知键保留: {text}");
        // 文件重读（新实例）值一致。
        let mut rt2 = RuntimeConfig::with_path(Some(f.path().to_path_buf()));
        assert_eq!(rt2.load(Instant::now()), ReloadOutcome::Reloaded);
        assert!(rt2.config().statusbar.show);
        assert_eq!(rt2.config().statusbar.x, Some(10));
        // 再写 false。
        rt.save_status_show(false).unwrap();
        assert!(!rt.config().statusbar.show);
        let text = fs::read_to_string(f.path()).unwrap();
        assert!(text.contains("show = false ; keep me"), "{text}");
    }

    #[test]
    fn save_pos_writes_negative_and_clears_with_empty() {
        let f = TempFile::new("save_pos", "[statusbar]\nshow = true\n");
        let mut rt = RuntimeConfig::with_path(Some(f.path().to_path_buf()));
        rt.load(Instant::now());
        rt.save_status_pos(Some(-158), Some(-24)).unwrap();
        let text = fs::read_to_string(f.path()).unwrap();
        assert!(text.contains("x = -158"), "{text}");
        assert!(text.contains("y = -24"), "{text}");
        let cfg = Config::from_text(&text);
        assert_eq!((cfg.statusbar.x, cfg.statusbar.y), (Some(-158), Some(-24)));
        assert!(cfg.statusbar.show);

        // 写正值 & 清空（None → 空值 = 未设置）。
        rt.save_status_pos(Some(10), None).unwrap();
        let text = fs::read_to_string(f.path()).unwrap();
        assert!(text.contains("x = 10"), "{text}");
        assert!(text.contains("y = "), "{text}");
        let cfg = Config::from_text(&text);
        assert_eq!((cfg.statusbar.x, cfg.statusbar.y), (Some(10), None));
        assert!(cfg.invalid.is_empty(), "空值不算非法: {:?}", cfg.invalid);
        // 新实例读回与内存一致。
        let mut rt2 = RuntimeConfig::with_path(Some(f.path().to_path_buf()));
        rt2.load(Instant::now());
        assert_eq!(rt2.config().statusbar.x, Some(10));
        assert_eq!(rt2.config().statusbar.y, None);
    }

    #[test]
    fn save_creates_file_and_parent_dir() {
        let dir = std::env::temp_dir().join(format!(
            "pp_tsf_cfg_dir_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("PengPaiWubi").join("config.ini");
        let mut rt = RuntimeConfig::with_path(Some(path.clone()));
        // 文件不存在：Activate 加载失败保留默认；随后写回会创建目录与文件。
        assert_eq!(rt.load(Instant::now()), ReloadOutcome::Failed);
        rt.save_status_show(true).unwrap();
        rt.save_status_pos(Some(12), Some(34)).unwrap();
        assert!(path.exists());
        let cfg = Config::from_text(&fs::read_to_string(&path).unwrap());
        assert!(cfg.statusbar.show);
        assert_eq!((cfg.statusbar.x, cfg.statusbar.y), (Some(12), Some(34)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_failure_rolls_back_memory() {
        // 路径父级是一个普通文件 → 创建目录/锁/写临时文件失败。
        let blocker = TempFile::new("blocker", "not a dir");
        let path = blocker.path().join("sub").join("config.ini");
        let mut rt = RuntimeConfig::with_path(Some(path));
        // 父级是文件：读也失败（非 NotFound）。
        assert_eq!(rt.load(Instant::now()), ReloadOutcome::Failed);
        let err = rt.save_status_show(true).unwrap_err();
        assert!(!err.is_empty());
        assert!(!rt.config().statusbar.show, "写失败应回滚内存状态");
        assert!(rt.last_error().is_some());
        assert!(rt.save_status_pos(Some(1), Some(2)).is_err());
        assert_eq!(
            (rt.config().statusbar.x, rt.config().statusbar.y),
            (None, None)
        );
        assert!(rt.save_candidate_pos(Some(3), Some(4)).is_err());
        assert_eq!(
            (rt.config().candidate.x, rt.config().candidate.y),
            (None, None)
        );
    }

    #[test]
    fn reload_if_due_picks_up_external_change() {
        let f = TempFile::new("reload", "[statusbar]\nshow = false\n");
        let mut rt = RuntimeConfig::with_interval(Some(f.path().to_path_buf()), Duration::ZERO);
        assert_eq!(rt.load(Instant::now()), ReloadOutcome::Reloaded);
        assert!(!rt.config().statusbar.show);
        // 未变：Unchanged。
        assert_eq!(rt.reload_if_due(Instant::now()), ReloadOutcome::Unchanged);
        // 外部改文件（模拟设置程序写入）：内容/长度改变 → Reloaded。
        fs::write(f.path(), "[statusbar]\nshow = true\nx = 5\ny = 6\n").unwrap();
        assert_eq!(rt.reload_if_due(Instant::now()), ReloadOutcome::Reloaded);
        assert!(rt.config().statusbar.show);
        assert_eq!(
            (rt.config().statusbar.x, rt.config().statusbar.y),
            (Some(5), Some(6))
        );
        // 再次：Unchanged。
        assert_eq!(rt.reload_if_due(Instant::now()), ReloadOutcome::Unchanged);
        // 文件删除：Failed，保留旧配置。
        fs::remove_file(f.path()).unwrap();
        assert_eq!(rt.reload_if_due(Instant::now()), ReloadOutcome::Failed);
        assert!(rt.config().statusbar.show, "失败保留旧配置");
        assert_eq!(rt.config().statusbar.x, Some(5));
    }

    #[test]
    fn reload_respects_interval() {
        let f = TempFile::new("interval", "[statusbar]\nshow = false\n");
        let mut rt = RuntimeConfig::with_path(Some(f.path().to_path_buf()));
        let t0 = Instant::now();
        rt.load(t0);
        fs::write(f.path(), "[statusbar]\nshow = true\n").unwrap();
        // 默认间隔 2s：立即检查为 NotDue，不读盘。
        assert_eq!(
            rt.reload_if_due(t0 + Duration::from_millis(500)),
            ReloadOutcome::NotDue
        );
        assert!(!rt.config().statusbar.show);
        // 超过间隔：读取到新值。
        assert_eq!(
            rt.reload_if_due(t0 + Duration::from_millis(2100)),
            ReloadOutcome::Reloaded
        );
        assert!(rt.config().statusbar.show);
    }

    #[test]
    fn save_then_reload_does_not_spurious_reload() {
        let f = TempFile::new("save_reload", "[statusbar]\nshow = false\n");
        let mut rt = RuntimeConfig::with_interval(Some(f.path().to_path_buf()), Duration::ZERO);
        rt.load(Instant::now());
        rt.save_status_show(true).unwrap();
        assert!(rt.config().statusbar.show);
        // 保存后已同步 stamp：节流重载应看到 Unchanged（不把自身写入当外部变更）。
        assert_eq!(rt.reload_if_due(Instant::now()), ReloadOutcome::Unchanged);
        assert!(rt.config().statusbar.show);
    }

    #[test]
    fn concurrent_status_and_candidate_saves_preserve_both_keys() {
        let f = TempFile::new(
            "concurrent",
            "[statusbar]\nshow = false\n[candidate]\ncount = 8\n",
        );
        let path = f.path().to_path_buf();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        {
            let p = path.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut rt = RuntimeConfig::with_path(Some(p));
                rt.load(Instant::now());
                b.wait();
                for _ in 0..4 {
                    rt.save_status_show(true).unwrap();
                    rt.save_status_pos(Some(11), Some(22)).unwrap();
                }
            }));
        }
        {
            let p = path.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut rt = RuntimeConfig::with_path(Some(p));
                rt.load(Instant::now());
                b.wait();
                for _ in 0..4 {
                    rt.save_candidate_pos(Some(33), Some(44)).unwrap();
                }
            }));
        }
        barrier.wait();
        for h in handles {
            h.join().unwrap();
        }
        let text = fs::read_to_string(&path).unwrap();
        let cfg = Config::from_text(&text);
        assert!(cfg.statusbar.show, "{text}");
        assert_eq!(
            (cfg.statusbar.x, cfg.statusbar.y),
            (Some(11), Some(22)),
            "{text}"
        );
        assert_eq!(
            (cfg.candidate.x, cfg.candidate.y),
            (Some(33), Some(44)),
            "{text}"
        );
        let prefix = path.file_name().unwrap().to_string_lossy().into_owned();
        let leftovers: Vec<String> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&prefix) && n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
