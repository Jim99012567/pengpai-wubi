//! 简体 → 繁体输出转换（OpenCC 1.1.9 `s2t` 首选映射；外部 `dict/base_s2t.tsv` 懒加载）。
//!
//! - 数据：`data/s2t/s2t.tsv`（单字 + 词组，Apache-2.0，见 `data/LICENSES/opencc.md`）；
//!   安装后位于 `<安装目录>\dict\base_s2t.tsv`，不嵌入 DLL（保持 x64≤1.2MB / x86≤1.0MB）。
//! - 路径顺序：`PP_S2T_PATH` → TSF 配置的 dict 目录 → 当前 exe 同目录 `dict/` →
//!   `%ProgramW6432%`/`%ProgramFiles%` → 仓库开发路径（仅构建/测试机）。
//! - 转换：词组最长匹配优先（最多 16 字），未命中词组则单字映射；ASCII 直接透传。
//!   文件缺失/损坏时全量透传原文（不 panic，不影响简体输入）。

use crate::types::EngineOutput;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 一条映射在 `text` 中的字节区间（UTF-8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct S2tEntry {
    key_off: u32,
    key_len: u16,
    val_off: u32,
    val_len: u16,
}

/// 已按 Unicode 码点排序的简繁映射表（键唯一）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S2tTable {
    text: Box<str>,
    entries: Vec<S2tEntry>,
    max_key_chars: usize,
}

impl S2tTable {
    /// 解析两列 TSV（`简体\t繁体`；忽略空行与 `#` 注释行；键须严格升序且唯一）。
    pub fn from_tsv(source: &str) -> Result<Self, String> {
        let body = source.strip_prefix('\u{feff}').unwrap_or(source);
        let mut text = String::with_capacity(source.len());
        let mut entries: Vec<S2tEntry> = Vec::new();
        let mut max_key_chars = 0usize;
        let mut last_key: Option<(usize, usize)> = None;
        for (idx, raw) in body.lines().enumerate() {
            let line = raw.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let ln = idx + 1;
            let Some((key, val)) = line.split_once('\t') else {
                return Err(format!("s2t.tsv:{ln}: 缺少制表符"));
            };
            if key.is_empty() || val.is_empty() || key.contains('\t') || val.contains('\t') {
                return Err(format!("s2t.tsv:{ln}: 键/值不得为空或含额外制表符"));
            }
            if let Some((off, len)) = last_key {
                let prev = &text[off..off + len];
                if prev >= key {
                    return Err(format!("s2t.tsv:{ln}: 键未严格升序或重复: {key:?}"));
                }
            }
            let key_off = text.len();
            text.push_str(key);
            let val_off = text.len();
            text.push_str(val);
            let key_len = u16::try_from(key.len()).map_err(|_| format!("s2t.tsv:{ln}: 键过长"))?;
            let val_len = u16::try_from(val.len()).map_err(|_| format!("s2t.tsv:{ln}: 值过长"))?;
            let key_off = u32::try_from(key_off).map_err(|_| "s2t.tsv: 文件过大".to_string())?;
            let val_off = u32::try_from(val_off).map_err(|_| "s2t.tsv: 文件过大".to_string())?;
            entries.push(S2tEntry {
                key_off,
                key_len,
                val_off,
                val_len,
            });
            last_key = Some((key_off as usize, key.len()));
            max_key_chars = max_key_chars.max(key.chars().count());
        }
        if entries.is_empty() {
            return Err("s2t.tsv: 表为空".to_string());
        }
        Ok(Self {
            text: text.into_boxed_str(),
            entries,
            max_key_chars,
        })
    }

    /// 条目数（单字 + 词组）。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 最长键字符数（当前数据为 16）。
    pub fn max_key_chars(&self) -> usize {
        self.max_key_chars
    }

    fn key(&self, e: &S2tEntry) -> &str {
        let start = e.key_off as usize;
        &self.text[start..start + e.key_len as usize]
    }

    fn val(&self, e: &S2tEntry) -> &str {
        let start = e.val_off as usize;
        &self.text[start..start + e.val_len as usize]
    }

    fn lookup(&self, key: &str) -> Option<&str> {
        let idx = self
            .entries
            .binary_search_by(|e| self.key(e).cmp(key))
            .ok()?;
        Some(self.val(&self.entries[idx]))
    }

