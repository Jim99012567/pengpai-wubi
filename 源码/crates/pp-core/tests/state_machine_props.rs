//! T1.5 不变量 / 属性测试与真实数据扫描。
//!
//! 1. 随机回放：8 组配置 × 多个确定性随机种子 × 长序列，逐步断言结构性不变量
//!    （组合长度受控 / 不丢字 / 不重复上屏 / 未消费不改缓冲 / 输出与状态一致）。
//! 2. 真实数据扫描：全部 1–2 位码、抽样 3–4 位码、唯一四码（自动上屏）、翻页+数字选，
//!    逐步对照 `WubiIndex::query` 的候选页与提交文本。

use pp_core::config::{Config, EnterAction, InitialMode, ToggleModeKey};
use pp_core::types::{vk, EngineOutput, KeyEvent, Modifiers};
use pp_core::{
    step, step_with, CandidateBoost, InputEvent, ModifierKey, NoBoost, QueryOptions, State,
    Wubi86Tables, WubiIndex,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u32) -> u32 {
        (self.next() % n as u64) as u32
    }
}

const PUNCT: [char; 32] = [
    ',', '.', ';', ':', '\'', '"', '?', '!', '(', ')', '[', ']', '{', '}', '<', '>', '\\', '/',
    '`', '_', '-', '=', '+', '@', '#', '$', '%', '^', '&', '*', '|', '~',
];

fn rand_event(rng: &mut Rng) -> InputEvent {
    match rng.below(26) {
        0..=10 => {
            let c = (b'a' + rng.below(26) as u8) as char;
            InputEvent::Key(KeyEvent::char(c))
        }
        11..=13 => InputEvent::Key(KeyEvent::char((b'0' + rng.below(10) as u8) as char)),
        14 => InputEvent::Key(KeyEvent::key(vk::SPACE)),
        15 => InputEvent::Key(KeyEvent::key(vk::RETURN)),
        16 => InputEvent::Key(KeyEvent::key(vk::ESCAPE)),
        17 => InputEvent::Key(KeyEvent::key(vk::BACK)),
        18 => InputEvent::Key(KeyEvent::key(vk::TAB)),
        19 => InputEvent::Key(KeyEvent::key(if rng.below(2) == 0 {
            vk::PRIOR
        } else {
            vk::NEXT
        })),
        20..=22 => {
            let ch = PUNCT[rng.below(PUNCT.len() as u32) as usize];
            // 偶尔发「无 ch 只有 vk」（OEM 键路径）
            if rng.below(4) == 0 {
                let vk_code = match ch {
                    ',' => vk::OEM_COMMA,
                    '.' => vk::OEM_PERIOD,
                    '-' => vk::OEM_MINUS,
                    '=' => vk::OEM_PLUS,
                    ';' => vk::OEM_1,
                    '\'' => vk::OEM_7,
                    '[' => vk::OEM_4,
                    ']' => vk::OEM_6,
                    '\\' => vk::OEM_5,
                    '/' => vk::OEM_2,
                    '`' => vk::OEM_3,
                    _ => 0,
                };
                if vk_code != 0 {
                    return InputEvent::Key(KeyEvent::key(vk_code));
                }
            }
            InputEvent::Key(KeyEvent::char(ch))
        }
        23 => InputEvent::ModifierTap(match rng.below(4) {
            0 => ModifierKey::CtrlLeft,
            1 => ModifierKey::CtrlRight,
            2 => ModifierKey::ShiftLeft,
            _ => ModifierKey::ShiftRight,
        }),
        24 => match rng.below(3) {
            0 => InputEvent::FocusLost,
            1 => InputEvent::ToggleChinese,
            _ => InputEvent::TogglePunct,
        },
        _ => match rng.below(3) {
            0 => InputEvent::ToggleFullWidth,
            1 => InputEvent::Key(KeyEvent::char('.').with_mods(Modifiers::CTRL)), // Ctrl+.
            _ => InputEvent::Key(KeyEvent::key(vk::LEFT)),
        },
    }
}

