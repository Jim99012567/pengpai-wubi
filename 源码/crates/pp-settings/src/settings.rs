//! T3.2 设置程序配置模型（无 UI 依赖，便于单测与外部校验）。
//!
//! - 路径：`PP_CONFIG_PATH` 非空优先，否则 `%APPDATA%\PengPaiWubi\config.ini`；
//!   数据目录：`PP_DATA_DIR` 优先，否则 `%APPDATA%\PengPaiWubi`；用户词库目录：`PP_USER_DIR`
//!   优先，否则 `<data>\user`（与 TSF `config_runtime`/`user_runtime` 口径一致）。
//! - 写回：每次应用先重读磁盘原文件（保留并发/外部修改），用 `IniDoc::parse` 行保真修改键，
//!   同目录 `<name>.<pid>.tmp` 写入 + `fs::rename` 原子替换（保留注释/未知键/行尾/BOM）。
//! - 校验：通过 `Config::set_str` 统一校验（范围/枚举/翻页键冲突等），全部更新先在一份克隆上
//!   验证通过后一次原子写回；任一失败不改磁盘、不改内存（错误消息可读）。
//! - 词库统计：`UserStore::open` 只读/初始化读取（不写盘），设置页显示用户词条/墓碑/修订号。

use pp_core::config::{Config, IniDoc};
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 应用名（窗口标题/关于页）。
pub const APP_NAME: &str = "鹏派五笔 设置";
/// 解析配置路径：`override_val`（`PP_CONFIG_PATH`）非空优先，否则
/// `%APPDATA%\PengPaiWubi\config.ini`；都不可用返回 `None`。
pub fn resolve_config_path(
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

/// 解析数据目录：`PP_DATA_DIR` 非空优先，否则 `%APPDATA%\PengPaiWubi`。
pub fn resolve_data_dir(override_val: Option<&OsStr>, appdata: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(v) = override_val {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    let appdata = appdata.filter(|v| !v.is_empty())?;
    Some(PathBuf::from(appdata).join("PengPaiWubi"))
}

/// 解析用户词库目录：`PP_USER_DIR` 非空优先，否则 `<data>/user`。
pub fn resolve_user_dir(user_override: Option<&OsStr>, data_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(v) = user_override {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    data_dir.map(|d| d.join("user"))
}

pub fn env_config_path() -> Option<PathBuf> {
    resolve_config_path(
        std::env::var_os("PP_CONFIG_PATH").as_deref(),
        std::env::var_os("APPDATA").as_deref(),
    )
}

pub fn env_data_dir() -> Option<PathBuf> {
    resolve_data_dir(
        std::env::var_os("PP_DATA_DIR").as_deref(),
        std::env::var_os("APPDATA").as_deref(),
    )
}

pub fn env_user_dir() -> Option<PathBuf> {
    resolve_user_dir(
        std::env::var_os("PP_USER_DIR").as_deref(),
        env_data_dir().as_deref(),
    )
}

/// 原子写文件：同目录临时文件（`<name>.<pid>.tmp`）→ `sync_data` → `fs::rename` 替换
/// （目标短暂被占用时重试 8 次×5ms）。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
    }
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "config.ini".into());
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("写入临时文件失败: {e}"))?;
        if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_data()) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("写入临时文件失败: {e}"));
        }
    }
    let mut last = None;
    for attempt in 0..8u32 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                if attempt == 7 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "替换 {} 失败: {}",
        path.display(),
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// 设置模型：磁盘配置文档 + 当前解析结果。
pub struct Settings {
    path: Option<PathBuf>,
    doc: IniDoc,
    config: Config,
    /// 最近一次加载/写回错误（`None`=正常）。
    pub last_error: Option<String>,
}

impl Settings {
    /// 按环境变量解析路径并加载（缺失文件=默认配置；读取失败保留默认并记录错误）。
    pub fn load() -> Self {
        Self::from_path(env_config_path())
    }

