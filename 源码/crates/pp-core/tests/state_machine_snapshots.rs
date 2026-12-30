//! T1.5 回放快照测试：把「配置 + 事件序列」逐步输入状态机，与
//! `tests/snapshots/state_machine_replay.txt` 全文逐行比对。
//!
//! 快照记录了每一步的输入事件、新状态与 `EngineOutput`（提交/组合/候选页/模式/消费/蜂鸣），
//! 任何行为变化都会显式体现在 diff 中。
//!
//! 重新生成快照（仅在确认行为变更是有意为之之后）：
//! `PP_BLESS=1 cargo test -p pp-core --test state_machine_snapshots`

use pp_core::config::{Config, EnterAction, InitialMode, ToggleModeKey};
use pp_core::types::{vk, EngineOutput, KeyEvent, Modifiers};
use pp_core::{step, InputEvent, ModifierKey, State};

// ---------------------------------------------------------------------------
// 事件构造器
// ---------------------------------------------------------------------------

fn k(c: char) -> InputEvent {
    InputEvent::Key(KeyEvent::char(c))
}

fn vkey(code: u32) -> InputEvent {
    InputEvent::Key(KeyEvent::key(code))
}

fn chord(c: char) -> InputEvent {
    InputEvent::Key(KeyEvent::char(c).with_mods(Modifiers::CTRL))
}

fn tap(m: ModifierKey) -> InputEvent {
    InputEvent::ModifierTap(m)
}

/// 字符串转按键序列：字母/数字/可打印标点 → 字符键；空格 → Space 键。
fn ks(s: &str) -> Vec<InputEvent> {
    s.chars()
        .map(|c| if c == ' ' { vkey(vk::SPACE) } else { k(c) })
        .collect()
}

// ---------------------------------------------------------------------------
// 格式化
// ---------------------------------------------------------------------------

fn fmt_event(ev: &InputEvent) -> String {
    match ev {
        InputEvent::Key(ke) => {
            let mut s = String::from("key ");
            if ke.mods.ctrl {
                s.push_str("Ctrl+");
            }
            if ke.mods.alt {
                s.push_str("Alt+");
            }
            if ke.mods.shift {
                s.push_str("Shift+");
            }
            if let Some(ch) = ke.ch {
                s.push_str(&format!("{ch:?}"));
            } else {
                let name = match ke.vk {
                    vk::SPACE => "space",
                    vk::RETURN => "enter",
                    vk::ESCAPE => "esc",
                    vk::BACK => "back",
                    vk::TAB => "tab",
                    vk::PRIOR => "pgup",
                    vk::NEXT => "pgdn",
                    vk::LEFT => "left",
                    vk::RIGHT => "right",
                    vk::UP => "up",
                    vk::DOWN => "down",
                    _ => "vk?",
                };
                s.push_str(name);
            }
            s
        }
        InputEvent::ModifierTap(m) => format!("tap {}", fmt_mod(*m)),
        InputEvent::FocusLost => "focus_lost".to_string(),
        InputEvent::ToggleChinese => "toggle_chinese".to_string(),
        InputEvent::TogglePunct => "toggle_punct".to_string(),
        InputEvent::ToggleFullWidth => "toggle_full_width".to_string(),
        InputEvent::ToggleTraditional => "toggle_traditional".to_string(),
    }
}

fn fmt_mod(m: ModifierKey) -> &'static str {
    match m {
        ModifierKey::CtrlLeft => "ctrl_left",
        ModifierKey::CtrlRight => "ctrl_right",
        ModifierKey::ShiftLeft => "shift_left",
        ModifierKey::ShiftRight => "shift_right",
    }
}

