//! T3.6 造词面板控制器（`pp-tsf` 侧）：无激活面板（`PhraseWindow`）+ 键盘拦截。
//!
//! - 快捷键 `keys.phrase_panel`（默认 `Ctrl+Shift+Z`）打开/关闭；面板不抢宿主焦点
//!   （`WS_EX_NOACTIVATE`/`MA_NOACTIVATE`），按键在 TSF 按键管线内被拦截并写入面板模型，
//!   宿主文档不产生文本/组合。
//! - 字段：`词条`（活动）：本地混输引擎组合（与主输入一致的五笔+拼音词典；字母入码、空格/数字选字上屏到词条、
//!   `-`/`=`/PgUp/PgDn 翻页、Esc 取消组合、退格删码/删字）；`编码`：直接 1–4 位 a–z（可留空，
//!   保存时 `auto_encode_wubi` 对词条自动生成五笔编码）。`Tab` 切换字段；`Enter`（无组合时）保存；
//!   空组合 `Esc`、再次按快捷键或点击面板右上角 × 关闭。
//! - 保存：`validate_user_text`/`validate_wubi_code` → 查重（用户词库同文本任意编码 / 系统五笔词库）
//!   → `derive_pinyin_key` → `RuntimeUser::save_phrase`
//!   （`UserStore::upsert_word` 写 `user.ppjb` + 派发落盘线程写 `user.ppwb`，即时可选、重启保留）。

use crate::text_service::State;
use crate::trace;
use pp_core::{
    auto_encode_wubi, derive_pinyin_key, vk, Engine, InputEvent, KeyEvent, NoLexicon, QueryOptions,
    WubiIndex,
};
use pp_dict::{validate_user_text, validate_wubi_code, USER_FLAG_AUTO_CODED, USER_FLAG_MANUAL};
use pp_ui::{work_area_for_rect, PhrasePanelModel, PhraseWindow, Theme};
use windows::Win32::Foundation::RECT;

type Composer = Engine<'static, NoLexicon>;

const MAX_WORD_UNITS: usize = 32;

pub(crate) struct PhrasePanelUi {
    pub(crate) model: PhrasePanelModel,
    window: PhraseWindow,
    composer: Composer,
}

enum PanelAction {
    None,
    Close,
    Save,
}

fn window_center_position(win: &PhraseWindow) -> (i32, i32) {
    let work = work_area_for_rect(RECT {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    });
    let (w, h) = win.size();
    let x = work.left + ((work.right - work.left - w).max(0)) / 2;
    let y = work.top + ((work.bottom - work.top - h).max(0)) / 2;
    (x, y)
}

fn sync_window(p: &mut PhrasePanelUi) {
    let _ = p.window.set_model(&p.model);
}

fn refresh_auto_code(model: &mut PhrasePanelModel) {
    if model.code.is_empty() && !model.word.is_empty() {
        model.auto_code = auto_encode_wubi(&model.word).unwrap_or_default();
    } else {
        model.auto_code.clear();
    }
}

/// 打开造词面板（已打开则无操作）；窗口创建失败时保持关闭并记 trace。
pub(crate) fn open(st: &State, now: u64) {
    if st.phrase_panel.borrow().is_some() {
        return;
    }
    let cfg = st.engine.borrow().config().clone();
    let theme = Theme::from_config(&cfg);
    let model = PhrasePanelModel::default();
    let mut window = match PhraseWindow::new(theme) {
        Ok(w) => w,
        Err(e) => {
            trace::trace!("phrase open svc={} ok=0 err={e}", st.svc_id);
            return;
        }
    };
    if let Err(e) = window.set_model(&model) {
        trace::trace!("phrase open svc={} ok=0 render_err={e}", st.svc_id);
        return;
    }
    let (x, y) = window_center_position(&window);
    if let Err(e) = window.show_at(x, y) {
        trace::trace!("phrase open svc={} ok=0 show_err={e}", st.svc_id);
        return;
    }
    let mut composer_cfg = cfg;
    composer_cfg.input.auto_phrase = false;
    // 造词面板始终支持五笔/拼音混输（即使主输入当前关闭混输），词条可用任意方式输入上屏。
    composer_cfg.input.mixed_pinyin = true;
    composer_cfg.input.initial_mode = pp_core::InitialMode::Chinese;
    // 面板候选与上屏跟随主输入当前简繁模式（而非仅沿用配置文件初始值）。
    let traditional = st.modes().traditional;
    composer_cfg.input.traditional = traditional;
    let mut composer = Engine::new(
        composer_cfg,
        WubiIndex::embedded(),
        crate::dict_runtime::base_pinyin(),
        NoLexicon,
    );
    composer.state_mut().chinese = true;
    composer.state_mut().traditional = traditional;
    trace::trace!(
        "phrase open svc={} ok=1 pos=({x},{y}) size={}x{} t={now}",
        st.svc_id,
        window.size().0,
        window.size().1
    );
    *st.phrase_panel.borrow_mut() = Some(PhrasePanelUi {
        model,
        window,
        composer,
    });
}