fn cfg_variant(i: usize) -> Config {
    let mut c = Config::default();
    match i {
        0 => {}
        1 => c.input.initial_mode = InitialMode::Chinese,
        2 => {
            c.input.initial_mode = InitialMode::Chinese;
            c.input.auto_commit_unique4 = false;
            c.input.fifth_commits_first = true;
        }
        3 => {
            c.input.initial_mode = InitialMode::Chinese;
            c.input.z_wildcard = false;
            c.input.cancel_on_empty = true;
            c.input.beep_on_invalid = false;
        }
        4 => {
            c.input.initial_mode = InitialMode::Chinese;
            c.input.enter_action = EnterAction::CommitRaw;
            c.input.punct_auto_commit = false;
            c.input.punct_auto_pair = false;
            c.input.digit_period_as_dot = false;
            c.input.chinese_punct = false;
        }
        5 => {
            c.input.initial_mode = InitialMode::Chinese;
            c.input.full_width = true;
            c.input.toggle_mode_key = ToggleModeKey::ShiftSingle;
            c.candidate.count = 3;
            c.keys.page_prev = ",".into();
            c.keys.page_next = ".".into();
        }
        6 => {
            c.input.toggle_mode_key = ToggleModeKey::ShiftLeft;
            c.candidate.count = 9;
            c.keys.toggle_punct = "Ctrl+/".into();
        }
        7 => {
            c.input.initial_mode = InitialMode::Chinese;
            c.input.enter_action = EnterAction::CommitRaw;
            c.input.fifth_commits_first = true;
            c.input.auto_commit_unique4 = false;
            c.input.toggle_mode_key = ToggleModeKey::Off;
            c.candidate.count = 5;
        }
        _ => unreachable!(),
    }
    c
}

const VARIANTS: usize = 8;

/// 事件的有效字符（与状态机内部归一化一致：`ch` 优先；无 `ch` 时由 vk + Shift 推 US 布局字符）。
fn ev_is_char(ev: &InputEvent) -> Option<char> {
    let InputEvent::Key(k) = ev else {
        return None;
    };
    if k.mods.ctrl || k.mods.alt || k.mods.win {
        return None;
    }
    if let Some(ch) = k.ch {
        return Some(if ch.is_ascii_alphabetic() {
            ch.to_ascii_lowercase()
        } else {
            ch
        });
    }
    let v = k.vk;
    if (vk::KEY_A..=vk::KEY_A + 25).contains(&v) {
        return Some((b'a' + (v - vk::KEY_A) as u8) as char);
    }
    if (vk::DIGIT0..=vk::DIGIT0 + 9).contains(&v) {
        return Some((b'0' + (v - vk::DIGIT0) as u8) as char);
    }
    let pair = match v {
        vk::OEM_COMMA => (',', '<'),
        vk::OEM_PERIOD => ('.', '>'),
        vk::OEM_MINUS => ('-', '_'),
        vk::OEM_PLUS => ('=', '+'),
        vk::OEM_1 => (';', ':'),
        vk::OEM_7 => ('\'', '"'),
        vk::OEM_4 => ('[', '{'),
        vk::OEM_6 => (']', '}'),
        vk::OEM_5 => ('\\', '|'),
        vk::OEM_2 => ('/', '?'),
        vk::OEM_3 => ('`', '~'),
        _ => return None,
    };
    Some(if k.mods.shift { pair.1 } else { pair.0 })
}

fn ev_vk(ev: &InputEvent) -> Option<u32> {
    match ev {
        InputEvent::Key(k) if k.ch.is_none() && !k.mods.ctrl && !k.mods.alt && !k.mods.win => {
            Some(k.vk)
        }
        _ => None,
    }
}

/// 配置里翻页键是否匹配这个字符/键（与状态机内部规则一致的窄判定，仅用于不变量断言）。
fn page_shadow(cfg: &Config, ev: &InputEvent) -> Option<i32> {
    let spec_matches = |spec: &str, ch: Option<char>, vk_code: Option<u32>| -> bool {
        let s = spec.trim().to_ascii_lowercase();
        match s.as_str() {
            "pgup" | "pageup" => vk_code == Some(vk::PRIOR),
            "pgdn" | "pagedown" => vk_code == Some(vk::NEXT),
            "tab" => vk_code == Some(vk::TAB),
            _ => match (s.chars().next(), s.chars().nth(1)) {
                (Some(sc), None) => ch == Some(sc),
                _ => false,
            },
        }
    };
    let ch = ev_is_char(ev);
    let vk_code = ev_vk(ev);
    if spec_matches(&cfg.keys.page_prev, ch, vk_code) || vk_code == Some(vk::PRIOR) {
        return Some(-1);
    }
    if spec_matches(&cfg.keys.page_next, ch, vk_code) || vk_code == Some(vk::NEXT) {
        return Some(1);
    }
    None
}

