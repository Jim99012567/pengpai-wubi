//! pp-core 构建脚本（T4.4）：把编译期内嵌的数据表打包压缩为
//! `$OUT_DIR/wubi86.pack` 与 `$OUT_DIR/pinyin_chars.pack`，供 `src/packed.rs` 直接解码为内存表。
//!
//! 背景：原实现用 `include_str!` 把 `data/wubi86/*.tsv`（约 1.01 MB）与
//! `data/pinyin/pinyin_chars.tsv`（约 186 KB）原文嵌入 `PengPaiTSF.dll`，导致 DLL 体积
//! （x64 2.12 MB / x86 1.93 MB）远超计划第 2 章指标（≤ 1.2 MB / ≤ 1.0 MB）。
//!
//! 格式（PPK1）：
//! - 文件头：`b"PPK1"`；随后是若干**块**（按固定顺序，由打包与解码两侧约定）：
//!   - 原始块：`enc=0 u8` + `raw_len u32 LE` + `raw_len` 字节；
//!   - 霍夫曼块：`enc=1 u8` + `raw_len u32 LE` + `comp_len u32 LE` + `lens[256] u8`
//!     + `comp_len` 字节（规范霍夫曼码，最长 10 位，MSB 优先位流，末尾不足 8 位补 0）。
//!
//! 打包侧对每个块尝试霍夫曼，仅当 `comp_len + 4 + 256 < raw_len` 时采用，否则存原始字节。
//! - 列流编码：无符号 LEB128（`uvarint`）；定宽位流（18 位字码点 / 1 位标志 / 9 位内用
//!   1..=18 位，LSB 优先）；五笔码用 base-26（4 位定长，a..y→1..25，尾部补 0）差分 varint；
//!   简码用 base-25（定长，a..y→0..24）差分 varint。
//!
//! 单测（`tests/packed_tables.rs`）逐字段核对解码结果与按原文 TSV 解析的结果完全一致。

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;

const MAX_HUFF_BITS: u32 = 10;

fn data_dir() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("data")
}

/// 读取 TSV 数据行（去 BOM、跳过空行/`#` 注释行，列去首尾空白；与运行时解析器同口径）。
fn read_rows(path: &PathBuf) -> Vec<Vec<String>> {
    let raw =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("读取 {} 失败: {e}", path.display()));
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let mut rows = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        rows.push(line.split('\t').map(|c| c.trim().to_string()).collect());
    }
    rows
}

fn single_char(s: &str, what: &str) -> char {
    let mut it = s.chars();
    let c = it
        .next()
        .unwrap_or_else(|| panic!("{what}: 空字段（应为单个字符）"));
    assert!(it.next().is_none(), "{what}: 字段应为单个字符: {s:?}");
    c
}

fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            break;
        }
    }
}

/// 定宽位流打包（LSB 优先；`bits` 1..=24）。
fn pack_bits(values: &[u32], bits: u32) -> Vec<u8> {
    assert!((1..=24).contains(&bits));
    let mut out = Vec::with_capacity((values.len() * bits as usize).div_ceil(8));
    let mut acc: u64 = 0;
    let mut n: u32 = 0;
    let mask: u64 = (1u64 << bits) - 1;
    for &v in values {
        acc |= (v as u64 & mask) << n;
        n += bits;
        while n >= 8 {
            out.push((acc & 0xff) as u8);
            acc >>= 8;
            n -= 8;
        }
    }
    if n > 0 {
        out.push((acc & 0xff) as u8);
    }
    out
}

// ---------------------------------------------------------------------------
// 规范霍夫曼（最长 10 位）
// ---------------------------------------------------------------------------

