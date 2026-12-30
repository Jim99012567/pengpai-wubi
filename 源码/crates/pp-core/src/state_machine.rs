//! 五笔输入状态机（T1.5，动态部分）。
//!
//! 纯函数式：`step(state, event, cfg) -> (new_state, EngineOutput)`——不持 OS 句柄、无全局状态、
//! 无内部可变性；相同 `(state, event, cfg, 字典)` 必得相同输出（回放快照/单测直接比较）。
//!
//! 状态与事件（开发文档 §5.4 / §4.4）：
//! - 状态：[`State`]（`buffer` 非空即组合中；`page/chinese/chinese_punct/full_width/traditional/last_digit`）。
//! - 事件：[`InputEvent`]——`Key(KeyEvent)`（字母/数字/控制键/标点）、`ModifierTap`（Ctrl/Shift 单按）、
//!   `FocusLost`（失焦）、`ToggleChinese/TogglePunct/ToggleFullWidth`（状态栏/外部）。
//!
//! 键行为（默认配置）：
//!
//! | 键 | 空闲（中文态） | 组合中 |
//! |---|---|---|
//! | `a`–`z` | 开始组合 | 入缓冲（纯五笔 ≤ 4；混输 ≤ 32；4 码满见下） |
//! | `1`–`9` | 直通宿主（记 `last_digit`，供「数字后 。→. 」） | 选当前页第 N 个候选并上屏；超出当前页条数/`0` → **不吞**，交宿主（§4.4） |
//! | `;` / `'` | 中文标点 `；` / `‘’` | 第二 / 第三候选；混输下 `'` 优先作音节分隔（当前末段是完整音节且可入缓冲时进缓冲，否则回退第三候选；见 `can_insert_apostrophe`） |
//! | `-` / `=`（可配） / PgUp / PgDn | 标点/直通 | 上/下一页（`keys.page_prev/page_next`；PgUp/PgDn 固定备用） |
//! | 空格 | 直通（全角态中文模式输出 U+3000） | 上屏当前页首选；无候选上屏原码 |
//! | 回车 | 直通 | `enter_action=cancel`（默认）取消；`commit_raw` 上屏原码 |
//! | Esc | 直通 | 取消（清缓冲，不上屏） |
//! | 退格 | 直通（清 `last_digit`） | 删最后一码；删空即结束组合 |
//! | Tab | 直通 | 上屏原码（§4.4） |
//! | 标点 | 中文标点态按 [`crate::punct`] 映射上屏（全角态转全角）；英文标点态直通 | `punct_auto_commit`（默认开）：上屏当前页首选（无候选原码）+ 标点；关闭时取消组合仅上屏标点 |
//! | Ctrl/Alt/Win 组合 | `keys.toggle_punct`（默认 `Ctrl+.`）切中英标点、`keys.toggle_traditional`（默认 `Ctrl+Shift+F`）切简繁输出；其余一律 Pass | 同左 |
//! | Ctrl/Shift 单按 | `input.toggle_mode_key`（默认 `ctrl_left`）切中/英；中→英时组合中先提交（不丢字） | 同左 |
//! | 失焦 `FocusLost` | Pass | 提交当前页首选（无候选原码）结束组合（§4.5，不丢字） |
//!
//! 与既有配置开关的对应（§5.6）：
//! - `input.auto_commit_unique4`（默认 true）：输入到第 4 码且**无 Z 通配**、候选恰好 1 条时立即上屏；
//! - `input.beep_on_invalid`（默认 true）：空码/`z` 溢流/缓冲已满/二三候选缺位时 `EngineOutput.beep = true`；
//! - `input.cancel_on_empty`（默认 false）：产生空码且没有更长可续写编码时，若为 true 立即清缓冲结束组合（仍蜂鸣）；
//!   仍是合法五笔前缀/拼音续写前缀（如 `esm` → `esmq`）时保留缓冲，避免吞掉后续按键；
//! - `input.fifth_commits_first` / `input.auto_commit_first4`（默认 false）：缓冲已满 4 码时，任一开启则
//!   上屏当前页首选并以新字母开启新组合（连打首选上屏；四码非唯一时先展示候选可选，不立即提交）；
//! - `input.punct_auto_commit` / `input.punct_auto_pair` / `input.digit_period_as_dot` / `input.chinese_punct` / `input.full_width`：见 [`crate::punct`]；
//! - `keys.page_prev` / `keys.page_next`（默认 `-` / `=`；可配 `,` `.` `[` `]` `Tab` `PgUp` `PgDn` 等）；
//! - `input.toggle_mode_key`（`ctrl_left` | `shift_single` | `shift_left` | `off`）；
//! - `input.initial_mode`（默认 `english`，D2）。
//!
//! T1.8 混输（拼音通道，§5.3）：`step`/`step_with`（未注入拼音词典）保持纯五笔行为（缓冲上限 4）；
//! 注入 [`PinyinLookup`] 且 `input.mixed_pinyin=true` 时进入混输模式：
//! - 缓冲上限 32，`'` 作音节分隔（仅当当前末段是完整音节时入缓冲；否则回退第三候选，见 `handle_punct`）；
//! - 含 `'` 或长度 >4 只走拼音通道；1–4 位 `a`–`z` 先取五笔候选，再把拼音候选按文本去重后整体追加；
//! - `auto_commit_unique4` 按五笔通道判定（4 码唯一无 Z 立即上屏；但若拼音候选含更长全拼键、
//!   还能继续打成长拼音词如 fuga→fu'gai，则不提前提交）；
//! - 无任何候选（五笔+拼音）才蜂鸣/按 `cancel_on_empty` 清缓冲。

use crate::config::{Config, EnterAction, InitialMode, ToggleModeKey};
use crate::lexicon::{UserLayer, RECENT_SCOPE_MIXED, RECENT_SCOPE_WUBI, USER_WUBI_HIT_LIMIT};
use crate::pinyin::SyllableTable;
use crate::pinyin_query::{
    merge_mixed_candidates, pinyin_has_longer_continuation, query_mixed, MixedQuery, PinyinLookup,
};
use crate::punct::{self, PunctOptions, PunctOut};
use crate::types::{
    vk, Candidate, CandidatePage, Commit, Composition, EngineOutput, KeyEvent, ModeFlags, Modifiers,
};
use crate::wubi_query::{
    merge_user_wubi_hits_with_boost, CandidateBoost, NoBoost, QueryOptions, WubiIndex,
    WubiQueryResult,
};

/// 混输缓冲最大长度（字符数，含 `'`；纯五笔模式仍按 [`WUBI_CODE_LEN`]=4 限制）。
pub const MAX_BUFFER_LEN: usize = 32;
/// 五笔码最大长度（4）。
pub const WUBI_CODE_LEN: usize = 4;

/// 组合中的第二候选键（默认「二三候选：分号单引号」，首版固定）。
pub const CAND2_KEY: char = ';';
/// 组合中的第三候选键。
pub const CAND3_KEY: char = '\'';

/// 状态机状态（不可变值；`step` 返回新状态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// 组合缓冲（小写 `a`–`z` 与混输音节分隔 `'`；空串 = `Idle`）。
    pub buffer: String,
    /// 当前候选页（0 起；缓冲变化时归零，越界由渲染时钳制）。
    pub page: usize,
    /// 中文态（false = 英文直通）。
    pub chinese: bool,
    /// 中文标点态。
    pub chinese_punct: bool,
    /// 全角态。
    pub full_width: bool,
    /// 简转繁模式位（候选文本与上屏的繁体转换在 `Engine` 输出层按此位应用）。
    pub traditional: bool,
    /// 上一个直通/上屏的字符是 ASCII 数字（`input.digit_period_as_dot` 判定用）。
    pub last_digit: bool,
}

impl State {
    /// 按配置初值构造空闲状态（`input.initial_mode` / `chinese_punct` / `full_width` / `traditional`）。
    pub fn new(cfg: &Config) -> Self {
        Self {
            buffer: String::new(),
            page: 0,
            chinese: matches!(cfg.input.initial_mode, InitialMode::Chinese),
            chinese_punct: cfg.input.chinese_punct,
            full_width: cfg.input.full_width,
            traditional: cfg.input.traditional,
            last_digit: false,
        }
    }

    /// 显式指定中/英态（单测/上层恢复状态用）。
    pub fn with_chinese(mut self, chinese: bool) -> Self {
        self.chinese = chinese;
        self
    }

    /// 是否正在组合（缓冲非空）。
    pub fn is_composing(&self) -> bool {
        !self.buffer.is_empty()
    }

    /// 当前模式位快照（给 `EngineOutput.mode` / 状态栏用）。
    pub fn mode_flags(&self, cfg: &Config) -> ModeFlags {
        ModeFlags {
            chinese: self.chinese,
            mixed_pinyin: cfg.input.mixed_pinyin,
            chinese_punct: self.chinese_punct,
            full_width: self.full_width,
            traditional: self.traditional,
            temp_pinyin: false,
        }
    }
}

/// 修饰键单按（按下并松开、期间没有按其它键；由 TSF 层识别后合成）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModifierKey {
    CtrlLeft,
    CtrlRight,
    ShiftLeft,
    ShiftRight,
}

/// 状态机事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// 普通按键（down；含字符键、控制键、标点）。
    Key(KeyEvent),
    /// 修饰键单按（中/英切换判定）。
    ModifierTap(ModifierKey),
    /// 失焦 / 宿主结束组合：组合中提交当前页首选（无候选原码）并结束（§4.5）。
    FocusLost,
    /// 外部切换中/英（状态栏按钮等；等价于匹配的修饰键单按）。
    ToggleChinese,
    /// 外部切换中英标点（`Ctrl+.` 弦在 `Key` 里也会触发同一转换）。
    TogglePunct,
    /// 外部切换全/半角（状态栏/`Shift+Space` 由上层转此事件）。
    ToggleFullWidth,
    /// 外部切换简繁输出（`keys.toggle_traditional` 弦在 `Key` 里也会触发同一转换）。
    ToggleTraditional,
}

impl From<KeyEvent> for InputEvent {
    fn from(k: KeyEvent) -> Self {
        InputEvent::Key(k)
    }
}

/// 纯函数单步：`(state, event, cfg) -> (new_state, EngineOutput)`（用内嵌字表、无加成）。
pub fn step(state: &State, event: &InputEvent, cfg: &Config) -> (State, EngineOutput) {
    step_with(state, event, cfg, WubiIndex::embedded(), &NoBoost)
}

