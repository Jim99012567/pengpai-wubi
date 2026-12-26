//! 拼音基础数据（T1.6）：`data/pinyin/{syllables,pinyin_chars,pinyin_words}.tsv` 的解析、校验与只读模型。
//!
//! 文件格式（UTF-8，容忍 BOM；LF/CRLF；`#` 开头为注释行，空行忽略；列以 `\t` 分隔，字段去首尾空白）：
//! - `syllables.tsv`：`输入音节\t规范音节`。输入音节为 1–6 位小写 `a`–`z`；规范音节是词典使用的形式
//!   （`lve→lue`、`nve→nue` 为兼容别名，其余 `规范=输入`）。按输入音节字节序升序、唯一。
//! - `pinyin_chars.tsv`：`字\t拼音\t权重`。拼音为**规范音节**（小写 `a`–`z`，`ü` 写作 `v`）；多音字多行，
//!   权重高者在前（主音）；按 `(字码点, 权重降序, 拼音)` 升序；同 `(字, 拼音)` 唯一。
//! - `pinyin_words.tsv`：`拼音(空格分音节)\t词\t权重`。音节全为规范音节；音节数 == 词字数；词长 1–32，
//!   不含空白/控制字符；权重 ≥ 1；按 `(拼音, 权重降序, 词码点)` 升序；同 `(拼音, 词)` 唯一。
//!
//! 校验（`validate`，问题列表上限 60 条）：
//! 1. 音节表非空、有序唯一；每个规范音节自身必须是表内音节且 `canonical(规范)=规范`（无链式/悬空映射）；
//! 2. 单字表：列/字/拼音/权重结构合法；拼音必须为规范音节；有序、无重复 `(字, 拼音)`；
//! 3. 词表：结构合法；每个音节为规范音节；音节数 == 词字数；权重 ≥ 1；有序、无重复 `(拼音, 词)`。
//!
//! 来源与许可证：`data/LICENSES/pinyin-simp.md`（Apache-2.0，词表/单字/音节主来源）与
//! `pinyin-data.md`（MIT，GB2312 缺字补全 + 12 个补充音节）。[`SyllableTable::embedded`]（4KB）与
//! [`PinyinChars::embedded`]（186KB）编译期内嵌；词表（48k 行/1.08MB）不进运行时，T1.7 由 `dict-builder`
//! 读盘构建 `pppy`（[`PinyinWords::parse`] 对 `&str` 工作，测试/工具直接用）。
//!
//! 缺失字回退策略：`pinyin_chars.tsv` 覆盖 GB2312 全部 6,763 字与五笔字表 70,391 字中的 16,486 字；
//! 其余字（多为生僻/非 BMP）没有拼音读音 → 拼音通道不产生该字的单字候选，五笔通道照常；
//! 自动造词/学习需要拼音键时，含缺拼音字的词跳过拼音键（只保留五笔码）。

use std::sync::OnceLock;

pub const SYLLABLES_FILE: &str = "syllables.tsv";
pub const PINYIN_CHARS_FILE: &str = "pinyin_chars.tsv";
pub const PINYIN_WORDS_FILE: &str = "pinyin_words.tsv";

/// 拼音音节最大长度（字母数；最长 `zhuang`/`chuang`/`shuang` = 6）。
pub const MAX_SYLLABLE_LEN: usize = 6;
/// 词表最大词长（字）。
pub const MAX_WORD_LEN: usize = 32;

fn is_lower_alpha(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase())
}

fn valid_syllable_shape(s: &str) -> bool {
    is_lower_alpha(s) && s.len() <= MAX_SYLLABLE_LEN
}

/// 遍历数据行（跳过 BOM、空行、`#` 注释行）；返回 `(1 起始行号, 原始行)`。
fn data_rows(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    body.lines().enumerate().filter_map(|(i, line)| {
        let t = line.trim_start();
        if t.is_empty() || t.starts_with('#') {
            None
        } else {
            Some((i + 1, line))
        }
    })
}

fn push_capped(issues: &mut Vec<String>, msg: String) {
    const CAP: usize = 60;
    if issues.len() < CAP {
        issues.push(msg);
    } else if issues.len() == CAP {
        issues.push("…（更多问题已省略）".to_string());
    }
}

// ---------------------------------------------------------------------------
// 音节表 syllables.tsv
// ---------------------------------------------------------------------------

/// 音节表一行（`输入音节 → 规范音节`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyllableEntry {
    pub input: Box<str>,
    pub canonical: Box<str>,
}

/// 音节表校验统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyllableStats {
    /// 全部输入音节数（含别名）
    pub syllables: usize,
    /// 别名数（`输入 != 规范`，如 lve/nve）
    pub aliases: usize,
}

/// 拼音音节表（按 `input` 字节序升序，二分查找）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyllableTable {
    pub entries: Vec<SyllableEntry>,
}