/// 由字节频率计算最长不超过 [`MAX_HUFF_BITS`] 的码长（超长时按 zlib 风格做溢出重分配，
/// 低频符号取长码，保证 Kraft 和恰为 1）。
fn huffman_lengths(freq: &[u64; 256]) -> [u8; 256] {
    let mut lens = [0u8; 256];
    let syms: Vec<usize> = (0..256).filter(|&s| freq[s] > 0).collect();
    if syms.is_empty() {
        return lens;
    }
    if syms.len() == 1 {
        lens[syms[0]] = 1;
        return lens;
    }

    // 朴素建树（≤256 个符号，O(n^2) 选最小两棵足够）。
    // 节点编码：叶子 = 0..=255（符号本身），内部节点 = 256 + 索引。
    let mut active: Vec<(u64, u32)> = syms.iter().map(|&s| (freq[s], s as u32)).collect();
    let mut internal: Vec<(u32, u32)> = Vec::new();
    while active.len() > 1 {
        // 稳定排序：频率相同按节点编码，保证确定性。
        active.sort_by_key(|&(f, node)| (f, node));
        let (f1, a) = active.remove(0);
        let (f2, b) = active.remove(0);
        let node = 256 + internal.len() as u32;
        internal.push((a, b));
        active.push((f1 + f2, node));
    }
    let root = active[0].1;
    let mut depths = [0u32; 256];
    let mut maxd = 0u32;
    let mut stack = vec![(root, 0u32)];
    while let Some((node, d)) = stack.pop() {
        if node < 256 {
            depths[node as usize] = d;
            if d > maxd {
                maxd = d;
            }
        } else {
            let (a, b) = internal[(node - 256) as usize];
            stack.push((a, d + 1));
            stack.push((b, d + 1));
        }
    }

    if maxd <= MAX_HUFF_BITS {
        for &s in &syms {
            lens[s] = depths[s] as u8;
        }
        return lens;
    }

    // 超长：先 clamp 到 MAX_HUFF_BITS；clamp 只会让 Kraft 和 ≥ 1，再把叶子逐级下移
    // （长度 +1，Kraft 减少 2^(L-l-1)）直到 Kraft 和 ≤ 1（允许不完整码，解码表未用项为 0）。
    let mut bl_count = [0u32; 32];
    for &s in &syms {
        let d = depths[s].min(MAX_HUFF_BITS) as usize;
        bl_count[d] += 1;
    }
    let lmax = MAX_HUFF_BITS as usize;
    let target = 1u64 << lmax;
    loop {
        let kraft: u64 = (1..=lmax)
            .map(|l| bl_count[l] as u64 * (1u64 << (lmax - l)))
            .sum();
        if kraft <= target {
            break;
        }
        let mut l = lmax - 1;
        while l >= 1 && bl_count[l] == 0 {
            l -= 1;
        }
        assert!(l >= 1, "霍夫曼长度限制：无可用短码槽可下移");
        bl_count[l] -= 1;
        bl_count[l + 1] += 1;
    }
    // 低频取长码：按 (频率升序, 符号) 依次填充 bits = MAX..=1。
    let mut order = syms.clone();
    order.sort_by_key(|&s| (freq[s], s));
    let mut ptr = 0usize;
    for bits in (1..=lmax).rev() {
        for _ in 0..bl_count[bits] {
            lens[order[ptr]] = bits as u8;
            ptr += 1;
        }
    }
    assert_eq!(ptr, order.len(), "霍夫曼长度限制：分配数量不一致");
    let kraft: u64 = lens
        .iter()
        .map(|&l| {
            if l > 0 {
                1u64 << (MAX_HUFF_BITS - l as u32)
            } else {
                0
            }
        })
        .sum();
    assert!(
        kraft > 0 && kraft <= target,
        "霍夫曼长度限制后 Kraft 和越界: {kraft}"
    );
    lens
}