fn fmt_out(out: &EngineOutput) -> String {
    let commit = match &out.commit {
        Some(c) => format!("{:?}(raw={:?},back={})", c.text, c.raw, c.caret_back),
        None => "-".to_string(),
    };
    let comp = match &out.composition {
        Some(c) => format!("{:?}", c.text),
        None => "-".to_string(),
    };
    let cands: Vec<&str> = out
        .candidates
        .items
        .iter()
        .map(|c| c.text.as_ref())
        .collect();
    let m = out.mode;
    format!(
        "out consumed={} beep={} commit={commit} comp={comp} cands=[{}] page={} size={} total={} prev={} next={} mode={}{}{}{}{}{}",
        out.consumed,
        out.beep,
        cands.join(" "),
        out.candidates.page,
        out.candidates.page_size,
        out.candidates.total,
        out.candidates.has_prev,
        out.candidates.has_next,
        m.chinese as u8,
        m.mixed_pinyin as u8,
        m.chinese_punct as u8,
        m.full_width as u8,
        m.traditional as u8,
        m.temp_pinyin as u8,
    )
}

fn fmt_state(st: &State) -> String {
    format!(
        "st buf={:?} page={} cn={} cp={} fw={} tr={} ld={}",
        st.buffer,
        st.page,
        st.chinese as u8,
        st.chinese_punct as u8,
        st.full_width as u8,
        st.traditional as u8,
        st.last_digit as u8
    )
}

// ---------------------------------------------------------------------------
// 场景
// ---------------------------------------------------------------------------

struct Scenario {
    name: &'static str,
    cfg_desc: &'static str,
    cfg: Config,
    /// 初始态：true = 无视 `input.initial_mode` 强制中文（大多数组合用例）；
    /// false = 用 `State::new(&cfg)`（验证初始模式）。
    force_chinese: bool,
    events: Vec<InputEvent>,
}

fn sc(
    name: &'static str,
    cfg_desc: &'static str,
    cfg: Config,
    force_chinese: bool,
    events: Vec<InputEvent>,
) -> Scenario {
    Scenario {
        name,
        cfg_desc,
        cfg,
        force_chinese,
        events,
    }
}

