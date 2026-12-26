//! 拼音通道（T1.8）：音节 DP 切分、`pppy` 查询抽象与五笔/拼音混输合并。
//!
//! 规范见开发文档 §5.3；落地细节（切分 tie-break、tier 顺序、来源标记、上限）回写 §5.3 T1.8 注记。
//!
//! 分层：
//! - [`PinyinLookup`]：对 `pppy` 查询的最小抽象（`exact` / `prefix`，按 kind 隔离），由 `pp-dict`
//!   对 `PppyDict`/`PppyView` 实现；`pp-core` 不依赖 `pp-dict`。
//! - [`segment_pinyin`]：把缓冲（`a`–`z` 与 `'`）按音节表 DP 切分成完整音节（规范形）与可选的
//!   末尾未完成音节（前缀）。
//! - [`query_pinyin_channel`]：把切分结果构造成全拼/简拼/单字键查询并按 tier 合并成候选：
//!   `精确全拼（或单字音节）> 完整简拼 > 部分音节前缀`；同键按权重，文本去重。
//! - [`query_mixed`]：`a`–`z` 1–4 位且不含 `'` 时五笔通道在前、拼音候选去重后追加；含 `'` 或
//!   长度 >4 只走拼音通道。

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::auto_phrase::auto_encode_wubi;
use crate::config::Config;
use crate::pinyin::{PinyinChars, SyllableTable, MAX_SYLLABLE_LEN};
use crate::types::{Candidate, Source};
use crate::wubi_query::{
    CandidateBoost, QueryOptions, WubiIndex, WubiQueryResult, DEFAULT_MAX_CANDIDATES,
};

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 拼音缓冲最大长度（字符数；含 `'`）。
pub const MAX_PINYIN_BUFFER_LEN: usize = 32;
/// 最多音节数（完整 + 末尾未完成音节）。
pub const MAX_PINYIN_SYLLABLES: usize = 8;
/// 每个 tier 查询上限（pppy 每键最多取 30 条；这里按每通道 30 取）。
pub const PINYIN_TIER_LIMIT: usize = 30;
/// 拼音通道候选总上限。
pub const PINYIN_CHANNEL_LIMIT: usize = 100;
/// 混输合并后的候选总上限（五笔最多 100 + 拼音最多 100）。
pub const MIXED_MAX_CANDIDATES: usize = DEFAULT_MAX_CANDIDATES + PINYIN_CHANNEL_LIMIT;

/// pppy 键种类：全拼。
pub const PY_KIND_FULL: u16 = 1;
/// pppy 键种类：简拼。
pub const PY_KIND_INITIAL: u16 = 2;
/// pppy 键种类：单字音节。
pub const PY_KIND_SINGLE: u16 = 3;
/// pppy flags：词表来源。
pub const PY_FLAG_WORD: u16 = 1 << 0;
/// pppy flags：单字来源。
pub const PY_FLAG_CHAR: u16 = 1 << 1;

/// 单字生僻过滤：以 `PinyinChars` 主音权重作为统一单字常用度尺度（pinyin_chars.pack 缺失时 fail-open）。
/// 低权重/表外单字不作为首屏常用候选；精确单字层被全部过滤时保留权重最高的一条以保留生僻音节可打性。
const RARE_PINYIN_SINGLE_WEIGHT: u32 = 15;
/// 混输里 Wubi 全码单字与 Wubi 前缀补全的常用度门槛（前缀补全更容易把生僻扩展字带进首屏，门槛更高）。
const RARE_WUBI_FULL_WEIGHT: u32 = 15;
const RARE_WUBI_PREFIX_WEIGHT: u32 = 100;

/// 过滤低权重单字拼音候选（词条不受影响）；若某 tier 全是低权重单字（如 fiao=覅），
/// 保留整组原样，避免生僻音节无候选。权重来自 pppy 字典自身，无需 PinyinChars 表。
fn filter_rare_pinyin_hits(mut hits: Vec<PinyinHit>) -> Vec<PinyinHit> {
    let common =
        |h: &PinyinHit| h.flags & PY_FLAG_CHAR == 0 || h.weight >= RARE_PINYIN_SINGLE_WEIGHT;
    if hits.iter().any(common) {
        hits.retain(common);
    }
    hits
}

/// 混输中拼音通道有候选时，过滤 Wubi 全码/前缀补全里的低权重/表外单字，避免生僻扩展字
/// （如 ch→驢/覌/驉…、dei→𠨸/髾/髿…）占满首屏；Wubi 简码/词组/用户词与纯五笔查询不受影响。
/// 单字常用度取 PinyinChars 主音权重（表缺失时 fail-open）；`available` 保持原值，避免误触发自动上屏。
fn filter_rare_wubi_in_mixed(wq: &mut WubiQueryResult) {
    let chars = PinyinChars::embedded();
    if chars.rows.is_empty() {
        return;
    }
    let before = wq.candidates.len();
    wq.candidates.retain(|c| {
        let threshold = match c.source {
            Source::WubiPrefix => RARE_WUBI_PREFIX_WEIGHT,
            Source::WubiFull => RARE_WUBI_FULL_WEIGHT,
            _ => return true,
        };
        c.text
            .chars()
            .next()
            .and_then(|ch| chars.primary(ch))
            .is_some_and(|r| r.weight >= threshold)
    });
    if wq.candidates.len() != before {
        wq.truncated = true;
    }
}

// ---------------------------------------------------------------------------
// 查询抽象
// ---------------------------------------------------------------------------

/// 一条拼音命中（与 `pp-dict::PpyHit` 对应；`pp-core` 不依赖 `pp-dict`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinHit {
    /// 候选文本（词/单字）。
    pub text: String,
    /// 命中的 pppy 键（全拼/简拼/单字音节）。
    pub key: String,
    /// 键种类（`PY_KIND_FULL/INITIAL/SINGLE`）。
    pub kind: u16,
    /// flags（`PY_FLAG_WORD/CHAR`）。
    pub flags: u16,
    /// 权重（大者优先）。
    pub weight: u32,
}

/// 拼音词库查询接口（`pp-dict` 为 `PppyDict`/`PppyView` 实现）。
pub trait PinyinLookup {
    /// 精确键查询（按 kind 隔离，返回该键前 `limit` 条，存储序=权重降序/文本码序）。
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit>;
    /// 前缀键查询（按 kind 隔离，每键取前 30 条×≤256 键、合并去重，返回前 `limit` 条，上限 100）。
    fn prefix(&self, prefix: &str, kind: u16, limit: usize) -> Vec<PinyinHit>;
    /// 词典当前是否可用：懒加载实现可在首次加载失败后返回 `false`，状态机据此退回纯五笔；
    /// 默认恒 `true`（内存 mock / 已加载词典）。
    fn available(&self) -> bool {
        true
    }

    /// 是否存在“去撇号后以 `stripped_prefix` 开头且更长”的全拼词/单字音节。
    /// 真实词典实现应扫描全部键（不受前缀查询 256 键/100 条权重截断）；`None` 表示不支持，
    /// 调用方回退到原有 DP 切分路径（内存 mock 兼容）。
    fn has_longer_continuation(&self, _stripped_prefix: &str) -> Option<bool> {
        None
    }
}

// ---------------------------------------------------------------------------
// 音节 DP 切分
// ---------------------------------------------------------------------------

/// 缓冲的音节切分结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Segmentation {
    /// 完整音节的**规范形**（`lve → lue`）；按输入顺序。
    pub complete: Vec<String>,
    /// 末尾未完成音节（某个规范音节的真前缀，如 `nih` 的 `"h"`、`zh` 的 `"zh"`）。
    pub partial: Option<String>,
    /// 缓冲以 `'` 结尾（等待下一音节，如 `xi'`）；此时 `complete` 为前面的完整音节。
    pub pending: bool,
}

impl Segmentation {
    /// 完整音节数 + 末尾未完成音节（若有）。
    pub fn syllable_count(&self) -> usize {
        self.complete.len() + usize::from(self.partial.is_some())
    }

    /// 完整全拼键（仅完整切分且 ≥2 音节时有意义；多音节以 `'` 连接）。
    pub fn full_key(&self) -> String {
        self.complete.join("'")
    }
}

#[derive(Clone)]
struct Path {
    count: usize,
    segs: Vec<String>,
    lens: Vec<usize>,
}

fn better_path(a: &Path, b: &Path) -> bool {
    if a.count != b.count {
        a.count < b.count
    } else {
        a.lens > b.lens // tie-break：同音节数时优先「更长的靠前音节」（等价于字典序更大的长度序列）
    }
}