/// 关闭造词面板（幂等）。
pub(crate) fn close(st: &State, reason: &str) {
    let taken = st.phrase_panel.borrow_mut().take();
    if let Some(mut p) = taken {
        p.window.hide();
        trace::trace!("phrase close svc={} reason={reason}", st.svc_id);
    }
}

/// 焦点丢失/反激活时若打开则关闭。
pub(crate) fn close_if_open(st: &State, reason: &str) {
    if st.phrase_panel.borrow().is_some() {
        close(st, reason);
    }
}

pub(crate) fn is_open(st: &State) -> bool {
    let close_clicked = st
        .phrase_panel
        .borrow()
        .as_ref()
        .is_some_and(|p| p.window.take_close_request());
    if close_clicked {
        close(st, "close-button");
        return false;
    }
    st.phrase_panel.borrow().is_some()
}

fn append_word(model: &mut PhrasePanelModel, text: &str) {
    let units: usize = model.word.encode_utf16().count() + text.encode_utf16().count();
    if units > MAX_WORD_UNITS {
        model.message = format!("词条超过 {MAX_WORD_UNITS} 字符（UTF-16）");
        model.error = true;
        return;
    }
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        model.message = "词条含非法空白/控制字符".to_string();
        model.error = true;
        return;
    }
    model.word.push_str(text);
    model.message.clear();
    model.error = false;
    refresh_auto_code(model);
}

/// 把本地组合引擎的事件送入并更新面板的编码/候选行；返回本次提交文本（若有）。
fn feed_composer(p: &mut PhrasePanelUi, ev: &InputEvent, now: u64) -> Option<String> {
    let out = p.composer.process_event(ev, now);
    let buf = p.composer.state().buffer.clone();
    if let Some(c) = &out.commit {
        p.model.compose.clear();
        p.model.message.clear();
        p.model.error = false;
        return Some(c.text.to_string());
    }
    if buf.is_empty() {
        p.model.compose.clear();
    } else {
        let total = out.candidates.total;
        let page_size = usize::from(p.composer.config().candidate.count).max(1);
        let pages = total.div_ceil(page_size).max(1);
        let page = p.composer.state().page.min(pages.saturating_sub(1));
        let mut s = if pages > 1 {
            format!("编码 {buf} [{}/{}] 候选:", page + 1, pages)
        } else {
            format!("编码 {buf}  候选:")
        };
        let items = &out.candidates.items;
        if items.is_empty() {
            s.push_str("（无）");
        } else {
            for (i, c) in items.iter().take(9).enumerate() {
                s.push_str(&format!(" {}.{}", i + 1, c.text));
            }
        }
        p.model.compose = s;
        if out.beep {
            p.model.message = "该编码无候选或已满".to_string();
            p.model.error = true;
        }
    }
    None
}

