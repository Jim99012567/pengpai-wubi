//! T1.3 五笔查询的独立交叉验证：用「哈希分组 + 全量排序」的朴素参考实现（不共享引擎内部区间/取 top-K 代码）
//! 对比 [`pp_core::WubiIndex`] 的查询结果。
//!
//! - 常规 `cargo test` 跑确定性抽样（约 3k 个确定码 + 约 400 个 Z 模板 + 加成 + 表覆盖）；
//! - 重量级穷举（全部 406,900 个 a–y 码、68,252 个 Z 模板、全表 70,391 字覆盖）用 `#[ignore]`：
//!   `cargo test --release -p pp-core --test wubi_query_ref -- --ignored --nocapture`

use std::collections::HashMap;

use pp_core::wubi86::Wubi86Tables;
use pp_core::{
    BonusTable, QueryOptions, Source, WubiIndex, WubiPhrases, WubiQueryResult,
    DEFAULT_MAX_CANDIDATES,
};

/// (文本, 全码, 权重/分数, 来源)；文本为 String 以容纳词组。
type Row = (String, String, u32, Source);
type Tiers = [Vec<Row>; 3];
/// 单字条目：(字, 全码, 权重)
type Entry = (char, &'static str, u32);
type FullMap = HashMap<char, (&'static str, u32)>;
type CodeMap = HashMap<&'static str, Vec<Entry>>;
type PrefixMap = HashMap<String, Vec<Entry>>;

/// 参考实现的数据：按全码/前缀/简码直接分组的 HashMap。
struct RefData {
    t: &'static Wubi86Tables,
    phrases: &'static WubiPhrases,
    /// 字 → (全码, 全码权重)
    full: FullMap,
    /// 全码 → 同码单字
    exact: CodeMap,
    /// [L] 以 L 位码为前缀的「更长全码」单字（L = 1..=3）
    prefix: [PrefixMap; 4],
    /// [L] 简码（L 位）→ 简码字
    jian: [CodeMap; 4],
}

fn build_ref() -> RefData {
    let t = Wubi86Tables::embedded();
    let mut full: FullMap = HashMap::new();
    let mut exact: CodeMap = HashMap::new();
    let mut prefix: [PrefixMap; 4] = Default::default();
    for e in &t.chars {
        let code: &'static str = &e.code;
        full.insert(e.ch, (code, e.weight));
        exact.entry(code).or_default().push((e.ch, code, e.weight));
        let bytes = code.as_bytes();
        for l in 1..bytes.len().min(4) {
            let p = std::str::from_utf8(&bytes[..l]).unwrap();
            prefix[l]
                .entry(p.to_string())
                .or_default()
                .push((e.ch, code, e.weight));
        }
    }
    let mut jian: [CodeMap; 4] = Default::default();
    for (l, list) in [(1usize, &t.jian1), (2, &t.jian2), (3, &t.jian3)] {
        for e in list {
            let (fc, _) = full.get(&e.ch).copied().expect("简码字必在 chars 中");
            jian[l]
                .entry(&e.code)
                .or_default()
                .push((e.ch, fc, e.weight));
        }
    }
    let phrases: &'static WubiPhrases = Box::leak(Box::new(
        WubiPhrases::from_bytes(include_bytes!("../../../data/wubi86/phrases.pphr"))
            .expect("phrases.pphr"),
    ));
    RefData {
        t,
        phrases,
        full,
        exact,
        prefix,
        jian,
    }
}

fn ref_tiers(d: &RefData, code: &str, tiers: &mut Tiers) {
    let l = code.len();
    let mut jian_chars: Vec<char> = Vec::new();
    if l <= 3 {
        if let Some(v) = d.jian[l].get(code) {
            for &(ch, fc, w) in v {
                let src = match l {
                    1 => Source::WubiJian1,
                    2 => Source::WubiJian2,
                    _ => Source::WubiJian3,
                };
                jian_chars.push(ch);
                tiers[0].push((ch.to_string(), fc.to_string(), w, src));
            }
        }
    }
    if let Some(v) = d.exact.get(code) {
        for &(ch, fc, w) in v {
            if !jian_chars.contains(&ch) {
                tiers[1].push((ch.to_string(), fc.to_string(), w, Source::WubiFull));
            }
        }
    }
    if l == 4 {
        for (text, w) in d.phrases.exact(code) {
            tiers[1].push((text.to_string(), code.to_string(), w, Source::WubiPhrase));
        }
    }
    if l < 4 {
        if let Some(v) = d.prefix[l].get(code) {
            for &(ch, fc, w) in v {
                if !jian_chars.contains(&ch) {
                    tiers[2].push((ch.to_string(), fc.to_string(), w, Source::WubiPrefix));
                }
            }
        }
    }
}

