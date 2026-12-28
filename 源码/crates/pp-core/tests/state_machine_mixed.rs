//! T1.8 混输状态机集成测试：用内存 mock 拼音词典 + 内嵌五笔索引验证
//! 混输路由、`'` 分隔/第三候选优先级、自动上屏、超长、失焦/标点/Tab 等行为。

use std::cmp::Ordering;
use std::collections::HashMap;

use pp_core::{
    step_with_dicts, vk, Candidate, Config, EngineOutput, InputEvent, KeyEvent, NoBoost, PinyinHit,
    PinyinLookup, QueryOptions, Source, State, WubiIndex, PY_FLAG_CHAR, PY_FLAG_WORD, PY_KIND_FULL,
    PY_KIND_INITIAL, PY_KIND_SINGLE,
};

// ---------------------------------------------------------------------------
// mock 拼音词典
// ---------------------------------------------------------------------------

fn cmp_utf16_units(a: &str, b: &str) -> Ordering {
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

type MockMap = HashMap<(u16, String), Vec<(String, u32, u16)>>;

struct MockPinyin {
    map: MockMap,
}

impl MockPinyin {
    fn new(rows: &[(u16, &str, &str, u32, u16)]) -> Self {
        let mut map: MockMap = HashMap::new();
        for &(kind, key, text, weight, flags) in rows {
            map.entry((kind, key.to_string()))
                .or_default()
                .push((text.to_string(), weight, flags));
        }
        for list in map.values_mut() {
            list.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| cmp_utf16_units(&a.0, &b.0))
                    .then_with(|| a.0.cmp(&b.0))
            });
        }
        Self { map }
    }

    fn default_table() -> Self {
        Self::new(&[
            // 全拼
            (PY_KIND_FULL, "ni'hao", "你好", 20728, PY_FLAG_WORD),
            (PY_KIND_FULL, "ni'hao'a", "你好啊", 307, PY_FLAG_WORD),
            (PY_KIND_FULL, "ni'hao'ma", "你好吗", 182, PY_FLAG_WORD),
            (PY_KIND_FULL, "ni'hai", "你还", 3685, PY_FLAG_WORD),
            (PY_KIND_FULL, "xi'an", "西安", 5095, PY_FLAG_WORD),
            (PY_KIND_FULL, "xi'an", "西岸", 216, PY_FLAG_WORD),
            (PY_KIND_FULL, "xi'an'shi", "西安市", 544, PY_FLAG_WORD),
            (PY_KIND_FULL, "zhong'guo", "中国", 106588, PY_FLAG_WORD),
            // 简拼
            (PY_KIND_INITIAL, "nh", "你好", 20728, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "nh", "女孩", 11831, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "nh", "您好", 4623, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "wq", "完全", 25334, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "wq", "武器", 6196, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "wq", "你", 99999, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "wqin", "无情人", 5, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "zgrm", "中国人民", 1364, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "zh", "最后", 38459, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "zh", "之后", 37747, PY_FLAG_WORD),
            // 单字
            (PY_KIND_SINGLE, "ni", "你", 973526, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ni", "拟", 2833, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ni", "尼", 2504, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "nian", "年", 105268, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "nin", "您", 44386, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "n", "嗯", 31982, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "an", "按", 25812, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "an", "俺", 16897, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ang", "昂", 1474, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "zhong", "中", 243213, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "zhe", "这", 178109, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "zhao", "找", 78056, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "lue", "略", 2038, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "xi", "西", 50000, PY_FLAG_CHAR),
        ])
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
        let mut hits = Vec::new();
        for ((k, key), list) in &self.map {
            if *k != kind || !key.starts_with(prefix) {
                continue;
            }
            for (t, w, f) in list {
                hits.push(PinyinHit {
                    text: t.clone(),
                    key: key.clone(),
                    kind,
                    flags: *f,
                    weight: *w,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then_with(|| cmp_utf16_units(&a.text, &b.text))
                .then_with(|| a.key.cmp(&b.key))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for h in hits {
            if seen.insert(h.text.clone()) {
                out.push(h);
                if out.len() == limit {
                    break;
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// 辅助
// ---------------------------------------------------------------------------

fn cfg() -> Config {
    Config::default()
}

fn cn(c: &Config) -> State {
    State::new(c).with_chinese(true)
}

fn key(c: char) -> InputEvent {
    InputEvent::Key(KeyEvent::char(c))
}

fn step_m(
    st: &State,
    ev: &InputEvent,
    c: &Config,
    pinyin: &dyn PinyinLookup,
) -> (State, EngineOutput) {
    step_with_dicts(st, ev, c, WubiIndex::embedded(), &NoBoost, Some(pinyin))
}

fn type_str(st: &State, s: &str, c: &Config, pinyin: &dyn PinyinLookup) -> (State, EngineOutput) {
    let mut cur = st.clone();
    let mut last = None;
    for ch in s.chars() {
        let ev = if ch == ' ' {
            InputEvent::Key(KeyEvent::key(vk::SPACE))
        } else {
            key(ch)
        };
        let (n, o) = step_m(&cur, &ev, c, pinyin);
        cur = n;
        last = Some(o);
    }
    (cur, last.expect("至少一个键"))
}

fn texts(cands: &[Candidate]) -> Vec<&str> {
    cands.iter().map(|c| c.text.as_ref()).collect()
}

fn commit_text(o: &EngineOutput) -> Option<&str> {
    o.commit.as_ref().map(|c| c.text.as_ref())
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[test]
fn nihao_full_pinyin_commits_word() {
    let c = cfg();
    let m = MockPinyin::default_table();
    let st = cn(&c);
    let (st, out) = type_str(&st, "nihao", &c, &m);
    assert_eq!(st.buffer, "nihao");
    assert_eq!(out.composition.as_ref().unwrap().text, "nihao");
    assert_eq!(
        texts(&out.candidates.items),
        vec!["你好", "你好啊", "你好吗"]
    );
    assert!(out
        .candidates
        .items
        .iter()
        .all(|x| x.source == Source::PinyinFull));
    assert_eq!(out.candidates.total, 3);
    let (st2, out2) = step_m(&st, &key(' '), &c, &m);
    assert_eq!(commit_text(&out2), Some("你好"));
    assert_eq!(out2.commit.as_ref().unwrap().raw.as_ref(), "nihao");
    assert!(st2.buffer.is_empty());
    assert!(out2.composition.is_none());
}

#[test]
fn nh_and_zgrm_merge_wubi_first_pinyin_appended() {
    let c = cfg();
    let m = MockPinyin::default_table();
    // nh：五笔候选（收…）整体在前；拼音 你好/女孩/您好 以 PinyinMixed 追加在后
    let (st, out) = type_str(&cn(&c), "nh", &c, &m);
    assert_eq!(st.buffer, "nh");
    assert_eq!(out.candidates.items[0].text.as_ref(), "收");
    assert!(out.candidates.items[0].source.is_wubi());
    // 首页 8 条仍全是五笔候选（混输生僻 WubiPrefix 过滤后不再硬编码旧页数 13）；
    // 翻到拼音追加所在页验证五笔整体在前、拼音 PinyinMixed 追加在后。
    assert!(out.candidates.items.iter().all(|x| x.source.is_wubi()));
    let mut st_p = st.clone();
    let mut last_o = out.clone();
    let mut seen_pinyin_page = None;
    while last_o.candidates.has_next {
        let (n, o_step) = step_m(&st_p, &key('='), &c, &m);
        st_p = n;
        last_o = o_step;
        if last_o
            .candidates
            .items
            .iter()
            .any(|x| x.source == Source::PinyinMixed)
        {
            seen_pinyin_page = Some(last_o.clone());
            break;
        }
    }
    let pinyin_page = seen_pinyin_page.expect("拼音追加页应存在");
    let first_py = pinyin_page
        .candidates
        .items
        .iter()
        .position(|x| x.source == Source::PinyinMixed)
        .unwrap();
    assert_eq!(pinyin_page.candidates.items[first_py].text.as_ref(), "你好");
    assert_eq!(
        pinyin_page.candidates.items[first_py + 1].text.as_ref(),
        "女孩"
    );
    // 生僻 WubiPrefix（裝 52/妝 12/獎 38/狀 24 等）不再混入首屏；纯五笔查询仍保留完整候选。
    assert_eq!(out.candidates.items[0].text.as_ref(), "收");
    let pure_nh = WubiIndex::embedded().query("nh", QueryOptions::default());
    assert!(pure_nh.candidates.iter().any(|x| x.text.as_ref() == "裝"));
    assert!(!out.candidates.items.iter().any(|x| x.text.as_ref() == "裝"));
    // 空格 = 五笔候选首位（§5.3 五笔候选整体优先）
    let (_st, o) = step_m(&st, &key(' '), &c, &m);
    assert_eq!(commit_text(&o), Some("收"));

    // zgrm：五笔 z 通配候选在前；拼音 中国人民 追加（4 码词组表启用后候选可能跨页，按页定位）
    let (st, out) = type_str(&cn(&c), "zgrm", &c, &m);
    assert_eq!(out.candidates.items[0].text.as_ref(), "寶");
    let mut st_p = st.clone();
    let mut last_o = out.clone();
    let mut found_source = None;
    let mut guard = 0;
    while guard < 200 {
        if let Some(item) = last_o
            .candidates
            .items
            .iter()
            .find(|x| x.text.as_ref() == "中国人民")
        {
            found_source = Some(item.source);
            break;
        }
        if !last_o.candidates.has_next {
            break;
        }
        let (n, o_step) = step_m(&st_p, &key('='), &c, &m);
        st_p = n;
        last_o = o_step;
        guard += 1;
    }
    assert_eq!(found_source, Some(Source::PinyinMixed));
    let (_st, o) = step_m(&st, &key(' '), &c, &m);
    assert_eq!(commit_text(&o), Some("寶")); // 五笔优先（拼音通道首位见 pinyin_query 单测）

    // wq：五笔首位 你；拼音 完全/武器 追加（重复的「你」被去重）
    let (st, out) = type_str(&cn(&c), "wq", &c, &m);
    assert_eq!(out.candidates.items[0].text.as_ref(), "你");
    assert_eq!(out.candidates.items[0].source, Source::WubiJian2);
    assert!(out.candidates.items.iter().all(|x| x.source.is_wubi()));
    // 过滤生僻 WubiPrefix 后总页数变化；翻到最后一页验证拼音「完全/武器」仍追加在后（你 已去重）。
    let mut st_p = st.clone();
    let mut last_o = out.clone();
    while last_o.candidates.has_next {
        let (n, o_step) = step_m(&st_p, &key('='), &c, &m);
        st_p = n;
        last_o = o_step;
    }
    let py: Vec<&str> = last_o
        .candidates
        .items
        .iter()
        .filter(|x| x.source == Source::PinyinMixed)
        .map(|x| x.text.as_ref())
        .collect();
    assert_eq!(py, vec!["完全", "武器"]);
    let (_st, o) = step_m(&st, &key(' '), &c, &m);
    assert_eq!(commit_text(&o), Some("你"));
}

#[test]
fn apostrophe_splits_syllables_and_enters_pinyin_only_mode() {
    let c = cfg();
    let m = MockPinyin::default_table();
    let st = cn(&c);
    // x i：混输（五笔 + 拼音）
    let (st, _o) = type_str(&st, "xi", &c, &m);
    assert_eq!(st.buffer, "xi");
    // ' ：xi 是完整音节 → 入缓冲作分隔符；含 ' → 只走拼音（来源 PinyinFull）
    let (st, o) = step_m(&st, &key('\''), &c, &m);
    assert_eq!(st.buffer, "xi'");
    assert!(o.consumed);
    assert_eq!(texts(&o.candidates.items), vec!["西安", "西安市", "西岸"]);
    assert!(o
        .candidates
        .items
        .iter()
        .all(|x| x.source == Source::PinyinFull));
    // a：xi'a → 全拼前缀 → 西安…
    let (st, o) = type_str(&st, "a", &c, &m);
    assert_eq!(st.buffer, "xi'a");
    assert_eq!(o.candidates.items[0].text.as_ref(), "西安");
    // n：xi'an → 精确 西安/西岸 先于前缀追加 西安市
    let (st, o) = type_str(&st, "n", &c, &m);
    assert_eq!(st.buffer, "xi'an");
    assert_eq!(texts(&o.candidates.items), vec!["西安", "西岸", "西安市"]);
    let (_st, o) = step_m(&st, &key(' '), &c, &m);
    assert_eq!(commit_text(&o), Some("西安"));
    assert_eq!(o.commit.as_ref().unwrap().raw.as_ref(), "xi'an");

    // 退格回到 xi'a 再回到 xi' 再回到 xi（恢复混输上下文）
    let (st, _o) = type_str(&cn(&c), "xi'an", &c, &m);
    let (st, o) = step_m(&st, &InputEvent::Key(KeyEvent::key(vk::BACK)), &c, &m);
    assert_eq!(st.buffer, "xi'a");
    assert_eq!(o.candidates.items[0].text.as_ref(), "西安");
    let (st, _o) = step_m(&st, &InputEvent::Key(KeyEvent::key(vk::BACK)), &c, &m);
    assert_eq!(st.buffer, "xi'");
    let (st, o) = step_m(&st, &InputEvent::Key(KeyEvent::key(vk::BACK)), &c, &m);
    assert_eq!(st.buffer, "xi");
    // 恢复 2 位无 ' 的完整音节 xi → 五笔简码「纱」在首，直接拼音「西」随后；
    // 新规则过滤混输里生僻 WubiPrefix（弾/糸/紗/绱/颍/绡…），因此首屏只剩常用两候选。
    assert_eq!(o.candidates.items[0].text.as_ref(), "纱");
    assert!(o.candidates.items[0].source.is_wubi());
    assert_eq!(o.candidates.items[1].text.as_ref(), "西");
    assert_eq!(o.candidates.items[1].source, Source::PinyinMixed);
    assert_eq!(o.candidates.total, 2);
    assert!(!o.candidates.items.iter().any(|x| x.text.as_ref() == "弾"));
    let pure_xi = WubiIndex::embedded().query("xi", QueryOptions::default());
    assert!(pure_xi.candidates.iter().any(|x| x.text.as_ref() == "弾"));
}

#[test]
fn apostrophe_falls_back_to_third_candidate_when_not_splittable() {
    let c = cfg();
    let m = MockPinyin::default_table();
    // wq 非完整音节 → ' 不进缓冲，按第三候选处理
    let (st, _out) = type_str(&cn(&c), "wq", &c, &m);
    let wubi_wq = WubiIndex::embedded().query("wq", QueryOptions::default());
    let third = wubi_wq.candidates[2].text.clone();
    let (st2, o) = step_m(&st, &key('\''), &c, &m);
    assert_eq!(commit_text(&o), Some(third.as_ref()));
    assert_eq!(o.commit.as_ref().unwrap().raw.as_ref(), "wq");
    assert!(st2.buffer.is_empty());

    // ni 是完整音节 → ' 入缓冲；再按 ' 时末段为空 → 第三候选
    let (st, _out) = type_str(&cn(&c), "ni", &c, &m);
    let (st, o) = step_m(&st, &key('\''), &c, &m);
    assert_eq!(st.buffer, "ni'");
    assert_eq!(o.candidates.items[0].text.as_ref(), "你好");
    let third_ni = o.candidates.items[2].text.clone();
    let (st2, o) = step_m(&st, &key('\''), &c, &m);
    assert_eq!(commit_text(&o), Some(third_ni.as_ref()));
    assert_eq!(o.commit.as_ref().unwrap().raw.as_ref(), "ni'");
    assert!(st2.buffer.is_empty());

    // xi 后可分隔，' 后 a/n 等已测；n 后 '（n 是完整音节）允许但全拼前缀 n' 无候选 → 回退单字精确「嗯」
    let (st, _o) = type_str(&cn(&c), "n", &c, &m);
    assert_eq!(st.buffer, "n");
    let (st, o) = step_m(&st, &key('\''), &c, &m);
    assert_eq!(st.buffer, "n'");
    assert_eq!(texts(&o.candidates.items), vec!["嗯"]);
    assert!(!o.beep);
}

#[test]
fn auto_commit_unique4_still_fires_in_mixed_mode() {
    let c = cfg();
    let m = MockPinyin::default_table();
    let (st, out) = type_str(&cn(&c), "wqin", &c, &m);
    // 4 码唯一（无 Z）→ 立即上屏「您」，即使拼音词典能给出候选（mock 无 wqin? 有：无情人）
    assert_eq!(commit_text(&out), Some("您"));
    assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wqin");
    assert!(st.buffer.is_empty());
    assert!(out.candidates.is_empty());
}

#[test]
fn buffer_limit_32_in_mixed_and_4_in_pure() {
    let c = cfg();
    let m = MockPinyin::default_table();
    // 混输：连续 33 个 a；第 33 个被忽略并蜂鸣，缓冲保持 32
    let mut st = cn(&c);
    for _ in 0..32 {
        let (n, _o) = step_m(&st, &key('a'), &c, &m);
        st = n;
    }
    assert_eq!(st.buffer.len(), 32);
    let (st2, o) = step_m(&st, &key('a'), &c, &m);
    assert_eq!(st2.buffer.len(), 32);
    assert_eq!(st2.buffer, st.buffer);
    assert!(o.consumed && o.beep);
    assert_eq!(o.composition.as_ref().unwrap().text.len(), 32);

    // 关闭混输 + 注入拼音词典 → 退化为纯五笔（上限 4，第五码忽略+蜂鸣）
    let mut c2 = c.clone();
    c2.input.mixed_pinyin = false;
    let st = cn(&c2);
    let (st, _o) = type_str(&st, "wqiy", &c2, &m);
    assert_eq!(st.buffer, "wqiy");
    let (st2, o) = step_m(&st, &key('i'), &c2, &m);
    assert_eq!(st2.buffer, "wqiy");
    assert!(o.beep && o.consumed);
    // 同样输入全程走 step_with_dicts(pinyin=None) 也应纯五笔
    let mut cur = cn(&c2);
    let chars: Vec<char> = "wqiyi".chars().collect();
    for (idx, ch) in chars.iter().enumerate() {
        let (n, o) = step_with_dicts(&cur, &key(*ch), &c2, WubiIndex::embedded(), &NoBoost, None);
        cur = n;
        if idx == chars.len() - 1 {
            assert!(o.beep && o.consumed);
        }
    }
    assert_eq!(cur.buffer, "wqiy");
}

#[test]
fn fifth_commits_first_in_mixed_wubi_without_breaking_pinyin() {
    let mut c = cfg();
    c.input.fifth_commits_first = true;
    let m = MockPinyin::default_table();
    // dnal = 成功/尷 两候选；第 5 码 q 上屏首选「成功」并开启新组合 q，接着 eun + 空格 = 解决。
    let (st, out) = type_str(&cn(&c), "dnal", &c, &m);
    assert_eq!(st.buffer, "dnal");
    assert!(out.commit.is_none());
    assert_eq!(texts(&out.candidates.items), vec!["成功", "尷"]);
    let (st, out) = step_m(&st, &key('q'), &c, &m);
    assert_eq!(commit_text(&out), Some("成功"));
    assert_eq!(st.buffer, "q");
    assert!(out.composition.as_ref().is_some_and(|x| x.text == "q"));
    let (st, out) = type_str(&st, "eun ", &c, &m);
    assert_eq!(commit_text(&out), Some("解决"));
    assert!(st.buffer.is_empty());

    // zhon 虽有四码词组候选（中断/片断），追加 g 后能组成拼音 zhong → 不第五码上屏；长拼音词仍成立。
    let (st, out) = type_str(&cn(&c), "zhong", &c, &m);
    assert_eq!(st.buffer, "zhong");
    assert!(out.commit.is_none());
    let (_st, out) = type_str(&st, "guo ", &c, &m);
    assert_eq!(commit_text(&out), Some("中国"));
}

#[test]
fn auto_commit_first4_commits_nonunique_wubi_in_mixed() {
    let mut c = cfg();
    c.input.auto_commit_first4 = true;
    c.input.fifth_commits_first = false; // 单独验证四码首选开关的连续上屏
    let m = MockPinyin::default_table();
    let (st, out) = type_str(&cn(&c), "yiyy", &c, &m);
    assert!(out.commit.is_none(), "四码非唯一先展示候选，不立即上屏");
    assert_eq!(st.buffer, "yiyy");
    assert_eq!(texts(&out.candidates.items), vec!["应该", "就该"]);
    let (st2, out2) = step_m(&st, &key('q'), &c, &m);
    assert_eq!(commit_text(&out2), Some("应该"));
    assert_eq!(out2.commit.as_ref().unwrap().raw.as_ref(), "yiyy");
    assert_eq!(st2.buffer, "q");
    assert!(out2.composition.as_ref().is_some_and(|x| x.text == "q"));
}

#[test]
fn cancel_on_empty_keeps_wubi_phrase_prefix_in_mixed() {
    // 混输下 esm 暂无候选，但仍是词组 采购/采风（esmq）的有效前缀，不应清空缓冲。
    let mut c = cfg();
    c.input.cancel_on_empty = true;
    let m = MockPinyin::default_table();
    let (st, o) = type_str(&cn(&c), "esm", &c, &m);
    assert_eq!(st.buffer, "esm");
    assert!(o.beep);
    assert!(o.candidates.is_empty());
    assert!(o.composition.is_some());
    let (st, o) = type_str(&st, "q", &c, &m);
    assert_eq!(st.buffer, "esmq");
    assert!(texts(&o.candidates.items).contains(&"采购"));
    let (_st, o) = type_str(&st, " ", &c, &m);
    assert_eq!(commit_text(&o), Some("采购"));
}

#[test]
fn no_match_beep_and_cancel_on_empty_in_mixed() {
    let mut c = cfg();
    c.input.auto_commit_unique4 = false; // vvvv 是唯一四码；关闭后验证「无候选保留缓冲」
    let m = MockPinyin::default_table();
    let (st, o) = type_str(&cn(&c), "vvvvv", &c, &m);
    assert_eq!(st.buffer, "vvvvv");
    assert!(o.beep);
    assert!(o.candidates.is_empty());
    assert!(o.composition.is_some()); // 保留缓冲，等待退格

    c.input.cancel_on_empty = true;
    let (st, o) = type_str(&cn(&c), "vvvvv", &c, &m);
    assert!(o.beep);
    assert!(st.buffer.is_empty());
    assert!(o.composition.is_none());
    assert!(o.candidates.is_empty());
}

#[test]
fn channel_switches_in_state_machine() {
    let c = cfg();
    let m = MockPinyin::default_table();
    // 关闭简拼：nh 仅五笔候选，不追加拼音
    let mut c1 = c.clone();
    c1.input.mixed_pinyin_initial = false;
    let (_st, out) = type_str(&cn(&c1), "nh", &c1, &m);
    let wubi_nh = WubiIndex::embedded().query("nh", QueryOptions::default());
    assert_eq!(out.candidates.total, wubi_nh.candidates.len());
    assert!(out.candidates.items.iter().all(|x| x.source.is_wubi()));
    // 关闭全拼：nihao 纯拼音通道无候选（初始 nihao 无键）→ 蜂鸣、保留缓冲
    let mut c2 = c.clone();
    c2.input.mixed_pinyin_full = false;
    let (st, out) = type_str(&cn(&c2), "nihao", &c2, &m);
    assert_eq!(st.buffer, "nihao");
    assert!(out.beep);
    assert!(out.candidates.is_empty());
    // 全拼+简拼都关闭 → 退化纯五笔（缓冲上限 4）
    let mut c3 = c.clone();
    c3.input.mixed_pinyin_full = false;
    c3.input.mixed_pinyin_initial = false;
    let (st, _o) = type_str(&cn(&c3), "nihao", &c3, &m);
    assert_eq!(st.buffer, "niha");
}

#[test]
fn focus_lost_punct_tab_use_mixed_first_candidate() {
    let c = cfg();
    let m = MockPinyin::default_table();
    // 失焦：提交当前页首选（拼音）
    let (st, _o) = type_str(&cn(&c), "nihao", &c, &m);
    let (st2, o) = step_m(&st, &InputEvent::FocusLost, &c, &m);
    assert_eq!(commit_text(&o), Some("你好"));
    assert!(st2.buffer.is_empty());

    // 标点：自动上屏首选 + 标点
    let (st, _o) = type_str(&cn(&c), "nihao", &c, &m);
    let (st2, o) = step_m(&st, &key(','), &c, &m);
    assert_eq!(commit_text(&o), Some("你好，"));
    assert_eq!(o.commit.as_ref().unwrap().raw.as_ref(), "nihao");
    assert!(st2.buffer.is_empty());

    // Tab：上屏原码
    let (st, _o) = type_str(&cn(&c), "nihao", &c, &m);
    let (st2, o) = step_m(&st, &InputEvent::Key(KeyEvent::key(vk::TAB)), &c, &m);
    assert_eq!(commit_text(&o), Some("nihao"));
    assert_eq!(o.commit.as_ref().unwrap().raw.as_ref(), "nihao");
    assert!(st2.buffer.is_empty());

    // 数字选：2 → 第二候选（你好啊）；3 → 第三候选（你好吗）；; → 第二候选
    let (st, _o) = type_str(&cn(&c), "nihao", &c, &m);
    let (st2, o) = step_m(&st, &key('2'), &c, &m);
    assert_eq!(commit_text(&o), Some("你好啊"));
    assert_eq!(o.commit.as_ref().unwrap().raw.as_ref(), "nihao");
    assert!(st2.buffer.is_empty());
    let (st, _o) = type_str(&cn(&c), "nihao", &c, &m);
    let (_st2, o) = step_m(&st, &key('3'), &c, &m);
    assert_eq!(commit_text(&o), Some("你好吗"));
    let (st, _o) = type_str(&cn(&c), "nihao", &c, &m);
    let (_st2, o) = step_m(&st, &key(';'), &c, &m);
    assert_eq!(commit_text(&o), Some("你好啊"));
}

#[test]
fn lve_and_lue_channel_equal_and_commit_pinyin_when_wubi_empty_case() {
    let c = cfg();
    let m = MockPinyin::default_table();
    // 纯拼音通道（通过 length>4 或含 ' 上下文不可用；直接验证混输上下文追加）：lve/lue 均得 略
    let (_st, out1) = type_str(&cn(&c), "lve", &c, &m);
    let (_st, out2) = type_str(&cn(&c), "lue", &c, &m);
    let p1: Vec<&str> = out1
        .candidates
        .items
        .iter()
        .filter(|x| x.source == Source::PinyinMixed)
        .map(|x| x.text.as_ref())
        .collect();
    let p2: Vec<&str> = out2
        .candidates
        .items
        .iter()
        .filter(|x| x.source == Source::PinyinMixed)
        .map(|x| x.text.as_ref())
        .collect();
    assert_eq!(p1, vec!["略"]);
    assert_eq!(p1, p2);
}

#[test]
fn unique_wubi_does_not_hijack_complete_syllable_longer_phrase() {
    // 回归：deng 是内置唯一五笔候选「有情」，但同时是 deng'lu（登录）的前缀。
    // 本页拼音候选只有等长键 deng（等/登/灯…），也必须通过词典前缀判断存在更长全拼词，
    // 不能提前提交有情，后续 lu 要能继续组成登录。
    let mut c = cfg();
    c.input.fifth_commits_first = true;
    c.input.auto_commit_first4 = true;
    let m = MockPinyin::new(&[(PY_KIND_FULL, "deng'lu", "登录", 10628, PY_FLAG_WORD)]);
    let (st, out) = type_str(&cn(&c), "deng", &c, &m);
    assert!(
        out.commit.is_none(),
        "deng 可续成 deng'lu，不得自动提交有情"
    );
    assert_eq!(st.buffer, "deng");
    let (st, out) = type_str(&st, "lu ", &c, &m);
    assert_eq!(commit_text(&out), Some("登录"));
    assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "denglu");
    assert!(st.buffer.is_empty());
}