fn toggle_tap_matches(cfg: &Config, m: ModifierKey) -> bool {
    match cfg.input.toggle_mode_key {
        ToggleModeKey::CtrlLeft => m == ModifierKey::CtrlLeft,
        ToggleModeKey::ShiftSingle => matches!(m, ModifierKey::ShiftLeft | ModifierKey::ShiftRight),
        ToggleModeKey::ShiftLeft => m == ModifierKey::ShiftLeft,
        ToggleModeKey::Off => false,
    }
}

/// 断言「上屏之后」的结构性不变量（与行为细节解耦）。
fn check_invariants(
    before: &State,
    ev: &InputEvent,
    after: &State,
    out: &EngineOutput,
    cfg: &Config,
) {
    let size = cfg.candidate.count as usize;
    let ctx = format!("ev={ev:?} before={before:?} after={after:?} out={out:?}");

    // 1) 组合长度受控 & 只有小写字母
    assert!(after.buffer.len() <= 4, "buffer 超长: {ctx}");
    assert!(
        after.buffer.bytes().all(|b| b.is_ascii_lowercase()),
        "buffer 含非 a-z: {ctx}"
    );

    // 2) 输出与状态一致
    if after.buffer.is_empty() {
        assert!(out.composition.is_none(), "空闲却有组合: {ctx}");
        assert!(out.candidates.items.is_empty(), "空闲却有候选: {ctx}");
        assert_eq!(out.candidates.page_size, size, "{ctx}");
    } else {
        let comp = out.composition.as_ref().expect("组合中却没有组合串");
        assert_eq!(comp.text, after.buffer, "{ctx}");
        assert_eq!(comp.caret, after.buffer.chars().count(), "{ctx}");
        assert_eq!(out.candidates.page_size, size, "{ctx}");
        assert!(out.candidates.items.len() <= size, "候选超页: {ctx}");
    }

    // 3) 未消费：缓冲不变、不上屏（除空闲数字记 last_digit 等状态标记）
    if !out.consumed {
        assert_eq!(after.buffer, before.buffer, "未消费却改了缓冲: {ctx}");
        assert!(out.commit.is_none(), "未消费却上屏: {ctx}");
    }

    // 4) 上屏内容与收尾
    if let Some(cm) = &out.commit {
        assert!(!cm.text.is_empty(), "空上屏: {ctx}");
        // 上屏后缓冲必清空；唯一例外：fifth_commits_first 留下 1 个新字母
        assert!(
            after.buffer.len() <= 1,
            "上屏后缓冲应清空（或仅留第五码新字母）: {ctx}"
        );
        // raw 非空时必为触发前的原缓冲（例外：第 4 码自动上屏，raw 含本次刚输入的字母）
        if !cm.raw.is_empty() {
            let is_letter = matches!(ev_is_char(ev), Some(c) if c.is_ascii_alphabetic());
            let raw_ok = cm.raw.as_ref() == before.buffer.as_str()
                || (is_letter
                    && cm.raw.len() == before.buffer.len() + 1
                    && cm.raw.starts_with(before.buffer.as_str()));
            assert!(raw_ok, "commit.raw: {ctx}");
        }
        // 上屏 2 个以上字符时 caret_back 只能是 0/1（自动配对）
        assert!(cm.caret_back <= 1, "caret_back 越界: {ctx}");
        if cm.caret_back == 1 {
            // 只可能来自标点自动配对（成对输出）
            assert!(
                cm.text.chars().count() >= 2,
                "caret_back=1 须有成对文本: {ctx}"
            );
        }
        // 第五码路径：buffer 里剩下的 1 个字母必须是本次事件的字母
        if after.buffer.len() == 1 {
            assert_eq!(before.buffer.len(), 4, "仅第五码可留新字母: {ctx}");
            assert_eq!(ev_is_char(ev), after.buffer.chars().next(), "{ctx}");
        }
    } else if after.buffer.len() == 1 && before.buffer.len() == 4 {
        panic!("4 码→1 码必有上屏: {ctx}");
    }

    // 5) 不丢字 —— 组合中的「终结型」事件必产出非空上屏
    if !before.buffer.is_empty() {
        // 5.1 空格 / Tab / 失焦
        if matches!(ev_vk(ev), Some(vk::SPACE) | Some(vk::TAB)) && page_shadow(cfg, ev).is_none() {
            let cm = out
                .commit
                .as_ref()
                .unwrap_or_else(|| panic!("组合中空格/Tab 未上屏（丢字）: {ctx}"));
            assert!(!cm.text.is_empty(), "{ctx}");
        }
        if matches!(ev, InputEvent::FocusLost) {
            assert!(out.commit.is_some(), "失焦未提交（丢字）: {ctx}");
        }
        // 5.2 中→英切换：ModifierTap 命中 / ToggleChinese
        let toggles = match ev {
            InputEvent::ModifierTap(m) => toggle_tap_matches(cfg, *m),
            InputEvent::ToggleChinese => true,
            _ => false,
        };
        if toggles && before.chinese {
            let cm = out
                .commit
                .as_ref()
                .unwrap_or_else(|| panic!("中→英切换未提交（丢字）: {ctx}"));
            assert!(!cm.text.is_empty(), "{ctx}");
            assert!(!after.chinese, "{ctx}");
        }
        // 5.3 标点键（未被翻页键/二三候选键占用时必上屏）
        if let Some(ch) = ev_is_char(ev) {
            if ch.is_ascii_punctuation()
                && page_shadow(cfg, ev).is_none()
                && ch != ';'
                && ch != '\''
            {
                assert!(
                    out.commit.as_ref().is_some_and(|c| !c.text.is_empty()),
                    "组合中普通标点未上屏: {ctx}"
                );
            }
        }
        // 5.4 回车：cancel 不上屏 / commit_raw 上屏原码
        if ev_vk(ev) == Some(vk::RETURN) {
            match cfg.input.enter_action {
                EnterAction::Cancel => assert!(out.commit.is_none(), "{ctx}"),
                EnterAction::CommitRaw => {
                    assert_eq!(
                        out.commit.as_ref().map(|c| c.text.as_ref()),
                        Some(before.buffer.as_str()),
                        "{ctx}"
                    );
                }
            }
        }
        if ev_vk(ev) == Some(vk::ESCAPE) {
            assert!(out.commit.is_none(), "Esc 不应上屏: {ctx}");
        }
    }

    // 6) 不重复上屏 —— 空闲态仅标点/全角直接字符（T3.5）可上屏
    if before.buffer.is_empty() && out.commit.is_some() {
        let mut allowed = false;
        if let Some(ch) = ev_is_char(ev) {
            if ch.is_ascii_punctuation() {
                allowed = true; // 空闲中文标点 / 全角标点
            }
            if before.full_width
                && ((!before.chinese && ch.is_ascii_alphabetic()) || ch.is_ascii_digit())
            {
                allowed = true; // T3.5 全角直接字符：英文 a→ａ；中/英数字 1→１
            }
        }
        if matches!(ev_vk(ev), Some(vk::SPACE)) && before.full_width {
            allowed = true; // 全角空格 U+3000（中/英）
        }
        if ev_vk(ev).is_some_and(|v| (vk::DIGIT0..=vk::DIGIT0 + 9).contains(&v))
            && before.full_width
        {
            allowed = true; // 全角数字（ch 可能为 None 的合成 vk 事件）
        }
        assert!(
            allowed,
            "空闲态非标点/全角直接字符不应上屏（疑似重复上屏）: {ctx}"
        );
    }
    // 6.1 上屏后缓冲已清空时，同一「终结键」再次到来不得再次上屏
    if before.buffer.is_empty() && !before.last_digit {
        assert!(
            !matches!(ev_vk(ev), Some(vk::ESCAPE) | Some(vk::TAB) | Some(vk::BACK))
                || out.commit.is_none(),
            "{ctx}"
        );
    }
}