    pub fn from_path(path: Option<PathBuf>) -> Self {
        let mut s = Self {
            path,
            doc: IniDoc::new(),
            config: Config::default(),
            last_error: None,
        };
        s.reload();
        s
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[cfg(test)]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// 当前键的规范字符串值（缺省键返回 `Config::default` 的规范值）。
    pub fn value(&self, key: &str) -> String {
        self.config.get_str(key).unwrap_or_default()
    }

    /// 从磁盘重读（保留解析失败信息；不覆盖已加载内容为默认以外的东西）。
    pub fn reload(&mut self) {
        let Some(path) = &self.path else {
            self.doc = IniDoc::new();
            self.config = Config::default();
            self.last_error = None;
            return;
        };
        match fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                self.doc = IniDoc::parse(&text);
                self.config = Config::from_doc(&self.doc);
                self.last_error = None;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.doc = IniDoc::new();
                self.config = Config::default();
                self.last_error = None;
            }
            Err(e) => {
                self.doc = IniDoc::new();
                self.config = Config::default();
                self.last_error = Some(format!("读取配置失败: {e}"));
            }
        }
    }

    /// 应用一组更新（全部校验通过才原子写回；写回后重读内存）。
    /// 写回前重读磁盘原文件，保留外部修改的其它键/注释/未知键。
    pub fn apply(&mut self, updates: &[(&str, String)]) -> Result<(), String> {
        if updates.is_empty() {
            return Ok(());
        }
        let Some(path) = self.path.clone() else {
            return Err("未配置路径（无 APPDATA 且未设置 PP_CONFIG_PATH）".to_string());
        };
        let (cfg, doc) = pp_core::config::update_config_doc(&path, |doc| {
            let mut cfg = Config::from_doc(doc);
            for (key, value) in updates {
                let mut trial = cfg.clone();
                trial.set_str(key, value)?;
                let norm = trial.get_str(key).unwrap_or_default();
                doc.set(key, &norm)?;
                cfg = trial;
            }
            Ok(cfg)
        })
        .map_err(|e| e.to_string())?;
        self.doc = doc;
        self.config = cfg;
        self.last_error = None;
        Ok(())
    }

    /// 校验整组更新但不写盘（单测）。
    #[cfg(test)]
    pub fn check_updates(
        &self,
        updates: &[(&str, String)],
    ) -> Result<Vec<(String, String)>, String> {
        let base = if let Some(path) = &self.path {
            match fs::read(path) {
                Ok(bytes) => Config::from_text(&String::from_utf8_lossy(&bytes)),
                Err(_) => self.config.clone(),
            }
        } else {
            self.config.clone()
        };
        let mut cfg = base;
        let mut out = Vec::with_capacity(updates.len());
        for (key, value) in updates {
            let mut trial = cfg.clone();
            trial
                .set_str(key, value)
                .map_err(|e| format!("{key}: {e}"))?;
            let norm = trial.get_str(key).unwrap_or_default();
            cfg = trial;
            out.push((key.to_string(), norm));
        }
        Ok(out)
    }
}