/// 规范码表：码长 → 码字（与解码侧的表填充顺序一致：按码长升序、同长按符号升序）。
fn canonical_codes(lens: &[u8; 256]) -> [u16; 256] {
    let mut codes = [0u16; 256];
    let mut code = 0u32;
    for bits in 1..=MAX_HUFF_BITS as u8 {
        for sym in 0..256usize {
            if lens[sym] == bits {
                codes[sym] = code as u16;
                code += 1;
            }
        }
        code <<= 1;
    }
    codes
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            acc: 0,
            n: 0,
        }
    }

    fn put(&mut self, code: u32, len: u32) {
        debug_assert!((1..=MAX_HUFF_BITS).contains(&len));
        self.acc = (self.acc << len) | (code as u64 & ((1u64 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            let shift = self.n - 8;
            self.out.push(((self.acc >> shift) & 0xff) as u8);
            self.n -= 8;
        }
        if self.n == 0 {
            self.acc = 0;
        } else {
            self.acc &= (1u64 << self.n) - 1;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(((self.acc << (8 - self.n)) & 0xff) as u8);
        }
        self.out
    }
}

/// 返回 `(码长表, 压缩负载)`；仅编码（不做大小判断）。
fn huffman_encode(raw: &[u8]) -> ([u8; 256], Vec<u8>) {
    let mut freq = [0u64; 256];
    for &b in raw {
        freq[b as usize] += 1;
    }
    let lens = huffman_lengths(&freq);
    let codes = canonical_codes(&lens);
    let mut bw = BitWriter::new(raw.len() / 2 + 16);
    for &b in raw {
        let l = lens[b as usize] as u32;
        debug_assert!(l >= 1);
        bw.put(codes[b as usize] as u32, l);
    }
    (lens, bw.finish())
}

fn write_block(out: &mut Vec<u8>, raw: &[u8]) {
    if raw.len() > 32 {
        let (lens, payload) = huffman_encode(raw);
        if payload.len() + 4 + 256 < raw.len() {
            out.push(1);
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&lens);
            out.extend_from_slice(&payload);
            return;
        }
    }
    out.push(0);
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    out.extend_from_slice(raw);
}

// ---------------------------------------------------------------------------
// wubi86.pack
// ---------------------------------------------------------------------------

/// 五笔码 → 4 位 base-26 键（a..y → 1..25，尾部补 0；字典序与数值序一致）。
fn wubi_key(code: &str) -> u32 {
    assert!(
        !code.is_empty() && code.len() <= 4,
        "五笔码长度应为 1..=4: {code:?}"
    );
    let mut key = 0u32;
    for b in code.bytes() {
        assert!((b'a'..=b'y').contains(&b), "五笔码含非法字符: {code:?}");
        key = key * 26 + (b - b'a' + 1) as u32;
    }
    for _ in code.len()..4 {
        key *= 26;
    }
    key
}

fn push_jian(out: &mut Vec<u8>, rows: &[Vec<String>], code_len: usize, weight_dict: bool) {
    // 块 1：行数
    let mut b = Vec::new();
    put_uvarint(&mut b, rows.len() as u64);
    write_block(out, &b);

    // 块 2：简码（base-25 定长，差分 varint，非降序）
    let mut codes = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(r.len(), 3, "简码表第 {} 行列数", i + 1);
        let code = &r[0];
        assert_eq!(
            code.len(),
            code_len,
            "简码表第 {} 行码长应为 {code_len}: {code:?}",
            i + 1
        );
        let mut v = 0u32;
        for b in code.bytes() {
            assert!(
                (b'a'..=b'y').contains(&b),
                "简码表第 {} 行含非法字符: {code:?}",
                i + 1
            );
            v = v * 25 + (b - b'a') as u32;
        }
        codes.push(v);
    }
    let mut b = Vec::new();
    let mut prev = 0u32;
    for (i, &v) in codes.iter().enumerate() {
        assert!(i == 0 || v >= prev, "简码表第 {} 行未按码升序", i + 1);
        put_uvarint(&mut b, (v - prev) as u64);
        prev = v;
    }
    write_block(out, &b);

    // 块 3：字码点（18 位定宽位流）
    let mut cps = Vec::with_capacity(rows.len());
    let mut weights = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        let ch = single_char(&r[1], &format!("简码表第 {} 行字", i + 1));
        let cp = ch as u32;
        assert!(cp < (1 << 18), "简码表第 {} 行字超出 18 位码点", i + 1);
        cps.push(cp);
        weights.push(
            r[2].parse::<u32>()
                .unwrap_or_else(|_| panic!("简码表第 {} 行权重非法: {:?}", i + 1, r[2])),
        );
    }
    write_block(out, &pack_bits(&cps, 18));

    // 块 4/5：权重（字典 + 索引 varint 或直接 varint）
    if weight_dict {
        let mut wtbl = weights.clone();
        wtbl.sort_unstable();
        wtbl.dedup();
        let index: HashMap<u32, usize> = wtbl.iter().enumerate().map(|(i, &w)| (w, i)).collect();
        let mut b = Vec::new();
        put_uvarint(&mut b, wtbl.len() as u64);
        for &w in &wtbl {
            b.extend_from_slice(&w.to_le_bytes());
        }
        write_block(out, &b);
        let mut b = Vec::new();
        for &w in &weights {
            put_uvarint(&mut b, index[&w] as u64);
        }
        write_block(out, &b);
    } else {
        let mut b = Vec::new();
        for &w in &weights {
            put_uvarint(&mut b, w as u64);
        }
        write_block(out, &b);
    }
}

