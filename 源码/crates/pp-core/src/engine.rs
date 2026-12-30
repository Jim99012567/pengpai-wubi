//! 输入引擎集成层（T1.11，开发文档 §5.1 / §5.5）。
//!
//! [`Engine`] 把「纯状态机 + 基础五笔索引 + 拼音词典 + 用户词库层」组装为可长期持有的对象，
//! 每次按键调用 [`Engine::process_key`] / [`Engine::process_event`]：
//!
//! 1. 经 [`step_with_layers`] 运行状态机：五笔/混输查询注入
//!    - [`LexiconBoost`]（用户加成，`CandidateBoost`）；
//!    - [`LexiconPinyin`]（基础拼音 + 用户拼音命中，`PinyinLookup`）；
//!    - `user: Some(&self.user)`（用户五笔命中按层并入五笔通道并参与 `auto_commit_unique4` 判定）。
//! 2. 提交后副作用：
//!    - **学习**：按键事件产生的候选选择（`commit.raw` 非空且 `text != raw`）在 `commit.raw` 的
//!      完整候选列表中找到被选候选 → 生成 [`LearnRequest`] 调用 [`UserLexicon::learn`]
//!      （五笔候选取候选全码；拼音候选自动编码并带拼音键；失焦/切中英/原码/标点上屏不学习）；
//!    - **自动造词**（`input.auto_phrase=true`）：连续 2–4 个五笔表单字在 `≤30s` 内上屏时，
//!      依次生成 2/3/4 字词（规则编码 + 主音拼音键、初始权重 1）→ [`UserLexicon::add_auto_phrase`]；
//!      多字词/标点/原码上屏、取消组合、失焦、切换中英、未消费按键、超时均重置连续串；
//!      已存在同文本+同码（active 或墓碑）跳过，不复活被删词。
//! 3. 副作用记录在 [`Engine::effects`]（`Learned` / `AutoPhrase{written}`）供 UI/测试/回放断言；
//!    词库错误记录在 [`Engine::last_error`]（不 panic、不阻塞输入）。
//!
//! `Engine` 不持有 OS 句柄；时间 `now`（Unix 秒）由调用方在每次事件注入，便于单测/回放/基准。

use crate::auto_phrase::{
    auto_encode_wubi, derive_pinyin_key, is_valid_pinyin_key, is_wubi_char, AutoPhrase,
    AutoPhraseTracker, AUTO_PHRASE_WEIGHT,
};
use crate::config::Config;
use crate::lexicon::{
    AutoPhraseRequest, LearnRequest, LexiconBoost, LexiconError, LexiconPinyin, NoLexicon,
    UserLayer, UserLexicon, WordState,
};
use crate::pinyin_query::PinyinLookup;
use crate::state_machine::{query_candidates, step_with_layers, InputEvent, State};
use crate::types::{Candidate, Commit, EngineOutput, KeyEvent};
use crate::wubi_query::WubiIndex;

/// 副作用日志上限：调用方长期未 `take_effects` 时仅保留最近 64 条，避免无界增长。
pub const MAX_EFFECTS_LOG: usize = 64;

/// 引擎副作用记录（每次成功/尝试的写入；调用方可 `take_effects` 消费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEffect {
    /// 一次候选选择学习请求（已由 `UserLexicon::learn` 成功写入）。
    Learned(LearnRequest),
    /// 一次自动造词尝试；`written=false` 表示已存在同文本+同码（active/墓碑）被跳过或词库拒绝。
    AutoPhrase {
        request: AutoPhraseRequest,
        written: bool,
    },
}

/// `predict_event` 结果缓存项（T4.4）：TSF 宿主每次按键先 `OnTestKeyDown`（predict）再
/// `OnKeyDown`（process），同一 `(revision, event, now)` 直接复用计算结果，避免同键查询两次。
struct PredCache {
    revision: u64,
    event: InputEvent,
    now: u64,
    state: State,
    output: EngineOutput,
}

/// 输入引擎（状态机 + 词典 + 用户层；`L` 默认 [`NoLexicon`] 用于纯基础词库/回放）。
pub struct Engine<'a, L: UserLexicon = NoLexicon> {
    cfg: Config,
    state: State,
    index: &'a WubiIndex<'a>,
    base_pinyin: Option<&'a dyn PinyinLookup>,
    user: L,
    auto_phrase: AutoPhraseTracker,
    effects: Vec<EngineEffect>,
    last_error: Option<LexiconError>,
    pred_cache: std::cell::RefCell<Option<PredCache>>,
    /// 任何可能影响计算结果的变更（process/状态·配置·用户层可变访问）都推进该版本号。
    revision: u64,
}

impl<'a, L: UserLexicon> Engine<'a, L> {
    /// 构造引擎（初始状态由 `State::new(&cfg)` 决定）。
    pub fn new(
        cfg: Config,
        index: &'a WubiIndex<'a>,
        base_pinyin: Option<&'a dyn PinyinLookup>,
        user: L,
    ) -> Self {
        let state = State::new(&cfg);
        Self {
            cfg,
            state,
            index,
            base_pinyin,
            user,
            auto_phrase: AutoPhraseTracker::new(),
            effects: Vec::new(),
            last_error: None,
            pred_cache: std::cell::RefCell::new(None),
            revision: 0,
        }
    }

    /// 替换初始状态（回放/恢复会话/单测强制中文态）。
    pub fn with_state(mut self, state: State) -> Self {
        self.state = state;
        self.bump_revision();
        self
    }