impl SyllableTable {
    /// 解析 `syllables.tsv`（仅结构检查；语义/排序由 [`Self::validate`] 检查）。
    pub fn parse(text: &str) -> Result<Self, Vec<String>> {
        let mut entries = Vec::new();
        let mut issues = Vec::new();
        for (ln, line) in data_rows(text) {
            let f: Vec<&str> = line.split('\t').map(str::trim).collect();
            if f.len() != 2 {
                push_capped(
                    &mut issues,
                    format!(
                        "{SYLLABLES_FILE}:{ln}: 应有 2 列（输入音节\\t规范音节），实为 {}",
                        f.len()
                    ),
                );
                continue;
            }
            if !valid_syllable_shape(f[0]) {
                push_capped(
                    &mut issues,
                    format!(
                        "{SYLLABLES_FILE}:{ln}: 输入音节须为 1–{MAX_SYLLABLE_LEN} 位小写 a–z: {:?}",
                        f[0]
                    ),
                );
                continue;
            }
            if !valid_syllable_shape(f[1]) {
                push_capped(
                    &mut issues,
                    format!(
                        "{SYLLABLES_FILE}:{ln}: 规范音节须为 1–{MAX_SYLLABLE_LEN} 位小写 a–z: {:?}",
                        f[1]
                    ),
                );
                continue;
            }
            entries.push(SyllableEntry {
                input: f[0].into(),
                canonical: f[1].into(),
            });
        }
        if issues.is_empty() {
            Ok(Self { entries })
        } else {
            Err(issues)
        }
    }

    /// 校验音节表语义：非空、按输入升序且唯一、规范音节存在且指向自身。
    pub fn validate(&self) -> Result<SyllableStats, Vec<String>> {
        let mut issues = Vec::new();
        if self.entries.is_empty() {
            push_capped(&mut issues, format!("{SYLLABLES_FILE}: 表为空"));
            return Err(issues);
        }
        let mut aliases = 0usize;
        for (i, e) in self.entries.iter().enumerate() {
            if i > 0 {
                let prev = self.entries[i - 1].input.as_ref();
                if prev == e.input.as_ref() {
                    push_capped(
                        &mut issues,
                        format!("{SYLLABLES_FILE}: 输入音节重复: {:?}", e.input.as_ref()),
                    );
                } else if prev > e.input.as_ref() {
                    push_capped(
                        &mut issues,
                        format!(
                            "{SYLLABLES_FILE}: 未按输入音节升序: {:?} 在 {:?} 之后",
                            e.input.as_ref(),
                            prev
                        ),
                    );
                }
            }
            if e.input != e.canonical {
                aliases += 1;
            }
            // 规范音节须是表内音节，且其规范形为自身（禁止链式/悬空）
            match self.lookup(&e.canonical) {
                None => push_capped(
                    &mut issues,
                    format!(
                        "{SYLLABLES_FILE}: 规范音节 {:?}（输入 {:?}）不在表中",
                        e.canonical.as_ref(),
                        e.input.as_ref()
                    ),
                ),
                Some(c2) if c2 != e.canonical.as_ref() => push_capped(
                    &mut issues,
                    format!(
                        "{SYLLABLES_FILE}: 规范音节 {:?} 又指向 {:?}（链式映射不允许）",
                        e.canonical.as_ref(),
                        c2
                    ),
                ),
                Some(_) => {}
            }
        }
        if issues.is_empty() {
            Ok(SyllableStats {
                syllables: self.entries.len(),
                aliases,
            })
        } else {
            Err(issues)
        }
    }

    /// 编译期内嵌仓库 `data/pinyin/syllables.tsv`（单测保证合法）。
    pub fn embedded() -> &'static SyllableTable {
        static TABLE: OnceLock<SyllableTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            Self::parse(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../data/pinyin/syllables.tsv"
            )))
            .unwrap_or_else(|e| panic!("内嵌 data/pinyin/syllables.tsv 解析失败: {}", e.join("; ")))
        })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 精确查找：返回规范音节（`lve → lue`、`lue → lue`）；未知名返回 `None`。
    pub fn lookup(&self, input: &str) -> Option<&str> {
        self.entries
            .binary_search_by(|e| e.input.as_ref().cmp(input))
            .ok()
            .map(|i| self.entries[i].canonical.as_ref())
    }

    /// 是否为合法输入音节（含别名）。
    pub fn contains(&self, input: &str) -> bool {
        self.lookup(input).is_some()
    }

    /// 是否为词典可用的规范音节（`lookup(s) == Some(s)`）。
    pub fn is_canonical(&self, syl: &str) -> bool {
        self.lookup(syl) == Some(syl)
    }

    /// 是否为某个规范音节的**真前缀**（未完成音节，如 `zh`、`zho`、`h`）。
    ///
    /// 只接受小写 `a`–`z`；`prefix` 本身是完整音节或无任何规范音节以它开头（且更长）时返回 false。
    pub fn is_proper_syllable_prefix(&self, prefix: &str) -> bool {
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_lowercase()) {
            return false;
        }
        self.entries.iter().any(|e| {
            let c = e.canonical.as_ref();
            c.len() > prefix.len() && c.starts_with(prefix)
        })
    }

    /// 全部别名（`输入 != 规范`）。
    pub fn aliases(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .filter(|e| e.input != e.canonical)
            .map(|e| (e.input.as_ref(), e.canonical.as_ref()))
    }
}

