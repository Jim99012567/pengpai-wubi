//! 用户词库抽象（T1.11 Engine 集成接口）。
//!
//! `pp-core` 不依赖 `pp-dict`：引擎通过本模块的 [`UserLexicon`] trait 访问用户词库的读写能力
//! （加成、拼音/五笔命中、词条状态、学习写入、自动造词写入），由 `pp-dict::UserStore` 实现。
//! 同时提供两个适配器：
//! - [`LexiconBoost`]：把 `UserLexicon::bonus` 暴露为 [`CandidateBoost`]（五笔/拼音排序加成）；
//! - [`LexiconPinyin`]：把基础 `PinyinLookup` 与用户拼音命中合并为合成 `PinyinLookup`
//!   （与 `pp-dict::UserPinyinLookup` 同一口径：基础优先、按文本去重、权重降序 → 文本 UTF-16 → key → kind）。
//!
//! 未接入用户词库时使用 [`NoLexicon`]（全部零加成/空命中/写入无效）。

use std::fmt;

use crate::pinyin_query::{cmp_utf16_units, PinyinHit, PinyinLookup};
use crate::wubi_query::CandidateBoost;

/// 单次五笔查询最多向用户层取的五笔命中条数（与基础候选上限 100 对齐）。
pub const USER_WUBI_HIT_LIMIT: usize = 100;

/// 动态调频作用域（按输入模式分别存储）。
pub const RECENT_SCOPE_MIXED: u8 = 0;
pub const RECENT_SCOPE_WUBI: u8 = 1;
pub const RECENT_SCOPE_PINYIN: u8 = 2;

/// 用户五笔词条命中（`UserLexicon::wubi_hits` 输出；T1.9 定义、T1.11 移入 `pp-core` 供合并使用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserWubiHit {
    pub text: String,
    pub wubi_code: String,
    /// 用户声明的拼音键（规范全拼 `ni'hao` / 单字音节 `ni` / 简拼 `nh`；可空）。
    pub pinyin_key: String,
    /// 用户权重 1..=65535（原始值）。
    pub weight: u32,
    /// `USER_FLAG_*`。
    pub flags: u16,
    pub updated_at: u64,
    /// 有效加成 `user_bonus(weight, updated_at, now)`。
    pub bonus: u32,
    /// 五笔码恰等于输入（true）或仅为前缀匹配（false）。
    pub exact: bool,
}

/// 用户词条状态（自动造词去重与防复活用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordState {
    /// 不存在。
    Absent,
    /// 存在有效词条。
    Active,
    /// 已被删除（墓碑）：自动造词/学习不得无提示地复活。
    Tombstone,
}

/// 用户词库访问错误（`pp-dict::UserError` 等实现方转换而来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexiconError {
    pub message: String,
}

impl LexiconError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for LexiconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LexiconError {}

/// 一次「选中候选」学习请求（由 [`crate::engine::Engine`] 生成）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnRequest {
    pub text: String,
    /// 五笔码（五笔候选取候选全码；拼音候选按规则自动编码，编码失败为 `None`）。
    pub wubi_code: Option<String>,
    /// 拼音键（单字音节或 `'` 连接全拼；未知/缺失为 `None`）。
    pub pinyin_key: Option<String>,
    /// 候选是否来自拼音通道（决定来源 flag 与 `PINYIN_ONLY`/`AUTO_CODED` 标记）。
    pub from_pinyin: bool,
    pub now: u64,
}

/// 自动造词请求（2–4 个连续单字上屏组成）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoPhraseRequest {
    pub text: String,
    pub wubi_code: String,
    /// 单字主音连接的拼音键；任一字缺拼音时为空串（只保留五笔码）。
    pub pinyin_key: String,
    /// 初始权重（[`crate::auto_phrase::AUTO_PHRASE_WEIGHT`] = 1）。
    pub weight: u32,
    pub now: u64,
}

/// 用户词库抽象（读 + 写）。`pp-dict::UserStore` 提供持久化实现；测试/空实现见 [`NoLexicon`]。
pub trait UserLexicon {
    /// 本轮查询的动态调频作用域：混输/纯五笔/纯拼音（供模式隔离的频次实现；默认无操作）。
    fn set_recent_scope(&self, _scope: u8) {}

    /// 文本的用户加成（同文本多条取最大，见 `user_bonus`）。
    fn bonus(&self, text: &str, now: u64) -> u32;

