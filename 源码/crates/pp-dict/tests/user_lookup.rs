//! T1.9 学习后候选提升（真实数据）：
//! - 五笔：真实 `data/wubi86` 零权重重码字，学习一次（+24 加成）在同层跃居首位；最近使用分档；
//! - 拼音：真实 `data/pinyin` 现场构建 pppy，学过的内置词在同 tier 内按加成重排；
//! - 自定义词：`UserPinyinLookup`（基础 + 用户叠加）支持全拼/简拼/前缀，且状态机可整串上屏。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use pp_core::{
    query_mixed, query_pinyin_channel, step_with_dicts, vk, Config, InputEvent, KeyEvent, NoBoost,
    PinyinChars, PinyinWords, QueryOptions, State, SyllableTable, Wubi86Tables, WubiIndex,
};
use pp_dict::{
    PppyBuilder, PppyDict, UserPinyinLookup, UserStore, ENTRY_FLAG_CHAR, ENTRY_FLAG_WORD,
    KIND_FULL, KIND_INITIAL, KIND_SINGLE, USER_FLAG_IMPORTED, USER_FLAG_MANUAL,
    USER_FLAG_PINYIN_LEARN,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "pp_user_lookup_{}_{}_{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/pinyin")
}

/// 用仓库 `data/pinyin` 三表现场构建真实 `PppyDict`（与 `dict-builder build-pppy` 同逻辑）。
fn real_dict() -> &'static PppyDict {
    static DICT: OnceLock<PppyDict> = OnceLock::new();
    DICT.get_or_init(|| {
        let dir = data_dir();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let syll = SyllableTable::parse(&read(pp_core::SYLLABLES_FILE)).unwrap();
        syll.validate().unwrap();
        let chars = PinyinChars::parse(&read(pp_core::PINYIN_CHARS_FILE)).unwrap();
        chars.validate(&syll).unwrap();
        let words = PinyinWords::parse(&read(pp_core::PINYIN_WORDS_FILE)).unwrap();
        words.validate(&syll).unwrap();
        let mut b = PppyBuilder::new();
        for row in &words.rows {
            b.add(
                KIND_FULL,
                &row.full_key(),
                &row.word,
                row.weight,
                ENTRY_FLAG_WORD,
            )
            .unwrap();
            b.add(
                KIND_INITIAL,
                &row.initial_key(),
                &row.word,
                row.weight,
                ENTRY_FLAG_WORD,
            )
            .unwrap();
        }
        let mut buf = [0u8; 4];
        for row in &chars.rows {
            let text: &str = row.ch.encode_utf8(&mut buf);
            b.add(KIND_SINGLE, &row.pinyin, text, row.weight, ENTRY_FLAG_CHAR)
                .unwrap();
        }
        let built = b.build().unwrap();
        PppyDict::from_vec(built.bytes).unwrap()
    })
}

/// 找一组「全 4 码、全部权重 0、≥2 字」的真实重码字；返回 `(码, 零权字列表按字码点升序)`。
fn find_zero_weight_code() -> (String, Vec<char>) {
    let tables = Wubi86Tables::embedded();
    let chars = &tables.chars;
    let mut i = 0usize;
    while i < chars.len() {
        let code = chars[i].code.to_string();
        let mut j = i;
        while j < chars.len() && &*chars[j].code == code.as_str() {
            j += 1;
        }
        let group = &chars[i..j];
        if code.len() == 4 && group.len() >= 2 && group.iter().all(|e| e.weight == 0) {
            let mut zs: Vec<char> = group.iter().map(|e| e.ch).collect();
            zs.sort_unstable();
            return (code, zs);
        }
        i = j;
    }
    panic!("未找到全零权重 4 码重码组");
}

