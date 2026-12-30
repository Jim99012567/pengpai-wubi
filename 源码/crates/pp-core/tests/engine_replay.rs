//! T1.11 引擎回放快照：覆盖混输提交、用户词自动上屏/阻塞唯一四码、自动造词
//! （2–4 字、间隔/失焦/标点/词候选重置、重复/墓碑跳过、关闭开关）与标点自动上屏/配对。
//!
//! 快照文件 `tests/snapshots/engine_replay.txt`；行为变更时用
//! `PP_BLESS=1 cargo test -p pp-core --test engine_replay` 重新生成并审查 diff。

use std::cmp::Ordering;
use std::collections::BTreeMap;

use pp_core::{
    vk, AutoPhraseRequest, Config, Engine, EngineEffect, InputEvent, KeyEvent, LearnRequest,
    LexiconError, PinyinHit, PinyinLookup, State, UserLexicon, UserWubiHit, WordState, WubiIndex,
    PY_FLAG_WORD, PY_KIND_FULL, PY_KIND_INITIAL, PY_KIND_SINGLE,
};

// ---------------------------------------------------------------------------
// 测试用内存词库 / 拼音词典
// ---------------------------------------------------------------------------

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
struct MemLexicon {
    entries: BTreeMap<(String, String), (String, u32, u16, u64)>,
    tombstones: BTreeMap<(String, String), u64>,
}

impl MemLexicon {
    fn insert(&mut self, text: &str, code: &str, pinyin: &str, weight: u32, flags: u16, at: u64) {
        self.entries.insert(
            (text.to_string(), code.to_string()),
            (pinyin.to_string(), weight, flags, at),
        );
    }

    fn tombstone(&mut self, text: &str, code: &str, at: u64) {
        self.entries.remove(&(text.to_string(), code.to_string()));
        self.tombstones
            .insert((text.to_string(), code.to_string()), at);
    }
}

impl UserLexicon for MemLexicon {
    fn bonus(&self, text: &str, now: u64) -> u32 {
        self.entries
            .iter()
            .filter(|((t, _), _)| t == text)
            .map(|(_, (_, w, _, at))| pp_core::user_bonus(*w, *at, now))
            .max()
            .unwrap_or(0)
    }

    fn pinyin_hits(&self, _key: &str, _kind: u16, _exact: bool, _limit: usize) -> Vec<PinyinHit> {
        Vec::new()
    }

    fn wubi_hits(&self, input: &str, now: u64, limit: usize) -> Vec<UserWubiHit> {
        let mut out: Vec<UserWubiHit> = self
            .entries
            .iter()
            .filter(|((_, code), _)| code.starts_with(input))
            .take(limit)
            .map(|((text, code), (pinyin, weight, flags, at))| UserWubiHit {
                text: text.clone(),
                wubi_code: code.clone(),
                pinyin_key: pinyin.clone(),
                weight: *weight,
                flags: *flags,
                updated_at: *at,
                bonus: pp_core::user_bonus(*weight, *at, now),
                exact: code == input,
            })
            .collect();
        out.sort_by(|a, b| {
            b.bonus
                .cmp(&a.bonus)
                .then_with(|| b.exact.cmp(&a.exact))
                .then_with(|| cmp_utf16(&a.text, &b.text))
                .then_with(|| a.wubi_code.cmp(&b.wubi_code))
        });
        out
    }

    fn word_state(&self, text: &str, wubi_code: &str) -> WordState {
        let k = (text.to_string(), wubi_code.to_string());
        if self.entries.contains_key(&k) {
            WordState::Active
        } else if self.tombstones.contains_key(&k) {
            WordState::Tombstone
        } else {
            WordState::Absent
        }
    }

    fn learn(&mut self, req: &LearnRequest) -> Result<bool, LexiconError> {
        let key = (req.text.clone(), req.wubi_code.clone().unwrap_or_default());
        let prev = self.entries.get(&key).cloned();
        let (pinyin, weight, flags, at) = match prev {
            Some((p, w, f, _)) => (
                req.pinyin_key.clone().unwrap_or(p),
                w + 1,
                f | if req.from_pinyin { 4 } else { 1 },
                req.now,
            ),
            None => (
                req.pinyin_key.clone().unwrap_or_default(),
                1,
                if req.from_pinyin { 4 } else { 1 },
                req.now,
            ),
        };
        self.tombstones.remove(&key);
        self.entries.insert(key, (pinyin, weight, flags, at));
        Ok(true)
    }