fn scenarios() -> Vec<Scenario> {
    let mut v = Vec::new();
    let def = Config::default;

    // 1) 默认英文态：普通键全部直通
    v.push(sc(
        "idle_english_passthrough",
        "default",
        def(),
        false,
        vec![
            k('a'),
            k('1'),
            k(','),
            vkey(vk::SPACE),
            vkey(vk::RETURN),
            vkey(vk::ESCAPE),
            vkey(vk::BACK),
            vkey(vk::TAB),
            k('z'),
        ],
    ));

    // 2) 左 Ctrl 单按切中文 → wqiy 四级码 → 空格提交
    let mut ev = vec![tap(ModifierKey::CtrlLeft)];
    ev.extend(ks("wqiy "));
    v.push(sc(
        "toggle_ctrl_left_then_wubi_commit",
        "default",
        def(),
        false,
        ev,
    ));

    // 3) 四码唯一自动上屏：wqin → 您
    v.push(sc(
        "unique4_auto_commit",
        "default",
        def(),
        true,
        ks("wqin"),
    ));

    // 4) 关闭 auto_commit_unique4：wqin 停在第 4 码 → 空格上屏
    let mut c = def();
    c.input.auto_commit_unique4 = false;
    v.push(sc(
        "unique4_disabled",
        "auto_commit_unique4=false",
        c.clone(),
        true,
        ks("wqin "),
    ));

    // 5) 翻页 + 数字选：a = = 2
    v.push(sc(
        "page_flip_and_digit_select",
        "default",
        def(),
        true,
        ks("a==2"),
    ));

    // 6) 退格删码 + Esc 取消
    let mut ev = ks("wqi");
    ev.push(vkey(vk::BACK));
    ev.push(vkey(vk::BACK));
    ev.push(vkey(vk::ESCAPE));
    v.push(sc("backspace_and_esc", "default", def(), true, ev));

    // 7) enter_action=commit_raw：回车原码上屏
    let mut c = def();
    c.input.enter_action = EnterAction::CommitRaw;
    let mut ev = ks("wq");
    ev.push(vkey(vk::RETURN));
    v.push(sc(
        "enter_commit_raw",
        "enter_action=commit_raw",
        c.clone(),
        true,
        ev,
    ));

    // 8) 默认回车取消
    let mut ev = ks("wq");
    ev.push(vkey(vk::RETURN));
    ev.push(k('a'));
    ev.push(vkey(vk::SPACE));
    v.push(sc("enter_cancel", "default", def(), true, ev));

    // 9) 组合中标点自动上屏 + 自动配对
    let mut ev = ks("wq,");
    ev.extend(ks("a("));
    ev.extend(ks("wq"));
    ev.push(vkey(vk::ESCAPE));
    v.push(sc("punct_auto_commit_and_pair", "default", def(), true, ev));

    // 10) 空闲中文标点整行（含配对/多字符/直通）
    let row = ",.;:'\"?!()[]{}<>\\/`_^$@-=+~";
    v.push(sc(
        "idle_punctuation_row",
        "default",
        def(),
        true,
        row.chars().map(k).collect(),
    ));

    // 11) 数字后句号 → 点
    v.push(sc("digit_period_dot", "default", def(), true, ks("1.2,")));

    // 12) Ctrl+. 切中英标点
    let mut ev = vec![k(',')];
    ev.push(chord('.'));
    ev.push(k(','));
    ev.push(chord('.'));
    ev.push(k('.'));
    v.push(sc("toggle_punct_chord", "default", def(), true, ev));

    // 13) 全角 + 英文标点 + 外部事件
    let mut c = def();
    c.input.full_width = true;
    let mut ev = vec![k(','), k('@'), vkey(vk::SPACE)];
    ev.push(InputEvent::TogglePunct);
    ev.push(k(','));
    ev.push(InputEvent::ToggleFullWidth);
    ev.push(vkey(vk::SPACE));
    ev.push(k(','));
    v.push(sc(
        "full_width_modes",
        "full_width=true",
        c.clone(),
        true,
        ev,
    ));

    // 14) 空码：z_wildcard=false，z → 空码蜂鸣不取消；再 z；退格；空格上屏原码
    let mut c = def();
    c.input.z_wildcard = false;
    let mut ev = ks("zz");
    ev.push(vkey(vk::BACK));
    ev.push(vkey(vk::SPACE));
    v.push(sc(
        "no_match_default",
        "z_wildcard=false",
        c.clone(),
        true,
        ev,
    ));

    // 15) 空码 cancel_on_empty=true：立即清缓冲 + 蜂鸣
    let mut c = def();
    c.input.z_wildcard = false;
    c.input.cancel_on_empty = true;
    let mut ev = ks("z");
    ev.push(vkey(vk::BACK));
    ev.push(k('a'));
    v.push(sc(
        "no_match_cancel_on_empty",
        "z_wildcard=false; cancel_on_empty=true",
        c.clone(),
        true,
        ev,
    ));

    // 16) Z 万能键：z → 候选；zz → 候选；zzz → 溢流蜂鸣；退格；空格提交当前页首选
    let mut ev = ks("zzz");
    ev.push(vkey(vk::BACK));
    ev.push(vkey(vk::SPACE));
    v.push(sc("z_wildcard_and_overflow", "default", def(), true, ev));

    // 17) 默认第五码：忽略 + 蜂鸣；空格提交首选
    let mut ev = ks("wqiy");
    ev.push(k('a'));
    ev.push(vkey(vk::SPACE));
    v.push(sc("fifth_ignored_default", "default", def(), true, ev));

    // 18) fifth_commits_first=true：第五码上屏首选并以新字母开启组合
    let mut c = def();
    c.input.fifth_commits_first = true;
    let mut ev = ks("wqiy");
    ev.push(k('a'));
    ev.push(vkey(vk::SPACE));
    v.push(sc(
        "fifth_commits_first",
        "fifth_commits_first=true",
        c.clone(),
        true,
        ev,
    ));

    // 19) 第二/三候选键（; / '）
    let mut ev = ks("wq;");
    ev.extend(ks("wq'"));
    ev.extend(ks("wqiy'"));
    ev.push(k(';'));
    v.push(sc("cand2_cand3_keys", "default", def(), true, ev));

    // 20) 翻页键改配 `,` / `.`：组合中变翻页，不触发标点上屏
    let mut c = def();
    c.keys.page_prev = ",".into();
    c.keys.page_next = ".".into();
    v.push(sc(
        "page_keys_custom_comma_period",
        "page_prev=, page_next=.",
        c.clone(),
        true,
        ks("a.., "),
    ));

    // 21) Tab 上屏原码
    let mut ev = ks("wq");
    ev.push(vkey(vk::TAB));
    ev.extend(ks("a "));
    v.push(sc("tab_commit_raw", "default", def(), true, ev));

    // 22) shift_single 切换：Shift 单按切中英；中→英时组合先提交首选
    let mut c = def();
    c.input.toggle_mode_key = ToggleModeKey::ShiftSingle;
    let mut ev = vec![tap(ModifierKey::ShiftLeft)];
    ev.extend(ks("wq"));
    ev.push(tap(ModifierKey::ShiftRight));
    ev.push(k('w'));
    ev.push(tap(ModifierKey::CtrlLeft));
    v.push(sc(
        "modifier_shift_single",
        "toggle_mode_key=shift_single",
        c.clone(),
        false,
        ev,
    ));

    // 23) 失焦提交首选（不丢字）
    let mut ev = ks("wq");
    ev.push(InputEvent::FocusLost);
    ev.push(k('a'));
    v.push(sc("focus_lost_commits", "default", def(), true, ev));

    // 24) candidate.count=3：每页 3 条，翻页/数字选随之变化
    let mut c = def();
    c.candidate.count = 3;
    v.push(sc(
        "candidate_count_3",
        "candidate.count=3",
        c.clone(),
        true,
        ks("a=29"),
    ));

    // 25) initial_mode=chinese（配置即中文态）
    let mut c = def();
    c.input.initial_mode = InitialMode::Chinese;
    v.push(sc(
        "chinese_initial_config",
        "initial_mode=chinese",
        c.clone(),
        false,
        ks("a "),
    ));

    v
}