    /// 当前状态（缓冲/页/模式位；只读）。
    pub fn state(&self) -> &State {
        &self.state
    }

    /// 当前状态（可变；状态栏/模式同步等由上层直接改 `chinese/chinese_punct/full_width`）。
    pub fn state_mut(&mut self) -> &mut State {
        self.bump_revision();
        &mut self.state
    }

    /// 推进版本号并丢弃预测缓存（任何可能改变计算结果的 &mut 访问都应调用）。
    #[inline]
    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.pred_cache.borrow_mut().take();
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// 替换配置（下个事件起生效；不改写当前 `state` 的中/英/标点/全角位）。
    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
        self.bump_revision();
    }

    pub fn user(&self) -> &L {
        &self.user
    }

    pub fn user_mut(&mut self) -> &mut L {
        // T4.4：不无条件作废预测缓存（TSF 热路径每次按键都会借 user_mut 做跨进程同步/
        // 节流派发）；若调用方通过本方法改变了会影响候选结果的用户层状态，须显式调用
        // `invalidate_prediction()`（TSF `sync_user_before` 在检测到合并/收集变化时即调用）。
        &mut self.user
    }

    /// 显式作废 `predict_event` 复用缓存（外部经 `user_mut` 修改用户层后调用）。
    pub fn invalidate_prediction(&mut self) {
        self.bump_revision();
    }

    /// 尚未消费的副作用日志。
    pub fn effects(&self) -> &[EngineEffect] {
        &self.effects
    }

    /// 取走并清空副作用日志。
    pub fn take_effects(&mut self) -> Vec<EngineEffect> {
        std::mem::take(&mut self.effects)
    }

    pub fn clear_effects(&mut self) {
        self.effects.clear();
    }

    /// 最近一次词库写入错误（若发生）。
    pub fn last_error(&self) -> Option<&LexiconError> {
        self.last_error.as_ref()
    }

    /// 取走最近一次词库写入错误。
    pub fn take_error(&mut self) -> Option<LexiconError> {
        self.last_error.take()
    }

    /// 自动造词连续串跟踪器（只读；调试/测试）。
    pub fn auto_phrase_tracker(&self) -> &AutoPhraseTracker {
        &self.auto_phrase
    }

    /// 处理一次普通按键（[`KeyEvent`] 包成 `InputEvent::Key`；见 [`Engine::process_event`]）。
    pub fn process_key(&mut self, key: &KeyEvent, now: u64) -> EngineOutput {
        self.process_event(&InputEvent::Key(key.clone()), now)
    }

    /// 处理一个事件（按键/修饰键单按/失焦/模式切换），`now` 为 Unix 秒（学习时间戳与自动造词间隔）。
    pub fn process_event(&mut self, event: &InputEvent, now: u64) -> EngineOutput {
        let old_state = self.state.clone();
        let (new_state, mut output) = match self.take_prediction(event, now) {
            Some(pair) => pair,
            None => self.compute(event, now),
        };
        self.state = new_state;
        self.revision = self.revision.wrapping_add(1);

        if let Some(commit) = &output.commit {
            if matches!(event, InputEvent::Key(_)) {
                self.learn_commit(commit, now);
            }
        }

        if self.cfg.input.auto_phrase {
            match &output.commit {
                Some(commit) => {
                    if matches!(event, InputEvent::Key(_)) && is_single_wubi_char(&commit.text) {
                        if let Some(draft) = self.auto_phrase.on_commit(&commit.text, now) {
                            self.apply_auto_phrase(draft, now);
                        }
                    } else {
                        self.auto_phrase.reset();
                    }
                }
                None => {
                    if self.auto_phrase_break(event, &old_state, &output) {
                        self.auto_phrase.reset();
                    }
                }
            }
        } else if !self.auto_phrase.is_empty() {
            self.auto_phrase.reset();
        }
        // 繁体输出在全部学习/造词副作用之后应用：词库、动态调频与自动造词始终保存简体内部文本。
        crate::s2t::convert_output(&mut output);
        output
    }

    /// 只读预测：与 [`Engine::process_event`] 走完全相同的事件路径（同一 `state`/配置/词典/用户层），
    /// 但**不修改引擎状态、不写词库、不记副作用**。返回的 `consumed`/`commit`/`composition`/`candidates`
    /// 与对同一状态执行 `process_event` 的结果一致（T2.3 TSF 层 `OnTestKeyDown/Up` 与表驱动一致性测试用；
    /// 与真实处理共用判定，见 `predict_matches_process_and_is_pure`）。
    pub fn predict_event(&self, event: &InputEvent, now: u64) -> EngineOutput {
        let (state, raw_output) = self.compute(event, now);
        let mut ret = raw_output.clone();
        crate::s2t::convert_output(&mut ret);
        *self.pred_cache.borrow_mut() = Some(PredCache {
            revision: self.revision,
            event: event.clone(),
            now,
            state,
            output: raw_output,
        });
        ret
    }

    /// 取走与当前 `(revision, event, now)` 完全匹配的预测结果（由 `predict_event` 写入）。
    fn take_prediction(&mut self, event: &InputEvent, now: u64) -> Option<(State, EngineOutput)> {
        let mut slot = self.pred_cache.borrow_mut();
        let hit = matches!(
            slot.as_ref(),
            Some(c) if c.revision == self.revision && c.now == now && &c.event == event
        );
        if !hit {
            slot.take();
            return None;
        }
        slot.take().map(|c| (c.state, c.output))
    }

    /// [`Engine::predict_event`] 的按键便捷形式。
    pub fn predict_key(&self, key: &KeyEvent, now: u64) -> EngineOutput {
        self.predict_event(&InputEvent::Key(key.clone()), now)
    }

    fn push_effect(&mut self, effect: EngineEffect) {
        if self.effects.len() >= MAX_EFFECTS_LOG {
            self.effects.remove(0);
        }
        self.effects.push(effect);
    }

    /// 纯计算单步：注入用户层写入的 boost/pinyin/五笔命中，返回新状态与输出（不改 `self`）。
    fn compute(&self, event: &InputEvent, now: u64) -> (State, EngineOutput) {
        let boost =
            LexiconBoost::new(&self.user, now).with_dynamic_freq(self.cfg.input.dynamic_freq);
        let overlay = self
            .base_pinyin
            .map(|base| LexiconPinyin::new(base, &self.user));
        let pinyin: Option<&dyn PinyinLookup> = overlay.as_ref().map(|o| o as &dyn PinyinLookup);
        step_with_layers(
            &self.state,
            event,
            &self.cfg,
            self.index,
            &boost,
            pinyin,
            Some(UserLayer::new(&self.user, now)),
        )
    }

    /// 在 `commit.raw` 的完整候选列表中按文本查找被选候选。
    fn find_candidate(&self, raw: &str, text: &str, now: u64) -> Option<Candidate> {
        let boost =
            LexiconBoost::new(&self.user, now).with_dynamic_freq(self.cfg.input.dynamic_freq);
        let overlay = self
            .base_pinyin
            .map(|base| LexiconPinyin::new(base, &self.user));
        let pinyin: Option<&dyn PinyinLookup> = overlay.as_ref().map(|o| o as &dyn PinyinLookup);
        let cands = query_candidates(
            raw,
            &self.cfg,
            self.index,
            &boost,
            pinyin,
            Some(UserLayer::new(&self.user, now)),
        );
        cands.into_iter().find(|c| &*c.text == text)
    }

    /// 候选选择学习：仅处理「非原码」提交且能在 `commit.raw` 候选中找到被选文本（排除标点上屏等）。
    fn learn_commit(&mut self, commit: &Commit, now: u64) {
        if commit.raw.is_empty() || commit.text == commit.raw {
            return;
        }
        let Some(cand) = self.find_candidate(&commit.raw, &commit.text, now) else {
            return;
        };
        // 动态调频：记录本次候选上屏（近期输入排序；与用户词库学习独立）。
        self.user.record_recent(&commit.text, now);
        let req = build_learn_request(&cand, &commit.text, now);
        match self.user.learn(&req) {
            Ok(true) => self.push_effect(EngineEffect::Learned(req)),
            Ok(false) => {}
            Err(e) => self.last_error = Some(e),
        }
    }

    /// 自动造词写入（查重：active 或墓碑均跳过；不复活被删除词条）。
    fn apply_auto_phrase(&mut self, draft: AutoPhrase, now: u64) {
        let req = AutoPhraseRequest {
            text: draft.text,
            wubi_code: draft.wubi_code,
            pinyin_key: draft.pinyin_key,
            weight: AUTO_PHRASE_WEIGHT,
            now,
        };
        let written = match self.user.word_state(&req.text, &req.wubi_code) {
            WordState::Absent => match self.user.add_auto_phrase(&req) {
                Ok(w) => w,
                Err(e) => {
                    self.last_error = Some(e);
                    false
                }
            },
            WordState::Active | WordState::Tombstone => false,
        };
        self.push_effect(EngineEffect::AutoPhrase {
            request: req,
            written,
        });
    }

    /// 无提交事件是否打断自动造词连续串。
    fn auto_phrase_break(
        &self,
        event: &InputEvent,
        old_state: &State,
        output: &EngineOutput,
    ) -> bool {
        match event {
            InputEvent::Key(_) => {
                // 未消费（直通宿主）的按键，或组合被取消（旧组合非空 → 新缓冲为空）
                !output.consumed || (!old_state.buffer.is_empty() && self.state.buffer.is_empty())
            }
            InputEvent::FocusLost => true,
            InputEvent::ToggleChinese => true,
            InputEvent::ModifierTap(_) => old_state.chinese != self.state.chinese,
            InputEvent::TogglePunct
            | InputEvent::ToggleFullWidth
            | InputEvent::ToggleTraditional => false,
        }
    }
}

