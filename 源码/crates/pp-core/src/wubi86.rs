//! 五笔 86 基础字表（T1.2）：`data/wubi86/{roots,chars,jian1,jian2,jian3}.tsv` 的解析、校验与只读模型。
//!
//! 文件格式（UTF-8，容忍 BOM；LF/CRLF；`#` 开头为注释行，空行忽略；列以 `\t` 分隔，字段去首尾空白）：
//! - `roots.tsv`：`键\t助记词`（25 行，键 a–y，每键一条）
//! - `chars.tsv`：`字\t全码\t权重`（单字全码 1–4 位 a–y；允许重码；每字仅一条；按 `(全码, 权重降序, 字码点)` 升序）
//! - `jian1.tsv` / `jian2.tsv` / `jian3.tsv`：`简码\t字\t权重`（分别 1/2/3 位；按 `(简码, 权重降序, 字码点)` 升序）
//!
//! 校验规则（[`Wubi86Tables::validate`]）：
//! 1. roots 恰 25 条、键为 a–y 各一次、助记词非空；
//! 2. chars 非空；码长 1–4 且仅含 a–y（无 `z`）；字为单个非空白/非控制字符；同字不得重复出现；有序；
//! 3. jian1 恰 25 条：码为 a–y 各一次、字互不重复且在 chars 中；**不要求**简码是全码前缀（86 一级简码有 7 字如「以/不/有/为/这/民/发」取首笔规则，非全码前缀）；
//! 4. jian2 非空：码长 2、码唯一（同一 2 码只对应 1 字，86 二级简码每个简码唯一）、字在 chars 中且其全码以该简码为**严格前缀**；有序；
//! 5. jian3 非空：码长 3、字在 chars 中且其全码长 4 并以该简码为**严格前缀**（同一 3 码允许 1–2 字重码）；有序。
//!
//! [`Wubi86Tables::embedded`] 编译期内嵌仓库 `data/wubi86/*.tsv`（T1.3 查询直接用；单测保证数据合法）。

use std::collections::HashMap;
use std::sync::OnceLock;

pub const ROOTS_FILE: &str = "roots.tsv";
pub const CHARS_FILE: &str = "chars.tsv";
pub const JIAN1_FILE: &str = "jian1.tsv";
pub const JIAN2_FILE: &str = "jian2.tsv";
pub const JIAN3_FILE: &str = "jian3.tsv";

/// 五笔 86 的 25 个键（a–y，无 z）。
pub const ROOT_KEYS: [char; 25] = [
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y',
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootEntry {
    pub key: char,
    /// 字根助记词。
    pub text: Box<str>,
}

/// 单字全码条目（`chars.tsv` 一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharEntry {
    pub ch: char,
    /// 五笔全码（1–4 位 a–y）；内联定长存储（T4.4 省内存）。
    pub code: crate::ShortStr<5>,
    pub weight: u32,
}

/// 简码条目（`jian1/2/3.tsv` 一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JianEntry {
    /// 简码（1–3 位 a–y）。
    pub code: crate::ShortStr<5>,
    pub ch: char,
    pub weight: u32,
}

/// 校验通过后的统计摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Wubi86Stats {
    pub roots: usize,
    pub chars: usize,
    /// 全码 4 位的单字数
    pub chars_full4: usize,
    /// 全码 3 位的单字数
    pub chars_full3: usize,
    pub jian1: usize,
    pub jian2: usize,
    pub jian3: usize,
    /// 全码重码组数（同码 ≥2 字的码数）
    pub char_collision_codes: usize,
    /// 单码最大重码字数
    pub max_collision: usize,
    /// 权重为 0 的单字数（生僻字）
    pub zero_weight_chars: usize,
    pub max_weight: u32,
    /// 非 BMP（码点 > U+FFFF）单字数
    pub non_bmp_chars: usize,
}

/// 五笔 86 基础字表（只读内存模型）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wubi86Tables {
    pub roots: Vec<RootEntry>,
    pub chars: Vec<CharEntry>,
    pub jian1: Vec<JianEntry>,
    pub jian2: Vec<JianEntry>,
    pub jian3: Vec<JianEntry>,
}

