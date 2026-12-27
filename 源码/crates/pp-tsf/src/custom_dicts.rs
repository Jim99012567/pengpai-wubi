//! 自定义 .ppwb 词库运行时（dict.custom）：按设置列表顺序加载启用的词库包，提供额外五笔命中。
//!
//! - 仅支持本产品 ppwb v1（PpwbDict::open 做完整结构/CRC 校验，mmap 只读）；
//! - dict.custom 条目以 \`!\` 前缀为停用；绝对路径直接使用，相对名优先在 <data>/dict/ 下解析；
//! - 单个词库缺失/损坏只跳过该词库并 trace，不影响内置词库与用户词库；
//! - 命中转为 UserWubiHit 交给现有用户层合并路径（Source::User，flags=MANUAL）：
//!   与用户词库共享纯五笔/混输五笔通道、同文本去重与学习，不进入拼音通道；
//!   bonus = (词典优先级顺序 * 65536 + min(weight, 65535))，保证列表靠前的词库优先于靠后的词库。
//! - 不写入磁盘、不修改用户词库；cfg 变更由 text_service::apply_config_to_engine 触发重载。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use pp_core::UserWubiHit;
use pp_dict::{prefix_slot_range, slot_code, PpwbDict, USER_FLAG_MANUAL};

use crate::trace;

pub(crate) struct CustomDicts {
    specs: Vec<String>,
    dicts: Vec<PpwbDict>,
}

impl CustomDicts {
    pub(crate) fn empty() -> Self {
        Self {
            specs: Vec::new(),
            dicts: Vec::new(),
        }
    }

    pub(crate) fn specs(&self) -> &[String] {
        &self.specs
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.dicts.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.dicts.len()
    }

    /// 按配置列表加载；返回新集合（包括 specs 快照）。失败词库跳过并在 test-overrides trace 中记录。
    pub(crate) fn load(specs: &[String], data_dir: Option<&Path>, exe_dir: Option<&Path>) -> Self {
        let specs: Vec<String> = specs
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut dicts = Vec::new();
        let mut resolved: Vec<PathBuf> = Vec::new();
        let mut skipped = 0usize;
        for raw in &specs {
            if raw.starts_with('!') {
                continue;
            }
            let p = PathBuf::from(raw);
            let mut candidates = Vec::new();
            if p.is_absolute() {
                candidates.push(p);
            } else {
                if let Some(d) = data_dir {
                    candidates.push(d.join("dict").join(&p));
                }
                if let Some(d) = exe_dir {
                    candidates.push(d.join("dict").join(&p));
                }
            }
            let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
                skipped += 1;
                trace::trace!("custom dict skip svc=? missing={:?}", raw);
                continue;
            };
            if resolved.iter().any(|x| x == &path) {
                continue;
            }
            match PpwbDict::open(&path) {
                Ok(dict) => {
                    resolved.push(path);
                    dicts.push(dict);
                }
                Err(_) => {
                    skipped += 1;
                    trace::trace!("custom dict skip invalid={:?}", raw);
                }
            }
        }
        trace::trace!(
            "custom dicts loaded enabled={} skipped={} specs={}",
            dicts.len(),
            skipped,
            specs.len()
        );
        Self { specs, dicts }
    }

    /// 当前输入码的额外五笔命中。只接受 1-4 位小写 a-z；不含 Z 通配展开。
    pub(crate) fn hits(&self, input: &str, limit: usize) -> Vec<UserWubiHit> {
        if self.dicts.is_empty()
            || limit == 0
            || input.is_empty()
            || input.len() > 4
            || !input.bytes().all(|b| b.is_ascii_lowercase())
            || input.as_bytes().contains(&b'z')
        {
            return Vec::new();
        }
        let priority_base = self.dicts.len() as u32;
        let mut out = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (idx, dict) in self.dicts.iter().enumerate() {
            let priority = priority_base.saturating_sub(idx as u32);
            let mut taken = 0usize;
            if let Some(range) = dict.exact_range(input) {
                for ei in range {
                    if taken >= limit {
                        break;
                    }
                    let Some(entry) = dict.entry(ei) else {
                        continue;
                    };
                    let Some(text) = dict.entry_text(ei) else {
                        continue;
                    };
                    if !seen.insert(text.clone()) {
                        continue;
                    }
                    out.push(make_hit(text, input, entry.weight, priority, true));
                    taken += 1;
                }
            }
            if input.len() < 4 {
                if let Some(indices) = dict.topk_entries(input) {
                    for ei in indices {
                        if taken >= limit {
                            break;
                        }
                        let Some(entry) = dict.entry(ei) else {
                            continue;
                        };
                        let Some(code) = entry_code(dict, input, ei) else {
                            continue;
                        };
                        if code == input {
                            continue;
                        }
                        let Some(text) = dict.entry_text(ei) else {
                            continue;
                        };
                        if !seen.insert(text.clone()) {
                            continue;
                        }
                        out.push(make_hit(text, &code, entry.weight, priority, false));
                        taken += 1;
                    }
                }
            }
        }
        out
    }
}

fn make_hit(text: String, code: &str, weight: u32, priority: u32, exact: bool) -> UserWubiHit {
    let capped = weight.min(65_535);
    let bonus = priority.saturating_mul(65_536).saturating_add(capped);
    UserWubiHit {
        text,
        wubi_code: code.to_string(),
        pinyin_key: String::new(),
        weight: capped,
        flags: USER_FLAG_MANUAL,
        updated_at: 0,
        bonus,
        exact,
    }
}

/// 由 PrefixTopK 的 entry 下标反查它所属的码槽（在 input 覆盖的槽位范围内二分 starts）。
fn entry_code(dict: &PpwbDict, input: &str, idx: u32) -> Option<String> {
    let slots = prefix_slot_range(input)?;
    let view = dict.view();
    let mut lo = slots.start;
    let mut hi = slots.end;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let start = view.starts_value(mid)?;
        if start <= idx {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let slot = lo.checked_sub(1)?;
    if slot < slots.start || idx >= view.starts_value(slot + 1)? {
        return None;
    }
    slot_code(slot)
}
