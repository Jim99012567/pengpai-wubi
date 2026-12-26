//! 中文标点映射与标点输出细节（T1.5 落地；D10 默认）。
//!
//! 映射表按项目默认行为基线（中文标点开、标点自动配对开、数字后「。」→「.」开、
//! 半角状态）逐键实测整理（`text_hex` 原值）：
//!
//! | 键 | 输出 | 键 | 输出 |
//! |---|---|---|---|
//! | `,` | `，` | `(` | `（）`（配对，光标在中间） |
//! | `.` | `。`（数字后为 `.`） | `)` | `）` |
//! | `;` | `；`（组合中为第二候选键） | `[` | `【】`（配对） |
//! | `:` | `：` | `]` | `】` |
//! | `'` | `‘’`（配对；组合中为第三候选键） | `{` | `{}`（半角花括号配对） |
//! | `"` | `“”`（配对） | `}` | `}` |
//! | `?` | `？` | `<` | `《》`（配对） |
//! | `!` | `！` | `>` | `》` |
//! | `\` | `、` | `/` | `、` |
//! | `` ` `` | `·` | `_` | `——` |
//! | `^` | `……` | `$` | `￥` |
//!
//! 其余可打印 ASCII 标点（`- = + @ # % & * | ~`）在中文标点态保持半角直通（引擎不吞、交宿主）。
//! 「分号模式」（`;` 开头输入英文/数字等）属 Backlog（D13），不在首版。
//!
//! 全半角：`full_width` 时，未映射字符转全角（`!` U+FF01 … `~` U+FF5E；空格 U+3000）；
//! 已映射的中文标点本身是全角，不再变换。
//!
//! T3.5 已把映射表迁到 `data/punct.tsv`（自实现解析、全 32 个可打印 ASCII 标点键覆盖、编译期嵌入），
//! 本模块对外接口保持不变；`punct_auto_pair`/`digit_period_as_dot`/`punct_auto_commit` 等开关可配置。

/// 标点输出上下文（来自状态机状态与配置）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PunctOptions {
    /// 中文标点态（状态栏可切；`Ctrl+.`）。
    pub chinese_punct: bool,
    /// 全角态。
    pub full_width: bool,
    /// 标点自动配对（D10 默认开）：开括号输出成对并让光标回退 1 个字符（`Commit::caret_back = 1`）。
    pub auto_pair: bool,
    /// 数字后「。」输出为「.」（D10 默认开）。
    pub digit_period_as_dot: bool,
    /// 上一个直通/上屏的字符是 ASCII 数字。
    pub after_digit: bool,
}

impl Default for PunctOptions {
    fn default() -> Self {
        Self {
            chinese_punct: true,
            full_width: false,
            auto_pair: true,
            digit_period_as_dot: true,
            after_digit: false,
        }
    }
}

/// 一次标点键的输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PunctOut {
    /// 要上屏的文本（映射后的标点；自动配对时为「开+闭」两字符）。
    pub text: String,
    /// 上屏后光标向左回退的字符数（自动配对的开括号 = 1，其余 0）。
    pub caret_back: u8,
}

impl PunctOut {
    fn text(text: &str) -> Self {
        Self {
            text: text.to_string(),
            caret_back: 0,
        }
    }
}

/// 是否为可打印 ASCII 标点（`!`–`~` 中非字母数字）。
pub fn is_punct_char(ch: char) -> bool {
    ch.is_ascii_graphic() && !ch.is_ascii_alphanumeric()
}

/// 内嵌标点表数据文件（`data/punct.tsv`，T3.5 起唯一来源；自实现解析、不引入依赖）。
const PUNCT_TSV: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/punct.tsv"));

/// 解析后的一行：`one=None` 表示该键在中文标点态不映射（半角直通）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PunctEntry {
    key: char,
    one: Option<&'static str>,
    pair: Option<(&'static str, &'static str)>,
}

struct PunctTable {
    entries: Vec<PunctEntry>,
}

