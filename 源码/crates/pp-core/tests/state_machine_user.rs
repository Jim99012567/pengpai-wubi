//! T1.11 状态机用户层集成测试：`step_with_layers` / `query_candidates` 并入用户五笔命中
//! （层序、available/auto_commit_unique4、混输去重与总上限、Z 通配不并入）。

use std::cmp::Ordering;
use std::collections::HashMap;

use pp_core::{
    query_candidates, step_with_layers, vk, AutoPhraseRequest, CandidateBoost, Config, InputEvent,
    KeyEvent, LearnRequest, LexiconError, PinyinHit, PinyinLookup, QueryOptions, Source, UserLayer,
    UserLexicon, UserWubiHit, WordState, WubiIndex, PY_FLAG_CHAR, PY_FLAG_WORD, PY_KIND_FULL,
    PY_KIND_INITIAL, PY_KIND_SINGLE,
};

type PinyinMap = HashMap<(u16, String), Vec<(String, u32, u16)>>;

fn cmp_utf16(a: &str, b: &str) -> Ordering {
    let mut ia = a.encode_utf16();
    let mut ib = b.encode_utf16();
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x != y => return x.cmp(&y),
            _ => {}
        }
    }
}

#[derive(Default)]
struct MockLexicon {
    /// (text, code, pinyin, bonus)
    words: Vec<(String, String, String, u32)>,
}

impl MockLexicon {
    fn with_words(words: &[(&str, &str, &str, u32)]) -> Self {
        Self {
            words: words
                .iter()
                .map(|(t, c, p, b)| (t.to_string(), c.to_string(), p.to_string(), *b))
                .collect(),
        }
    }
}

impl UserLexicon for MockLexicon {
    fn bonus(&self, text: &str, _now: u64) -> u32 {
        self.words
            .iter()
            .filter(|(t, _, _, _)| t == text)
            .map(|(_, _, _, b)| *b)
            .max()
            .unwrap_or(0)
    }

    fn pinyin_hits(&self, _key: &str, _kind: u16, _exact: bool, _limit: usize) -> Vec<PinyinHit> {
        Vec::new()
    }

    fn wubi_hits(&self, input: &str, _now: u64, limit: usize) -> Vec<UserWubiHit> {
        let mut out: Vec<UserWubiHit> = self
            .words
            .iter()
            .filter(|(_, c, _, _)| c.len() <= 4 && c.starts_with(input))
            .map(|(t, c, p, b)| UserWubiHit {
                text: t.clone(),
                wubi_code: c.clone(),
                pinyin_key: p.clone(),
                weight: 1,
                flags: 0,
                updated_at: 0,
                bonus: *b,
                exact: c == input,
            })
            .collect();
        out.sort_by(|a, b| {
            b.bonus
                .cmp(&a.bonus)
                .then_with(|| b.exact.cmp(&a.exact))
                .then_with(|| cmp_utf16(&a.text, &b.text))
                .then_with(|| a.wubi_code.cmp(&b.wubi_code))
        });
        out.truncate(limit);
        out
    }

    fn word_state(&self, _text: &str, _wubi_code: &str) -> WordState {
        WordState::Absent
    }

    fn learn(&mut self, _req: &LearnRequest) -> Result<bool, LexiconError> {
        Ok(false)
    }

    fn add_auto_phrase(&mut self, _req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
        Ok(false)
    }
}

struct ZeroBoost;
impl CandidateBoost for ZeroBoost {
    fn bonus(&self, _text: &str) -> u32 {
        0
    }
}

/// Mock 拼音词典（基础层）。
struct MockPinyin {
    map: PinyinMap,
}

impl MockPinyin {
    fn new(rows: &[(u16, &str, &str, u32, u16)]) -> Self {
        let mut map: PinyinMap = HashMap::new();
        for &(kind, key, text, weight, flags) in rows {
            map.entry((kind, key.to_string()))
                .or_default()
                .push((text.to_string(), weight, flags));
        }
        Self { map }
    }
}

impl PinyinLookup for MockPinyin {
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        let Some(list) = self.map.get(&(kind, key.to_string())) else {
            return Vec::new();
        };
        list.iter()
            .take(limit)
            .map(|(t, w, f)| PinyinHit {
                text: t.clone(),
                key: key.to_string(),
                kind,
                flags: *f,
                weight: *w,
            })
            .collect()
    }

    fn prefix(&self, prefix: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        let mut out: Vec<PinyinHit> = Vec::new();
        for ((k, key), list) in &self.map {
            if *k != kind || !key.starts_with(prefix) {
                continue;
            }
            for (text, weight, flags) in list {
                out.push(PinyinHit {
                    text: text.clone(),
                    key: key.clone(),
                    kind,
                    flags: *flags,
                    weight: *weight,
                });
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.weight));
        out.truncate(limit);
        out
    }
}