#[test]
fn random_replay_invariants() {
    let idx = WubiIndex::embedded();
    let mut total_steps = 0usize;
    let mut total_commits = 0usize;
    for vi in 0..VARIANTS {
        let cfg = cfg_variant(vi);
        for seed in 1u64..=24 {
            let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (vi as u64 + 1));
            let mut st = State::new(&cfg);
            for _ in 0..160 {
                let ev = rand_event(&mut rng);
                let (nst, out) = step(&st, &ev, &cfg);
                check_invariants(&st, &ev, &nst, &out, &cfg);
                if out.commit.is_some() {
                    total_commits += 1;
                }
                total_steps += 1;
                st = nst;
            }
        }
    }
    assert_eq!(total_steps, VARIANTS * 24 * 160);
    assert!(total_commits > 500, "随机回放上屏次数过少: {total_commits}");
    let _ = idx;
}

#[test]
fn step_with_custom_boost_does_not_break_invariants() {
    // 用 BonusTable 给「工」超大加成：候选顺序改变但状态机行为仍满足不变量
    let mut boost = pp_core::BonusTable::new();
    boost.insert("工", 4_000_000_000);
    let cfg = cfg_variant(1); // 中文初始
    let idx = WubiIndex::embedded();
    let st = State::new(&cfg);
    let (s1, o1) = step_with(
        &st,
        &InputEvent::Key(KeyEvent::char('a')),
        &cfg,
        idx,
        &boost as &dyn CandidateBoost,
    );
    assert_eq!(s1.buffer, "a");
    assert_eq!(o1.candidates.items[0].text.as_ref(), "工");
    let (s2, o2) = step_with(
        &s1,
        &InputEvent::Key(KeyEvent::key(vk::SPACE)),
        &cfg,
        idx,
        &boost,
    );
    assert_eq!(o2.commit.as_ref().unwrap().text.as_ref(), "工");
    assert_eq!(s2.buffer, "");
    // 空加成与 NoBoost 完全一致
    let (s3, o3) = step_with(
        &st,
        &InputEvent::Key(KeyEvent::char('w')),
        &cfg,
        idx,
        &boost,
    );
    let (s4, o4) = step_with(
        &st,
        &InputEvent::Key(KeyEvent::char('w')),
        &cfg,
        idx,
        &NoBoost,
    );
    assert_eq!(s3, s4);
    assert_eq!(o3, o4);
}

