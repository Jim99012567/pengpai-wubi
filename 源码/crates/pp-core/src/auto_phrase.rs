//! 自动造词与词组编码规则（T1.11，开发文档 §5.5）。
//!
//! # 连续单字自动造词
//!
//! [`AutoPhraseTracker`] 记录连续上屏的单字（纯逻辑，时间 `now` 由调用方注入）：
//! - 只计入「恰为 1 个字符且该字在五笔 86 字表（有全码）」的上屏文本；
//! - 连续单字间隔 `≤ 30 秒`（[`AUTO_PHRASE_INTERVAL_SECS`]）；超时从新字重新开始；
//! - 达到 2/3/4 字时依次生成对应长度的词（共 2–4 字）；满 4 字后清空，下一字开启新串；
//! - 任何多字词/标点/原码上屏、取消组合、失焦、切换中英、未消费按键均调用 [`AutoPhraseTracker::reset`]
//!   （由 `Engine` 驱动）；`input.auto_phrase=false` 时引擎不驱动本跟踪器。
//!
//! # 词组编码规则（[`auto_encode_wubi`]）
//!
//! 单字→全码；2 字→各前 2 码；3 字→首字首码 + 次字首码 + 末字前 2 码；≥4 字→前 3 字首码 + 末字首码。
//! 任一字符不在五笔字表返回 `None`。拼音键 [`derive_pinyin_key`]：按 `data/pinyin` 单字主音以 `'` 连接
//! （缺任一单字拼音或超 64 字节/形状非法返回空串）。
//!
//! 与 T1.10 导入器共用同一套规则实现（`pp-dict::importer` 直接转出本模块函数）。

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::pinyin::PinyinChars;
use crate::wubi86::Wubi86Tables;

/// 自动造词最短长度（连续单字数）。
pub const AUTO_PHRASE_MIN_CHARS: usize = 2;
/// 自动造词最长长度（连续单字数）。
pub const AUTO_PHRASE_MAX_CHARS: usize = 4;
/// 连续单字上屏的最大间隔（秒，闭区间：间隔 ≤ 30 秒仍连续）。
pub const AUTO_PHRASE_INTERVAL_SECS: u64 = 30;
/// 自动造词初始权重。
pub const AUTO_PHRASE_WEIGHT: u32 = 1;
/// 词条拼音键最大字节数（与用户词库格式一致）。
pub const MAX_PINYIN_KEY_BYTES: usize = 64;

fn wubi_char_codes() -> &'static HashMap<char, &'static str> {
    static MAP: OnceLock<HashMap<char, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        let chars = &Wubi86Tables::embedded().chars;
        let mut m = HashMap::with_capacity(chars.len());
        for e in chars {
            m.insert(e.ch, &*e.code);
        }
        m
    })
}

/// 单字在五笔 86 字表中的全码（无该字返回 `None`）。
pub fn wubi_full_code(ch: char) -> Option<&'static str> {
    wubi_char_codes().get(&ch).copied()
}

/// 单字是否在五笔 86 字表（自动造词计入条件之一）。
pub fn is_wubi_char(ch: char) -> bool {
    wubi_char_codes().contains_key(&ch)
}

fn take_prefix(s: &str, n: usize) -> Option<&str> {
    if s.len() >= n {
        Some(&s[..n])
    } else {
        None
    }
}

fn is_valid_wubi_code(code: &str) -> bool {
    (1..=4).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_lowercase())
}

/// 按五笔 86 词组规则自动编码（字全码来自内嵌 `data/wubi86`）：
/// 单字→全码；2 字→各前 2 码；3 字→首字首码+次字首码+末字前 2 码；≥4 字→前 3 字首码+末字首码。
/// 任一字符无五笔全码返回 `None`。
pub fn auto_encode_wubi(word: &str) -> Option<String> {
    let chars: Vec<char> = word.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let map = wubi_char_codes();
    let mut codes: Vec<&'static str> = Vec::with_capacity(chars.len());
    for ch in &chars {
        codes.push(*map.get(ch)?);
    }
    let out = match chars.len() {
        1 => codes[0].to_string(),
        2 => format!("{}{}", take_prefix(codes[0], 2)?, take_prefix(codes[1], 2)?),
        3 => format!(
            "{}{}{}",
            take_prefix(codes[0], 1)?,
            take_prefix(codes[1], 1)?,
            take_prefix(codes[2], 2)?
        ),
        n => format!(
            "{}{}{}{}",
            take_prefix(codes[0], 1)?,
            take_prefix(codes[1], 1)?,
            take_prefix(codes[2], 1)?,
            take_prefix(codes[n - 1], 1)?
        ),
    };
    if is_valid_wubi_code(&out) {
        Some(out)
    } else {
        None
    }
}