fn handle_key(
    p: &mut PhrasePanelUi,
    vk_code: u32,
    repeat: bool,
    _shift: bool,
    now: u64,
) -> PanelAction {
    // 长按重复只放行退格与字母/数字输入，Enter/Esc/Tab/空格不重复触发。
    let composing = !p.composer.state().buffer.is_empty();
    if repeat
        && (vk_code == vk::RETURN
            || vk_code == vk::ESCAPE
            || vk_code == vk::TAB
            || vk_code == vk::SPACE)
    {
        return PanelAction::None;
    }
    match vk_code {
        v if v == vk::RETURN => {
            if composing {
                let ev = InputEvent::Key(KeyEvent::key(vk::RETURN));
                let _ = feed_composer(p, &ev, now);
                PanelAction::None
            } else {
                PanelAction::Save
            }
        }
        v if v == vk::ESCAPE => {
            if composing {
                let ev = InputEvent::Key(KeyEvent::key(vk::ESCAPE));
                let _ = feed_composer(p, &ev, now);
                PanelAction::None
            } else {
                PanelAction::Close
            }
        }
        v if v == vk::TAB => {
            if composing {
                let ev = InputEvent::Key(KeyEvent::key(vk::ESCAPE));
                let _ = feed_composer(p, &ev, now);
            }
            p.model.field = match p.model.field {
                pp_ui::PhraseField::Word => pp_ui::PhraseField::Code,
                pp_ui::PhraseField::Code => pp_ui::PhraseField::Word,
            };
            p.model.compose.clear();
            p.model.message.clear();
            p.model.error = false;
            refresh_auto_code(&mut p.model);
            PanelAction::None
        }
        v if v == vk::BACK => {
            if p.model.field == pp_ui::PhraseField::Code {
                p.model.code.pop();
                p.model.message.clear();
                p.model.error = false;
                refresh_auto_code(&mut p.model);
            } else if composing {
                let ev = InputEvent::Key(KeyEvent::key(vk::BACK));
                let _ = feed_composer(p, &ev, now);
            } else if p.model.word.pop().is_some() {
                p.model.message.clear();
                p.model.error = false;
                refresh_auto_code(&mut p.model);
            }
            PanelAction::None
        }
        // 组合态翻页：- / =（配置默认）与固定备用 PgUp/PgDn；在 8 候选页内切换候选页。
        v if v == vk::OEM_MINUS || v == vk::OEM_PLUS || v == vk::PRIOR || v == vk::NEXT => {
            if p.model.field == pp_ui::PhraseField::Word && composing {
                let ev = match v {
                    vk::OEM_MINUS => KeyEvent::char('-'),
                    vk::OEM_PLUS => KeyEvent::char('='),
                    vk::PRIOR => KeyEvent::key(vk::PRIOR),
                    _ => KeyEvent::key(vk::NEXT),
                };
                let _ = feed_composer(p, &InputEvent::Key(ev), now);
            }
            PanelAction::None
        }
        v if v == vk::SPACE => {
            if p.model.field == pp_ui::PhraseField::Word {
                let ev = InputEvent::Key(KeyEvent::key(vk::SPACE));
                if let Some(text) = feed_composer(p, &ev, now) {
                    append_word(&mut p.model, &text);
                }
            }
            PanelAction::None
        }
        0x30..=0x39 => {
            if p.model.field == pp_ui::PhraseField::Word {
                let ch = char::from(vk_code as u8);
                let ev = InputEvent::Key(KeyEvent::char(ch));
                if let Some(text) = feed_composer(p, &ev, now) {
                    append_word(&mut p.model, &text);
                }
            }
            PanelAction::None
        }
        0x41..=0x5A => {
            let ch = char::from((vk_code as u8) + 0x20);
            if p.model.field == pp_ui::PhraseField::Code {
                if p.model.code.len() < 4 {
                    p.model.code.push(ch);
                    p.model.message.clear();
                    p.model.error = false;
                    refresh_auto_code(&mut p.model);
                }
            } else {
                let ev = InputEvent::Key(KeyEvent::char(ch));
                if let Some(text) = feed_composer(p, &ev, now) {
                    append_word(&mut p.model, &text);
                }
            }
            PanelAction::None
        }
        _ => PanelAction::None,
    }
}

/// 系统五笔词库（内置字表 + 词组包）按标准自动编码查同文本；命中返回已有编码。
fn existing_base_code(word: &str) -> Option<String> {
    let code = auto_encode_wubi(word)?;
    if word.chars().count() == 1 {
        // auto_encode 对单字仅查五笔字表全码：返回 Some 即系统字库已有该字。
        return Some(code);
    }
    let res = WubiIndex::embedded().query(&code, QueryOptions::default().with_max_candidates(256));
    res.candidates
        .iter()
        .any(|c| {
            &*c.text == word
                && (c.source == pp_core::Source::WubiPhrase
                    || c.source == pp_core::Source::WubiFull)
        })
        .then_some(code)
}