/// 同 [`step`]，可注入五笔字典索引与候选加成（T1.9 用户权重 / 最近上屏加成用）；纯五笔。
pub fn step_with(
    state: &State,
    event: &InputEvent,
    cfg: &Config,
    index: &WubiIndex<'_>,
    boost: &dyn CandidateBoost,
) -> (State, EngineOutput) {
    step_with_dicts(state, event, cfg, index, boost, None)
}

/// 同 [`step_with`]，可额外注入拼音词典（`Some` 且 `input.mixed_pinyin=true` → 混输；`None` → 纯五笔）。
pub fn step_with_dicts(
    state: &State,
    event: &InputEvent,
    cfg: &Config,
    index: &WubiIndex<'_>,
    boost: &dyn CandidateBoost,
    pinyin: Option<&dyn PinyinLookup>,
) -> (State, EngineOutput) {
    step_with_layers(state, event, cfg, index, boost, pinyin, None)
}

/// 同 [`step_with_dicts`]，额外注入用户词库层（T1.11 `Engine` 使用）：
/// - 用户五笔命中按层并入五笔通道（[`merge_user_wubi_hits`]），参与排序、`available` 与
///   `auto_commit_unique4` 判定；混输时并入五笔通道后重新与拼音通道去重拼接（总上限不变）；
/// - `now` 用于用户加成/最近使用分档；`user=None` 时行为与 [`step_with_dicts`] 完全一致。
pub fn step_with_layers(
    state: &State,
    event: &InputEvent,
    cfg: &Config,
    index: &WubiIndex<'_>,
    boost: &dyn CandidateBoost,
    pinyin: Option<&dyn PinyinLookup>,
    user: Option<UserLayer<'_>>,
) -> (State, EngineOutput) {
    let cx = Ctx {
        cfg,
        index,
        boost,
        pinyin,
        user,
    };
    match event {
        InputEvent::Key(k) => step_key(state, k, &cx),
        InputEvent::ModifierTap(m) => step_tap(state, *m, &cx),
        InputEvent::FocusLost => step_focus_lost(state, &cx),
        InputEvent::ToggleChinese => toggle_chinese(state, &cx),
        InputEvent::TogglePunct => toggle_flag(state, &cx, |s| &mut s.chinese_punct),
        InputEvent::ToggleFullWidth => toggle_flag(state, &cx, |s| &mut s.full_width),
        InputEvent::ToggleTraditional => toggle_flag(state, &cx, |s| &mut s.traditional),
    }
}

/// 查询某缓冲的完整候选列表（与状态机内部同一查询实现；供 `Engine` 学习识别与上层复用）。
/// 空缓冲/非法输入返回空列表。
pub fn query_candidates(
    buffer: &str,
    cfg: &Config,
    index: &WubiIndex<'_>,
    boost: &dyn CandidateBoost,
    pinyin: Option<&dyn PinyinLookup>,
    user: Option<UserLayer<'_>>,
) -> Vec<Candidate> {
    let cx = Ctx {
        cfg,
        index,
        boost,
        pinyin,
        user,
    };
    cx.query(buffer).candidates().to_vec()
}

/// 便捷入口：用内嵌五笔索引 + 无加成 + 指定拼音词典（混输）调用 [`step_with_dicts`]。
pub fn step_with_pinyin(
    state: &State,
    event: &InputEvent,
    cfg: &Config,
    pinyin: &dyn PinyinLookup,
) -> (State, EngineOutput) {
    step_with_dicts(
        state,
        event,
        cfg,
        WubiIndex::embedded(),
        &NoBoost,
        Some(pinyin),
    )
}

// ---------------------------------------------------------------------------
// 内部实现
// ---------------------------------------------------------------------------

struct Ctx<'a, 'b> {
    cfg: &'a Config,
    index: &'a WubiIndex<'b>,
    boost: &'a dyn CandidateBoost,
    pinyin: Option<&'a dyn PinyinLookup>,
    user: Option<UserLayer<'a>>,
}

/// 查询结果：纯五笔（未注入拼音/混输关闭）或混输（五笔通道可选 + 拼音追加）。
enum QuerySet {
    Wubi(WubiQueryResult),
    Mixed(MixedQuery),
}

impl QuerySet {
    fn candidates(&self) -> &[Candidate] {
        match self {
            QuerySet::Wubi(q) => &q.candidates,
            QuerySet::Mixed(q) => &q.candidates,
        }
    }
}

/// 按候选全量切片构造当前页（与 `WubiQueryResult::page` 同口径）。
fn page_from_slice(candidates: &[Candidate], page: usize, page_size: usize) -> CandidatePage {
    let page_size = page_size.max(1);
    let total = candidates.len();
    let start = page.saturating_mul(page_size);
    let end = start.saturating_add(page_size).min(total);
    let items = if start < total {
        candidates[start..end].to_vec()
    } else {
        Vec::new()
    };
    CandidatePage {
        items,
        page,
        page_size,
        total,
        has_prev: page > 0 && total > 0,
        has_next: end < total,
    }
}

fn clamped_page(page: usize, total: usize, size: usize) -> usize {
    if total == 0 {
        0
    } else {
        page.min((total - 1) / size)
    }
}

impl Ctx<'_, '_> {
    fn page_size(&self) -> usize {
        (self.cfg.candidate.count as usize).max(1)
    }

    /// 混输是否生效：配置开（且至少一个拼音通道开）+ 注入了**可用**的拼音词典
    /// （`PinyinLookup::available`：懒加载词典加载失败后返回 false → 退回纯五笔）。
    fn mixed_active(&self) -> bool {
        self.cfg.input.mixed_pinyin
            && (self.cfg.input.mixed_pinyin_full || self.cfg.input.mixed_pinyin_initial)
            && self.pinyin.is_some_and(|p| p.available())
    }

    /// 缓冲上限：混输 32，纯五笔 4。
    fn buffer_limit(&self) -> usize {
        if self.mixed_active() {
            MAX_BUFFER_LEN
        } else {
            WUBI_CODE_LEN
        }
    }

    fn query(&self, input: &str) -> QuerySet {
        let mixed = self.mixed_active();
        if let Some(user) = self.user {
            // 模式是输入法运行模式，不是输入串形状：混输（含长拼音/撇号）始终同一作用域。
            // 纯拼音模式当前产品未启用，RECENT_SCOPE_PINYIN 仅保留给未来显式纯拼音模式。
            let scope = if mixed {
                RECENT_SCOPE_MIXED
            } else {
                RECENT_SCOPE_WUBI
            };
            user.lexicon.set_recent_scope(scope);
        }
        if let (true, Some(pinyin)) = (mixed, self.pinyin) {
            let mq = query_mixed(input, self.cfg, self.index, self.boost, pinyin);
            QuerySet::Mixed(self.attach_user_to_mixed(mq, input))
        } else {
            let opts = QueryOptions::from_config(self.cfg);
            let mut wq = self.index.query_with(input, opts, self.boost);
            if let Some(user) = self.user {
                if !wq.invalid_input && !wq.z_overflow && wq.z_wildcards == 0 {
                    let hits = user.lexicon.wubi_hits(input, user.now, USER_WUBI_HIT_LIMIT);
                    if !hits.is_empty() {
                        wq = merge_user_wubi_hits_with_boost(
                            wq,
                            input,
                            &hits,
                            opts.max_candidates,
                            self.boost,
                        );
                    }
                }
            }
            QuerySet::Wubi(wq)
        }
    }

    /// 当前缓冲是否仍可继续输入成更长的编码。
    /// 五笔：1–3 位合法前缀可续成单字全码或四码词组；含 z 且启用通配时保守视为可继续。
    /// 混输开启时另查拼音词典是否有更长全拼/简拼键。
    fn input_can_continue(&self, input: &str) -> bool {
        let extends_wubi = if input.is_empty() || input.len() >= WUBI_CODE_LEN {
            false
        } else if input.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
            self.index.has_longer_code_prefix(input)
        } else {
            self.cfg.input.z_wildcard && input.bytes().all(|b| b.is_ascii_lowercase())
        };
        extends_wubi
            || (self.mixed_active()
                && self
                    .pinyin
                    .is_some_and(|p| pinyin_has_longer_continuation(input, p)))
    }

    /// 混输结果并入用户五笔命中：仅当用户层新增了候选时才重建合并列表
    /// （复用 `merge_mixed_candidates`：五笔精确在前、完整音节的直接拼音先于五笔前缀补全、近期优先）。
    fn attach_user_to_mixed(&self, mut mq: MixedQuery, input: &str) -> MixedQuery {
        let Some(user) = self.user else {
            return mq;
        };
        let Some(wq) = mq.wubi.take() else {
            return mq;
        };
        if wq.invalid_input || wq.z_overflow || wq.z_wildcards != 0 {
            mq.wubi = Some(wq);
            return mq;
        }
        let hits = user.lexicon.wubi_hits(input, user.now, USER_WUBI_HIT_LIMIT);
        if hits.is_empty() {
            mq.wubi = Some(wq);
            return mq;
        }
        let base_available = wq.available;
        let opts = QueryOptions::from_config(self.cfg);
        let merged =
            merge_user_wubi_hits_with_boost(wq, input, &hits, opts.max_candidates, self.boost);
        if merged.available == base_available {
            mq.wubi = Some(merged);
            return mq;
        }
        let pinyin: Vec<Candidate> = mq
            .candidates
            .iter()
            .filter(|c| c.source.is_pinyin())
            .cloned()
            .collect();
        let (candidates, pinyin_added) =
            merge_mixed_candidates(&merged.candidates, &pinyin, input, self.boost);
        mq.candidates = candidates;
        mq.pinyin_added = pinyin_added;
        mq.wubi = Some(merged);
        mq
    }

    fn render_idle(&self, st: &State, consumed: bool, beep: bool) -> EngineOutput {
        EngineOutput {
            commit: None,
            composition: None,
            candidates: CandidatePage::empty(self.page_size()),
            mode: st.mode_flags(self.cfg),
            consumed,
            beep,
        }
    }

    fn render_composing(
        &self,
        st: &State,
        q: &QuerySet,
        consumed: bool,
        beep: bool,
    ) -> EngineOutput {
        let size = self.page_size();
        let cands = q.candidates();
        let p = clamped_page(st.page, cands.len(), size);
        EngineOutput {
            commit: None,
            composition: Some(Composition::new(st.buffer.clone())),
            candidates: page_from_slice(cands, p, size),
            mode: st.mode_flags(self.cfg),
            consumed,
            beep,
        }
    }

    /// 按 `st` 现场重算（缓冲空 → 空闲输出；否则查询并组装当前页）。
    fn render(&self, st: &State, consumed: bool, beep: bool) -> EngineOutput {
        if st.buffer.is_empty() {
            self.render_idle(st, consumed, beep)
        } else {
            let q = self.query(&st.buffer);
            self.render_composing(st, &q, consumed, beep)
        }
    }

    /// 当前页首个候选（`page` 越界时钳制到最后一页；无候选返回 `None`）。
    fn page_first<'q>(&self, q: &'q QuerySet, page: usize) -> Option<&'q Candidate> {
        let size = self.page_size();
        let cands = q.candidates();
        let p = clamped_page(page, cands.len(), size);
        cands.get(p * size)
    }
}

