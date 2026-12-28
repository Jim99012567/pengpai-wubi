//! 五笔 86 查询与候选组装（T1.3）：在 [`Wubi86Tables`] 的有序字表上完成
//!「简码 + 全码 + 前缀」合并、`Z` 万能键展开、空码判定、排序/去重与分页切片。
//!
//! # 语义（与开发文档 §5.2 对应，落地细节见下）
//!
//! - **合法输入**：1–4 位 ASCII 字母 `a`–`z`（五笔 86 的 25 个键 + 通配键 `z`）。其余（空串、超长、`'`、
//!   大写、非 ASCII）一律返回 `invalid_input = true` 且无候选；`'` 归拼音通道（T1.8），不在本模块处理。
//! - **无 `z` 的确定码** `q`（长度 `L`）候选分三层，按层拼接（层内按分数降序）：
//!   1. `jian` 层：`jian{L}.tsv` 中码恰为 `q` 的简码字（`L = 1..=3`），来源 [`Source::WubiJian1`] /
//!      [`Source::WubiJian2`] / [`Source::WubiJian3`]；
//!   2. `exact` 层：全码恰为 `q` 的单字（`L = 3` 或 `4`，`chars.tsv`），来源 [`Source::WubiFull`]；
//!   3. `prefix` 层：全码以 `q` 开头的其余单字（`L < 4`，含 3 位与 4 位全码），来源 [`Source::WubiPrefix`]。
//!
//!   层内排序键：`分数降序 → 全码字典序升序 → 字码点升序`（全序，跨平台确定）。
//!   落在 `jian` 层的字不会再出现在同码的 `exact` / `prefix` 层（结构上保证同一次查询结果无重复文本）。
//! - **Z 万能键**：输入含 `z` 时把每个 `z` 依次替换为 `a`–`y`（表内码只含 `a`–`y`，`z` 分支必不命中，故不展开），
//!   对每个展开码做上述三层查询后**合并各层**、去重、按层拼接排序。`z` 个数 `k > 2` 时返回
//!   `z_overflow = true` 且无候选（限流，调用方提示）；配置关闭万能键时返回空结果（空码）。
//!   单键 `z`（`L = 1`）时，一级简码中 7 个「非全码前缀」字（以/有/不/为/这/我/发）会同时以简码层与
//!   其全码前缀层出现：按「保留分数高者，同分保留简码层」去重（`chars.tsv` 权重与 `jian1.tsv` 权重可不同）。
//! - **权重/加成**：`分数 = 系统权重(u32) + 加成(u32)`，用 `u64` 计算防溢出；[`Candidate::weight`] 写回
//!   饱和到 `u32::MAX`。加成经 [`CandidateBoost`] 注入（用户词库权重、最近上屏衰减在 T1.5/T1.9 组合后传入），
//!   默认 [`NoBoost`]。简码层整体优先于同码全码层（即使加成后分数更低）。
//! - **TOP N**：默认最多保留 [`DEFAULT_MAX_CANDIDATES`] 条（`truncated` 标记是否截断，`available` 为截断前
//!   候选总数）；[`WubiQueryResult::page`] 再按每页条数切片，`CandidatePage::total` 为可翻到的总数（即截断后条数）。
//! - **空码**：合法输入但无候选时 `candidates` 为空且 `invalid_input == false && z_overflow == false`
//!   （[`WubiQueryResult::is_no_match`]）；是否蜂鸣/取消组合由状态机（T1.5）按配置决定。[`WubiIndex::root_text`]
//!   给出键位助记词供空码提示/关于页使用。
//! - **`Candidate::wubi_code`**：恒为该字的全码（简码层也是全码）。UI 若要只显示「剩余编码」，
//!   用 `wubi_code.strip_prefix(输入码)`，非前缀简码字（如「以」c/nywy）则显示全码。
//!
//! # 索引
//!
//! `chars.tsv` / `jian*.tsv` 已按码升序排序（T1.2 校验保证），本模块用二分定位码区间（`O(log n)`），
//! 不复制 70k 条目；额外只建一张「简码字 → (全码, 全码权重)」小表（约 4.2k 项）。

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::OnceLock;

use crate::config::Config;
use crate::lexicon::UserWubiHit;
use crate::types::{Candidate, CandidatePage, Source};
use crate::wubi86::{CharEntry, JianEntry, Wubi86Tables};
use crate::wubi_phrases::WubiPhrases;

/// 默认最多保留的候选数（超出按排序截断为 top N；再由调用方按每页条数分页）。
pub const DEFAULT_MAX_CANDIDATES: usize = 100;
/// 输入中 `z` 的最大个数：`k > 2` 时限流（不展开，`z_overflow = true`）。
pub const MAX_Z_WILDCARDS: usize = 2;
/// 五笔码最大长度。
pub const MAX_CODE_LEN: usize = 4;

/// 候选加成来源：返回该候选文本的附加分（`0` = 无加成）。
///
/// 用户词库权重、最近上屏加成由上层合并为一个值传入（如 T1.9 的 `user_weight * 8 + recency_bonus`），
/// 本模块只负责 `系统权重 + 附加分` 的统一排序。单次查询内会对每个命中候选调用一次。
pub trait CandidateBoost {
    fn bonus(&self, text: &str) -> u32;

    /// 加成分上界（对所有文本 `bonus(text) <= bound`）；`None` = 未知（不做剪枝）。
    /// 单键 `z` 全表候选查询据此在静态权重降序表上提前截断（T4.4）。
    fn bonus_bound(&self) -> Option<u32> {
        None
    }

    /// 动态调频排序键（`input.dynamic_freq`；0 = 未近期使用）：同层内 **recent 大者优先**，
    /// 再按 `score` 降序。独立于静态权重，避免被 4.2e9 级字频淹没。
    fn recent_rank(&self, _text: &str) -> u32 {
        0
    }

    /// 动态调频上界（无近期记录返回 0，单字母/z 查询可恢复提前截断）。
    fn recent_bound(&self) -> u32 {
        0
    }
}

/// 屏蔽动态调频排序键的适配器（单字母/z 通配查询用）：保留原加成与剪枝上界，
/// 让静态权重降序表仍可提前截断（避免近期表存在时全表扫描拖慢单键延迟）。
struct NoRecent<'a>(&'a dyn CandidateBoost);

impl CandidateBoost for NoRecent<'_> {
    fn bonus(&self, text: &str) -> u32 {
        self.0.bonus(text)
    }

    fn bonus_bound(&self) -> Option<u32> {
        self.0.bonus_bound()
    }

    fn recent_rank(&self, _text: &str) -> u32 {
        0
    }

    fn recent_bound(&self) -> u32 {
        0
    }
}

/// 无加成（纯系统权重）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoBoost;

impl CandidateBoost for NoBoost {
    #[inline]
    fn bonus(&self, _text: &str) -> u32 {
        0
    }

    #[inline]
    fn bonus_bound(&self) -> Option<u32> {
        Some(0)
    }
}

/// 简易加成表（文本 → 附加分），供测试与上层适配使用；同文本重复 `insert` 以最后一次为准。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BonusTable {
    map: HashMap<Box<str>, u32>,
}

impl BonusTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, text: &str, bonus: u32) {
        self.map.insert(Box::from(text), bonus);
    }

    pub fn remove(&mut self, text: &str) -> Option<u32> {
        self.map.remove(text)
    }

    pub fn get(&self, text: &str) -> u32 {
        self.map.get(text).copied().unwrap_or(0)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl CandidateBoost for BonusTable {
    fn bonus(&self, text: &str) -> u32 {
        self.get(text)
    }

    fn bonus_bound(&self) -> Option<u32> {
        Some(self.map.values().copied().max().unwrap_or(0))
    }
}

/// 查询选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryOptions {
    /// 是否启用 `Z` 万能键（`input.z_wildcard`，默认开）。
    pub z_wildcard: bool,
    /// 最多保留的候选数（默认 [`DEFAULT_MAX_CANDIDATES`]；`0` = 不保留任何候选但 `available` 照常统计）。
    pub max_candidates: usize,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            z_wildcard: true,
            max_candidates: DEFAULT_MAX_CANDIDATES,
        }
    }
}

impl QueryOptions {
    /// 从配置取 `input.z_wildcard`；`max_candidates` 用默认值。
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            z_wildcard: cfg.input.z_wildcard,
            ..Self::default()
        }
    }

    pub fn with_z_wildcard(mut self, z_wildcard: bool) -> Self {
        self.z_wildcard = z_wildcard;
        self
    }

    pub fn with_max_candidates(mut self, max_candidates: usize) -> Self {
        self.max_candidates = max_candidates;
        self
    }
}

/// 一次五笔查询的结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WubiQueryResult {
    /// 排序后的候选（最多 `max_candidates` 条，按 `CandidatePage` 分页）。
    pub candidates: Vec<Candidate>,
    /// 截断前的候选总数（`>= candidates.len()`）。
    pub available: usize,
    /// 是否因 `max_candidates` 截断（`available > candidates.len()`）。
    pub truncated: bool,
    /// 输入非法（空串 / 超过 4 位 / 含 `a`–`z` 以外字符）。
    pub invalid_input: bool,
    /// 输入中 `z` 的个数（未启用万能键或输入非法时为 0）。
    pub z_wildcards: usize,
    /// `z` 个数超过 [`MAX_Z_WILDCARDS`]：限流，未展开（无候选）。
    pub z_overflow: bool,
}

impl WubiQueryResult {
    /// 无任何可展示候选（含非法输入 / Z 溢流）。
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    /// 是否为「空码」：输入合法、未发生 Z 溢流，但没有任何匹配候选。
    pub fn is_no_match(&self) -> bool {
        !self.invalid_input && !self.z_overflow && self.candidates.is_empty()
    }