/// 用系统资源管理器打开目录（不存在则创建；测试可设 `PP_SETTINGS_NO_LAUNCH=1` 只创建目录）。
pub fn open_folder(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("创建目录失败: {e}"))?;
    if std::env::var_os("PP_SETTINGS_NO_LAUNCH").is_some() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("explorer.exe")
            .arg(path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("启动资源管理器失败: {e}"))
    }
    #[cfg(not(windows))]
    {
        Err("仅支持 Windows".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "pp_settings_core_{}_{}_{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn resolve_paths_priority_and_fallback() {
        let ov = OsStr::new("D:/custom/cfg.ini");
        let ad = OsStr::new("C:/Users/u/AppData/Roaming");
        assert_eq!(
            resolve_config_path(Some(ov), Some(ad)),
            Some(PathBuf::from("D:/custom/cfg.ini"))
        );
        assert_eq!(
            resolve_config_path(Some(OsStr::new("")), Some(ad)),
            Some(
                PathBuf::from("C:/Users/u/AppData/Roaming")
                    .join("PengPaiWubi")
                    .join("config.ini")
            )
        );
        assert_eq!(resolve_config_path(None, None), None);
        assert_eq!(
            resolve_data_dir(Some(OsStr::new("D:/ppdata")), Some(ad)),
            Some(PathBuf::from("D:/ppdata"))
        );
        assert_eq!(
            resolve_data_dir(None, Some(ad)),
            Some(PathBuf::from("C:/Users/u/AppData/Roaming").join("PengPaiWubi"))
        );
        let data = PathBuf::from("C:/d");
        assert_eq!(
            resolve_user_dir(Some(OsStr::new("E:/u")), Some(&data)),
            Some(PathBuf::from("E:/u"))
        );
        assert_eq!(
            resolve_user_dir(None, Some(&data)),
            Some(PathBuf::from("C:/d").join("user"))
        );
    }

    #[test]
    fn missing_file_defaults_and_apply_creates_preserving_style() {
        let tmp = temp_dir("create");
        let path = tmp.join("sub").join("config.ini");
        let mut s = Settings::from_path(Some(path.clone()));
        assert_eq!(s.value("candidate.count"), "8");
        assert_eq!(s.value("input.mixed_pinyin"), "true");
        s.apply(&[
            ("candidate.count", "5".to_string()),
            ("input.mixed_pinyin", "false".to_string()),
        ])
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("count = 5"), "{text}");
        assert!(text.contains("mixed_pinyin = false"), "{text}");
        let cfg = Config::from_text(&text);
        assert_eq!(cfg.candidate.count, 5);
        assert!(!cfg.input.mixed_pinyin);
        // 无残留临时文件
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn apply_preserves_comments_unknown_keys_and_external_edits() {
        let tmp = temp_dir("preserve");
        let path = tmp.join("config.ini");
        let original = "# 顶部注释\r\n[input]\r\nmixed_pinyin = true ; 行内注释\r\nfuture_key = keepme\r\n\r\n[unknown_section]\r\nabc = 123\r\n";
        fs::write(&path, original).unwrap();
        let mut s = Settings::from_path(Some(path.clone()));
        assert_eq!(s.value("input.mixed_pinyin"), "true");
        // 外部（TSF 状态条拖动）修改 statusbar.x/y；设置写回应保留
        let mut doc = IniDoc::parse(&fs::read_to_string(&path).unwrap());
        doc.set("statusbar.x", "12").unwrap();
        doc.set("statusbar.y", "-34").unwrap();
        fs::write(&path, doc.to_text()).unwrap();
        s.apply(&[("input.auto_phrase", "true".to_string())])
            .unwrap();
        let out = fs::read_to_string(&path).unwrap();
        assert!(out.contains("# 顶部注释"), "{out}");
        assert!(out.contains("future_key = keepme"), "{out}");
        assert!(out.contains("[unknown_section]"), "{out}");
        assert!(out.contains("abc = 123"), "{out}");
        assert!(out.contains("mixed_pinyin = true ; 行内注释"), "{out}");
        assert!(out.contains("auto_phrase = true"), "{out}");
        assert!(out.contains("[statusbar]"), "{out}");
        assert!(out.contains("x = 12"), "{out}");
        assert!(out.contains("y = -34"), "{out}");
        // 内存状态同步
        assert!(s.config().input.auto_phrase);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn concurrent_apply_merges_other_keys_under_lock() {
        let tmp = temp_dir("concurrent");
        let path = tmp.join("config.ini");
        fs::write(&path, "[statusbar]\nshow = true\n").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        {
            let p = path.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut s = Settings::from_path(Some(p));
                b.wait();
                for i in 0..4 {
                    let count = if i % 2 == 0 { "5" } else { "6" };
                    s.apply(&[("candidate.count", count.to_string())]).unwrap();
                }
            }));
        }
        {
            let p = path.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut s = Settings::from_path(Some(p));
                b.wait();
                for i in 0..4 {
                    let mixed = if i % 2 == 0 { "false" } else { "true" };
                    s.apply(&[("input.mixed_pinyin", mixed.to_string())])
                        .unwrap();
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
        assert_eq!(cfg.candidate.count, 6, "{text}");
        assert!(cfg.input.mixed_pinyin, "{text}");
        let leftovers: Vec<String> = fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn invalid_update_is_atomic_and_leaves_file_intact() {
        let tmp = temp_dir("invalid");
        let path = tmp.join("config.ini");
        let mut s = Settings::from_path(Some(path.clone()));
        s.apply(&[
            ("candidate.count", "6".to_string()),
            ("input.mixed_pinyin", "false".to_string()),
        ])
        .unwrap();
        let before = fs::read_to_string(&path).unwrap();
        // 批量中第二项非法（count 10 超范围）→ 第一项也不落盘
        let err = s
            .apply(&[
                ("input.auto_phrase", "true".to_string()),
                ("candidate.count", "10".to_string()),
            ])
            .unwrap_err();
        assert!(err.contains("candidate.count"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert!(!s.config().input.auto_phrase);
        // 翻页键冲突（prev == next）拒绝且不改文件
        let err = s.apply(&[("keys.page_prev", "=".to_string())]).unwrap_err();
        assert!(err.contains("keys.page_prev"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        // 单键非法值：枚举/范围/空字体
        for (k, v) in [
            ("candidate.orientation", "diagonal"),
            ("candidate.font_size", "40"),
            ("candidate.font", ""),
            ("input.enter_action", "bogus"),
            ("input.toggle_mode_key", "alt"),
        ] {
            assert!(s.apply(&[(k, v.to_string())]).is_err(), "{k}={v}");
        }
        // 校验预检不写盘
        let checked = s
            .check_updates(&[
                ("candidate.count", "9".to_string()),
                ("candidate.orientation", "vertical".to_string()),
            ])
            .unwrap();
        assert_eq!(
            checked,
            vec![
                ("candidate.count".to_string(), "9".to_string()),
                ("candidate.orientation".to_string(), "vertical".to_string())
            ]
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn enums_and_normalization_roundtrip() {
        let tmp = temp_dir("norm");
        let path = tmp.join("config.ini");
        let mut s = Settings::from_path(Some(path.clone()));
        s.apply(&[
            ("input.initial_mode", "CHINESE".to_string()),
            ("input.enter_action", "commit_raw".to_string()),
            ("input.toggle_mode_key", "off".to_string()),
            ("candidate.orientation", "vertical".to_string()),
            ("candidate.font_size", "20".to_string()),
            ("candidate.font", "Microsoft YaHei UI".to_string()),
            ("candidate.font_en", "Consolas".to_string()),
            ("candidate.show_hint", "false".to_string()),
            ("statusbar.show", "true".to_string()),
            ("keys.page_prev", "[".to_string()),
            ("keys.page_next", "]".to_string()),
            ("keys.toggle_punct", "ctrl+.".to_string()),
            ("keys.toggle_traditional", "ctrl+shift+f".to_string()),
            ("keys.phrase_panel", "ctrl+shift+z".to_string()),
            ("input.temp_pinyin_key", "`".to_string()),
            ("input.traditional", "true".to_string()),
            ("input.full_width", "true".to_string()),
            ("input.chinese_punct", "false".to_string()),
        ])
        .unwrap();
        let cfg = Config::from_text(&fs::read_to_string(&path).unwrap());
        assert_eq!(cfg.input.initial_mode.as_str(), "chinese");
        assert_eq!(cfg.input.enter_action.as_str(), "commit_raw");
        assert_eq!(cfg.input.toggle_mode_key.as_str(), "off");
        assert_eq!(cfg.candidate.orientation.as_str(), "vertical");
        assert_eq!(cfg.candidate.font_size, 20);
        assert_eq!(cfg.candidate.font, "Microsoft YaHei UI");
        assert_eq!(cfg.candidate.font_en, "Consolas");
        assert!(!cfg.candidate.show_hint);
        assert!(cfg.statusbar.show);
        assert_eq!(cfg.keys.page_prev, "[");
        assert_eq!(cfg.keys.page_next, "]");
        assert_eq!(cfg.keys.toggle_punct, "ctrl+.");
        assert_eq!(cfg.keys.toggle_traditional, "ctrl+shift+f");
        assert_eq!(cfg.keys.phrase_panel, "ctrl+shift+z");
        assert_eq!(cfg.input.temp_pinyin_key, '`');
        assert!(cfg.input.traditional);
        assert!(cfg.input.full_width);
        assert!(!cfg.input.chinese_punct);
        // 重新加载一致
        let s2 = Settings::from_path(Some(path));
        assert_eq!(s2.config().candidate.count, s.config().candidate.count);
        assert_eq!(s2.value("keys.page_next"), "]");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn open_folder_safe_mode_creates_dir() {
        let tmp = temp_dir("open");
        let d = tmp.join("PengPaiWubi").join("user");
        std::env::set_var("PP_SETTINGS_NO_LAUNCH", "1");
        open_folder(&d).unwrap();
        assert!(d.is_dir());
        // 测试结束清理环境变量（本进程内其他测试不依赖它）
        std::env::remove_var("PP_SETTINGS_NO_LAUNCH");
        let _ = fs::remove_dir_all(&tmp);
    }
}