/// 提交/取消组合的公共收尾：清缓冲、页码、数字标记，返回新状态与空闲输出（commit/beep 由调用方填）。
fn finish_idle(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    let mut n = state.clone();
    n.buffer.clear();
    n.page = 0;
    n.last_digit = false;
    let out = cx.render_idle(&n, true, false);
    (n, out)
}

/// 当前页首选文本；无候选则原码（`raw` 恒为原缓冲）。
fn first_or_raw(state: &State, cx: &Ctx) -> (Box<str>, Box<str>) {
    let q = cx.query(&state.buffer);
    let text: Box<str> = match cx.page_first(&q, state.page) {
        Some(c) => c.text.clone(),
        None => state.buffer.clone().into(),
    };
    (text, state.buffer.clone().into())
}

/// 选中当前页第 `item_idx`（0 起）个候选并上屏；该位置没有候选返回 `None`。
fn select_page_item(state: &State, item_idx: usize, cx: &Ctx) -> Option<(State, EngineOutput)> {
    let q = cx.query(&state.buffer);
    let size = cx.page_size();
    let cands = q.candidates();
    let p = clamped_page(state.page, cands.len(), size);
    let text = cands.get(p * size + item_idx)?.text.clone();
    let (n, mut out) = finish_idle(state, cx);
    out.commit = Some(Commit::new(text, state.buffer.clone()));
    Some((n, out))
}

fn toggle_flag(
    state: &State,
    cx: &Ctx,
    pick: fn(&mut State) -> &mut bool,
) -> (State, EngineOutput) {
    let mut n = state.clone();
    let flag = pick(&mut n);
    *flag = !*flag;
    let out = cx.render(&n, true, false);
    (n, out)
}

fn toggle_chinese(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    if state.chinese {
        // 中 → 英：组合中先提交当前页首选（无候选原码），不丢字（§4.4）
        let mut n = state.clone();
        let mut commit = None;
        if !state.buffer.is_empty() {
            let (text, raw) = first_or_raw(state, cx);
            commit = Some(Commit::new(text, raw));
            n.buffer.clear();
            n.page = 0;
        }
        n.chinese = false;
        n.last_digit = false;
        let mut out = cx.render_idle(&n, true, false);
        out.commit = commit;
        (n, out)
    } else {
        let mut n = state.clone();
        n.chinese = true;
        n.last_digit = false;
        let out = cx.render_idle(&n, true, false);
        (n, out)
    }
}

fn step_tap(state: &State, m: ModifierKey, cx: &Ctx) -> (State, EngineOutput) {
    let toggles = match cx.cfg.input.toggle_mode_key {
        ToggleModeKey::CtrlLeft => m == ModifierKey::CtrlLeft,
        ToggleModeKey::ShiftSingle => matches!(m, ModifierKey::ShiftLeft | ModifierKey::ShiftRight),
        ToggleModeKey::ShiftLeft => m == ModifierKey::ShiftLeft,
        ToggleModeKey::Off => false,
    };
    if toggles {
        toggle_chinese(state, cx)
    } else {
        (state.clone(), cx.render(state, false, false))
    }
}

fn step_focus_lost(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        return (state.clone(), cx.render_idle(state, false, false));
    }
    // 失焦：默认提交当前页首选（无候选原码）并结束（§4.5，不丢字）
    let (text, raw) = first_or_raw(state, cx);
    let (n, mut out) = finish_idle(state, cx);
    out.commit = Some(Commit::new(text, raw));
    (n, out)
}

// ---------------------------------------------------------------------------
// 按键归一化
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NormKey {
    Letter(char),
    Digit(u8),
    Punct(char),
    Space,
    Enter,
    Esc,
    Back,
    Tab,
    PagePrev,
    PageNext,
    Left,
    Right,
    Up,
    Down,
    Other,
}

fn oem_char(vk_code: u32, shift: bool) -> Option<char> {
    let (plain, shifted) = match vk_code {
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
    Some(if shift { shifted } else { plain })
}

/// 取按键的「有效字符」（`ch` 优先；无 `ch` 时按 US 布局从 `vk` + Shift 推字母/数字/标点）。
fn key_effective_char(k: &KeyEvent) -> Option<char> {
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
    oem_char(v, k.mods.shift)
}

fn norm_key(k: &KeyEvent) -> NormKey {
    if let Some(ch) = k.ch {
        if ch.is_ascii_alphabetic() {
            // 保留大小写供英文全角直出；中文编码路径在 handle_letter 中统一转小写。
            return NormKey::Letter(ch);
        }
        if ch.is_ascii_digit() {
            return NormKey::Digit((ch as u8) - b'0');
        }
        if ch == ' ' {
            return NormKey::Space;
        }
        if ch.is_ascii_graphic() {
            return NormKey::Punct(ch);
        }
        return NormKey::Other;
    }
    match k.vk {
        vk::SPACE => NormKey::Space,
        vk::RETURN => NormKey::Enter,
        vk::ESCAPE => NormKey::Esc,
        vk::BACK => NormKey::Back,
        vk::TAB => NormKey::Tab,
        vk::PRIOR => NormKey::PagePrev,
        vk::NEXT => NormKey::PageNext,
        vk::LEFT => NormKey::Left,
        vk::RIGHT => NormKey::Right,
        vk::UP => NormKey::Up,
        vk::DOWN => NormKey::Down,
        v => match key_effective_char(k) {
            Some(c) if c.is_ascii_alphabetic() => NormKey::Letter(c),
            Some(c) if c.is_ascii_digit() => NormKey::Digit((c as u8) - b'0'),
            Some(c) if c.is_ascii_graphic() => NormKey::Punct(c),
            _ => {
                let _ = v;
                NormKey::Other
            }
        },
    }
}

/// 翻页键配置值（`keys.page_prev/page_next`）是否匹配本次按键。
///
/// 支持：单个可打印字符（`-` `=` `,` `.` `[` `]` …）与命名键 `PgUp/PageUp`、`PgDn/PageDown`、
/// `Tab`、`Shift+Tab`（不区分大小写）。
fn norm_matches_spec(norm: NormKey, shift: bool, spec: &str) -> bool {
    let s = spec.trim();
    if s.is_empty() {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "pgup" | "pageup" => return norm == NormKey::PagePrev,
        "pgdn" | "pagedown" => return norm == NormKey::PageNext,
        "tab" => return norm == NormKey::Tab,
        "shift+tab" => return norm == NormKey::Tab && shift,
        _ => {}
    }
    let mut it = s.chars();
    match (it.next(), it.next()) {
        (Some(ch), None) => match norm {
            NormKey::Punct(c) => c == ch,
            NormKey::Letter(c) => ch.is_ascii_alphabetic() && c.eq_ignore_ascii_case(&ch),
            NormKey::Digit(d) => ch.is_ascii_digit() && d == (ch as u8 - b'0'),
            _ => false,
        },
        _ => false,
    }
}

/// 弦（如 `Ctrl+.`）是否匹配本次按键：修饰键集合须完全一致，键位按有效字符比较。
fn chord_matches(spec: &str, k: &KeyEvent) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut want = Modifiers::NONE;
    let key_tok: String;
    if trimmed.chars().count() == 1 {
        key_tok = trimmed.to_string();
    } else if let Some(rest) = trimmed.strip_suffix("++") {
        key_tok = "+".to_string();
        for t in rest.split('+') {
            if !apply_mod_token(&mut want, t) {
                return false;
            }
        }
    } else {
        let tokens: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        let Some((last, mods)) = tokens.split_last() else {
            return false;
        };
        if last.chars().count() != 1 {
            return false;
        }
        key_tok = (*last).to_string();
        for t in mods {
            if !apply_mod_token(&mut want, t) {
                return false;
            }
        }
    }
    let Some(kc) = key_effective_char(k) else {
        return false;
    };
    let mut it = key_tok.chars();
    let (Some(want_ch), None) = (it.next(), it.next()) else {
        return false;
    };
    let key_ok = if want_ch.is_ascii_alphabetic() {
        kc == want_ch.to_ascii_lowercase()
    } else {
        kc == want_ch
    };
    key_ok
        && k.mods.ctrl == want.ctrl
        && k.mods.shift == want.shift
        && k.mods.alt == want.alt
        && k.mods.win == want.win
}

