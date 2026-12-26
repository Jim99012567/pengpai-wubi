//! T2.8 运行时基础拼音词典（`pppy`）加载：懒加载、进程内共享、缺失/损坏优雅降级纯五笔。
//!
//! - 路径：环境变量 `PP_PPY_PATH` 非空优先（自测/开发）；否则
//!   `%ProgramFiles%\PengPaiWubi\dict\base_pinyin.pppy`（安装布局，开发文档 §2.4）。
//! - 懒加载：`State::new_runtime` 只做路径存在性检查并返回 `LazyPinyin` 引用（不读文件）；
//!   首次拼音查询时才 `PppyDict::open`（mmap + 全量校验；一次打开进程内复用）。打开/校验失败
//!   记录 trace 并在之后返回 `available() == false`，引擎据此退回纯五笔（`state_machine`）。
//! - 文件缺失时 `base_pinyin()` 返回 `None`（引擎从未注入拼音词典 → 纯五笔）。
//! - 词典对象 `Box::leak` 为 `'static`（只加载一次，随进程存活；大小 ~2.8MB mmap 只读映射）。

use pp_core::pinyin_query::PinyinLookup;
use pp_core::PinyinHit;
use pp_dict::PppyDict;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::trace;

/// 解析基础拼音词典路径（可单测纯函数）：`PP_PPY_PATH` 非空优先，否则
/// `<ProgramFiles>\PengPaiWubi\dict\base_pinyin.pppy`；都不可用返回 `None`。
#[cfg(test)]
pub(crate) fn resolve_pinyin_path(
    override_val: Option<&OsStr>,
    program_files: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(v) = override_val {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    let pf = program_files.filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(pf)
            .join("PengPaiWubi")
            .join("dict")
            .join("base_pinyin.pppy"),
    )
}

/// 候选路径列表（按优先级）：`PP_PPY_PATH` 非空优先；否则 DDL 所在目录的 `dict/`、
/// DLL 父目录的 `dict/`（安装布局 `<root>\x64\PengPaiTSF.dll` → `<root>\dict\base_pinyin.pppy`，
/// 兼容自定义盘符安装）→ `ProgramW6432`/`ProgramFiles`/`C:\Program Files` 下的
/// `PengPaiWubi\dict\base_pinyin.pppy`。
pub(crate) fn resolve_pinyin_paths(
    override_val: Option<&OsStr>,
    module_dir: Option<&std::path::Path>,
    program_w6432: Option<&OsStr>,
    program_files: Option<&OsStr>,
) -> Vec<PathBuf> {
    if let Some(v) = override_val {
        if !v.is_empty() {
            return vec![PathBuf::from(v)];
        }
    }
    let mut out = Vec::new();
    if let Some(dir) = module_dir {
        out.push(dir.join("dict").join("base_pinyin.pppy"));
        if let Some(parent) = dir.parent() {
            out.push(parent.join("dict").join("base_pinyin.pppy"));
        }
    }
    let pf = program_w6432
        .filter(|v| !v.is_empty())
        .or_else(|| program_files.filter(|v| !v.is_empty()))
        .unwrap_or_else(|| OsStr::new(r"C:\Program Files"));
    out.push(
        PathBuf::from(pf)
            .join("PengPaiWubi")
            .join("dict")
            .join("base_pinyin.pppy"),
    );
    out
}

/// 运行时解析（T4.3 兼容修正）：`PP_PPY_PATH` 非空优先；否则优先 `ProgramW6432`（32 位宿主进程
/// 也能找到 64 位 Program Files 安装目录里的词典），再 `ProgramFiles`，两者都缺时回退
/// `C:\Program Files`（打包应用/AppContainer 环境可能不继承这些环境变量）。
#[cfg(test)]
pub(crate) fn resolve_pinyin_path_env(
    override_val: Option<&OsStr>,
    program_w6432: Option<&OsStr>,
    program_files: Option<&OsStr>,
) -> PathBuf {
    resolve_pinyin_paths(override_val, None, program_w6432, program_files)
        .into_iter()
        .next()
        .unwrap_or_else(|| {
            PathBuf::from(r"C:\Program Files")
                .join("PengPaiWubi")
                .join("dict")
                .join("base_pinyin.pppy")
        })
}