fn parse_opt(s: &'static str, ln: usize, name: &str) -> Result<Option<&'static str>, String> {
    if s == "-" {
        Ok(None)
    } else if s.is_empty() {
        Err(format!("第 {ln} 行 {name} 为空（无映射请写 -）"))
    } else {
        Ok(Some(s))
    }
}

impl PunctTable {
    /// 解析 `data/punct.tsv`：4 列（键/中文输出/配对开/配对闭），全 ASCII 标点键、升序唯一。
    fn parse(text: &'static str) -> Result<Self, String> {
        let mut entries: Vec<PunctEntry> = Vec::new();
        let mut prev_key: Option<u32> = None;
        let body = text.strip_prefix('\u{feff}').unwrap_or(text);
        for (i, raw) in body.lines().enumerate() {
            let ln = i + 1;
            let line: &'static str = raw.strip_suffix('\r').unwrap_or(raw);
            let trimmed = line.trim();
            // 注释行以「# 」开头（允许单独 # 或 ##）；数据行键 `#` 写成 `#\t...`，不能误当注释。
            if trimmed.is_empty()
                || trimmed == "#"
                || trimmed.starts_with("# ")
                || trimmed.starts_with("##")
            {
                continue;
            }
            let cols: Vec<&'static str> = line.split('\t').map(str::trim).collect();
            if cols.len() != 4 {
                return Err(format!(
                    "第 {ln} 行应有 4 列（键/中文输出/配对开/配对闭），实为 {}",
                    cols.len()
                ));
            }
            let mut kchars = cols[0].chars();
            let (Some(key), None) = (kchars.next(), kchars.next()) else {
                return Err(format!("第 {ln} 行键须为单字符: {:?}", cols[0]));
            };
            if !is_punct_char(key) {
                return Err(format!("第 {ln} 行键不是可打印 ASCII 标点: {key:?}"));
            }
            if let Some(p) = prev_key {
                if (key as u32) <= p {
                    return Err(format!("第 {ln} 行键未按 ASCII 升序或重复: {key:?}"));
                }
            }
            prev_key = Some(key as u32);
            let one = parse_opt(cols[1], ln, "中文输出")?;
            let open = parse_opt(cols[2], ln, "配对开")?;
            let close = parse_opt(cols[3], ln, "配对闭")?;
            let pair = match (open, close) {
                (None, None) => None,
                (Some(o), Some(c)) => {
                    if one.is_none() {
                        return Err(format!("第 {ln} 行直通键不能配置配对"));
                    }
                    if o.is_empty() || c.is_empty() {
                        return Err(format!("第 {ln} 行配对为空"));
                    }
                    Some((o, c))
                }
                _ => return Err(format!("第 {ln} 行配对开/配对闭须同时为 - 或同时有值")),
            };
            entries.push(PunctEntry { key, one, pair });
        }
        Ok(Self { entries })
    }

    fn get(&self, key: char) -> Option<&PunctEntry> {
        self.entries.iter().find(|e| e.key == key)
    }
}

fn table() -> &'static PunctTable {
    static TABLE: std::sync::OnceLock<PunctTable> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        PunctTable::parse(PUNCT_TSV).unwrap_or_else(|e| panic!("内嵌 data/punct.tsv 解析失败: {e}"))
    })
}

/// 可打印 ASCII 字符转全角（空格 → U+3000；`!`..=`~` → U+FF01..=U+FF5E）；其余原样返回。
pub fn full_width_char(ch: char) -> char {
    match ch {
        ' ' => '\u{3000}',
        '!'..='~' => char::from_u32(ch as u32 + 0xFEE0).unwrap_or(ch),
        _ => ch,
    }
}

/// 中文标点表查询：返回 `(单字符输出, 配对可选)`；`None` = 未映射/直通。
fn lookup(ch: char) -> Option<(&'static str, Option<(&'static str, &'static str)>)> {
    let e = table().get(ch)?;
    e.one.map(|one| (one, e.pair))
}

/// 计算中文标点态下某个标点键的映射（不含全角换算/直通判定）。
///
/// - 数字后 `.` 且 `digit_period_as_dot` → `"."`；
/// - 配对开符号且 `auto_pair` → 成对输出且 `caret_back = 1`；
/// - 其余查表输出单字符；
/// - 未在表内 → `None`。
pub fn map_chinese(ch: char, opt: &PunctOptions) -> Option<PunctOut> {
    if ch == '.' && opt.after_digit && opt.digit_period_as_dot {
        return Some(PunctOut::text("."));
    }
    let (one, pair) = lookup(ch)?;
    if let Some((open, close)) = pair {
        if opt.auto_pair {
            return Some(PunctOut {
                text: format!("{open}{close}"),
                caret_back: 1,
            });
        }
    }
    Some(PunctOut::text(one))
}