// ---------------------------------------------------------------------------
// 单字拼音表 pinyin_chars.tsv
// ---------------------------------------------------------------------------

/// 单字拼音表一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinCharRow {
    pub ch: char,
    /// 去调拼音（规范音节 1–6 位 a–z，`v` 表 `ü`）；内联定长存储（T4.4 省内存）。
    pub pinyin: crate::ShortStr<6>,
    pub weight: u32,
}

/// 单字拼音表校验统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PinyinCharsStats {
    /// 行数（字 × 读音）
    pub rows: usize,
    /// 不同字数
    pub chars: usize,
    /// 权重为 0 的行数（补全/生僻字）
    pub zero_weight_rows: usize,
    /// 多音字（≥2 行）字数
    pub polyphone_chars: usize,
    /// 单字最大读音数
    pub max_readings: usize,
    pub max_weight: u32,
}

/// 单字拼音表（按 `(字码点, 权重降序, 拼音)` 升序；按字二分取读音切片）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PinyinChars {
    pub rows: Vec<PinyinCharRow>,
}

/// 单字拼音包候选路径（见 [`PinyinChars::embedded`]）。
fn pinyin_chars_paths() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut out = Vec::new();
    if let Some(v) = std::env::var_os("PP_PINYIN_CHARS_PATH") {
        if !v.is_empty() {
            out.push(PathBuf::from(v));
        }
    }
    if let Some(dir) = crate::wubi_phrases::configured_dict_dir() {
        out.push(dir.join("pinyin_chars.pack"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("dict").join("pinyin_chars.pack"));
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
            .join("pinyin_chars.pack"),
    );
    out.push(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("data")
            .join("pinyin")
            .join("pinyin_chars.pack"),
    );
    out
}

impl PinyinChars {
    /// 解析 `pinyin_chars.tsv`（仅结构检查）。
    pub fn parse(text: &str) -> Result<Self, Vec<String>> {
        let mut rows = Vec::new();
        let mut issues = Vec::new();
        for (ln, line) in data_rows(text) {
            let f: Vec<&str> = line.split('\t').map(str::trim).collect();
            if f.len() != 3 {
                push_capped(
                    &mut issues,
                    format!(
                        "{PINYIN_CHARS_FILE}:{ln}: 应有 3 列（字\\t拼音\\t权重），实为 {}",
                        f.len()
                    ),
                );
                continue;
            }
            let mut cs = f[0].chars();
            let (Some(ch), None) = (cs.next(), cs.next()) else {
                push_capped(
                    &mut issues,
                    format!("{PINYIN_CHARS_FILE}:{ln}: 第一列须为单个字符: {:?}", f[0]),
                );
                continue;
            };
            if ch.is_whitespace() || ch.is_control() {
                push_capped(
                    &mut issues,
                    format!("{PINYIN_CHARS_FILE}:{ln}: 字不得为空白/控制字符: {ch:?}"),
                );
                continue;
            }
            if !valid_syllable_shape(f[1]) {
                push_capped(
                    &mut issues,
                    format!(
                        "{PINYIN_CHARS_FILE}:{ln}: 拼音须为 1–{MAX_SYLLABLE_LEN} 位小写 a–z: {:?}",
                        f[1]
                    ),
                );
                continue;
            }
            let Ok(weight) = f[2].parse::<u32>() else {
                push_capped(
                    &mut issues,
                    format!("{PINYIN_CHARS_FILE}:{ln}: 权重不是 u32: {:?}", f[2]),
                );
                continue;
            };
            rows.push(PinyinCharRow {
                ch,
                pinyin: f[1].into(),
                weight,
            });
        }
        if issues.is_empty() {
            Ok(Self { rows })
        } else {
            Err(issues)
        }
    }

