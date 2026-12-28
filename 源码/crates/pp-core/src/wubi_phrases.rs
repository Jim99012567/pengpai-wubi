//! 五笔86 词组表（外部数据文件 `dict/base_phrases.pphr`，T4.6+ 修正）。
//!
//! 由 `data/pinyin/pinyin_words.tsv`（本已随包的 rime-pinyin-simp 多字词，Apache-2.0）
//! 按五笔86 词组编码规则生成 4 码词组；`build.rs` 生成 PPK1 压缩包，仓库内随包文件为
//! `data/wubi86/phrases.pphr`（安装后位于 `<安装目录>\dict\base_phrases.pphr`）。
//! 不嵌入 DLL（保持 x64≤1.2MB / x86≤1.0MB 体积指标），首次遇到 4 码输入时懒加载一次。
//!
//! - 编码规则与 [`crate::auto_phrase::auto_encode_wubi`] 一致：2 字各前 2 码、3 字 1+1+2、
//!   ≥4 字前 3 字首码 + 末字首码；所有单字必须在内嵌五笔字表有全码。
//! - 权重：源词频 × 4096（与单字 `chars.tsv` 权重同量纲）；同码按权重降序、文本 UTF-16 升序。
//! - 加载顺序：`PP_PHRASES_PATH` → 配置路径（TSF 按 DLL 安装目录解析）→ 当前 exe 同目录
//!   `dict/base_phrases.pphr` → `%ProgramW6432%`/`%ProgramFiles%` → 仓库开发路径
//!   （`CARGO_MANIFEST_DIR/../../data/wubi86/phrases.pphr`，仅开发/测试机器存在）。
//!   文件缺失/损坏时优雅退化为无词组（单字/用户词仍可用）。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhraseEntry {
    pub code: crate::ShortStr<5>,
    pub weight: u32,
    pub text_off: u32,
    pub text_len: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WubiPhrases {
    pub entries: Vec<PhraseEntry>,
    pub text: Box<str>,
}

static CONFIGURED_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static CONFIGURED_DICT_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// 设置安装词典目录（TSF/设置 exe 解析出的 `dict` 目录；词组包与单字拼音包共用）。
pub fn set_dict_dir(dir: Option<PathBuf>) {
    if let Ok(mut g) = CONFIGURED_DICT_DIR.lock() {
        *g = dir;
    }
}

/// 当前配置的词典目录（供单字拼音包路径解析）。
pub(crate) fn configured_dict_dir() -> Option<PathBuf> {
    CONFIGURED_DICT_DIR.lock().ok().and_then(|g| g.clone())
}

/// 设置词组包路径（TSF 在 DLL 同目录/父目录解析后调用；也可用 `PP_PHRASES_PATH` 覆盖）。
/// 必须在进程内首次查询词组之前调用才生效（`WubiIndex::embedded` 懒加载一次后缓存）。
pub fn set_configured_path(path: Option<PathBuf>) {
    if let Ok(mut g) = CONFIGURED_PATH.lock() {
        *g = path;
    }
}

/// 运行时按优先级解析的候选路径列表。
pub fn candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(g) = CONFIGURED_PATH.lock() {
        if let Some(p) = g.as_ref() {
            out.push(p.clone());
        }
    }
    if let Some(dir) = configured_dict_dir() {
        out.push(dir.join("base_phrases.pphr"));
    }
    if let Some(v) = std::env::var_os("PP_PHRASES_PATH") {
        if !v.is_empty() {
            out.push(PathBuf::from(v));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("dict").join("base_phrases.pphr"));
        }
    }
    let pf = std::env::var_os("ProgramW6432")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()))
        .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Program Files"));
    out.push(
        PathBuf::from(pf)
            .join("PengPaiWubi")
            .join("dict")
            .join("base_phrases.pphr"),
    );
    // 开发/测试（在构建机上运行 cargo test / tsf-host 调试产物）
    out.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("data")
            .join("wubi86")
            .join("phrases.pphr"),
    );
    out
}

/// 读取首个存在的词组包并按 PPK1 解码；全部缺失/损坏返回 `None`（优雅退化）。
pub(crate) fn load_configured() -> Option<WubiPhrases> {
    for p in candidate_paths() {
        if p.is_file() {
            match std::fs::read(&p)
                .map_err(|e| e.to_string())
                .and_then(|b| crate::packed::load_wubi_phrases(&b))
            {
                Ok(t) => return Some(t),
                Err(_) => continue,
            }
        }
    }
    None
}