/// 懒加载拼音词典查询对象：首次查询时打开并校验 `pppy`，成功则缓存 `&'static PppyDict`；
/// 失败缓存 `None`（之后所有查询返回空，`available()` 为 false）。
pub(crate) struct LazyPinyin {
    path: PathBuf,
    dict: OnceLock<Option<&'static PppyDict>>,
}

impl LazyPinyin {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            dict: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn get(&self) -> Option<&'static PppyDict> {
        *self.dict.get_or_init(|| {
            let t0 = std::time::Instant::now();
            match PppyDict::open(&self.path) {
                Ok(dict) => {
                    let open_us = t0.elapsed().as_micros();
                    let leaked: &'static PppyDict = Box::leak(Box::new(dict));
                    let h = leaked.header();
                    trace::trace!(
                        "pinyin dict load path=\"{}\" ok=1 entries={} keys={} build_id=0x{:016x} open_us={open_us}",
                        self.path.display(),
                        h.entry_count,
                        h.key_count,
                        h.build_id
                    );
                    Some(leaked)
                }
                Err(e) => {
                    trace::trace!(
                        "pinyin dict load path=\"{}\" ok=0 err={}",
                        self.path.display(),
                        e.to_string().replace(['\r', '\n'], " ")
                    );
                    None
                }
            }
        })
    }
}

impl PinyinLookup for LazyPinyin {
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        match self.get() {
            Some(dict) => PinyinLookup::exact(dict, key, kind, limit),
            None => Vec::new(),
        }
    }

    fn prefix(&self, prefix: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        match self.get() {
            Some(dict) => PinyinLookup::prefix(dict, prefix, kind, limit),
            None => Vec::new(),
        }
    }

    fn available(&self) -> bool {
        // 尚未加载（或已成功加载）→ true；尝试加载且失败 → false（引擎退回纯五笔）。
        self.dict.get().is_none_or(|d| d.is_some())
    }
}

/// 解析词组包路径（与拼音词典同布局）：`PP_PHRASES_PATH` 非空优先；否则 DLL 所在目录/
/// 父目录的 `dict/base_phrases.pphr` → `ProgramW6432`/`ProgramFiles` 兜底；返回首个存在的文件。
pub(crate) fn resolve_phrases_path() -> Option<PathBuf> {
    if let Some(v) = crate::test_env_override("PP_PHRASES_PATH") {
        return Some(PathBuf::from(v));
    }
    let module_dir = pp_installer::current_module_path()
        .ok()
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let w6432 = std::env::var_os("ProgramW6432");
    let pf = std::env::var_os("ProgramFiles");
    let mut cands = Vec::new();
    if let Some(d) = &module_dir {
        cands.push(d.join("dict").join("base_phrases.pphr"));
        if let Some(parent) = d.parent() {
            cands.push(parent.join("dict").join("base_phrases.pphr"));
        }
    }
    let base = w6432
        .filter(|v| !v.is_empty())
        .or_else(|| pf.filter(|v| !v.is_empty()))
        .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Program Files"));
    cands.push(
        PathBuf::from(base)
            .join("PengPaiWubi")
            .join("dict")
            .join("base_phrases.pphr"),
    );
    cands.into_iter().find(|p| p.is_file())
}