fn apply_mod_token(mods: &mut Modifiers, tok: &str) -> bool {
    match tok.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => mods.ctrl = true,
        "shift" => mods.shift = true,
        "alt" | "menu" => mods.alt = true,
        "win" | "super" | "meta" => mods.win = true,
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------------------
// 各按键处理
// ---------------------------------------------------------------------------

fn step_key(state: &State, k: &KeyEvent, cx: &Ctx) -> (State, EngineOutput) {
    // 1) 带 Ctrl/Alt/Win 的组合键：只认标点/简繁切换和弦，其余一律 Pass（§4.4）
    if k.mods.ctrl || k.mods.alt || k.mods.win {
        if chord_matches(&cx.cfg.keys.toggle_punct, k) {
            return toggle_flag(state, cx, |s| &mut s.chinese_punct);
        }
        if chord_matches(&cx.cfg.keys.toggle_traditional, k) {
            return toggle_flag(state, cx, |s| &mut s.traditional);
        }
        return (state.clone(), cx.render(state, false, false));
    }

    let norm = norm_key(k);

    // 2) 组合中的翻页键：配置的 page_prev/page_next + 固定备用 PgUp/PgDn
    if !state.buffer.is_empty() && !matches!(norm, NormKey::Letter(_) | NormKey::Digit(_)) {
        if norm == NormKey::PagePrev
            || norm_matches_spec(norm, k.mods.shift, &cx.cfg.keys.page_prev)
        {
            return handle_page(state, -1, cx);
        }
        if norm == NormKey::PageNext
            || norm_matches_spec(norm, k.mods.shift, &cx.cfg.keys.page_next)
        {
            return handle_page(state, 1, cx);
        }
    }

    match norm {
        NormKey::Letter(c) => handle_letter(state, c, cx),
        NormKey::Digit(d) => handle_digit(state, d, cx),
        NormKey::Punct(ch) => handle_punct(state, ch, cx),
        NormKey::Space => handle_space(state, cx),
        NormKey::Enter => handle_enter(state, cx),
        NormKey::Esc => handle_esc(state, cx),
        NormKey::Back => handle_back(state, cx),
        NormKey::Tab => handle_tab(state, cx),
        NormKey::PagePrev
        | NormKey::PageNext
        | NormKey::Left
        | NormKey::Right
        | NormKey::Up
        | NormKey::Down
        | NormKey::Other => (state.clone(), cx.render(state, false, false)),
    }
}

fn handle_letter(state: &State, c: char, cx: &Ctx) -> (State, EngineOutput) {
    if !state.chinese {
        // 英文态：半角直通（只更新 last_digit）；全角态直接输出全角字母（a→ａ）
        let mut n = state.clone();
        n.last_digit = false;
        if state.full_width {
            let text = punct::full_width_char(c).to_string();
            let mut out = cx.render_idle(&n, true, false);
            out.commit = Some(Commit::new(text, ""));
            return (n, out);
        }
        let out = cx.render_idle(&n, false, false);
        return (n, out);
    }
    // 第五码首选上屏（`input.fifth_commits_first`）：纯五笔与混输都生效。
    let c = c.to_ascii_lowercase();
    // - 当前缓冲恰为 4 码且五笔通道有候选；
    // - 混输下若追加本字母后形成拼音候选（如 zhon + g → zhong），优先继续拼音，不截断长拼音词；
    // - 否则上屏当前页首选，并以本字母开启新组合（如 dnal + q → 成功 + 新组合 q）。
    if (cx.cfg.input.fifth_commits_first || cx.cfg.input.auto_commit_first4)
        && state.buffer.len() == WUBI_CODE_LEN
        && !state.buffer.contains('\'')
    {
        let q = cx.query(&state.buffer);
        let wubi_ready = match &q {
            QuerySet::Wubi(wq) => !wq.candidates.is_empty(),
            QuerySet::Mixed(mq) => mq.wubi.as_ref().is_some_and(|w| !w.candidates.is_empty()),
        };
        let pinyin_continues = if wubi_ready && cx.mixed_active() {
            let mut probe = state.buffer.clone();
            probe.push(c);
            let q5 = cx.query(&probe);
            matches!(&q5, QuerySet::Mixed(mq) if mq.candidates.iter().any(|x| x.source.is_pinyin()))
        } else {
            false
        };
        if wubi_ready && !pinyin_continues {
            if let Some(cand) = cx.page_first(&q, state.page) {
                let committed = Commit::new(cand.text.clone(), state.buffer.clone());
                let mut n = state.clone();
                n.buffer.clear();
                n.page = 0;
                n.last_digit = false;
                n.buffer.push(c);
                let (n, mut out) = after_input(n, cx);
                out.commit = Some(committed);
                return (n, out);
            }
        }
    }
    if state.buffer.len() >= cx.buffer_limit() {
        // 忽略新字母 + 蜂鸣，缓冲与候选保持
        return (
            state.clone(),
            cx.render(state, true, cx.cfg.input.beep_on_invalid),
        );
    }
    let mut n = state.clone();
    n.buffer.push(c);
    n.page = 0;
    n.last_digit = false;
    after_input(n, cx)
}

/// 缓冲更新后的统一处理：查询 → 空码/溢流判定 → 四码唯一自动上屏 → 渲染当前页。
fn after_input(mut n: State, cx: &Ctx) -> (State, EngineOutput) {
    let q = cx.query(&n.buffer);
    match &q {
        QuerySet::Wubi(wq) => {
            if wq.invalid_input || wq.z_overflow || wq.is_no_match() {
                let beep = cx.cfg.input.beep_on_invalid;
                let terminal = wq.invalid_input || wq.z_overflow;
                if cx.cfg.input.cancel_on_empty && (terminal || !cx.input_can_continue(&n.buffer)) {
                    n.buffer.clear();
                    n.page = 0;
                    let out = cx.render_idle(&n, true, beep);
                    return (n, out);
                }
                let out = cx.render_composing(&n, &q, true, beep);
                return (n, out);
            }
            // 四码唯一自动上屏（D6 默认开；仅确定码——含 Z 通配的查询不自动上屏）
            if n.buffer.len() == WUBI_CODE_LEN
                && cx.cfg.input.auto_commit_unique4
                && wq.z_wildcards == 0
                && wq.available == 1
                && wq.candidates.len() == 1
            {
                let commit = Commit::new(wq.candidates[0].text.clone(), n.buffer.clone());
                n.buffer.clear();
                n.page = 0;
                let mut out = cx.render_idle(&n, true, false);
                out.commit = Some(commit);
                return (n, out);
            }
        }
        QuerySet::Mixed(mq) => {
            // 混输：五笔 + 拼音都没有候选才算空码
            if mq.candidates.is_empty() {
                let beep = cx.cfg.input.beep_on_invalid;
                let terminal = mq
                    .wubi
                    .as_ref()
                    .is_some_and(|w| w.invalid_input || w.z_overflow);
                if cx.cfg.input.cancel_on_empty && (terminal || !cx.input_can_continue(&n.buffer)) {
                    n.buffer.clear();
                    n.page = 0;
                    let out = cx.render_idle(&n, true, beep);
                    return (n, out);
                }
                let out = cx.render_composing(&n, &q, true, beep);
                return (n, out);
            }
            // 四码唯一自动上屏按五笔通道判定（混输实测：wqin → 您立即上屏）。
            // 例外：拼音候选带更长全拼键（如用户词「增开」fuga 唯一，但 fuga 是 fu'gai/覆盖的前缀），
            // 必须保留缓冲让第 5 字母续成拼音词，不能被五笔唯一候选提前劫持。
            if n.buffer.len() == WUBI_CODE_LEN
                && !n.buffer.contains('\'')
                && cx.cfg.input.auto_commit_unique4
            {
                if let Some(wq) = &mq.wubi {
                    if wq.z_wildcards == 0
                        && wq.available == 1
                        && wq.candidates.len() == 1
                        && !cx
                            .pinyin
                            .is_some_and(|p| pinyin_has_longer_continuation(&n.buffer, p))
                    {
                        let commit = Commit::new(wq.candidates[0].text.clone(), n.buffer.clone());
                        n.buffer.clear();
                        n.page = 0;
                        let mut out = cx.render_idle(&n, true, false);
                        out.commit = Some(commit);
                        return (n, out);
                    }
                }
            }
        }
    }
    n.page = 0;
    let out = cx.render_composing(&n, &q, true, false);
    (n, out)
}

fn handle_digit(state: &State, d: u8, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        // 空闲：半角直通宿主（记 last_digit 供「数字后 。→.」）；全角态输出全角数字（0→０）
        let mut n = state.clone();
        if state.full_width {
            n.last_digit = false;
            let ch = char::from(b'0' + d.min(9));
            let text = punct::full_width_char(ch).to_string();
            let mut out = cx.render_idle(&n, true, false);
            out.commit = Some(Commit::new(text, ""));
            return (n, out);
        }
        n.last_digit = true;
        let out = cx.render_idle(&n, false, false);
        return (n, out);
    }
    // 数字 1..=count 对应当前页的第 1..=count 项；超过每页条数（或 0）不吞、交应用（§4.4）
    if d >= 1 && (d as usize) <= cx.page_size() {
        if let Some(r) = select_page_item(state, d as usize - 1, cx) {
            return r;
        }
    }
    (state.clone(), cx.render(state, false, false))
}

fn handle_punct(state: &State, ch: char, cx: &Ctx) -> (State, EngineOutput) {
    if !state.chinese {
        // 英文态：默认直通（全角态时由引擎输出全角）
        let mut n = state.clone();
        n.last_digit = false;
        if state.full_width {
            let text = punct::full_width_char(ch).to_string();
            let mut out = cx.render_idle(&n, true, false);
            out.commit = Some(Commit::new(text, ""));
            return (n, out);
        }
        let out = cx.render_idle(&n, false, false);
        return (n, out);
    }

    if !state.buffer.is_empty() {
        // 组合中：`;` = 第二候选；`'` 在混输下优先作音节分隔（可插入时入缓冲，否则回退第三候选）；
        // 纯五笔 / 关闭混输时 `'` = 第三候选（默认二三候选键）。
        if ch == CAND2_KEY {
            if let Some(r) = select_page_item(state, 1, cx) {
                return r;
            }
            return (
                state.clone(),
                cx.render(state, true, cx.cfg.input.beep_on_invalid),
            );
        }
        if ch == CAND3_KEY {
            if cx.mixed_active() && can_insert_apostrophe(state) {
                let mut n = state.clone();
                n.buffer.push('\'');
                n.page = 0;
                n.last_digit = false;
                return after_input(n, cx);
            }
            if let Some(r) = select_page_item(state, 2, cx) {
                return r;
            }
            // 当前页不够该候选：消费 + 蜂鸣，组合保持
            return (
                state.clone(),
                cx.render(state, true, cx.cfg.input.beep_on_invalid),
            );
        }
        // 其余标点：自动上屏首选 + 标点；关闭自动上屏时取消组合仅上屏标点
        let popt = punct_options(state, cx, false);
        let pout = punct::map_punct(ch, &popt).unwrap_or_else(|| PunctOut {
            text: ch.to_string(),
            caret_back: 0,
        });
        let mut commit = if cx.cfg.input.punct_auto_commit {
            let (first, raw) = first_or_raw(state, cx);
            Commit::new(format!("{first}{}", pout.text), raw)
        } else {
            Commit::new(pout.text.clone(), "")
        };
        commit.caret_back = pout.caret_back;
        let (n, mut out) = finish_idle(state, cx);
        out.commit = Some(commit);
        return (n, out);
    }

    // 空闲中文态
    let popt = punct_options(state, cx, true);
    let mut n = state.clone();
    n.last_digit = false;
    match punct::map_punct(ch, &popt) {
        Some(pout) => {
            let commit = Commit::new(pout.text, "").with_caret_back(pout.caret_back);
            let mut out = cx.render_idle(&n, true, false);
            out.commit = Some(commit);
            (n, out)
        }
        None => (n.clone(), cx.render_idle(&n, false, false)),
    }
}

/// 混输组合中 `'` 能否作为音节分隔入缓冲：未满、非空、末段非 `'`，且当前末段是完整音节。
fn can_insert_apostrophe(state: &State) -> bool {
    if state.buffer.len() >= MAX_BUFFER_LEN
        || state.buffer.is_empty()
        || state.buffer.ends_with('\'')
    {
        return false;
    }
    let last = state.buffer.rsplit('\'').next().unwrap_or("");
    SyllableTable::embedded().contains(last)
}