    /// 校验：拼音为规范音节；按 `(字码点, 权重降序, 拼音)` 升序；同 `(字, 拼音)` 唯一。
    pub fn validate(&self, syllables: &SyllableTable) -> Result<PinyinCharsStats, Vec<String>> {
        let mut issues = Vec::new();
        if self.rows.is_empty() {
            push_capped(&mut issues, format!("{PINYIN_CHARS_FILE}: 表为空"));
            return Err(issues);
        }
        let mut stats = PinyinCharsStats {
            rows: self.rows.len(),
            ..Default::default()
        };
        for (i, r) in self.rows.iter().enumerate() {
            if !syllables.is_canonical(&r.pinyin) {
                push_capped(
                    &mut issues,
                    format!(
                        "{PINYIN_CHARS_FILE}:{i}: 拼音 {:?}（字 {}）不是规范音节",
                        r.pinyin.as_ref(),
                        r.ch
                    ),
                );
            }
            if let Some(p) = i.checked_sub(1).map(|j| &self.rows[j]) {
                if r.ch == p.ch {
                    if r.pinyin == p.pinyin {
                        push_capped(
                            &mut issues,
                            format!(
                                "{PINYIN_CHARS_FILE}:{i}: ({}, {:?}) 重复",
                                r.ch,
                                r.pinyin.as_ref()
                            ),
                        );
                    } else if r.weight > p.weight || (r.weight == p.weight && r.pinyin < p.pinyin) {
                        push_capped(
                            &mut issues,
                            format!(
                                "{PINYIN_CHARS_FILE}:{i}: 同字 {} 未按权重降序/拼音升序（{:?} {} 在 {:?} {} 之后）",
                                r.ch, p.pinyin, p.weight, r.pinyin, r.weight
                            ),
                        );
                    }
                } else if r.ch < p.ch {
                    push_capped(
                        &mut issues,
                        format!(
                            "{PINYIN_CHARS_FILE}:{i}: 未按字码点升序（{} 在 {} 之后）",
                            r.ch, p.ch
                        ),
                    );
                }
            }
            if r.weight == 0 {
                stats.zero_weight_rows += 1;
            }
            stats.max_weight = stats.max_weight.max(r.weight);
            let is_first_of_char = i == 0 || self.rows[i - 1].ch != r.ch;
            if is_first_of_char {
                stats.chars += 1;
                // 统计该字读音数
                let mut n = 1usize;
                let mut j = i + 1;
                while j < self.rows.len() && self.rows[j].ch == r.ch {
                    n += 1;
                    j += 1;
                }
                stats.max_readings = stats.max_readings.max(n);
                if n > 1 {
                    stats.polyphone_chars += 1;
                }
            }
        }
        if issues.is_empty() {
            Ok(stats)
        } else {
            Err(issues)
        }
    }

    /// 运行时单字拼音表（外部 `dict/pinyin_chars.pack`，PPK1；首次查询时懒加载一次）。
    /// 路径：`PP_PINYIN_CHARS_PATH` → 配置 dict 目录（TSF/设置 exe 同目录 `dict`）→ 当前
    /// exe 同目录 `dict` → `%ProgramW6432%`/`%ProgramFiles%` → 仓库开发路径
    /// （`CARGO_MANIFEST_DIR/../../data/pinyin/pinyin_chars.pack`，仅构建机存在）。
    /// 文件缺失/损坏退化为空表（仅纯五笔仍可用，不 panic）。
    pub fn embedded() -> &'static PinyinChars {
        static TABLE: OnceLock<Option<PinyinChars>> = OnceLock::new();
        static EMPTY: OnceLock<PinyinChars> = OnceLock::new();
        let got = TABLE.get_or_init(|| {
            for p in pinyin_chars_paths() {
                if p.is_file() {
                    let res = std::fs::read(&p)
                        .map_err(|e| e.to_string())
                        .and_then(|b| crate::packed::load_pinyin_chars(&b));
                    if let Ok(t) = res {
                        return Some(t);
                    }
                }
            }
            None
        });
        got.as_ref()
            .unwrap_or_else(|| EMPTY.get_or_init(PinyinChars::default))
    }

    /// 某字的全部读音行（按权重降序、拼音升序）；无该字返回空切片。
    pub fn readings(&self, ch: char) -> &[PinyinCharRow] {
        let lo = self.rows.partition_point(|r| r.ch < ch);
        let hi = self.rows.partition_point(|r| r.ch <= ch);
        &self.rows[lo..hi]
    }

    /// 主音（权重最高、同权拼音最小者）；缺失字（无拼音）返回 `None`（回退：仅五笔）。
    pub fn primary(&self, ch: char) -> Option<&PinyinCharRow> {
        self.readings(ch).first()
    }

    /// 某字拥有的读音（规范音节）列表。
    pub fn pinyins(&self, ch: char) -> Vec<&str> {
        self.readings(ch)
            .iter()
            .map(|r| r.pinyin.as_ref())
            .collect()
    }
}

// ---------------------------------------------------------------------------
// 词表 pinyin_words.tsv
// ---------------------------------------------------------------------------

/// 词表一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinWordRow {
    /// 空格分音节的规范拼音（如 `ni hao`）。
    pub pinyin: Box<str>,
    pub word: Box<str>,
    pub weight: u32,
}

impl PinyinWordRow {
    /// 全拼键：音节以 `'` 连接（如 `ni'hao`）。
    pub fn full_key(&self) -> String {
        self.pinyin.replace(' ', "'")
    }

    /// 简拼键：各音节首字母连写（如 `ni hao → nh`、`zhong guo ren min → zgrm`）。
    pub fn initial_key(&self) -> String {
        self.pinyin
            .split(' ')
            .filter_map(|s| s.chars().next())
            .collect()
    }
}

/// 词表校验统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PinyinWordsStats {
    pub rows: usize,
    /// 不同词数（含 125 个多音词占两行）
    pub unique_words: usize,
    /// 两种及以上读音的词数
    pub multi_reading_words: usize,
    pub len2: usize,
    pub len3: usize,
    pub len4: usize,
    pub max_word_len: usize,
    pub max_syllables: usize,
    pub min_weight: u32,
    pub max_weight: u32,
}