    fn add_auto_phrase(&mut self, req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
        let key = (req.text.clone(), req.wubi_code.clone());
        if self.entries.contains_key(&key) || self.tombstones.contains_key(&key) {
            return Ok(false);
        }
        self.entries
            .insert(key, (req.pinyin_key.clone(), req.weight, 2, req.now));
        Ok(true)
    }
}

struct MockPinyin {
    rows: Vec<(u16, &'static str, &'static str, u32)>,
}

impl MockPinyin {
    fn new() -> Self {
        Self {
            rows: vec![
                (PY_KIND_FULL, "ni'hao", "你好", 20_728),
                (PY_KIND_FULL, "xi'an", "西安", 5_095),
                (PY_KIND_FULL, "xi'an", "西岸", 216),
                (PY_KIND_INITIAL, "nh", "你好", 20_728),
                (PY_KIND_INITIAL, "nh", "女孩", 11_831),
                (PY_KIND_INITIAL, "wq", "完全", 25_334),
                (PY_KIND_SINGLE, "ni", "你", 973_526),
                (PY_KIND_SINGLE, "xi", "西", 50_000),
            ],
        }
    }
}

impl PinyinLookup for MockPinyin {
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        let mut v: Vec<PinyinHit> = self
            .rows
            .iter()
            .filter(|(k, p, _, _)| *k == kind && *p == key)
            .map(|(k, p, t, w)| PinyinHit {
                text: t.to_string(),
                key: p.to_string(),
                kind: *k,
                flags: PY_FLAG_WORD,
                weight: *w,
            })
            .collect();
        v.sort_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then_with(|| cmp_utf16(&a.text, &b.text))
                .then_with(|| a.key.cmp(&b.key))
        });
        v.truncate(limit);
        v
    }

    fn prefix(&self, _prefix: &str, _kind: u16, _limit: usize) -> Vec<PinyinHit> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// 事件构造 / 场景
// ---------------------------------------------------------------------------

fn k(c: char) -> InputEvent {
    InputEvent::Key(KeyEvent::char(c))
}

fn space() -> InputEvent {
    InputEvent::Key(KeyEvent::key(vk::SPACE))
}

/// "ab cd " → 字母/空格事件（空格 = Space 键）。
fn keys(s: &str) -> Vec<InputEvent> {
    s.chars()
        .map(|c| if c == ' ' { space() } else { k(c) })
        .collect()
}