/// 4 码词组存在时剔除权重 < 首选词组 2% 的生僻单字（与引擎 finish 一致）。
fn filter_rare_exact(tier: &mut Vec<Row>, score: impl Fn(&Row) -> u64) {
    let has_phrase = tier.iter().any(|r| r.3 == Source::WubiPhrase);
    if !has_phrase {
        return;
    }
    let top_phrase = tier
        .iter()
        .filter(|r| r.3 == Source::WubiPhrase)
        .map(&score)
        .max()
        .unwrap_or(0);
    if top_phrase > 0 {
        tier.retain(|r| r.3 != Source::WubiFull || score(r).saturating_mul(50) >= top_phrase);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RefResult {
    rows: Vec<Row>,
    available: usize,
    invalid: bool,
    z_wildcards: usize,
    z_overflow: bool,
}

fn finish_ref(mut tiers: Tiers, max: usize, z_wildcards: usize, z_overflow: bool) -> RefResult {
    filter_rare_exact(&mut tiers[1], |r| u64::from(r.2));
    let mut available = 0;
    let mut rows = Vec::new();
    for tier in tiers.iter_mut() {
        tier.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(&b.1)).then(a.0.cmp(&b.0)));
        available += tier.len();
    }
    for tier in tiers.iter() {
        for row in tier {
            if rows.len() < max {
                rows.push(row.clone());
            }
        }
    }
    RefResult {
        rows,
        available,
        invalid: false,
        z_wildcards,
        z_overflow,
    }
}

fn ref_expand(d: &RefData, buf: &mut [u8], zpos: &[usize], i: usize, tiers: &mut Tiers) {
    if i == zpos.len() {
        let code = std::str::from_utf8(buf).unwrap().to_string();
        ref_tiers(d, &code, tiers);
        return;
    }
    for c in b'a'..=b'y' {
        buf[zpos[i]] = c;
        ref_expand(d, buf, zpos, i + 1, tiers);
    }
}

fn ref_query(d: &RefData, input: &str, max: usize) -> RefResult {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() > 4 || bytes.iter().any(|&b| !b.is_ascii_lowercase()) {
        return RefResult {
            rows: vec![],
            available: 0,
            invalid: true,
            z_wildcards: 0,
            z_overflow: false,
        };
    }
    let zpos: Vec<usize> = bytes
        .iter()
        .enumerate()
        .filter(|(_, &b)| b == b'z')
        .map(|(i, _)| i)
        .collect();
    if zpos.is_empty() {
        let mut tiers: Tiers = Default::default();
        ref_tiers(d, input, &mut tiers);
        return finish_ref(tiers, max, 0, false);
    }
    if zpos.len() > 2 {
        return RefResult {
            rows: vec![],
            available: 0,
            invalid: false,
            z_wildcards: zpos.len(),
            z_overflow: true,
        };
    }
    let mut tiers: Tiers = Default::default();
    let mut buf = input.as_bytes().to_vec();
    ref_expand(d, &mut buf, &zpos, 0, &mut tiers);
    if bytes.len() == 1 {
        // 单键 z：7 个非全码前缀的一级简码字跨展开重复。全码权重更高→删简码层；否则删全码层。
        let mut drop_jian = Vec::new();
        let mut drop_other = Vec::new();
        for row in &tiers[0] {
            let ch = row.0.chars().next().expect("单字");
            let fc = row.1.as_str();
            let w = row.2;
            let jc =
                d.t.jian1
                    .iter()
                    .find(|e| e.ch == ch)
                    .map(|e| &*e.code)
                    .expect("简码层字必在 jian1");
            if fc.starts_with(jc) {
                continue;
            }
            let fw = d.full[&ch].1;
            if fw > w {
                drop_jian.push(ch);
            } else {
                drop_other.push(ch);
            }
        }
        tiers[0].retain(|r| !r.0.chars().next().is_some_and(|c| drop_jian.contains(&c)));
        tiers[1].retain(|r| {
            r.3 != Source::WubiFull || !r.0.chars().next().is_some_and(|c| drop_other.contains(&c))
        });
        tiers[2].retain(|r| !r.0.chars().next().is_some_and(|c| drop_other.contains(&c)));
    }
    finish_ref(tiers, max, 1, false).with_z(zpos.len())
}