// ---------------------------------------------------------------------------
// 真实数据扫描
// ---------------------------------------------------------------------------

fn page_texts(o: &EngineOutput) -> Vec<&str> {
    o.candidates.items.iter().map(|c| c.text.as_ref()).collect()
}

fn q_page_texts(
    idx: &WubiIndex,
    code: &str,
    opts: QueryOptions,
    page: usize,
    size: usize,
) -> Vec<String> {
    idx.query(code, opts)
        .page(page, size)
        .items
        .into_iter()
        .map(|c| c.text.to_string())
        .collect()
}

/// 逐键输入 `code`（a–y），校验每个前缀的候选页与查询一致；再按空格提交并核对。
fn sweep_code(idx: &WubiIndex, cfg: &Config, code: &str) {
    let opts = QueryOptions::from_config(cfg);
    let size = cfg.candidate.count as usize;
    let mut st = State::new(cfg).with_chinese(true);
    let mut last_out: Option<EngineOutput> = None;
    for (i, ch) in code.chars().enumerate() {
        let ev = InputEvent::Key(KeyEvent::char(ch));
        let (nst, out) = step(&st, &ev, cfg);
        let done = out.commit.is_some();
        if done {
            assert_eq!(i + 1, 4, "code={code}: 仅第 4 码可能自动上屏");
            last_out = Some(out);
            st = nst;
            break;
        }
        st = nst;
        let prefix: String = code.chars().take(i + 1).collect();
        assert_eq!(st.buffer, prefix, "code={code}");
        let q = idx.query(&prefix, opts);
        if q.candidates.is_empty() {
            // 空码（或 Z 溢流，但 code 全 a–y）：缓冲保留、无候选、蜂鸣
            assert!(out.beep, "code={code} prefix={prefix} 空码应蜂鸣");
            assert!(out.candidates.items.is_empty());
        } else {
            assert_eq!(
                page_texts(&out),
                q.page(0, size)
                    .items
                    .iter()
                    .map(|c| c.text.as_ref())
                    .collect::<Vec<_>>(),
                "code={code} prefix={prefix} 候选页不一致"
            );
            assert_eq!(out.candidates.total, q.candidates.len());
        }
        last_out = Some(out);
    }
    let _ = last_out;
    // 若第 4 码未自动上屏（或 code 不足 4 位）：空格提交当前页首选（无候选则原码）
    if !st.buffer.is_empty() {
        let (nst, out) = step(&st, &InputEvent::Key(KeyEvent::key(vk::SPACE)), cfg);
        let q = idx.query(&st.buffer, opts);
        let expect = q
            .candidates
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_else(|| st.buffer.clone());
        let cm = out
            .commit
            .as_ref()
            .unwrap_or_else(|| panic!("code={code} 空格未上屏"));
        assert_eq!(cm.text.as_ref(), expect.as_str(), "code={code}");
        assert_eq!(cm.raw.as_ref(), st.buffer.as_str(), "code={code}");
        assert_eq!(nst.buffer, "", "code={code}");
        assert!(out.composition.is_none() && out.candidates.items.is_empty());
    }
}