    /// 用户拼音命中（`exact=true` 精确键 / `false` 前缀键）；用户词条原始权重为 0，
    /// 有效分数由加成在通道 tier 内统一施加（不双计）。
    fn pinyin_hits(&self, key: &str, kind: u16, exact: bool, limit: usize) -> Vec<PinyinHit>;

    /// 用户五笔命中（exact/prefix；跳过墓碑、仅拼音词与无码词条）。
    fn wubi_hits(&self, input: &str, now: u64, limit: usize) -> Vec<UserWubiHit>;

    /// 查询身份键 `(text, wubi_code)` 的状态（active / tombstone / absent）。
    fn word_state(&self, text: &str, wubi_code: &str) -> WordState;

    /// 学习一次候选选择（`weight += 1`、`updated_at = now`、flags/拼音合并；不存在则新建）。
    /// 返回是否写入了数据（`Ok(false)` 表示实现方判定无需写入）。
    fn learn(&mut self, req: &LearnRequest) -> Result<bool, LexiconError>;

    /// 写入自动造词（初始权重 `weight`、flag=auto/auto_coded）；已存在同文本+同码或墓碑时跳过
    /// （`Ok(false)`，不得复活被删除词条）。
    fn add_auto_phrase(&mut self, req: &AutoPhraseRequest) -> Result<bool, LexiconError>;

    /// 加成分上界（`bonus(text, now) <= bound` 对所有文本成立）；未知返回 `None`。
    /// 供 `WubiIndex` 单键 `z` 查询剪枝（T4.4）。
    fn bonus_bound(&self, _now: u64) -> Option<u32> {
        None
    }

    /// 动态调频加成（近期上屏的词/字）：与 `bonus` 分开口径，由 `LexiconBoost` 在
    /// `input.dynamic_freq=true` 时叠加；默认 0（无调频）。
    fn recency_bonus(&self, _text: &str, _now: u64) -> u32 {
        0
    }

    /// 动态调频加成分上界（无近期记录时返回 0，避免影响查询剪枝）。
    fn recency_bound(&self, _now: u64) -> u32 {
        0
    }

    /// 记录一次词/字上屏（供动态调频按近期输入排序）；默认无操作。
    fn record_recent(&mut self, _text: &str, _now: u64) {}
}

/// 用户层上下文：词库引用 + 当前时间（Unix 秒；加成/最近使用分档/学习时间戳）。
#[derive(Clone, Copy)]
pub struct UserLayer<'a> {
    pub lexicon: &'a dyn UserLexicon,
    pub now: u64,
}

impl<'a> UserLayer<'a> {
    pub fn new(lexicon: &'a dyn UserLexicon, now: u64) -> Self {
        Self { lexicon, now }
    }
}

/// 空用户层：零加成、无命中、无写入（纯基础词库 / 回放 / 基准用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoLexicon;

impl UserLexicon for NoLexicon {
    fn bonus(&self, _text: &str, _now: u64) -> u32 {
        0
    }

    fn bonus_bound(&self, _now: u64) -> Option<u32> {
        Some(0)
    }

    fn pinyin_hits(&self, _key: &str, _kind: u16, _exact: bool, _limit: usize) -> Vec<PinyinHit> {
        Vec::new()
    }

    fn wubi_hits(&self, _input: &str, _now: u64, _limit: usize) -> Vec<UserWubiHit> {
        Vec::new()
    }

    fn word_state(&self, _text: &str, _wubi_code: &str) -> WordState {
        WordState::Absent
    }

    fn learn(&mut self, _req: &LearnRequest) -> Result<bool, LexiconError> {
        Ok(false)
    }

    fn add_auto_phrase(&mut self, _req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
        Ok(false)
    }
}

/// [`CandidateBoost`] 适配器：`bonus(text) = user.bonus(text, now)`；
/// 另把动态调频 `user.recency_bonus(text, now)` 暴露为独立的 `recent_rank`（不混入静态分数）。
#[derive(Debug, Clone, Copy)]
pub struct LexiconBoost<'a, L: UserLexicon + ?Sized> {
    user: &'a L,
    now: u64,
    dynamic_freq: bool,
}

impl<'a, L: UserLexicon + ?Sized> LexiconBoost<'a, L> {
    pub fn new(user: &'a L, now: u64) -> Self {
        Self {
            user,
            now,
            dynamic_freq: true,
        }
    }

    /// 是否启用动态调频加成（`input.dynamic_freq`）。
    pub fn with_dynamic_freq(mut self, on: bool) -> Self {
        self.dynamic_freq = on;
        self
    }