#[test]
fn wubi_real_zero_weight_learn_promotes_and_recency_tiers() {
    let (code, zeros) = find_zero_weight_code();
    let first = zeros[0];
    let last = *zeros.last().unwrap();
    assert_ne!(first, last);
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::default();

    // 无加成：同码全零权重，按字码点升序（first 在前）
    let r0 = idx.query_with(&code, opts, &NoBoost);
    assert!(r0.candidates.len() >= zeros.len());
    let texts0: Vec<String> = r0.candidates.iter().map(|c| c.text.to_string()).collect();
    assert_eq!(texts0[0], first.to_string(), "code={code} zeros={zeros:?}");
    assert!(texts0.contains(&last.to_string()));

    // 学一次 last（真实 UserStore → UserBoost）：weight=1 → 8 + 最近 16 = 24 > 0，同层升到首位
    let tmp = TempDir::new("wubi_promote");
    let now = 1_800_000_000u64;
    let mut store = UserStore::open(tmp.path(), now).unwrap();
    store
        .learn_selection(
            &last.to_string(),
            Some(&code),
            None,
            USER_FLAG_PINYIN_LEARN,
            now,
        )
        .unwrap();
    assert_eq!(store.bonus_at(&last.to_string(), now), 24);
    let boost = store.boost(now);
    let r1 = idx.query_with(&code, opts, &boost);
    assert_eq!(r1.candidates[0].text.as_ref(), last.to_string());
    assert_eq!(r1.candidates[0].weight, 24);
    assert_eq!(r1.candidates[0].wubi_code.as_deref(), Some(code.as_str()));
    // 其他零权字仍按原顺序排在其后
    assert_eq!(r1.candidates[1].text.as_ref(), first.to_string());
    assert_eq!(r1.candidates[1].weight, 0);
    // 五笔用户命中接口：exact + 前缀
    let hits = store.wubi_hits(&code, now, 10);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].exact);
    assert_eq!(hits[0].bonus, 24);
    let prefix = &code[..3];
    let hits_p = store.wubi_hits(prefix, now, 10);
    assert_eq!(
        hits_p.iter().filter(|h| h.text == last.to_string()).count(),
        1
    );
    // 一周后加成回落为仅权重 8
    assert_eq!(store.bonus_at(&last.to_string(), now + 604_801), 8);

    // 最近使用分档：同码两个零权字各学一次，一个 8 天前、一个刚用 → 刚用者在前
    let tmp2 = TempDir::new("wubi_recency");
    let mut s2 = UserStore::open(tmp2.path(), now).unwrap();
    s2.learn_selection(
        &first.to_string(),
        Some(&code),
        None,
        USER_FLAG_MANUAL,
        now - 604_801,
    )
    .unwrap();
    s2.learn_selection(&last.to_string(), Some(&code), None, USER_FLAG_MANUAL, now)
        .unwrap();
    let b2 = s2.boost(now);
    assert_eq!(s2.bonus_at(&first.to_string(), now), 8);
    assert_eq!(s2.bonus_at(&last.to_string(), now), 24);
    let r2 = idx.query_with(&code, opts, &b2);
    assert_eq!(r2.candidates[0].text.as_ref(), last.to_string());
    assert_eq!(r2.candidates[0].weight, 24);
    assert_eq!(r2.candidates[1].text.as_ref(), first.to_string());
    assert_eq!(r2.candidates[1].weight, 8);
}

#[test]
fn pinyin_real_builtin_boost_reorders_within_initial_tier() {
    let now = 1_800_000_000u64;
    let tmp = TempDir::new("py_boost");
    let mut store = UserStore::open(tmp.path(), now).unwrap();
    let cfg = Config::default();

    // 基线（真实 pppy）：nh 首位 你好 20728，女孩 11831
    let base = query_pinyin_channel("nh", &cfg, real_dict(), &NoBoost);
    assert_eq!(
        base.candidates
            .iter()
            .take(3)
            .map(|c| (c.text.as_ref(), c.weight))
            .collect::<Vec<_>>(),
        vec![("你好", 20728), ("女孩", 11831), ("您好", 4623)]
    );

    // 给「女孩」累计权重 1113（模拟多次学习/导入）：11831 + 1113*8 + 16 = 20751 > 20728
    let entry = store
        .upsert_word(
            "女孩",
            None,
            Some("nv'hai"),
            1113,
            USER_FLAG_PINYIN_LEARN,
            now,
        )
        .unwrap();
    assert_eq!(entry.weight, 1113);
    let boost = store.boost(now);
    let lookup = UserPinyinLookup::new(real_dict(), &store);
    let r = query_pinyin_channel("nh", &cfg, &lookup, &boost);
    assert_eq!(r.candidates[0].text.as_ref(), "女孩");
    assert_eq!(r.candidates[0].weight, 20_751);
    assert_eq!(r.candidates[1].text.as_ref(), "你好");
    assert_eq!(r.candidates[1].weight, 20_728);
    // 来源仍是混输上下文（len≤4 无 '）
    assert_eq!(r.candidates[0].source, pp_core::Source::PinyinMixed);

    // 无加成时合成查询与基础查询结果一致（用户命中与内置重复被去重，不改变顺序）
    let r0 = query_pinyin_channel("nh", &cfg, &lookup, &NoBoost);
    assert_eq!(r0.candidates, base.candidates);

    // 加成只改 tier 内顺序：其它键的基础 tier 行为不变（以 nihao 为例 你好 仍第一）
    let r_nh2 = query_pinyin_channel("nihao", &cfg, &lookup, &boost);
    let base_nh2 = query_pinyin_channel("nihao", &cfg, real_dict(), &NoBoost);
    assert_eq!(r_nh2.candidates, base_nh2.candidates);
}