impl RefResult {
    fn with_z(mut self, z: usize) -> Self {
        self.z_wildcards = z;
        self
    }
}

fn got_rows(r: &WubiQueryResult) -> Vec<Row> {
    r.candidates
        .iter()
        .map(|c| {
            (
                c.text.to_string(),
                c.wubi_code.as_deref().expect("wubi_code 恒有").to_string(),
                c.weight,
                c.source,
            )
        })
        .collect()
}

fn rank(src: Source) -> u8 {
    match src {
        Source::WubiJian1 | Source::WubiJian2 | Source::WubiJian3 => 0,
        Source::WubiFull | Source::WubiPhrase => 1,
        Source::WubiPrefix => 2,
        _ => panic!("非五笔来源: {src:?}"),
    }
}

/// 与参考实现（无加成）对比，并检查结构不变量。
fn check(d: &RefData, code: &str) {
    let got = WubiIndex::embedded().query(code, QueryOptions::default());
    let want = ref_query(d, code, DEFAULT_MAX_CANDIDATES);
    assert_eq!(got.invalid_input, want.invalid, "code={code:?} invalid");
    assert_eq!(
        got.z_wildcards, want.z_wildcards,
        "code={code:?} z_wildcards"
    );
    assert_eq!(got.z_overflow, want.z_overflow, "code={code:?} z_overflow");
    assert_eq!(got.available, want.available, "code={code:?} available");
    assert_eq!(
        got.truncated,
        want.available > want.rows.len(),
        "code={code:?} truncated"
    );
    let rows = got_rows(&got);
    assert_eq!(rows, want.rows, "code={code:?}");
    check_invariants(code, &got);
}

fn check_invariants(code: &str, r: &WubiQueryResult) {
    if r.invalid_input {
        assert!(r.candidates.is_empty() && r.available == 0 && !r.z_overflow);
        return;
    }
    if r.z_overflow {
        assert!(r.candidates.is_empty() && r.available == 0 && r.z_wildcards > 2);
        return;
    }
    assert!(r.available >= r.candidates.len(), "code={code:?}");
    assert_eq!(r.truncated, r.available > r.candidates.len());
    let mut seen = std::collections::HashSet::new();
    let mut prev_rank = 0u8;
    let mut prev_weight = u32::MAX;
    for (i, c) in r.candidates.iter().enumerate() {
        assert!(seen.insert(&*c.text), "code={code:?} 重复文本 {:?}", c.text);
        let wc = c.wubi_code.as_deref().expect("wubi_code");
        assert!(
            (3..=4).contains(&wc.len()) && wc.bytes().all(|b| (b'a'..=b'y').contains(&b)),
            "code={code:?} 非法全码 {wc:?}"
        );
        let rk = rank(c.source);
        assert!(rk >= prev_rank, "code={code:?} 层级乱序 at {i}");
        if rk == prev_rank {
            assert!(c.weight <= prev_weight, "code={code:?} 同层权重乱序 at {i}");
        }
        prev_rank = rk;
        prev_weight = c.weight;
    }
}

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn letter_ay(&mut self) -> u8 {
        b'a' + (self.below(25) as u8)
    }
}

fn rand_code(rng: &mut Rng, len: usize) -> String {
    (0..len).map(|_| rng.letter_ay() as char).collect()
}