/// 拼音词表（按 `(拼音, 权重降序, 词码点)` 升序）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PinyinWords {
    pub rows: Vec<PinyinWordRow>,
}

impl PinyinWords {
    /// 解析 `pinyin_words.tsv`（仅结构检查）。
    pub fn parse(text: &str) -> Result<Self, Vec<String>> {
        let mut rows = Vec::new();
        let mut issues = Vec::new();
        for (ln, line) in data_rows(text) {
            let f: Vec<&str> = line.split('\t').map(str::trim).collect();
            if f.len() != 3 {
                push_capped(
                    &mut issues,
                    format!(
                        "{PINYIN_WORDS_FILE}:{ln}: 应有 3 列（拼音\\t词\\t权重），实为 {}",
                        f.len()
                    ),
                );
                continue;
            }
            // 拼音串：空格分音节，每节 1–6 位 a–z
            if f[0].is_empty() || !f[0].split(' ').all(valid_syllable_shape) {
                push_capped(
                    &mut issues,
                    format!(
                        "{PINYIN_WORDS_FILE}:{ln}: 拼音须为空格分隔的 1–{MAX_SYLLABLE_LEN} 位小写 a–z 音节: {:?}",
                        f[0]
                    ),
                );
                continue;
            }
            let word = f[1];
            let n = word.chars().count();
            if n == 0 || n > MAX_WORD_LEN {
                push_capped(
                    &mut issues,
                    format!(
                        "{PINYIN_WORDS_FILE}:{ln}: 词长须 1–{MAX_WORD_LEN}: {:?}",
                        word
                    ),
                );
                continue;
            }
            if word.chars().any(|c| c.is_whitespace() || c.is_control()) {
                push_capped(
                    &mut issues,
                    format!("{PINYIN_WORDS_FILE}:{ln}: 词含空白/控制字符: {word:?}"),
                );
                continue;
            }
            let Ok(weight) = f[2].parse::<u32>() else {
                push_capped(
                    &mut issues,
                    format!("{PINYIN_WORDS_FILE}:{ln}: 权重不是 u32: {:?}", f[2]),
                );
                continue;
            };
            rows.push(PinyinWordRow {
                pinyin: f[0].into(),
                word: word.into(),
                weight,
            });
        }
        if issues.is_empty() {
            Ok(Self { rows })
        } else {
            Err(issues)
        }
    }

    /// 校验：音节为规范音节、音节数==词字数、权重 ≥ 1、按 `(拼音, 权重降序, 词码点)` 升序、`(拼音, 词)` 唯一。
    pub fn validate(&self, syllables: &SyllableTable) -> Result<PinyinWordsStats, Vec<String>> {
        let mut issues = Vec::new();
        if self.rows.is_empty() {
            push_capped(&mut issues, format!("{PINYIN_WORDS_FILE}: 表为空"));
            return Err(issues);
        }
        let mut stats = PinyinWordsStats {
            rows: self.rows.len(),
            min_weight: u32::MAX,
            ..Default::default()
        };
        for (i, r) in self.rows.iter().enumerate() {
            let toks: Vec<&str> = r.pinyin.split(' ').collect();
            let nchars = r.word.chars().count();
            if toks.len() != nchars {
                push_capped(
                    &mut issues,
                    format!(
                        "{PINYIN_WORDS_FILE}:{i}: 音节数 {} != 词字数 {}（{} / {:?}）",
                        toks.len(),
                        nchars,
                        r.word.as_ref(),
                        r.pinyin.as_ref()
                    ),
                );
            }
            for t in &toks {
                if !syllables.is_canonical(t) {
                    push_capped(
                        &mut issues,
                        format!(
                            "{PINYIN_WORDS_FILE}:{i}: 音节 {:?} 不是规范音节（词 {}）",
                            t, r.word
                        ),
                    );
                }
            }
            if r.weight == 0 {
                push_capped(
                    &mut issues,
                    format!("{PINYIN_WORDS_FILE}:{i}: 词权重须 ≥ 1: {}", r.word),
                );
            }
            if let Some(p) = i.checked_sub(1).map(|j| &self.rows[j]) {
                let word_cmp = r.word.encode_utf16().cmp(p.word.encode_utf16());
                let bad = match r.pinyin.cmp(&p.pinyin) {
                    std::cmp::Ordering::Less => true,
                    std::cmp::Ordering::Equal => {
                        r.word == p.word
                            || r.weight > p.weight
                            || (r.weight == p.weight && word_cmp.is_lt())
                    }
                    std::cmp::Ordering::Greater => false,
                };
                if r.pinyin == p.pinyin && r.word == p.word {
                    push_capped(
                        &mut issues,
                        format!(
                            "{PINYIN_WORDS_FILE}:{i}: ({:?}, {}) 重复",
                            r.pinyin.as_ref(),
                            r.word
                        ),
                    );
                } else if bad {
                    push_capped(
                        &mut issues,
                        format!(
                            "{PINYIN_WORDS_FILE}:{i}: 未按 (拼音, 权重降序, 词码点) 升序: {:?}/{} 在 {:?}/{} 之后",
                            r.pinyin.as_ref(),
                            r.word,
                            p.pinyin.as_ref(),
                            p.word
                        ),
                    );
                }
            }
            stats.min_weight = stats.min_weight.min(r.weight);
            stats.max_weight = stats.max_weight.max(r.weight);
            stats.max_word_len = stats.max_word_len.max(nchars);
            stats.max_syllables = stats.max_syllables.max(toks.len());
            match nchars {
                2 => stats.len2 += 1,
                3 => stats.len3 += 1,
                4 => stats.len4 += 1,
                _ => {}
            }
        }
        // 词去重统计
        let mut words: Vec<&str> = self.rows.iter().map(|r| r.word.as_ref()).collect();
        words.sort_unstable();
        let total = words.len();
        words.dedup();
        stats.unique_words = words.len();
        stats.multi_reading_words = total - words.len();
        if stats.rows == 0 {
            stats.min_weight = 0;
        }
        if issues.is_empty() {
            Ok(stats)
        } else {
            Err(issues)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syll() -> &'static SyllableTable {
        SyllableTable::embedded()
    }

    fn chars() -> &'static PinyinChars {
        PinyinChars::embedded()
    }