fn cfg_cn() -> Config {
    let mut c = Config::default();
    c.input.initial_mode = pp_core::InitialMode::Chinese;
    c
}

fn press(
    engine_state: &mut pp_core::State,
    ch: char,
    cfg: &Config,
    lex: &MockLexicon,
    pinyin: Option<&dyn PinyinLookup>,
    now: u64,
) -> pp_core::EngineOutput {
    let ev = if ch == ' ' {
        InputEvent::Key(KeyEvent::key(vk::SPACE))
    } else {
        InputEvent::Key(KeyEvent::char(ch))
    };
    let (n, o) = step_with_layers(
        engine_state,
        &ev,
        cfg,
        WubiIndex::embedded(),
        &ZeroBoost,
        pinyin,
        Some(UserLayer::new(lex, now)),
    );
    *engine_state = n;
    o
}

fn type_str(
    st: &mut pp_core::State,
    s: &str,
    cfg: &Config,
    lex: &MockLexicon,
    pinyin: Option<&dyn PinyinLookup>,
    now: u64,
) -> Vec<pp_core::EngineOutput> {
    s.chars()
        .map(|ch| press(st, ch, cfg, lex, pinyin, now))
        .collect()
}

#[test]
fn user_hit_only_word_auto_commits_unique4() {
    let cfg = cfg_cn();
    let lex = MockLexicon::with_words(&[("鹏派五笔", "eigt", "peng'pai'wu'bi", 24)]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "eigt", &cfg, &lex, None, 100);
    assert!(outs[0].commit.is_none() && outs[1].commit.is_none() && outs[2].commit.is_none());
    let last = outs[3].commit.as_ref().expect("第 4 码唯一自动上屏");
    assert_eq!(last.text.as_ref(), "鹏派五笔");
    assert_eq!(last.raw.as_ref(), "eigt");
    assert_eq!(st.buffer, "");

    // 关闭 auto_commit_unique4 时停在候选页：用户候选第 1，来源 User、码/拼音透传
    let mut cfg2 = cfg_cn();
    cfg2.input.auto_commit_unique4 = false;
    let mut st2 = pp_core::State::new(&cfg2);
    st2.chinese = true;
    let outs2 = type_str(&mut st2, "eigt", &cfg2, &lex, None, 100);
    let page = &outs2[3].candidates;
    assert_eq!(page.total, 1);
    let c = &page.items[0];
    assert_eq!(c.text.as_ref(), "鹏派五笔");
    assert_eq!(c.source, Source::User);
    assert_eq!(c.wubi_code.as_deref(), Some("eigt"));
    assert_eq!(c.pinyin.as_deref(), Some("peng'pai'wu'bi"));
    assert_eq!(c.weight, 24);

    // query_candidates 与状态机一致
    let all = query_candidates(
        "eigt",
        &cfg2,
        WubiIndex::embedded(),
        &ZeroBoost,
        None,
        Some(UserLayer::new(&lex, 100)),
    );
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].source, Source::User);
}

#[test]
fn user_hit_blocks_base_unique4_and_sorts_in_exact_layer() {
    let cfg = cfg_cn();
    // 基础 wqin 唯一（您）；用户加同码「测试」→ available=2，不自动上屏
    let lex = MockLexicon::with_words(&[("测试", "wqin", "ce'shi", 24)]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "wqin", &cfg, &lex, None, 100);
    assert!(
        outs.iter().all(|o| o.commit.is_none()),
        "available=2 不应自动上屏"
    );
    let page = &outs[3].candidates;
    assert_eq!(page.total, 2);
    assert_eq!(page.items[0].text.as_ref(), "您");
    assert_eq!(page.items[0].source, Source::WubiFull);
    assert_eq!(page.items[1].text.as_ref(), "测试");
    assert_eq!(page.items[1].source, Source::User);
    // 空格提交首选（您）
    let out = press(&mut st, ' ', &cfg, &lex, None, 100);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "您");
    assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wqin");
}