    /// 按每页 `page_size` 条切出第 `page` 页（从 0 起）。
    ///
    /// - `page_size == 0` 视为 `1`；
    /// - `CandidatePage::total` = 本结果可翻到的候选总数（即 `candidates.len()`，受 `max_candidates` 截断）；
    /// - 越界页返回空 `items`（`has_next = false`，`has_prev = page > 0 && total > 0`）。
    pub fn page(&self, page: usize, page_size: usize) -> CandidatePage {
        let page_size = page_size.max(1);
        let total = self.candidates.len();
        let start = page.saturating_mul(page_size);
        let end = start.saturating_add(page_size).min(total);
        let items = if start < total {
            self.candidates[start..end].to_vec()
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
}

/// 展开候选加入用户五笔词条（T1.11，Engine 集成）：
/// - 仅处理确定码查询结果（非 `invalid_input`/`z_overflow`，且输入不含 `z`）；
/// - 用户 exact 命中（码恰等于输入）加入 `exact` 层，前缀命中加入 `prefix` 层；
///   层序保持 `jian → exact → prefix`（用户词不进入简码层）；
/// - 基础结果已含同文本候选时忽略用户命中（基础分数 = 系统权重 + 同文本加成 ≥ 用户加成）；
///   用户命中之间按文本去重；
/// - 层内按 `分数（加成）降序 → 全码字节序 → 文本（单字按码点、多字按 UTF-16 码序）升序`；
/// - 合并后按 `max_candidates` 重新截断，`available = 基础 available + 实际加入数`；
/// - 无新增命中时原样返回（不重排、不改任何字段）。
pub fn merge_user_wubi_hits(
    res: WubiQueryResult,
    input: &str,
    hits: &[UserWubiHit],
    max_candidates: usize,
) -> WubiQueryResult {
    merge_user_wubi_hits_with_boost(res, input, hits, max_candidates, &NoBoost)
}

/// 与 [`merge_user_wubi_hits`] 相同，但合并重排时保留动态调频排序键
/// （`input.dynamic_freq=true` 时近期上屏的词/字优先于同层其它候选；`NoBoost` = 关闭）。
pub fn merge_user_wubi_hits_with_boost(
    mut res: WubiQueryResult,
    input: &str,
    hits: &[UserWubiHit],
    max_candidates: usize,
    boost: &dyn CandidateBoost,
) -> WubiQueryResult {
    if hits.is_empty()
        || res.invalid_input
        || res.z_overflow
        || res.z_wildcards != 0
        || input.is_empty()
        || input.len() > MAX_CODE_LEN
        || !input.bytes().all(|b| b.is_ascii_lowercase())
    {
        return res;
    }
    let base_texts: HashSet<&str> = res.candidates.iter().map(|c| &*c.text).collect();
    // 内置四码词组最高分：同码精确用户命中若得分远低于词组（<2%，与 `finish` 过滤生僻单字同口径），
    // 不并入候选：避免偶然学到的薄词/历史导入种子（如 xtgf 的「缍」「绣球」）压住常用词组「终于」
    // 并阻止四码唯一自动上屏；与词组同量级的用户词仍保留并优先。
    let base_phrase_best = res
        .candidates
        .iter()
        .filter(|c| c.source == Source::WubiPhrase)
        .map(|c| c.weight)
        .max();
    const MANUAL_FLAG: u16 = 1 << 0;
    let mut accepted: Vec<(&UserWubiHit, bool)> = Vec::new();
    let mut seen_user: HashSet<&str> = HashSet::new();
    for h in hits {
        if h.text.is_empty()
            || h.wubi_code.is_empty()
            || h.wubi_code.len() > MAX_CODE_LEN
            || !h.wubi_code.bytes().all(|b| b.is_ascii_lowercase())
            || !h.wubi_code.starts_with(input)
        {
            continue;
        }
        if base_texts.contains(h.text.as_str()) || !seen_user.insert(h.text.as_str()) {
            continue;
        }
        let exact_hit = h.wubi_code == input;
        // 同码内置四码词组存在时：薄导入词（历史种子/批量导入）与薄单字用户命中让位；
        // 用户自行学习/造词的多字词（非导入，如 t30 的「好中」）仍保持用户词优先。
        const IMPORTED_FLAG: u16 = 1 << 5;
        // 用户手工词组（MANUAL；旧个人种子可能同时带 IMPORTED 位）即使权重较薄、与内置词组同码，
        // 也必须可输入并置顶；否则如「待办(tflw)」会被同码内置「第二轮」完全过滤、翻页也找不到。
        // 与高权重单字同码时不抢常用单字首选（用户词仍保留在后续候选），避免「测试」压过「您」；
        // 非 MANUAL 的导入/偶然学习低分词仍让位，避免旧批量种子覆盖常用系统词。
        let manual_exact = exact_hit
            && base_phrase_best.is_some()
            && (h.flags & MANUAL_FLAG) != 0
            && h.text.chars().count() > 1;
        let weak = base_phrase_best
            .is_some_and(|pw| u64::from(h.bonus).saturating_mul(50) < u64::from(pw));
        if exact_hit
            && weak
            && !manual_exact
            && ((h.flags & IMPORTED_FLAG) != 0 || h.text.chars().count() == 1)
        {
            continue;
        }
        accepted.push((h, exact_hit));
    }
    if accepted.is_empty() {
        return res;
    }
    let mut jian: Vec<Candidate> = Vec::new();
    let mut exact: Vec<(u32, Candidate)> = Vec::new();
    let mut prefix: Vec<(u32, Candidate)> = Vec::new();
    for c in std::mem::take(&mut res.candidates) {
        let recent = boost.recent_rank(&c.text);
        match c.source {
            Source::WubiJian1 | Source::WubiJian2 | Source::WubiJian3 => jian.push(c),
            Source::WubiFull | Source::WubiPhrase => exact.push((recent, c)),
            _ => prefix.push((recent, c)),
        }
    }
    let added = accepted.len();
    for (h, exact_hit) in accepted {
        let mut cand = Candidate::new(h.text.as_str(), Source::User)
            .with_wubi_code(h.wubi_code.as_str())
            .with_weight(h.bonus);
        if !h.pinyin_key.is_empty() {
            cand = cand.with_pinyin(h.pinyin_key.as_str());
        }
        // 手工多字词只豁免弱词过滤（保证可输入），不再用人为最大 recent 强制压过动态调频：
        // 同码基础字/词近期被选中时按真实累计频次排序；无近期记录时仍由 exact 层的 User 优先规则排在基础词组前。
        let recent = boost.recent_rank(&cand.text);
        if exact_hit {
            exact.push((recent, cand));
        } else {
            prefix.push((recent, cand));
        }
    }
    // 动态调频优先（近期上屏 > 未近期）；同近期度下用户词（同码精确命中）优先于基础词组，
    // 其余按分数（权重+加成）排序，保持既有「常用单字 > 低权重用户词 > 冷僻字」行为。
    // 只在并入用户命中需要重排时执行；无近期记录时与旧 `layer_cmp` 顺序完全一致。
    sort_merged_layer(&mut exact, true);
    sort_merged_layer(&mut prefix, false);
    let mut out: Vec<Candidate> =
        Vec::with_capacity((jian.len() + exact.len() + prefix.len()).min(max_candidates));
    for c in jian
        .into_iter()
        .chain(exact.into_iter().map(|(_, c)| c))
        .chain(prefix.into_iter().map(|(_, c)| c))
    {
        if out.len() >= max_candidates {
            break;
        }
        out.push(c);
    }
    let available = res.available + added;
    res.truncated = out.len() < available;
    res.available = available;
    res.candidates = out;
    res
}

/// 合并用户命中后的层内排序（共享单一 `sort_by` 单态化以控 DLL 体积）：
/// 近期排序键降序 →（仅 exact 层）用户词优先于内置词组 → 既有 `layer_cmp`。
fn sort_merged_layer(v: &mut [(u32, Candidate)], exact_layer: bool) {
    v.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| {
                if !exact_layer {
                    return Ordering::Equal;
                }
                match (a.1.source, b.1.source) {
                    (Source::User, Source::WubiPhrase) => Ordering::Less,
                    (Source::WubiPhrase, Source::User) => Ordering::Greater,
                    _ => Ordering::Equal,
                }
            })
            .then_with(|| layer_cmp(&a.1, &b.1))
    });
}

/// 层内并列时的文本次序：单字按码点（与基础层 `hit_cmp` 一致），多字按 UTF-16 码序。
fn cmp_text_tie(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars();
    let mut ib = b.chars();
    match (ia.next(), ia.next(), ib.next(), ib.next()) {
        (Some(ca), None, Some(cb), None) => ca.cmp(&cb),
        _ => crate::pinyin_query::cmp_utf16_units(a, b),
    }
}

/// 用户命中合并后的层内排序：分数（加成）降序 → 全码字节序 → 文本次序。
fn layer_cmp(a: &Candidate, b: &Candidate) -> Ordering {
    b.weight
        .cmp(&a.weight)
        .then_with(|| {
            a.wubi_code
                .as_deref()
                .unwrap_or("")
                .as_bytes()
                .cmp(b.wubi_code.as_deref().unwrap_or("").as_bytes())
        })
        .then_with(|| cmp_text_tie(&a.text, &b.text))
}

/// 一条命中（内部用，借用字表中的全码字符串，避免在排序阶段分配）。
#[derive(Debug, Clone, Copy)]
struct Hit<'a> {
    ch: char,
    /// 候选字全码（`Candidate::wubi_code` 提示；同分排序次序键之一）。
    code: &'a str,
    /// `系统权重 + 加成`（`u64`）。
    score: u64,
    /// 动态调频排序键（近期使用过 > 0）。
    recent: u32,
    source: Source,
}

impl Hit<'_> {
    fn into_candidate(self) -> Candidate {
        let mut buf = [0u8; 4];
        let text: &str = self.ch.encode_utf8(&mut buf);
        Candidate::new(text, self.source)
            .with_wubi_code(self.code)
            .with_weight(self.score.min(u64::from(u32::MAX)) as u32)
    }
}

/// 层内排序：动态调频（近期使用）优先 → 分数降序 → 全码升序 → 字码点升序（全序）。
fn hit_cmp(a: &Hit<'_>, b: &Hit<'_>) -> Ordering {
    b.recent
        .cmp(&a.recent)
        .then_with(|| b.score.cmp(&a.score))
        .then_with(|| a.code.cmp(b.code))
        .then_with(|| a.ch.cmp(&b.ch))
}

/// 取 `v` 中按 [`hit_cmp`] 最优的 `k` 条并排序返回（`select_nth` 避免全排序）。
fn top_k(mut v: Vec<Hit<'_>>, k: usize) -> Vec<Hit<'_>> {
    if k == 0 || v.is_empty() {
        return Vec::new();
    }
    if v.len() > k {
        // 下标 k 处为第 k+1 优；[0..k) 即最优 k 条。
        v.select_nth_unstable_by(k, hit_cmp);
        v.truncate(k);
    }
    v.sort_unstable_by(hit_cmp);
    v
}

#[inline]
fn make_hit<'a>(
    ch: char,
    code: &'a str,
    weight: u32,
    source: Source,
    boost: &dyn CandidateBoost,
) -> Hit<'a> {
    let mut buf = [0u8; 4];
    let text: &str = ch.encode_utf8(&mut buf);
    let score = u64::from(weight) + u64::from(boost.bonus(text));
    Hit {
        ch,
        code,
        score,
        recent: boost.recent_rank(text),
        source,
    }
}

#[derive(Default)]
struct Hits<'a> {
    jian: Vec<Hit<'a>>,
    exact: Vec<Hit<'a>>,
    prefix: Vec<Hit<'a>>,
    /// 4 码词组命中（PT 基础词组表；与 exact 单字同权排序）。
    phrases: Vec<PhraseHit<'a>>,
}

/// 词组命中（借用词组表文本池，零分配）。
#[derive(Debug, Clone, Copy)]
struct PhraseHit<'a> {
    text: &'a str,
    code: crate::ShortStr<5>,
    score: u64,
    recent: u32,
}

impl PhraseHit<'_> {
    fn into_candidate(self) -> Candidate {
        Candidate::new(self.text, Source::WubiPhrase)
            .with_wubi_code(self.code.as_str())
            .with_weight(self.score.min(u64::from(u32::MAX)) as u32)
    }
}