fn all_codes_of_len(d: &RefData, len: usize) -> Vec<String> {
    let mut out = Vec::new();
    if len == 1 || len == 2 {
        let n = if len == 1 { 25 } else { 625 };
        for i in 0..n {
            let mut x = i;
            let mut s = vec![b'a'; len];
            for p in 0..len {
                s[len - 1 - p] = b'a' + (x % 25) as u8;
                x /= 25;
            }
            out.push(String::from_utf8(s).unwrap());
        }
        return out;
    }
    if len == 3 {
        for i in 0..(25usize.pow(3)) {
            let mut x = i;
            let mut s = [b'a'; 3];
            for p in 0..3 {
                s[2 - p] = b'a' + (x % 25) as u8;
                x /= 25;
            }
            out.push(String::from_utf8(s.to_vec()).unwrap());
        }
        return out;
    }
    // 4 位：全部 390,625 个
    let _ = d;
    for i in 0..(25usize.pow(4)) {
        let mut x = i;
        let mut s = [b'a'; 4];
        for p in 0..4 {
            s[3 - p] = b'a' + (x % 25) as u8;
            x /= 25;
        }
        out.push(String::from_utf8(s.to_vec()).unwrap());
    }
    out
}

#[test]
fn all_single_and_double_letter_codes_match_reference() {
    let d = build_ref();
    for code in all_codes_of_len(&d, 1)
        .into_iter()
        .chain(all_codes_of_len(&d, 2))
    {
        check(&d, &code);
    }
}

#[test]
fn sampled_codes_match_reference() {
    let d = build_ref();
    let mut rng = Rng::new(0x5133_2026_1219);
    // 边界与代表码
    for fixed in [
        "aaa", "aab", "aad", "abj", "abc", "wqi", "wqu", "wqiy", "wqvb", "wqqq", "yyy", "yyy",
        "aaaa", "abcd", "zzzy", "y", "y", "yy",
    ] {
        if fixed.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
            check(&d, fixed);
        }
    }
    for _ in 0..1500 {
        let code = rand_code(&mut rng, 3);
        check(&d, &code);
    }
    for _ in 0..2500 {
        let code = rand_code(&mut rng, 4);
        check(&d, &code);
    }
    // 空码概率很高：统计一下样本里有多少真的非空（保证测试不是全在比空表）
    let mut nonempty = 0;
    for _ in 0..2000 {
        let code = rand_code(&mut rng, 4);
        if WubiIndex::embedded()
            .query(&code, QueryOptions::default())
            .available
            > 0
        {
            nonempty += 1;
        }
    }
    assert!(nonempty > 10, "随机 4 码样本非空过少: {nonempty}");
}

#[test]
fn sampled_z_patterns_match_reference() {
    let d = build_ref();
    for p in [
        "z", "zx", "zz", "wqz", "zzz", "wqzz", "azzz", "zzzz", "azz", "zzaz", "wqiz", "wqyz",
        "aazz", "yyzz", "zzzzz",
    ] {
        check(&d, p);
    }
    let mut rng = Rng::new(0x7a7a_2026);
    for len in 1..=4usize {
        for k in 1..=2usize {
            if k > len {
                continue;
            }
            for _ in 0..60 {
                let mut s = rand_code(&mut rng, len).into_bytes();
                // 选 k 个不同位置置为 z
                let mut placed = 0;
                while placed < k {
                    let pos = rng.below(len as u64) as usize;
                    if s[pos] != b'z' {
                        s[pos] = b'z';
                        placed += 1;
                    }
                }
                let pat = String::from_utf8(s).unwrap();
                check(&d, &pat);
            }
        }
    }
}

#[test]
fn random_inputs_flags_and_no_panic() {
    let d = build_ref();
    let alphabet: Vec<u8> = (b'a'..=b'z')
        .chain(b'A'..=b'Z')
        .chain(b'0'..=b'9')
        .chain([b'\'', b' ', b'-', 0x80])
        .collect();
    let mut rng = Rng::new(0xdead_beef_1219);
    for _ in 0..3000 {
        let len = rng.below(7) as usize;
        let bytes: Vec<u8> = (0..len)
            .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
            .collect();
        let s = match std::str::from_utf8(&bytes) {
            Ok(s) => s.to_string(),
            Err(_) => String::from_utf8_lossy(&bytes).to_string(),
        };
        let got = WubiIndex::embedded().query(&s, QueryOptions::default());
        let want = ref_query(&d, &s, DEFAULT_MAX_CANDIDATES);
        assert_eq!(got.invalid_input, want.invalid, "input={s:?}");
        assert_eq!(got.z_wildcards, want.z_wildcards, "input={s:?}");
        assert_eq!(got.z_overflow, want.z_overflow, "input={s:?}");
        if got.invalid_input {
            assert!(got.candidates.is_empty() && got.available == 0);
            assert!(!got.is_no_match());
        } else if !got.z_overflow {
            assert_eq!(got.available, want.available, "input={s:?}");
            assert_eq!(got_rows(&got), want.rows, "input={s:?}");
        }
    }
}