/// 渲染全部场景为快照文本。
fn render_all() -> String {
    let mut out = String::new();
    out.push_str("# T1.5 状态机回放快照（自动生成；勿手改——用 PP_BLESS=1 重新生成并审查 diff）\n");
    out.push_str("# 格式：每步 3 行 = 事件 / 新状态 / 输出；mode=六个模式位(cn mp cp fw tr tp)\n");
    for s in scenarios() {
        out.push_str(&format!(
            "\n# scenario {} | config: {} | events={}\n",
            s.name,
            s.cfg_desc,
            s.events.len()
        ));
        let mut st = State::new(&s.cfg);
        if s.force_chinese {
            st.chinese = true;
        }
        out.push_str(&format!("  init {}\n", fmt_state(&st)));
        for (i, ev) in s.events.iter().enumerate() {
            let (nst, o) = step(&st, ev, &s.cfg);
            out.push_str(&format!("{i:>2} {}\n", fmt_event(ev)));
            out.push_str(&format!("   {}\n", fmt_state(&nst)));
            out.push_str(&format!("   {}\n", fmt_out(&o)));
            st = nst;
        }
    }
    out
}

#[test]
fn replay_matches_golden() {
    let got = render_all();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots");
    let path = dir.join("state_machine_replay.txt");
    if std::env::var_os("PP_BLESS").is_some() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, &got).unwrap();
        return;
    }
    let want = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => panic!(
            "缺少快照 {}: {e}；先运行 PP_BLESS=1 cargo test -p pp-core --test state_machine_snapshots 生成",
            path.display()
        ),
    };
    if got != want {
        // 找首个不一致行，给出上下文方便定位
        let gl: Vec<&str> = got.lines().collect();
        let wl: Vec<&str> = want.lines().collect();
        let n = gl.len().max(wl.len());
        let mut first = None;
        for i in 0..n {
            let a = gl.get(i).copied();
            let b = wl.get(i).copied();
            if a != b {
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
fn snapshot_has_all_scenarios() {
    let text = render_all();
    for s in scenarios() {
        assert!(
            text.contains(&format!("# scenario {} |", s.name)),
            "missing scenario {}",
            s.name
        );
    }
    assert_eq!(scenarios().len(), 25);
}