fn pack_wubi86() -> Vec<u8> {
    let dir = data_dir().join("wubi86");
    let mut out = Vec::new();
    out.extend_from_slice(b"PPK1");

    // roots
    let roots = read_rows(&dir.join("roots.tsv"));
    let mut b = Vec::new();
    put_uvarint(&mut b, roots.len() as u64);
    for (i, r) in roots.iter().enumerate() {
        assert_eq!(r.len(), 2, "roots.tsv 第 {} 行列数", i + 1);
        let k = single_char(&r[0], "roots.tsv 键");
        assert!(k.is_ascii(), "roots.tsv 第 {} 行键应为 ASCII", i + 1);
        b.push(k as u8);
        let t = r[1].as_bytes();
        put_uvarint(&mut b, t.len() as u64);
        b.extend_from_slice(t);
    }
    write_block(&mut out, &b);

    // chars
    let chars = read_rows(&dir.join("chars.tsv"));
    let mut b = Vec::new();
    put_uvarint(&mut b, chars.len() as u64);
    write_block(&mut out, &b);

    let mut cps = Vec::with_capacity(chars.len());
    let mut keys = Vec::with_capacity(chars.len());
    let mut weights = Vec::with_capacity(chars.len());
    for (i, r) in chars.iter().enumerate() {
        assert_eq!(r.len(), 3, "chars.tsv 第 {} 行列数", i + 1);
        let ch = single_char(&r[0], &format!("chars.tsv 第 {} 行字", i + 1));
        let cp = ch as u32;
        assert!(cp < (1 << 18), "chars.tsv 第 {} 行字超出 18 位码点", i + 1);
        cps.push(cp);
        keys.push(wubi_key(&r[1]));
        weights.push(
            r[2].parse::<u32>()
                .unwrap_or_else(|_| panic!("chars.tsv 第 {} 行权重非法: {:?}", i + 1, r[2])),
        );
    }
    write_block(&mut out, &pack_bits(&cps, 18));

    let mut b = Vec::new();
    let mut prev = 0u32;
    for (i, &k) in keys.iter().enumerate() {
        assert!(i == 0 || k >= prev, "chars.tsv 第 {} 行未按码升序", i + 1);
        put_uvarint(&mut b, (k - prev) as u64);
        prev = k;
    }
    write_block(&mut out, &b);

    let mut wtbl = weights.clone();
    wtbl.sort_unstable();
    wtbl.dedup();
    let widx: HashMap<u32, usize> = wtbl.iter().enumerate().map(|(i, &w)| (w, i)).collect();
    let mut b = Vec::new();
    put_uvarint(&mut b, wtbl.len() as u64);
    for &w in &wtbl {
        b.extend_from_slice(&w.to_le_bytes());
    }
    write_block(&mut out, &b);

    let mask: Vec<u32> = weights.iter().map(|&w| u32::from(w != 0)).collect();
    write_block(&mut out, &pack_bits(&mask, 1));

    let mut b = Vec::new();
    for &w in &weights {
        if w != 0 {
            put_uvarint(&mut b, widx[&w] as u64);
        }
    }
    write_block(&mut out, &b);

    // jian1/2/3
    let jian1 = read_rows(&dir.join("jian1.tsv"));
    push_jian(&mut out, &jian1, 1, false);
    let jian2 = read_rows(&dir.join("jian2.tsv"));
    push_jian(&mut out, &jian2, 2, false);
    let jian3 = read_rows(&dir.join("jian3.tsv"));
    push_jian(&mut out, &jian3, 3, true);

    out
}