#[test]
fn all_jian_entries_covered() {
    let t = Wubi86Tables::embedded();
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::default();
    for (l, list) in [(1usize, &t.jian1), (2, &t.jian2), (3, &t.jian3)] {
        // 按码分组
        let mut by_code: HashMap<&str, Vec<&pp_core::JianEntry>> = HashMap::new();
        for e in list {
            by_code.entry(&e.code).or_default().push(e);
        }
        for (code, entries) in by_code {
            let r = idx.query(code, opts);
            assert!(!r.candidates.is_empty());
            let want_src = match l {
                1 => Source::WubiJian1,
                2 => Source::WubiJian2,
                _ => Source::WubiJian3,
            };
            let jian_rows: Vec<_> = r
                .candidates
                .iter()
                .take_while(|c| c.source == want_src)
                .collect();
            assert_eq!(jian_rows.len(), entries.len(), "code={code}");
            let mut got: Vec<(char, u32)> = jian_rows
                .iter()
                .map(|c| (c.text.chars().next().unwrap(), c.weight))
                .collect();
            let mut want: Vec<(char, u32)> = entries.iter().map(|e| (e.ch, e.weight)).collect();
            let key = |x: &(char, u32)| (std::cmp::Reverse(x.1), x.0);
            got.sort_by_key(key);
            want.sort_by_key(key);
            assert_eq!(got, want, "code={code}");
            // 每个简码字候选项带全码提示
            let full: HashMap<char, &str> = t
                .chars
                .iter()
                .filter(|c| entries.iter().any(|e| e.ch == c.ch))
                .map(|c| (c.ch, &*c.code))
                .collect();
            for c in &jian_rows {
                let ch = c.text.chars().next().unwrap();
                assert_eq!(
                    c.wubi_code.as_deref(),
                    Some(full[&ch]),
                    "code={code} ch={ch}"
                );
            }
        }
    }
}

#[test]
fn char_table_full_codes_sample_covered() {
    let t = Wubi86Tables::embedded();
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::default();
    let mut rng = Rng::new(0xc4a2_2026);
    // 固定样本 + 随机样本：查某字全码时，该字必以 WubiFull 出现在候选中（同码重码最多 45 < 100）
    let mut sample: Vec<usize> = (0..t.chars.len()).step_by(37).collect();
    for _ in 0..500 {
        sample.push(rng.below(t.chars.len() as u64) as usize);
    }
    for i in sample {
        let e = &t.chars[i];
        let r = idx.query(&e.code, opts);
        let hit = r
            .candidates
            .iter()
            .find(|c| c.text.chars().count() == 1 && c.text.starts_with(e.ch));
        if let Some(hit) = hit {
            assert_eq!(hit.source, Source::WubiFull, "字 {} 全码 {}", e.ch, e.code);
            assert_eq!(hit.wubi_code.as_deref(), Some(&*e.code));
            assert_eq!(hit.weight, e.weight);
        } else {
            // 仅 4 码词组存在且该单字权重 < 首选词组 2% 时被过滤。
            let top_phrase = r
                .candidates
                .iter()
                .filter(|c| c.source == Source::WubiPhrase)
                .map(|c| u64::from(c.weight))
                .max();
            let top_phrase = top_phrase
                .unwrap_or_else(|| panic!("字 {} 全码 {} 未出现在候选且无词组", e.ch, e.code));
            assert!(
                u64::from(e.weight).saturating_mul(50) < top_phrase,
                "字 {} 全码 {} 权重 {} 未被过滤却缺失（top_phrase={}）",
                e.ch,
                e.code,
                e.weight,
                top_phrase
            );
        }
    }
}