fn save_current(st: &State, word: &str, code: &str, now: u64) -> Result<(String, bool), String> {
    validate_user_text(word).map_err(|e| format!("词条无效: {e}"))?;
    let (final_code, auto_coded) = if code.is_empty() {
        match auto_encode_wubi(word) {
            Some(c) => (c, true),
            None => return Err("无法自动编码，请在编码栏填写（1–4 位 a–z）".to_string()),
        }
    } else {
        validate_wubi_code(code).map_err(|e| format!("编码无效: {e}"))?;
        (code.to_string(), false)
    };
    // 查重（在写库前）：用户词库同文本任意编码已存在，或系统五笔词库已有该词 → 提示并保留面板。
    if let Some(user_code) = st.engine.borrow().user().word_code_for_text(word) {
        return Err(format!("词条已存在（用户词库：{user_code}）"));
    }
    if let Some(base_code) = existing_base_code(word) {
        return Err(format!("词条已存在（系统词库：{base_code}）"));
    }
    let pinyin_key = derive_pinyin_key(word);
    let mut flags = USER_FLAG_MANUAL;
    if auto_coded {
        flags |= USER_FLAG_AUTO_CODED;
    }
    {
        let mut engine = st.engine.borrow_mut();
        engine
            .user_mut()
            .save_phrase(word, &final_code, &pinyin_key, 1, flags, now)?;
        // 手动词条立即可选：用户层已变更，作废引擎上一键的 predict→process 复用缓存。
        engine.invalidate_prediction();
    }
    Ok((final_code, auto_coded))
}