    pub fn user(&self) -> &'a L {
        self.user
    }

    pub fn now(&self) -> u64 {
        self.now
    }
}

impl<L: UserLexicon + ?Sized> CandidateBoost for LexiconBoost<'_, L> {
    fn bonus(&self, text: &str) -> u32 {
        self.user.bonus(text, self.now)
    }

    fn bonus_bound(&self) -> Option<u32> {
        self.user.bonus_bound(self.now)
    }

    fn recent_rank(&self, text: &str) -> u32 {
        if self.dynamic_freq {
            self.user.recency_bonus(text, self.now)
        } else {
            0
        }
    }

    fn recent_bound(&self) -> u32 {
        if self.dynamic_freq {
            self.user.recency_bound(self.now)
        } else {
            0
        }
    }
}

fn merge_lookup_hits(mut base: Vec<PinyinHit>, user: Vec<PinyinHit>) -> Vec<PinyinHit> {
    let mut seen: std::collections::HashSet<String> = base.iter().map(|h| h.text.clone()).collect();
    for h in user {
        if seen.insert(h.text.clone()) {
            base.push(h);
        }
    }
    base.sort_by(|a, b| {
        b.weight
            .cmp(&a.weight)
            .then_with(|| cmp_utf16_units(&a.text, &b.text))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    base
}

/// 基础拼音词典 + 用户层合成 [`PinyinLookup`]：
/// 基础命中在前，用户命中按文本去重追加；随后通道在 tier 内按「原始权重 + 加成」重排。
pub struct LexiconPinyin<'a, L: UserLexicon + ?Sized> {
    base: &'a dyn PinyinLookup,
    user: &'a L,
}

impl<'a, L: UserLexicon + ?Sized> LexiconPinyin<'a, L> {
    pub fn new(base: &'a dyn PinyinLookup, user: &'a L) -> Self {
        Self { base, user }
    }

    pub fn base(&self) -> &'a dyn PinyinLookup {
        self.base
    }

    pub fn user(&self) -> &'a L {
        self.user
    }
}