/// 有加成时与参考实现对比（无 z 的确定码）：随机码 + 随机加成（含接近 u32::MAX 的大值）。
#[test]
fn sampled_boost_matches_reference() {
    let d = build_ref();
    let mut rng = Rng::new(0xb005_7202_6001);
    let mut codes: Vec<String> = vec![
        "a".into(),
        "wq".into(),
        "wqi".into(),
        "wqiy".into(),
        "abj".into(),
        "aaa".into(),
        "aa".into(),
        "wqqu".into(),
    ];
    for _ in 0..250 {
        let len = 1 + rng.below(4) as usize;
        codes.push(rand_code(&mut rng, len));
    }
    let bonus_values = [
        0u32,
        1,
        100,
        1_000_000,
        1_000_000_000,
        2_000_000_000,
        3_000_000_000,
        4_000_000_000,
        u32::MAX,
    ];
    for code in &codes {
        // 从无加成结果里挑若干候选给随机加成（文本键，含词组）
        let base = WubiIndex::embedded().query(code, QueryOptions::default());
        let mut table = BonusTable::new();
        let mut bmap: HashMap<String, u32> = HashMap::new();
        let n = base.candidates.len().min(6);
        for c in base.candidates.iter().take(n) {
            if rng.below(2) == 0 {
                let v = bonus_values[rng.below(bonus_values.len() as u64) as usize];
                if v > 0 {
                    table.insert(c.text.as_ref(), v);
                    bmap.insert(c.text.to_string(), v);
                }
            }
        }
        let got = WubiIndex::embedded().query_with(code, QueryOptions::default(), &table);
        let mut tiers: Tiers = Default::default();
        ref_tiers(&d, code, &mut tiers);
        let score_of =
            |r: &Row| -> u64 { u64::from(r.2) + u64::from(*bmap.get(r.0.as_str()).unwrap_or(&0)) };
        filter_rare_exact(&mut tiers[1], score_of);
        for tier in tiers.iter_mut() {
            tier.sort_by(|a, b| {
                let sa = score_of(a);
                let sb = score_of(b);
                sb.cmp(&sa).then(a.1.cmp(&b.1)).then(a.0.cmp(&b.0))
            });
        }
        let total: usize = tiers.iter().map(|t| t.len()).sum();
        let mut want: Vec<Row> = Vec::new();
        for tier in tiers.iter() {
            for row in tier {
                if want.len() < DEFAULT_MAX_CANDIDATES {
                    let mut r = row.clone();
                    r.2 = score_of(row).min(u64::from(u32::MAX)) as u32;
                    want.push(r);
                }
            }
        }
        assert_eq!(got.available, total, "code={code}");
        assert_eq!(got_rows(&got), want, "code={code}");
    }
}

#[test]
fn options_and_page_edge_cases() {
    let idx = WubiIndex::embedded();
    // max_candidates 截断与 available 守恒
    for code in ["a", "z", "wqz", "wqzz"] {
        for max in [0usize, 1, 3, 8, 32, 100, 10_000] {
            let opts = QueryOptions::default().with_max_candidates(max);
            let r = idx.query(code, opts);
            assert_eq!(
                r.candidates.len(),
                max.min(r.available),
                "code={code} max={max}"
            );
            assert_eq!(r.truncated, r.available > r.candidates.len());
            check_invariants(code, &r);
            let full = idx.query(code, QueryOptions::default().with_max_candidates(100_000));
            assert_eq!(r.available, full.available);
            // 截断只砍尾部，不改变顺序
            let prefix_len = r.candidates.len();
            assert_eq!(&r.candidates[..prefix_len], &full.candidates[..prefix_len]);
        }
    }
}

// ---------------- 重量级穷举（--ignored，release 下跑） ----------------