#[test]
fn all_one_and_two_letter_codes_space_commit() {
    let cfg = Config::default();
    let idx = WubiIndex::embedded();
    let mut n = 0usize;
    for a in b'a'..=b'y' {
        sweep_code(idx, &cfg, &format!("{}", a as char));
        n += 1;
        for b in b'a'..=b'y' {
            sweep_code(idx, &cfg, &format!("{}{}", a as char, b as char));
            n += 1;
        }
    }
    assert_eq!(n, 25 + 625);
}

#[test]
fn sampled_three_letter_codes_space_commit() {
    let cfg = Config::default();
    let idx = WubiIndex::embedded();
    let mut n = 0usize;
    // 首字母 a..=e 的全部 3 位码（5 × 625）
    for a in b'a'..=b'e' {
        for b in b'a'..=b'y' {
            for c in b'a'..=b'y' {
                sweep_code(
                    idx,
                    &cfg,
                    &format!("{}{}{}", a as char, b as char, c as char),
                );
                n += 1;
            }
        }
    }
    assert_eq!(n, 5 * 625);
}

#[test]
fn sampled_four_letter_codes_auto_commit_or_space() {
    let cfg = Config::default();
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::from_config(&cfg);
    let mut rng = Rng::new(0x4c4f_5654_3230_3236);
    let mut auto_commits = 0usize;
    let mut composed = 0usize;
    for _ in 0..800 {
        let code: String = (0..4)
            .map(|_| (b'a' + rng.below(25) as u8) as char)
            .collect();
        let q = idx.query(&code, opts);
        let mut st = State::new(&cfg).with_chinese(true);
        let mut committed: Option<EngineOutput> = None;
        for (i, ch) in code.chars().enumerate() {
            let (nst, out) = step(&st, &InputEvent::Key(KeyEvent::char(ch)), &cfg);
            if let Some(cm) = &out.commit {
                assert_eq!(i + 1, 4, "code={code}");
                assert_eq!(nst.buffer, "");
                assert_eq!(cm.raw.as_ref(), code.as_str());
                // 只有「唯一确定码」才会自动上屏
                assert_eq!(q.available, 1, "code={code} available={}", q.available);
                assert_eq!(cm.text.as_ref(), q.candidates[0].text.as_ref());
                committed = Some(out);
            }
            st = nst;
        }
        if committed.is_some() {
            auto_commits += 1;
            continue;
        }
        composed += 1;
        assert_eq!(st.buffer, code, "code={code}");
        if q.available == 1 {
            panic!("code={code} 唯一候选却未自动上屏");
        }
        // 空格提交：有候选取首选，无候选取原码
        let (nst, out) = step(&st, &InputEvent::Key(KeyEvent::key(vk::SPACE)), &cfg);
        let expect = q
            .candidates
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_else(|| code.clone());
        assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), expect.as_str());
        assert_eq!(nst.buffer, "");
    }
    assert!(auto_commits > 10, "样本里唯一四码过少: {auto_commits}");
    assert!(composed > 100, "样本里普通四码过少: {composed}");
    assert_eq!(auto_commits + composed, 800);
}