fn punct_options(state: &State, cx: &Ctx, after_digit_allowed: bool) -> PunctOptions {
    PunctOptions {
        chinese_punct: state.chinese_punct,
        full_width: state.full_width,
        auto_pair: cx.cfg.input.punct_auto_pair,
        digit_period_as_dot: cx.cfg.input.digit_period_as_dot,
        after_digit: after_digit_allowed && state.last_digit,
    }
}

fn handle_space(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        let mut n = state.clone();
        n.last_digit = false;
        if state.full_width {
            // 全角态（中/英）：空格输出 U+3000
            let mut out = cx.render_idle(&n, true, false);
            out.commit = Some(Commit::new("\u{3000}", ""));
            return (n, out);
        }
        let out = cx.render_idle(&n, false, false);
        return (n, out);
    }
    // 组合中：上屏当前页首选；无候选上屏原码（§4.4）
    let (text, raw) = first_or_raw(state, cx);
    let (n, mut out) = finish_idle(state, cx);
    out.commit = Some(Commit::new(text, raw));
    (n, out)
}

fn handle_enter(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        return (state.clone(), cx.render_idle(state, false, false));
    }
    let commit = match cx.cfg.input.enter_action {
        EnterAction::Cancel => None,
        EnterAction::CommitRaw => Some(Commit::new(state.buffer.clone(), state.buffer.clone())),
    };
    let (n, mut out) = finish_idle(state, cx);
    out.commit = commit;
    (n, out)
}

fn handle_esc(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        return (state.clone(), cx.render_idle(state, false, false));
    }
    finish_idle(state, cx)
}

fn handle_back(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        // 空闲：退格交宿主；同步清 last_digit（宿主多半刚删掉数字）
        let mut n = state.clone();
        n.last_digit = false;
        let out = cx.render_idle(&n, false, false);
        return (n, out);
    }
    let mut n = state.clone();
    n.buffer.pop();
    n.page = 0;
    n.last_digit = false;
    if n.buffer.is_empty() {
        let out = cx.render_idle(&n, true, false);
        return (n, out);
    }
    let q = cx.query(&n.buffer);
    let out = cx.render_composing(&n, &q, true, false);
    (n, out)
}

fn handle_tab(state: &State, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        return (state.clone(), cx.render_idle(state, false, false));
    }
    // 组合中：上屏原码（§4.4）
    let commit = Commit::new(state.buffer.clone(), state.buffer.clone());
    let (n, mut out) = finish_idle(state, cx);
    out.commit = Some(commit);
    (n, out)
}