/// 空闲/组合中标点键的统一映射：
///
/// - 中文标点态：查 [`map_chinese`]；未映射时若 `full_width` 则转全角，否则返回 `None`（直通）；
/// - 英文标点态：`full_width` 时转全角，否则 `None`（直通）。
///
/// 返回 `None` 表示「本引擎不产出文本，交宿主按原键处理」（仅空闲态有效；组合中调用方按原字符兜底）。
pub fn map_punct(ch: char, opt: &PunctOptions) -> Option<PunctOut> {
    if !is_punct_char(ch) {
        return None; // 只处理标点键；字母/数字/非 ASCII 由状态机各自处理
    }
    if opt.chinese_punct {
        if let Some(out) = map_chinese(ch, opt) {
            return Some(out);
        }
    }
    if opt.full_width {
        return Some(PunctOut::text(&full_width_char(ch).to_string()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt() -> PunctOptions {
        PunctOptions::default()
    }

    #[test]
    fn default_punctuation_table_baseline() {
        let o = opt();
        let one = |ch: char| map_punct(ch, &o).map(|p| p.text);
        assert_eq!(one(',').as_deref(), Some("，"));
        assert_eq!(one('.').as_deref(), Some("。"));
        assert_eq!(one(';').as_deref(), Some("；"));
        assert_eq!(one(':').as_deref(), Some("："));
        assert_eq!(one('?').as_deref(), Some("？"));
        assert_eq!(one('!').as_deref(), Some("！"));
        assert_eq!(one('\\').as_deref(), Some("、"));
        assert_eq!(one('/').as_deref(), Some("、"));
        assert_eq!(one('`').as_deref(), Some("·"));
        assert_eq!(one('_').as_deref(), Some("——"));
        assert_eq!(one('^').as_deref(), Some("……"));
        assert_eq!(one('$').as_deref(), Some("￥"));
        // 半角直通（未映射 → None；状态机空闲时交宿主）
        for ch in ['-', '=', '+', '@', '#', '%', '&', '*', '|', '~'] {
            assert_eq!(one(ch), None, "ch={ch}");
        }
    }

    #[test]
    fn auto_pair_outputs_pair_with_caret_back_one() {
        let o = opt();
        for (open, expect) in [
            ('(', "（）"),
            ('[', "【】"),
            ('{', "{}"),
            ('<', "《》"),
            ('\'', "‘’"),
            ('"', "“”"),
        ] {
            let p = map_punct(open, &o).unwrap();
            assert_eq!(p.text, expect, "open={open}");
            assert_eq!(p.caret_back, 1, "open={open}");
        }
        // 闭括号：单字符、不回退
        for close in [')', ']', '}', '>'] {
            let q = map_punct(close, &o).unwrap();
            assert_eq!(q.text.chars().count(), 1, "close={close}");
            assert_eq!(q.caret_back, 0, "close={close}");
        }
    }

    #[test]
    fn auto_pair_off_outputs_single_open_and_close() {
        let o = PunctOptions {
            auto_pair: false,
            ..opt()
        };
        assert_eq!(map_punct('(', &o).unwrap(), PunctOut::text("（"));
        assert_eq!(map_punct(')', &o).unwrap(), PunctOut::text("）"));
        assert_eq!(map_punct('[', &o).unwrap(), PunctOut::text("【"));
        assert_eq!(map_punct(']', &o).unwrap(), PunctOut::text("】"));
        assert_eq!(map_punct('{', &o).unwrap(), PunctOut::text("{"));
        assert_eq!(map_punct('}', &o).unwrap(), PunctOut::text("}"));
        assert_eq!(map_punct('<', &o).unwrap(), PunctOut::text("《"));
        assert_eq!(map_punct('>', &o).unwrap(), PunctOut::text("》"));
        assert_eq!(map_punct('\'', &o).unwrap(), PunctOut::text("‘"));
        assert_eq!(map_punct('"', &o).unwrap(), PunctOut::text("“"));
        // 所有配对关闭时 caret_back 恒 0
        for ch in ['(', '[', '{', '<', '\'', '"'] {
            assert_eq!(map_punct(ch, &o).unwrap().caret_back, 0);
        }
    }

    #[test]
    fn digit_period_as_dot() {
        let o = PunctOptions {
            after_digit: true,
            ..opt()
        };
        assert_eq!(map_punct('.', &o).unwrap(), PunctOut::text("."));
        // 开关关闭 → 照常「。」
        let off = PunctOptions {
            after_digit: true,
            digit_period_as_dot: false,
            ..opt()
        };
        assert_eq!(map_punct('.', &off).unwrap(), PunctOut::text("。"));
        // 非句号不受影响
        assert_eq!(map_punct(',', &o).unwrap(), PunctOut::text("，"));
        // 英文标点态：点本来就是 "."
        let en = PunctOptions {
            after_digit: true,
            chinese_punct: false,
            ..opt()
        };
        assert_eq!(map_punct('.', &en), None);
    }

    #[test]
    fn english_punct_and_full_width() {
        let en = PunctOptions {
            chinese_punct: false,
            ..opt()
        };
        assert_eq!(map_punct(',', &en), None);
        assert_eq!(map_punct('(', &en), None);

        let fw = PunctOptions {
            chinese_punct: false,
            full_width: true,
            ..opt()
        };
        let p = map_punct(',', &fw).unwrap();
        assert_eq!(p.text, "，");
        assert_eq!(p.caret_back, 0);
        assert_eq!(map_punct('@', &fw).unwrap().text, "＠");
        assert_eq!(map_punct('~', &fw).unwrap().text, "～");
        assert_eq!(map_punct('a', &fw), None); // 字母不是标点键，由状态机判定直通

        // 中文标点态 + 全角：已映射的中文标点不变；未映射 @ 转全角
        let zh_fw = PunctOptions {
            full_width: true,
            ..opt()
        };
        assert_eq!(map_punct(',', &zh_fw).unwrap().text, "，");
        assert_eq!(map_punct('@', &zh_fw).unwrap().text, "＠");
        assert_eq!(map_punct('-', &zh_fw).unwrap().text, "－");
    }

    #[test]
    fn full_width_ascii_range() {
        assert_eq!(full_width_char(' '), '\u{3000}');
        assert_eq!(full_width_char('!'), '！');
        assert_eq!(full_width_char('~'), '～');
        assert_eq!(full_width_char('0'), '０');
        assert_eq!(full_width_char('A'), 'Ａ');
        assert_eq!(full_width_char('a'), 'ａ');
        assert_eq!(full_width_char('，'), '，'); // 非 ASCII 不变
        assert_eq!(full_width_char('中'), '中');
    }

    #[test]
    fn punct_char_predicate() {
        for ch in ",.;:'\"?!()[]{}<>\\/`_^$~-+=@#%&*|".chars() {
            assert!(is_punct_char(ch), "ch={ch}");
        }
        for ch in "azAZ09中 ，".chars() {
            assert!(!is_punct_char(ch), "ch={ch}");
        }
    }

    fn all_printable_punct() -> Vec<char> {
        (0x21u8..=0x7e)
            .map(char::from)
            .filter(|c| is_punct_char(*c))
            .collect()
    }

    #[test]
    fn embedded_punct_tsv_full_key_coverage() {
        let t = PunctTable::parse(PUNCT_TSV).unwrap();
        let all = all_printable_punct();
        assert_eq!(all.len(), 32, "可打印 ASCII 标点应 32 个");
        assert_eq!(t.entries.len(), all.len(), "data/punct.tsv 须全键覆盖");
        let mut prev = 0u32;
        let mut mapped = 0usize;
        let mut pass = 0usize;
        for e in &t.entries {
            assert!(all.contains(&e.key), "非标点键 {:?}", e.key);
            assert!((e.key as u32) > prev, "未按 ASCII 升序: {:?}", e.key);
            prev = e.key as u32;
            match e.one {
                Some(one) => {
                    assert!(!one.is_empty());
                    if let Some((o, c)) = e.pair {
                        assert!(!o.is_empty() && !c.is_empty());
                    }
                    mapped += 1;
                }
                None => {
                    assert!(e.pair.is_none(), "直通键不应有配对: {:?}", e.key);
                    pass += 1;
                }
            }
        }
        assert_eq!(mapped, 22, "中文标点映射键数");
        assert_eq!(pass, 10, "半角直通键数");
    }

    #[test]
    fn punct_tsv_baseline_values() {
        let t = PunctTable::parse(PUNCT_TSV).unwrap();
        type BaselineRow<'a> = (char, Option<&'a str>, Option<(&'a str, &'a str)>);
        let pairs: &[BaselineRow<'_>] = &[
            ('!', Some("！"), None),
            ('"', Some("“"), Some(("“", "”"))),
            ('#', None, None),
            ('$', Some("￥"), None),
            ('%', None, None),
            ('&', None, None),
            ('\'', Some("‘"), Some(("‘", "’"))),
            ('(', Some("（"), Some(("（", "）"))),
            (')', Some("）"), None),
            ('*', None, None),
            ('+', None, None),
            (',', Some("，"), None),
            ('-', None, None),
            ('.', Some("。"), None),
            ('/', Some("、"), None),
            (':', Some("："), None),
            (';', Some("；"), None),
            ('<', Some("《"), Some(("《", "》"))),
            ('=', None, None),
            ('>', Some("》"), None),
            ('?', Some("？"), None),
            ('@', None, None),
            ('[', Some("【"), Some(("【", "】"))),
            ('\\', Some("、"), None),
            (']', Some("】"), None),
            ('^', Some("……"), None),
            ('_', Some("——"), None),
            ('`', Some("·"), None),
            ('{', Some("{"), Some(("{", "}"))),
            ('|', None, None),
            ('}', Some("}"), None),
            ('~', None, None),
        ];
        assert_eq!(pairs.len(), 32);
        for (k, one, pair) in pairs {
            let e = t.get(*k).unwrap_or_else(|| panic!("缺键 {k:?}"));
            assert_eq!(e.one, *one, "key={k:?}");
            assert_eq!(e.pair, *pair, "key={k:?}");
        }
    }

    #[test]
    fn all_punct_keys_under_chinese_english_and_fullwidth() {
        let t = PunctTable::parse(PUNCT_TSV).unwrap();
        let zh = PunctOptions::default();
        let zh_nopair = PunctOptions {
            auto_pair: false,
            ..zh
        };
        let en = PunctOptions {
            chinese_punct: false,
            ..zh
        };
        let en_fw = PunctOptions {
            chinese_punct: false,
            full_width: true,
            ..zh
        };
        let zh_fw = PunctOptions {
            full_width: true,
            ..zh
        };
        for e in &t.entries {
            let key = e.key;
            // 中文标点态
            let got = map_punct(key, &zh);
            match e.one {
                Some(one) => {
                    let p = got.unwrap_or_else(|| panic!("映射键未输出 {key:?}"));
                    match e.pair {
                        Some((o, c)) => {
                            assert_eq!(p.text, format!("{o}{c}"), "key={key:?}");
                            assert_eq!(p.caret_back, 1, "key={key:?}");
                        }
                        None => {
                            assert_eq!(p.text, one, "key={key:?}");
                            assert_eq!(p.caret_back, 0, "key={key:?}");
                        }
                    }
                    // 关闭自动配对：输出单字符、不回退
                    let p2 = map_punct(key, &zh_nopair).unwrap();
                    assert_eq!(p2.text, one, "key={key:?}");
                    assert_eq!(p2.caret_back, 0, "key={key:?}");
                    // 中文 + 全角：已映射中文标点不再变换
                    assert_eq!(map_punct(key, &zh_fw).unwrap().text, p.text, "key={key:?}");
                }
                None => {
                    assert_eq!(got, None, "直通键不应映射: {key:?}");
                    // 中文 + 全角：直通键转全角
                    let fw = map_punct(key, &zh_fw).unwrap();
                    assert_eq!(fw.text, full_width_char(key).to_string(), "key={key:?}");
                    assert_eq!(fw.caret_back, 0);
                }
            }
            // 英文标点态半角：全部直通
            assert_eq!(map_punct(key, &en), None, "英文半角键 {key:?}");
            // 英文标点态全角：全部转全角（与中文映射无关）
            let ef = map_punct(key, &en_fw).unwrap();
            assert_eq!(
                ef.text,
                full_width_char(key).to_string(),
                "英文全角键 {key:?}"
            );
            assert_eq!(ef.caret_back, 0);
        }
    }

    #[test]
    fn punct_table_parse_rejects_bad_rows() {
        // 列数错
        assert!(PunctTable::parse(",\t，\t-\n").is_err());
        // 非标点键
        assert!(PunctTable::parse("a\tA\t-\t-\n").is_err());
        // 未按 ASCII 升序
        assert!(PunctTable::parse(".\t。\t-\t-\n,\t，\t-\t-\n").is_err());
        // 重复键（未升序必须同时捕获）
        assert!(PunctTable::parse(",\t，\t-\t-\n,\t，\t-\t-\n").is_err());
        // 空字段 / 配对只给一边 / 直通键带配对
        assert!(PunctTable::parse(",\t\t-\t-\n").is_err());
        assert!(PunctTable::parse("(\t（\t（\t-\n").is_err());
        assert!(PunctTable::parse(",\t-\t（\t）\n").is_err());
        // 合法最小表（按 ASCII 升序：'(' 40 < ',' 44）
        let ok = PunctTable::parse("(\t（\t（\t）\n,\t，\t-\t-\n").unwrap();
        assert_eq!(ok.entries.len(), 2);
    }
}