/// 拼音键形状校验（与用户词库格式一致）：空串合法（=无拼音）；否则 ≤64 字节、仅 `a`–`z`/`'`、
/// `'` 不首尾且不连续。
pub fn is_valid_pinyin_key(key: &str) -> bool {
    if key.is_empty() {
        return true;
    }
    if key.len() > MAX_PINYIN_KEY_BYTES {
        return false;
    }
    let b = key.as_bytes();
    if !b.iter().all(|&c| c.is_ascii_lowercase() || c == b'\'') {
        return false;
    }
    b[0] != b'\'' && b[b.len() - 1] != b'\'' && !key.contains("''")
}

/// 按单字主音表生成词条拼音键（单字=音节；多字=`音节'音节…`）。
/// 缺失任一字符拼音、超过 64 字节或不符合键形状时返回空串。
pub fn derive_pinyin_key(word: &str) -> String {
    let chars = PinyinChars::embedded();
    let mut sylls: Vec<&str> = Vec::new();
    for ch in word.chars() {
        let Some(row) = chars.primary(ch) else {
            return String::new();
        };
        sylls.push(&row.pinyin);
    }
    if sylls.is_empty() {
        return String::new();
    }
    let key = if sylls.len() == 1 {
        sylls[0].to_string()
    } else {
        sylls.join("'")
    };
    if is_valid_pinyin_key(&key) {
        key
    } else {
        String::new()
    }
}

/// 一次自动造词生成结果（文本 + 规则编码 + 拼音键）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoPhrase {
    pub text: String,
    pub wubi_code: String,
    /// 任一单字缺拼音时为空串（只保留五笔码）。
    pub pinyin_key: String,
}

/// 连续单字自动造词跟踪器（纯状态，`Engine` 在提交/打断事件上调用）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoPhraseTracker {
    chars: Vec<char>,
    last_at: u64,
}