fn is_code_char(c: char) -> bool {
    ('a'..='y').contains(&c)
}

fn code_valid(code: &str) -> bool {
    let n = code.chars().count();
    (1..=4).contains(&n) && code.chars().all(is_code_char)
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

fn take<T>(r: Result<Vec<T>, Vec<String>>, issues: &mut Vec<String>) -> Vec<T> {
    match r {
        Ok(v) => v,
        Err(e) => {
            issues.extend(e);
            Vec::new()
        }
    }
}

/// 解析 `roots.tsv`（仅结构检查；键集合/数量由 `validate` 检查）。
pub fn parse_roots(text: &str) -> Result<Vec<RootEntry>, Vec<String>> {
    let mut out = Vec::new();
    let mut issues = Vec::new();
    for (ln, line) in data_rows(text) {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        if f.len() != 2 {
            push_capped(
                &mut issues,
                format!(
                    "{ROOTS_FILE}:{ln}: 应有 2 列（键\\t助记词），实为 {}",
                    f.len()
                ),
            );
            continue;
        }
        let mut kc = f[0].chars();
        let key = kc.next();
        if key.is_none() || kc.next().is_some() {
            push_capped(
                &mut issues,
                format!("{ROOTS_FILE}:{ln}: 键须为单个字符: {:?}", f[0]),
            );
            continue;
        }
        let key = key.unwrap();
        if f[1].is_empty() {
            push_capped(
                &mut issues,
                format!("{ROOTS_FILE}:{ln}: 助记词为空（键 {key}）"),
            );
            continue;
        }
        out.push(RootEntry {
            key,
            text: f[1].into(),
        });
    }
    if issues.is_empty() {
        Ok(out)
    } else {
        Err(issues)
    }
}

/// 解析 `chars.tsv`（仅结构检查：列数、单字、权重整数；码合法性与排序由 `validate` 检查）。
pub fn parse_chars(text: &str) -> Result<Vec<CharEntry>, Vec<String>> {
    let mut out = Vec::new();
    let mut issues = Vec::new();
    for (ln, line) in data_rows(text) {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        if f.len() != 3 {
            push_capped(
                &mut issues,
                format!(
                    "{CHARS_FILE}:{ln}: 应有 3 列（字\\t全码\\t权重），实为 {}",
                    f.len()
                ),
            );
            continue;
        }
        let mut cc = f[0].chars();
        let ch = cc.next();
        if ch.is_none() || cc.next().is_some() {
            push_capped(
                &mut issues,
                format!("{CHARS_FILE}:{ln}: 字列须为单个字符: {:?}", f[0]),
            );
            continue;
        }
        let ch = ch.unwrap();
        let weight = match f[2].parse::<u32>() {
            Ok(w) => w,
            Err(_) => {
                push_capped(
                    &mut issues,
                    format!("{CHARS_FILE}:{ln}: 权重不是 u32: {:?}", f[2]),
                );
                continue;
            }
        };
        out.push(CharEntry {
            ch,
            code: f[1].into(),
            weight,
        });
    }
    if issues.is_empty() {
        Ok(out)
    } else {
        Err(issues)
    }
}

/// 解析 `jian1/2/3.tsv`（仅结构检查；`file` 用于错误信息）。
pub fn parse_jian(file: &str, text: &str) -> Result<Vec<JianEntry>, Vec<String>> {
    let mut out = Vec::new();
    let mut issues = Vec::new();
    for (ln, line) in data_rows(text) {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        if f.len() != 3 {
            push_capped(
                &mut issues,
                format!(
                    "{file}:{ln}: 应有 3 列（简码\\t字\\t权重），实为 {}",
                    f.len()
                ),
            );
            continue;
        }
        let mut cc = f[1].chars();
        let ch = cc.next();
        if ch.is_none() || cc.next().is_some() {
            push_capped(
                &mut issues,
                format!("{file}:{ln}: 字列须为单个字符: {:?}", f[1]),
            );
            continue;
        }
        let ch = ch.unwrap();
        let weight = match f[2].parse::<u32>() {
            Ok(w) => w,
            Err(_) => {
                push_capped(
                    &mut issues,
                    format!("{file}:{ln}: 权重不是 u32: {:?}", f[2]),
                );
                continue;
            }
        };
        out.push(JianEntry {
            code: f[0].into(),
            ch,
            weight,
        });
    }
    if issues.is_empty() {
        Ok(out)
    } else {
        Err(issues)
    }
}

fn is_skippable_char(c: char) -> bool {
    c.is_whitespace() || c.is_control()
}

impl Wubi86Tables {
    /// 解析五份文本并校验；任一结构/校验问题都返回错误列表（不 panic）。
    pub fn parse(
        roots_text: &str,
        chars_text: &str,
        jian1_text: &str,
        jian2_text: &str,
        jian3_text: &str,
    ) -> Result<Self, Vec<String>> {
        let mut issues = Vec::new();
        let roots = take(parse_roots(roots_text), &mut issues);
        let chars = take(parse_chars(chars_text), &mut issues);
        let jian1 = take(parse_jian(JIAN1_FILE, jian1_text), &mut issues);
        let jian2 = take(parse_jian(JIAN2_FILE, jian2_text), &mut issues);
        let jian3 = take(parse_jian(JIAN3_FILE, jian3_text), &mut issues);
        if !issues.is_empty() {
            return Err(issues);
        }
        let tables = Self {
            roots,
            chars,
            jian1,
            jian2,
            jian3,
        };
        tables.validate()?;
        Ok(tables)
    }

    /// 编译期内嵌仓库 `data/wubi86/*.tsv`（T4.4 起为 `build.rs` 打包压缩的 PPK1 数据，
    /// 直接解码为内存表；与按 TSV 文本解析的结果逐字段一致，见 `tests/packed_tables.rs`）。
    pub fn embedded() -> &'static Wubi86Tables {
        static TABLES: OnceLock<Wubi86Tables> = OnceLock::new();
        TABLES.get_or_init(|| {
            crate::packed::load_wubi86()
                .unwrap_or_else(|e| panic!("内嵌 data/wubi86 打包字表解码失败: {e}"))
        })
    }

    /// 校验全部字表，返回统计；失败返回问题列表。
    pub fn validate(&self) -> Result<Wubi86Stats, Vec<String>> {
        let mut issues: Vec<String> = Vec::new();

        // ---- roots ----
        if self.roots.len() != 25 {
            push_capped(
                &mut issues,
                format!("roots.tsv: 应有 25 行，实为 {}", self.roots.len()),
            );
        }
        let mut seen_keys = [false; 25];
        for r in &self.roots {
            let idx = (r.key as u32).wrapping_sub('a' as u32) as usize;
            if !ROOT_KEYS.contains(&r.key) {
                push_capped(
                    &mut issues,
                    format!("roots.tsv: 非法键 {:?}（只允许 a–y）", r.key),
                );
                continue;
            }
            if seen_keys[idx] {
                push_capped(&mut issues, format!("roots.tsv: 键 {} 重复", r.key));
            }
            seen_keys[idx] = true;
            if r.text.trim().is_empty() {
                push_capped(&mut issues, format!("roots.tsv: 键 {} 助记词为空", r.key));
            }
        }
        for (i, seen) in seen_keys.iter().enumerate() {
            if !seen && self.roots.len() == 25 {
                push_capped(&mut issues, format!("roots.tsv: 缺少键 {}", ROOT_KEYS[i]));
            }
        }

        // ---- chars ----
        if self.chars.is_empty() {
            push_capped(&mut issues, "chars.tsv: 不能为空".to_string());
        }
        let mut char_full: HashMap<char, &str> = HashMap::with_capacity(self.chars.len());
        let mut prev: Option<(&str, u32, char)> = None;
        let mut collisions: usize = 0;
        let mut max_collision: usize = 0;
        let mut run_len: usize = 0;
        let mut prev_code: Option<&str> = None;
        let mut full4 = 0usize;
        let mut full3 = 0usize;
        let mut zero_weight = 0usize;
        let mut max_weight = 0u32;
        let mut non_bmp = 0usize;
        for (i, e) in self.chars.iter().enumerate() {
            let ln = i + 1;
            if !code_valid(&e.code) {
                push_capped(
                    &mut issues,
                    format!(
                        "chars.tsv:{ln}: 全码非法（须 1–4 位 a–y）: {:?}（字 {}）",
                        &*e.code, e.ch
                    ),
                );
            }
            if is_skippable_char(e.ch) {
                push_capped(
                    &mut issues,
                    format!("chars.tsv:{ln}: 字为空白/控制字符 U+{:04X}", e.ch as u32),
                );
            }
            if e.ch as u32 > 0xFFFF {
                non_bmp += 1;
            }
            match char_full.entry(e.ch) {
                std::collections::hash_map::Entry::Occupied(o) => {
                    push_capped(
                        &mut issues,
                        format!(
                            "chars.tsv:{ln}: 字 {} 重复出现（首次全码 {:?}，再次 {:?}）",
                            e.ch,
                            o.get(),
                            &*e.code
                        ),
                    );
                }
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(&e.code);
                }
            }
            // 排序：(code 升序, weight 降序, ch 升序)
            let cur = (&*e.code, e.weight, e.ch);
            if let Some(p) = prev {
                let ord = p.0.cmp(cur.0).then(cur.1.cmp(&p.1)).then(p.2.cmp(&cur.2));
                if ord == std::cmp::Ordering::Greater {
                    push_capped(
                        &mut issues,
                        format!(
                            "chars.tsv:{ln}: 乱序（应 全码升序/权重降序/字升序）: {:?}",
                            line_hint(cur)
                        ),
                    );
                }
            }
            prev = Some(cur);
            // 重码统计（按连续同码组）
            if prev_code == Some(&*e.code) {
                run_len += 1;
            } else {
                if run_len >= 2 {
                    collisions += 1;
                    max_collision = max_collision.max(run_len);
                }
                run_len = 1;
                prev_code = Some(&e.code);
            }
            match e.code.chars().count() {
                4 => full4 += 1,
                3 => full3 += 1,
                _ => {}
            }
            if e.weight == 0 {
                zero_weight += 1;
            }
            max_weight = max_weight.max(e.weight);
        }
        if run_len >= 2 {
            collisions += 1;
            max_collision = max_collision.max(run_len);
        }

        // ---- jian1 ----
        if self.jian1.len() != 25 {
            push_capped(
                &mut issues,
                format!("jian1.tsv: 应有 25 行，实为 {}", self.jian1.len()),
            );
        }
        let mut j1_seen_codes = [false; 25];
        let mut j1_seen_chars: HashMap<char, &str> = HashMap::new();
        let mut prev_j1: Option<(&str, u32, char)> = None;
        for (i, e) in self.jian1.iter().enumerate() {
            let ln = i + 1;
            if e.code.chars().count() != 1 || !e.code.chars().all(is_code_char) {
                push_capped(
                    &mut issues,
                    format!("jian1.tsv:{ln}: 一级简码须为 1 位 a–y: {:?}", &*e.code),
                );
            } else {
                let idx = (e.code.as_bytes()[0] - b'a') as usize;
                if j1_seen_codes[idx] {
                    push_capped(
                        &mut issues,
                        format!("jian1.tsv:{ln}: 简码 {:?} 重复", &*e.code),
                    );
                }
                j1_seen_codes[idx] = true;
            }
            if let Some(prev_ch) = j1_seen_chars.insert(e.ch, &e.code) {
                push_capped(
                    &mut issues,
                    format!(
                        "jian1.tsv:{ln}: 字 {} 重复（简码 {:?} 与 {:?}）",
                        e.ch, &*e.code, prev_ch
                    ),
                );
            }
            if !char_full.contains_key(&e.ch) {
                push_capped(
                    &mut issues,
                    format!("jian1.tsv:{ln}: 字 {} 不在 chars.tsv 中", e.ch),
                );
            }
            check_sorted(
                &mut issues,
                "jian1.tsv",
                ln,
                &mut prev_j1,
                (&*e.code, e.weight, e.ch),
            );
        }
        // 一级简码不要求是全码前缀（86 版有 7 字取首笔规则），见模块注释。
        for (i, seen) in j1_seen_codes.iter().enumerate() {
            if !seen && self.jian1.len() == 25 {
                push_capped(&mut issues, format!("jian1.tsv: 缺少键 {}", ROOT_KEYS[i]));
            }
        }

        // ---- jian2 ----
        let mut j2_codes: HashMap<&str, char> = HashMap::new();
        let mut prev_j2: Option<(&str, u32, char)> = None;
        if self.jian2.is_empty() {
            push_capped(&mut issues, "jian2.tsv: 不能为空".to_string());
        }
        for (i, e) in self.jian2.iter().enumerate() {
            let ln = i + 1;
            let n = e.code.chars().count();
            if n != 2 || !e.code.chars().all(is_code_char) {
                push_capped(
                    &mut issues,
                    format!("jian2.tsv:{ln}: 二级简码须为 2 位 a–y: {:?}", &*e.code),
                );
            }
            if let Some(prev_ch) = j2_codes.insert(&e.code, e.ch) {
                push_capped(
                    &mut issues,
                    format!(
                        "jian2.tsv:{ln}: 简码 {:?} 重复（字 {} 与 {}）",
                        &*e.code, prev_ch, e.ch
                    ),
                );
            }
            check_jian_vs_full(&mut issues, "jian2.tsv", ln, 2, e, &char_full);
            check_sorted(
                &mut issues,
                "jian2.tsv",
                ln,
                &mut prev_j2,
                (&*e.code, e.weight, e.ch),
            );
        }

        // ---- jian3 ----
        let mut j3_pairs: HashMap<(&str, char), ()> = HashMap::new();
        let mut prev_j3: Option<(&str, u32, char)> = None;
        if self.jian3.is_empty() {
            push_capped(&mut issues, "jian3.tsv: 不能为空".to_string());
        }
        for (i, e) in self.jian3.iter().enumerate() {
            let ln = i + 1;
            let n = e.code.chars().count();
            if n != 3 || !e.code.chars().all(is_code_char) {
                push_capped(
                    &mut issues,
                    format!("jian3.tsv:{ln}: 三级简码须为 3 位 a–y: {:?}", &*e.code),
                );
            }
            if j3_pairs.insert((&e.code, e.ch), ()).is_some() {
                push_capped(
                    &mut issues,
                    format!(
                        "jian3.tsv:{ln}: 条目重复（简码 {:?} 字 {}）",
                        &*e.code, e.ch
                    ),
                );
            }
            check_jian_vs_full(&mut issues, "jian3.tsv", ln, 3, e, &char_full);
            check_sorted(
                &mut issues,
                "jian3.tsv",
                ln,
                &mut prev_j3,
                (&*e.code, e.weight, e.ch),
            );
        }

        if issues.is_empty() {
            Ok(Wubi86Stats {
                roots: self.roots.len(),
                chars: self.chars.len(),
                chars_full4: full4,
                chars_full3: full3,
                jian1: self.jian1.len(),
                jian2: self.jian2.len(),
                jian3: self.jian3.len(),
                char_collision_codes: collisions,
                max_collision,
                zero_weight_chars: zero_weight,
                max_weight,
                non_bmp_chars: non_bmp,
            })
        } else {
            Err(issues)
        }
    }
}