#[test]
fn pinyin_user_custom_word_visible_full_initial_prefix_and_state_machine() {
    let now = 1_800_000_000u64;
    let tmp = TempDir::new("py_custom");
    let mut store = UserStore::open(tmp.path(), now).unwrap();
    let mut cfg = Config::default();
    cfg.input.auto_commit_unique4 = false; // 避免 4 码前缀触顶自动上屏干扰本测试
    store
        .upsert_word(
            "鹏派五笔",
            Some("eigt"),
            Some("peng'pai'wu'bi"),
            1,
            USER_FLAG_MANUAL | USER_FLAG_IMPORTED,
            now,
        )
        .unwrap();
    let boost = store.boost(now);
    let lookup = UserPinyinLookup::new(real_dict(), &store);
    let expect_w = 8 + 16; // weight 1 * 8 + 最近使用 16 = 24

    // 全拼精确（len 14 >4 → 纯拼音上下文，PinyinFull）
    let r = query_pinyin_channel("peng'pai'wu'bi", &cfg, &lookup, &boost);
    assert!(!r.candidates.is_empty());
    assert_eq!(r.candidates[0].text.as_ref(), "鹏派五笔");
    assert_eq!(r.candidates[0].weight, expect_w);
    assert_eq!(r.candidates[0].source, pp_core::Source::PinyinFull);
    assert_eq!(r.candidates[0].pinyin.as_deref(), Some("peng'pai'wu'bi"));

    // 简拼精确（len 4 无 ' → 混输上下文，PinyinMixed）
    let r = query_pinyin_channel("ppwb", &cfg, &lookup, &boost);
    let c = r
        .candidates
        .iter()
        .find(|c| c.text.as_ref() == "鹏派五笔")
        .expect("简拼 ppwb 应命中用户词");
    assert_eq!(c.weight, expect_w);
    assert_eq!(c.source, pp_core::Source::PinyinMixed);
    assert_eq!(c.pinyin.as_deref(), Some("ppwb"));

    // 全拼前缀（末音节未完成路径 / 完整前缀）
    let r = query_pinyin_channel("peng'pai'wu'b", &cfg, &lookup, &boost);
    let c = r
        .candidates
        .iter()
        .find(|c| c.text.as_ref() == "鹏派五笔")
        .expect("全拼前缀应命中用户词");
    assert_eq!(c.weight, expect_w);
    assert_eq!(c.pinyin.as_deref(), Some("peng'pai'wu'bi"));

    // 混输 query_mixed（含 ' → 只拼音通道）
    let q = query_mixed(
        "peng'pai'wu'bi",
        &cfg,
        WubiIndex::embedded(),
        &boost,
        &lookup,
    );
    assert!(q.wubi.is_none());
    assert_eq!(q.candidates[0].text.as_ref(), "鹏派五笔");
    assert_eq!(q.pinyin_added, q.candidates.len());

    // 状态机整串输入 + 空格上屏（UserBoost + UserPinyinLookup 注入 step_with_dicts）
    let idx = WubiIndex::embedded();
    let mut st = State::new(&cfg).with_chinese(true);
    let mut last_out = None;
    for ch in "peng'pai'wu'bi ".chars() {
        let ev = if ch == ' ' {
            InputEvent::Key(KeyEvent::key(vk::SPACE))
        } else {
            InputEvent::Key(KeyEvent::char(ch))
        };
        let (ns, out) = step_with_dicts(&st, &ev, &cfg, idx, &boost, Some(&lookup));
        st = ns;
        last_out = Some(out);
    }
    let out = last_out.unwrap();
    let commit = out.commit.expect("空格应上屏首选");
    assert_eq!(commit.text.as_ref(), "鹏派五笔");
    assert_eq!(out.composition, None);
    assert!(out.candidates.is_empty());

    // wubi_hits 也能取到该自定义词（供 T1.11 Engine 合并）
    let hits = store.wubi_hits("eigt", now, 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "鹏派五笔");
    assert!(hits[0].exact);
    assert_eq!(hits[0].bonus, expect_w);
}

#[test]
fn entries_for_text_lists_active_codes_and_skips_other_texts() {
    let tmp = TempDir::new("entries_for_text");
    let mut store = UserStore::open(tmp.path(), 100).unwrap();
    store
        .upsert_word("虚标", Some("bbbb"), None, 1, USER_FLAG_MANUAL, 101)
        .unwrap();
    store
        .upsert_word("虚标", Some("aaaa"), None, 1, USER_FLAG_MANUAL, 102)
        .unwrap();
    store
        .upsert_word("别词", Some("cccc"), None, 1, USER_FLAG_MANUAL, 103)
        .unwrap();
    let codes: Vec<&str> = store
        .entries_for_text("虚标")
        .into_iter()
        .map(|e| e.wubi_code.as_str())
        .collect();
    assert_eq!(codes, vec!["aaaa", "bbbb"]);
    assert!(store.entries_for_text("不存在").is_empty());
    // 墓碑不计入 active 文本。
    store.delete_entry("虚标", Some("aaaa"), 104).unwrap();
    let codes: Vec<&str> = store
        .entries_for_text("虚标")
        .into_iter()
        .map(|e| e.wubi_code.as_str())
        .collect();
    assert_eq!(codes, vec!["bbbb"]);
}