/// 按 `syllables` 对缓冲做 DP 切分；非法输入/超过 8 音节/无法切分返回 `None`。
///
/// - 缓冲仅允许 `a`–`z` 与 `'`，非空，长度 ≤32。
/// - 含 `'`：按 `'` 硬切；非末段必须是完整音节；末段可以是完整音节、真前缀，或空（`pending`）。
/// - 无 `'`：先求「完整切分」——最少音节数，tie-break 优先更长的靠前音节；失败后允许
///   「若干完整音节 + 一个末尾真前缀」（总音节数同样最少、tie-break 相同）。
/// - 别名经 `SyllableTable::lookup` 规范成规范形（`lve → lue`、`nve → nue`）。
pub fn segment_pinyin(
    buffer: &str,
    syllables: &SyllableTable,
    max_syllables: usize,
) -> Option<Segmentation> {
    if buffer.is_empty() || buffer.len() > MAX_PINYIN_BUFFER_LEN {
        return None;
    }
    if !buffer.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'') {
        return None;
    }
    if max_syllables == 0 {
        return None;
    }
    if buffer.contains('\'') {
        return segment_with_apostrophes(buffer, syllables, max_syllables);
    }
    segment_plain(buffer, syllables, max_syllables)
}

fn segment_with_apostrophes(
    buffer: &str,
    syllables: &SyllableTable,
    max_syllables: usize,
) -> Option<Segmentation> {
    let parts: Vec<&str> = buffer.split('\'').collect();
    let last_idx = parts.len() - 1;
    let mut complete: Vec<String> = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            if i == last_idx && !complete.is_empty() && complete.len() <= max_syllables {
                return Some(Segmentation {
                    complete,
                    partial: None,
                    pending: true,
                });
            }
            return None;
        }
        if part.len() > MAX_SYLLABLE_LEN {
            return None;
        }
        if let Some(canon) = syllables.lookup(part) {
            complete.push(canon.to_string());
            if complete.len() > max_syllables {
                return None;
            }
            if i == last_idx {
                return Some(Segmentation {
                    complete,
                    partial: None,
                    pending: false,
                });
            }
        } else if i == last_idx {
            if syllables.is_proper_syllable_prefix(part) && complete.len() < max_syllables {
                return Some(Segmentation {
                    complete,
                    partial: Some((*part).to_string()),
                    pending: false,
                });
            }
            return None;
        } else {
            return None; // 非末段必须是完整音节
        }
    }
    None
}

fn segment_plain(
    buffer: &str,
    syllables: &SyllableTable,
    max_syllables: usize,
) -> Option<Segmentation> {
    let n = buffer.len();
    let mut dp: Vec<Option<Path>> = vec![None; n + 1];
    dp[0] = Some(Path {
        count: 0,
        segs: Vec::new(),
        lens: Vec::new(),
    });
    for i in 0..n {
        let Some(cur) = dp[i].clone() else { continue };
        if cur.count >= max_syllables {
            continue;
        }
        let max_len = MAX_SYLLABLE_LEN.min(n - i);
        for l in 1..=max_len {
            if let Some(canon) = syllables.lookup(&buffer[i..i + l]) {
                let mut np = Path {
                    count: cur.count + 1,
                    segs: cur.segs.clone(),
                    lens: cur.lens.clone(),
                };
                np.segs.push(canon.to_string());
                np.lens.push(l);
                let j = i + l;
                if dp[j].as_ref().is_none_or(|old| better_path(&np, old)) {
                    dp[j] = Some(np);
                }
            }
        }
    }
    if let Some(p) = dp[n].clone() {
        return Some(Segmentation {
            complete: p.segs,
            partial: None,
            pending: false,
        });
    }
    // 完整切分失败：允许「若干完整音节 + 一个末尾真前缀」
    let mut best: Option<(usize, Path, String)> = None; // (total_count, base_path, partial)
    for p in 0..n {
        let Some(base) = dp[p].clone() else { continue };
        if base.count >= max_syllables {
            continue;
        }
        let r = &buffer[p..n];
        if r.len() > MAX_SYLLABLE_LEN {
            continue;
        }
        if !syllables.is_proper_syllable_prefix(r) {
            continue;
        }
        let total = base.count + 1;
        let mut lens = base.lens.clone();
        lens.push(r.len());
        let candidate_path = Path {
            count: total,
            segs: base.segs.clone(),
            lens,
        };
        let better = match &best {
            None => true,
            Some((best_total, best_path, _)) => {
                if total != *best_total {
                    total < *best_total
                } else {
                    candidate_path.lens > best_path.lens
                }
            }
        };
        if better {
            best = Some((total, candidate_path, r.to_string()));
        }
    }
    best.map(|(_, p, partial)| Segmentation {
        complete: p.segs,
        partial: Some(partial),
        pending: false,
    })
}

// ---------------------------------------------------------------------------
// 拼音通道候选
// ---------------------------------------------------------------------------

pub(crate) fn cmp_utf16_units(a: &str, b: &str) -> Ordering {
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

#[cfg(test)]
fn hit_order(a: &PinyinHit, b: &PinyinHit) -> Ordering {
    b.weight
        .cmp(&a.weight)
        .then_with(|| cmp_utf16_units(&a.text, &b.text))
        .then_with(|| a.key.cmp(&b.key))
        .then_with(|| a.kind.cmp(&b.kind))
}

/// 合并排序若干命中（权重降序 → 文本 UTF-16 码序 → key → kind），按文本去重，截前 `limit`。
/// 仅测试 mock 查询使用；正式通道由 `query_pinyin_channel` 在 tier 内按加成后有效权重重排。
#[cfg(test)]
fn merge_hits(mut hits: Vec<PinyinHit>, limit: usize) -> Vec<PinyinHit> {
    hits.sort_by(hit_order);
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for h in hits {
        if !seen.insert(h.text.clone()) {
            continue;
        }
        out.push(h);
        if out.len() == limit {
            break;
        }
    }
    out
}

/// 拼音通道查询结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinChannelResult {
    /// 拼音候选（已按 tier 排序、按文本去重，≤100 条）。
    pub candidates: Vec<Candidate>,
    /// 本次使用的切分（无法切分/非法输入为 `None`）。
    pub segmentation: Option<Segmentation>,
}