/// 面板按键（`OnKeyDown` 执行路径；`OnTestKeyDown` 已消费一致判定）。
pub(crate) fn on_key(st: &State, vk_code: u32, repeat: bool, shift: bool, now: u64) {
    let action = {
        let mut guard = st.phrase_panel.borrow_mut();
        let Some(p) = guard.as_mut() else {
            return;
        };
        let act = handle_key(p, vk_code, repeat, shift, now);
        if !matches!(act, PanelAction::Save) {
            sync_window(p);
        }
        trace::trace!(
            "phrase key svc={} vk=0x{vk_code:02x} field={} word={:?} code={:?}",
            st.svc_id,
            p.model.field.label(),
            p.model.word,
            p.model.code
        );
        act
    };
    match action {
        PanelAction::Close => close(st, "escape"),
        PanelAction::Save => {
            let (word, code) = {
                let guard = st.phrase_panel.borrow();
                match guard.as_ref() {
                    Some(p) => (p.model.word.clone(), p.model.code.clone()),
                    None => return,
                }
            };
            match save_current(st, &word, &code, now) {
                Ok((final_code, auto_coded)) => {
                    trace::trace!(
                        "phrase save svc={} ok=1 word={:?} code={:?} auto={} t={now}",
                        st.svc_id,
                        word,
                        final_code,
                        u8::from(auto_coded)
                    );
                    close(st, "saved");
                }
                Err(msg) => {
                    trace::trace!(
                        "phrase save svc={} ok=0 word={:?} code={:?} err={msg}",
                        st.svc_id,
                        word,
                        code
                    );
                    let mut guard = st.phrase_panel.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.model.message = msg;
                        p.model.error = true;
                        sync_window(p);
                    }
                }
            }
        }
        PanelAction::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pp_core::{Config, Modifiers};

    fn test_panel() -> PhrasePanelUi {
        let mut cfg = Config::default();
        cfg.input.auto_phrase = false;
        cfg.input.initial_mode = pp_core::InitialMode::Chinese;
        let mut composer = Engine::new(cfg, WubiIndex::embedded(), None, NoLexicon);
        composer.state_mut().chinese = true;
        let model = PhrasePanelModel::default();
        let mut window = PhraseWindow::new(Theme::default()).unwrap();
        window.set_model(&model).unwrap();
        PhrasePanelUi {
            model,
            window,
            composer,
        }
    }

    fn press(p: &mut PhrasePanelUi, vk_code: u32, now: u64) -> PanelAction {
        let act = handle_key(p, vk_code, false, false, now);
        sync_window(p);
        act
    }

    #[test]
    fn word_field_composes_and_appends_candidates() {
        let mut p = test_panel();
        // 词条字段：wq + 空格 → 你；vbg + 空格 → 好 → 词条 你好
        for c in "wq".bytes() {
            press(&mut p, 0x41 + u32::from(c - b'a'), 100);
        }
        assert!(
            p.model.compose.contains("wq"),
            "compose={:?}",
            p.model.compose
        );
        press(&mut p, vk::SPACE, 101);
        assert_eq!(p.model.word, "你");
        assert!(p.model.compose.is_empty());
        for c in "vbg".bytes() {
            press(&mut p, 0x41 + u32::from(c - b'a'), 102);
        }
        press(&mut p, vk::SPACE, 103);
        assert_eq!(p.model.word, "你好");
        assert_eq!(p.model.auto_code, "wqvb");
        // 退格删字 → 你
        press(&mut p, vk::BACK, 104);
        assert_eq!(p.model.word, "你");
    }

    #[test]
    fn tab_switches_to_code_and_enter_saves() {
        let mut p = test_panel();
        for c in "wqvb".bytes() {
            press(&mut p, 0x41 + u32::from(c - b'a'), 100);
        }
        press(&mut p, vk::TAB, 101);
        assert_eq!(p.model.field, pp_ui::PhraseField::Code);
        for c in "abcde".bytes() {
            // 大写 E 归一小写；超过 4 位忽略
            press(&mut p, 0x41 + u32::from(c - b'a'), 102);
        }
        assert_eq!(p.model.code, "abcd");
        assert_eq!(
            press(&mut p, vk::RETURN, 103) as u8,
            PanelAction::Save as u8
        );
        // Esc 无组合 → Close；有组合 → 取消组合不关闭
        let mut q = test_panel();
        for c in "wq".bytes() {
            press(&mut q, 0x41 + u32::from(c - b'a'), 110);
        }
        assert_eq!(
            press(&mut q, vk::ESCAPE, 111) as u8,
            PanelAction::None as u8
        );
        assert!(q.composer.state().buffer.is_empty());
        assert!(q.model.compose.is_empty());
        assert_eq!(
            press(&mut q, vk::ESCAPE, 112) as u8,
            PanelAction::Close as u8
        );
    }

    #[test]
    fn digit_selects_candidate_and_word_limit() {
        let mut p = test_panel();
        for c in "wq".bytes() {
            press(&mut p, 0x41 + u32::from(c - b'a'), 100);
        }
        press(&mut p, 0x32, 101); // 第二候选「您」
        assert_eq!(p.model.word, "您");
        // 32 UTF-16 上限：追加 31 个「你」后第 32 次仍成功，超过提示错误
        let mut q = test_panel();
        q.model.word = "你".repeat(31);
        append_word(&mut q.model, "好");
        assert_eq!(q.model.word.chars().count(), 32);
        append_word(&mut q.model, "好");
        assert_eq!(q.model.word.chars().count(), 32);
        assert!(q.model.error && q.model.message.contains("32"));
        let _ = Modifiers::NONE;
    }

    #[test]
    fn duplicate_helper_detects_base_wubi_words_and_phrases() {
        // 单字：五笔字库已有；四码词组：内置词组包已有；非常用多字组合：不误报。
        assert_eq!(existing_base_code("你").as_deref(), Some("wqiy"));
        assert_eq!(existing_base_code("终于").as_deref(), Some("xtgf"));
        assert_eq!(existing_base_code("你好").as_deref(), Some("wqvb"));
        assert_eq!(existing_base_code("你工"), None);
        assert_eq!(existing_base_code("工你"), None);
        assert_eq!(existing_base_code("ab"), None);
    }

    struct MockPinyin;
    impl pp_core::PinyinLookup for MockPinyin {
        fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<pp_core::PinyinHit> {
            let rows: &[(&str, u32)] = match (key, kind) {
                ("bo", pp_core::PY_KIND_SINGLE) => &[("波", 90), ("博", 80)],
                ("wei", pp_core::PY_KIND_SINGLE) => &[("为", 100), ("微", 80)],
                _ => &[],
            };
            rows.iter()
                .take(limit)
                .map(|(text, weight)| pp_core::PinyinHit {
                    text: (*text).to_string(),
                    key: key.to_string(),
                    kind,
                    flags: pp_core::PY_FLAG_CHAR,
                    weight: *weight,
                })
                .collect()
        }
        fn prefix(&self, _prefix: &str, _kind: u16, _limit: usize) -> Vec<pp_core::PinyinHit> {
            Vec::new()
        }
    }

    fn test_panel_mixed() -> PhrasePanelUi {
        let mut cfg = Config::default();
        cfg.input.auto_phrase = false;
        cfg.input.mixed_pinyin = true;
        cfg.input.initial_mode = pp_core::InitialMode::Chinese;
        static MOCK: MockPinyin = MockPinyin;
        let lookup: &'static dyn pp_core::PinyinLookup = &MOCK;
        let mut composer = Engine::new(cfg, WubiIndex::embedded(), Some(lookup), NoLexicon);
        composer.state_mut().chinese = true;
        let model = PhrasePanelModel::default();
        let mut window = PhraseWindow::new(Theme::default()).unwrap();
        window.set_model(&model).unwrap();
        PhrasePanelUi {
            model,
            window,
            composer,
        }
    }

    fn type_letters(p: &mut PhrasePanelUi, s: &str, now: u64) {
        for c in s.bytes() {
            press(p, 0x41 + u32::from(c - b'a'), now);
        }
    }

    /// 在当前候选行找到目标文本前显示的数字序号并点选。
    fn pick_candidate(p: &mut PhrasePanelUi, target: &str) {
        let needle = format!(".{target}");
        let pos = p.model.compose.find(&needle).expect("目标候选未显示");
        let digit = p.model.compose[..pos]
            .chars()
            .rev()
            .find(|c| c.is_ascii_digit())
            .expect("候选序号");
        press(p, digit as u32, 200);
    }

    #[test]
    fn mixed_pinyin_entry_inputs_word_and_auto_generates_wubi_code() {
        let mut p = test_panel_mixed();
        type_letters(&mut p, "wei", 100);
        assert!(
            p.model.compose.contains("微"),
            "compose={:?}",
            p.model.compose
        );
        pick_candidate(&mut p, "微");
        assert_eq!(p.model.word, "微");
        assert_eq!(p.model.auto_code, "tmgt");
        type_letters(&mut p, "bo", 110);
        assert!(
            p.model.compose.contains("博"),
            "compose={:?}",
            p.model.compose
        );
        pick_candidate(&mut p, "博");
        assert_eq!(p.model.word, "微博");
        assert_eq!(p.model.auto_code, "tmfg");
        assert!(p.model.compose.is_empty());
    }

    #[test]
    fn mixed_wubi_entry_still_works_for_word_field() {
        let mut p = test_panel_mixed();
        type_letters(&mut p, "wq", 100);
        press(&mut p, vk::SPACE, 101);
        assert_eq!(p.model.word, "你");
    }

    #[test]
    fn candidate_paging_supports_minus_equal_and_page_keys() {
        let mut p = test_panel();
        press(&mut p, 'W' as u32, 100);
        assert_eq!(p.composer.state().page, 0);
        assert!(
            p.model.compose.contains("[1/"),
            "compose={:?}",
            p.model.compose
        );
        press(&mut p, vk::OEM_PLUS, 101);
        assert_eq!(p.composer.state().page, 1);
        assert!(
            p.model.compose.contains("[2/"),
            "compose={:?}",
            p.model.compose
        );
        press(&mut p, vk::OEM_MINUS, 102);
        assert_eq!(p.composer.state().page, 0);
        press(&mut p, vk::NEXT, 103);
        assert_eq!(p.composer.state().page, 1);
        press(&mut p, vk::PRIOR, 104);
        assert_eq!(p.composer.state().page, 0);
    }
}