fn handle_page(state: &State, dir: i32, cx: &Ctx) -> (State, EngineOutput) {
    if state.buffer.is_empty() {
        return (state.clone(), cx.render_idle(state, false, false));
    }
    let q = cx.query(&state.buffer);
    let size = cx.page_size();
    let total = q.candidates().len();
    let max_page = if total == 0 { 0 } else { (total - 1) / size };
    let cur = state.page.min(max_page);
    let next = match dir.signum() {
        -1 => cur.saturating_sub(1),
        1 => (cur + 1).min(max_page),
        _ => cur,
    };
    let mut n = state.clone();
    n.page = next;
    let out = cx.render_composing(&n, &q, true, false);
    (n, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn cfg() -> Config {
        Config::default()
    }

    fn cn(cfg: &Config) -> State {
        State::new(cfg).with_chinese(true)
    }

    fn press(st: &State, ch: char, cfg: &Config) -> (State, EngineOutput) {
        step(st, &InputEvent::Key(KeyEvent::char(ch)), cfg)
    }

    fn vkey(st: &State, vk_code: u32, cfg: &Config) -> (State, EngineOutput) {
        step(st, &InputEvent::Key(KeyEvent::key(vk_code)), cfg)
    }

    fn commit_text(out: &EngineOutput) -> Option<&str> {
        out.commit.as_ref().map(|c| c.text.as_ref())
    }

    fn texts(page: &CandidatePage) -> Vec<&str> {
        page.items.iter().map(|c| c.text.as_ref()).collect()
    }

    // ---- 初始模式与直通 ----

    #[test]
    fn initial_mode_default_is_english_and_passes_keys() {
        let c = cfg();
        let st = State::new(&c);
        assert!(
            !st.chinese
                && st.chinese_punct
                && !st.full_width
                && !st.traditional
                && !st.is_composing()
        );

        // 英文态：字母/数字/标点/空格/回车/退格都 Pass，不产生组合或提交
        for ev in [
            InputEvent::Key(KeyEvent::char('a')),
            InputEvent::Key(KeyEvent::char('1')),
            InputEvent::Key(KeyEvent::char(',')),
            InputEvent::Key(KeyEvent::key(vk::SPACE)),
            InputEvent::Key(KeyEvent::key(vk::RETURN)),
            InputEvent::Key(KeyEvent::key(vk::BACK)),
        ] {
            let (n, out) = step(&st, &ev, &c);
            assert!(!out.consumed, "ev={ev:?}");
            assert!(out.commit.is_none() && out.composition.is_none() && out.candidates.is_empty());
            assert_eq!(n.buffer, "");
            assert!(!n.chinese);
        }
        // 数字直通会记 last_digit；字母/标点/空格/回车则清掉
        let (n1, _) = press(&st, '1', &c);
        assert!(n1.last_digit);
        let (n2, _) = press(&n1, 'a', &c);
        assert!(!n2.last_digit);
        // 全角英文态标点也由引擎转全角（non-default 配置行为）
        let mut fw = cfg();
        fw.input.full_width = true;
        let st_fw = State::new(&fw);
        let (_, out) = press(&st_fw, ',', &fw);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("，"));
    }

    #[test]
    fn initial_mode_chinese_config() {
        let mut c = cfg();
        c.input.initial_mode = InitialMode::Chinese;
        let st = State::new(&c);
        assert!(st.chinese);
    }

    // ---- 输入与提交 ----

    #[test]
    fn wubi_typing_and_space_commit() {
        let c = cfg();
        let mut st = cn(&c);
        let (s, out) = press(&st, 'w', &c);
        assert!(out.consumed);
        assert_eq!(s.buffer, "w");
        assert_eq!(out.composition.as_ref().unwrap().text, "w");
        assert_eq!(out.candidates.len(), 8);
        assert!(!out.beep && out.commit.is_none());
        st = s;
        let (s, out) = press(&st, 'q', &c);
        assert_eq!(s.buffer, "wq");
        assert_eq!(texts(&out.candidates)[0], "你"); // 二级简码优先
        assert_eq!(out.candidates.total, 100); // 截断后候选总数
        assert!(out.candidates.has_next);
        let (s, out) = press(&s, ' ', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("你"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wq");
        assert_eq!(s.buffer, "");
        assert!(out.composition.is_none() && out.candidates.is_empty());
    }

    #[test]
    fn letter_without_ch_uses_vk() {
        let c = cfg();
        let st = cn(&c);
        // 仅 vk（无 ch），大写/小写 VK 一致
        let (s, out) = vkey(&st, vk::KEY_A + ('w' as u32 - 'a' as u32), &c);
        assert_eq!(s.buffer, "w");
        assert_eq!(out.composition.as_ref().unwrap().text, "w");
        // ch 给大写时归一化为小写
        let (s2, _) = press(&st, 'W', &c);
        assert_eq!(s2.buffer, "w");
    }

    #[test]
    fn digit_selects_from_current_page() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in ['w', 'q'] {
            st = press(&st, ch, &c).0;
        }
        // 当前页第 2 个（wq 的候选 #2）
        let q = WubiIndex::embedded().query("wq", QueryOptions::default());
        let (s, out) = press(&st, '2', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some(q.candidates[1].text.as_ref()));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wq");
        assert_eq!(s.buffer, "");
        assert!(out.composition.is_none());
    }

    #[test]
    fn digit_beyond_page_passes_to_host() {
        let c = cfg();
        let st = cn(&c);
        let (s, _out) = press(&st, 'w', &c);
        assert_eq!(s.buffer, "w");
        // w 的第 1 页只有 8 条：9 不吞、状态不变
        let (s2, out2) = press(&s, '9', &c);
        assert!(!out2.consumed);
        assert!(out2.commit.is_none());
        assert_eq!(s2, s);
        assert_eq!(out2.composition.as_ref().unwrap().text, "w");
        // 0 同样不吞
        let (s3, out3) = press(&s, '0', &c);
        assert!(!out3.consumed && out3.commit.is_none());
        assert_eq!(s3, s);
    }

    #[test]
    fn idle_digit_passes_and_marks_last_digit() {
        let c = cfg();
        let st = cn(&c);
        let (s, out) = press(&st, '5', &c);
        assert!(!out.consumed);
        assert!(s.last_digit);
        assert!(out.commit.is_none() && out.composition.is_none());

        // 数字后「。」→「.」（默认开）
        let (s2, out2) = press(&s, '.', &c);
        assert!(out2.consumed);
        assert_eq!(commit_text(&out2), Some("."));
        assert!(!s2.last_digit);

        // 关闭开关 → 「。」
        let mut c2 = cfg();
        c2.input.digit_period_as_dot = false;
        let (s3, out3) = press(&s, '.', &c2);
        assert_eq!(commit_text(&out3), Some("。"));
        let _ = s3;

        // 逗号不受影响
        let (_, out4) = press(&s, ',', &c);
        assert_eq!(commit_text(&out4), Some("，"));
    }

    #[test]
    fn page_flip_keys_and_fixed_backups() {
        let c = cfg();
        let mut st = cn(&c);
        st = press(&st, 'a', &c).0;
        let size = c.candidate.count as usize;
        let q = WubiIndex::embedded().query("a", QueryOptions::default());
        let (s, out) = press(&st, '=', &c);
        assert!(out.consumed);
        assert_eq!(s.page, 1);
        assert_eq!(texts(&out.candidates)[0], q.candidates[size].text.as_ref());
        assert!(out.candidates.has_prev && out.candidates.has_next);
        // 翻页后数字 1 选第 2 页第 1 个
        let (s2, out2) = press(&s, '1', &c);
        assert_eq!(commit_text(&out2), Some(q.candidates[size].text.as_ref()));
        assert_eq!(s2.buffer, "");
        // `-` 回上一页
        let (s3, out3) = press(&s, '-', &c);
        assert_eq!(s3.page, 0);
        assert_eq!(texts(&out3.candidates)[0], q.candidates[0].text.as_ref());
        // 首页再按 `-` 仍在首页（消费）
        let (s4, out4) = press(&s3, '-', &c);
        assert!(out4.consumed);
        assert_eq!(s4.page, 0);
        // PgDn / PgUp 固定备用
        let (s5, _) = vkey(&s3, vk::NEXT, &c);
        assert_eq!(s5.page, 1);
        let (s6, _) = vkey(&s5, vk::PRIOR, &c);
        assert_eq!(s6.page, 0);
        // 空格 = 当前页首个
        let (_, out7) = press(&s5, ' ', &c);
        assert_eq!(commit_text(&out7), Some(q.candidates[size].text.as_ref()));
    }

    #[test]
    fn page_keys_respect_config() {
        // 把翻页键配成 `,` / `.`：组合中按标点键即翻页，不触发标点自动上屏
        let mut c = cfg();
        c.keys.page_prev = ",".into();
        c.keys.page_next = ".".into();
        let mut st = cn(&c);
        st = press(&st, 'a', &c).0;
        let (s, out) = press(&st, '.', &c);
        assert!(out.consumed);
        assert_eq!(s.page, 1);
        assert!(out.commit.is_none());
        let (s2, out2) = press(&s, ',', &c);
        assert_eq!(s2.page, 0);
        assert!(out2.commit.is_none());
        // 配置成命名键 Tab
        let mut c2 = cfg();
        c2.keys.page_next = "Tab".into();
        let mut st2 = cn(&c2);
        st2 = press(&st2, 'a', &c2).0;
        let (s3, out3) = vkey(&st2, vk::TAB, &c2);
        assert!(out3.consumed);
        assert_eq!(s3.page, 1);
        // 配置 Shift+Tab 为 page_prev：单 Tab 仍是「上屏原码」
        let mut c3 = cfg();
        c3.keys.page_prev = "Shift+Tab".into();
        let mut st3 = cn(&c3);
        st3 = press(&st3, 'a', &c3).0;
        let (s4, out4) = vkey(&st3, vk::TAB, &c3);
        assert_eq!(commit_text(&out4), Some("a")); // 上屏原码
        assert_eq!(s4.buffer, "");
        let (s5, out5) = step(
            &st3,
            &InputEvent::Key(KeyEvent::key(vk::TAB).with_mods(Modifiers::SHIFT)),
            &c3,
        );
        assert!(out5.consumed && out5.commit.is_none());
        assert_eq!(s5.page, 0); // 首页再按上一页不越界
    }

    #[test]
    fn backspace_removes_one_code_and_ends_when_empty() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in ['w', 'q', 'i'] {
            st = press(&st, ch, &c).0;
        }
        assert_eq!(st.buffer, "wqi");
        let (s, out) = vkey(&st, vk::BACK, &c);
        assert!(out.consumed);
        assert_eq!(s.buffer, "wq");
        assert_eq!(out.composition.as_ref().unwrap().text, "wq");
        assert_eq!(texts(&out.candidates)[0], "你");
        let (s, out) = vkey(&s, vk::BACK, &c);
        assert_eq!(s.buffer, "w");
        assert!(out.consumed);
        let (s, out) = vkey(&s, vk::BACK, &c);
        assert_eq!(s.buffer, "");
        assert!(out.consumed && out.composition.is_none() && out.candidates.is_empty());
        // 空闲退格 Pass
        let (_, out) = vkey(&s, vk::BACK, &c);
        assert!(!out.consumed);
    }

    #[test]
    fn esc_cancels_enter_cancels_or_commits_raw() {
        let c = cfg();
        let st = press(&cn(&c), 'w', &c).0;
        let (s, out) = vkey(&st, vk::ESCAPE, &c);
        assert!(out.consumed && out.commit.is_none() && out.composition.is_none());
        assert_eq!(s.buffer, "");
        let (_, out_idle) = vkey(&s, vk::ESCAPE, &c);
        assert!(!out_idle.consumed);

        // 默认 enter_action = cancel（D4）
        let (s, out) = vkey(&st, vk::RETURN, &c);
        assert!(out.consumed && out.commit.is_none());
        assert_eq!(s.buffer, "");
        let (_, out_idle) = vkey(&s, vk::RETURN, &c);
        assert!(!out_idle.consumed);

        // commit_raw：上屏原码
        let mut c2 = cfg();
        c2.input.enter_action = EnterAction::CommitRaw;
        let st2 = press(&cn(&c2), 'w', &c2).0;
        let (s2, out2) = vkey(&st2, vk::RETURN, &c2);
        assert!(out2.consumed);
        assert_eq!(commit_text(&out2), Some("w"));
        assert_eq!(out2.commit.as_ref().unwrap().raw.as_ref(), "w");
        assert_eq!(s2.buffer, "");
    }

    #[test]
    fn tab_commits_raw_while_composing() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in ['w', 'q'] {
            st = press(&st, ch, &c).0;
        }
        let (s, out) = vkey(&st, vk::TAB, &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("wq"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wq");
        assert_eq!(s.buffer, "");
        // 空闲 Tab Pass
        let (_, out) = vkey(&s, vk::TAB, &c);
        assert!(!out.consumed);
    }

    #[test]
    fn auto_commit_unique4_default_on() {
        let c = cfg();
        let mut st = cn(&c);
        // wqin 唯一候选「您」
        for ch in ['w', 'q', 'i'] {
            let (s, out) = press(&st, ch, &c);
            assert!(out.commit.is_none(), "ch={ch}");
            st = s;
        }
        let (s, out) = press(&st, 'n', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("您"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wqin");
        assert_eq!(s.buffer, "");
        assert!(out.composition.is_none() && out.candidates.is_empty());
    }

    #[test]
    fn auto_commit_unique4_off_and_nonunique_stay_composing() {
        let mut c = cfg();
        c.input.auto_commit_unique4 = false;
        let mut st = cn(&c);
        for ch in ['w', 'q', 'i', 'n'] {
            let (s, out) = press(&st, ch, &c);
            st = s;
            if ch == 'n' {
                assert!(out.commit.is_none());
                assert_eq!(texts(&out.candidates), vec!["您"]);
                assert_eq!(st.buffer, "wqin");
            }
        }
        let (_, out) = press(&st, ' ', &c);
        assert_eq!(commit_text(&out), Some("您"));

        // 默认配置下 wqiy 有 2 条候选（你/𠉎）→ 不自动上屏
        let c = cfg();
        let mut st = cn(&c);
        let mut last = None;
        for ch in ['w', 'q', 'i', 'y'] {
            let (s, out) = press(&st, ch, &c);
            st = s;
            last = Some(out);
        }
        let out = last.unwrap();
        assert!(out.commit.is_none());
        assert_eq!(st.buffer, "wqiy");
        assert_eq!(out.candidates.len(), 2);
    }

    #[test]
    fn auto_commit_first4_option_commits_nonunique_first_candidate() {
        // yiyy 有 2 个内置词组候选：应该（首选）/ 就该。
        let mut c = cfg();
        c.input.auto_commit_first4 = true;
        let mut st = cn(&c);
        let mut last = None;
        for ch in "yiyy".chars() {
            let (s, out) = press(&st, ch, &c);
            st = s;
            last = Some(out);
        }
        let out = last.unwrap();
        assert!(out.consumed);
        // 新语义：四码非唯一不立即提交，先展示全部候选（怀念/司令式）；直接打下一词首键才上屏首选。
        assert!(out.commit.is_none());
        assert_eq!(st.buffer, "yiyy");
        assert_eq!(texts(&out.candidates), vec!["应该", "就该"]);
        let (s, out) = press(&st, 'q', &c);
        assert_eq!(commit_text(&out), Some("应该"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "yiyy");
        assert_eq!(s.buffer, "q");
        assert!(out.composition.as_ref().is_some_and(|x| x.text == "q"));

        // 仍可在第 4 码后直接选第 2 候选「就该」，不被迫提交首选。
        let mut st_pick = cn(&c);
        let mut _last = None;
        for ch in "yiyy".chars() {
            let (s2, o2) = press(&st_pick, ch, &c);
            st_pick = s2;
            _last = Some(o2);
        }
        let (s_pick, o_pick) = press(&st_pick, '2', &c);
        assert_eq!(commit_text(&o_pick), Some("就该"));
        assert_eq!(o_pick.commit.as_ref().unwrap().raw.as_ref(), "yiyy");
        assert!(s_pick.buffer.is_empty());

        // 默认关闭：同样四码保持候选可选，不自动上屏。
        let c0 = cfg();
        let mut st0 = cn(&c0);
        let mut last0 = None;
        for ch in "yiyy".chars() {
            let (s, out) = press(&st0, ch, &c0);
            st0 = s;
            last0 = Some(out);
        }
        let out0 = last0.unwrap();
        assert!(out0.commit.is_none());
        assert_eq!(st0.buffer, "yiyy");
        assert_eq!(texts(&out0.candidates), vec!["应该", "就该"]);
        // 默认第五码/四码首选都关闭：下一字母仍保持原缓冲（不提交）。
        let (s0, o0) = press(&st0, 'q', &c0);
        assert!(o0.commit.is_none() && o0.beep);
        assert_eq!(s0.buffer, "yiyy");
    }

    #[test]
    fn z_wildcard_does_not_auto_commit_unique() {
        // 找一条含 z 且唯一候选的 4 位模板：先搜一个（wqzn? 任意），用查询结果断言行为
        let c = cfg();
        // 构造 4 位含 z 且 available==1 的模板（真实数据扫描）
        let idx = WubiIndex::embedded();
        let opts = QueryOptions::default();
        let mut found = None;
        for a in b'a'..=b'y' {
            let s = format!("wqz{}", a as char);
            let q = idx.query(&s, opts);
            if q.available == 1 {
                found = Some(s);
                break;
            }
        }
        // wqz? 若没有唯一则退化为用任意 z 模板断言「不自动上屏」
        if let Some(code) = found {
            let mut st = cn(&c);
            let mut last = None;
            for ch in code.chars() {
                let (s, out) = press(&st, ch, &c);
                st = s;
                last = Some(out);
            }
            let out = last.unwrap();
            assert!(out.commit.is_none(), "含 z 模板 {code} 不应自动上屏");
            assert_eq!(st.buffer, code);
            assert_eq!(out.candidates.len(), 1);
        }
        // wqzy（4 位含 z）：无论候选多少都不自动上屏
        let mut st = cn(&c);
        let mut last = None;
        for ch in "wqzy".chars() {
            let (s, out) = press(&st, ch, &c);
            st = s;
            last = Some(out);
        }
        let out = last.unwrap();
        assert_eq!(st.buffer, "wqzy");
        if !out.candidates.is_empty() {
            assert!(out.commit.is_none());
        }
    }

    #[test]
    fn fifth_key_default_ignored_and_beeps() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in "wqiy".chars() {
            st = press(&st, ch, &c).0;
        }
        assert_eq!(st.buffer, "wqiy");
        let (s, out) = press(&st, 'a', &c);
        assert!(out.consumed);
        assert!(out.beep);
        assert!(out.commit.is_none());
        assert_eq!(s, st); // 缓冲/候选不变
        assert_eq!(out.composition.as_ref().unwrap().text, "wqiy");
        // 关闭蜂鸣
        let mut c2 = cfg();
        c2.input.beep_on_invalid = false;
        let (_, out2) = press(&st, 'a', &c2);
        assert!(!out2.beep);
    }

    #[test]
    fn fifth_key_commits_first_and_starts_new_composition() {
        let mut c = cfg();
        c.input.fifth_commits_first = true;
        let mut st = cn(&c);
        for ch in "wqiy".chars() {
            st = press(&st, ch, &c).0;
        }
        let (s, out) = press(&st, 'a', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("你"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wqiy");
        assert_eq!(s.buffer, "a");
        assert_eq!(out.composition.as_ref().unwrap().text, "a");
        assert_eq!(texts(&out.candidates)[0], "工");
        // 继续：空格 → 工
        let (s2, out2) = press(&s, ' ', &c);
        assert_eq!(commit_text(&out2), Some("工"));
        assert_eq!(s2.buffer, "");
    }

    #[test]
    fn cancel_on_empty_keeps_valid_phrase_prefix() {
        // cancel_on_empty 不能把仍可续成完整词组的五笔前缀（esm → esmq）清空。
        let mut c = cfg();
        c.input.cancel_on_empty = true;
        let mut st = cn(&c);
        for ch in "esm".chars() {
            let (s, out) = press(&st, ch, &c);
            st = s;
            if ch == 'm' {
                assert!(out.consumed && out.beep);
                assert_eq!(st.buffer, "esm");
                assert!(out.candidates.is_empty());
                assert_eq!(out.composition.as_ref().unwrap().text, "esm");
            }
        }
        let (s, out) = press(&st, 'q', &c);
        assert_eq!(s.buffer, "esmq");
        assert!(!out.beep);
        assert!(texts(&out.candidates).contains(&"采购"));
        let (s, out) = press(&s, ' ', &c);
        assert_eq!(commit_text(&out), Some("采购"));
        assert!(s.buffer.is_empty());

        // 真正不可续写的四码空码仍按 cancel_on_empty 立即清缓冲。
        let mut st = cn(&c);
        for ch in "abcd".chars() {
            st = press(&st, ch, &c).0;
        }
        assert!(st.buffer.is_empty());
    }

    #[test]
    fn no_match_beeps_and_cancel_on_empty() {
        // z 通配关闭时，`zz` 无候选（is_no_match）
        let mut c = cfg();
        c.input.z_wildcard = false;
        let st = press(&cn(&c), 'z', &c).0;
        // 单键 z 无通配 → 空码：默认不取消（beep）、缓冲保留
        assert!(st.buffer == "z");
        let (s, out) = press(&st, 'z', &c);
        assert!(out.consumed);
        assert!(out.beep);
        assert_eq!(s.buffer, "zz");
        assert!(out.candidates.is_empty());
        assert_eq!(out.composition.as_ref().unwrap().text, "zz");
        // 空码状态按空格 → 上屏原码
        let (s2, out2) = press(&s, ' ', &c);
        assert_eq!(commit_text(&out2), Some("zz"));
        assert_eq!(s2.buffer, "");
        // 空码状态按退格 → 删一码，不蜂鸣
        let (s3, out3) = vkey(&s, vk::BACK, &c);
        assert_eq!(s3.buffer, "z");
        assert!(!out3.beep);

        // cancel_on_empty = true：空码立即结束组合（缓冲清空）+ 蜂鸣
        let mut c2 = cfg();
        c2.input.z_wildcard = false;
        c2.input.cancel_on_empty = true;
        let st2 = cn(&c2);
        // 第 1 个 z 即空码 → 立即取消组合 + 蜂鸣
        let (s4, out4) = press(&st2, 'z', &c2);
        assert!(out4.consumed && out4.beep);
        assert_eq!(s4.buffer, "");
        assert!(out4.composition.is_none() && out4.candidates.is_empty());
    }

    #[test]
    fn z_overflow_beeps_and_keeps_buffer() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in "zzz".chars() {
            let (s, out) = press(&st, ch, &c);
            st = s;
            if ch == 'z' && st.buffer == "zzz" {
                assert!(out.beep, "第 3 个 z 溢流应蜂鸣");
                assert!(out.candidates.is_empty());
                assert_eq!(out.composition.as_ref().unwrap().text, "zzz");
            }
        }
        // 退格恢复正常
        let (s, out) = vkey(&st, vk::BACK, &c);
        assert_eq!(s.buffer, "zz");
        assert!(!out.beep);
        assert_eq!(out.candidates.len(), 8);
    }

    #[test]
    fn second_third_candidate_keys() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in "wq".chars() {
            st = press(&st, ch, &c).0;
        }
        let q = WubiIndex::embedded().query("wq", QueryOptions::default());
        // `;` = 第二候选
        let (s, out) = press(&st, ';', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some(q.candidates[1].text.as_ref()));
        assert_eq!(s.buffer, "");
        // `'` = 第三候选
        let (s2, out2) = press(&st, '\'', &c);
        assert_eq!(commit_text(&out2), Some(q.candidates[2].text.as_ref()));
        assert_eq!(s2.buffer, "");
        // 候选不足 3 条的页按 `'`：消费 + 蜂鸣，组合保持
        let mut st3 = cn(&c);
        for ch in "wqiy".chars() {
            st3 = press(&st3, ch, &c).0;
        }
        let (s3, out3) = press(&st3, '\'', &c);
        assert!(out3.consumed && out3.beep && out3.commit.is_none());
        assert_eq!(s3, st3);
        // wqiy 只有 2 条：`;` 选第 2 条
        let (s4, out4) = press(&st3, ';', &c);
        assert_eq!(commit_text(&out4), Some("𠉎"));
        assert_eq!(s4.buffer, "");
    }

    // ---- 标点 ----

    #[test]
    fn idle_chinese_punctuation_follows_baseline_table() {
        let c = cfg();
        let st = cn(&c);
        let cases = [
            (',', "，", 0u8),
            ('.', "。", 0),
            (';', "；", 0),
            (':', "：", 0),
            ('?', "？", 0),
            ('!', "！", 0),
            ('(', "（）", 1),
            (')', "）", 0),
            ('[', "【】", 1),
            (']', "】", 0),
            ('{', "{}", 1),
            ('}', "}", 0),
            ('<', "《》", 1),
            ('>', "》", 0),
            ('\'', "‘’", 1),
            ('"', "“”", 1),
            ('\\', "、", 0),
            ('/', "、", 0),
            ('`', "·", 0),
            ('_', "——", 0),
            ('^', "……", 0),
            ('$', "￥", 0),
        ];
        for (ch, expect, caret) in cases {
            let (s, out) = press(&st, ch, &c);
            assert!(out.consumed, "ch={ch}");
            let cm = out
                .commit
                .as_ref()
                .unwrap_or_else(|| panic!("ch={ch} 无提交"));
            assert_eq!(cm.text.as_ref(), expect, "ch={ch}");
            assert_eq!(cm.caret_back, caret, "ch={ch}");
            assert_eq!(cm.raw.as_ref(), "", "ch={ch} 直接上屏 raw 为空");
            assert_eq!(s.buffer, "");
            assert!(out.composition.is_none());
        }
        // 未映射的半角标点：直通（不吞）
        for ch in ['-', '=', '+', '@', '#', '%', '&', '*', '|', '~'] {
            let (s, out) = press(&st, ch, &c);
            assert!(!out.consumed, "ch={ch}");
            assert!(out.commit.is_none(), "ch={ch}");
            assert_eq!(s, st);
        }
    }

    #[test]
    fn punctuation_auto_commits_first_candidate_while_composing() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in "wq".chars() {
            st = press(&st, ch, &c).0;
        }
        let (s, out) = press(&st, ',', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("你，"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wq");
        assert_eq!(s.buffer, "");
        // 开括号配对：上屏「你（）」且 caret_back = 1
        let (_, out2) = press(&st, '(', &c);
        assert_eq!(commit_text(&out2), Some("你（）"));
        assert_eq!(out2.commit.as_ref().unwrap().caret_back, 1);
        // 未映射标点（@）组合中也自动上屏首选 + 原字符
        let (_, out3) = press(&st, '@', &c);
        assert_eq!(commit_text(&out3), Some("你@"));
    }

    #[test]
    fn punctuation_auto_commit_off_cancels_and_emits_punct_only() {
        let mut c = cfg();
        c.input.punct_auto_commit = false;
        let mut st = cn(&c);
        for ch in "wq".chars() {
            st = press(&st, ch, &c).0;
        }
        let (s, out) = press(&st, ',', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("，"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "");
        assert_eq!(s.buffer, "");
    }

    #[test]
    fn punctuation_on_empty_code_commits_raw_plus_punct() {
        // z 通配关闭，缓冲 "zz" 无候选（不取消）：按逗号 → 原码 + 标点
        let mut c = cfg();
        c.input.z_wildcard = false;
        let mut st = cn(&c);
        for ch in "zz".chars() {
            st = press(&st, ch, &c).0;
        }
        let (s, out) = press(&st, ',', &c);
        assert_eq!(commit_text(&out), Some("zz，"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "zz");
        assert_eq!(s.buffer, "");
    }

    #[test]
    fn english_punct_toggle_via_chord_and_event() {
        let c = cfg();
        let st = cn(&c);
        // Ctrl+. 切换 chinese_punct（默认 Ctrl+.）
        let chord = KeyEvent::char('.').with_mods(Modifiers::CTRL);
        let (s, out) = step(&st, &InputEvent::Key(chord), &c);
        assert!(out.consumed);
        assert!(!s.chinese_punct);
        assert!(!out.mode.chinese_punct);
        // 英文标点态：`,` 直通
        let (_, out2) = press(&s, ',', &c);
        assert!(!out2.consumed);
        assert!(out2.commit.is_none());
        // 再切回：`,` → 「，」
        let (s3, _) = step(
            &s,
            &InputEvent::Key(KeyEvent::char('.').with_mods(Modifiers::CTRL)),
            &c,
        );
        assert!(s3.chinese_punct);
        let (_, out3) = press(&s3, ',', &c);
        assert_eq!(commit_text(&out3), Some("，"));
        // 外部事件 TogglePunct
        let (s4, out4) = step(&st, &InputEvent::TogglePunct, &c);
        assert!(out4.consumed && !s4.chinese_punct);
        // 非匹配的 Ctrl 组合键：Pass（不吞、不改状态）
        let (s5, out5) = step(
            &st,
            &InputEvent::Key(KeyEvent::char('c').with_mods(Modifiers::CTRL)),
            &c,
        );
        assert!(!out5.consumed && s5 == st);
        // Ctrl+Shift+. 不算 Ctrl+.（未启用 Shift）
        let ev = KeyEvent::char('.').with_mods(Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::NONE
        });
        let (s6, out6) = step(&st, &InputEvent::Key(ev), &c);
        assert!(!out6.consumed && s6 == st);
    }

    #[test]
    fn full_width_outputs() {
        let mut c = cfg();
        c.input.full_width = true;
        let st = State::new(&c).with_chinese(true);
        // 中文标点态 + 全角：`,` 仍，「@」→＠，空格 → U+3000
        let (_, out) = press(&st, ',', &c);
        assert_eq!(commit_text(&out), Some("，"));
        let (_, out) = press(&st, '@', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("＠"));
        let (_, out) = press(&st, ' ', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("\u{3000}"));
        // 英文标点态 + 全角：`,` → ，
        let s_en_punct = State {
            chinese_punct: false,
            ..st.clone()
        };
        let (_, out) = press(&s_en_punct, ',', &c);
        assert!(out.consumed);
        assert_eq!(commit_text(&out), Some("，"));
        // 外部事件切换全角
        let c_off = cfg();
        let st0 = cn(&c_off);
        let (s1, o1) = step(&st0, &InputEvent::ToggleFullWidth, &c_off);
        assert!(o1.consumed && s1.full_width && o1.mode.full_width);
        let (_, o2) = press(&st0, ' ', &c_off);
        assert!(!o2.consumed); // 半角态空格直通
    }

    #[test]
    fn full_width_direct_letters_digits_space_and_punct() {
        // 英文态 + 全角：字母/数字/空格/标点均由引擎输出全角
        let mut c = cfg();
        c.input.full_width = true;
        let en = State::new(&c); // 默认英文
        assert!(!en.chinese && en.full_width);
        for (ch, want) in [
            ('a', "ａ"),
            ('z', "ｚ"),
            ('0', "０"),
            ('9', "９"),
            (' ', "\u{3000}"),
            ('@', "＠"),
            ('.', "．"),
            (',', "，"),
        ] {
            let (n, out) = press(&en, ch, &c);
            assert!(out.consumed, "ch={ch:?}");
            assert_eq!(commit_text(&out), Some(want), "ch={ch:?}");
            assert!(
                !n.last_digit,
                "全角数字不清 last_digit 之外的语义 ch={ch:?}"
            );
        }
        // 英文全角数字后不触发「数字后句号变点」：`.` 仍是全角句点
        let (s1, o1) = press(&en, '1', &c);
        assert_eq!(commit_text(&o1), Some("１"));
        assert!(!s1.last_digit);
        let (_, o2) = press(&s1, '.', &c);
        assert_eq!(commit_text(&o2), Some("．"));

        // 中文态 + 全角：空闲数字/空格转全角；字母仍进入五笔组合
        let zh = State::new(&c).with_chinese(true);
        let (s2, o2) = press(&zh, '5', &c);
        assert!(o2.consumed);
        assert_eq!(commit_text(&o2), Some("５"));
        assert!(s2.buffer.is_empty());
        let (_, o3) = press(&zh, ' ', &c);
        assert!(o3.consumed);
        assert_eq!(commit_text(&o3), Some("\u{3000}"));
        let (s3, o4) = press(&zh, 'w', &c);
        assert!(o4.consumed);
        assert_eq!(s3.buffer, "w");
        assert!(o4.commit.is_none());

        // 半角：英文/中文空闲数字与空格直通（回归）
        let c0 = cfg();
        let zh0 = State::new(&c0).with_chinese(true);
        let (s4, o5) = press(&zh0, '5', &c0);
        assert!(!o5.consumed && s4.last_digit);
        let (_, o6) = press(&zh0, ' ', &c0);
        assert!(!o6.consumed);
    }

    #[test]
    fn traditional_flag_toggles_by_chord_and_state_machine_keeps_raw_text() {
        // 状态机只维护模式位与简体查询；候选/上屏的繁体转换由 Engine 输出层完成。
        let mut c = cfg();
        c.input.traditional = true;
        let en = State::new(&c);
        assert!(en.traditional);
        let zh = State::new(&c).with_chinese(true);
        assert!(zh.traditional);
        let (n, out) = press(&zh, 'w', &c);
        assert!(out.mode.traditional && n.traditional);
        // 状态机层保持简体/标点原样，转换责任在 Engine
        let c0 = cfg();
        let zh0 = State::new(&c0).with_chinese(true);
        let (_, p_trad) = press(&zh, ',', &c);
        let (_, p_simp) = press(&zh0, ',', &c0);
        assert_eq!(commit_text(&p_trad), commit_text(&p_simp));
        assert_eq!(commit_text(&p_trad), Some("，"));
        // 默认 Ctrl+Shift+F 切简繁；再次触发恢复
        let chord = KeyEvent::key(vk::KEY_A + 5).with_mods(Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::NONE
        });
        let (s2, o2) = step(&zh, &InputEvent::Key(chord.clone()), &c);
        assert!(o2.consumed && !s2.traditional && !o2.mode.traditional);
        let (s3, o3) = step(&s2, &InputEvent::Key(chord), &c);
        assert!(o3.consumed && s3.traditional && o3.mode.traditional);
    }

    // ---- 模式切换 / 失焦 ----

    #[test]
    fn ctrl_left_tap_toggles_chinese_commits_first_while_composing() {
        let c = cfg();
        let st = State::new(&c); // 默认英文
        let (s, out) = step(&st, &InputEvent::ModifierTap(ModifierKey::CtrlLeft), &c);
        assert!(out.consumed && s.chinese && out.mode.chinese);
        // 输入 wq 后切回英文：先提交首选「你」
        let mut sc = cn(&c);
        for ch in "wq".chars() {
            sc = press(&sc, ch, &c).0;
        }
        let (s2, out2) = step(&sc, &InputEvent::ModifierTap(ModifierKey::CtrlLeft), &c);
        assert!(out2.consumed);
        assert_eq!(commit_text(&out2), Some("你"));
        assert_eq!(out2.commit.as_ref().unwrap().raw.as_ref(), "wq");
        assert!(!s2.chinese && s2.buffer.is_empty());
        assert!(out2.composition.is_none());
        // 其它修饰键单按不切换（默认 ctrl_left）
        for m in [
            ModifierKey::CtrlRight,
            ModifierKey::ShiftLeft,
            ModifierKey::ShiftRight,
        ] {
            let (s3, out3) = step(&st, &InputEvent::ModifierTap(m), &c);
            assert!(!out3.consumed && !s3.chinese);
        }
        // 外部 ToggleChinese 等价
        let (s4, out4) = step(&st, &InputEvent::ToggleChinese, &c);
        assert!(out4.consumed && s4.chinese);
    }

    #[test]
    fn toggle_mode_key_variants() {
        // shift_single：左右 Shift 单按都切；Ctrl 不切
        let mut c = cfg();
        c.input.toggle_mode_key = ToggleModeKey::ShiftSingle;
        let st = State::new(&c);
        assert!(
            !step(&st, &InputEvent::ModifierTap(ModifierKey::CtrlLeft), &c)
                .0
                .chinese
        );
        assert!(
            step(&st, &InputEvent::ModifierTap(ModifierKey::ShiftLeft), &c)
                .0
                .chinese
        );
        assert!(
            step(&st, &InputEvent::ModifierTap(ModifierKey::ShiftRight), &c)
                .0
                .chinese
        );
        // shift_left：只有左 Shift
        let mut c2 = cfg();
        c2.input.toggle_mode_key = ToggleModeKey::ShiftLeft;
        assert!(
            step(&st, &InputEvent::ModifierTap(ModifierKey::ShiftLeft), &c2)
                .0
                .chinese
        );
        assert!(
            !step(&st, &InputEvent::ModifierTap(ModifierKey::ShiftRight), &c2)
                .0
                .chinese
        );
        // off：都不切
        let mut c3 = cfg();
        c3.input.toggle_mode_key = ToggleModeKey::Off;
        for m in [
            ModifierKey::CtrlLeft,
            ModifierKey::ShiftLeft,
            ModifierKey::ShiftRight,
        ] {
            let (s, out) = step(&st, &InputEvent::ModifierTap(m), &c3);
            assert!(!out.consumed && !s.chinese);
        }
    }

    #[test]
    fn focus_lost_commits_first_candidate() {
        let c = cfg();
        let mut st = cn(&c);
        for ch in "wq".chars() {
            st = press(&st, ch, &c).0;
        }
        let (s, out) = step(&st, &InputEvent::FocusLost, &c);
        assert_eq!(commit_text(&out), Some("你"));
        assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wq");
        assert_eq!(s.buffer, "");
        assert!(out.composition.is_none());
        // 空闲失焦：无提交、不消费
        let (_, out2) = step(&s, &InputEvent::FocusLost, &c);
        assert!(!out2.consumed && out2.commit.is_none());
        // 无候选（z 通配关闭）失焦：上屏原码，不丢字
        let mut c2 = cfg();
        c2.input.z_wildcard = false;
        let st2 = press(&cn(&c2), 'z', &c2).0;
        let (s2, out3) = step(&st2, &InputEvent::FocusLost, &c2);
        assert_eq!(commit_text(&out3), Some("z"));
        assert_eq!(out3.commit.as_ref().unwrap().raw.as_ref(), "z");
        assert_eq!(s2.buffer, "");
    }

    #[test]
    fn repeat_flag_keeps_same_behavior() {
        let c = cfg();
        let st = cn(&c);
        // 数字/翻页允许重复；字母重复同样追加（与首次一致）
        let (s1, out1) = step(
            &st,
            &InputEvent::Key(KeyEvent::char('a').with_repeat(true)),
            &c,
        );
        assert_eq!(s1.buffer, "a");
        assert!(out1.consumed);
        // 组合中翻页键重复
        let (s2, o2) = press(&s1, '=', &c);
        assert_eq!(s2.page, 1);
        let (s3, o3) = step(
            &s2,
            &InputEvent::Key(KeyEvent::char('=').with_repeat(true)),
            &c,
        );
        assert_eq!(s3.page, 2);
        assert!(o3.consumed);
        let _ = o2;
    }
}