/// 计算拼音通道候选（不涉及五笔通道；`mixed_context = buffer 为 1–4 位 a–z 且不含 '`）。
///
/// tier 顺序：精确全拼/单字音节 → 完整简拼 → 部分音节前缀（含末音节前缀与单字前缀）。
/// 无 `'` 且长度 ≤4 的「混输追加」上下文里，所有拼音候选来源标 `Source::PinyinMixed`；
/// 含 `'` 或长度 >4 的「纯拼音」上下文里，全拼/单字/前缀候选标 `Source::PinyinFull`，
/// 简拼候选标 `Source::PinyinInitial`。
pub fn query_pinyin_channel(
    buffer: &str,
    cfg: &Config,
    lookup: &dyn PinyinLookup,
    boost: &dyn CandidateBoost,
) -> PinyinChannelResult {
    let empty = |seg| PinyinChannelResult {
        candidates: Vec::new(),
        segmentation: seg,
    };
    if buffer.is_empty()
        || buffer.len() > MAX_PINYIN_BUFFER_LEN
        || !buffer.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'')
    {
        return empty(None);
    }
    let mixed_context = buffer.len() <= 4 && !buffer.contains('\'');
    let src_full = if mixed_context {
        Source::PinyinMixed
    } else {
        Source::PinyinFull
    };
    let src_initial = if mixed_context {
        Source::PinyinMixed
    } else {
        Source::PinyinInitial
    };
    let syll = SyllableTable::embedded();
    let seg = segment_pinyin(buffer, syll, MAX_PINYIN_SYLLABLES);

    let mut exact_tiers: Vec<(Vec<PinyinHit>, Source)> = Vec::new();
    let mut prefix_tiers: Vec<(Vec<PinyinHit>, Source)> = Vec::new();

    if cfg.input.mixed_pinyin_full {
        if let Some(seg) = &seg {
            if seg.pending {
                // 末尾 `'`：查询所有以「已完整音节 + '」开头的全拼键；若为空且只有 1 个完整音节，
                // 退化到该音节的单字精确查询（如 `n'` → 嗯）。
                let key = format!("{}'", seg.complete.join("'"));
                let hits = lookup.prefix(&key, PY_KIND_FULL, PINYIN_TIER_LIMIT);
                if hits.is_empty() && seg.complete.len() == 1 {
                    let exact = lookup.exact(&seg.complete[0], PY_KIND_SINGLE, PINYIN_TIER_LIMIT);
                    exact_tiers.push((exact, src_full));
                } else {
                    prefix_tiers.push((hits, src_full));
                }
            } else if let Some(partial) = &seg.partial {
                if seg.complete.is_empty() {
                    // 单音节未完成（如 `zh` / `zho`）：合并「全拼键前缀（词）」与「单字键前缀（字）」。
                    // 不在此处按原始权重截断；统一在 tier 处理时按「有效权重 = 原始 + 加成」重排后取 30。
                    let mut hits = lookup.prefix(partial, PY_KIND_FULL, PINYIN_TIER_LIMIT);
                    hits.extend(lookup.prefix(partial, PY_KIND_SINGLE, PINYIN_TIER_LIMIT));
                    prefix_tiers.push((hits, src_full));
                } else {
                    // 多音节末尾未完成（如 `ni'h`）：全拼键前缀。
                    let key = format!("{}'{}", seg.complete.join("'"), partial);
                    let hits = lookup.prefix(&key, PY_KIND_FULL, PINYIN_TIER_LIMIT);
                    prefix_tiers.push((hits, src_full));
                }
            } else if seg.complete.len() == 1 {
                let key = &seg.complete[0];
                let exact = lookup.exact(key, PY_KIND_SINGLE, PINYIN_TIER_LIMIT);
                exact_tiers.push((exact, src_full));
                let extra = lookup.prefix(key, PY_KIND_SINGLE, PINYIN_TIER_LIMIT);
                prefix_tiers.push((extra, src_full));
            } else if seg.complete.len() >= 2 {
                let key = seg.complete.join("'");
                let exact = lookup.exact(&key, PY_KIND_FULL, PINYIN_TIER_LIMIT);
                exact_tiers.push((exact, src_full));
                let extra = lookup.prefix(&key, PY_KIND_FULL, PINYIN_TIER_LIMIT);
                prefix_tiers.push((extra, src_full));
            }
        }
    }

    let mut tiers = exact_tiers;
    if cfg.input.mixed_pinyin_initial {
        let initial: String = buffer.chars().filter(|&c| c != '\'').collect();
        if !initial.is_empty() {
            tiers.push((
                lookup.exact(&initial, PY_KIND_INITIAL, PINYIN_TIER_LIMIT),
                src_initial,
            ));
        }
    }
    // 仅精确层（全拼/单字/简拼 exact）参与动态调频排序；部分音节前缀（如 yi→因(yin)）不得
    // 因用户在其他输入里选过而被提到本层/首屏（2026-12-24 实机反馈）。
    let recent_tiers = tiers.len();
    tiers.extend(prefix_tiers);

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Candidate> = Vec::new();
    'outer: for (tier_idx, (hits, source)) in tiers.into_iter().enumerate() {
        let allow_recent = tier_idx < recent_tiers;
        let hits = filter_rare_pinyin_hits(hits);
        // T1.9 加成后排序口径：tier 顺序固定（精确全拼/单字 → 完整简拼 → 部分音节前缀），
        // **tier 内**按有效权重（原始权重 + 用户/最近加成，u64 防溢出）重排：
        // 有效权重降序 → 文本 UTF-16 码序 → key → kind；再按文本去重、每 tier 最多 30 条。
        // 无加成时与原顺序完全一致（lookup 存储序即 权重降序/文本码序）。
        let mut tier: Vec<(u32, u64, PinyinHit)> = hits
            .into_iter()
            .map(|h| {
                let score = u64::from(h.weight) + u64::from(boost.bonus(&h.text));
                (
                    if allow_recent {
                        boost.recent_rank(&h.text)
                    } else {
                        0
                    },
                    score,
                    h,
                )
            })
            .collect();
        // 比较键含文本/编码/类型，等价元素仅内容完全一致（去重结果不受排序稳定性影响）。
        tier.sort_unstable_by(|(ra, sa, a), (rb, sb, b)| {
            rb.cmp(ra)
                .then_with(|| sb.cmp(sa))
                .then_with(|| cmp_utf16_units(&a.text, &b.text))
                .then_with(|| a.key.cmp(&b.key))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        let mut tier_added = 0usize;
        for (_recent, score, h) in tier {
            if out.len() >= PINYIN_CHANNEL_LIMIT {
                break 'outer;
            }
            if !seen.insert(h.text.clone()) {
                continue;
            }
            let weight = score.min(u64::from(u32::MAX)) as u32;
            // T2.8：拼音候选也带五笔全码（自动编码规则），供 UI 显示 `(全码)` 提示与学习复用；
            // 含非五笔字表的词条（如生僻字/符号）返回 None（无提示）。
            let mut cand = Candidate::new(h.text.clone(), source)
                .with_pinyin(h.key)
                .with_weight(weight);
            if let Some(code) = auto_encode_wubi(&h.text) {
                cand = cand.with_wubi_code(code);
            }
            out.push(cand);
            tier_added += 1;
            if tier_added >= PINYIN_TIER_LIMIT {
                break;
            }
        }
    }
    PinyinChannelResult {
        candidates: out,
        segmentation: seg,
    }
}

// ---------------------------------------------------------------------------
// 混输合并
// ---------------------------------------------------------------------------

/// 一次混输查询的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixedQuery {
    /// 最终候选：五笔通道（适用时）在前，拼音候选按文本去重后追加；总上限 200。
    pub candidates: Vec<Candidate>,
    /// 五笔通道结果（仅缓冲为 1–4 位 `a`–`z`、不含 `'` 时存在）。
    pub wubi: Option<WubiQueryResult>,
    /// 实际追加的拼音候选条数（去重后）。
    pub pinyin_added: usize,
    /// 本次拼音切分（无拼音通道结果时可能为 `None`）。
    pub segmentation: Option<Segmentation>,
}

/// 是否为 2–4 位完整单音节拼音（如 `ya`/`ta`/`sou`/`fan`/`shi`）。
/// 混输且有五笔候选时：完整单音节的五笔非前缀（简码/全码/词组）仍在先，随后直接拼音候选，
/// 五笔前缀补全最后；1 位一级简码（b）及非完整音节（wq/nh/zh 等）不重排。
fn complete_single_syllable(input: &str) -> bool {
    (2..=4).contains(&input.len())
        && input.bytes().all(|b| b.is_ascii_lowercase())
        && SyllableTable::embedded().lookup(input).is_some()
}

/// 五笔候选是否只是「未输完的码」的前缀补全（可排到直接拼音候选之后）。
fn is_wubi_prefix_only(c: &Candidate, input: &str) -> bool {
    match c.source {
        Source::WubiPrefix => true,
        // 用户五笔词：精确同码=直接命中；更长的码且以输入开头=前缀补全。
        Source::User => c
            .wubi_code
            .as_deref()
            .is_some_and(|code| code.len() > input.len() && code.starts_with(input)),
        _ => false,
    }
}

/// 完整音节动态调频只允许直接候选参与跨层提前：拼音候选的完整键必须等于当前输入
/// （排除 yin/ying 等更长的部分前缀）；五笔候选不得是未输完码的前缀补全。
fn recent_direct(c: &Candidate, input: &str, boost: &dyn CandidateBoost) -> bool {
    boost.recent_rank(&c.text) > 0
        && if c.source.is_pinyin() {
            c.pinyin.as_deref() == Some(input)
        } else {
            !is_wubi_prefix_only(c, input)
        }
}