#[test]
fn user_prefix_hit_joins_prefix_layer_after_exact_and_before_prefix() {
    let mut cfg = cfg_cn();
    cfg.input.auto_commit_unique4 = false;
    // wq：基础 jian2「你」、前缀「您 3.09B / 低 699M …」；用户前缀词 bonus 1B → 排在您之后、低之前
    let lex = MockLexicon::with_words(&[("鹏派五笔", "wqvb", "peng'pai'wu'bi", 1_000_000_000)]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "wq", &cfg, &lex, None, 100);
    let items = &outs[1].candidates.items;
    let texts: Vec<&str> = items.iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(&texts[..4], &["你", "您", "鹏派五笔", "低"]);
    assert_eq!(items[2].source, Source::User);
    // 基础 available 131 + 用户新词 1 = 132
    assert_eq!(outs[1].candidates.total, 100); // 页内截断后总数仍是 100 条（total = 可翻页条数）
                                               // 直接查 query_candidates 验证 available 口径（WubiQueryResult 不直接暴露给状态机输出）
    let lex2 = MockLexicon::with_words(&[("鹏派五笔", "wqvb", "peng'pai'wu'bi", 1_000_000_000)]);
    let all = query_candidates(
        "wq",
        &cfg,
        WubiIndex::embedded(),
        &ZeroBoost,
        None,
        Some(UserLayer::new(&lex2, 100)),
    );
    assert_eq!(all.len(), 100);
    assert_eq!(all[2].text.as_ref(), "鹏派五笔");
}

#[test]
fn user_hit_duplicate_text_is_ignored() {
    // 用户词与基础候选同文本「你」（码 wqiy 前缀命中 wq）：忽略；结果与无用户层逐项一致
    let cfg = cfg_cn();
    let lex = MockLexicon::with_words(&[("你", "wqiy", "ni", 999_999_999)]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "wq", &cfg, &lex, None, 100);
    // 本用例使用 ZeroBoost（不注入 lex.bonus）；用户命中因文本与基础重复被忽略 → 结果与基础一致
    let base = WubiIndex::embedded().query("wq", QueryOptions::default());
    assert_eq!(outs[1].candidates.total, base.candidates.len());
    assert_eq!(
        outs[1].candidates.items[0].text.as_ref(),
        base.candidates[0].text.as_ref()
    );
    assert_eq!(outs[1].candidates.items[0].weight, 597_727_619);
    assert!(outs[1].candidates.items.len() >= 4);
}

#[test]
fn z_wildcard_queries_do_not_merge_user_hits() {
    let cfg = cfg_cn();
    let lex = MockLexicon::with_words(&[("测试", "aaaz", "ce'shi", 1_000_000_000)]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "aaaz", &cfg, &lex, None, 100);
    let last = outs.last().unwrap();
    assert!(last
        .candidates
        .items
        .iter()
        .all(|c| c.source != Source::User && c.text.as_ref() != "测试"));
}

#[test]
fn mixed_user_hit_appends_before_pinyin_and_dedupes() {
    let mut cfg = cfg_cn();
    cfg.input.mixed_pinyin = true;
    // 拼音通道基础：initial "eigt" → 同文本「鹏派五笔」（模拟用户同时在拼音词典里）→ 与五笔用户候选去重
    // 以及另一个拼音词「完全」验证追加顺序在五笔用户候选之后。
    let pinyin = MockPinyin::new(&[
        (PY_KIND_INITIAL, "eigt", "鹏派五笔", 99_999, PY_FLAG_WORD),
        (PY_KIND_INITIAL, "eigt", "完全", 25_334, PY_FLAG_WORD),
        (PY_KIND_FULL, "en'gao", "嗯高", 10, PY_FLAG_WORD),
        (PY_KIND_SINGLE, "ni", "你", 973_526, PY_FLAG_CHAR),
    ]);
    let lex = MockLexicon::with_words(&[("鹏派五笔", "eigt", "peng'pai'wu'bi", 24)]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "eigt", &cfg, &lex, Some(&pinyin), 100);
    let last = &outs[3];
    // 五笔用户候选唯一（可用）→ 仍按 auto_commit_unique4 自动上屏（混输按五笔通道判定）
    assert_eq!(
        last.commit.as_ref().unwrap().text.as_ref(),
        "鹏派五笔",
        "五笔用户候选 unique4 自动上屏"
    );

    // 关闭 auto4 查看完整候选列表：五笔用户候选在前，拼音「完全」追加在后，「鹏派五笔」不重复
    let mut cfg2 = cfg_cn();
    cfg2.input.mixed_pinyin = true;
    cfg2.input.auto_commit_unique4 = false;
    let mut st2 = pp_core::State::new(&cfg2);
    st2.chinese = true;
    let outs2 = type_str(&mut st2, "eigt", &cfg2, &lex, Some(&pinyin), 100);
    let items = &outs2[3].candidates.items;
    let texts: Vec<&str> = items.iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(texts, vec!["鹏派五笔", "完全"]);
    assert_eq!(items[0].source, Source::User);
    assert_eq!(items[1].source, Source::PinyinMixed);
    // query_candidates 一致
    let all = query_candidates(
        "eigt",
        &cfg2,
        WubiIndex::embedded(),
        &ZeroBoost,
        Some(&pinyin),
        Some(UserLayer::new(&lex, 100)),
    );
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].text.as_ref(), "鹏派五笔");
    assert_eq!(all[1].text.as_ref(), "完全");
}