fn is_single_wubi_char(text: &str) -> bool {
    let mut it = text.chars();
    match (it.next(), it.next()) {
        (Some(ch), None) => is_wubi_char(ch),
        _ => false,
    }
}

/// 由被选候选生成学习请求（见模块文档学习口径）。
fn build_learn_request(cand: &Candidate, text: &str, now: u64) -> LearnRequest {
    let n = text.chars().count();
    let from_pinyin = cand.source.is_pinyin();
    // 候选自带的拼音键优先（完整全拼/单字音节；用户词条可能是特定读音），否则按单字主音推导。
    let cand_key = cand.pinyin.as_deref().filter(|k| {
        !k.is_empty()
            && is_valid_pinyin_key(k)
            && ((n == 1 && !k.contains('\'')) || (n > 1 && k.contains('\'')))
    });
    let pinyin_key = match cand_key {
        Some(k) => Some(k.to_string()),
        None => {
            let d = derive_pinyin_key(text);
            (!d.is_empty()).then_some(d)
        }
    };
    let wubi_code = if from_pinyin {
        auto_encode_wubi(text)
    } else {
        cand.wubi_code
            .as_ref()
            .map(|c| c.to_string())
            .or_else(|| auto_encode_wubi(text))
    };
    LearnRequest {
        text: text.to_string(),
        wubi_code,
        pinyin_key,
        from_pinyin,
        now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pinyin_query::{PinyinHit, PY_KIND_FULL};
    use crate::types::{vk, Source};
    use crate::InputEvent;
    use std::collections::BTreeMap;

    /// 测试用内存词库：条目表 + 写入日志；拼音 lookup 可选（无基础拼音时为空）。
    #[derive(Default)]
    struct MemLexicon {
        /// (text, code) → (pinyin, weight, flags)
        entries: BTreeMap<(String, String), (String, u32, u16)>,
        tombstones: BTreeMap<(String, String), ()>,
        /// 预设拼音命中：(kind, key) → Vec<PinyinHit>
        pinyin: BTreeMap<(u16, String), Vec<PinyinHit>>,
        learn_writes: usize,
        phrase_writes: usize,
    }

    impl MemLexicon {
        fn insert(&mut self, text: &str, code: &str, pinyin: &str, weight: u32, flags: u16) {
            self.tombstones
                .remove(&(text.to_string(), code.to_string()));
            self.entries.insert(
                (text.to_string(), code.to_string()),
                (pinyin.to_string(), weight, flags),
            );
        }

        fn tombstone(&mut self, text: &str, code: &str) {
            self.entries.remove(&(text.to_string(), code.to_string()));
            self.tombstones
                .insert((text.to_string(), code.to_string()), ());
        }
    }

    impl UserLexicon for MemLexicon {
        fn bonus(&self, text: &str, _now: u64) -> u32 {
            self.entries
                .iter()
                .filter(|((t, _), _)| t == text)
                .map(|(_, (_, w, _))| crate::user_bonus(*w, 0, 0))
                .max()
                .unwrap_or(0)
        }

        fn pinyin_hits(&self, key: &str, kind: u16, exact: bool, limit: usize) -> Vec<PinyinHit> {
            let mut out = Vec::new();
            for ((k, p), hits) in &self.pinyin {
                if *k != kind || if exact { p != key } else { !p.starts_with(key) } {
                    continue;
                }
                out.extend(hits.iter().cloned());
            }
            out.truncate(limit);
            out
        }

        fn wubi_hits(&self, input: &str, _now: u64, limit: usize) -> Vec<crate::UserWubiHit> {
            let mut out = Vec::new();
            for ((text, code), (pinyin, weight, flags)) in &self.entries {
                let code = code.as_str();
                if code.is_empty() || !code.starts_with(input) {
                    continue;
                }
                out.push(crate::UserWubiHit {
                    text: text.clone(),
                    wubi_code: code.to_string(),
                    pinyin_key: pinyin.clone(),
                    weight: *weight,
                    flags: *flags,
                    updated_at: 1,
                    bonus: crate::user_bonus(*weight, 1, 1000),
                    exact: code == input,
                });
            }
            out.sort_by(|a, b| b.bonus.cmp(&a.bonus).then_with(|| a.text.cmp(&b.text)));
            out.truncate(limit);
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
            self.learn_writes += 1;
            let key = (req.text.clone(), req.wubi_code.clone().unwrap_or_default());
            let prev = self.entries.get(&key).cloned();
            let (pinyin, weight) = match prev {
                Some((p, w, _)) => (
                    if req.pinyin_key.is_some() {
                        req.pinyin_key.clone().unwrap_or_default()
                    } else {
                        p
                    },
                    w + 1,
                ),
                None => (req.pinyin_key.clone().unwrap_or_default(), 1),
            };
            self.tombstones.remove(&key);
            self.entries.insert(key, (pinyin, weight, 1));
            Ok(true)
        }

        fn add_auto_phrase(&mut self, req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
            let key = (req.text.clone(), req.wubi_code.clone());
            if self.entries.contains_key(&key) || self.tombstones.contains_key(&key) {
                return Ok(false);
            }
            self.entries
                .insert(key, (req.pinyin_key.clone(), req.weight, 2));
            self.phrase_writes += 1;
            Ok(true)
        }
    }

    fn cfg_cn() -> Config {
        let mut c = Config::default();
        c.input.initial_mode = crate::InitialMode::Chinese;
        c
    }

    fn engine_with(mut user: MemLexicon, cfg: Config) -> Engine<'static, MemLexicon> {
        // 默认拼音：无基础词典但可注入 mock 用户拼音（pinyin lookup 走 None 时不生效）
        let _ = &mut user;
        Engine::new(cfg, WubiIndex::embedded(), None, user)
    }

    fn type_str(engine: &mut Engine<'_, MemLexicon>, s: &str, now: u64) -> Vec<EngineOutput> {
        let mut outs = Vec::new();
        for ch in s.chars() {
            let k = if ch == ' ' {
                KeyEvent::key(vk::SPACE)
            } else {
                KeyEvent::char(ch)
            };
            outs.push(engine.process_key(&k, now));
        }
        outs
    }

    fn text_of(outs: &[EngineOutput]) -> String {
        outs.iter()
            .filter_map(|o| o.commit.as_ref())
            .map(|c| c.text.as_ref())
            .collect()
    }

    #[test]
    fn wubi_selection_learns_candidate_code_and_pinyin() {
        let mut e = engine_with(MemLexicon::default(), cfg_cn());
        // wqin 四码唯一自动上屏「您」
        let outs = type_str(&mut e, "wqin", 100);
        assert_eq!(text_of(&outs), "您");
        let effects = e.take_effects();
        assert_eq!(effects.len(), 1);
        match &effects[0] {
            EngineEffect::Learned(req) => {
                assert_eq!(req.text, "您");
                assert_eq!(req.wubi_code.as_deref(), Some("wqin"));
                assert_eq!(req.pinyin_key.as_deref(), Some("nin"));
                assert!(!req.from_pinyin);
                assert_eq!(req.now, 100);
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        assert_eq!(e.user().learn_writes, 1);
        let ent = e.user().entries.get(&("您".into(), "wqin".into())).unwrap();
        assert_eq!((ent.1, ent.2), (1, 1));
    }

    #[test]
    fn raw_commit_and_punct_do_not_learn() {
        let mut e = engine_with(MemLexicon::default(), cfg_cn());
        // Tab 上屏原码
        let mut k = KeyEvent::char('w');
        e.process_key(&k, 100);
        k = KeyEvent::char('q');
        e.process_key(&k, 100);
        let out = e.process_key(&KeyEvent::key(vk::TAB), 100);
        assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "wq");
        assert!(e.effects().is_empty());
        // 组合中标点自动上屏（文本 = 候选+标点，找不到同名候选 → 不学习）
        let mut k = KeyEvent::char('w');
        e.process_key(&k, 100);
        k = KeyEvent::char('q');
        e.process_key(&k, 100);
        let out = e.process_key(&KeyEvent::char(','), 100);
        assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "你，");
        assert!(e.effects().is_empty());
        // 空格无候选（空码）原码上屏不学习
        let mut c2 = cfg_cn();
        c2.input.z_wildcard = false;
        let mut e2 = engine_with(MemLexicon::default(), c2);
        let outs = type_str(&mut e2, "zzz", 100);
        assert!(text_of(&outs).is_empty());
        assert!(e2.effects().is_empty());
        // Esc/Enter 取消不产生效果
        let _ = type_str(&mut e, "wq", 100);
        e.process_key(&KeyEvent::key(vk::ESCAPE), 100);
        assert!(e.effects().is_empty());
    }

    #[test]
    fn user_wubi_word_auto_commits_and_blocks_base_unique4() {
        let mut user = MemLexicon::default();
        user.insert("鹏派五笔", "eigt", "peng'pai'wu'bi", 1, 0);
        let mut e = engine_with(user, cfg_cn());
        let outs = type_str(&mut e, "eigt", 100);
        assert_eq!(text_of(&outs), "鹏派五笔");
        // 第 4 键自动上屏 + 学习（用户词权重 1 → 2）
        let last = outs.last().unwrap();
        assert_eq!(last.commit.as_ref().unwrap().raw.as_ref(), "eigt");
        let req = match &e.take_effects()[0] {
            EngineEffect::Learned(r) => r.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(req.text, "鹏派五笔");
        assert_eq!(req.wubi_code.as_deref(), Some("eigt"));
        assert_eq!(req.pinyin_key.as_deref(), Some("peng'pai'wu'bi"));
        assert!(!req.from_pinyin);
        assert_eq!(e.user().entries[&("鹏派五笔".into(), "eigt".into())].1, 2);

        // 用户词与基础唯一四码同码（wqin→您）：available 变 2 → 不再自动上屏，空格才提交
        let mut user = MemLexicon::default();
        user.insert("测试", "wqin", "ce'shi", 1, 0);
        let mut e = engine_with(user, cfg_cn());
        let outs = type_str(&mut e, "wqin", 100);
        assert!(text_of(&outs).is_empty(), "available=2 不应自动上屏");
        let out = e.process_key(&KeyEvent::key(vk::SPACE), 100);
        assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "您");
    }

    #[test]
    fn auto_phrase_2_3_4_duplicate_and_tombstone() {
        let mut user = MemLexicon::default();
        user.insert("你好中国", "wvkl", "ni'hao'zhong'guo", 1, 0);
        user.tombstone("你好中", "wvkh");
        let mut cfg = cfg_cn();
        cfg.input.auto_phrase = true;
        let mut e = engine_with(user, cfg);
        // 你(wq) 好(vb) 中(kh... 用 k) 国(l) — 用简码/全码都可，空格提交
        for (code, at) in [("wq ", 100), ("vb ", 110), ("k ", 120), ("l ", 130)] {
            let outs = type_str(&mut e, code, at);
            assert_eq!(outs.len(), code.len());
        }
        let effects = e.take_effects();
        let phrases: Vec<_> = effects
            .iter()
            .filter_map(|ef| match ef {
                EngineEffect::AutoPhrase { request, written } => {
                    Some((request.text.as_str(), request.wubi_code.as_str(), *written))
                }
                EngineEffect::Learned(_) => None,
            })
            .collect();
        assert_eq!(
            phrases,
            vec![
                ("你好", "wqvb", true),
                ("你好中", "wvkh", false),   // 墓碑 → 跳过不复活
                ("你好中国", "wvkl", false), // 已存在 active → 跳过
            ]
        );
        assert!(e
            .user()
            .entries
            .contains_key(&("你好".into(), "wqvb".into())));
        assert!(e
            .user()
            .tombstones
            .contains_key(&("你好中".into(), "wvkh".into())));
        let ent = e
            .user()
            .entries
            .get(&("你好".into(), "wqvb".into()))
            .unwrap();
        assert_eq!(ent.0, "ni'hao");
        assert_eq!(ent.1, 1);
        assert_eq!(ent.2, 2);
    }

    #[test]
    fn auto_phrase_interval_focus_punct_and_mode_resets() {
        // 关闭时完全不产生造词
        let mut e = engine_with(MemLexicon::default(), cfg_cn());
        type_str(&mut e, "wq vb ", 100);
        assert!(e
            .take_effects()
            .iter()
            .all(|ef| !matches!(ef, EngineEffect::AutoPhrase { .. })));

        let mut cfg = cfg_cn();
        cfg.input.auto_phrase = true;
        let mut e = engine_with(MemLexicon::default(), cfg.clone());
        // 超时：你@100, 好@131 → 不造词；中@200, 国@210 → 中国
        type_str(&mut e, "wq ", 100);
        type_str(&mut e, "vb ", 131);
        assert!(e
            .take_effects()
            .iter()
            .all(|ef| !matches!(ef, EngineEffect::AutoPhrase { .. })));
        type_str(&mut e, "k ", 200);
        type_str(&mut e, "l ", 210);
        let ph: Vec<_> = e
            .take_effects()
            .into_iter()
            .filter_map(|ef| match ef {
                EngineEffect::AutoPhrase { request, .. } => Some(request.text),
                _ => None,
            })
            .collect();
        assert_eq!(ph, vec!["中国"]);

        // 失焦重置：你@300, FocusLost(空闲), 好@310 → 无造词
        type_str(&mut e, "wq ", 300);
        e.process_event(&InputEvent::FocusLost, 305);
        type_str(&mut e, "vb ", 310);
        assert!(e
            .take_effects()
            .iter()
            .all(|ef| !matches!(ef, EngineEffect::AutoPhrase { .. })));

        // 标点重置：你@400, 逗号@405, 好@410 → 无造词（逗号提交「，」）
        type_str(&mut e, "wq ", 400);
        let out = e.process_key(&KeyEvent::char(','), 405);
        assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "，");
        type_str(&mut e, "vb ", 410);
        assert!(e
            .take_effects()
            .iter()
            .all(|ef| !matches!(ef, EngineEffect::AutoPhrase { .. })));

        // 切中英重置：你@500, Ctrl 单按切英文, 切回中文, 好@510 → 无造词
        type_str(&mut e, "wq ", 500);
        e.process_event(&InputEvent::ModifierTap(crate::ModifierKey::CtrlLeft), 505);
        e.process_event(&InputEvent::ModifierTap(crate::ModifierKey::CtrlLeft), 506);
        type_str(&mut e, "vb ", 510);
        assert!(e
            .take_effects()
            .iter()
            .all(|ef| !matches!(ef, EngineEffect::AutoPhrase { .. })));

        // 取消重置：你@600, 输入 wq + Esc, 好@610 → 无造词
        type_str(&mut e, "wq ", 600);
        type_str(&mut e, "wq", 605);
        e.process_key(&KeyEvent::key(vk::ESCAPE), 606);
        type_str(&mut e, "vb ", 610);
        assert!(e
            .take_effects()
            .iter()
            .all(|ef| !matches!(ef, EngineEffect::AutoPhrase { .. })));
    }

    #[test]
    fn pinyin_candidate_learning_via_query_candidates() {
        // 自定义拼音 lookup：5 字符输入 "nihao"（纯拼音通道）→ 全拼键 ni'hao → 你好。
        struct TwoPinyin;
        impl PinyinLookup for TwoPinyin {
            fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
                let mut v = Vec::new();
                if kind == PY_KIND_FULL && key == "ni'hao" {
                    v.push(PinyinHit {
                        text: "你好".into(),
                        key: "ni'hao".into(),
                        kind,
                        flags: 1,
                        weight: 500,
                    });
                }
                v.truncate(limit);
                v
            }
            fn prefix(&self, _p: &str, _k: u16, _l: usize) -> Vec<PinyinHit> {
                Vec::new()
            }
        }
        let lookup2 = TwoPinyin;
        let mut cfg2 = cfg_cn();
        cfg2.input.mixed_pinyin = true;
        let mut e2 = Engine::new(
            cfg2,
            WubiIndex::embedded(),
            Some(&lookup2),
            MemLexicon::default(),
        );
        // nihao 长度 5 → 只走拼音通道；空格提交 你好
        let outs = type_str_raw(&mut e2, "nihao ", 300);
        assert_eq!(text_of(&outs), "你好");
        let effects = e2.take_effects();
        assert_eq!(effects.len(), 1);
        match &effects[0] {
            EngineEffect::Learned(req) => {
                assert_eq!(req.text, "你好");
                assert_eq!(req.pinyin_key.as_deref(), Some("ni'hao"));
                assert_eq!(req.wubi_code.as_deref(), Some("wqvb"));
                assert!(req.from_pinyin);
                assert_eq!(req.now, 300);
            }
            other => panic!("{other:?}"),
        }
        let ent = e2
            .user()
            .entries
            .get(&("你好".into(), "wqvb".into()))
            .unwrap();
        assert_eq!((ent.0.as_str(), ent.1), ("ni'hao", 1));
    }

    /// 独立于 MemLexicon 的按键串（Engine 泛型 L 不同）。
    fn type_str_raw<L: UserLexicon>(
        engine: &mut Engine<'_, L>,
        s: &str,
        now: u64,
    ) -> Vec<EngineOutput> {
        let mut outs = Vec::new();
        for ch in s.chars() {
            let k = if ch == ' ' {
                KeyEvent::key(vk::SPACE)
            } else {
                KeyEvent::char(ch)
            };
            outs.push(engine.process_key(&k, now));
        }
        outs
    }

    #[test]
    fn effects_log_is_bounded() {
        let mut e = engine_with(MemLexicon::default(), cfg_cn());
        for i in 0..70u64 {
            let outs = type_str(&mut e, "wqin", 1000 + i);
            assert_eq!(text_of(&outs), "您");
        }
        assert_eq!(e.effects().len(), MAX_EFFECTS_LOG);
        let effs = e.take_effects();
        assert!((64..=70).contains(&effs.len()));
        assert_eq!(effs.len(), 64);
        match effs.last().unwrap() {
            EngineEffect::Learned(r) => assert_eq!(r.now, 1069),
            other => panic!("{other:?}"),
        }
        assert!(e.effects().is_empty());
    }

    #[test]
    fn build_learn_request_picks_key_by_source() {
        // 五笔单字候选：全码 + 主音
        let c = Candidate::new("行", Source::WubiFull).with_wubi_code("tfhh");
        let r = build_learn_request(&c, "行", 1);
        assert_eq!(r.wubi_code.as_deref(), Some("tfhh"));
        assert_eq!(r.pinyin_key.as_deref(), Some("xing"));
        assert!(!r.from_pinyin);
        // 拼音单字候选：候选带 hang → 保留多音读音；自动编码 tfhh
        let c = Candidate::new("行", Source::PinyinFull).with_pinyin("hang");
        let r = build_learn_request(&c, "行", 1);
        assert_eq!(r.pinyin_key.as_deref(), Some("hang"));
        assert_eq!(r.wubi_code.as_deref(), Some("tfhh"));
        assert!(r.from_pinyin);
        // 拼音简拼候选（key=nh 非全拼）→ 回退主音推导 ni'hao；自动编码 wqvb
        let c = Candidate::new("你好", Source::PinyinMixed).with_pinyin("nh");
        let r = build_learn_request(&c, "你好", 1);
        assert_eq!(r.pinyin_key.as_deref(), Some("ni'hao"));
        assert_eq!(r.wubi_code.as_deref(), Some("wqvb"));
        // 拼音候选无法自动编码（含非五笔字）→ wubi_code None
        let c = Candidate::new("你好★", Source::PinyinFull).with_pinyin("ni'hao");
        let r = build_learn_request(&c, "你好★", 1);
        assert_eq!(r.wubi_code, None);
        assert_eq!(r.pinyin_key.as_deref(), Some("ni'hao"));
        // 用户五笔候选带自定义拼音与码
        let c = Candidate::new("银行", Source::User)
            .with_wubi_code("qvey")
            .with_pinyin("yin'hang");
        let r = build_learn_request(&c, "银行", 1);
        assert_eq!(r.wubi_code.as_deref(), Some("qvey"));
        assert_eq!(r.pinyin_key.as_deref(), Some("yin'hang"));
    }

    #[test]
    fn user_hit_merge_affects_mixed_candidates_and_query_candidates() {
        // 基础拼音 + 用户五笔词同时存在
        struct BasePinyin;
        impl PinyinLookup for BasePinyin {
            fn exact(&self, _k: &str, _kind: u16, _l: usize) -> Vec<PinyinHit> {
                Vec::new()
            }
            fn prefix(&self, _p: &str, _k: u16, _l: usize) -> Vec<PinyinHit> {
                Vec::new()
            }
        }
        let base = BasePinyin;
        let mut user = MemLexicon::default();
        user.insert("鹏派五笔", "eigt", "peng'pai'wu'bi", 3, 0);
        let mut cfg = cfg_cn();
        cfg.input.mixed_pinyin = true;
        let mut e = Engine::new(cfg, WubiIndex::embedded(), Some(&base), user);
        let outs = type_str(&mut e, "eig", 100);
        let last = outs.last().unwrap();
        let texts: Vec<&str> = last
            .candidates
            .items
            .iter()
            .map(|c| c.text.as_ref())
            .collect();
        assert!(texts.contains(&"鹏派五笔"), "{texts:?}");
        let cand = last
            .candidates
            .items
            .iter()
            .find(|c| &*c.text == "鹏派五笔")
            .unwrap();
        assert_eq!(cand.source, Source::User);
        assert_eq!(cand.wubi_code.as_deref(), Some("eigt"));
        assert_eq!(cand.pinyin.as_deref(), Some("peng'pai'wu'bi"));
        // 查询辅助函数与状态机一致
        let boost = LexiconBoost::new(e.user(), 100);
        let overlay = LexiconPinyin::new(&base, e.user());
        let all = query_candidates(
            "eig",
            e.config(),
            WubiIndex::embedded(),
            &boost,
            Some(&overlay),
            Some(UserLayer::new(e.user(), 100)),
        );
        assert!(all.iter().any(|c| &*c.text == "鹏派五笔"));
    }

    #[test]
    fn predict_matches_process_and_is_pure() {
        // 覆盖：字母入缓冲、标点自动上屏、数字选词、翻页、退格、取消、交卷；
        // 每一步 predict_event 与随后 process_event 的输出逐字段相等，且 predict 不改状态。
        let cfg = cfg_cn();
        let mut e = Engine::new(cfg, WubiIndex::embedded(), None, MemLexicon::default());
        let now = 100;
        let events = [
            InputEvent::Key(KeyEvent::char('w')),
            InputEvent::Key(KeyEvent::char('q')),
            InputEvent::Key(KeyEvent::char('=')),
            InputEvent::Key(KeyEvent::char('2')),
            InputEvent::Key(KeyEvent::char('a')),
            InputEvent::Key(KeyEvent::char('b')),
            InputEvent::Key(KeyEvent::key(vk::BACK)),
            InputEvent::Key(KeyEvent::char(',')),
            InputEvent::Key(KeyEvent::key(vk::ESCAPE)),
            InputEvent::ModifierTap(crate::ModifierKey::CtrlLeft),
            InputEvent::ToggleFullWidth,
            InputEvent::FocusLost,
        ];
        for ev in &events {
            let st_before = e.state().clone();
            let predicted = e.predict_event(ev, now);
            assert_eq!(e.state(), &st_before, "predict_event 不应修改状态: {ev:?}");
            let actual = e.process_event(ev, now);
            assert_eq!(predicted, actual, "predict 与 process 输出不一致: {ev:?}");
        }
        // 简化断言：直到选词前预测到提交
        let mut e2 = Engine::new(cfg_cn(), WubiIndex::embedded(), None, MemLexicon::default());
        e2.process_event(&InputEvent::Key(KeyEvent::char('w')), now);
        e2.process_event(&InputEvent::Key(KeyEvent::char('q')), now);
        let p = e2.predict_key(&KeyEvent::char(' '), now);
        assert!(p.consumed);
        assert_eq!(p.commit.as_ref().map(|c| &*c.text), Some("你"));
        // 猜中的位置/状态未变，再真正处理得到同一提交
        let a = e2.process_key(&KeyEvent::char(' '), now);
        assert_eq!(a, p);
    }

    #[test]
    fn traditional_output_converts_candidates_and_commit_but_learns_simplified() {
        let mut c = cfg_cn();
        c.input.traditional = true;
        let mut e = engine_with(MemLexicon::default(), c);
        let out_l = e.process_key(&KeyEvent::char('l'), 100);
        assert_eq!(
            out_l.candidates.items.first().map(|c| c.text.as_ref()),
            Some("國")
        );
        assert!(out_l.mode.traditional);
        let out_space = e.process_key(&KeyEvent::key(vk::SPACE), 101);
        let commit = out_space.commit.as_ref().expect("l+space 应上屏");
        assert_eq!(commit.text.as_ref(), "國");
        assert_eq!(commit.raw.as_ref(), "l");
        assert!(e
            .user()
            .entries
            .contains_key(&("国".to_string(), "lgyi".to_string())));
        let req = match &e.take_effects()[0] {
            EngineEffect::Learned(r) => r.clone(),
            other => panic!("unexpected effect: {other:?}"),
        };
        assert_eq!(req.text, "国");
    }

    #[test]
    fn traditional_chord_toggles_candidates_and_commit_back() {
        let mut e = engine_with(MemLexicon::default(), cfg_cn());
        let out = e.process_key(&KeyEvent::char('l'), 100);
        assert_eq!(
            out.candidates.items.first().map(|c| c.text.as_ref()),
            Some("国")
        );
        let chord = KeyEvent::new(
            None,
            vk::KEY_A + 5,
            crate::types::Modifiers {
                ctrl: true,
                shift: true,
                ..crate::types::Modifiers::NONE
            },
            false,
        );
        let toggled = e.process_key(&chord, 101);
        assert!(toggled.consumed && toggled.mode.traditional);
        assert_eq!(
            toggled.candidates.items.first().map(|c| c.text.as_ref()),
            Some("國")
        );
        assert_eq!(toggled.composition.as_ref().unwrap().text, "l");
        let committed = e.process_key(&KeyEvent::key(vk::SPACE), 102);
        assert_eq!(committed.commit.as_ref().unwrap().text.as_ref(), "國");
        let back = e.process_key(&chord, 103);
        assert!(back.consumed && !back.mode.traditional);
        e.process_key(&KeyEvent::char('l'), 104);
        let simp = e.process_key(&KeyEvent::key(vk::SPACE), 105);
        assert_eq!(simp.commit.as_ref().unwrap().text.as_ref(), "国");
    }

    #[test]
    fn traditional_phrase_conversion_keeps_auto_commit_and_learning_simplified() {
        let mut user = MemLexicon::default();
        user.insert("头发", "abcd", "tou'fa", 1, 0);
        let mut c = cfg_cn();
        c.input.traditional = true;
        let mut e = engine_with(user, c);
        let outs = type_str(&mut e, "abcd", 100);
        assert_eq!(text_of(&outs), "頭髮");
        let req = match &e.take_effects()[0] {
            EngineEffect::Learned(r) => r.clone(),
            other => panic!("unexpected effect: {other:?}"),
        };
        assert_eq!(req.text, "头发");
        assert!(e
            .user()
            .entries
            .contains_key(&("头发".to_string(), "abcd".to_string())));
    }
}