/// 当前输入是否还能继续组成更长的全拼词/词组（不依赖当前页候选是否已带出长键）。
/// 例：`deng` 是完整音节，本页候选键多为等长的 `deng`，但词典存在 `deng'lu`（登录）；
/// `fuga` 是 `fu'gai`（覆盖）的未完成前缀。混输四码唯一自动上屏前调用此判断，
/// 只要词典中还有更长全拼键可续写，就不得提前提交五笔唯一候选。
/// 纯简拼（`wqin`）或非拼音码（`eigt`）没有更长全拼键，返回 false。
pub fn pinyin_has_longer_continuation(input: &str, lookup: &dyn PinyinLookup) -> bool {
    // 四码自动上屏保护：无撇号输入必须与“最优切分”无关；直接扫描真实词典的全部 FULL/SINGLE 键，
    // 避免单切分漏判和其它合法切分（如 da'neng / a'bian / an'gang / tie'ren）被五笔提前截断。
    if !input.contains('\'') {
        if let Some(found) = lookup.has_longer_continuation(input) {
            return found;
        }
    }
    let Some(seg) = segment_pinyin(input, SyllableTable::embedded(), MAX_PINYIN_SYLLABLES) else {
        return false;
    };
    let has_longer = |hits: Vec<PinyinHit>| {
        hits.iter().any(|h| {
            let mut kb = h.key.bytes().filter(|&b| b != b'\'');
            input.bytes().all(|b| kb.next() == Some(b)) && kb.next().is_some()
        })
    };
    if let Some(partial) = &seg.partial {
        if seg.complete.is_empty() {
            return has_longer(lookup.prefix(partial, PY_KIND_FULL, 100))
                || has_longer(lookup.prefix(partial, PY_KIND_SINGLE, 100));
        }
        let mut key = seg.complete.join("'");
        key.push('\'');
        key.push_str(partial);
        return has_longer(lookup.prefix(&key, PY_KIND_FULL, 100));
    }
    if seg.complete.is_empty() {
        return false;
    }
    // 完整音节：用完整键作前缀查全拼（deng→deng'lu、fu'ga→fu'gai、da'lu→da'lu'…）；
    // 完整单音节还要查单字键前缀（zhan→zhang）。过滤掉等长键，只认真实更长续写。
    let key = seg.complete.join("'");
    if has_longer(lookup.prefix(&key, PY_KIND_FULL, 100)) {
        return true;
    }
    if seg.complete.len() == 1 {
        return has_longer(lookup.prefix(&key, PY_KIND_SINGLE, 100));
    }
    false
}

/// 混输合并 Wubi 与拼音候选（去重保留五笔版本，限额 200）：
/// - 常规（非完整单音节/无近期拼音）：保持原「五笔通道在前 → 拼音追加」及层内顺序；
/// - 2–4 位完整单音节：五笔精确/简码/词组 → 直接拼音候选 → 五笔前缀补全；
/// - 动态调频（仅限 2–4 位完整单音节）：拼音候选有近期上屏记录时，近期键优先（同键再按上面顺序），
///   让反复选中的拼音字也能升到第一页/首位；1 位一级简码及其它非完整音节严格保持原五笔优先，
///   无近期记录时与静态规则完全一致。
pub fn merge_mixed_candidates(
    wubi: &[Candidate],
    pinyin: &[Candidate],
    input: &str,
    boost: &dyn CandidateBoost,
) -> (Vec<Candidate>, usize) {
    // 仅 2–4 位完整音节（如 ya/ta/sou/fan/shi/gong）按实测基线：五笔非前缀（简码/全码/词组/
    // 同码用户词）在前，其次直接拼音候选，最后五笔前缀补全。1 位简码（b）与非完整音节（wq/nh）不重排。
    let complete = complete_single_syllable(input);
    // 实测基线：2 位完整音节先保留高权重五笔简码（ta→长、ya→度）再拼音（塌/牙…）；
    // 3–4 位完整音节则直接拼音候选（sou→搜、shi→石）先于五笔候选。
    let pinyin_first = complete && input.len() >= 3;
    let mut out: Vec<Candidate> =
        Vec::with_capacity((wubi.len() + pinyin.len()).min(MIXED_MAX_CANDIDATES));
    let mut body: Vec<Candidate> = Vec::new();
    let mut deferred: Vec<Candidate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for c in wubi {
        if body.len() + deferred.len() >= MIXED_MAX_CANDIDATES {
            break;
        }
        if seen.insert(c.text.to_string()) {
            // 实测基线：高权重五笔三级简码（如 qie→销 99M、bai→陈 403M、tie→稍 204M、dan→碟 73M、ran→拒 35M、san→柜 44M）
            // 排在拼音候选前；低权重简码（shi→椒 19.8M、fan→堞 0.3M）不越级。30M 为按实测基线校准的通用分界；
            // 五笔全码/词组（sou→杰）仍按完整音节规则在拼音之后。
            if pinyin_first && c.source == Source::WubiJian3 && c.weight >= 30_000_000 {
                out.push(c.clone());
            } else if complete && is_wubi_prefix_only(c, input) {
                deferred.push(c.clone());
            } else {
                body.push(c.clone());
            }
        }
    }
    if !pinyin_first {
        out.append(&mut body);
    }
    let mut added = 0usize;
    for c in pinyin {
        if out.len() + body.len() + deferred.len() >= MIXED_MAX_CANDIDATES {
            break;
        }
        if seen.insert(c.text.to_string()) {
            out.push(c.clone());
            added += 1;
        }
    }
    if !complete {
        return (out, added);
    }
    if pinyin_first {
        out.append(&mut body);
    }
    out.append(&mut deferred);
    // 实测基线对齐：2 位完整音节（ya/yi）保持五笔优先层固定，拼音近期不越过五笔简码（度/就）；
    // 3–4 位完整音节才允许非简码直接候选跨通道提前（sou 选杰可升到拼音搜前），但高权重
    // WubiJian3（qie→销）仍是固定优先层，连续选切也不能把销挤下第一（2026-12-24 复测）。
    if pinyin_first && out.iter().any(|c| recent_direct(c, input, boost)) {
        let fixed = out
            .iter()
            .take_while(|c| c.source == Source::WubiJian3 && c.weight >= 30_000_000)
            .count();
        let mut rest = out.split_off(fixed);
        let mut front = Vec::new();
        let mut tail = Vec::new();
        for c in rest.drain(..) {
            if recent_direct(&c, input, boost) {
                front.push(c);
            } else {
                tail.push(c);
            }
        }
        for i in 1..front.len() {
            let mut j = i;
            while j > 0 && boost.recent_rank(&front[j - 1].text) < boost.recent_rank(&front[j].text)
            {
                front.swap(j - 1, j);
                j -= 1;
            }
        }
        out.append(&mut front);
        out.append(&mut tail);
    }
    (out, added)
}

