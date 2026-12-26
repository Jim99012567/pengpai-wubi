//! 用户学习加权与最近使用加成（T1.9，开发文档 §5.5）。
//!
//! 公式（常量全部固定在本模块，测试锁定行为；调整即视为规则变更）：
//!
//! ```text
//! score = base_weight + user_weight * USER_WEIGHT_FACTOR + recency_bonus
//! ```
//!
//! - `user_weight`：用户词条权重，每次选中候选 +1，封顶 [`USER_WEIGHT_CAP`]（65535）；
//! - `recency_bonus`：按距上次使用（`updated_at`）的时长分档——≤1 小时 [`RECENCY_BONUS_RECENT`]、
//!   ≤1 天 [`RECENCY_BONUS_DAY`]、≤7 天 [`RECENCY_BONUS_WEEK`]、更早 0；`updated_at > now` 视为刚使用；
//! - 加分只改变**同层级/同 tier 内**的排序（五笔 `jian/exact/prefix` 层先于分数；拼音
//!   `精确 → 简拼 → 前缀` tier 先于分数），不会让低层/低 tier 候选越级；
//! - 用户新建词（基础词库无此词）`base_weight = 0`，有效分数即 `user_weight * 8 + recency_bonus`。

/// 用户权重倍率（`user_weight * USER_WEIGHT_FACTOR`）。
pub const USER_WEIGHT_FACTOR: u32 = 8;
/// 用户权重上限（`weight += 1` 封顶值）。
pub const USER_WEIGHT_CAP: u32 = 65_535;

/// 最近使用加成分档窗口：≤1 小时。
pub const RECENCY_WINDOW_RECENT_SECS: u64 = 3_600;
/// ≤1 小时加成分。
pub const RECENCY_BONUS_RECENT: u32 = 16;
/// ≤1 天窗口。
pub const RECENCY_WINDOW_DAY_SECS: u64 = 86_400;
/// ≤1 天加成分。
pub const RECENCY_BONUS_DAY: u32 = 4;
/// ≤7 天窗口。
pub const RECENCY_WINDOW_WEEK_SECS: u64 = 604_800;
/// ≤7 天加成分。
pub const RECENCY_BONUS_WEEK: u32 = 1;

/// 最近使用加成（`updated_at`/`now` 为同一时钟的 Unix 秒；`updated_at > now` 视为刚使用）。
pub fn recency_bonus(updated_at: u64, now: u64) -> u32 {
    let age = now.saturating_sub(updated_at);
    if age <= RECENCY_WINDOW_RECENT_SECS {
        RECENCY_BONUS_RECENT
    } else if age <= RECENCY_WINDOW_DAY_SECS {
        RECENCY_BONUS_DAY
    } else if age <= RECENCY_WINDOW_WEEK_SECS {
        RECENCY_BONUS_WEEK
    } else {
        0
    }
}

/// 用户条目的总加成分：`min(weight, USER_WEIGHT_CAP) * USER_WEIGHT_FACTOR + recency_bonus`。
pub fn user_bonus(weight: u32, updated_at: u64, now: u64) -> u32 {
    weight
        .min(USER_WEIGHT_CAP)
        .saturating_mul(USER_WEIGHT_FACTOR)
        .saturating_add(recency_bonus(updated_at, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_locked() {
        assert_eq!(USER_WEIGHT_FACTOR, 8);
        assert_eq!(USER_WEIGHT_CAP, 65_535);
        assert_eq!(RECENCY_WINDOW_RECENT_SECS, 3_600);
        assert_eq!(RECENCY_BONUS_RECENT, 16);
        assert_eq!(RECENCY_WINDOW_DAY_SECS, 86_400);
        assert_eq!(RECENCY_BONUS_DAY, 4);
        assert_eq!(RECENCY_WINDOW_WEEK_SECS, 604_800);
        assert_eq!(RECENCY_BONUS_WEEK, 1);
    }

    #[test]
    fn recency_tiers_and_boundaries() {
        let now = 1_800_000_000u64;
        // 刚使用 / 未来时间戳 → 最高档
        assert_eq!(recency_bonus(now, now), 16);
        assert_eq!(recency_bonus(now + 999, now), 16);
        // 窗口为闭区间
        assert_eq!(recency_bonus(now - 3_600, now), 16);
        assert_eq!(recency_bonus(now - 3_601, now), 4);
        assert_eq!(recency_bonus(now - 86_400, now), 4);
        assert_eq!(recency_bonus(now - 86_401, now), 1);
        assert_eq!(recency_bonus(now - 604_800, now), 1);
        assert_eq!(recency_bonus(now - 604_801, now), 0);
        assert_eq!(recency_bonus(0, now), 0);
        // now < updated_at 的饱和（不 panic、不下溢）
        assert_eq!(recency_bonus(0, 0), 16);
        assert_eq!(recency_bonus(u64::MAX, 0), 16);
    }

    #[test]
    fn user_bonus_formula_and_cap() {
        let now = 1_800_000_000u64;
        assert_eq!(user_bonus(1, now, now), 8 + 16);
        assert_eq!(user_bonus(10, now - 3_600, now), 80 + 16);
        assert_eq!(user_bonus(10, now - 3_601, now), 80 + 4);
        assert_eq!(user_bonus(10, now - 86_401, now), 80 + 1);
        assert_eq!(user_bonus(10, now - 604_801, now), 80);
        assert_eq!(user_bonus(0, now, now), 16);
        // 封顶：65535 * 8 = 524280；超过封顶按封顶算
        assert_eq!(user_bonus(65_535, now, now), 65_535 * 8 + 16);
        assert_eq!(user_bonus(65_536, now, now), 65_535 * 8 + 16);
        assert_eq!(user_bonus(u32::MAX, now, now), 65_535 * 8 + 16);
        // 权重与最近分档相互独立可区分：旧词重量 2（16）低于刚用过的重量 1（24），重量 4（32）反超
        assert!(user_bonus(2, now - 604_801, now) < user_bonus(1, now, now));
        assert!(user_bonus(4, now - 604_801, now) > user_bonus(1, now, now));
    }
}
