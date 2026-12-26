//! T1.11 引擎 + 真实数据集成测试：
//! 真实 `data/wubi86` 索引 + 真实 `data/pinyin` 现场构建的 pppy + 真实 `UserStore`（临时目录）：
//! - 用户自定义五笔词唯一四码自动上屏、同码阻塞基础唯一四码；
//! - 五笔/拼音候选选择学习（权重/拼音键自动编码/来源 flags）与下次查询提升；
//! - 自动造词 2/3/4 字、重复/墓碑跳过、间隔/失焦/标点重置、刷盘后重开保留；
//! - 原码/标点/取消不学习。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use pp_core::{
    query_candidates, vk, Config, Engine, EngineEffect, InputEvent, KeyEvent, PinyinChars,
    PinyinWords, Source, State, SyllableTable, UserLayer, WubiIndex,
};
use pp_dict::{
    PppyBuilder, PppyDict, UserStore, ENTRY_FLAG_CHAR, ENTRY_FLAG_WORD, KIND_FULL, KIND_INITIAL,
    KIND_SINGLE, USER_FLAG_AUTO_CODED, USER_FLAG_AUTO_PHRASE, USER_FLAG_LEARNED, USER_FLAG_MANUAL,
    USER_FLAG_PINYIN_LEARN,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "pp_engine_store_{}_{}_{}",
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

fn cfg_cn() -> Config {
    let mut c = Config::default();
    c.input.initial_mode = pp_core::InitialMode::Chinese;
    c
}

fn cn_state(cfg: &Config) -> State {
    State::new(cfg).with_chinese(true)
}

fn key_for(ch: char) -> KeyEvent {
    if ch == ' ' {
        KeyEvent::key(vk::SPACE)
    } else {
        KeyEvent::char(ch)
    }
}

/// 逐键送入引擎（所有键同一时间 now），返回每次输出。
fn type_at(engine: &mut Engine<'_, UserStore>, s: &str, now: u64) -> Vec<pp_core::EngineOutput> {
    s.chars()
        .map(|ch| engine.process_key(&key_for(ch), now))
        .collect()
}

fn commits(outs: &[pp_core::EngineOutput]) -> String {
    outs.iter()
        .filter_map(|o| o.commit.as_ref())
        .map(|c| c.text.as_ref())
        .collect()
}

fn phrases(effects: &[EngineEffect]) -> Vec<(String, String, String, bool)> {
    effects
        .iter()
        .filter_map(|ef| match ef {
            EngineEffect::AutoPhrase { request, written } => Some((
                request.text.clone(),
                request.wubi_code.clone(),
                request.pinyin_key.clone(),
                *written,
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn user_word_auto_commit_learns_and_persists() {
    let tmp = TempDir::new("userword");
    let mut store = UserStore::open(tmp.path(), 1000).unwrap();
    store
        .upsert_word(
            "鹏派五笔",
            Some("eigt"),
            Some("peng'pai'wu'bi"),
            1,
            USER_FLAG_MANUAL | USER_FLAG_AUTO_CODED,
            1000,
        )
        .unwrap();
    let cfg = cfg_cn();
    let mut engine =
        Engine::new(cfg.clone(), WubiIndex::embedded(), None, store).with_state(cn_state(&cfg));
    let outs = type_at(&mut engine, "eigt", 1001);
    assert_eq!(commits(&outs), "鹏派五笔");
    let last = outs[3].commit.as_ref().unwrap();
    assert_eq!(last.raw.as_ref(), "eigt");
    // 学习：用户词权重 1 → 2
    let effects = engine.take_effects();
    assert_eq!(effects.len(), 1);
    match &effects[0] {
        EngineEffect::Learned(r) => {
            assert_eq!(r.text, "鹏派五笔");
            assert_eq!(r.wubi_code.as_deref(), Some("eigt"));
            assert_eq!(r.pinyin_key.as_deref(), Some("peng'pai'wu'bi"));
            assert!(!r.from_pinyin);
            assert_eq!(r.now, 1001);
        }
        other => panic!("{other:?}"),
    }
    let e = engine.user().entry("鹏派五笔", "eigt").unwrap();
    assert_eq!(e.weight, 2);
    assert_eq!(e.updated_at, 1001);
    engine.user_mut().flush(1002).unwrap();
    drop(engine);

    // 重开：保留权重与词条；再次输入仍自动上屏
    let store = UserStore::open(tmp.path(), 1100).unwrap();
    let e = store.entry("鹏派五笔", "eigt").unwrap();
    assert_eq!(e.weight, 2);
    assert_eq!(e.pinyin_key, "peng'pai'wu'bi");
    assert_eq!(
        e.flags,
        USER_FLAG_MANUAL | USER_FLAG_AUTO_CODED | USER_FLAG_LEARNED
    );
    let mut engine =
        Engine::new(cfg.clone(), WubiIndex::embedded(), None, store).with_state(cn_state(&cfg));
    let outs = type_at(&mut engine, "eigt", 1101);
    assert_eq!(commits(&outs), "鹏派五笔");
}

#[test]
fn user_word_same_code_blocks_base_unique4() {
    let tmp = TempDir::new("block");
    let mut store = UserStore::open(tmp.path(), 2000).unwrap();
    store
        .upsert_word(
            "测试",
            Some("wqin"),
            Some("ce'shi"),
            1,
            USER_FLAG_MANUAL,
            2000,
        )
        .unwrap();
    let cfg = cfg_cn();
    let mut engine =
        Engine::new(cfg.clone(), WubiIndex::embedded(), None, store).with_state(cn_state(&cfg));
    let outs = type_at(&mut engine, "wqin", 2001);
    assert_eq!(commits(&outs), "", "available=2 不应自动上屏");
    let page = &outs[3].candidates;
    assert_eq!(page.total, 2);
    assert_eq!(page.items[0].text.as_ref(), "您");
    assert_eq!(page.items[0].source, Source::WubiFull);
    assert_eq!(page.items[1].text.as_ref(), "测试");
    assert_eq!(page.items[1].source, Source::User);
    // 空格提交首选「您」并学习（MANUAL，权重 1）
    let out = engine.process_key(&key_for(' '), 2001);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "您");
    let learned: Vec<(String, Option<String>, Option<String>, bool)> = engine
        .take_effects()
        .into_iter()
        .filter_map(|ef| match ef {
            EngineEffect::Learned(r) => Some((r.text, r.wubi_code, r.pinyin_key, r.from_pinyin)),
            _ => None,
        })
        .collect();
    assert_eq!(
        learned,
        vec![(
            "您".to_string(),
            Some("wqin".to_string()),
            Some("nin".to_string()),
            false
        )]
    );
    let you = engine.user().entry("您", "wqin").unwrap();
    assert_eq!((you.weight, you.flags), (1, USER_FLAG_LEARNED));
    assert_eq!(you.pinyin_key, "nin");
}

#[test]
fn wubi_learning_increments_weight_and_pinyin_selection_learns_both_channels() {
    let tmp = TempDir::new("learn");
    let store = UserStore::open(tmp.path(), 3000).unwrap();
    let mut cfg = cfg_cn();
    cfg.input.mixed_pinyin = true;
    let pppy = real_dict();
    let mut engine = Engine::new(cfg.clone(), WubiIndex::embedded(), Some(pppy), store)
        .with_state(cn_state(&cfg));

    // 五笔唯一四码 wqin → 自动上屏「您」并学习；再次输入再学一次 → 权重 2
    let outs = type_at(&mut engine, "wqin", 3001);
    assert_eq!(commits(&outs), "您");
    let outs = type_at(&mut engine, "wqin", 3002);
    assert_eq!(commits(&outs), "您");
    let you = engine.user().entry("您", "wqin").unwrap();
    assert_eq!(you.weight, 2);
    assert_eq!(you.pinyin_key, "nin");
    assert_eq!(you.flags, USER_FLAG_LEARNED);
    engine.take_effects();

    // 真实拼音：nihao（len 5 纯拼音）→ 你好 → 学习 from_pinyin、自动编码 wqvb、拼音 ni'hao
    let outs = type_at(&mut engine, "nihao ", 3010);
    assert_eq!(commits(&outs), "你好");
    let effects = engine.take_effects();
    assert_eq!(effects.len(), 1);
    match &effects[0] {
        EngineEffect::Learned(r) => {
            assert_eq!(r.text, "你好");
            assert_eq!(r.wubi_code.as_deref(), Some("wqvb"));
            assert_eq!(r.pinyin_key.as_deref(), Some("ni'hao"));
            assert!(r.from_pinyin);
            assert_eq!(r.now, 3010);
        }
        other => panic!("{other:?}"),
    }
    let ent = engine.user().entry("你好", "wqvb").unwrap();
    assert_eq!(ent.weight, 1);
    assert_eq!(ent.flags, USER_FLAG_PINYIN_LEARN | USER_FLAG_AUTO_CODED);
    assert_eq!(ent.pinyin_key, "ni'hao");

    // 学习后拼音通道提升：再次输入 nihao（不提交）首位 你好 = 20728 + (1*8+16)=20752
    let outs = type_at(&mut engine, "nihao", 3020);
    let last = &outs[4];
    let first = &last.candidates.items[0];
    assert_eq!(first.text.as_ref(), "你好");
    assert_eq!(first.weight, 20_728 + 24);
    let esc = engine.process_key(&KeyEvent::key(vk::ESCAPE), 3025);
    assert!(esc.commit.is_none());

    // 五笔通道 wqvb：内嵌词组已含「你好」（20728×4096）；用户学习经加成 24 并入同一候选
    let outs = type_at(&mut engine, "wqvb", 3030);
    let last = &outs[3];
    let items = &last.candidates.items;
    assert_eq!(
        last.candidates.total, 3,
        "基础词组「你好/您好/像她」；用户学习以加成并入「你好」不重复"
    );
    let user_cand = items
        .iter()
        .find(|c| &*c.text == "你好")
        .expect("你好应出现在五笔候选");
    assert_eq!(user_cand.source, Source::WubiPhrase);
    assert_eq!(user_cand.wubi_code.as_deref(), Some("wqvb"));
    assert_eq!(user_cand.pinyin.as_deref(), None);
    assert_eq!(
        user_cand.weight,
        20_728 * 4096 + 24,
        "词组基础权重 + 用户学习加成（1*8 + 最近 16）"
    );
    // 查询辅助与状态机一致
    let all = query_candidates(
        "wqvb",
        &cfg,
        WubiIndex::embedded(),
        &pp_core::NoBoost,
        None,
        Some(UserLayer::new(engine.user(), 3030)),
    );
    assert!(all.iter().any(|c| &*c.text == "你好"
        && c.source == Source::WubiPhrase
        && c.weight == 20_728 * 4096));
}

#[test]
fn raw_punct_focus_do_not_learn() {
    let tmp = TempDir::new("nolearn");
    let store = UserStore::open(tmp.path(), 4000).unwrap();
    let cfg = cfg_cn();
    let mut engine =
        Engine::new(cfg.clone(), WubiIndex::embedded(), None, store).with_state(cn_state(&cfg));

    // Tab 原码
    type_at(&mut engine, "wq", 4001);
    let out = engine.process_key(&KeyEvent::key(vk::TAB), 4001);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "wq");
    // 组合中标点自动上屏（你，）
    type_at(&mut engine, "wq", 4002);
    let out = engine.process_key(&KeyEvent::char(','), 4002);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "你，");
    // Esc 取消
    type_at(&mut engine, "wq", 4003);
    engine.process_key(&KeyEvent::key(vk::ESCAPE), 4003);
    // 失焦提交当前首选「你」→ 不学习
    type_at(&mut engine, "wq", 4004);
    let out = engine.process_event(&InputEvent::FocusLost, 4004);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "你");
    assert!(engine.take_effects().is_empty());
    assert_eq!(engine.user().len(), 0);
}

#[test]
fn auto_phrase_real_store_2_3_4_persist_and_dedup() {
    let tmp = TempDir::new("phrase");
    let mut cfg = cfg_cn();
    cfg.input.auto_phrase = true;
    let store = UserStore::open(tmp.path(), 5000).unwrap();
    let mut engine =
        Engine::new(cfg.clone(), WubiIndex::embedded(), None, store).with_state(cn_state(&cfg));

    // 你@5000 好@5010 → 你好 wqvb ni'hao
    type_at(&mut engine, "wq ", 5000);
    type_at(&mut engine, "vb ", 5010);
    let effects = engine.take_effects();
    assert_eq!(
        phrases(&effects),
        vec![(
            "你好".to_string(),
            "wqvb".to_string(),
            "ni'hao".to_string(),
            true
        )]
    );
    let e = engine.user().entry("你好", "wqvb").unwrap();
    assert_eq!(e.weight, 1);
    assert_eq!(e.flags, USER_FLAG_AUTO_PHRASE | USER_FLAG_AUTO_CODED);
    assert_eq!(e.updated_at, 5010);
    assert_eq!(e.pinyin_key, "ni'hao");

    // 重复：失焦重置后再次 你 好 → 已存在 active，written=false，不改变 updated_at/weight 等
    engine.process_event(&InputEvent::FocusLost, 5015);
    let rev_before = engine.user().revision();
    type_at(&mut engine, "wq ", 5020);
    type_at(&mut engine, "vb ", 5030);
    let effects = engine.take_effects();
    assert_eq!(
        phrases(&effects),
        vec![(
            "你好".to_string(),
            "wqvb".to_string(),
            "ni'hao".to_string(),
            false
        )]
    );
    let e = engine.user().entry("你好", "wqvb").unwrap();
    assert_eq!((e.weight, e.updated_at), (1, 5010));
    // 期间只写入了 你/好 的学习日志（2 条），重复造词不写日志
    assert_eq!(engine.user().revision(), rev_before + 2);

    // 3/4 字：续 中@5040 国@5050（当前串为 你 好 中 国 → 你好中、你好中国）
    type_at(&mut engine, "k ", 5040);
    type_at(&mut engine, "l ", 5050);
    let effects = engine.take_effects();
    assert_eq!(
        phrases(&effects),
        vec![
            (
                "你好中".to_string(),
                "wvkh".to_string(),
                "ni'hao'zhong".to_string(),
                true
            ),
            (
                "你好中国".to_string(),
                "wvkl".to_string(),
                "ni'hao'zhong'guo".to_string(),
                true
            ),
        ]
    );
    assert!(engine.user().entry("你好中", "wvkh").is_some());
    assert!(engine.user().entry("你好中国", "wvkl").is_some());

    // flush 重开：全部保留
    engine.user_mut().flush(5100).unwrap();
    let entries_before: Vec<_> = engine
        .user()
        .entries()
        .into_iter()
        .map(|e| (e.text, e.wubi_code, e.weight, e.flags))
        .collect();
    drop(engine);
    let store = UserStore::open(tmp.path(), 5200).unwrap();
    let entries_after: Vec<_> = store
        .entries()
        .into_iter()
        .map(|e| (e.text, e.wubi_code, e.weight, e.flags))
        .collect();
    assert_eq!(entries_before, entries_after);
    assert!(store.entry("你好", "wqvb").is_some());
    assert!(store.entry("你好中", "wvkh").is_some());
    assert!(store.entry("你好中国", "wvkl").is_some());
}

#[test]
fn auto_phrase_resets_interval_focus_punct_and_tombstone() {
    let tmp = TempDir::new("phrase_reset");
    let mut cfg = cfg_cn();
    cfg.input.auto_phrase = true;
    let store = UserStore::open(tmp.path(), 6000).unwrap();
    let mut engine =
        Engine::new(cfg.clone(), WubiIndex::embedded(), None, store).with_state(cn_state(&cfg));

    // 间隔 >30s：你@6000 好@6031 → 不造词
    type_at(&mut engine, "wq ", 6000);
    type_at(&mut engine, "vb ", 6031);
    assert!(phrases(&engine.take_effects()).is_empty());
    assert!(engine.user().entry("你好", "wqvb").is_none());

    // 中@6100 国@6110 → 中国
    type_at(&mut engine, "k ", 6100);
    type_at(&mut engine, "l ", 6110);
    let ph = phrases(&engine.take_effects());
    assert_eq!(
        ph,
        vec![(
            "中国".to_string(),
            "khlg".to_string(),
            "zhong'guo".to_string(),
            true
        )]
    );
    assert!(engine.user().entry("中国", "khlg").is_some());

    // 失焦重置：人@6200, FocusLost@6205, 民@6210 → 无 人民
    type_at(&mut engine, "w ", 6200);
    engine.process_event(&InputEvent::FocusLost, 6205);
    type_at(&mut engine, "n ", 6210);
    assert!(phrases(&engine.take_effects()).is_empty());
    assert!(engine.user().entry("人民", "wwna").is_none());

    // 标点重置：你@6300, 逗号@6305, 好@6310 → 无 你好
    type_at(&mut engine, "wq ", 6300);
    let out = engine.process_key(&KeyEvent::char(','), 6305);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "，");
    type_at(&mut engine, "vb ", 6310);
    assert!(phrases(&engine.take_effects()).is_empty());

    // 墓碑阻止复活：删除「中国」→ 再打 中 国 → written=false、仍为墓碑
    assert!(engine
        .user_mut()
        .delete_entry("中国", Some("khlg"), 6400)
        .unwrap());
    type_at(&mut engine, "k ", 6410);
    type_at(&mut engine, "l ", 6420);
    let ph = phrases(&engine.take_effects());
    assert_eq!(ph.len(), 1);
    assert_eq!(ph[0].0, "中国");
    assert!(!ph[0].3, "墓碑存在 → 不写入、不复活");
    assert!(engine.user().entry("中国", "khlg").is_none());
    assert!(engine.user().is_deleted("中国", "khlg"));

    // 关闭自动造词（默认 false）：输入 你 好 → 不产生造词效果
    let mut cfg_off = cfg_cn();
    cfg_off.input.auto_phrase = false;
    engine.set_config(cfg_off);
    type_at(&mut engine, "wq ", 7000);
    type_at(&mut engine, "vb ", 7010);
    assert!(phrases(&engine.take_effects()).is_empty());
    assert!(engine.user().entry("你好", "wqvb").is_none());
}