impl<L: UserLexicon + ?Sized> PinyinLookup for LexiconPinyin<'_, L> {
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        let base = self.base.exact(key, kind, limit);
        let user = self.user.pinyin_hits(key, kind, true, limit);
        if user.is_empty() {
            return base;
        }
        merge_lookup_hits(base, user)
    }

    fn prefix(&self, prefix: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        let base = self.base.prefix(prefix, kind, limit);
        let user = self.user.pinyin_hits(prefix, kind, false, limit);
        if user.is_empty() {
            return base;
        }
        merge_lookup_hits(base, user)
    }

    /// 透传基础词典可用性（懒加载失败 → 引擎退回纯五笔；否则被默认 `true` 遮蔽）。
    fn available(&self) -> bool {
        self.base.available()
    }

    fn has_longer_continuation(&self, stripped_prefix: &str) -> Option<bool> {
        self.base.has_longer_continuation(stripped_prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pinyin_query::{PY_KIND_FULL, PY_KIND_INITIAL};

    struct MockBase;

    impl PinyinLookup for MockBase {
        fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
            let mut v = Vec::new();
            if kind == PY_KIND_FULL && key == "ni'hao" {
                v.push(PinyinHit {
                    text: "你好".into(),
                    key: key.into(),
                    kind,
                    flags: 1,
                    weight: 20_728,
                });
            }
            if kind == PY_KIND_INITIAL && key == "nh" {
                v.push(PinyinHit {
                    text: "你好".into(),
                    key: key.into(),
                    kind,
                    flags: 1,
                    weight: 20_728,
                });
                v.push(PinyinHit {
                    text: "女孩".into(),
                    key: key.into(),
                    kind,
                    flags: 1,
                    weight: 11_831,
                });
            }
            v.truncate(limit);
            v
        }

        fn prefix(&self, _prefix: &str, _kind: u16, _limit: usize) -> Vec<PinyinHit> {
            Vec::new()
        }
    }

    struct OneUser;

    impl UserLexicon for OneUser {
        fn bonus(&self, text: &str, now: u64) -> u32 {
            if text == "你好" {
                100 + now as u32
            } else {
                0
            }
        }

        fn pinyin_hits(&self, key: &str, kind: u16, exact: bool, limit: usize) -> Vec<PinyinHit> {
            let mut v = Vec::new();
            if exact && kind == PY_KIND_INITIAL && key == "nh" {
                v.push(PinyinHit {
                    text: "女孩".into(), // 与基础重复 → 去重保留基础
                    key: key.into(),
                    kind,
                    flags: 1,
                    weight: 0,
                });
                v.push(PinyinHit {
                    text: "你好".into(), // 与基础重复
                    key: key.into(),
                    kind,
                    flags: 1,
                    weight: 0,
                });
                v.push(PinyinHit {
                    text: "你哈".into(), // 用户新增（权重 0）
                    key: key.into(),
                    kind,
                    flags: 1,
                    weight: 0,
                });
            }
            v.truncate(limit);
            v
        }

        fn wubi_hits(&self, _input: &str, _now: u64, _limit: usize) -> Vec<UserWubiHit> {
            Vec::new()
        }

        fn word_state(&self, _text: &str, _wubi_code: &str) -> WordState {
            WordState::Absent
        }

        fn learn(&mut self, _req: &LearnRequest) -> Result<bool, LexiconError> {
            Ok(false)
        }

        fn add_auto_phrase(&mut self, _req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
            Ok(false)
        }
    }

    #[test]
    fn no_lexicon_is_inert() {
        let mut n = NoLexicon;
        assert_eq!(n.bonus("你好", 100), 0);
        assert!(n.pinyin_hits("nh", PY_KIND_INITIAL, true, 10).is_empty());
        assert!(n.wubi_hits("wq", 100, 10).is_empty());
        assert_eq!(n.word_state("你好", "wqvb"), WordState::Absent);
        let req = LearnRequest {
            text: "你好".into(),
            wubi_code: Some("wqvb".into()),
            pinyin_key: Some("ni'hao".into()),
            from_pinyin: true,
            now: 1,
        };
        assert_eq!(n.learn(&req), Ok(false));
        let ph = AutoPhraseRequest {
            text: "你好".into(),
            wubi_code: "wqvb".into(),
            pinyin_key: "ni'hao".into(),
            weight: 1,
            now: 1,
        };
        assert_eq!(n.add_auto_phrase(&ph), Ok(false));
    }

    #[test]
    fn lexicon_boost_reads_user_bonus() {
        let u = OneUser;
        let b = LexiconBoost::new(&u, 7);
        assert_eq!(b.bonus("你好"), 107);
        assert_eq!(b.bonus("你们"), 0);
        assert_eq!(b.now(), 7);
        assert_eq!(b.user().bonus("你好", 0), 100);
    }

    #[test]
    fn lexicon_pinyin_merges_base_and_user() {
        let base = MockBase;
        let u = OneUser;
        let l = LexiconPinyin::new(&base, &u);
        let hits = l.exact("nh", PY_KIND_INITIAL, 30);
        // 基础 2 条（你好 20728、女孩 11831）+ 用户新词 你哈（0 权重，排最后）；重复文本去重
        assert_eq!(
            hits.iter()
                .map(|h| (h.text.as_str(), h.weight))
                .collect::<Vec<_>>(),
            vec![("你好", 20_728), ("女孩", 11_831), ("你哈", 0)]
        );
        // 基础与用户均无该键 → 空
        assert!(l.exact("nh", PY_KIND_FULL, 30).is_empty());
        assert!(l.prefix("n", PY_KIND_INITIAL, 30).is_empty());
        assert_eq!(l.base().exact("ni'hao", PY_KIND_FULL, 5).len(), 1);
        assert!(std::ptr::eq(l.user(), &u) || l.user().bonus("你好", 0) == 100);
    }

    #[test]
    fn lexicon_pinyin_delegates_available_to_base() {
        struct OffBase;
        impl PinyinLookup for OffBase {
            fn exact(&self, _k: &str, _kind: u16, _l: usize) -> Vec<PinyinHit> {
                Vec::new()
            }
            fn prefix(&self, _p: &str, _kind: u16, _l: usize) -> Vec<PinyinHit> {
                Vec::new()
            }
            fn available(&self) -> bool {
                false
            }
        }
        let off = OffBase;
        let l = LexiconPinyin::new(&off, &OneUser);
        assert!(
            !l.available(),
            "基础词典不可用须透传（不得被默认 true 遮蔽）"
        );
        let on = MockBase;
        let l2 = LexiconPinyin::new(&on, &OneUser);
        assert!(l2.available());
    }

    #[test]
    fn lexicon_error_display() {
        let e = LexiconError::new("锁超时");
        assert_eq!(e.to_string(), "锁超时");
        assert_eq!(e.message, "锁超时");
    }
}