// ---------------------------------------------------------------------------
// pinyin_chars.pack
// ---------------------------------------------------------------------------

fn pack_pinyin_chars() -> Vec<u8> {
    let path = data_dir().join("pinyin").join("pinyin_chars.tsv");
    let rows = read_rows(&path);
    assert!(!rows.is_empty(), "pinyin_chars.tsv 为空");
    let mut out = Vec::new();
    out.extend_from_slice(b"PPK1");

    // 音节表按出现频次降序（同频按字典序）排列，常用音节索引更小 → varint 更短。
    let mut freq: HashMap<String, usize> = HashMap::new();
    for r in &rows {
        assert_eq!(r.len(), 3, "pinyin_chars.tsv 行列数");
        *freq.entry(r[1].clone()).or_insert(0) += 1;
    }
    let mut syls: Vec<String> = freq.keys().cloned().collect();
    syls.sort_by(|a, b| freq[b].cmp(&freq[a]).then_with(|| a.cmp(b)));
    let sidx: HashMap<&str, usize> = syls
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    // 块 1：行数、音节数
    let mut b = Vec::new();
    put_uvarint(&mut b, rows.len() as u64);
    put_uvarint(&mut b, syls.len() as u64);
    write_block(&mut out, &b);

    // 块 2：音节字符串（len varint + ASCII）
    let mut b = Vec::new();
    for s in &syls {
        assert!(s.is_ascii(), "pinyin_chars.tsv 音节应为 ASCII: {s:?}");
        put_uvarint(&mut b, s.len() as u64);
        b.extend_from_slice(s.as_bytes());
    }
    write_block(&mut out, &b);

    // 块 3：字码点（首行绝对 + 后续非负差分 varint；须按字码点升序）
    let mut cps = Vec::with_capacity(rows.len());
    for r in &rows {
        let ch = single_char(&r[0], "pinyin_chars.tsv 字");
        let cp = ch as u32;
        assert!(cp < (1 << 18), "pinyin_chars.tsv 字超出 18 位码点");
        cps.push(cp);
    }
    let mut b = Vec::new();
    let mut prev = 0u32;
    for (i, &cp) in cps.iter().enumerate() {
        if i == 0 {
            put_uvarint(&mut b, cp as u64);
        } else {
            assert!(cp >= prev, "pinyin_chars.tsv 第 {} 行未按字码点升序", i + 1);
            put_uvarint(&mut b, (cp - prev) as u64);
        }
        prev = cp;
    }
    write_block(&mut out, &b);

    // 块 4：音节索引 varint
    let mut b = Vec::new();
    for r in &rows {
        put_uvarint(&mut b, sidx[r[1].as_str()] as u64);
    }
    write_block(&mut out, &b);

    // 块 5：权重 varint
    let mut b = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let w = r[2]
            .parse::<u32>()
            .unwrap_or_else(|_| panic!("pinyin_chars.tsv 第 {} 行权重非法: {:?}", i + 1, r[2]));
        put_uvarint(&mut b, w as u64);
    }
    write_block(&mut out, &b);

    out
}