    fn mini_syll() -> SyllableTable {
        // 按输入音节字节序升序：a < hao < lue < lve < ni
        let t = SyllableTable::parse("a\ta\nhao\thao\nlue\tlue\nlve\tlue\nni\tni\n").unwrap();
        t.validate().expect("mini 音节表应合法");
        t
    }

    fn rs(t: &PinyinChars, ch: char) -> Vec<(&str, u32)> {
        t.readings(ch)
            .iter()
            .map(|r| (r.pinyin.as_ref(), r.weight))
            .collect()
    }

    // ---- 内嵌真实数据锁定 ----

    #[test]
    fn embedded_syllables_valid_and_locked() {
        let t = syll();
        let s = t.validate().expect("内嵌 syllables.tsv 必须通过校验");
        assert_eq!(s.syllables, 427);
        assert_eq!(s.aliases, 2);
        // 别名：lve/nve → lue/nue；规范形自身
        assert_eq!(t.lookup("lve"), Some("lue"));
        assert_eq!(t.lookup("lue"), Some("lue"));
        assert_eq!(t.lookup("nve"), Some("nue"));
        assert_eq!(t.lookup("nue"), Some("nue"));
        assert!(t.is_canonical("lue") && t.is_canonical("nue"));
        assert!(!t.is_canonical("lve") && !t.is_canonical("nve"));
        // 兼容/特殊音节存在
        for s in [
            "a", "ai", "an", "ang", "ao", "e", "ei", "en", "eng", "er", "o", "ou", "ni", "hao",
            "zhong", "guo", "ren", "min", "lv", "nv", "lue", "nue", "biang", "rua", "m", "n", "ng",
            "hm", "lo", "yo", "fiao",
        ] {
            assert!(t.contains(s), "缺少音节 {s}");
        }
        assert!(!t.contains("abc"));
        assert!(!t.contains(""));
        assert!(!t.contains("NI"));
        let al: Vec<(&str, &str)> = t.aliases().collect();
        assert_eq!(al, vec![("lve", "lue"), ("nve", "nue")]);
        // 升序、二分查找自洽
        assert!(t.entries.windows(2).all(|w| w[0].input < w[1].input));
        for e in &t.entries {
            assert_eq!(t.lookup(&e.input), Some(e.canonical.as_ref()));
        }
    }