fn line_hint(cur: (&str, u32, char)) -> (String, u32, char) {
    (cur.0.to_string(), cur.1, cur.2)
}

fn check_sorted<'a>(
    issues: &mut Vec<String>,
    file: &str,
    ln: usize,
    prev: &mut Option<(&'a str, u32, char)>,
    cur: (&'a str, u32, char),
) {
    if let Some(p) = *prev {
        let ord = p.0.cmp(cur.0).then(cur.1.cmp(&p.1)).then(p.2.cmp(&cur.2));
        if ord == std::cmp::Ordering::Greater {
            push_capped(
                issues,
                format!(
                    "{file}:{ln}: 乱序（应 简码升序/权重降序/字升序）: {:?}",
                    line_hint(cur)
                ),
            );
        }
    }
    *prev = Some(cur);
}

fn check_jian_vs_full(
    issues: &mut Vec<String>,
    file: &str,
    ln: usize,
    code_len: usize,
    e: &JianEntry,
    char_full: &HashMap<char, &str>,
) {
    match char_full.get(&e.ch) {
        None => push_capped(
            issues,
            format!("{file}:{ln}: 字 {} 不在 chars.tsv 中", e.ch),
        ),
        Some(full) => {
            let ok = full.chars().count() > code_len && full.starts_with(&*e.code);
            if !ok {
                push_capped(
                    issues,
                    format!(
                        "{file}:{ln}: 简码 {:?} 不是字 {} 全码 {:?} 的严格前缀（简码覆盖检查失败）",
                        &*e.code, e.ch, full
                    ),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::wubi86_test_support as ts;
    use super::*;

    #[test]
    fn embedded_tables_valid_and_counts_locked() {
        let t = Wubi86Tables::embedded();
        let s = t.validate().expect("内嵌 data/wubi86 必须通过校验");
        assert_eq!(s.roots, 25);
        assert_eq!(s.chars, 70391);
        assert_eq!(s.chars_full4, 66965);
        assert_eq!(s.chars_full3, 3426);
        assert_eq!(s.jian1, 25);
        assert_eq!(s.jian2, 616);
        assert_eq!(s.jian3, 3570);
        assert_eq!(s.char_collision_codes, 13625);
        assert_eq!(s.max_collision, 45);
        assert_eq!(s.zero_weight_chars, 42885);
        assert_eq!(s.max_weight, 4_250_000_000);
        assert_eq!(s.non_bmp_chars, 42870);

        // 一级简码：a–y 各一键，且为 86 标准 25 字
        let j1: String = t.jian1.iter().map(|e| e.ch).collect();
        assert_eq!(j1, "工了以在有地一上不是中国同民为这我的要和产发人经主");
        let keys: String = t
            .jian1
            .iter()
            .map(|e| e.code.chars().next().unwrap())
            .collect();
        assert_eq!(keys, "abcdefghijklmnopqrstuvwxy");

        // 字根 25 键
        assert_eq!(t.roots.len(), 25);
        assert_eq!(t.roots[0].key, 'a');
        assert!(t.roots[0].text.contains("工"));
        assert_eq!(t.roots[24].key, 'y');
    }

    #[test]
    fn embedded_spot_checks() {
        let t = Wubi86Tables::embedded();
        let full = |ch: char| -> Vec<&str> {
            t.chars
                .iter()
                .filter(|c| c.ch == ch)
                .map(|c| &*c.code)
                .collect()
        };
        assert_eq!(full('工'), vec!["aaaa"]);
        assert_eq!(full('了'), vec!["bnh"]);
        assert_eq!(full('好'), vec!["vbg"]);
        assert_eq!(full('你'), vec!["wqiy"]);
        assert_eq!(full('中'), vec!["khk"]);
        assert_eq!(full('一'), vec!["ggll"]);
        assert_eq!(full('不'), vec!["gii"]);
        assert_eq!(full('发'), vec!["ntcy"]);

        // 重码示例：aaaa → 工(551000000) 在 㠭(6160) 前
        let aaaa: Vec<char> = t
            .chars
            .iter()
            .filter(|c| &*c.code == "aaaa")
            .map(|c| c.ch)
            .collect();
        assert_eq!(aaaa, vec!['工', '㠭']);

        // 简码示例
        let has_j = |tab: &[JianEntry], code: &str, ch: char| {
            tab.iter().any(|e| &*e.code == code && e.ch == ch)
        };
        assert!(has_j(&t.jian1, "a", '工'));
        assert!(has_j(&t.jian1, "y", '主'));
        assert!(has_j(&t.jian2, "vb", '好'));
        assert!(has_j(&t.jian2, "wq", '你'));
        assert!(has_j(&t.jian3, "wqi", '你'));
        assert!(has_j(&t.jian3, "aaa", '工'));
        // 三级简码允许同码多字（如 bnh? 了是全码不算）：查找一个同码 2 字的 3 码
        let mut dup3: Option<&str> = None;
        for w in t.jian3.windows(2) {
            if w[0].code == w[1].code {
                dup3 = Some(&w[0].code);
                break;
            }
        }
        assert!(dup3.is_some(), "数据中应存在同码三级简码");
    }

    #[test]
    fn parse_roots_rejects_bad_rows() {
        assert!(parse_roots("a\t工戈草头右框七\n").is_ok());
        assert!(parse_roots("a 工戈草头右框七\n").is_err(), "缺制表符");
        assert!(parse_roots("ab\ttext\n").is_err(), "键非单字符");
        assert!(parse_roots("a\t\n").is_err(), "助记词为空");
        assert!(parse_roots("# c\n\n\ta\n").is_err());
    }

    #[test]
    fn parse_chars_and_jian_reject_bad_rows() {
        assert!(parse_chars("工\taaaa\t10\n").is_ok());
        assert!(parse_chars("工\taaaa\n").is_err(), "缺权重列");
        assert!(parse_chars("工\taaaa\tx\n").is_err(), "权重非整数");
        assert!(parse_chars("工a\taaaa\t1\n").is_err(), "字列多字符");
        assert!(parse_chars("\taaaa\t1\n").is_err(), "字列为空");
        assert!(parse_jian("jian1.tsv", "a\t工\t1\n").is_ok());
        assert!(parse_jian("jian1.tsv", "a\t工\n").is_err());
        assert!(parse_jian("jian1.tsv", "a\t工\t-1\n").is_err());
    }

    #[test]
    fn validate_rejects_broken_roots() {
        // 缺一个键
        let mut t = Wubi86Tables::embedded().clone();
        t.roots.pop();
        assert!(t.validate().unwrap_err().iter().any(|m| m.contains("25")));

        // 重复键 & 非法键
        let mut t = Wubi86Tables::embedded().clone();
        t.roots[1].key = 'a';
        let errs = t.validate().unwrap_err();
        assert!(errs.iter().any(|m| m.contains("重复")));
        assert!(errs.iter().any(|m| m.contains("缺少键 b")));

        let mut t = Wubi86Tables::embedded().clone();
        t.roots[0].key = 'z';
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("非法键")));
    }

    #[test]
    fn validate_rejects_broken_chars() {
        // 非法码字符 z / 超长 / 空码
        let mut t = Wubi86Tables::embedded().clone();
        t.chars[0].code = "zzzz".into();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("全码非法")));

        let mut t = Wubi86Tables::embedded().clone();
        t.chars[0].code = "aaaaa".into();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("全码非法")));

        let mut t = Wubi86Tables::embedded().clone();
        t.chars[0].code = "".into();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("全码非法")));

        // 同字重复
        let mut t = Wubi86Tables::embedded().clone();
        let dup = CharEntry {
            ch: t.chars[0].ch,
            code: "aaab".into(),
            weight: 1,
        };
        t.chars.insert(1, dup);
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("重复出现")));

        // 乱序（权重升序破坏）
        let mut t = Wubi86Tables::embedded().clone();
        t.chars.swap(0, 1);
        assert!(t.validate().unwrap_err().iter().any(|m| m.contains("乱序")));

        // 空白字符
        let mut t = Wubi86Tables::embedded().clone();
        t.chars[0].ch = ' ';
        t.chars[0].code = "aaay".into();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("空白/控制字符")));
    }

    #[test]
    fn validate_rejects_broken_jian_tables() {
        // jian1 少一行
        let mut t = Wubi86Tables::embedded().clone();
        t.jian1.pop();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("jian1.tsv: 应有 25 行")));

        // jian1 字重复
        let mut t = Wubi86Tables::embedded().clone();
        t.jian1[1].ch = t.jian1[0].ch;
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("字") && m.contains("重复")));

        // jian1 字不在 chars
        let mut t = Wubi86Tables::embedded().clone();
        t.jian1[0].ch = 'Z'; // 不在表内（ASCII 字母）
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("不在 chars.tsv")));

        // jian1 码长错
        let mut t = Wubi86Tables::embedded().clone();
        t.jian1[0].code = "aa".into();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("一级简码须为 1 位")));

        // jian2 非前缀：好(vb) 的简码改成 "aa"（不是全码 vbg 的前缀）
        let mut t = Wubi86Tables::embedded().clone();
        let e = t
            .jian2
            .iter_mut()
            .find(|e| e.ch == '好')
            .expect("jian2 含 好");
        e.code = "aa".into();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("严格前缀")));

        // jian2 同码重复：再加一条 aa→好（aa 已有 式）
        let mut t = Wubi86Tables::embedded().clone();
        t.jian2.push(JianEntry {
            code: "aa".into(),
            ch: '好',
            weight: 1,
        });
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("简码") && m.contains("重复")));

        // jian3 码长错 & 指到 3 位全码的字（非严格前缀：full 长 3 不大于 3）
        let mut t = Wubi86Tables::embedded().clone();
        t.jian3[0].code = "aa".into();
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("三级简码须为 3 位")));

        let mut t = Wubi86Tables::embedded().clone();
        t.jian3.push(JianEntry {
            code: "bnh".into(),
            ch: '了',
            weight: 1,
        });
        let errs = t.validate().unwrap_err();
        assert!(
            errs.iter()
                .any(|m| m.contains("严格前缀") || m.contains("乱序")),
            "errs={errs:?}"
        );
    }

    #[test]
    fn validate_rejects_empty_tables_and_unsorted_jian() {
        let mut t = Wubi86Tables::embedded().clone();
        t.chars.clear();
        t.jian1.clear();
        t.jian2.clear();
        t.jian3.clear();
        let errs = t.validate().unwrap_err();
        assert!(errs.iter().any(|m| m.contains("chars.tsv: 不能为空")));
        assert!(errs.iter().any(|m| m.contains("jian2.tsv: 不能为空")));
        assert!(errs.iter().any(|m| m.contains("jian3.tsv: 不能为空")));

        let mut t = Wubi86Tables::embedded().clone();
        t.jian3.swap(0, 1);
        assert!(t
            .validate()
            .unwrap_err()
            .iter()
            .any(|m| m.contains("jian3.tsv:2: 乱序")));
    }

    #[test]
    fn parse_combined_reports_parse_errors_without_panic() {
        let t = Wubi86Tables::embedded();
        // 用真实文本拼装出错版本：把 chars 文本里加一行坏数据
        let real_chars = ts::embedded_chars_text();
        let bad = format!("{real_chars}\n坏行\n");
        let errs = Wubi86Tables::parse(
            ts::embedded_roots_text(),
            &bad,
            ts::embedded_jian1_text(),
            ts::embedded_jian2_text(),
            ts::embedded_jian3_text(),
        )
        .unwrap_err();
        assert!(errs.iter().any(|m| m.contains("应有 3 列")));
        // 空文本不 panic
        assert!(Wubi86Tables::parse("", "", "", "", "").is_err());
        let _ = t;
    }
}

/// 测试辅助：暴露内嵌字表原文（供构造损坏副本），仅测试编译。
#[cfg(test)]
pub(crate) mod wubi86_test_support {
    pub fn embedded_roots_text() -> &'static str {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/wubi86/roots.tsv"
        ))
    }
    pub fn embedded_chars_text() -> &'static str {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/wubi86/chars.tsv"
        ))
    }
    pub fn embedded_jian1_text() -> &'static str {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/wubi86/jian1.tsv"
        ))
    }
    pub fn embedded_jian2_text() -> &'static str {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/wubi86/jian2.tsv"
        ))
    }
    pub fn embedded_jian3_text() -> &'static str {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/wubi86/jian3.tsv"
        ))
    }
}