impl AutoPhraseTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空当前连续串（取消/标点/词候选/失焦/切换模式/未消费按键/关闭开关）。
    pub fn reset(&mut self) {
        self.chars.clear();
    }

    /// 当前连续单字数。
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// 当前连续单字文本。
    pub fn current(&self) -> String {
        self.chars.iter().collect()
    }

    /// 最近一次计入的上屏时间（秒；无记录时为 0）。
    pub fn last_at(&self) -> u64 {
        self.last_at
    }

    /// 处理一次上屏：
    /// - `text` 不是恰 1 个五笔字表汉字 → 清空并返回 `None`；
    /// - 与上次单字间隔 `> 30s` → 先清空再从本字开始；
    /// - 累计到 2/3/4 字时返回对应长度的 [`AutoPhrase`]（满 4 字后内部清空，下一字开启新串）。
    pub fn on_commit(&mut self, text: &str, now: u64) -> Option<AutoPhrase> {
        let mut it = text.chars();
        let Some(ch) = it.next() else {
            self.reset();
            return None;
        };
        if it.next().is_some() || !is_wubi_char(ch) {
            self.reset();
            return None;
        }
        if !self.chars.is_empty() && now.saturating_sub(self.last_at) > AUTO_PHRASE_INTERVAL_SECS {
            self.chars.clear();
        }
        self.chars.push(ch);
        self.last_at = now;
        let n = self.chars.len();
        if n < AUTO_PHRASE_MIN_CHARS {
            return None;
        }
        let word: String = self.chars.iter().collect();
        let Some(wubi_code) = auto_encode_wubi(&word) else {
            self.reset();
            return None;
        };
        let pinyin_key = derive_pinyin_key(&word);
        if n >= AUTO_PHRASE_MAX_CHARS {
            self.chars.clear();
        }
        Some(AutoPhrase {
            text: word,
            wubi_code,
            pinyin_key,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_encode_rules_golden_and_failures() {
        assert_eq!(auto_encode_wubi("你").as_deref(), Some("wqiy"));
        assert_eq!(auto_encode_wubi("好").as_deref(), Some("vbg"));
        assert_eq!(auto_encode_wubi("你好").as_deref(), Some("wqvb"));
        assert_eq!(auto_encode_wubi("中国人").as_deref(), Some("klww"));
        assert_eq!(auto_encode_wubi("鹏派五笔").as_deref(), Some("eigt"));
        assert_eq!(auto_encode_wubi("我的电脑").as_deref(), Some("trje"));
        assert_eq!(auto_encode_wubi("好").as_deref(), Some("vbg"));
        assert_eq!(auto_encode_wubi(""), None);
        assert_eq!(auto_encode_wubi("★"), None);
        assert_eq!(auto_encode_wubi("你好★"), None);
        // 5 字以上：前三字首码 + 末字首码
        assert_eq!(
            auto_encode_wubi("中华人民共和国").as_deref(),
            Some("kwwl"),
            "中(k) 华(w) 人(w) 国(l)"
        );
        assert_eq!(wubi_full_code('你'), Some("wqiy"));
        assert!(is_wubi_char('好'));
        assert!(!is_wubi_char('★'));
        assert!(!is_wubi_char('a'));
    }

    #[test]
    fn pinyin_key_rules_and_shape() {
        assert_eq!(derive_pinyin_key("你"), "ni");
        assert_eq!(derive_pinyin_key("好"), "hao");
        assert_eq!(derive_pinyin_key("你好"), "ni'hao");
        assert_eq!(derive_pinyin_key("中国人"), "zhong'guo'ren");
        // 多音字取主音（行 主音 xing）
        assert_eq!(derive_pinyin_key("银行"), "yin'xing");
        // 缺拼音字/非汉字 → 空串
        assert_eq!(derive_pinyin_key("★"), "");
        assert_eq!(derive_pinyin_key("你好★"), "");
        assert_eq!(derive_pinyin_key(""), "");
        assert!(is_valid_pinyin_key(""));
        assert!(is_valid_pinyin_key("ni'hao"));
        assert!(!is_valid_pinyin_key("'ni"));
        assert!(!is_valid_pinyin_key("ni'"));
        assert!(!is_valid_pinyin_key("ni''hao"));
        assert!(!is_valid_pinyin_key("ni'hao2"));
        assert!(!is_valid_pinyin_key(&"a".repeat(65)));
        assert!(is_valid_pinyin_key(&"a".repeat(64)));
    }

    #[test]
    fn tracker_2_3_4_and_reset_after_4() {
        let mut t = AutoPhraseTracker::new();
        assert!(t.on_commit("你", 100).is_none());
        assert_eq!(t.len(), 1);
        assert_eq!(t.current(), "你");
        let p2 = t.on_commit("好", 110).unwrap();
        assert_eq!(p2.text, "你好");
        assert_eq!(p2.wubi_code, "wqvb");
        assert_eq!(p2.pinyin_key, "ni'hao");
        let p3 = t.on_commit("中", 120).unwrap();
        assert_eq!(p3.text, "你好中");
        assert_eq!(p3.wubi_code, "wvkh");
        assert_eq!(p3.pinyin_key, "ni'hao'zhong");
        let p4 = t.on_commit("国", 130).unwrap();
        assert_eq!(p4.text, "你好中国");
        assert_eq!(p4.wubi_code, "wvkl");
        assert_eq!(p4.pinyin_key, "ni'hao'zhong'guo");
        // 满 4 后清空，第 5 字重新开始
        assert!(t.is_empty());
        assert!(t.on_commit("人", 140).is_none());
        assert_eq!(t.len(), 1);
        let p2b = t.on_commit("民", 140).unwrap();
        assert_eq!(p2b.text, "人民");
        assert_eq!(p2b.wubi_code, "wwna"); // 人 ww + 民 na
    }

    #[test]
    fn tracker_interval_30_seconds_inclusive() {
        let mut t = AutoPhraseTracker::new();
        assert!(t.on_commit("你", 100).is_none());
        // 间隔恰 30 秒仍连续
        assert_eq!(t.on_commit("好", 130).unwrap().text, "你好");
        // 下一字间隔 31 秒 → 重置，从新字开始
        assert!(t.on_commit("中", 161).is_none());
        assert_eq!(t.current(), "中");
        assert_eq!(t.on_commit("国", 191).unwrap().text, "中国");
        // 时钟回退按 0 间隔处理（不重置）
        assert!(t.on_commit("人", 100).is_some());
    }

    #[test]
    fn tracker_non_single_commit_resets() {
        let mut t = AutoPhraseTracker::new();
        assert!(t.on_commit("你", 100).is_none());
        // 多字词候选上屏 → 清空
        assert!(t.on_commit("你好", 105).is_none());
        assert!(t.is_empty());
        // 标点/ASCII → 清空
        assert!(t.on_commit("你", 110).is_none());
        assert!(t.on_commit("，", 120).is_none());
        assert!(t.is_empty());
        // 非五笔字表单字（如 ★）→ 清空
        assert!(t.on_commit("你", 130).is_none());
        assert!(t.on_commit("★", 140).is_none());
        assert!(t.is_empty());
        // 空串 → 清空
        assert!(t.on_commit("好", 150).is_none());
        assert!(t.on_commit("", 160).is_none());
        assert!(t.is_empty());
    }

    #[test]
    fn tracker_missing_pinyin_keeps_wubi_code_only() {
        // 找一对「有全码但无拼音」的字（unlikely for common; use table scan in test to be robust）
        let tables = Wubi86Tables::embedded();
        let chars = PinyinChars::embedded();
        let mut found = None;
        for e in &tables.chars {
            if chars.primary(e.ch).is_none() {
                found = Some(e.ch);
                break;
            }
        }
        let Some(ch) = found else {
            return; // 数据全集都有拼音时跳过（当前数据有 53,905 字缺拼音）
        };
        let mut t = AutoPhraseTracker::new();
        assert!(t.on_commit(&ch.to_string(), 10).is_none());
        // 2 字含缺拼音字 → 五笔码仍生成、拼音键为空
        let p2 = t.on_commit("你", 20).unwrap();
        assert_eq!(p2.text, format!("{ch}你"));
        assert!(!p2.wubi_code.is_empty());
        assert_eq!(p2.pinyin_key, "");
        let p3 = t.on_commit("好", 30).unwrap();
        assert_eq!(p3.text, format!("{ch}你好"));
        assert_eq!(p3.pinyin_key, "");
    }
}