impl WubiPhrases {
    /// 当前安装/开发环境词组条数（供设置程序词库页展示；文件缺失返回 0）。
    pub fn configured_count() -> usize {
        load_configured().map_or(0, |p| p.len())
    }

    pub fn from_bytes(data: &[u8]) -> Result<WubiPhrases, String> {
        crate::packed::load_wubi_phrases(data)
    }

    pub fn load_from_path(path: &Path) -> Result<WubiPhrases, String> {
        let data = std::fs::read(path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
        Self::from_bytes(&data)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn entry_text(&self, e: &PhraseEntry) -> &str {
        let start = e.text_off as usize;
        let end = start + e.text_len as usize;
        &self.text[start..end]
    }

    /// 恰为 `code`（4 位小写 a–y）的词组（按权重降序）。
    pub fn exact<'a>(&'a self, code: &str) -> impl Iterator<Item = (&'a str, u32)> + 'a {
        let start = self.entries.partition_point(|e| &*e.code < code);
        let end = self.entries.partition_point(|e| &*e.code <= code);
        self.entries[start..end]
            .iter()
            .map(move |e| (self.entry_text(e), e.weight))
    }

    /// 是否存在编码以 `prefix` 开头且更长的词组（`prefix` 为 1–3 位小写 a–y）。
    /// 用于空码取消判定：当前前缀虽无候选，但继续输入可成为完整四码词组时不能清空缓冲。
    pub fn has_longer_prefix(&self, prefix: &str) -> bool {
        if prefix.is_empty() || prefix.len() >= 4 {
            return false;
        }
        let start = self.entries.partition_point(|e| &*e.code < prefix);
        self.entries.get(start).is_some_and(|e| {
            let code: &str = &e.code;
            code.len() > prefix.len() && code.starts_with(prefix)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_phrase_pack_matches_build_generator() {
        let committed = include_bytes!("../../../data/wubi86/phrases.pphr");
        let generated = include_bytes!(concat!(env!("OUT_DIR"), "/wubi86_phrases.pack"));
        assert_eq!(
            committed.len(),
            generated.len(),
            "data/wubi86/phrases.pphr 过期：请从 target/.../build/pp-core-*/out/wubi86_phrases.pack 重新复制"
        );
        assert!(
            committed == generated,
            "data/wubi86/phrases.pphr 与生成器输出不一致"
        );
    }

    #[test]
    fn committed_pinyin_chars_pack_matches_build_generator() {
        let committed = include_bytes!("../../../data/pinyin/pinyin_chars.pack");
        let generated = include_bytes!(concat!(env!("OUT_DIR"), "/pinyin_chars.pack"));
        assert_eq!(
            committed.len(),
            generated.len(),
            "data/pinyin/pinyin_chars.pack 过期"
        );
        assert!(
            committed == generated,
            "pinyin_chars.pack 与生成器输出不一致"
        );
    }

    #[test]
    fn loaded_phrase_table_has_common_words() {
        let p = load_configured().expect("phrases.pphr 应可加载（开发路径）");
        assert!(p.len() > 40_000, "len={}", p.len());
        let got: Vec<(&str, u32)> = p.exact("xtgf").collect();
        assert_eq!(got, vec![("终于", 20574 * 4096)]);
        let got2: Vec<&str> = p.exact("ftha").map(|(t, _)| t).collect();
        assert_eq!(got2, vec!["考虑", "老虎"]);
        assert_eq!(p.exact("zzzz").count(), 0);
    }

    #[test]
    fn phrase_entries_sorted_by_code_and_well_formed() {
        let p = load_configured().expect("phrases.pphr");
        for w in p.entries.windows(2) {
            assert!(w[0].code <= w[1].code, "未按码升序");
        }
        for e in &p.entries {
            assert_eq!(e.code.len(), 4);
            assert!(e.text_off as usize + e.text_len as usize <= p.text.len());
            assert!(e.weight > 0);
            let t = p.entry_text(e);
            assert!((2..=4).contains(&t.chars().count()), "词长异常: {t:?}");
        }
    }

    #[test]
    fn corrupt_pack_is_rejected() {
        assert!(WubiPhrases::from_bytes(b"NOTPHRASE").is_err());
        assert!(WubiPhrases::from_bytes(b"PPK1").is_err());
    }
}
