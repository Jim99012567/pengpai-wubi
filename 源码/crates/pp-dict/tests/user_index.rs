//! T1.12 用户层派生索引缓存随机差分测试：
//! 对一组小词表执行随机 upsert/learn/delete/flush/refresh，每步将 `UserStore::pinyin_hits` /
//! `wubi_hits`（走派生索引）与「直接遍历全部 active 词条」的暴力参考实现逐项比较
//! （文本/键/kind/权重/flags/顺序/去重/limit 全部一致），验证索引构建、命中与失效正确。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pp_core::{
    user_bonus, PinyinHit, UserWubiHit, PY_FLAG_CHAR, PY_FLAG_WORD, PY_KIND_FULL, PY_KIND_INITIAL,
    PY_KIND_SINGLE,
};
use pp_dict::{
    UserEntry, UserStore, USER_FLAG_AUTO_PHRASE, USER_FLAG_MANUAL, USER_FLAG_PINYIN_ONLY,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "pp_user_index_{}_{}_{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn cmp_utf16(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.encode_utf16();
    let mut ib = b.encode_utf16();
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x != y => return x.cmp(&y),
            _ => {}
        }
    }
}

/// 旧版（v1.9）暴力实现：直接遍历全部 active 词条并派生拼音键。
fn ref_pinyin_hits(
    entries: &[UserEntry],
    key: &str,
    kind: u16,
    exact: bool,
    limit: usize,
) -> Vec<PinyinHit> {
    if limit == 0 || key.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<(&UserEntry, String)> = Vec::new();
    for e in entries {
        for (k, derived) in e.pinyin_keys() {
            if k != kind {
                continue;
            }
            let matched = if exact {
                derived == key
            } else {
                derived.starts_with(key)
            };
            if matched {
                rows.push((e, derived));
            }
        }
    }
    rows.sort_by(|(ea, ka), (eb, kb)| {
        eb.weight
            .cmp(&ea.weight)
            .then_with(|| eb.updated_at.cmp(&ea.updated_at))
            .then_with(|| cmp_utf16(&ea.text, &eb.text))
            .then_with(|| ka.cmp(kb))
    });
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (e, derived) in rows {
        if !seen.insert(e.text.clone()) {
            continue;
        }
        out.push(PinyinHit {
            text: e.text.clone(),
            key: derived,
            kind,
            flags: if e.text.chars().count() == 1 {
                PY_FLAG_CHAR
            } else {
                PY_FLAG_WORD
            },
            weight: 0,
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// 旧版（v1.9）暴力实现：直接遍历全部 active 词条。
fn ref_wubi_hits(entries: &[UserEntry], input: &str, now: u64, limit: usize) -> Vec<UserWubiHit> {
    if limit == 0
        || input.is_empty()
        || input.len() > 4
        || !input.bytes().all(|b| b.is_ascii_lowercase())
    {
        return Vec::new();
    }
    let mut out: Vec<UserWubiHit> = Vec::new();
    for e in entries {
        if e.is_pinyin_only() || e.wubi_code.is_empty() {
            continue;
        }
        let code = &e.wubi_code;
        let exact = code == input;
        if !(exact || code.starts_with(input)) {
            continue;
        }
        out.push(UserWubiHit {
            text: e.text.clone(),
            wubi_code: code.clone(),
            pinyin_key: e.pinyin_key.clone(),
            weight: e.weight,
            flags: e.flags,
            updated_at: e.updated_at,
            bonus: user_bonus(e.weight, e.updated_at, now),
            exact,
        });
    }
    out.sort_by(|a, b| {
        b.bonus
            .cmp(&a.bonus)
            .then_with(|| b.exact.cmp(&a.exact))
            .then_with(|| cmp_utf16(&a.text, &b.text))
            .then_with(|| a.wubi_code.cmp(&b.wubi_code))
    });
    let mut seen: HashSet<String> = HashSet::new();
    out.retain(|h| seen.insert(h.text.clone()));
    out.truncate(limit);
    out
}

#[test]
fn cached_index_matches_brute_force_under_random_mutations() {
    const WORDS: &[(&str, &str)] = &[
        ("你好", "ni'hao"),
        ("你还", "ni'huan"),
        ("女孩", "nv'hai"),
        ("鹏派五笔", "peng'pai'wu'bi"),
        ("中国人民", "zhong'guo'ren'min"),
        ("你", "ni"),
        ("好", "hao"),
        ("中国", "zhong'guo"),
        ("人民", "ren'min"),
        ("工蜂", "gong'feng"),
    ];
    const CODES: &[&str] = &["wqvb", "eigt", "wqv", "wq", "eig", "aaaa", "klww", ""];

    let tmp = TempDir::new("diff");
    let dir = tmp.path();
    let mut store = UserStore::open(dir, 1000).unwrap();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut now = 1000u64;

    let pinyin_queries: &[(&str, u16, bool, usize)] = &[
        ("ni'hao", PY_KIND_FULL, true, 30),
        ("ni'h", PY_KIND_FULL, false, 30),
        ("ni'h", PY_KIND_FULL, false, 1),
        ("ni", PY_KIND_FULL, false, 30),
        ("nh", PY_KIND_INITIAL, true, 30),
        ("n", PY_KIND_INITIAL, false, 30),
        ("pp", PY_KIND_INITIAL, false, 30),
        ("ppwb", PY_KIND_INITIAL, true, 30),
        ("peng'pai'wu'bi", PY_KIND_FULL, true, 30),
        ("peng'pai", PY_KIND_FULL, false, 30),
        ("zgrm", PY_KIND_INITIAL, true, 30),
        ("zhong'guo", PY_KIND_FULL, true, 30),
        ("ni", PY_KIND_SINGLE, true, 30),
        ("n", PY_KIND_SINGLE, false, 30),
        ("zz", PY_KIND_FULL, false, 30),
        ("", PY_KIND_FULL, true, 30),
        ("ni'hao", PY_KIND_FULL, true, 0),
    ];
    let wubi_queries: &[(&str, usize)] = &[
        ("wq", 100),
        ("wqvb", 100),
        ("wqv", 100),
        ("w", 100),
        ("eig", 100),
        ("eigt", 100),
        ("a", 100),
        ("z", 100),
        ("zzzz", 100),
        ("EIGT", 100),
        ("", 100),
        ("wqvb", 0),
    ];

    for step in 0..160u64 {
        now += 1 + rng.below(3);
        let op = rng.below(100);
        let wi = rng.below(WORDS.len() as u64) as usize;
        let (text, py) = WORDS[wi];
        let ci = rng.below(CODES.len() as u64) as usize;
        let code = CODES[ci];
        match op {
            0..=39 => {
                // upsert（随机 weight/flags；空码必须 PINYIN_ONLY）
                let flags = if code.is_empty() {
                    USER_FLAG_PINYIN_ONLY
                } else {
                    USER_FLAG_MANUAL
                        | if rng.below(2) == 0 {
                            USER_FLAG_AUTO_PHRASE
                        } else {
                            0
                        }
                };
                let w = 1 + rng.below(20) as u32;
                let copt = (!code.is_empty()).then_some(code);
                store
                    .upsert_word(text, copt, Some(py), w, flags, now)
                    .unwrap();
            }
            40..=64 => {
                // learn（可能新建/提升权重/墓碑复活）
                if code.is_empty() {
                    store
                        .learn_selection(text, None, Some(py), USER_FLAG_PINYIN_ONLY, now)
                        .unwrap();
                } else {
                    store
                        .learn_selection(text, Some(code), Some(py), USER_FLAG_MANUAL, now)
                        .unwrap();
                }
            }
            65..=79 => {
                // delete（写墓碑）
                let copt = (!code.is_empty()).then_some(code);
                store.delete_entry(text, copt, now).unwrap();
            }
            80..=89 => {
                // flush + 另一 store 写入 + refresh 合并
                store.flush(now).unwrap();
                let mut peer = UserStore::open(dir, now).unwrap();
                let w2 = rng.below(WORDS.len() as u64) as usize;
                let (t2, p2) = WORDS[w2];
                let c2 = CODES[rng.below(CODES.len() as u64) as usize];
                if c2.is_empty() {
                    peer.learn_selection(t2, None, Some(p2), USER_FLAG_PINYIN_ONLY, now + 1)
                        .unwrap();
                } else {
                    peer.learn_selection(t2, Some(c2), Some(p2), USER_FLAG_MANUAL, now + 1)
                        .unwrap();
                }
                peer.flush(now + 2).unwrap();
                store.refresh_if_changed().unwrap();
            }
            _ => {
                // 仅查询（触发缓存构建）
            }
        }

        // 每步比对一部分查询；每 5 步全量比对
        let entries = store.entries();
        let full_check = step % 5 == 0;
        for (i, &(key, kind, exact, limit)) in pinyin_queries.iter().enumerate() {
            if !full_check && i % 3 != (step as usize % 3) {
                continue;
            }
            let got = store.pinyin_hits(key, kind, exact, limit);
            let want = ref_pinyin_hits(&entries, key, kind, exact, limit);
            assert_eq!(
                got, want,
                "step={step} pinyin key={key:?} kind={kind} exact={exact} limit={limit}"
            );
        }
        for (i, &(input, limit)) in wubi_queries.iter().enumerate() {
            if !full_check && i % 4 != (step as usize % 4) {
                continue;
            }
            let got = store.wubi_hits(input, now, limit);
            let want = ref_wubi_hits(&entries, input, now, limit);
            assert_eq!(
                got, want,
                "step={step} wubi input={input:?} limit={limit} now={now}"
            );
        }
    }

    // 结束时确认覆盖到了 active/墓碑/仅拼音混合状态
    let entries = store.entries();
    assert!(entries.iter().any(|e| e.is_pinyin_only()));
    assert!(entries.iter().any(|e| !e.is_pinyin_only()));
    assert!(store.tombstone_count() > 0);
}