#[test]
fn unique_four_code_groups_auto_commit_with_real_tables() {
    // 从内嵌字表按全码分组，取唯一全码组与重码组各若干，逐个用状态机验证
    let t = Wubi86Tables::embedded();
    use std::collections::HashMap;
    let mut groups: HashMap<&str, Vec<char>> = HashMap::new();
    for e in &t.chars {
        if e.code.len() == 4 && !e.code.contains('z') {
            groups.entry(e.code.as_ref()).or_default().push(e.ch);
        }
    }
    let mut uniq: Vec<(&str, char)> = groups
        .iter()
        .filter(|(_, v)| v.len() == 1)
        .map(|(c, v)| (*c, v[0]))
        .collect();
    uniq.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut dup: Vec<(&str, usize)> = groups
        .iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(c, v)| (*c, v.len()))
        .collect();
    dup.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));

    let cfg = Config::default();
    let idx = WubiIndex::embedded();
    // 唯一组：全量逐一验证自动上屏（32k 组，按每 7 个抽 1 → 覆盖四五千条）。
    // 词组表启用后：同码若有词组/常用字重码则不再自动上屏，统一按实际查询结果断言。
    let mut n_uniq = 0usize;
    let mut n_uniq_commit = 0usize;
    for (code, _ch) in uniq.iter().step_by(7) {
        let q = idx.query(code, QueryOptions::from_config(&cfg));
        let expect_commit = q.z_wildcards == 0 && q.available == 1 && q.candidates.len() == 1;
        let mut st = State::new(&cfg).with_chinese(true);
        for c in code.chars().take(3) {
            let (nst, out) = step(&st, &InputEvent::Key(KeyEvent::char(c)), &cfg);
            assert!(out.commit.is_none(), "code={code}");
            st = nst;
        }
        let (nst, out) = step(
            &st,
            &InputEvent::Key(KeyEvent::char(code.as_bytes()[3] as char)),
            &cfg,
        );
        if expect_commit {
            let cm = out
                .commit
                .as_ref()
                .unwrap_or_else(|| panic!("唯一候选码 {code} 未自动上屏"));
            assert_eq!(
                cm.text.as_ref(),
                q.candidates[0].text.as_ref(),
                "code={code}"
            );
            assert_eq!(cm.raw.as_ref(), *code);
            assert_eq!(nst.buffer, "");
            n_uniq_commit += 1;
        } else {
            assert!(out.commit.is_none(), "多候选码 {code} 不应自动上屏");
            assert_eq!(nst.buffer, *code);
        }
        n_uniq += 1;
    }
    assert!(n_uniq > 4000, "n_uniq={n_uniq}");
    assert!(n_uniq_commit > 2000, "n_uniq_commit={n_uniq_commit}");

    // 重码组：前 200 个（最大重码优先）按实际查询结果断言（过滤生僻字后可能变唯一）。
    for (code, _sz) in dup.iter().take(200) {
        let q = idx.query(code, QueryOptions::from_config(&cfg));
        let expect_commit = q.z_wildcards == 0 && q.available == 1 && q.candidates.len() == 1;
        let mut st = State::new(&cfg).with_chinese(true);
        let mut last = None;
        for c in code.chars() {
            let (nst, out) = step(&st, &InputEvent::Key(KeyEvent::char(c)), &cfg);
            st = nst;
            last = Some(out);
        }
        let out = last.unwrap();
        if expect_commit {
            assert_eq!(
                out.commit.as_ref().unwrap().text.as_ref(),
                q.candidates[0].text.as_ref()
            );
            assert_eq!(st.buffer, "");
        } else {
            assert!(out.commit.is_none(), "重码 {code} 不应自动上屏");
            assert_eq!(st.buffer, *code);
            assert_eq!(out.candidates.items.len(), q.candidates.len().min(8));
            assert_eq!(out.candidates.total, q.candidates.len());
        }
    }
}