/// `code` 的严格前缀开区间上界：末字节 +1（`a`–`y` → `b`–`z`；字表码只含 `a`–`y`，`z` 作开区间上界安全）。
fn prefix_upper(code: &str) -> String {
    let mut bytes = code.as_bytes().to_vec();
    if let Some(last) = bytes.last_mut() {
        *last += 1;
    }
    String::from_utf8(bytes).expect("ascii code")
}

/// 按字表静态权重降序排列索引（`letter_base` 与 `single_z_base` 共用同一单态化，省 DLL 体积）。
fn sort_indices_by_weight_desc(tables: &Wubi86Tables, v: &mut [u32]) {
    v.sort_unstable_by_key(|&i| std::cmp::Reverse(tables.chars[i as usize].weight));
}

/// `jian` 中码恰为 `code` 的连续切片（`jian` 已按码升序）。
fn jian_slice<'a>(jian: &'a [JianEntry], code: &str) -> &'a [JianEntry] {
    let start = jian.partition_point(|e| &*e.code < code);
    let mut end = start;
    while end < jian.len() && &*jian[end].code == code {
        end += 1;
    }
    &jian[start..end]
}

/// 对输入中每个 `z` 依次替换为 `a`–`y` 枚举所有展开码（长度不变，字典序）。
///
/// 仅在 `z` 个数为 `1` 或 `2` 时调用；`z` 在表内永不命中，展开 `a`–`z` 与 `a`–`y` 结果相同。
fn expand_z(input: &str, mut f: impl FnMut(&str)) {
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut buf = [0u8; MAX_CODE_LEN];
    buf[..n].copy_from_slice(bytes);
    let mut zpos = [0usize; MAX_Z_WILDCARDS];
    let mut zcount = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'z' {
            if zcount < MAX_Z_WILDCARDS {
                zpos[zcount] = i;
            }
            zcount += 1;
        }
    }
    match zcount {
        1 => {
            let i = zpos[0];
            for c in b'a'..=b'y' {
                buf[i] = c;
                f(std::str::from_utf8(&buf[..n]).expect("ascii code"));
            }
        }
        2 => {
            let (i, j) = (zpos[0], zpos[1]);
            for c1 in b'a'..=b'y' {
                buf[i] = c1;
                for c2 in b'a'..=b'y' {
                    buf[j] = c2;
                    f(std::str::from_utf8(&buf[..n]).expect("ascii code"));
                }
            }
        }
        _ => {}
    }
}

/// 单键 `z` 静态权重降序索引（`chars` 下标；懒构建一次，约 280 KB）。
/// T4.4：全通配查询原本每次扫描/收集 7 万条 `Hit`（~2.1 ms）；有加成分上界时按权重降序
/// 扫描并在 `weight + bound < 当前第 k 名分数` 处截断（实测只扫约 100 条）。
#[derive(Debug, Clone, Default)]
struct SingleZBase {
    exact: Vec<u32>,
    prefix: Vec<u32>,
}

/// `BinaryHeap` 用包装：按 [`hit_cmp`] 排序，堆顶为「最差」候选（分数最低）。
#[derive(Clone, Copy)]
struct HeapHit<'a>(Hit<'a>);

impl PartialEq for HeapHit<'_> {
    fn eq(&self, other: &Self) -> bool {
        hit_cmp(&self.0, &other.0) == Ordering::Equal
    }
}
impl Eq for HeapHit<'_> {}
impl Ord for HeapHit<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        hit_cmp(&self.0, &other.0)
    }
}
impl PartialOrd for HeapHit<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 从静态权重降序表选出前 `k` 条（剪枝：`weight + bound < 堆顶分数` 即停；跳过 `dropped`）。
#[allow(clippy::too_many_arguments)]
fn select_z_tier<'a>(
    tables: &'a Wubi86Tables,
    base: &[u32],
    k: usize,
    source: Source,
    boost: &dyn CandidateBoost,
    bound: u32,
    dropped: &[char],
) -> Vec<Hit<'a>> {
    if k == 0 || base.is_empty() {
        return Vec::new();
    }
    let mut heap: BinaryHeap<HeapHit<'a>> = BinaryHeap::with_capacity(k);
    for &idx in base {
        let e = &tables.chars[idx as usize];
        if !dropped.is_empty() && dropped.contains(&e.ch) {
            continue;
        }
        if heap.len() == k {
            // 静态表按系统权重非增；调用方已屏蔽动态调频（`NoRecent`），后续条目系统权重
            // <= 当前，无法越过堆顶即停。
            let worst = heap.peek().map_or(0, |h| h.0.score);
            if u64::from(e.weight) + u64::from(bound) < worst {
                break;
            }
        }
        let hit = make_hit(e.ch, &e.code, e.weight, source, boost);
        if heap.len() < k {
            heap.push(HeapHit(hit));
        } else if let Some(top) = heap.peek() {
            if hit_cmp(&hit, &top.0) == Ordering::Less {
                heap.pop();
                heap.push(HeapHit(hit));
            }
        }
    }
    let mut out: Vec<Hit<'a>> = heap.into_iter().map(|h| h.0).collect();
    out.sort_unstable_by(hit_cmp);
    out
}

/// 五笔 86 查询索引（借用只读字表，不复制字表条目）。
#[derive(Debug, Clone)]
pub struct WubiIndex<'a> {
    tables: &'a Wubi86Tables,
    /// 4 码词组表（首次 4 码查询懒加载 `dict/base_phrases.pphr`；`new()` 禁用词组）。
    phrases: OnceLock<Option<WubiPhrases>>,
    phrases_enabled: bool,
    /// 简码字 → `(全码, 全码权重)`：生成候选项 `wubi_code` 提示、单键 `z` 去重比较。
    jian_full: HashMap<char, (&'a str, u32)>,
    /// 单键 `z` 静态表（首次查询时构建）。
    single_z: OnceLock<SingleZBase>,
    /// 单字母（a–y）前缀层静态权重降序表（按首字母懒构建；仅当字表无 1 字母全码时启用）。
    letter_bases: [OnceLock<Vec<u32>>; 25],
    /// 字表是否存在 1 字母全码（exact 层；T1 数据为 3/4 字母，保留兼容判断）。
    chars_have_len1: bool,
}

impl<'a> WubiIndex<'a> {
    /// 基于已校验的字表建索引（O(n) 一次扫描，仅建约 4.2k 项的简码字全码表）。
    pub fn new(tables: &'a Wubi86Tables) -> Self {
        let mut jian_chars: HashMap<char, ()> = HashMap::new();
        for e in tables
            .jian1
            .iter()
            .chain(tables.jian2.iter())
            .chain(tables.jian3.iter())
        {
            jian_chars.insert(e.ch, ());
        }
        let mut jian_full: HashMap<char, (&'a str, u32)> = HashMap::with_capacity(jian_chars.len());
        for e in &tables.chars {
            if jian_chars.contains_key(&e.ch) {
                jian_full.insert(e.ch, (&e.code, e.weight));
            }
        }
        Self {
            tables,
            phrases: OnceLock::new(),
            phrases_enabled: false,
            jian_full,
            single_z: OnceLock::new(),
            letter_bases: std::array::from_fn(|_| OnceLock::new()),
            chars_have_len1: tables.chars.iter().any(|e| e.code.len() == 1),
        }
    }

    /// 带显式词组表的索引（单测/特殊数据）。
    pub fn new_with_phrases(tables: &'a Wubi86Tables, phrases: WubiPhrases) -> Self {
        let mut this = Self::new(tables);
        this.phrases_enabled = true;
        let _ = this.phrases.set(Some(phrases));
        this
    }

    /// 仓库内嵌字表对应的全局索引（首次调用时构建一次）；词组表在首次 4 码查询时懒加载。
    pub fn embedded() -> &'static WubiIndex<'static> {
        static INDEX: OnceLock<WubiIndex<'static>> = OnceLock::new();
        INDEX.get_or_init(|| {
            let mut idx = WubiIndex::new(Wubi86Tables::embedded());
            idx.phrases_enabled = true;
            idx
        })
    }

    /// 词组表（懒加载一次；文件缺失为 `None`）。
    fn phrases(&self) -> Option<&WubiPhrases> {
        if !self.phrases_enabled {
            return None;
        }
        self.phrases
            .get_or_init(crate::wubi_phrases::load_configured)
            .as_ref()
    }

    pub fn tables(&self) -> &'a Wubi86Tables {
        self.tables
    }