/// 在 State 构建前把安装目录解析到的词典目录告知 pp-core（词组包/单字拼音包懒加载共用）。
/// 优先取解析到的词组包所在目录；否则按 DLL 模块父目录 `dict` 推断（文件缺失时交给默认解析）。
pub(crate) fn configure_phrases() {
    if let Some(p) = resolve_phrases_path() {
        pp_core::wubi_phrases::set_configured_path(Some(p.clone()));
        if let Some(dir) = p.parent() {
            pp_core::wubi_phrases::set_dict_dir(Some(dir.to_path_buf()));
        }
    } else if let Ok(module) = pp_installer::current_module_path() {
        if let Some(parent) = std::path::Path::new(&module)
            .parent()
            .and_then(|p| p.parent())
        {
            let dict = parent.join("dict");
            if dict.is_dir() {
                pp_core::wubi_phrases::set_dict_dir(Some(dict));
            }
        }
    }
}

/// 进程级基础拼音词典（按环境解析一次；`PP_PPY_PATH` / `%ProgramFiles%\PengPaiWubi\dict\base_pinyin.pppy`）。
/// 路径不可用/文件不存在时返回 `None` 并记 trace；文件存在时返回懒加载对象（首个查询才真正打开）。
pub(crate) fn base_pinyin() -> Option<&'static dyn PinyinLookup> {
    static GLOBAL: OnceLock<Option<&'static LazyPinyin>> = OnceLock::new();
    let entry = *GLOBAL.get_or_init(|| {
        let ov = crate::test_env_override("PP_PPY_PATH");
        let w6432 = std::env::var_os("ProgramW6432");
        let pf = std::env::var_os("ProgramFiles");
        let module_dir = pp_installer::current_module_path()
            .ok()
            .map(PathBuf::from)
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        let paths = resolve_pinyin_paths(
            ov.as_deref(),
            module_dir.as_deref(),
            w6432.as_deref(),
            pf.as_deref(),
        );
        let Some(path) = paths.iter().find(|p| p.is_file()).cloned() else {
            trace::trace!(
                "pinyin dict status=none reason=missing paths={:?}",
                paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
            );
            return None;
        };
        let lazy: &'static LazyPinyin = Box::leak(Box::new(LazyPinyin::new(path)));
        trace::trace!("pinyin dict status=lazy path=\"{}\"", lazy.path.display());
        Some(lazy)
    });
    entry.map(|l| l as &'static dyn PinyinLookup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pp_core::{Config, InputEvent, KeyEvent, PinyinHit as CoreHit};
    use pp_dict::{
        PppyBuilder, ENTRY_FLAG_CHAR, ENTRY_FLAG_WORD, KIND_FULL, KIND_INITIAL, KIND_SINGLE,
    };
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_path(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "pp_tsf_pppy_{}_{}_{}.pppy",
            std::process::id(),
            tag,
            n
        ))
    }

    /// 迷你拼音词典：`ni'hao→你好`、`ni'hao'a→你好啊`、简拼 `nh→你好`、单字 `ni→你`。
    fn mini_pppy() -> Vec<u8> {
        let mut b = PppyBuilder::new();
        b.add(KIND_FULL, "ni'hao", "你好", 500, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_FULL, "ni'hao'a", "你好啊", 300, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_INITIAL, "nh", "你好", 500, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_SINGLE, "ni", "你", 900, ENTRY_FLAG_CHAR)
            .unwrap();
        b.set_meta("source", "unit-test").unwrap();
        b.build().unwrap().bytes
    }

    struct TempFile(PathBuf);
    impl TempFile {
        fn new(tag: &str, bytes: &[u8]) -> Self {
            let p = temp_path(tag);
            fs::write(&p, bytes).unwrap();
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
    fn resolve_path_prefers_override_then_program_files() {
        let ov = OsStr::new(r"D:\tmp\custom.pppy");
        let pf = OsStr::new(r"C:\Program Files");
        assert_eq!(
            resolve_pinyin_path(Some(ov), Some(pf)),
            Some(PathBuf::from(r"D:\tmp\custom.pppy"))
        );
        assert_eq!(
            resolve_pinyin_path(None, Some(pf)),
            Some(
                PathBuf::from(pf)
                    .join("PengPaiWubi")
                    .join("dict")
                    .join("base_pinyin.pppy")
            )
        );
        assert_eq!(
            resolve_pinyin_path(Some(OsStr::new("")), Some(pf)),
            Some(
                PathBuf::from(pf)
                    .join("PengPaiWubi")
                    .join("dict")
                    .join("base_pinyin.pppy")
            )
        );
        assert_eq!(resolve_pinyin_path(None, None), None);
        assert_eq!(
            resolve_pinyin_path(Some(OsStr::new("")), Some(OsStr::new(""))),
            None
        );
    }

    #[test]
    fn lazy_loads_on_first_query_and_serves_hits() {
        let f = TempFile::new("good", &mini_pppy());
        let lazy = LazyPinyin::new(f.path().to_path_buf());
        assert_eq!(lazy.path(), f.path());
        assert!(lazy.available(), "加载前视为可用");
        let exact: Vec<CoreHit> = lazy.exact("ni'hao", KIND_FULL, 10);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].text, "你好");
        assert_eq!(exact[0].weight, 500);
        assert!(lazy.available());
        // 二次查询复用已加载词典；前缀/简拼/单字均可查
        let prefix: Vec<CoreHit> = lazy.prefix("ni'hao", KIND_FULL, 10);
        let texts: Vec<&str> = prefix.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(texts, vec!["你好", "你好啊"]);
        assert_eq!(lazy.exact("nh", KIND_INITIAL, 10)[0].text, "你好");
        assert_eq!(lazy.exact("ni", KIND_SINGLE, 10)[0].text, "你");
        assert!(lazy.exact("", KIND_FULL, 10).is_empty());
    }

    #[test]
    fn missing_or_corrupt_file_degrades_to_unavailable() {
        let missing = temp_path("missing");
        let lazy = LazyPinyin::new(missing);
        assert!(lazy.available(), "尚未尝试加载时视为可用");
        assert!(lazy.exact("ni'hao", KIND_FULL, 10).is_empty());
        assert!(!lazy.available(), "加载失败后应标记不可用");

        let f = TempFile::new("corrupt", b"NOT_PPPY garbage bytes");
        let lazy2 = LazyPinyin::new(f.path().to_path_buf());
        assert!(lazy2.available());
        assert!(lazy2.prefix("n", KIND_INITIAL, 10).is_empty());
        assert!(!lazy2.available());
    }

    #[test]
    fn state_with_pinyin_produces_mixed_candidates_and_config_toggle_restores_wubi() {
        let f = TempFile::new("state", &mini_pppy());
        let lazy: &'static LazyPinyin =
            Box::leak(Box::new(LazyPinyin::new(f.path().to_path_buf())));
        let st = crate::text_service::State::with_pinyin(99, Some(lazy));
        let now = 1_800_000_000;
        let mut last = None;
        for ch in "nihao".chars() {
            last = Some(st.calc_event(&InputEvent::Key(KeyEvent::char(ch)), false, now));
        }
        let calc = last.unwrap();
        assert_eq!(calc.output.candidates.items[0].text.as_ref(), "你好");
        // T2.8：拼音候选带五笔全码（UI `(全码)` 提示）+ 拼音来源 + 混输模式位
        assert_eq!(
            calc.output.candidates.items[0].wubi_code.as_deref(),
            Some("wqvb")
        );
        assert!(calc.output.candidates.items[0].source.is_pinyin());
        assert_eq!(
            calc.output.candidates.items[0].pinyin.as_deref(),
            Some("ni'hao")
        );
        assert!(calc.output.mode.mixed_pinyin);
        assert!(matches!(
            calc.op,
            Some(crate::text_service::EditOp::Start { ref raw }) if raw == "nihao"
        ));

        // 关闭混输（模拟配置重载后的 `Engine::set_config`）：第 5 字母忽略 + 蜂鸣，缓冲上限 4
        let mut cfg = Config::default();
        cfg.input.mixed_pinyin = false;
        st.engine.borrow_mut().set_config(cfg);
        let _ = st.calc_event(
            &InputEvent::Key(KeyEvent::key(pp_core::vk::ESCAPE)),
            false,
            now,
        );
        for ch in "niha".chars() {
            let _ = st.calc_event(&InputEvent::Key(KeyEvent::char(ch)), false, now);
        }
        let fifth = st.calc_event(&InputEvent::Key(KeyEvent::char('o')), false, now);
        assert!(fifth.output.beep, "纯五笔第 5 码应蜂鸣");
        assert!(!fifth.output.mode.mixed_pinyin);
        assert_eq!(st.engine.borrow().state().buffer, "niha");
        assert!(fifth.output.composition.is_some());
    }

    #[test]
    fn state_with_corrupt_pinyin_falls_back_to_wubi_after_first_query() {
        let f = TempFile::new("state_corrupt", b"NOT_PPPY garbage bytes");
        let lazy: &'static LazyPinyin =
            Box::leak(Box::new(LazyPinyin::new(f.path().to_path_buf())));
        let st = crate::text_service::State::with_pinyin(7, Some(lazy));
        let now = 1_800_000_000;
        let mut last = None;
        for ch in "nihao".chars() {
            last = Some(st.calc_event(&InputEvent::Key(KeyEvent::char(ch)), false, now));
        }
        let fifth = last.unwrap();
        // 首次拼音查询触发懒加载失败 → available=false → 引擎退回纯五笔（缓冲 4 上限）。
        assert!(fifth.output.beep, "纯五笔第 5 码应蜂鸣");
        assert_eq!(st.engine.borrow().state().buffer, "niha");
    }
    #[test]
    fn resolve_env_prefers_w6432_and_falls_back() {
        use std::ffi::OsStr;
        let got = resolve_pinyin_path_env(
            Some(OsStr::new("X:/override.pppy")),
            Some(OsStr::new("C:/Program Files")),
            Some(OsStr::new("C:/Program Files (x86)")),
        );
        assert_eq!(got, PathBuf::from("X:/override.pppy"));
        let got = resolve_pinyin_path_env(
            Some(OsStr::new("")),
            Some(OsStr::new("C:/Program Files")),
            Some(OsStr::new("C:/Program Files (x86)")),
        );
        assert_eq!(
            got,
            PathBuf::from("C:/Program Files")
                .join("PengPaiWubi")
                .join("dict")
                .join("base_pinyin.pppy")
        );
        let got = resolve_pinyin_path_env(Some(OsStr::new("")), None, Some(OsStr::new("C:/PF")));
        assert_eq!(
            got,
            PathBuf::from("C:/PF/PengPaiWubi/dict/base_pinyin.pppy")
        );
        let got = resolve_pinyin_path_env(None, None, None);
        assert_eq!(
            got,
            PathBuf::from(r"C:\Program Files\PengPaiWubi\dict\base_pinyin.pppy")
        );
        // 自定义盘符安装布局：DLL 在 <root>\x64，优先 <root>\dict（父目录），其次 <root>\x64\dict。
        let got = resolve_pinyin_paths(
            None,
            Some(std::path::Path::new(r"E:/Apps/PengPaiWubi/x64")),
            None,
            Some(OsStr::new(r"C:\Program Files")),
        );
        assert_eq!(
            got[0],
            PathBuf::from(r"E:/Apps/PengPaiWubi/x64/dict/base_pinyin.pppy")
        );
        assert_eq!(
            got[1],
            PathBuf::from(r"E:/Apps/PengPaiWubi/dict/base_pinyin.pppy")
        );
        assert_eq!(
            got[2],
            PathBuf::from(r"C:\Program Files/PengPaiWubi/dict/base_pinyin.pppy")
        );
        // 显式覆盖只返回该路径。
        let got = resolve_pinyin_paths(
            Some(OsStr::new("X:/custom.pppy")),
            Some(std::path::Path::new(r"E:/Apps/PengPaiWubi/x64")),
            None,
            None,
        );
        assert_eq!(got, vec![PathBuf::from("X:/custom.pppy")]);
    }
}