/// 混输查询（§5.3）：
/// - 缓冲含 `'` 或长度 >4：只走拼音通道（`wubi=None`）；
/// - 缓冲 1–4 位 `a`–`z`：五笔通道候选在前（整体优先），拼音通道候选按文本去重后追加；
///   若五笔无候选则结果即拼音候选。
pub fn query_mixed(
    buffer: &str,
    cfg: &Config,
    index: &WubiIndex<'_>,
    boost: &dyn CandidateBoost,
    pinyin: &dyn PinyinLookup,
) -> MixedQuery {
    let wubi_applicable = !buffer.is_empty()
        && buffer.len() <= 4
        && !buffer.contains('\'')
        && buffer.bytes().all(|b| b.is_ascii_lowercase());
    let channel = query_pinyin_channel(buffer, cfg, pinyin, boost);
    let wubi = if wubi_applicable {
        let mut wq = index.query_with(buffer, QueryOptions::from_config(cfg), boost);
        // 完整音节且有拼音候选：Z 通配只是兜底，不能抢在拼音前，也不能用同文本五笔通配去重吞掉拼音候选。
        if wq.z_wildcards > 0 && complete_single_syllable(buffer) && !channel.candidates.is_empty()
        {
            None
        } else {
            // 混输里拼音通道有候选时，剔除 Wubi 全码/前缀的低权重/表外生僻单字，避免占满首屏
            // （如 ch 的驢/覌/驉…、dei 的𠨸/髾/髿…）；拼音为空（纯五笔码）时不筛选以保留生僻字可打。
            if !channel.candidates.is_empty() {
                filter_rare_wubi_in_mixed(&mut wq);
            }
            Some(wq)
        }
    } else {
        None
    };
    let (candidates, pinyin_added) = if let Some(wq) = &wubi {
        merge_mixed_candidates(&wq.candidates, &channel.candidates, buffer, boost)
    } else {
        let added = channel.candidates.len();
        (channel.candidates, added)
    };
    MixedQuery {
        candidates,
        wubi,
        pinyin_added,
        segmentation: channel.segmentation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wubi_query::{BonusTable, NoBoost};
    use std::collections::HashMap;

    type MockMap = HashMap<(u16, String), Vec<(String, u32, u16)>>;

    #[derive(Default)]
    struct MockLookup {
        /// (kind, key) → [(text, weight, flags)]
        map: MockMap,
    }

    impl MockLookup {
        fn new(rows: &[(u16, &str, &str, u32, u16)]) -> Self {
            let mut m = Self::default();
            for &(kind, key, text, weight, flags) in rows {
                m.map.entry((kind, key.to_string())).or_default().push((
                    text.to_string(),
                    weight,
                    flags,
                ));
            }
            for list in m.map.values_mut() {
                list.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| cmp_utf16_units(&a.0, &b.0))
                        .then_with(|| a.0.cmp(&b.0))
                });
            }
            m
        }
    }

    impl PinyinLookup for MockLookup {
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
            merge_hits(hits, limit)
        }
    }

    fn mock_rows() -> Vec<(u16, &'static str, &'static str, u32, u16)> {
        vec![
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
            (PY_KIND_INITIAL, "wq", "你", 99999, PY_FLAG_WORD), // 与五笔重复，应被去重
            (PY_KIND_INITIAL, "zgrm", "中国人民", 1364, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "zh", "最后", 38459, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "zh", "之后", 37747, PY_FLAG_WORD),
            (PY_KIND_INITIAL, "b", "不", 52000, PY_FLAG_WORD),
            // 单字音节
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
            (PY_KIND_SINGLE, "sou", "搜", 2944, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "sou", "艘", 630, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "sou", "叟", 112, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "fan", "饭", 11199, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "fan", "反", 6966, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "fan", "烦", 6871, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "fan", "翻", 5742, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "fan", "凡", 4520, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ya", "呀", 79232, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ya", "丫", 5309, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ya", "压", 4148, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ya", "亚", 4107, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ya", "牙", 3233, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "ya", "雅", 2996, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "za", "咋", 12160, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "za", "砸", 6923, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "za", "杂", 2519, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "za", "匝", 149, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "za", "扎", 135, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "qie", "且", 12175, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "qie", "切", 9716, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "qie", "妾", 427, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "qie", "窃", 249, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "qie", "茄", 197, PY_FLAG_CHAR),
            (PY_KIND_SINGLE, "qie", "怯", 158, PY_FLAG_CHAR),
        ]
    }

    fn mock() -> MockLookup {
        MockLookup::new(&mock_rows())
    }

    fn cfg() -> Config {
        Config::default()
    }

    fn channel(buffer: &str, c: &Config, m: &MockLookup) -> PinyinChannelResult {
        query_pinyin_channel(buffer, c, m, &NoBoost)
    }

    fn texts(r: &PinyinChannelResult) -> Vec<&str> {
        r.candidates.iter().map(|c| c.text.as_ref()).collect()
    }

    #[test]
    fn segment_golden_and_tiebreaks() {
        let s = SyllableTable::embedded();
        let seg = |buf: &str| segment_pinyin(buf, s, MAX_PINYIN_SYLLABLES);
        // 完整切分：最少音节 + 更长靠前
        assert_eq!(
            seg("nihao").unwrap(),
            Segmentation {
                complete: vec!["ni".into(), "hao".into()],
                partial: None,
                pending: false
            }
        );
        assert_eq!(seg("niha").unwrap().complete, vec!["ni", "ha"]);
        assert_eq!(seg("xian").unwrap().complete, vec!["xian"]); // 1 音节优先于 xi+an
        assert_eq!(seg("fangan").unwrap().complete, vec!["fang", "an"]); // 同 2 音节：长音节靠前
        assert_eq!(seg("zhongguo").unwrap().complete, vec!["zhong", "guo"]);
        // 别名规范形
        assert_eq!(seg("lve").unwrap().complete, vec!["lue"]);
        assert_eq!(seg("lue").unwrap().complete, vec!["lue"]);
        assert_eq!(seg("nve").unwrap().complete, vec!["nue"]);
        assert_eq!(seg("lve'dai").unwrap().complete, vec!["lue", "dai"]);
        // 末尾未完成音节
        assert_eq!(
            seg("nih").unwrap(),
            Segmentation {
                complete: vec!["ni".into()],
                partial: Some("h".into()),
                pending: false
            }
        );
        assert_eq!(
            seg("zh").unwrap(),
            Segmentation {
                complete: vec![],
                partial: Some("zh".into()),
                pending: false
            }
        );
        assert_eq!(seg("zho").unwrap().partial.as_deref(), Some("zho"));
        assert_eq!(seg("zhongg").unwrap().complete, vec!["zhong"]);
        assert_eq!(seg("zhongg").unwrap().partial.as_deref(), Some("g"));
        assert_eq!(seg("zh").unwrap().syllable_count(), 1);
        // 含 ' 的硬边界
        assert_eq!(seg("xi'an").unwrap().complete, vec!["xi", "an"]);
        assert_eq!(seg("xi'a").unwrap().complete, vec!["xi", "a"]);
        assert_eq!(
            seg("xi'").unwrap(),
            Segmentation {
                complete: vec!["xi".into()],
                partial: None,
                pending: true
            }
        );
        assert_eq!(
            seg("ni'hao'").unwrap(),
            Segmentation {
                complete: vec!["ni".into(), "hao".into()],
                partial: None,
                pending: true
            }
        );
        // 无法切分/非法
        assert!(seg("zgrm").is_none());
        assert!(seg("wq").is_none());
        assert!(seg("n'h").is_some_and(|x| x.partial.as_deref() == Some("h"))); // n + h 前缀
        assert!(seg("").is_none());
        assert!(seg("Ni").is_none());
        assert!(seg("ni hao").is_none());
        assert!(seg("'ni").is_none());
        assert!(seg("ni''hao").is_none());
        assert!(seg("ni'xq").is_none()); // 末段非音节且非前缀
        assert!(seg("n'xq").is_none());
        assert!(seg("wq'").is_none()); // 前段 wq 非完整音节
                                       // 8 音节上限
        assert!(seg("aaaaaaaa").is_some());
        assert_eq!(seg("aaaaaaaa").unwrap().complete.len(), 8);
        assert!(seg("aaaaaaaaa").is_none());
        assert!(seg("a'a'a'a'a'a'a'a'a").is_none());
        assert!(seg("a'a'a'a'a'a'a'a").is_some());
        // 超长（>32）与 32 长度边界
        let long = "a".repeat(33);
        assert!(seg(&long).is_none());
        let s32 = "a".repeat(32);
        assert!(seg(&s32).is_none() || seg(&s32).unwrap().syllable_count() <= 8);
        // lo/hm/ng 等特殊音节仍可完整
        assert_eq!(seg("ng").unwrap().complete, vec!["ng"]);
        assert_eq!(seg("lo").unwrap().complete, vec!["lo"]);
    }

    #[test]
    fn channel_golden_tiers_and_sources() {
        let c = cfg();
        let m = mock();
        // nihao: 全拼精确 你好 → 前缀追加 你好啊/你好吗；纯拼音上下文（len>4）来源 PinyinFull
        let r = channel("nihao", &c, &m);
        assert_eq!(texts(&r), vec!["你好", "你好啊", "你好吗"]);
        assert!(r.candidates.iter().all(|x| x.source == Source::PinyinFull));
        assert_eq!(r.candidates[0].weight, 20728);
        assert_eq!(r.candidates[0].pinyin.as_deref(), Some("ni'hao"));
        // T2.8：拼音候选补齐五笔自动编码（UI `(全码)` 提示；3 字词前 1+1+2 规则）
        assert_eq!(r.candidates[0].wubi_code.as_deref(), Some("wqvb"));
        assert_eq!(r.candidates[1].wubi_code.as_deref(), Some("wvkb"));
        assert_eq!(r.candidates[2].wubi_code.as_deref(), Some("wvkc"));
        assert_eq!(r.segmentation.as_ref().unwrap().complete, vec!["ni", "hao"]);

        // nh: 混输上下文（len≤4）→ 来源 PinyinMixed；完整简拼 你好/女孩/您好
        let r = channel("nh", &c, &m);
        assert_eq!(texts(&r), vec!["你好", "女孩", "您好"]);
        assert!(r.candidates.iter().all(|x| x.source == Source::PinyinMixed));
        assert_eq!(
            r.segmentation.as_ref().unwrap().partial.as_deref(),
            Some("h")
        );

        // zgrm: 无切分，仍走完整简拼
        let r = channel("zgrm", &c, &m);
        assert_eq!(texts(&r), vec!["中国人民"]);
        assert_eq!(r.segmentation, None);
        assert_eq!(r.candidates[0].source, Source::PinyinMixed);

        // xi'an: 含 ' → 纯拼音；精确 西安/西岸 先于前缀追加 西安市
        let r = channel("xi'an", &c, &m);
        assert_eq!(texts(&r), vec!["西安", "西岸", "西安市"]);
        assert!(r.candidates.iter().all(|x| x.source == Source::PinyinFull));
        assert_eq!(r.candidates[0].wubi_code.as_deref(), Some("sgpv"));
        assert_eq!(r.candidates[1].wubi_code.as_deref(), Some("sgmd"));
        assert_eq!(r.candidates[2].wubi_code.as_deref(), Some("spym"));

        // niha: 完整切分 ni+ha 但全拼键无精确条目 → 前缀 你好/你还/…；混输上下文
        let r = channel("niha", &c, &m);
        assert_eq!(texts(&r), vec!["你好", "你还", "你好啊", "你好吗"]);
        assert!(r.candidates.iter().all(|x| x.source == Source::PinyinMixed));

        // nih: 末尾部分音节 h → 全拼前缀 ni'h
        let r = channel("nih", &c, &m);
        assert_eq!(texts(&r)[0], "你好");
        assert!(texts(&r).contains(&"你还"));
        assert_eq!(
            r.segmentation.as_ref().unwrap().partial.as_deref(),
            Some("h")
        );

        // ni: 单字精确 你/拟/尼 → 初始（无）→ 单字前缀追加 年/您
        let r = channel("ni", &c, &m);
        assert_eq!(texts(&r), vec!["你", "拟", "尼", "年", "您"]);
        // n: 精确 嗯 → 前缀追加 你/年/您（仍遵守 tier：精确在前）
        let r = channel("n", &c, &m);
        assert_eq!(texts(&r)[0], "嗯");
        assert!(texts(&r).contains(&"你"));
        // an：单字精确 按/俺 → 完整简拼 按钮?（mock 无）→ 单字前缀 昂
        let r = channel("an", &c, &m);
        assert_eq!(texts(&r), vec!["按", "俺", "昂"]);
        // 单字与简拼同键（真实数据 46 组；mock 用 zh 验证 tier 顺序）
        // zh: 部分单音节；完整简拼 最后/之后（Tier B）先于前缀合并（Tier C：中/这/找/中国）
        let r = channel("zh", &c, &m);
        assert_eq!(texts(&r), vec!["最后", "之后", "中", "这", "中国", "找"]);
        // xi'（末尾 '）：全拼前缀 xi' 按权重 → 西安/西安市/西岸；初始 xi（无）；来源 PinyinFull
        let r = channel("xi'", &c, &m);
        assert_eq!(texts(&r), vec!["西安", "西安市", "西岸"]);
        assert!(r.segmentation.as_ref().unwrap().pending);

        // lve / lue 规范等价
        let a = channel("lve", &c, &m);
        let b = channel("lue", &c, &m);
        assert_eq!(texts(&a), vec!["略"]);
        assert_eq!(a.candidates, b.candidates);
        assert_eq!(a.candidates[0].wubi_code.as_deref(), Some("ltkg"));
        assert_eq!(a.segmentation.as_ref().unwrap().complete, vec!["lue"]);

        // 开关：关全拼仅简拼；关简拼仅全拼；全关无候选
        let mut c2 = c.clone();
        c2.input.mixed_pinyin_full = false;
        assert!(channel("nihao", &c2, &m).candidates.is_empty());
        let r = channel("nh", &c2, &m);
        assert_eq!(texts(&r), vec!["你好", "女孩", "您好"]);
        let mut c3 = c.clone();
        c3.input.mixed_pinyin_initial = false;
        assert!(channel("nh", &c3, &m).candidates.is_empty());
        let r = channel("nihao", &c3, &m);
        assert_eq!(texts(&r), vec!["你好", "你好啊", "你好吗"]);
        let mut c4 = c.clone();
        c4.input.mixed_pinyin_full = false;
        c4.input.mixed_pinyin_initial = false;
        assert!(channel("nihao", &c4, &m).candidates.is_empty());
    }

    #[test]
    fn channel_boost_and_dedup() {
        let c = cfg();
        let m = mock();
        // 无加成：niha 前缀 tier 按原始权重 你好(20728) > 你还(3685) > 你好啊(307) > 你好吗(182)
        let r0 = channel("niha", &c, &m);
        assert_eq!(texts(&r0), vec!["你好", "你还", "你好啊", "你好吗"]);
        assert_eq!(r0.candidates[1].weight, 3685);

        // T1.9 加成后：tier 内按「原始权重 + 加成」重排；你还 3685 + 4,000,000,000 跃居 tier 首位
        let mut b = BonusTable::new();
        b.insert("你还", 4_000_000_000);
        let r = query_pinyin_channel("niha", &c, &m, &b);
        assert_eq!(texts(&r), vec!["你还", "你好", "你好啊", "你好吗"]);
        assert_eq!(r.candidates[0].text.as_ref(), "你还");
        assert_eq!(r.candidates[0].weight, 4_000_003_685);
        assert_eq!(r.segmentation.as_ref().unwrap().complete, vec!["ni", "ha"]);

        // 加成写到 u32::MAX 以上：有效权重（u64）仍参与排序，写回饱和到 u32::MAX
        b.insert("你还", u32::MAX);
        let r = query_pinyin_channel("niha", &c, &m, &b);
        let hit = r
            .candidates
            .iter()
            .find(|x| x.text.as_ref() == "你还")
            .unwrap();
        assert_eq!(hit.weight, u32::MAX);
        assert_eq!(r.candidates[0].text.as_ref(), "你还");
    }

    #[test]
    fn boost_reorders_within_tier_but_never_crosses_tier() {
        let c = cfg();
        let m = mock();

        // nh：完整简拼 tier [你好 20728, 女孩 11831, 您好 4623]；女孩 +10000 → 21831 > 20728
        let mut b = BonusTable::new();
        b.insert("女孩", 10_000);
        let r = query_pinyin_channel("nh", &c, &m, &b);
        assert_eq!(texts(&r), vec!["女孩", "你好", "您好"]);
        assert_eq!(r.candidates[0].weight, 21_831);
        assert_eq!(r.candidates[1].weight, 20_728);
        assert!(r.candidates.iter().all(|x| x.source == Source::PinyinMixed));

        // zh：tier B（完整简拼 最后/之后）恒先于 tier C（部分音节前缀 中/这/中国/找）；
        // 即使把 tier C 的 中 加到远超 tier B，也不能越级。
        let mut b = BonusTable::new();
        b.insert("中", 1_000_000);
        let r = query_pinyin_channel("zh", &c, &m, &b);
        assert_eq!(texts(&r), vec!["最后", "之后", "中", "这", "中国", "找"]);
        assert_eq!(r.candidates[2].weight, 1_243_213);

        // 同一 tier C 内重排：找 78056 + 500000 = 578056 > 中 243213 > 这 178109 > 中国 106588
        let mut b = BonusTable::new();
        b.insert("找", 500_000);
        let r = query_pinyin_channel("zh", &c, &m, &b);
        assert_eq!(texts(&r), vec!["最后", "之后", "找", "中", "这", "中国"]);
        assert_eq!(r.candidates[2].weight, 578_056);

        // nihao：精确全拼 tier（你好）恒先于前缀 tier（你好啊/你好吗）；
        // 把低 tier 的 你好啊 加成到 1000307 仍排第二，仅在前缀 tier 内重排。
        let mut b = BonusTable::new();
        b.insert("你好啊", 1_000_000);
        let r = query_pinyin_channel("nihao", &c, &m, &b);
        assert_eq!(texts(&r), vec!["你好", "你好啊", "你好吗"]);
        assert_eq!(r.candidates[0].weight, 20_728);
        assert_eq!(r.candidates[1].weight, 1_000_307);
        assert!(r.candidates.iter().all(|x| x.source == Source::PinyinFull));

        // 跨 tier 文本去重：高 tier 的文本保留高 tier 的原始权重 + 加成，不被低 tier 重复计入
        let mut b = BonusTable::new();
        b.insert("你好", 10);
        let r = query_pinyin_channel("nihao", &c, &m, &b);
        assert_eq!(texts(&r), vec!["你好", "你好啊", "你好吗"]);
        assert_eq!(r.candidates[0].weight, 20_738);
    }

    #[test]
    fn mixed_merge_wubi_first_and_pinyin_appended() {
        let c = cfg();
        let m = mock();
        let idx = WubiIndex::embedded();
        // wq：五笔通道 100 条（首位 你），拼音 完全/武器追加在后；与五笔重复的 你 被去重
        let q = query_mixed("wq", &c, idx, &NoBoost, &m);
        let wq = q.wubi.as_ref().unwrap();
        assert!(wq.candidates.len() <= DEFAULT_MAX_CANDIDATES);
        assert_eq!(q.candidates[0].text.as_ref(), "你");
        assert!(q.candidates[0].source.is_wubi());
        let wlen = wq.candidates.len();
        assert_eq!(q.candidates[wlen].text.as_ref(), "完全");
        assert_eq!(q.candidates[wlen].source, Source::PinyinMixed);
        assert_eq!(q.candidates[wlen + 1].text.as_ref(), "武器");
        assert_eq!(q.pinyin_added, 2); // 你 去重
        assert!(
            q.candidates
                .iter()
                .filter(|x| x.text.as_ref() == "你")
                .count()
                == 1
        );
        assert_eq!(q.segmentation, None);

        // nihao：含长度>4 → 只拼音，wubi=None
        let q = query_mixed("nihao", &c, idx, &NoBoost, &m);
        assert!(q.wubi.is_none());
        assert_eq!(
            q.candidates
                .iter()
                .map(|x| x.text.as_ref())
                .collect::<Vec<_>>(),
            vec!["你好", "你好啊", "你好吗"]
        );
        assert_eq!(q.pinyin_added, 3);

        // xi'an：含 ' → 只拼音（即使长度≤4）
        let q = query_mixed("xi'an", &c, idx, &NoBoost, &m);
        assert!(q.wubi.is_none());
        assert_eq!(q.candidates[0].text.as_ref(), "西安");

        // nh：五笔候选（收…）整体在前；拼音 你好/女孩/您好 追加在后且来源 PinyinMixed
        let q = query_mixed("nh", &c, idx, &NoBoost, &m);
        let wq = q.wubi.as_ref().unwrap();
        assert_eq!(q.candidates[0].text.as_ref(), "收"); // 五笔 j2
        let wlen = wq.candidates.len();
        assert_eq!(q.candidates[wlen].text.as_ref(), "你好");
        assert_eq!(q.candidates[wlen].source, Source::PinyinMixed);
        assert_eq!(q.pinyin_added, 3);

        // zgrm：五笔 z 通配在前（寶…）；拼音 中国人民 追加
        let q = query_mixed("zgrm", &c, idx, &NoBoost, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "寶");
        let wlen = q.wubi.as_ref().unwrap().candidates.len();
        assert_eq!(q.candidates[wlen].text.as_ref(), "中国人民");
        assert_eq!(q.candidates[wlen].source, Source::PinyinMixed);
    }

    #[derive(Default)]
    struct RecentBoost(HashMap<String, u32>);

    impl CandidateBoost for RecentBoost {
        fn bonus(&self, _text: &str) -> u32 {
            0
        }

        fn recent_rank(&self, text: &str) -> u32 {
            self.0.get(text).copied().unwrap_or(0)
        }
    }

    #[test]
    fn mixed_syllable_puts_pinyin_before_wubi_prefix_and_recent_pinyin_first() {
        let c = cfg();
        let m = mock();
        let idx = WubiIndex::embedded();

        // sou：按实测基线，3 位完整音节的直接拼音候选在前（搜/艘/叟），随后五笔精确/全码（杰/粟…）。
        // 新规则：混输里拼音通道有候选时过滤 Wubi 全码/前缀的低权重/表外生僻单字（sou 的 WubiPrefix 只有
        // 生僻字 䊲，过滤后不再出现；其它生僻前缀规则见 rare_single_and_wubi_prefix_are_filtered_in_mixed）。
        let q = query_mixed("sou", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        let sou = texts.iter().position(|&t| t == "搜").expect("搜");
        assert!(
            !q.candidates.iter().any(|c| c.source == Source::WubiPrefix),
            "sou 的生僻 WubiPrefix 应被过滤: {texts:?}"
        );
        assert_eq!(sou, 0, "完整音节拼音首位: {texts:?}");
        assert_eq!(q.candidates[0].source, Source::PinyinMixed);
        let jie = texts.iter().position(|&t| t == "杰").expect("杰");
        assert!(sou < jie, "拼音→五笔精确: {texts:?}");
        assert!(q.candidates[jie].source.is_wubi());
        assert!(texts.contains(&"艘") && texts.contains(&"叟"));

        // fan：拼音直接候选（饭/反/烦/翻/凡）在前，五笔三级简码「堞」随后；生僻 WubiPrefix 𦐫/𩄓 被过滤。
        let q = query_mixed("fan", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(q.candidates[0].source, Source::PinyinMixed);
        assert_eq!(texts[0], "饭", "mock 拼音词频顺序: {texts:?}");
        let fan = texts.iter().position(|&t| t == "翻").expect("翻");
        assert!(
            !q.candidates.iter().any(|c| c.source == Source::WubiPrefix),
            "fan 的生僻 WubiPrefix 应被过滤: {texts:?}"
        );
        let die = texts.iter().position(|&t| t == "堞").expect("堞");
        assert!(fan < die, "texts={texts:?}");

        // ya（2 位完整音节）：五笔简码「度」先，随后拼音单字（牙等），五笔前缀补全最后；
        // 牙在拼音表第 5 位也必须在第一页（不再被 174 个五笔候选挤到十几页后）。
        let q = query_mixed("ya", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts[0], "度");
        assert_eq!(q.candidates[0].source, Source::WubiJian2);
        let ya = texts.iter().position(|&t| t == "牙").expect("牙");
        let first_prefix = q
            .candidates
            .iter()
            .position(|c| c.source == Source::WubiPrefix)
            .expect("ya 五笔前缀");
        assert!(ya > 0 && ya < first_prefix && ya < 8, "texts={texts:?}");
        assert_eq!(q.candidates[ya].source, Source::PinyinMixed);
        assert!(q.candidates[1..first_prefix]
            .iter()
            .all(|x| x.source.is_pinyin()));
        // 实测基线对齐：选过多次牙后五笔二级简码「度」仍固定第一，牙只在拼音段内提前。
        let mut rbya = RecentBoost::default();
        rbya.0.insert("牙".to_string(), 2_900_000_000);
        let q = query_mixed("ya", &c, idx, &rbya, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "度");
        assert_eq!(q.candidates[0].source, Source::WubiJian2);
        assert_eq!(q.candidates[1].text.as_ref(), "牙");
        assert_eq!(q.candidates[1].source, Source::PinyinMixed);

        // za（完整音节 + Z 通配）：有拼音候选时跳过五笔通配兜底，拼音优先且不能被同文本去重吞掉。
        let q = query_mixed("za", &c, idx, &NoBoost, &m);
        assert!(
            q.wubi.is_none(),
            "za 完整音节有拼音候选时不应混入 Z 通配五笔"
        );
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(&texts[..3], &["咋", "砸", "杂"]);
        assert!(
            !texts.contains(&"开"),
            "五笔 Z 通配候选应让位拼音: {texts:?}"
        );

        // qie（完整音节 + 五笔三级简码）：按实测基线，销 wubi-j3 排第一，随后才是拼音候选；
        // 五笔全码/词组（sou 杰）仍按原规则排在拼音之后。
        let q = query_mixed("qie", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts[0], "销");
        assert_eq!(q.candidates[0].source, Source::WubiJian3);
        assert_eq!(texts[1], "且");
        assert_eq!(q.candidates[1].source, Source::PinyinMixed);
        assert!(texts.contains(&"切") && texts.contains(&"妾"));
        // 实测基线：连续选切 3 次并提交后再次 qie，销仍固定第一（拼音近期不能越过 j3 固定层）。
        let mut rbq = RecentBoost::default();
        rbq.0.insert("切".to_string(), 2_900_000_000);
        let q = query_mixed("qie", &c, idx, &rbq, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts[0], "销", "{texts:?}");
        assert_eq!(texts[1], "切", "{texts:?}");

        // 非完整音节/非混输输入不重排：wq 仍五笔候选在前、拼音追加（既有规则）。
        let q = query_mixed("wq", &c, idx, &NoBoost, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "你");
        assert!(q.candidates[0].source.is_wubi());
        assert_eq!(
            q.candidates[q.wubi.as_ref().unwrap().candidates.len()]
                .text
                .as_ref(),
            "完全"
        );

        // 近期选过「搜」/「翻」后跨通道升到首位（动态调频）；未近期时仍按静态顺序。
        let mut rb = RecentBoost::default();
        rb.0.insert("搜".to_string(), 2_000_000_000);
        let q = query_mixed("sou", &c, idx, &rb, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "搜");
        assert_eq!(q.candidates[0].source, Source::PinyinMixed);
        // 五笔候选也有近期记录时按 recent_rank 降序：搜最近/更频繁 → 排在杰前；反之杰在前。
        // 实测基线：即使只有五笔全码「杰」有近期记录，也能升到拼音搜前。
        let mut rb_jie = RecentBoost::default();
        rb_jie.0.insert("杰".to_string(), 2_900_000_000);
        let q = query_mixed("sou", &c, idx, &rb_jie, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "杰");
        assert_eq!(q.candidates[1].text.as_ref(), "搜");
        rb.0.insert("杰".to_string(), 2_000_000_100);
        rb.0.insert("搜".to_string(), 2_000_000_500);
        let q = query_mixed("sou", &c, idx, &rb, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "搜");
        assert_eq!(q.candidates[1].text.as_ref(), "杰");
        rb.0.insert("杰".to_string(), 2_000_000_900);
        let q = query_mixed("sou", &c, idx, &rb, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "杰");
        assert_eq!(q.candidates[1].text.as_ref(), "搜");
        let q = query_mixed("fan", &c, idx, &NoBoost, &m);
        assert_ne!(q.candidates[0].text.as_ref(), "翻");
        rb.0.insert("翻".to_string(), 2_000_000_000);
        let q = query_mixed("fan", &c, idx, &rb, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "翻");

        // 回归：单字母一级简码必须仍五笔优先——b=了；即使拼音候选「不」有近期记录也不得顶到「了」前。
        rb.0.insert("不".to_string(), 2_900_000_000);
        let q = query_mixed("b", &c, idx, &rb, &m);
        assert_eq!(q.candidates[0].text.as_ref(), "了");
        assert_eq!(q.candidates[0].source, Source::WubiJian1);
        let bu = q
            .candidates
            .iter()
            .position(|x| x.text.as_ref() == "不")
            .expect("拼音候选 不 仍应追加在五笔通道后");
        assert!(bu > 0, "不 不能压住一级简码 了");
    }

    #[test]
    fn mixed_buffer_with_apostrophe_and_long_inputs() {
        let c = cfg();
        let m = mock();
        let idx = WubiIndex::embedded();
        // 含 ' 即使长度≤4 也不走五笔
        let q = query_mixed("n'h", &c, idx, &NoBoost, &m);
        assert!(q.wubi.is_none());
        // 切分 n + 部分 h；全拼前缀 n'h 无；但初始键去 ' = "nh" 命中
        assert_eq!(
            q.candidates
                .iter()
                .map(|x| x.text.as_ref())
                .collect::<Vec<_>>(),
            vec!["你好", "女孩", "您好"]
        );
        assert!(q
            .candidates
            .iter()
            .all(|x| x.source == Source::PinyinInitial));
        // 长度 5+ 只拼音
        let q = query_mixed("zhongguo", &c, idx, &NoBoost, &m);
        assert!(q.wubi.is_none());
        // 完整切分 zhong+guo 但 mock 全拼精确无 zhongguo → 前缀 zhong'guo → 中国（精确无→前缀命中）
        assert_eq!(q.candidates[0].text.as_ref(), "中国");
    }

    struct RareMock;
    impl PinyinLookup for RareMock {
        fn exact(&self, key: &str, kind: u16, _limit: usize) -> Vec<PinyinHit> {
            let rows: &[(&str, u32)] = match (key, kind) {
                ("dei", PY_KIND_SINGLE) => &[("得", 13791)],
                ("pou", PY_KIND_SINGLE) => &[
                    ("剖", 251),
                    ("抔", 13),
                    ("婄", 11),
                    ("掊", 11),
                    ("裒", 6),
                    ("襃", 2),
                ],
                _ => &[],
            };
            rows.iter()
                .map(|(t, w)| PinyinHit {
                    text: (*t).into(),
                    key: key.into(),
                    kind,
                    flags: PY_FLAG_CHAR,
                    weight: *w,
                })
                .collect()
        }
        fn prefix(&self, prefix: &str, kind: u16, _limit: usize) -> Vec<PinyinHit> {
            let rows: &[(&str, u32)] = if kind == PY_KIND_SINGLE && prefix == "ch" {
                &[
                    ("吃", 900),
                    ("长", 800),
                    ("车", 700),
                    ("成", 600),
                    ("出", 500),
                ]
            } else {
                &[]
            };
            rows.iter()
                .map(|(t, w)| PinyinHit {
                    text: (*t).into(),
                    key: prefix.into(),
                    kind,
                    flags: PY_FLAG_CHAR,
                    weight: *w,
                })
                .collect()
        }
    }

    #[test]
    fn rare_single_and_wubi_prefix_are_filtered_in_mixed() {
        assert!(
            !PinyinChars::embedded().rows.is_empty(),
            "pinyin_chars.pack 应随仓库数据可用（否则过滤 fail-open）"
        );
        let c = cfg();
        let idx = WubiIndex::embedded();
        let m = RareMock;

        // ch（非完整拼音前缀）：WubiPrefix 全为生僻繁体/扩展字，混输有拼音前缀候选时应被过滤，首屏给拼音常用字。
        let q = query_mixed("ch", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts[0], "吃", "ch 应优先拼音前缀: {texts:?}");
        assert_eq!(q.candidates[0].source, Source::PinyinMixed);
        assert!(
            !texts.contains(&"驢") && !texts.contains(&"覌"),
            "{texts:?}"
        );

        // dei：wubi 全码 𠨸/前缀 髾 等生僻字被过滤，只保留拼音「得」。
        let q = query_mixed("dei", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts, vec!["得"], "dei 不应再混入生僻 Wubi 候选: {texts:?}");

        // pou：拼音单字层低权重生僻字（抔 13/裒 6 等）被过滤，首屏保留「剖」；Wubi 生僻全码同样过滤。
        let q = query_mixed("pou", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts[0], "剖", "{texts:?}");
        for rare in ["抔", "婄", "掊", "裒", "襃"] {
            assert!(!texts.contains(&rare), "{rare} 应被过滤: {texts:?}");
        }
        assert!(
            !texts.contains(&"冞") && !texts.contains(&"宩"),
            "{texts:?}"
        );

        // 纯五笔查询不受混输过滤影响（仍可检索生僻字）。
        let pure = idx.query("ch", QueryOptions::default());
        assert!(pure.candidates.iter().any(|x| x.text.as_ref() == "驢"));
    }

    struct PrefixPollutionMock;
    impl PinyinLookup for PrefixPollutionMock {
        fn exact(&self, key: &str, kind: u16, _limit: usize) -> Vec<PinyinHit> {
            if kind == PY_KIND_SINGLE && key == "yi" {
                [("一", 100u32), ("以", 90)]
                    .into_iter()
                    .map(|(t, w)| PinyinHit {
                        text: t.into(),
                        key: "yi".into(),
                        kind,
                        flags: PY_FLAG_CHAR,
                        weight: w,
                    })
                    .collect()
            } else {
                Vec::new()
            }
        }
        fn prefix(&self, prefix: &str, kind: u16, _limit: usize) -> Vec<PinyinHit> {
            if kind == PY_KIND_SINGLE && prefix == "yi" {
                [("因", 500u32, "yin"), ("影", 400, "ying")]
                    .into_iter()
                    .map(|(t, w, k)| PinyinHit {
                        text: t.into(),
                        key: k.into(),
                        kind,
                        flags: PY_FLAG_CHAR,
                        weight: w,
                    })
                    .collect()
            } else {
                Vec::new()
            }
        }
    }

    #[test]
    fn recent_prefix_candidate_does_not_hijack_exact_syllable() {
        let c = cfg();
        let idx = WubiIndex::embedded();
        let m = PrefixPollutionMock;
        // 「因」曾在别处（五笔 ld 或 yin）高频选中；yi 精确音节不得把它提到首屏第一位。
        let mut rb = RecentBoost::default();
        rb.0.insert("因".to_string(), 500_000_000);
        let q = query_mixed("yi", &c, idx, &NoBoost, &m);
        let texts: Vec<&str> = q.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts[0], "就", "{texts:?}");
        assert_eq!(texts[1], "一", "{texts:?}");
        let yin_pos = texts
            .iter()
            .position(|&t| t == "因")
            .expect("因保留在前缀层候选");
        assert!(
            yin_pos > 1,
            "因(yin) 是 yi 的前缀候选，不得跨到精确候选/五笔直接候选前: {texts:?}"
        );
        // 只有直接候选（五笔就 / 拼音一）参与近期重排；前缀因仍留在原位。
        rb.0.insert("一".to_string(), 400_000_000);
        let q2 = query_mixed("yi", &c, idx, &rb, &m);
        let texts2: Vec<&str> = q2.candidates.iter().map(|x| x.text.as_ref()).collect();
        assert_eq!(texts2[0], "就", "2位完整音节五笔简码固定第一: {texts2:?}");
        assert_eq!(texts2[1], "一", "近期拼音只在拼音段内提前: {texts2:?}");
        let yin2 = texts2.iter().position(|&t| t == "因").expect("因");
        assert!(yin2 > 1, "{texts2:?}");
    }
}