#[test]
fn page_flip_and_digit_selection_real_data() {
    let cfg = Config::default();
    let size = cfg.candidate.count as usize;
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::from_config(&cfg);
    for code in ["a", "w", "k", "d"] {
        let q = idx.query(code, opts);
        let total = q.candidates.len();
        let pages = total.div_ceil(size);
        assert!(pages > 5, "code={code} pages={pages}");
        for p in 0..pages {
            // 键入 code 后按 `=` p 次到第 p 页
            let mut st = State::new(&cfg).with_chinese(true);
            for ch in code.chars() {
                st = step(&st, &InputEvent::Key(KeyEvent::char(ch)), &cfg).0;
            }
            for _ in 0..p {
                let (nst, out) = step(&st, &InputEvent::Key(KeyEvent::char('=')), &cfg);
                assert!(out.consumed && out.commit.is_none());
                st = nst;
            }
            assert_eq!(st.page, p, "code={code} p={p}");
            // 左方向键（P1 未实现，Pass）→ 输出仍为当前页，用于读取候选页
            let (_, cur) = step(&st, &InputEvent::Key(KeyEvent::key(vk::LEFT)), &cfg);
            assert_eq!(
                page_texts(&cur),
                q_page_texts(idx, code, opts, p, size),
                "code={code} p={p}"
            );
            // 数字 1..=8：页内存在则选中对应候选；超出（末页尾/9）则直通不吞
            for d in 1..=9u8 {
                let mut s2 = State::new(&cfg).with_chinese(true);
                for ch in code.chars() {
                    s2 = step(&s2, &InputEvent::Key(KeyEvent::char(ch)), &cfg).0;
                }
                for _ in 0..p {
                    s2 = step(&s2, &InputEvent::Key(KeyEvent::char('=')), &cfg).0;
                }
                let (nst, o) = step(
                    &s2,
                    &InputEvent::Key(KeyEvent::char((b'0' + d) as char)),
                    &cfg,
                );
                let idx_in_q = p * size + (d as usize - 1);
                if d as usize <= size && idx_in_q < total {
                    let cm = o
                        .commit
                        .as_ref()
                        .unwrap_or_else(|| panic!("code={code} p={p} d={d} 应选中候选"));
                    assert_eq!(cm.text.as_ref(), q.candidates[idx_in_q].text.as_ref());
                    assert_eq!(nst.buffer, "");
                } else {
                    assert!(!o.consumed, "code={code} p={p} d={d} 超出应不吞");
                    assert!(o.commit.is_none());
                    assert_eq!(nst.buffer, code);
                }
            }
        }
    }
}

#[test]
fn heavy_all_four_letter_codes_with_first_letter_a() {
    // 重测试（release 下跑）：首字母 a 的 25^3 = 15,625 个四位码全量扫描
    if cfg!(debug_assertions) && std::env::var_os("PP_HEAVY").is_none() {
        eprintln!("skip heavy sweep in debug (set PP_HEAVY=1 or use --release)");
        return;
    }
    let cfg = Config::default();
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::from_config(&cfg);
    let size = cfg.candidate.count as usize;
    let mut n = 0usize;
    let mut uniq = 0usize;
    for b in b'a'..=b'y' {
        for c in b'a'..=b'y' {
            for d in b'a'..=b'y' {
                let code = format!("a{}{}{}", b as char, c as char, d as char);
                let q = idx.query(&code, opts);
                let mut st = State::new(&cfg).with_chinese(true);
                let mut auto = None;
                for ch in code.chars() {
                    let (nst, out) = step(&st, &InputEvent::Key(KeyEvent::char(ch)), &cfg);
                    if out.commit.is_some() {
                        auto = Some(out);
                    }
                    st = nst;
                }
                if let Some(out) = auto {
                    assert_eq!(q.available, 1, "code={code}");
                    assert_eq!(
                        out.commit.unwrap().text.as_ref(),
                        q.candidates[0].text.as_ref()
                    );
                    assert_eq!(st.buffer, "");
                    uniq += 1;
                } else {
                    assert_eq!(st.buffer, code);
                    assert_ne!(q.available, 1, "code={code} 唯一却未上屏");
                    if q.available == 0 {
                        let (_, o) = step(&st, &InputEvent::Key(KeyEvent::key(vk::LEFT)), &cfg);
                        assert!(o.candidates.items.is_empty(), "code={code}");
                        let (nst, out) =
                            step(&st, &InputEvent::Key(KeyEvent::key(vk::SPACE)), &cfg);
                        assert_eq!(
                            out.commit.unwrap().text.as_ref(),
                            code.as_str(),
                            "code={code}"
                        );
                        assert_eq!(nst.buffer, "");
                    } else {
                        let (_, o) = step(&st, &InputEvent::Key(KeyEvent::key(vk::LEFT)), &cfg);
                        assert_eq!(
                            page_texts(&o),
                            q_page_texts(idx, &code, opts, 0, size),
                            "code={code}"
                        );
                        let (nst, out) =
                            step(&st, &InputEvent::Key(KeyEvent::key(vk::SPACE)), &cfg);
                        assert_eq!(
                            out.commit.unwrap().text.as_ref(),
                            q.candidates[0].text.as_ref(),
                            "code={code}"
                        );
                        assert_eq!(nst.buffer, "");
                    }
                }
                n += 1;
                let _ = size;
            }
        }
    }
    assert_eq!(n, 15_625);
    assert!(uniq > 1000, "uniq={uniq}");
}