    /// 把 `input` 转为繁体：优先最长词组匹配，否则单字映射，无映射字符原样保留。
    pub fn convert(&self, input: &str) -> String {
        if input.is_empty() || self.entries.is_empty() {
            return input.to_string();
        }
        let chars: Vec<(usize, char)> = input.char_indices().collect();
        let mut out = String::with_capacity(input.len() + input.len() / 2);
        let mut i = 0usize;
        while i < chars.len() {
            let (start, ch) = chars[i];
            if ch.is_ascii() {
                out.push(ch);
                i += 1;
                continue;
            }
            let remaining = chars.len() - i;
            let max_len = remaining.min(self.max_key_chars);
            let mut matched: Option<(&str, usize)> = None;
            for len in (2..=max_len).rev() {
                let end = if i + len < chars.len() {
                    chars[i + len].0
                } else {
                    input.len()
                };
                if let Some(val) = self.lookup(&input[start..end]) {
                    matched = Some((val, len));
                    break;
                }
            }
            if let Some((val, len)) = matched {
                out.push_str(val);
                i += len;
                continue;
            }
            let end = if i + 1 < chars.len() {
                chars[i + 1].0
            } else {
                input.len()
            };
            match self.lookup(&input[start..end]) {
                Some(val) => out.push_str(val),
                None => out.push(ch),
            }
            i += 1;
        }
        out
    }

    /// 从文件读取并校验。
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let data = std::fs::read_to_string(path)
            .map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
        Self::from_tsv(&data)
    }
}

fn table_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(v) = std::env::var_os("PP_S2T_PATH") {
        if !v.is_empty() {
            out.push(PathBuf::from(v));
        }
    }
    if let Some(dir) = crate::wubi_phrases::configured_dict_dir() {
        out.push(dir.join("base_s2t.tsv"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("dict").join("base_s2t.tsv"));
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
            .join("base_s2t.tsv"),
    );
    out.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("data")
            .join("s2t")
            .join("s2t.tsv"),
    );
    out
}

/// 进程级懒加载映射表（首次需要繁体输出时读盘一次；缺失/损坏缓存 `None`）。
pub fn global() -> Option<&'static S2tTable> {
    static TABLE: OnceLock<Option<S2tTable>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            for p in table_paths() {
                if p.is_file() {
                    if let Ok(t) = S2tTable::load_from_path(&p) {
                        return Some(t);
                    }
                }
            }
            None
        })
        .as_ref()
}

/// 按全局表转换 `text`；表不可用时原样返回。
pub fn to_traditional(text: &str) -> String {
    match global() {
        Some(t) => t.convert(text),
        None => text.to_string(),
    }
}

/// 引擎输出层转换：繁体态转换候选文本与上屏文本（`raw` 保持输入原码）。
pub fn convert_output(out: &mut EngineOutput) {
    if !out.mode.traditional {
        return;
    }
    if let Some(commit) = out.commit.as_mut() {
        commit.text = to_traditional(&commit.text).into_boxed_str();
    }
    for cand in &mut out.candidates.items {
        cand.text = to_traditional(&cand.text).into_boxed_str();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "发\t發\n发展\t發展\n只\t只\n后面\t後面\n头发\t頭髮\n";

    #[test]
    fn longest_phrase_first_and_ascii_passthrough() {
        let t = S2tTable::from_tsv(SAMPLE).unwrap();
        assert_eq!(t.len(), 5);
        assert_eq!(t.max_key_chars(), 2);
        assert_eq!(t.convert("头发"), "頭髮");
        assert_eq!(t.convert("发展"), "發展");
        assert_eq!(t.convert("后面"), "後面");
        assert_eq!(t.convert("发"), "發");
        assert_eq!(t.convert("只发"), "只發");
        assert_eq!(t.convert("未映射发, abc 123！"), "未映射發, abc 123！");
        assert_eq!(t.convert(""), "");
    }

    #[test]
    fn rejects_bad_tables() {
        assert!(S2tTable::from_tsv("").is_err());
        assert!(S2tTable::from_tsv("# only comment\n").is_err());
        assert!(S2tTable::from_tsv("无制表符\n").is_err());
        assert!(S2tTable::from_tsv("发\n").is_err());
        assert!(S2tTable::from_tsv("发\t發\textra\n").is_err());
        assert!(S2tTable::from_tsv("只\t只\n发\t發\n").is_err());
        assert!(S2tTable::from_tsv("发\t發\n发\t髮\n").is_err());
    }

    #[test]
    fn committed_table_matches_opencc_samples_and_counts() {
        let src = include_str!("../../../data/s2t/s2t.tsv");
        let t = S2tTable::from_tsv(src).expect("data/s2t/s2t.tsv 应可解析");
        assert_eq!(t.len(), 53_076);
        assert_eq!(t.max_key_chars(), 16);
        for (simp, trad) in [
            ("国", "國"),
            ("头发", "頭髮"),
            ("后面", "後面"),
            ("里面", "裏面"),
            ("干净", "乾淨"),
            ("关系", "關係"),
            ("制造", "製造"),
            ("一只", "一隻"),
            ("繁体输出", "繁體輸出"),
        ] {
            assert_eq!(t.convert(simp), trad, "{simp}");
        }
        assert_eq!(t.convert("简体中文，abc 123！"), "簡體中文，abc 123！");
    }
}