/// `wubi86_phrases.pack`：由 `data/pinyin/pinyin_words.tsv`（rime-pinyin-simp，Apache-2.0）
/// 按五笔86 词组编码规则（2 字 2+2、3 字 1+1+2、≥4 字前 3 首码 + 末字首码）生成 4 码词组表。
/// 块：count → 码差分 varint（base-26 4 位）→ 文本（len varint + UTF-8 字节）→ 权重 varint
/// （源权重 × 4096，与单字权重同量纲）。
fn pack_wubi_phrases() -> Vec<u8> {
    let dir = data_dir();
    let mut code_of: HashMap<char, String> = HashMap::new();
    for r in read_rows(&dir.join("wubi86").join("chars.tsv")) {
        assert_eq!(r.len(), 3, "chars.tsv 行列数");
        let ch = single_char(&r[0], "chars.tsv 字");
        code_of.entry(ch).or_insert_with(|| r[1].clone());
    }
    let words_path = dir.join("pinyin").join("pinyin_words.tsv");
    let mut best: HashMap<(String, String), u32> = HashMap::new();
    for r in read_rows(&words_path) {
        if r.len() < 3 {
            continue;
        }
        let word = r[1].trim();
        let Ok(w) = r[2].trim().parse::<u32>() else {
            continue;
        };
        let chars: Vec<char> = word.chars().collect();
        if chars.len() < 2 || chars.len() > 4 {
            continue;
        }
        let mut codes: Vec<&str> = Vec::with_capacity(chars.len());
        let mut ok = true;
        for ch in &chars {
            match code_of.get(ch) {
                Some(c) => codes.push(c.as_str()),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok || codes.iter().any(|c| c.len() < 2) {
            continue;
        }
        let code = match chars.len() {
            2 => format!("{}{}", &codes[0][..2], &codes[1][..2]),
            3 => format!("{}{}{}", &codes[0][..1], &codes[1][..1], &codes[2][..2]),
            n => format!(
                "{}{}{}{}",
                &codes[0][..1],
                &codes[1][..1],
                &codes[2][..1],
                &codes[n - 1][..1]
            ),
        };
        if code.len() != 4 || !code.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
            continue;
        }
        let e = best.entry((code, word.to_string())).or_insert(0);
        if w > *e {
            *e = w;
        }
    }
    let mut rows: Vec<(String, String, u32)> =
        best.into_iter().map(|((c, t), w)| (c, t, w)).collect();
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.1.as_bytes().cmp(b.1.as_bytes()))
    });
    assert!(
        rows.len() > 40_000,
        "phrase table too small: {}",
        rows.len()
    );
    let mut out = Vec::new();
    out.extend_from_slice(b"PPK1");
    let mut b = Vec::new();
    put_uvarint(&mut b, rows.len() as u64);
    write_block(&mut out, &b);

    let mut b = Vec::new();
    let mut prev = 0u32;
    for (i, (code, _, _)) in rows.iter().enumerate() {
        let k = wubi_key(code);
        assert!(i == 0 || k >= prev, "phrases 未按码升序");
        put_uvarint(&mut b, (k - prev) as u64);
        prev = k;
    }
    write_block(&mut out, &b);

    let mut text = Vec::new();
    for (_, t, _) in &rows {
        put_uvarint(&mut text, t.len() as u64);
        text.extend_from_slice(t.as_bytes());
    }
    write_block(&mut out, &text);

    let mut b = Vec::new();
    for (_, _, w) in &rows {
        let scaled = w.saturating_mul(4096);
        put_uvarint(&mut b, scaled as u64);
    }
    write_block(&mut out, &b);
    out
}

fn main() {
    let data = data_dir();
    let inputs = [
        data.join("wubi86").join("roots.tsv"),
        data.join("wubi86").join("chars.tsv"),
        data.join("wubi86").join("jian1.tsv"),
        data.join("wubi86").join("jian2.tsv"),
        data.join("wubi86").join("jian3.tsv"),
        data.join("pinyin").join("pinyin_chars.tsv"),
        data.join("pinyin").join("pinyin_words.tsv"),
    ];
    println!("cargo:rerun-if-changed=build.rs");
    for p in &inputs {
        println!("cargo:rerun-if-changed={}", p.display());
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let wubi = pack_wubi86();
    let phrases = pack_wubi_phrases();
    let pinyin = pack_pinyin_chars();
    fs::write(out_dir.join("wubi86.pack"), &wubi).expect("写入 wubi86.pack 失败");
    fs::write(out_dir.join("wubi86_phrases.pack"), &phrases)
        .expect("写入 wubi86_phrases.pack 失败");
    fs::write(out_dir.join("pinyin_chars.pack"), &pinyin).expect("写入 pinyin_chars.pack 失败");
}