    #[test]
    fn embedded_chars_valid_and_locked() {
        let t = chars();
        let st = t
            .validate(syll())
            .expect("内嵌 pinyin_chars.tsv 必须通过校验");
        assert_eq!(st.rows, 17064);
        assert_eq!(st.chars, 16486);
        assert_eq!(st.zero_weight_rows, 1731); // 1714（pinyin_simp 权重 0）+ 17（GB2312 补全）
        assert_eq!(st.polyphone_chars, 537);
        assert_eq!(st.max_readings, 4);
        assert!(st.max_weight >= 4_800_000);

        // 样本：多音字（权重降序）
        assert_eq!(rs(t, '行'), vec![("xing", 35822), ("hang", 3209)]);
        assert_eq!(t.primary('中').unwrap().pinyin.as_ref(), "zhong");
        assert_eq!(t.primary('的').unwrap().pinyin.as_ref(), "de");
        assert_eq!(t.primary('的').unwrap().weight, 4828294);
        // ü→v 风格与 lue/nue
        assert_eq!(t.primary('绿').unwrap().pinyin.as_ref(), "lv");
        assert_eq!(t.pinyins('绿'), vec!["lv", "lu"]);
        assert_eq!(t.primary('女').unwrap().pinyin.as_ref(), "nv");
        assert_eq!(t.primary('略').unwrap().pinyin.as_ref(), "lue");
        assert_eq!(t.primary('虐').unwrap().pinyin.as_ref(), "nue");
        assert_eq!(t.primary('率').unwrap().pinyin.as_ref(), "lv");
        // 同权多音行按拼音升序（嗯 en/n/ng 同权 31982）
        assert_eq!(
            rs(t, '嗯'),
            vec![("en", 31982), ("n", 31982), ("ng", 31982)]
        );
        assert_eq!(t.primary('嗯').unwrap().pinyin.as_ref(), "en");
        // GB2312 补全字（pinyin-data 来源，权重 0）
        let fang = t.readings('匚');
        assert_eq!(fang.len(), 1);
        assert_eq!(fang[0].pinyin.as_ref(), "fang");
        assert_eq!(fang[0].weight, 0);
        assert_eq!(t.pinyins('擗'), vec!["bo", "pi"]); // 均权重 0 → 按拼音升序
                                                       // 未收录字 → None（缺失字回退：仅五笔；生僻字 龘 则已收录）
        assert!(t.primary('㠭').is_none());
        assert!(t.primary('𠉎').is_none());
        assert!(t.readings('𠀀').is_empty());
        assert_eq!(t.primary('龘').unwrap().pinyin.as_ref(), "da");
        // 读音切片有序且与 partition_point 自洽
        for ch in ['一', '行', '中', '嗯', '的', '绿'] {
            let r = t.readings(ch);
            assert!(!r.is_empty());
            assert!(r.windows(2).all(|w| {
                w[0].weight > w[1].weight
                    || (w[0].weight == w[1].weight && w[0].pinyin <= w[1].pinyin)
            }));
        }
    }

    // ---- 解析/校验拒绝坏数据 ----