#[test]
fn mixed_user_prefix_words_do_not_bury_direct_pinyin() {
    let mut cfg = cfg_cn();
    cfg.input.mixed_pinyin = true;
    cfg.candidate.count = 8;
    let pinyin = MockPinyin::new(&[
        (PY_KIND_SINGLE, "sou", "搜", 2944, PY_FLAG_CHAR),
        (PY_KIND_SINGLE, "sou", "艘", 630, PY_FLAG_CHAR),
        (PY_KIND_SINGLE, "fan", "饭", 11199, PY_FLAG_CHAR),
        (PY_KIND_SINGLE, "fan", "翻", 5742, PY_FLAG_CHAR),
    ]);
    let lex = MockLexicon::with_words(&[
        ("楼兰", "souf", "lou'lan", 1_000_000),
        ("楼道", "sout", "lou'dao", 900_000),
        ("楼前", "soue", "lou'qian", 800_000),
        ("楼盖", "soug", "lou'gai", 700_000),
        ("规划局", "fang", "gui'hua'ju", 1_000_000),
        ("截屏", "fanu", "jie'ping", 900_000),
    ]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "sou", &cfg, &lex, Some(&pinyin), 100);
    let items = &outs[2].candidates.items;
    let texts: Vec<&str> = items.iter().map(|c| c.text.as_ref()).collect();
    let sou = texts.iter().position(|&t| t == "搜").expect("搜");
    let lan = texts.iter().position(|&t| t == "楼兰").expect("楼兰");
    assert_eq!(sou, 0, "完整音节拼音搜首位（实测基线）: {texts:?}");
    assert_eq!(items[0].source, Source::PinyinMixed);
    assert!(sou < lan && lan < 8, "拼音在五笔前缀词前且同页: {texts:?}");
    assert!(items[1..lan]
        .iter()
        .any(|c| c.source.is_wubi() && c.source != Source::WubiPrefix));
    assert!(items
        .iter()
        .any(|c| c.source == Source::User && c.text.as_ref() == "楼兰"));

    // fan：五笔用户前缀词（规划局/截屏）也不得压住直接拼音「翻」。
    let mut st2 = pp_core::State::new(&cfg);
    st2.chinese = true;
    let outs = type_str(&mut st2, "fan", &cfg, &lex, Some(&pinyin), 100);
    let items = &outs[2].candidates.items;
    let texts: Vec<&str> = items.iter().map(|c| c.text.as_ref()).collect();
    let fan = texts.iter().position(|&t| t == "翻").expect("翻");
    let gui = texts.iter().position(|&t| t == "规划局").expect("规划局");
    assert!(
        fan < gui && fan < 8,
        "翻应在第一页且先于五笔前缀词: {texts:?}"
    );
}

#[test]
fn mixed_unique_user_wubi_does_not_hijack_longer_pinyin_phrase() {
    // 用户本机场景：用户词「增开」fuga 是 fuga 唯一五笔候选，但 fuga 还是 fu'gai/覆盖 的前缀。
    // 四码唯一自动上屏必须让位于可续写的全拼音；继续打 i 应得到「覆盖」，而不是提交「增开」。
    let mut cfg = cfg_cn();
    cfg.input.mixed_pinyin = true;
    cfg.input.mixed_pinyin_full = true;
    cfg.input.fifth_commits_first = true;
    cfg.input.auto_commit_first4 = true;
    cfg.input.auto_commit_unique4 = true;
    cfg.input.dynamic_freq = true;
    let pinyin = MockPinyin::new(&[(PY_KIND_FULL, "fu'gai", "覆盖", 4122, PY_FLAG_WORD)]);
    let lex = MockLexicon::with_words(&[("增开", "fuga", "zeng'kai", 0)]);
    let mut st = pp_core::State::new(&cfg);
    st.chinese = true;
    let outs = type_str(&mut st, "fugai", &cfg, &lex, Some(&pinyin), 100);
    assert!(
        outs.iter().all(|o| o.commit.is_none()),
        "fuga 可续成 fu'gai，不得自动提交用户词增开"
    );
    assert_eq!(st.buffer, "fugai");
    assert_eq!(outs[4].candidates.items[0].text.as_ref(), "覆盖");
    assert_eq!(outs[4].candidates.items[0].source, Source::PinyinFull);
    let out = press(&mut st, ' ', &cfg, &lex, Some(&pinyin), 100);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "覆盖");
    assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "fugai");
    assert!(st.buffer.is_empty());
}