struct Scenario {
    name: &'static str,
    cfg_desc: &'static str,
    cfg: Config,
    preload: Vec<(&'static str, &'static str, &'static str, u32, u16)>,
    tombstones: Vec<(&'static str, &'static str)>,
    use_pinyin: bool,
    /// (事件, now)
    events: Vec<(InputEvent, u64)>,
}

fn sc(
    name: &'static str,
    cfg_desc: &'static str,
    cfg: Config,
    events: Vec<(InputEvent, u64)>,
) -> Scenario {
    Scenario {
        name,
        cfg_desc,
        cfg,
        preload: Vec::new(),
        tombstones: Vec::new(),
        use_pinyin: false,
        events,
    }
}

fn with_times(events: Vec<InputEvent>, start: u64) -> Vec<(InputEvent, u64)> {
    events.into_iter().map(|e| (e, start)).collect()
}

fn scenarios() -> Vec<Scenario> {
    let mut v = Vec::new();
    let def = Config::default;

    // 1) 混输：nihao → 拼音通道 你好 + 学习（from_pinyin，自动编码 wqvb）
    let mut s = sc(
        "mixed_nihao_commit",
        "default",
        def(),
        with_times(keys("nihao "), 1000),
    );
    s.use_pinyin = true;
    v.push(s);

    // 2) 混输：xi'an（' 作音节分隔入缓冲）→ 西安
    let mut s = sc(
        "mixed_apostrophe_xian",
        "default",
        def(),
        with_times(keys("xi'an "), 1100),
    );
    s.use_pinyin = true;
    v.push(s);

    // 3) 混输：wq 五笔优先（你）+ 100 条五笔后追加拼音（完全 …）
    let mut s = sc(
        "mixed_wubi_first_wq",
        "default",
        def(),
        with_times(vec![k('w'), k('q')], 1200),
    );
    s.use_pinyin = true;
    v.push(s);

    // 3b) 混输：nh 五笔候选（100 条截断）+ 拼音（你好/女孩）追加在后（total=102，首页为五笔）
    let mut s = sc(
        "mixed_nh_wubi_plus_pinyin",
        "default",
        def(),
        with_times(vec![k('n'), k('h')], 1250),
    );
    s.use_pinyin = true;
    v.push(s);

    // 4) 用户词 eigt（基础无此码）→ 第 4 码自动上屏；学习使权重 1→2
    let mut s = sc(
        "user_word_auto_commit",
        "default",
        def(),
        with_times(keys("eigt"), 1300),
    );
    s.preload.push(("鹏派五笔", "eigt", "peng'pai'wu'bi", 1, 1));
    v.push(s);

    // 5) 用户词同码阻塞基础唯一四码：wqin（您）+ 用户「测试」→ 不自动上屏，空格提交您
    let mut s = sc(
        "user_word_blocks_unique4",
        "default",
        def(),
        with_times(keys("wqin "), 1400),
    );
    s.preload.push(("测试", "wqin", "ce'shi", 1, 1));
    v.push(s);

    // 6) 自动造词 2/3/4 字 + 满 4 后开启新串（人民）
    let mut c = def();
    c.input.auto_phrase = true;
    let mut ev = Vec::new();
    for (t, s) in [
        (2000, "wq "),
        (2000, "vb "),
        (2010, "k "),
        (2020, "l "),
        (2030, "w "),
        (2040, "n "),
    ] {
        for e in keys(s) {
            ev.push((e, t));
        }
    }
    v.push(sc(
        "auto_phrase_2_3_4_and_restart",
        "auto_phrase=true",
        c.clone(),
        ev,
    ));

    // 7) 自动造词间隔：你@2100 好@2131（>30s 重置）→ 中@2200 国@2210 → 中国
    let mut ev = Vec::new();
    for e in keys("wq ") {
        ev.push((e, 2100));
    }
    for e in keys("vb ") {
        ev.push((e, 2131));
    }
    for e in keys("k ") {
        ev.push((e, 2200));
    }
    for e in keys("l ") {
        ev.push((e, 2210));
    }
    v.push(sc(
        "auto_phrase_interval_reset",
        "auto_phrase=true",
        c.clone(),
        ev,
    ));

    // 8) 自动造词失焦重置：你@3000, FocusLost@3005, 好@3010 → 无造词
    let mut ev = Vec::new();
    for e in keys("wq ") {
        ev.push((e, 3000));
    }
    ev.push((InputEvent::FocusLost, 3005));
    for e in keys("vb ") {
        ev.push((e, 3010));
    }
    v.push(sc(
        "auto_phrase_focus_reset",
        "auto_phrase=true",
        c.clone(),
        ev,
    ));

    // 9) 标点/词候选重置：你@4000 ,@4005 好@4010 nihao@4020 中@4030 国@4040 → 仅 中国
    let mut ev = Vec::new();
    for e in keys("wq ") {
        ev.push((e, 4000));
    }
    ev.push((k(','), 4005));
    for e in keys("vb ") {
        ev.push((e, 4010));
    }
    for e in keys("nihao ") {
        ev.push((e, 4020));
    }
    for e in keys("k ") {
        ev.push((e, 4030));
    }
    for e in keys("l ") {
        ev.push((e, 4040));
    }
    let mut s = sc(
        "auto_phrase_punct_and_word_reset",
        "auto_phrase=true",
        c.clone(),
        ev,
    );
    s.use_pinyin = true;
    v.push(s);

    // 10) 重复 active / 墓碑跳过：你好已存在，中国已删除 → 两个造词均 written=false
    let mut ev = Vec::new();
    for e in keys("wq ") {
        ev.push((e, 5000));
    }
    for e in keys("vb ") {
        ev.push((e, 5010));
    }
    ev.push((InputEvent::FocusLost, 5050));
    for e in keys("k ") {
        ev.push((e, 5100));
    }
    for e in keys("l ") {
        ev.push((e, 5110));
    }
    let mut s = sc(
        "auto_phrase_duplicate_and_tombstone",
        "auto_phrase=true",
        c.clone(),
        ev,
    );
    s.preload.push(("你好", "wqvb", "ni'hao", 1, 2));
    s.tombstones.push(("中国", "khlg"));
    v.push(s);

    // 11) 关闭自动造词：默认配置输入 你好 → 无 AutoPhrase 效果（仅学习）
    v.push(sc(
        "auto_phrase_disabled",
        "default (auto_phrase=false)",
        def(),
        with_times(keys("wq vb "), 6000),
    ));

    // 12) 标点自动上屏/配对 + 二三候选键
    let mut ev = keys("wq,");
    ev.extend(keys("a("));
    ev.extend(keys("wq;"));
    ev.extend(keys("wq'"));
    v.push(sc(
        "punctuation_auto_commit_pair_candidates",
        "default",
        def(),
        with_times(ev, 7000),
    ));

    v
}

// ---------------------------------------------------------------------------
// 格式化 / 渲染
// ---------------------------------------------------------------------------

fn fmt_event(ev: &InputEvent) -> String {
    match ev {
        InputEvent::Key(ke) => {
            let mut s = String::from("key ");
            if ke.mods.ctrl {
                s.push_str("Ctrl+");
            }
            if ke.mods.shift {
                s.push_str("Shift+");
            }
            match ke.ch {
                Some(ch) => s.push_str(&format!("{ch:?}")),
                None => s.push_str(match ke.vk {
                    vk::SPACE => "space",
                    vk::RETURN => "enter",
                    vk::ESCAPE => "esc",
                    vk::BACK => "back",
                    vk::TAB => "tab",
                    _ => "vk?",
                }),
            }
            s
        }
        InputEvent::ModifierTap(m) => format!("tap {m:?}"),
        InputEvent::FocusLost => "focus_lost".to_string(),
        InputEvent::ToggleChinese => "toggle_chinese".to_string(),
        InputEvent::TogglePunct => "toggle_punct".to_string(),
        InputEvent::ToggleFullWidth => "toggle_full_width".to_string(),
        InputEvent::ToggleTraditional => "toggle_traditional".to_string(),
    }
}

fn fmt_state(st: &State, ap_run: &str) -> String {
    format!(
        "st buf={:?} page={} cn={} cp={} fw={} tr={} ld={} ap={:?}",
        st.buffer,
        st.page,
        st.chinese as u8,
        st.chinese_punct as u8,
        st.full_width as u8,
        st.traditional as u8,
        st.last_digit as u8,
        ap_run
    )
}

fn fmt_out(out: &pp_core::EngineOutput) -> String {
    let commit = match &out.commit {
        Some(c) => format!("{:?}(raw={:?},back={})", c.text, c.raw, c.caret_back),
        None => "-".to_string(),
    };
    let comp = match &out.composition {
        Some(c) => format!("{:?}", c.text),
        None => "-".to_string(),
    };
    let srcs: Vec<String> = out
        .candidates
        .items
        .iter()
        .map(|c| format!("{}:{}({})", c.text, c.source.label(), c.weight))
        .collect();
    format!(
        "out consumed={} beep={} commit={commit} comp={comp} cands=[{}] page={} size={} total={} prev={} next={}",
        out.consumed,
        out.beep,
        srcs.join(" "),
        out.candidates.page,
        out.candidates.page_size,
        out.candidates.total,
        out.candidates.has_prev,
        out.candidates.has_next,
    )
}

fn fmt_effect(ef: &EngineEffect) -> String {
    match ef {
        EngineEffect::Learned(r) => format!(
            "learned text={:?} code={:?} pinyin={:?} from_pinyin={} now={}",
            r.text, r.wubi_code, r.pinyin_key, r.from_pinyin as u8, r.now
        ),
        EngineEffect::AutoPhrase { request, written } => format!(
            "auto_phrase text={:?} code={:?} pinyin={:?} weight={} now={} written={}",
            request.text,
            request.wubi_code,
            request.pinyin_key,
            request.weight,
            request.now,
            *written as u8
        ),
    }
}

fn render_all() -> String {
    let mut out = String::new();
    out.push_str("# T1.11 引擎回放快照（自动生成；勿手改——用 PP_BLESS=1 重新生成并审查 diff）\n");
    out.push_str(
        "# 格式：每步 3+N 行 = 事件(t) / 新状态 / 输出 / 本步效果；每场景末尾打印内存词库\n",
    );
    for s in scenarios() {
        out.push_str(&format!(
            "\n# scenario {} | config: {} | events={}\n",
            s.name,
            s.cfg_desc,
            s.events.len()
        ));
        let mut lex = MemLexicon::default();
        for (t, code, pinyin, weight, flags) in &s.preload {
            lex.insert(t, code, pinyin, *weight, *flags, 0);
        }
        for (t, code) in &s.tombstones {
            lex.tombstone(t, code, 0);
        }
        let pinyin = MockPinyin::new();
        let mut engine = Engine::new(
            s.cfg.clone(),
            WubiIndex::embedded(),
            if s.use_pinyin { Some(&pinyin) } else { None },
            lex,
        );
        let st0 = State::new(&s.cfg).with_chinese(true);
        out.push_str(&format!("  init {}\n", fmt_state(&st0, "")));
        engine = engine.with_state(st0);
        for (i, (ev, now)) in s.events.iter().enumerate() {
            let o = engine.process_event(ev, *now);
            out.push_str(&format!("{i:>2} t={now} {}\n", fmt_event(ev)));
            out.push_str(&format!(
                "   {}\n",
                fmt_state(engine.state(), &engine.auto_phrase_tracker().current())
            ));
            out.push_str(&format!("   {}\n", fmt_out(&o)));
            let effects = engine.take_effects();
            if effects.is_empty() {
                out.push_str("   effect -\n");
            } else {
                for ef in &effects {
                    out.push_str(&format!("   effect {}\n", fmt_effect(ef)));
                }
            }
        }
        let entries = engine.user().entries.clone();
        let tombs = engine.user().tombstones.clone();
        out.push_str("  lexicon entries:\n");
        if entries.is_empty() {
            out.push_str("    (none)\n");
        }
        for ((text, code), (pinyin, weight, flags, at)) in entries {
            out.push_str(&format!(
                "    {text:?} code={code:?} pinyin={pinyin:?} weight={weight} flags={flags} at={at}\n"
            ));
        }
        out.push_str("  lexicon tombstones:\n");
        if tombs.is_empty() {
            out.push_str("    (none)\n");
        }
        for ((text, code), at) in tombs {
            out.push_str(&format!("    {text:?} code={code:?} at={at}\n"));
        }
    }
    out
}

#[test]
fn engine_replay_matches_golden() {
    let got = render_all();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots");
    let path = dir.join("engine_replay.txt");
    if std::env::var_os("PP_BLESS").is_some() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, &got).unwrap();
        return;
    }
    let want = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => panic!(
            "缺少快照 {}: {e}；先运行 PP_BLESS=1 cargo test -p pp-core --test engine_replay 生成",
            path.display()
        ),
    };
    if got != want {
        let gl: Vec<&str> = got.lines().collect();
        let wl: Vec<&str> = want.lines().collect();
        let n = gl.len().max(wl.len());
        let mut first = None;
        for i in 0..n {
            if gl.get(i).copied() != wl.get(i).copied() {
                first = Some(i);
                break;
            }
        }
        let i = first.unwrap_or(0);
        let lo = i.saturating_sub(3);
        let hi = (i + 3).min(n);
        let mut ctx = String::new();
        for j in lo..hi {
            ctx.push_str(&format!(
                "L{} got : {}\n",
                j + 1,
                gl.get(j).unwrap_or(&"<EOF>")
            ));
            ctx.push_str(&format!(
                "L{} want: {}\n",
                j + 1,
                wl.get(j).unwrap_or(&"<EOF>")
            ));
        }
        panic!(
            "快照不一致（总行数 got {} / want {}，首个差异 L{}）：\n{}\n如行为变更属预期，运行 PP_BLESS=1 重新生成并审查 diff。",
            gl.len(),
            wl.len(),
            i + 1,
            ctx
        );
    }
}

#[test]
fn engine_replay_has_all_scenarios() {
    let text = render_all();
    let list = scenarios();
    for s in &list {
        assert!(
            text.contains(&format!("# scenario {} |", s.name)),
            "missing scenario {}",
            s.name
        );
    }
    assert_eq!(list.len(), 13);
}