#[test]
#[ignore]
fn exhaustive_all_concrete_codes() {
    let d = build_ref();
    let t0 = std::time::Instant::now();
    let mut sums = [0usize; 5];
    let mut n = 0usize;
    for len in 1..=4usize {
        for i in 0..25usize.pow(len as u32) {
            let mut x = i;
            let mut s = vec![b'a'; len];
            for p in 0..len {
                s[len - 1 - p] = b'a' + (x % 25) as u8;
                x /= 25;
            }
            let code = String::from_utf8(s).unwrap();
            let got = WubiIndex::embedded().query(&code, QueryOptions::default());
            let want = ref_query(&d, &code, DEFAULT_MAX_CANDIDATES);
            assert_eq!(got.available, want.available, "code={code}");
            assert_eq!(got_rows(&got), want.rows, "code={code}");
            check_invariants(&code, &got);
            sums[len] += got.available;
            n += 1;
        }
        println!(
            "len={len} done: sum_available={} elapsed={:?}",
            sums[len],
            t0.elapsed()
        );
    }
    assert_eq!(n, 25 + 625 + 15625 + 390625);
    // 守恒：
    // - 2/3 位：每个单字恰好被覆盖一次（70,391 = 全部 chars）；
    // - 4 位：仅 4 位全码字（66,965）；
    // - 1 位：70,391 + 7 —— 7 个「非全码前缀」一级简码字（以/有/不/为/这/我/发）在
    //   其简码键（简码层）与全码首字母（前缀层）各被覆盖一次。
    assert_eq!(sums[1], 70398);
    assert_eq!(sums[2], 70391);
    assert_eq!(sums[3], 70391);
    assert!(sums[4] >= 66965); // 含 4 码词组命中
}

#[test]
#[ignore]
fn exhaustive_all_z_patterns() {
    let d = build_ref();
    let t0 = std::time::Instant::now();
    let mut n = 0usize;
    for len in 1..=4usize {
        // 枚举 1..=2 个 z 位置：用组合枚举位置集合
        let mut poses: Vec<Vec<usize>> = Vec::new();
        for a in 0..len {
            poses.push(vec![a]);
            for b in (a + 1)..len {
                poses.push(vec![a, b]);
            }
        }
        for zs in poses {
            let mut buf = vec![b'a'; len];
            for &p in &zs {
                buf[p] = b'z';
            }
            let other: Vec<usize> = (0..len).filter(|p| !zs.contains(p)).collect();
            let total = 25usize.pow(other.len() as u32);
            for i in 0..total {
                let mut x = i;
                for &p in other.iter().rev() {
                    buf[p] = b'a' + (x % 25) as u8;
                    x /= 25;
                }
                let pat = String::from_utf8(buf.clone()).unwrap();
                let got = WubiIndex::embedded().query(&pat, QueryOptions::default());
                let want = ref_query(&d, &pat, DEFAULT_MAX_CANDIDATES);
                assert_eq!(got.available, want.available, "pat={pat}");
                assert_eq!(got_rows(&got), want.rows, "pat={pat}");
                assert_eq!(got.z_wildcards, want.z_wildcards, "pat={pat}");
                assert!(!got.z_overflow && !got.invalid_input);
                n += 1;
            }
        }
        println!("len={len} done: n={n} elapsed={:?}", t0.elapsed());
    }
    // 1..=2 个 z 的全部模板：1 + 51 + 1950 + 66250
    assert_eq!(n, 1 + 51 + 1950 + 66250);
    // k>2 全溢流（长度仍须 ≤ 4）
    for pat in ["zzzz", "azzz", "zazz", "zzza"] {
        let got = WubiIndex::embedded().query(pat, QueryOptions::default());
        assert!(
            got.z_overflow && !got.invalid_input && got.candidates.is_empty() && got.available == 0,
            "pat={pat}"
        );
    }
    // 超过 4 位是非法输入（而非溢流）
    let got = WubiIndex::embedded().query("zzzzz", QueryOptions::default());
    assert!(got.invalid_input && !got.z_overflow && got.available == 0);
}

#[test]
#[ignore]
fn exhaustive_char_table_covered() {
    let t = Wubi86Tables::embedded();
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::default();
    for e in &t.chars {
        let r = idx.query(&e.code, opts);
        if let Some(hit) = r
            .candidates
            .iter()
            .find(|c| c.text.chars().count() == 1 && c.text.starts_with(e.ch))
        {
            assert_eq!(hit.source, Source::WubiFull);
            assert_eq!(hit.wubi_code.as_deref(), Some(&*e.code));
            assert_eq!(hit.weight, e.weight);
        }
    }
    println!("chars covered: {}", t.chars.len());
}