    /// 键位助记词（`roots.tsv`；空码提示/关于页用）；非 a–y 键返回 `None`。
    pub fn root_text(&self, key: char) -> Option<&'a str> {
        self.tables
            .roots
            .iter()
            .find(|r| r.key == key)
            .map(|r| &*r.text)
    }

    /// 查 `chars` 中全码以 `lower` 为前缀（含恰等于 `lower`）的连续区间。
    fn char_range(&self, lower: &str) -> &'a [CharEntry] {
        let chars: &'a [CharEntry] = &self.tables.chars;
        let upper = prefix_upper(lower);
        let start = chars.partition_point(|e| &*e.code < lower);
        let end = chars.partition_point(|e| &*e.code < upper.as_str());
        &chars[start..end]
    }

    /// `input` 是否仍可继续输入成更长的确定五笔码（1–3 位小写 a–y）。
    /// 当前前缀可能暂时没有候选（例如 `esm`），但后续输入可组成单字全码或四码词组（`esmq`）。
    pub fn has_longer_code_prefix(&self, input: &str) -> bool {
        if input.is_empty()
            || input.len() >= MAX_CODE_LEN
            || !input.bytes().all(|b| (b'a'..=b'y').contains(&b))
        {
            return false;
        }
        if self
            .char_range(input)
            .iter()
            .any(|e| e.code.len() > input.len())
        {
            return true;
        }
        self.phrases().is_some_and(|p| p.has_longer_prefix(input))
    }

    /// 无 `z` 的确定码查询（`code` 仅含 `a`–`y`、长度 1–4）。
    fn scan_concrete(&'a self, code: &str, boost: &dyn CandidateBoost, hits: &mut Hits<'a>) {
        let l = code.len();
        let tables: &'a Wubi86Tables = self.tables;
        let jian_entries: &'a [JianEntry] = match l {
            1 => jian_slice(&tables.jian1, code),
            2 => jian_slice(&tables.jian2, code),
            3 => jian_slice(&tables.jian3, code),
            _ => &[],
        };
        if !jian_entries.is_empty() {
            let source = match l {
                1 => Source::WubiJian1,
                2 => Source::WubiJian2,
                _ => Source::WubiJian3,
            };
            for e in jian_entries {
                let (full_code, _full_weight) = self
                    .jian_full
                    .get(&e.ch)
                    .copied()
                    .unwrap_or((&e.code, e.weight));
                hits.jian
                    .push(make_hit(e.ch, full_code, e.weight, source, boost));
            }
        }
        for e in self.char_range(code) {
            let clen = e.code.len();
            // 同字已在简码层（仅异常字表可能出现全码长度 == 简码长度）→ 简码层优先，跳过
            let in_jian = jian_entries.iter().any(|j| j.ch == e.ch);
            if clen == l {
                if !in_jian {
                    hits.exact
                        .push(make_hit(e.ch, &e.code, e.weight, Source::WubiFull, boost));
                }
            } else if l < MAX_CODE_LEN && !in_jian {
                hits.prefix
                    .push(make_hit(e.ch, &e.code, e.weight, Source::WubiPrefix, boost));
            }
        }
        if l == MAX_CODE_LEN {
            if let Some(phrases) = self.phrases() {
                for (text, weight) in phrases.exact(code) {
                    let score = u64::from(weight) + u64::from(boost.bonus(text));
                    hits.phrases.push(PhraseHit {
                        text,
                        code: crate::ShortStr::new(code),
                        score,
                        recent: boost.recent_rank(text),
                    });
                }
            }
        }
    }

    /// 单字母（a–y）前缀层静态权重降序表（按首字母懒构建并缓存）。
    fn letter_base(&self, letter: u8) -> &[u32] {
        let idx = usize::from(letter.saturating_sub(b'a'));
        self.letter_bases[idx].get_or_init(|| {
            let tables = self.tables;
            let buf = [letter];
            let ls = std::str::from_utf8(&buf).unwrap_or("a");
            let jian_entries = jian_slice(&tables.jian1, ls);
            let mut v: Vec<u32> = Vec::new();
            for (i, e) in tables.chars.iter().enumerate() {
                if e.code.as_bytes().first() != Some(&letter) {
                    continue;
                }
                if jian_entries.iter().any(|j| j.ch == e.ch) {
                    continue;
                }
                v.push(i as u32);
            }
            sort_indices_by_weight_desc(tables, &mut v);
            v
        })
    }

    /// 单字母（a–y，非 z）快速路径（T4.4；与 `scan_concrete` 1 字母码 + `finish` 等价）：
    /// 简码层 1 条 + 前缀层在按首字母权重降序表上按加成分上界剪枝选 top。
    fn query_single_letter(
        &self,
        letter: u8,
        boost: &dyn CandidateBoost,
        opts: QueryOptions,
        bound: u32,
        mut res: WubiQueryResult,
    ) -> WubiQueryResult {
        let tables: &Wubi86Tables = self.tables;
        let buf = [letter];
        let ls = std::str::from_utf8(&buf).unwrap_or("a");
        let mut jian_hits: Vec<Hit<'_>> = Vec::new();
        for e in jian_slice(&tables.jian1, ls) {
            let (full_code, _full_weight) = self
                .jian_full
                .get(&e.ch)
                .copied()
                .unwrap_or((&e.code, e.weight));
            jian_hits.push(make_hit(
                e.ch,
                full_code,
                e.weight,
                Source::WubiJian1,
                boost,
            ));
        }
        let base = self.letter_base(letter);
        let available = jian_hits.len() + base.len();
        let mut remaining = opts.max_candidates;
        let jian_taken = remaining.min(jian_hits.len());
        remaining -= jian_taken;
        let prefix_hits = if remaining > 0 && !base.is_empty() {
            let k = remaining.min(base.len());
            select_z_tier(tables, base, k, Source::WubiPrefix, boost, bound, &[])
        } else {
            Vec::new()
        };
        let hits = Hits {
            jian: jian_hits,
            exact: Vec::new(),
            prefix: prefix_hits,
            phrases: Vec::new(),
        };
        self.finish(hits, opts, &mut res);
        res.available = available;
        res.truncated = res.candidates.len() < available;
        res
    }

    /// 单键 `z` 的静态权重降序表（按需构建一次）。
    fn single_z_base(&self) -> &SingleZBase {
        self.single_z.get_or_init(|| {
            let tables = self.tables;
            let mut exact: Vec<u32> = Vec::new();
            let mut prefix: Vec<u32> = Vec::with_capacity(tables.chars.len());
            for (i, e) in tables.chars.iter().enumerate() {
                let first = e.code.as_bytes().first().copied().unwrap_or(b'a');
                let buf = [first];
                let ls = std::str::from_utf8(&buf).unwrap_or("a");
                let jian_entries = jian_slice(&tables.jian1, ls);
                if jian_entries.iter().any(|j| j.ch == e.ch) {
                    continue;
                }
                if e.code.len() == 1 {
                    exact.push(i as u32);
                } else {
                    prefix.push(i as u32);
                }
            }
            sort_indices_by_weight_desc(tables, &mut exact);
            sort_indices_by_weight_desc(tables, &mut prefix);
            SingleZBase { exact, prefix }
        })
    }

    /// 单键 `z` 快速路径（T4.4；语义与 `expand_z` 全展开 + `dedupe_single_z` + `finish` 等价）：
    /// 简码层 25 条现算并按原规则去重 → exact/prefix 层在静态权重降序表上按加成分上界剪枝选 top。
    fn query_single_z(
        &self,
        boost: &dyn CandidateBoost,
        opts: QueryOptions,
        bound: u32,
        mut res: WubiQueryResult,
    ) -> WubiQueryResult {
        let tables: &Wubi86Tables = self.tables;
        // 1) 简码层（a..=y 展开与 scan_concrete 顺序一致）
        let mut jian_hits: Vec<Hit<'_>> = Vec::new();
        for c in b'a'..=b'y' {
            let buf = [c];
            let ls = std::str::from_utf8(&buf).unwrap_or("a");
            for e in jian_slice(&tables.jian1, ls) {
                let (full_code, _full_weight) = self
                    .jian_full
                    .get(&e.ch)
                    .copied()
                    .unwrap_or((&e.code, e.weight));
                jian_hits.push(make_hit(
                    e.ch,
                    full_code,
                    e.weight,
                    Source::WubiJian1,
                    boost,
                ));
            }
        }
        // 2) 跨层去重决策（等价 dedupe_single_z：7 个非全码前缀一级简码字比较两层分数）
        let mut drop_jian: Vec<char> = Vec::new();
        let mut drop_other: Vec<char> = Vec::new();
        for j in &jian_hits {
            let Some(&(full_code, full_weight)) = self.jian_full.get(&j.ch) else {
                continue;
            };
            let Some(jian1) = tables.jian1.iter().find(|e| e.ch == j.ch) else {
                continue;
            };
            if full_code.starts_with(&*jian1.code) {
                continue;
            }
            let mut buf = [0u8; 4];
            let text: &str = j.ch.encode_utf8(&mut buf);
            let other_score = u64::from(full_weight) + u64::from(boost.bonus(text));
            let other_recent = boost.recent_rank(text);
            if other_recent > j.recent || (other_recent == j.recent && other_score > j.score) {
                drop_jian.push(j.ch);
            } else {
                drop_other.push(j.ch);
            }
        }
        if !drop_jian.is_empty() {
            jian_hits.retain(|h| !drop_jian.contains(&h.ch));
        }
        // 3) exact / prefix 层（按 finish 的层级顺序与剩余名额）
        let base = self.single_z_base();
        let exact_total = if drop_other.is_empty() {
            base.exact.len()
        } else {
            base.exact
                .iter()
                .filter(|&&i| !drop_other.contains(&tables.chars[i as usize].ch))
                .count()
        };
        let prefix_total = if drop_other.is_empty() {
            base.prefix.len()
        } else {
            base.prefix
                .iter()
                .filter(|&&i| !drop_other.contains(&tables.chars[i as usize].ch))
                .count()
        };
        let available = jian_hits.len() + exact_total + prefix_total;
        let mut remaining = opts.max_candidates;
        let jian_taken = remaining.min(jian_hits.len());
        remaining -= jian_taken;
        let exact_hits = if remaining > 0 && exact_total > 0 {
            let k = remaining.min(exact_total);
            let v = select_z_tier(
                tables,
                &base.exact,
                k,
                Source::WubiFull,
                boost,
                bound,
                &drop_other,
            );
            remaining -= k;
            v
        } else {
            Vec::new()
        };
        let prefix_hits = if remaining > 0 && prefix_total > 0 {
            let k = remaining.min(prefix_total);
            select_z_tier(
                tables,
                &base.prefix,
                k,
                Source::WubiPrefix,
                boost,
                bound,
                &drop_other,
            )
        } else {
            Vec::new()
        };
        let hits = Hits {
            jian: jian_hits,
            exact: exact_hits,
            prefix: prefix_hits,
            phrases: Vec::new(),
        };
        self.finish(hits, opts, &mut res);
        res.available = available;
        res.truncated = res.candidates.len() < available;
        res
    }

    /// 单键 `z`（`L = 1`）跨展开去重：一级简码中非全码前缀的字同时出现在简码层与其全码首字母展开的
    /// 前缀（或全码）层。同文本保留分数高者；同分保留简码层（来源优先级）。
    #[allow(dead_code)]
    fn dedupe_single_z(&'a self, hits: &mut Hits<'a>, boost: &dyn CandidateBoost) {
        let mut drop_jian: Vec<char> = Vec::new();
        let mut drop_other: Vec<char> = Vec::new();
        for j in &hits.jian {
            let Some(&(full_code, full_weight)) = self.jian_full.get(&j.ch) else {
                continue;
            };
            let Some(jian1) = self.tables.jian1.iter().find(|e| e.ch == j.ch) else {
                continue;
            };
            if full_code.starts_with(&*jian1.code) {
                continue; // 同一次展开内已排除（码表校验保证简码字不在前缀层重复）
            }
            let mut buf = [0u8; 4];
            let text: &str = j.ch.encode_utf8(&mut buf);
            let other_score = u64::from(full_weight) + u64::from(boost.bonus(text));
            let other_recent = boost.recent_rank(text);
            if other_recent > j.recent || (other_recent == j.recent && other_score > j.score) {
                drop_jian.push(j.ch);
            } else {
                drop_other.push(j.ch);
            }
        }
        if !drop_jian.is_empty() {
            hits.jian.retain(|h| !drop_jian.contains(&h.ch));
        }
        if !drop_other.is_empty() {
            hits.exact.retain(|h| !drop_other.contains(&h.ch));
            hits.prefix.retain(|h| !drop_other.contains(&h.ch));
        }
    }

    fn finish(&self, hits: Hits<'_>, opts: QueryOptions, res: &mut WubiQueryResult) {
        let max = opts.max_candidates;
        let Hits {
            jian,
            mut exact,
            prefix,
            mut phrases,
        } = hits;
        // 4 码词组存在时剔除权重远低于首选词组的生僻单字（<2%），避免词组被重码生僻字挤占、
        // 也让「四码唯一自动上屏」对常见词组生效（普通常用字仍保留参与重码）。
        if !phrases.is_empty() {
            let top_phrase = phrases.iter().map(|p| p.score).max().unwrap_or(0);
            if top_phrase > 0 {
                exact.retain(|h| h.score.saturating_mul(50) >= top_phrase);
            }
        }
        let mut exact_cands: Vec<(u32, u64, Candidate)> =
            Vec::with_capacity(exact.len() + phrases.len());
        for h in exact {
            exact_cands.push((h.recent, h.score, h.into_candidate()));
        }
        for p in phrases.drain(..) {
            exact_cands.push((p.recent, p.score, p.into_candidate()));
        }
        exact_cands.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| {
                    a.2.wubi_code
                        .as_deref()
                        .unwrap_or("")
                        .as_bytes()
                        .cmp(b.2.wubi_code.as_deref().unwrap_or("").as_bytes())
                })
                .then_with(|| cmp_text_tie(&a.2.text, &b.2.text))
        });
        let available = jian.len() + exact_cands.len() + prefix.len();
        let mut out: Vec<Candidate> = Vec::with_capacity(available.min(max));
        let mut remaining = max;
        let kept = top_k(jian, remaining);
        remaining -= kept.len();
        out.extend(kept.into_iter().map(Hit::into_candidate));
        let take = remaining.min(exact_cands.len());
        out.extend(exact_cands.into_iter().take(take).map(|(_, _, c)| c));
        remaining -= take;
        let kept = top_k(prefix, remaining);
        out.extend(kept.into_iter().map(Hit::into_candidate));
        res.available = available;
        res.truncated = out.len() < available;
        res.candidates = out;
    }

    /// 按默认选项查询（无加成）。
    pub fn query(&self, input: &str, opts: QueryOptions) -> WubiQueryResult {
        self.query_with(input, opts, &NoBoost)
    }

    /// 查询并注入候选加成（用户权重 / 最近上屏等）。
    pub fn query_with(
        &self,
        input: &str,
        opts: QueryOptions,
        boost: &dyn CandidateBoost,
    ) -> WubiQueryResult {
        let mut res = WubiQueryResult::default();
        let bytes = input.as_bytes();
        if bytes.is_empty()
            || bytes.len() > MAX_CODE_LEN
            || bytes.iter().any(|&b| !b.is_ascii_lowercase())
        {
            res.invalid_input = true;
            return res;
        }
        let zs = bytes.iter().filter(|&&b| b == b'z').count();
        res.z_wildcards = zs;
        if zs == 0 {
            if bytes.len() == 1 && (b'a'..=b'y').contains(&bytes[0]) && !self.chars_have_len1 {
                if let Some(bound) = boost.bonus_bound() {
                    // 单字母前缀层很大：屏蔽动态调频排序键以保留静态权重剪枝（热路径性能预算）。
                    let masked = NoRecent(boost);
                    return self.query_single_letter(bytes[0], &masked, opts, bound, res);
                }
            }
            let mut hits = Hits::default();
            self.scan_concrete(input, boost, &mut hits);
            self.finish(hits, opts, &mut res);
            return res;
        }
        if zs > MAX_Z_WILDCARDS {
            res.z_overflow = true;
            return res;
        }
        if !opts.z_wildcard {
            return res;
        }
        // z 通配会展开多组代码：同样屏蔽动态调频排序键（保留剪枝/性能），
        // 动态调频只影响常规确定码与拼音候选。
        let masked = NoRecent(boost);
        let boost = &masked;
        if bytes == b"z" {
            if let Some(bound) = boost.bonus_bound() {
                return self.query_single_z(boost, opts, bound, res);
            }
        }
        let mut hits = Hits::default();
        expand_z(input, |code| self.scan_concrete(code, boost, &mut hits));
        if bytes.len() == 1 {
            self.dedupe_single_z(&mut hits, boost);
        }
        self.finish(hits, opts, &mut res);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn idx() -> &'static WubiIndex<'static> {
        WubiIndex::embedded()
    }

    fn q(code: &str) -> WubiQueryResult {
        idx().query(code, QueryOptions::default())
    }

    type Row<'a> = (&'a str, Source, &'a str, u32);

    fn top<'a>(r: &'a WubiQueryResult, n: usize) -> Vec<Row<'a>> {
        r.candidates
            .iter()
            .take(n)
            .map(|c| {
                (
                    &*c.text,
                    c.source,
                    c.wubi_code.as_deref().unwrap_or(""),
                    c.weight,
                )
            })
            .collect()
    }

    fn texts(r: &WubiQueryResult) -> Vec<&str> {
        r.candidates.iter().map(|c| &*c.text).collect()
    }

    fn find<'a>(r: &'a WubiQueryResult, text: &str) -> Vec<&'a Candidate> {
        r.candidates.iter().filter(|c| &*c.text == text).collect()
    }

    use Source::{WubiFull, WubiJian1, WubiJian2, WubiJian3, WubiPhrase, WubiPrefix};

    #[test]
    fn longer_code_prefix_detects_phrase_continuation() {
        let i = idx();
        // esm 本身无候选，但可续成四码词组 esmq（采购/采风）。
        assert!(q("esm").is_no_match());
        assert!(i.has_longer_code_prefix("esm"));
        assert!(!i.has_longer_code_prefix("esmq"));
        assert!(!i.has_longer_code_prefix(""));
        assert!(!i.has_longer_code_prefix("zz"));
    }

    #[test]
    fn golden_single_letter_a() {
        let r = q("a");
        assert_eq!(r.available, 4450);
        assert_eq!(r.candidates.len(), DEFAULT_MAX_CANDIDATES);
        assert!(r.truncated && !r.invalid_input && !r.z_overflow);
        assert_eq!(r.z_wildcards, 0);
        assert_eq!(
            top(&r, 10),
            vec![
                ("工", WubiJian1, "aaaa", 99454797),
                ("区", WubiPrefix, "aqi", 1730000000),
                ("或", WubiPrefix, "akgd", 1250000000),
                ("其", WubiPrefix, "adwu", 1150000000),
                ("花", WubiPrefix, "awxb", 598000000),
                ("项", WubiPrefix, "admy", 494000000),
                ("节", WubiPrefix, "abj", 461000000),
                ("式", WubiPrefix, "aad", 429000000),
                ("七", WubiPrefix, "agn", 406000000),
                ("共", WubiPrefix, "awu", 382000000),
            ]
        );
        // 工（一级简码）只出现一次，不会同时出现在前缀层
        assert_eq!(find(&r, "工").len(), 1);
        // 第 96–100 名（用于分页断言）
        assert_eq!(
            &texts(&r)[95..100],
            &["莲", "藝", "勤", "芯", "苗"] as &[&str]
        );
        // 无重复文本
        let mut ts = texts(&r);
        ts.sort_unstable();
        ts.dedup();
        assert_eq!(ts.len(), r.candidates.len());
    }

    #[test]
    fn golden_jian2_wq_and_dedupe() {
        let r = q("wq");
        assert_eq!(r.available, 131);
        assert_eq!(r.candidates.len(), 100);
        assert!(r.truncated);
        assert_eq!(
            top(&r, 6),
            vec![
                ("你", WubiJian2, "wqiy", 597727619),
                ("您", WubiPrefix, "wqin", 3090000000),
                ("低", WubiPrefix, "wqay", 699000000),
                ("像", WubiPrefix, "wqje", 690000000),
                ("爸", WubiPrefix, "wqcb", 78000000),
                ("父", WubiPrefix, "wqu", 67500000),
            ]
        );
        // 二级简码「你」不在前缀层重复出现
        assert_eq!(find(&r, "你").len(), 1);
    }

    #[test]
    fn golden_jian3_wqi_keeps_jian_first() {
        let r = q("wqi");
        assert_eq!(r.available, 4);
        assert!(!r.truncated);
        assert_eq!(
            top(&r, 4),
            vec![
                // 你（三级简码）权重 1.49B 低于 您（前缀 3.09B），但简码层整体优先
                ("你", WubiJian3, "wqiy", 1490000000),
                ("您", WubiPrefix, "wqin", 3090000000),
                ("𡯑", WubiPrefix, "wqii", 0),
                ("𠉎", WubiPrefix, "wqiy", 0),
            ]
        );
    }

    #[test]
    fn golden_full4_wqiy() {
        let r = q("wqiy");
        assert_eq!(r.available, 2);
        assert_eq!(
            top(&r, 2),
            vec![
                ("你", WubiFull, "wqiy", 1490000000),
                ("𠉎", WubiFull, "wqiy", 0),
            ]
        );
    }

    #[test]
    fn base_phrases_rank_and_filter_rare_chars() {
        // xtgf：唯一词组「终于」；重码生僻单字（缍/緟/綞/𢏴）权重远低于词组 → 过滤后唯一候选。
        let r = q("xtgf");
        assert_eq!(r.available, 1);
        assert_eq!(top(&r, 3), vec![("终于", WubiPhrase, "xtgf", 20574 * 4096)]);
        // ftha：考虑 + 老虎（按权重降序，均保留）；无重码单字。
        let r = q("ftha");
        assert_eq!(
            top(&r, 2),
            vec![
                ("考虑", WubiPhrase, "ftha", 27403 * 4096),
                ("老虎", WubiPhrase, "ftha", 2635 * 4096),
            ]
        );
        // wwww：常用单字「人」权重高于词组「偷偷」→ 仍排第一，词组随后混合排序。
        let r = q("wwww");
        assert_eq!(top(&r, 2)[0], ("人", WubiFull, "wwww", 2390000000));
        assert_eq!(top(&r, 2)[1].0, "偷偷");
        assert_eq!(top(&r, 2)[1].1, WubiPhrase);
        // 非 4 码输入不查词组。
        assert!(q("wqi").candidates.iter().all(|c| c.source != WubiPhrase));
    }

    #[test]
    fn golden_full3_abj_exact_before_prefix() {
        let r = q("abj");
        assert_eq!(r.available, 3);
        assert_eq!(
            top(&r, 3),
            vec![
                ("节", WubiFull, "abj", 461000000),
                ("𦫼", WubiFull, "abj", 0),
                ("𧊡", WubiPrefix, "abju", 0),
            ]
        );
    }

    #[test]
    fn golden_jian3_aaa_and_prefix_excludes_jian_char() {
        let r = q("aaa");
        assert_eq!(r.available, 6);
        assert_eq!(
            top(&r, 6),
            vec![
                ("工", WubiJian3, "aaaa", 551000000),
                ("菚", WubiPrefix, "aaar", 28500),
                ("㐂", WubiPrefix, "aaab", 7450),
                ("㠭", WubiPrefix, "aaaa", 6160),
                ("𧝣", WubiPrefix, "aaae", 0),
                ("𦾟", WubiPrefix, "aaal", 0),
            ]
        );
        // 同全码 aaaa 的「㠭」是前缀候选（工已在简码层被排除）
        assert_eq!(find(&r, "工").len(), 1);
        assert_eq!(find(&r, "㠭").len(), 1);
    }

    #[test]
    fn golden_no_match_abcd() {
        let r = q("abcd");
        assert_eq!(r.available, 0);
        assert!(r.candidates.is_empty());
        assert!(!r.truncated && !r.invalid_input && !r.z_overflow);
        assert!(r.is_empty());
        assert!(r.is_no_match());
    }

    #[test]
    fn non_prefix_jian1_char_c() {
        let r = q("c");
        assert_eq!(r.available, 1285);
        assert_eq!(
            top(&r, 5),
            vec![
                // 一级简码「以」：全码 nywy 不在 c 前缀内，仍按简码层排第一
                ("以", WubiJian1, "nywy", 418261033),
                ("能", WubiPrefix, "cexx", 1820000000),
                ("对", WubiPrefix, "cfy", 1200000000),
                ("又", WubiPrefix, "cccc", 729000000),
                ("通", WubiPrefix, "cepk", 521000000),
            ]
        );
        assert_eq!(find(&r, "以").len(), 1);
    }

    #[test]
    fn non_prefix_jian1_char_appears_as_prefix_of_full_code() {
        // 「以」(c/nywy) 与「发」(v/ntcy) 的全码以 n 开头：查 n 时它们属于前缀层，不是简码层
        let r = q("n");
        assert_eq!(r.available, 2394);
        assert_eq!(
            top(&r, 3),
            vec![
                ("民", WubiJian1, "nav", 103051753),
                ("发", WubiPrefix, "ntcy", 1140000000),
                ("性", WubiPrefix, "ntgg", 977000000),
            ]
        );
        let yi = find(&r, "以");
        assert_eq!(yi.len(), 1);
        assert_eq!(yi[0].source, WubiPrefix);
        assert_eq!(yi[0].wubi_code.as_deref(), Some("nywy"));
        assert_eq!(yi[0].weight, 884000000); // 全码权重（≠ jian1 表里的 418261033）
        assert_eq!(find(&r, "民").len(), 1);
    }

    #[test]
    fn z_single_default_top_and_stats() {
        let r = q("z");
        assert_eq!(r.available, 70391);
        assert_eq!(r.candidates.len(), 100);
        assert!(r.truncated && !r.invalid_input && !r.z_overflow);
        assert_eq!(r.z_wildcards, 1);
        // 简码层 18 字（25 个一级简码去掉 7 个非全码前缀字：以/有/不/为/这/我/发，它们在全码层分数更高）
        let first18 = top(&r, 18);
        assert!(first18.iter().all(|x| x.1 == WubiJian1));
        assert_eq!(first18[0], ("的", WubiJian1, "rqyy", 4220000000));
        assert_eq!(first18[17], ("工", WubiJian1, "aaaa", 99454797));
        assert_eq!(
            &texts(&r)[..18],
            &[
                "的", "一", "是", "了", "在", "人", "上", "中", "主", "地", "和", "要", "国", "产",
                "经", "同", "民", "工"
            ]
        );
        // 前缀层按权重降序：年 3.78B、下 3.26B、您 3.09B、网 3.03B、为 2.93B（为来自 jian1 'o' 的简码层，因全码权重更高归入前缀层）
        assert_eq!(
            top(&r, 23)[18..23],
            [
                ("年", WubiPrefix, "rhfk", 3780000000),
                ("下", WubiPrefix, "ghi", 3260000000),
                ("您", WubiPrefix, "wqin", 3090000000),
                ("网", WubiPrefix, "mqqi", 3030000000),
                ("为", WubiPrefix, "ylyi", 2930000000),
            ]
        );
        // 「为」只出现一次，且带的是全码层较高权重
        let wei = find(&r, "为");
        assert_eq!(wei.len(), 1);
        assert_eq!(wei[0].source, WubiPrefix);
        assert_eq!(wei[0].weight, 2930000000);
    }

    #[test]
    fn z_single_full_list_unique_and_complete() {
        let opts = QueryOptions::default().with_max_candidates(100_000);
        let r = idx().query("z", opts);
        assert_eq!(r.available, 70391);
        assert_eq!(r.candidates.len(), 70391);
        assert!(!r.truncated);
        let mut ts = texts(&r);
        ts.sort_unstable();
        ts.dedup();
        assert_eq!(ts.len(), 70391);
        // 7 个非全码前缀字：以最高分落在前缀层
        for ch in ["以", "有", "不", "为", "这", "我", "发"] {
            let f = find(&r, ch);
            assert_eq!(f.len(), 1, "{ch} 应恰出现一次");
            assert_eq!(f[0].source, WubiPrefix, "{ch}");
        }
        // 民（jian1 n，全码 nav 同首字母）保留在简码层
        let min = find(&r, "民");
        assert_eq!(min.len(), 1);
        assert_eq!(min[0].source, WubiJian1);
        // 层的边界：前 18 条是简码层，其余全部前缀层
        assert!(r.candidates[..18].iter().all(|c| c.source == WubiJian1));
        assert!(r.candidates[18..].iter().all(|c| c.source == WubiPrefix));
        // 层内分数不增
        for w in [&r.candidates[..18], &r.candidates[18..]] {
            assert!(w.windows(2).all(|p| p[0].weight >= p[1].weight));
        }
    }

    #[test]
    fn z_disabled_and_overflow() {
        let off = QueryOptions::default().with_z_wildcard(false);
        let r = idx().query("z", off);
        assert!(r.candidates.is_empty() && r.available == 0);
        assert_eq!(r.z_wildcards, 1);
        assert!(!r.z_overflow && !r.invalid_input);
        assert!(r.is_empty() && r.is_no_match());

        let r = q("zzzz");
        assert_eq!(r.z_wildcards, 4);
        assert!(r.z_overflow && !r.invalid_input);
        assert!(r.is_empty() && !r.is_no_match() && !r.truncated);

        let r = q("azzz");
        assert_eq!(r.z_wildcards, 3);
        assert!(r.z_overflow && r.is_empty());

        // k > 2 即使关闭万能键也记溢流（先判溢流）
        let r = idx().query("zzzz", off);
        assert!(r.z_overflow && r.is_empty());
    }

    #[test]
    fn z_wqzz_two_wildcards_len4() {
        let r = q("wqzz");
        assert_eq!(r.z_wildcards, 2);
        assert_eq!(r.available, 167);
        assert_eq!(r.candidates.len(), 100);
        assert!(r.truncated && !r.z_overflow);
        assert!(r
            .candidates
            .iter()
            .all(|c| c.source == WubiFull || c.source == WubiPhrase));
        assert_eq!(
            top(&r, 3),
            vec![
                ("您", WubiFull, "wqin", 3090000000),
                ("你", WubiFull, "wqiy", 1490000000),
                ("低", WubiFull, "wqay", 699000000),
            ]
        );
        // 4 位模板只匹配 4 位全码：3 位全码「父」(wqu) 不在其中；「你」只出现一次
        assert!(find(&r, "父").is_empty());
        assert_eq!(find(&r, "你").len(), 1);
    }

    #[test]
    fn z_three_letter_wqz_union() {
        let r = q("wqz");
        assert_eq!(r.available, 131);
        assert!(r.truncated);
        assert_eq!(r.candidates.len(), 100);
        // 简码层（三级简码，10 字）→ 全码层（3 位全码 5 字）→ 前缀层（4 位全码其余）
        assert_eq!(
            top(&r, 12),
            vec![
                ("你", WubiJian3, "wqiy", 1490000000),
                ("低", WubiJian3, "wqay", 699000000),
                ("像", WubiJian3, "wqje", 690000000),
                ("爸", WubiJian3, "wqcb", 78000000),
                ("爷", WubiJian3, "wqbj", 12700000),
                ("斧", WubiJian3, "wqrj", 9470000),
                ("釜", WubiJian3, "wqfu", 6910000),
                ("儋", WubiJian3, "wqdy", 1850000),
                ("侈", WubiJian3, "wqqy", 951000),
                ("佝", WubiJian3, "wqkg", 226000),
                ("父", WubiFull, "wqu", 67500000),
                ("釡", WubiFull, "wqf", 80600),
            ]
        );
        // 前缀层权重最高者为「您」3.09B，排在第 16 位（前 15 是简码层 10 + 全码层 5）
        assert_eq!(r.candidates[15].text.as_ref(), "您");
        assert_eq!(r.candidates[15].source, WubiPrefix);
        assert_eq!(r.candidates[15].weight, 3090000000);
        let mut ts = texts(&r);
        ts.sort_unstable();
        ts.dedup();
        assert_eq!(ts.len(), r.candidates.len());
    }

    #[test]
    fn z_two_letter_az_and_zz() {
        let r = q("az");
        assert_eq!(r.available, 4450);
        assert_eq!(r.candidates.len(), 100);
        assert!(r.candidates[..25].iter().all(|c| c.source == WubiJian2));
        assert_eq!(
            top(&r, 5),
            vec![
                ("区", WubiJian2, "aqi", 237307628),
                ("东", WubiJian2, "aii", 111149194),
                ("世", WubiJian2, "anv", 101370505),
                ("或", WubiJian2, "akgd", 85745570),
                ("式", WubiJian2, "aad", 71453053),
            ]
        );
        // 第 26 位起是前缀层：其 1.15B 最大
        assert_eq!(r.candidates[25].text.as_ref(), "其");
        assert_eq!(r.candidates[25].source, WubiPrefix);
        assert_eq!(r.candidates[25].weight, 1150000000);

        let r = q("zz");
        assert_eq!(r.available, 70391);
        assert_eq!(r.candidates.len(), 100);
        assert!(r.candidates.iter().all(|c| c.source == WubiJian2));
        assert_eq!(
            top(&r, 3),
            vec![
                ("不", WubiJian2, "gii", 1435362894),
                ("他", WubiJian2, "wbn", 918815550),
                ("这", WubiJian2, "ypi", 884456705),
            ]
        );
    }

    #[test]
    fn boost_reorders_exact_candidates() {
        let mut b = BonusTable::new();
        assert!(b.is_empty());
        b.insert("𠉎", 2_000_000_000);
        assert_eq!(b.len(), 1);
        assert_eq!(b.get("𠉎"), 2_000_000_000);
        assert_eq!(b.get("你"), 0);
        let r = idx().query_with("wqiy", QueryOptions::default(), &b);
        assert_eq!(
            top(&r, 2),
            vec![
                ("𠉎", WubiFull, "wqiy", 2_000_000_000),
                ("你", WubiFull, "wqiy", 1490000000),
            ]
        );
        // 同文本覆写
        b.insert("𠉎", 10);
        assert_eq!(b.len(), 1);
        assert_eq!(b.remove("𠉎"), Some(10));
        assert!(b.is_empty());
        assert_eq!(b.remove("𠉎"), None);
    }

    #[test]
    fn boost_clamps_to_u32_but_sorts_by_u64_and_keeps_jian_first() {
        let mut b = BonusTable::new();
        b.insert("您", 3_000_000_000); // 3.09B + 3.0B = 6.09B > u32::MAX
        let r = idx().query_with("wq", QueryOptions::default(), &b);
        let t = top(&r, 2);
        // 简码层整体优先：你仍在第一位
        assert_eq!(t[0], ("你", WubiJian2, "wqiy", 597727619));
        // 您：分数 6.09B 写回时饱和到 u32::MAX
        assert_eq!(t[1].0, "您");
        assert_eq!(t[1].1, WubiPrefix);
        assert_eq!(t[1].3, u32::MAX);

        // 同层两个都超过 u32::MAX 的候选仍按 u64 分数排序（不被饱和后的同值打乱）：
        // 前缀层 您 3.09B+2.0B=5.09B、低 0.699B+4.0B=4.699B，两者写回都饱和为 u32::MAX；
        // 若按饱和值排序则并列、按全码 wqay < wqin 会错排成 低 在前。
        let mut b2 = BonusTable::new();
        b2.insert("您", 2_000_000_000);
        b2.insert("低", 4_000_000_000);
        let r = idx().query_with("wq", QueryOptions::default(), &b2);
        let t = top(&r, 3);
        assert_eq!(t[0], ("你", WubiJian2, "wqiy", 597727619));
        assert_eq!(t[1], ("您", WubiPrefix, "wqin", u32::MAX));
        assert_eq!(t[2], ("低", WubiPrefix, "wqay", u32::MAX));
    }

    #[test]
    fn boost_tie_break_and_no_boost_equivalence() {
        // 同分：全码相同 → 字码点升序（你 U+4F60 < 𠉎 U+2024E）
        let mut b = BonusTable::new();
        b.insert("𠉎", 1_490_000_000);
        let r = idx().query_with("wqiy", QueryOptions::default(), &b);
        assert_eq!(
            top(&r, 2),
            vec![
                ("你", WubiFull, "wqiy", 1490000000),
                ("𠉎", WubiFull, "wqiy", 1490000000),
            ]
        );
        b.insert("𠉎", 1_490_000_001);
        let r = idx().query_with("wqiy", QueryOptions::default(), &b);
        assert_eq!(top(&r, 2)[0].0, "𠉎");
        assert_eq!(top(&r, 2)[1].0, "你");

        // NoBoost 显式传入与 query 一致；BonusTable 空表同理
        let a = idx().query_with("wq", QueryOptions::default(), &NoBoost);
        let c = idx().query_with("wq", QueryOptions::default(), &BonusTable::default());
        assert_eq!(a, q("wq"));
        assert_eq!(c, q("wq"));
    }

    #[test]
    fn boost_applies_to_z_expansion() {
        // 「爹」在 wqz 的前缀层（wqqq，28.3M）；加 4B 后成为前缀层第一（4.0283B 饱和到 u32::MAX）
        let mut b = BonusTable::new();
        b.insert("爹", 4_000_000_000);
        let r = idx().query_with("wqz", QueryOptions::default(), &b);
        let prefix_first = r
            .candidates
            .iter()
            .find(|c| c.source == WubiPrefix)
            .unwrap();
        assert_eq!(prefix_first.text.as_ref(), "爹");
        assert_eq!(prefix_first.weight, 4_028_300_000); // 28.3M + 4.0B（未超 u32::MAX）
                                                        // 未加成时前缀层第一是「您」（3.09B）
        let r0 = q("wqz");
        let p0 = r0
            .candidates
            .iter()
            .find(|c| c.source == WubiPrefix)
            .unwrap();
        assert_eq!(p0.text.as_ref(), "您");
    }

    #[test]
    fn paging_slices_and_boundaries() {
        let r = q("a");
        assert_eq!(r.candidates.len(), 100);

        let p0 = r.page(0, 8);
        assert_eq!(p0.page, 0);
        assert_eq!(p0.page_size, 8);
        assert_eq!(p0.total, 100);
        assert!(!p0.has_prev && p0.has_next);
        assert_eq!(
            &texts_of(&p0)[..],
            &["工", "区", "或", "其", "花", "项", "节", "式"]
        );

        let p1 = r.page(1, 8);
        assert!(p1.has_prev && p1.has_next);
        assert_eq!(p1.items.len(), 8);
        assert_eq!(p1.items[0].text.as_ref(), "七");

        let plast = r.page(12, 8);
        assert_eq!(plast.items.len(), 4);
        assert!(plast.has_prev && !plast.has_next);
        assert_eq!(&texts_of(&plast)[..], &["藝", "勤", "芯", "苗"]);

        let over = r.page(13, 8);
        assert!(over.items.is_empty());
        assert_eq!(over.page, 13);
        assert_eq!(over.total, 100);
        assert!(over.has_prev && !over.has_next);

        // page_size 0 视为 1
        let zero = r.page(0, 0);
        assert_eq!(zero.page_size, 1);
        assert_eq!(zero.items.len(), 1);
        assert_eq!(zero.items[0].text.as_ref(), "工");
        assert!(zero.has_next);

        // 一页装下全部
        let all = r.page(0, 1000);
        assert_eq!(all.items.len(), 100);
        assert!(!all.has_prev && !all.has_next);
        assert_eq!(all.total, 100);

        // 空结果分页
        let e = q("abcd").page(0, 8);
        assert!(e.items.is_empty() && e.total == 0 && !e.has_prev && !e.has_next);
        let e3 = q("abcd").page(3, 8);
        assert!(e3.items.is_empty() && !e3.has_prev && !e3.has_next);
    }

    fn texts_of(p: &CandidatePage) -> Vec<&str> {
        p.items.iter().map(|c| &*c.text).collect()
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        for bad in [
            "", "A", "abC", "1", "ab1", "ab'c", "'", "abcde", "中", "a b", "ab-c", "ab_c", "ab\nc",
            "ａｂ",
        ] {
            let r = q(bad);
            assert!(r.invalid_input, "输入 {bad:?} 应判非法");
            assert!(r.candidates.is_empty());
            assert_eq!(r.available, 0);
            assert_eq!(r.z_wildcards, 0);
            assert!(!r.z_overflow);
            assert!(r.is_empty() && !r.is_no_match());
        }
        // 合法边界：单键 y、4 位全 a
        assert!(!q("y").invalid_input);
        assert!(!q("aaaa").invalid_input);
        // 4 位组合即使无候选也合法
        let r = q("zzzy");
        assert!(r.z_overflow);
        assert!(!r.invalid_input);
    }

    #[test]
    fn options_from_config_and_max_candidates() {
        assert_eq!(
            QueryOptions::default(),
            QueryOptions {
                z_wildcard: true,
                max_candidates: 100
            }
        );
        let mut cfg = Config::default();
        assert_eq!(QueryOptions::from_config(&cfg), QueryOptions::default());
        cfg.set_str("input.z_wildcard", "false").unwrap();
        assert_eq!(
            QueryOptions::from_config(&cfg),
            QueryOptions {
                z_wildcard: false,
                max_candidates: 100
            }
        );

        let opts = QueryOptions::default().with_max_candidates(5);
        let r = idx().query("a", opts);
        assert_eq!(
            top(&r, 5),
            vec![
                ("工", WubiJian1, "aaaa", 99454797),
                ("区", WubiPrefix, "aqi", 1730000000),
                ("或", WubiPrefix, "akgd", 1250000000),
                ("其", WubiPrefix, "adwu", 1150000000),
                ("花", WubiPrefix, "awxb", 598000000),
            ]
        );
        assert_eq!(r.available, 4450);
        assert!(r.truncated);

        let r = idx().query("a", QueryOptions::default().with_max_candidates(0));
        assert!(r.candidates.is_empty());
        assert_eq!(r.available, 4450);
        assert!(r.truncated && !r.invalid_input);
    }

    #[test]
    fn root_text_lookup() {
        assert_eq!(idx().root_text('a'), Some("工戈草头右框七"));
        assert!(idx().root_text('y').is_some());
        assert_eq!(idx().root_text('z'), None);
        assert_eq!(idx().root_text('中'), None);
        // 与字表一致
        let t = Wubi86Tables::embedded();
        for r in &t.roots {
            assert_eq!(WubiIndex::embedded().root_text(r.key), Some(&*r.text));
        }
    }

    #[test]
    fn expand_z_enumerates_25_and_625() {
        let mut v = Vec::new();
        expand_z("wqzz", |s| v.push(s.to_string()));
        assert_eq!(v.len(), 625);
        assert_eq!(v[0], "wqaa");
        assert_eq!(v[1], "wqab");
        assert_eq!(v[24], "wqay");
        assert_eq!(v[25], "wqba");
        assert_eq!(v[624], "wqyy");
        v.clear();
        expand_z("z", |s| v.push(s.to_string()));
        assert_eq!(v.first().map(String::as_str), Some("a"));
        assert_eq!(v.last().map(String::as_str), Some("y"));
        assert_eq!(v.len(), 25);
        // 无 z / 3 个 z 不枚举
        let mut n = 0;
        expand_z("abc", |_| n += 1);
        expand_z("zzzz", |_| n += 1);
        assert_eq!(n, 0);
        assert_eq!(prefix_upper("a"), "b");
        assert_eq!(prefix_upper("wqi"), "wqj");
        assert_eq!(prefix_upper("yyy"), "yyz");
    }
    // ---- T1.11 用户五笔命中合并 ----

    fn uh(text: &str, code: &str, bonus: u32, exact: bool, pinyin: &str) -> UserWubiHit {
        UserWubiHit {
            text: text.to_string(),
            wubi_code: code.to_string(),
            pinyin_key: pinyin.to_string(),
            weight: 1,
            flags: 0,
            updated_at: 0,
            bonus,
            exact,
        }
    }

    struct RecentBoost(&'static str, u32);

    impl CandidateBoost for RecentBoost {
        fn bonus(&self, _text: &str) -> u32 {
            0
        }

        fn recent_rank(&self, text: &str) -> u32 {
            if text == self.0 {
                self.1
            } else {
                0
            }
        }
    }

    #[test]
    fn merge_user_hits_preserves_recent_rank() {
        // 两候选：内置词组「终于」+ 非导入用户词「好中」。无近期记录时用户词优先；
        // 一旦「终于」近期上屏过，合并重排必须仍把它排第一（否则动态调频被静态重排冲掉）。
        let base = q("xtgf");
        let learned = uh("好中", "xtgf", 8, true, "");
        let static_merged =
            merge_user_wubi_hits(base.clone(), "xtgf", std::slice::from_ref(&learned), 100);
        assert_eq!(static_merged.candidates[0].text.as_ref(), "好中");
        assert_eq!(static_merged.candidates[1].text.as_ref(), "终于");

        let recent_phrase = RecentBoost("终于", 2_300_000_000);
        let merged = merge_user_wubi_hits_with_boost(
            base.clone(),
            "xtgf",
            std::slice::from_ref(&learned),
            100,
            &recent_phrase,
        );
        assert_eq!(merged.candidates[0].text.as_ref(), "终于");
        assert_eq!(merged.candidates[0].source, Source::WubiPhrase);
        assert_eq!(merged.candidates[1].text.as_ref(), "好中");

        let recent_user = RecentBoost("好中", 2_300_000_000);
        let merged_user =
            merge_user_wubi_hits_with_boost(base, "xtgf", &[learned], 100, &recent_user);
        assert_eq!(merged_user.candidates[0].text.as_ref(), "好中");

        // prefix 层同样保留近期排序：wq 的 prefix 中「低」静态权重低于「您」，
        // 但近期使用后应排在 prefix 首位（次席，在简码层「你」之后）。
        let base_prefix = idx().query("wq", QueryOptions::default());
        let hit = uh("鹏派五笔", "wqvb", 1_000_000_000, false, "");
        let recent_prefix = RecentBoost("低", 2_300_000_000);
        let merged_prefix =
            merge_user_wubi_hits_with_boost(base_prefix, "wq", &[hit], 100, &recent_prefix);
        assert_eq!(merged_prefix.candidates[0].text.as_ref(), "你");
        assert_eq!(merged_prefix.candidates[1].text.as_ref(), "低");
    }

    #[test]
    fn merge_user_hits_empty_or_z_unchanged() {
        let base = q("wq");
        let same = merge_user_wubi_hits(base.clone(), "wq", &[], 100);
        assert_eq!(same, base);

        // 含 z 的查询（通配）不并入用户命中，结果与基础完全一致
        let base = q("wqz");
        assert!(base.z_wildcards == 1);
        let hit = uh("测试", "wqza", 1_000_000_000, true, "");
        let merged = merge_user_wubi_hits(base.clone(), "wqz", &[hit], 100);
        assert_eq!(merged, base);

        // 非法输入 / 前缀不匹配的命中被忽略
        let base = q("wq");
        let bad = uh("无关", "abcd", 1_000_000_000, false, "");
        let merged = merge_user_wubi_hits(base.clone(), "wq", &[bad], 100);
        assert_eq!(merged, base);
    }

    #[test]
    fn merge_user_hits_exact_layer_and_available() {
        let base = q("wqiy"); // 你(1.49B), 𠉎(0) → available 2
        assert_eq!(base.available, 2);
        let hit = uh("测试", "wqiy", 24, true, "ce'shi");
        let merged = merge_user_wubi_hits(base, "wqiy", &[hit], 100);
        assert_eq!(merged.available, 3);
        assert!(!merged.truncated);
        let rows: Vec<(&str, Source, u32)> = merged
            .candidates
            .iter()
            .map(|c| (&*c.text, c.source, c.weight))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("你", Source::WubiFull, 1_490_000_000),
                ("测试", Source::User, 24),
                ("𠉎", Source::WubiFull, 0),
            ]
        );
        assert_eq!(merged.candidates[1].wubi_code.as_deref(), Some("wqiy"));
        assert_eq!(merged.candidates[1].pinyin.as_deref(), Some("ce'shi"));
    }

    #[test]
    fn merge_weak_user_hit_yields_to_base_phrase() {
        // xtgf 内置四码词组唯一「终于」；同码薄用户词（无论导入或偶然学习，如权重 3 的「缍」
        // 或历史弱词条「绣球」，得分不足词组 2%）不并入，不破坏四码自动上屏。
        let base = q("xtgf");
        assert_eq!(base.available, 1);
        assert_eq!(base.candidates[0].source, Source::WubiPhrase);
        let weak = uh("缍", "xtgf", 3 * 8, true, "");
        let merged = merge_user_wubi_hits(base.clone(), "xtgf", &[weak], 100);
        assert_eq!(merged.candidates, base.candidates);
        assert_eq!(merged.available, 1);
        let mut imported = uh("绣球", "xtgf", 929 * 8, true, "");
        imported.flags = 1 << 5;
        let merged2 = merge_user_wubi_hits(base.clone(), "xtgf", &[imported], 100);
        assert_eq!(merged2.candidates, base.candidates);
        assert_eq!(merged2.available, 1);
        // 用户自行学习/造词的多字词（非导入）仍优先于同码内置词组（如 t30「好中」vbkh）。
        let learned = uh("好中", "xtgf", 8, true, "");
        let merged2b = merge_user_wubi_hits(base.clone(), "xtgf", &[learned], 100);
        assert_eq!(merged2b.candidates[0].text.as_ref(), "好中");
        assert_eq!(merged2b.candidates[0].source, Source::User);
        assert_eq!(merged2b.available, 2);
        // 无内置词组的四码仍并入普通用户词（wqiy 基础无词组）。
        let base_wqiy = q("wqiy");
        assert!(!base_wqiy
            .candidates
            .iter()
            .any(|c| c.source == Source::WubiPhrase));
        let manual = uh("测试", "wqiy", 24, true, "");
        let merged3 = merge_user_wubi_hits(base_wqiy, "wqiy", &[manual], 100);
        assert_eq!(merged3.candidates[1].text.as_ref(), "测试");
        assert_eq!(merged3.candidates[1].source, Source::User);
    }

    #[test]
    fn merge_user_hits_prefix_layer_and_truncation() {
        let opts = QueryOptions::default().with_max_candidates(3);
        let base = idx().query("wq", opts); // 你, 您, 低；available 131
        assert_eq!(base.candidates.len(), 3);
        assert_eq!(base.available, 131);
        let hit = uh("鹏派五笔", "wqvb", 1_000_000_000, false, "peng'pai'wu'bi");
        let merged = merge_user_wubi_hits(base, "wq", &[hit], 3);
        assert_eq!(merged.available, 132);
        assert!(merged.truncated);
        let texts: Vec<&str> = merged.candidates.iter().map(|c| &*c.text).collect();
        // 层序 jian(你) → prefix(您 3.09B, 鹏派五笔 1B, 低 699M) 截前 3
        assert_eq!(texts, vec!["你", "您", "鹏派五笔"]);
        assert_eq!(merged.candidates[2].source, Source::User);

        // max_candidates=0：计数照常统计，候选为空
        let base0 = idx().query("wq", QueryOptions::default().with_max_candidates(0));
        assert!(base0.candidates.is_empty() && base0.available == 131);
        let hit = uh("鹏派五笔", "wqvb", 1_000_000_000, false, "");
        let merged0 = merge_user_wubi_hits(base0, "wq", &[hit], 0);
        assert!(merged0.candidates.is_empty());
        assert_eq!(merged0.available, 132);
        assert!(merged0.truncated);
    }

    #[test]
    fn merge_user_hits_dedupe_and_tie_order() {
        let base = q("wq");
        let hits = vec![
            uh("你", "wqiy", 999_999_999, false, ""), // 与基础文本重复 → 忽略
            uh("词乙", "wqb", 50, false, ""),
            uh("词甲", "wqa", 50, false, ""),
            uh("词甲", "wqa", 50, false, ""), // 用户命中之间去重
        ];
        let merged = merge_user_wubi_hits(base, "wq", &hits, 100);
        assert_eq!(merged.available, 133); // 131 + 2（词甲/词乙）
        assert_eq!(merged.candidates.len(), 100);
        let pos = |t: &str| merged.candidates.iter().position(|c| &*c.text == t);
        let pa = pos("词甲").expect("词甲应在候选内");
        let pb = pos("词乙").expect("词乙应在候选内");
        assert!(pa < pb, "同 bonus 按全码字节序：wqa < wqb");
        assert_eq!(merged.candidates[pa].source, Source::User);
        assert_eq!(
            merged
                .candidates
                .iter()
                .filter(|c| &*c.text == "词甲")
                .count(),
            1
        );
        // 基础「你」只出现一次（简码层），未被用户命中重复加入
        assert_eq!(
            merged
                .candidates
                .iter()
                .filter(|c| &*c.text == "你")
                .count(),
            1
        );
    }

    #[test]
    fn merge_user_hits_exact_len2_sits_between_jian_and_prefix() {
        let base = q("wq");
        let hit = uh("词语", "wq", 10, true, "");
        let merged = merge_user_wubi_hits(base, "wq", &[hit], 100);
        assert_eq!(merged.available, 132);
        let texts: Vec<&str> = merged.candidates.iter().take(3).map(|c| &*c.text).collect();
        assert_eq!(texts, vec!["你", "词语", "您"]);
        assert_eq!(merged.candidates[1].source, Source::User);
    }

    #[test]
    fn manual_phrase_exact_without_base_phrase_stays_selectable() {
        // 与高权重单字同码且没有同码内置词组：不抢单字首选，但 MANUAL 用户词不得被过滤，
        // 必须保留在候选列表中可选取（防止再次出现“库里有却打不出”）。
        let base = q("wqiy");
        assert!(!base
            .candidates
            .iter()
            .any(|c| c.source == Source::WubiPhrase));
        let base_available = base.available;
        let mut manual = uh("手工词", "wqiy", 8, true, "shou'gong'ci");
        manual.flags = (1 << 0) | (1 << 5);
        let merged = merge_user_wubi_hits(base, "wqiy", &[manual], 100);
        assert!(merged
            .candidates
            .iter()
            .any(|c| &*c.text == "手工词" && c.source == Source::User));
        assert_eq!(merged.available, base_available + 1);
    }

    #[test]
    fn manual_imported_phrase_exact_survives_weak_filter_for_待办() {
        let base = q("xtgf"); // 内置词组「终于」
        let mut manual = uh("待办", "xtgf", 777 * 8, true, "dai'ban");
        manual.flags = (1 << 0) | (1 << 5); // MANUAL | IMPORTED（旧个人种子常见）
        let merged = merge_user_wubi_hits(base, "xtgf", &[manual], 100);
        assert_eq!(merged.candidates[0].text.as_ref(), "待办");
        assert_eq!(merged.candidates[0].source, Source::User);
        assert_eq!(merged.candidates[1].text.as_ref(), "终于");
        assert_eq!(merged.available, 2);
    }

    #[test]
    fn manual_phrase_exact_ranks_after_recent_base_phrase() {
        let base = q("xtgf");
        let mut manual = uh("好中", "xtgf", 8, true, "hao'zhong");
        manual.flags = 1 << 0;
        let recent = RecentBoost("终于", 2_300_000_000);
        let merged = merge_user_wubi_hits_with_boost(base, "xtgf", &[manual], 100, &recent);
        // 动态调频优先：同码基础词组近期多次选中时排第一；手工词仍保留在候选中可选。
        assert_eq!(merged.candidates[0].text.as_ref(), "终于");
        assert_eq!(merged.candidates[1].text.as_ref(), "好中");
        assert_eq!(merged.candidates[1].source, Source::User);
    }

    #[test]
    fn recent_base_character_beats_same_code_manual_words_nnnn() {
        // 真实用户库 nnnn 同码含多条手工/导入词组；已 的累计频次必须能把它排到第一。
        let base = q("nnnn");
        let mut kuai = uh("快快快", "nnnn", 1317 * 8, true, "kuai'kuai'kuai");
        kuai.flags = (1 << 0) | (1 << 5); // MANUAL | IMPORTED
        let mut meng = uh("懵懵懂懂", "nnnn", 740 * 8, true, "meng'meng'dong'dong");
        meng.flags = (1 << 0) | (1 << 5);
        let recent = RecentBoost("已", 27 * 64_000_000);
        let merged = merge_user_wubi_hits_with_boost(base, "nnnn", &[kuai, meng], 100, &recent);
        assert_eq!(merged.candidates[0].text.as_ref(), "已");
        assert_eq!(merged.candidates[0].source, Source::WubiFull);
        assert!(merged
            .candidates
            .iter()
            .any(|c| &*c.text == "快快快" && c.source == Source::User));
        assert!(merged
            .candidates
            .iter()
            .any(|c| &*c.text == "懵懵懂懂" && c.source == Source::User));
    }

    #[test]
    fn recent_base_phrase_beats_same_code_manual_imported_word_harb() {
        // harb：内置词组「虚报」近期选中后应排第一；同码手工导入「瞒报」不得用假 recent 压住它。
        let base = q("harb");
        let mut manual = uh("瞒报", "harb", 1074 * 8, true, "man'bao");
        manual.flags = (1 << 0) | (1 << 5); // MANUAL | IMPORTED
        let recent = RecentBoost("虚报", 4 * 64_000_000);
        let merged = merge_user_wubi_hits_with_boost(base, "harb", &[manual], 100, &recent);
        assert_eq!(merged.candidates[0].text.as_ref(), "虚报");
        assert_eq!(merged.candidates[0].source, Source::WubiPhrase);
        assert!(merged
            .candidates
            .iter()
            .any(|c| &*c.text == "瞒报" && c.source == Source::User));
    }
}