    #[test]
    fn syllable_parse_and_validate_errors() {
        assert!(SyllableTable::parse("a\n").is_err()); // 1 列
        assert!(SyllableTable::parse("a\ta\textra\n").is_err()); // 3 列
        assert!(SyllableTable::parse("A\ta\n").is_err()); // 大写
        assert!(SyllableTable::parse("a\tb\n").is_ok()); // 结构 ok（语义交给 validate）
        assert!(SyllableTable::parse("\n# only comment\n")
            .unwrap()
            .validate()
            .is_err()); // 空表
                        // 未排序
        let t = SyllableTable::parse("ni\tni\nhao\thao\n").unwrap();
        assert!(t.validate().unwrap_err().iter().any(|m| m.contains("升序")));
        // 重复
        let t = SyllableTable::parse("ni\tni\nni\tni\n").unwrap();
        assert!(t.validate().unwrap_err().iter().any(|m| m.contains("重复")));
        // 规范音节不在表
        let t = SyllableTable::parse("lve\tlue\n").unwrap();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("不在表中")));
        // 链式映射 lvo→lve→lue
        let t = SyllableTable::parse("lue\tlue\nlve\tlue\nlvo\tlve\n").unwrap();
        // lvo 的规范 lve 存在于表中但 canonical(lve)=lue ≠ lve → 链式报错（按输入升序 lue<lve<lvo ✓）
        let e = t.validate().unwrap_err();
        assert!(e.iter().any(|m| m.contains("链式")), "{e:?}");
    }

    #[test]
    fn chars_validate_errors() {
        let s = mini_syll();
        // 解析错误
        assert!(PinyinChars::parse("你\tni\n").is_err()); // 2 列
        assert!(PinyinChars::parse("你好\tni\t1\n").is_err()); // 多字符
        assert!(PinyinChars::parse("你\tNI\t1\n").is_err()); // 大写
        assert!(PinyinChars::parse("你\tni\tx\n").is_err()); // 权重非法
        assert!(PinyinChars::parse("你\tni\t-1\n").is_err());
        // 非规范音节（用别名 lve 写单字表 → 拒绝）
        let c = PinyinChars::parse("略\tlve\t5\n").unwrap();
        assert!(c
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("规范音节")));
        // 未知音节
        let c = PinyinChars::parse("略\txyz\t5\n").unwrap();
        assert!(c
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("规范音节")));
        // 未按权重降序
        let c = PinyinChars::parse("你\tni\t1\n你\thao\t9\n").unwrap();
        assert!(c
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("权重降序")));
        // 重复 (字, 拼音)
        let c = PinyinChars::parse("你\tni\t9\n你\tni\t9\n").unwrap();
        assert!(c
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("重复")));
        // 未按字码点升序（哈 U+54C8 > 你 U+4F60，降序）
        let c = PinyinChars::parse("哈\thao\t9\n你\tni\t1\n").unwrap();
        assert!(c
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("码点")));
        // 合法 mini（按码点升序：你 < 哈）
        let good = PinyinChars::parse("你\tni\t5\n哈\thao\t2\n").unwrap();
        let st = good.validate(&s).unwrap();
        assert_eq!(
            (st.rows, st.chars, st.polyphone_chars, st.max_readings),
            (2, 2, 0, 1)
        );
        assert_eq!(good.readings('你').len(), 1);
        assert!(good.primary('哈').is_some());
        assert!(good.primary('无').is_none());
    }

    #[test]
    fn words_validate_errors() {
        let s = mini_syll();
        // 解析错误
        assert!(PinyinWords::parse("ni hao\t你好\n").is_err()); // 2 列
        assert!(PinyinWords::parse("ni hao\t你 好\t1\n").is_err()); // 词含空白
        assert!(PinyinWords::parse("ni\thao\t1\n").is_ok()); // 结构 ok；音节数!=字数由 validate 抓
        assert!(PinyinWords::parse("ni\t\t1\n").is_err()); // 词为空
                                                           // 音节数 != 字数
        let w = PinyinWords::parse("ni\thao\t1\n").unwrap();
        assert!(w
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("音节数")));
        // 非规范音节
        let w = PinyinWords::parse("lve\t略\t1\n").unwrap();
        assert!(w
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("规范音节")));
        // 未知音节
        let w = PinyinWords::parse("xyz\t你\t1\n").unwrap();
        assert!(w
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("规范音节")));
        // 权重 0 拒绝
        let w = PinyinWords::parse("ni\t你\t0\n").unwrap();
        assert!(w
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("≥ 1")));
        // 未排序（权重升序）
        let w = PinyinWords::parse("ni hao\t你好\t1\nni hao\t你号\t9\n").unwrap();
        assert!(w
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("升序")));
        // 重复 (拼音, 词)
        let w = PinyinWords::parse("ni hao\t你好\t9\nni hao\t你好\t9\n").unwrap();
        assert!(w
            .validate(&s)
            .unwrap_err()
            .iter()
            .any(|m| m.contains("重复")));
        // 合法 mini
        let w = PinyinWords::parse("ni hao\t你好\t9\nni hao\t你号\t3\n").unwrap();
        let st = w.validate(&s).unwrap();
        assert_eq!(st.rows, 2);
        assert_eq!(st.unique_words, 2);
        assert_eq!((st.len2, st.len3, st.len4), (2, 0, 0));
        assert_eq!((st.min_weight, st.max_weight), (3, 9));
    }

    #[test]
    fn word_keys_and_multi_reading_stats() {
        let row = PinyinWordRow {
            pinyin: "zhong guo ren min".into(),
            word: "中国人民".into(),
            weight: 1364,
        };
        assert_eq!(row.full_key(), "zhong'guo'ren'min");
        assert_eq!(row.initial_key(), "zgrm");
        let row2 = PinyinWordRow {
            pinyin: "ni hao".into(),
            word: "你好".into(),
            weight: 20728,
        };
        assert_eq!(row2.full_key(), "ni'hao");
        assert_eq!(row2.initial_key(), "nh");

        let s = mini_syll();
        // 同一词两种读音：各占一行；unique_words=1、multi_reading_words=1
        let rows = PinyinWords {
            rows: vec![
                PinyinWordRow {
                    pinyin: "ni hao".into(),
                    word: "你好".into(),
                    weight: 9,
                },
                PinyinWordRow {
                    pinyin: "ni ni".into(),
                    word: "你好".into(),
                    weight: 3,
                },
            ],
        };
        let st = rows.validate(&s).unwrap();
        assert_eq!(st.unique_words, 1);
        assert_eq!(st.multi_reading_words, 1);
    }

    #[test]
    fn bom_crlf_comments_tolerated() {
        let t = SyllableTable::parse("\u{feff}# c\r\na\ta\r\nni\tni\r\n").unwrap();
        let st = t.validate().unwrap();
        assert_eq!(st.syllables, 2);
        let c = PinyinChars::parse("\u{feff}你\tni\t5\r\n").unwrap();
        assert!(c.validate(&t).is_ok());
    }

    #[test]
    fn proper_syllable_prefix_checks() {
        let t = SyllableTable::embedded();
        // 真前缀：本身不是完整音节，但存在更长的规范音节以它开头
        assert!(t.is_proper_syllable_prefix("zh"));
        assert!(t.is_proper_syllable_prefix("zho"));
        assert!(t.is_proper_syllable_prefix("h"));
        assert!(t.is_proper_syllable_prefix("x"));
        assert!(t.is_proper_syllable_prefix("zhuan")); // → zhuang
        assert!(!t.is_proper_syllable_prefix("zhuang")); // 完整音节且无更长扩展
                                                         // 完整音节若同时是更长音节前缀（如 "an" → "ang"）也返回 true（供 DP 判断前缀可扩展）
        assert!(t.is_proper_syllable_prefix("an"));
        assert!(t.is_proper_syllable_prefix("li"));
        // 非前缀 / 非法
        assert!(!t.is_proper_syllable_prefix(""));
        assert!(!t.is_proper_syllable_prefix("v"));
        assert!(!t.is_proper_syllable_prefix("ZH"));
        assert!(!t.is_proper_syllable_prefix("zh1"));
        assert!(!t.is_proper_syllable_prefix("zhuangz")); // 超过最长音节
    }
}
