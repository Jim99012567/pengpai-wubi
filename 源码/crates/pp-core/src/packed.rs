//! 编译期打包压缩的只读数据表解码（T4.4）。
//!
//! `build.rs` 把 `data/wubi86/*.tsv` 与 `data/pinyin/pinyin_chars.tsv` 打包为
//! `$OUT_DIR/{wubi86,pinyin_chars}.pack`（格式见 `build.rs` 顶部说明），这里把两份文件
//! 直接解码为与 `Wubi86Tables::parse` / `PinyinChars::parse` 等价的运行时表（不经过 TSV 文本）。
//!
//! 设计目标：
//! - 体积：打包 + 规范霍夫曼后，`PengPaiTSF.dll` 内嵌数据由约 1.20 MB 降至约 0.33 MB；
//! - 零依赖：解码器只用 `core`/`alloc`；
//! - 可信边界：数据来自编译期仓库文件（单测逐字段核对与 TSV 解析结果一致）；解码遇到
//!   截断/非法编码返回 `Err`，由 `embedded()` 转成带说明的 panic（FFI 边界已有捕获）。
//!
//! 格式要点：文件头 `PPK1`；随后按固定顺序若干块（原始或霍夫曼）；块内列流用 varint /
//! 定宽位流（LSB 优先）/ 差分编码。霍夫曼码最长 10 位，解码用 1024 项查表 O(1) 译码。

use crate::pinyin::{PinyinCharRow, PinyinChars};
use crate::wubi86::{CharEntry, JianEntry, RootEntry, Wubi86Tables};

const DATA_WUBI86: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wubi86.pack"));

const MAGIC: &[u8; 4] = b"PPK1";
const MAX_HUFF_BITS: u32 = 10;
const HUFF_TABLE_SIZE: usize = 1 << MAX_HUFF_BITS;
/// 外部/编译期 PPK1 解包硬上限（防损坏/恶意计数导致 panic、OOM 或长时间解码）。
const MAX_BLOCK_RAW_LEN: usize = 8 * 1024 * 1024;
const MAX_TABLE_ROWS: usize = 200_000;
const MAX_U32_TABLE_ROWS: usize = 1_000_000;
const MAX_PHRASE_COUNT: usize = 200_000;
const MAX_PHRASE_TEXT_LEN: usize = 64;
const MAX_PHRASE_TEXT_TOTAL: usize = 16 * 1024 * 1024;
const MAX_PINYIN_ROWS: usize = 200_000;
const MAX_PINYIN_SYLLABLES: usize = 4_096;
const MAX_PINYIN_SYLLABLE_LEN: usize = 32;

fn alloc_vec<T>(n: usize, what: &str) -> Result<Vec<T>, String> {
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| format!("{what}: 条目数过大 {n}"))?;
    Ok(v)
}

/// 块读取器：顺序读块（解码到 `block`），块内再用 `bpos` 游标读列流。
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    block: Vec<u8>,
    bpos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Result<Self, String> {
        if data.len() < MAGIC.len() || &data[..MAGIC.len()] != MAGIC {
            return Err("数据表魔数不匹配（应为 PPK1）".to_string());
        }
        Ok(Self {
            data,
            pos: MAGIC.len(),
            block: Vec::new(),
            bpos: 0,
        })
    }

    fn read_u32_header(&mut self) -> Result<u32, String> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| "块头偏移溢出".to_string())?;
        if end > self.data.len() {
            return Err("块头被截断".to_string());
        }
        let v = u32::from_le_bytes([
            self.data[self.pos],
            self.data[self.pos + 1],
            self.data[self.pos + 2],
            self.data[self.pos + 3],
        ]);
        self.pos = end;
        Ok(v)
    }

    /// 读取下一块并解码到 `self.block`，游标归零。
    fn next_block(&mut self) -> Result<(), String> {
        let enc = *self
            .data
            .get(self.pos)
            .ok_or_else(|| "块编码字节缺失（数据被截断）".to_string())?;
        self.pos += 1;
        let raw_len = self.read_u32_header()? as usize;
        if raw_len > MAX_BLOCK_RAW_LEN {
            return Err(format!("块解压长度超限: {raw_len}"));
        }
        match enc {
            0 => {
                let end = self
                    .pos
                    .checked_add(raw_len)
                    .ok_or_else(|| "原始块长度溢出".to_string())?;
                if end > self.data.len() {
                    return Err("原始块被截断".to_string());
                }
                self.block.clear();
                self.block.extend_from_slice(&self.data[self.pos..end]);
                self.pos = end;
            }
            1 => {
                let comp_len = self.read_u32_header()? as usize;
                let lens_end = self
                    .pos
                    .checked_add(256)
                    .ok_or_else(|| "霍夫曼码长表长度溢出".to_string())?;
                if lens_end > self.data.len() {
                    return Err("霍夫曼码长表被截断".to_string());
                }
                let lens = &self.data[self.pos..lens_end];
                self.pos = lens_end;
                let payload_end = self
                    .pos
                    .checked_add(comp_len)
                    .ok_or_else(|| "霍夫曼负载长度溢出".to_string())?;
                if payload_end > self.data.len() {
                    return Err("霍夫曼负载被截断".to_string());
                }
                let payload = &self.data[self.pos..payload_end];
                self.pos = payload_end;
                huffman_decode(lens, payload, raw_len, &mut self.block)?;
            }
            other => return Err(format!("未知块编码 {other}")),
        }
        self.bpos = 0;
        Ok(())
    }

    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self
            .bpos
            .checked_add(n)
            .ok_or_else(|| "块游标溢出".to_string())?;
        if end > self.block.len() {
            return Err("块内数据不足（列流被截断）".to_string());
        }
        let s = &self.block[self.bpos..end];
        self.bpos = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn uvarint(&mut self) -> Result<u64, String> {
        let mut v: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let b = self.u8()?;
            if shift >= 64 || (shift == 63 && (b & 0x7e) != 0) {
                return Err("varint 过长或溢出".to_string());
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }

    fn uvarint_usize(&mut self) -> Result<usize, String> {
        usize::try_from(self.uvarint()?).map_err(|_| "varint 超出 usize".to_string())
    }

    fn uvarint_u32(&mut self) -> Result<u32, String> {
        u32::try_from(self.uvarint()?).map_err(|_| "varint 超出 u32".to_string())
    }

    /// 读 u32 LE 数组：`count uvarint` + `count * 4` 字节。
    fn u32_table(&mut self) -> Result<Vec<u32>, String> {
        let n = self.uvarint_usize()?;
        if n > MAX_U32_TABLE_ROWS {
            return Err(format!("u32 表行数超限: {n}"));
        }
        let bytes = self.take(
            n.checked_mul(4)
                .ok_or_else(|| "u32 表长度溢出".to_string())?,
        )?;
        let mut out = alloc_vec(n, "u32 表")?;
        for c in bytes.as_chunks::<4>().0 {
            out.push(u32::from_le_bytes(*c));
        }
        Ok(out)
    }
}

/// 规范霍夫曼解码（最长 10 位，MSB 优先位流）：1024 项查表 O(1) 每符号。
fn huffman_decode(
    lens: &[u8],
    payload: &[u8],
    raw_len: usize,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    if lens.len() != 256 {
        return Err("霍夫曼码长表长度应为 256".to_string());
    }
    // 表项：(符号 << 4) | 码长；0 表示无效。
    let mut table = [0u16; HUFF_TABLE_SIZE];
    let mut code: u32 = 0;
    let mut used = 0usize;
    for bits in 1..=MAX_HUFF_BITS as u8 {
        for (sym, &l) in lens.iter().enumerate() {
            if l == bits {
                let span = 1usize << (MAX_HUFF_BITS - bits as u32);
                let start = (code as usize) << (MAX_HUFF_BITS - bits as u32);
                if start + span > HUFF_TABLE_SIZE {
                    return Err("霍夫曼码超出 10 位表范围".to_string());
                }
                let entry = ((sym as u16) << 4) | bits as u16;
                for e in &mut table[start..start + span] {
                    *e = entry;
                }
                code += 1;
                used += 1;
            }
        }
        code <<= 1;
    }
    if used == 0 {
        return Err("霍夫曼码长表为空".to_string());
    }
    if raw_len > MAX_BLOCK_RAW_LEN {
        return Err(format!("霍夫曼解压长度超限: {raw_len}"));
    }
    out.clear();
    out.try_reserve(raw_len)
        .map_err(|_| format!("霍夫曼解压分配失败: {raw_len}"))?;
    let mut acc: u64 = 0;
    let mut nbits: u32 = 0;
    let mut ip = 0usize;
    let mask: u64 = (1u64 << MAX_HUFF_BITS) - 1;
    while out.len() < raw_len {
        while nbits < MAX_HUFF_BITS {
            let b = if ip < payload.len() {
                let v = payload[ip];
                ip += 1;
                v
            } else {
                0
            };
            acc = (acc << 8) | b as u64;
            nbits += 8;
        }
        let idx = ((acc >> (nbits - MAX_HUFF_BITS)) & mask) as usize;
        let e = table[idx];
        let len = (e & 0x0f) as u32;
        if len == 0 {
            return Err("霍夫曼流含无效码字".to_string());
        }
        out.push((e >> 4) as u8);
        nbits -= len;
        if nbits == 0 {
            acc = 0;
        } else {
            acc &= (1u64 << nbits) - 1;
        }
    }
    Ok(())
}

/// 定宽位流解包（LSB 优先，与 `build.rs::pack_bits` 对应）。
fn unpack_bits(data: &[u8], count: usize, bits: u32) -> Result<Vec<u32>, String> {
    if !(1..=24).contains(&bits) {
        return Err(format!("位宽 {bits} 非法"));
    }
    let total_bits = count
        .checked_mul(bits as usize)
        .ok_or_else(|| "位流元素数溢出".to_string())?;
    let need = total_bits.div_ceil(8);
    if data.len() < need {
        return Err(format!("位流长度不足：需 {need} 字节，实有 {}", data.len()));
    }
    let mask: u64 = (1u64 << bits) - 1;
    let mut out = alloc_vec(count, "位流表")?;
    let mut acc: u64 = 0;
    let mut n: u32 = 0;
    let mut ip = 0usize;
    for _ in 0..count {
        while n < bits {
            acc |= (data[ip] as u64) << n;
            ip += 1;
            n += 8;
        }
        out.push((acc & mask) as u32);
        acc >>= bits;
        n -= bits;
    }
    Ok(out)
}

fn code_char_from_digit(d: u8) -> Result<char, String> {
    if !(1..=25).contains(&d) {
        return Err(format!("五笔码数字 {d} 非法（应为 1..=25）"));
    }
    Ok((b'a' + d - 1) as char)
}

/// 读取 jian1/2/3 表（块顺序与 `push_jian` 对应）。
fn read_jian(
    r: &mut Reader<'_>,
    code_len: usize,
    weight_dict: bool,
    name: &str,
) -> Result<Vec<JianEntry>, String> {
    // 块 1：行数
    r.next_block()?;
    let n = r.uvarint_usize()?;
    if n > MAX_TABLE_ROWS {
        return Err(format!("{name}: 行数超限 {n}"));
    }
    // 块 2：码差分 varint
    r.next_block()?;
    let mut codes: Vec<crate::ShortStr<5>> = alloc_vec(n, name)?;
    let mut acc_code: u32 = 0;
    for i in 0..n {
        let d = r.uvarint_u32()?;
        acc_code = acc_code
            .checked_add(d)
            .ok_or_else(|| format!("{name}: 第 {} 行简码累计溢出", i + 1))?;
        let mut v = acc_code;
        let mut digits = [0u8; 3];
        if code_len > 3 {
            return Err(format!("{name}: 码长 {code_len} 不支持"));
        }
        for j in (0..code_len).rev() {
            digits[j] = (v % 25) as u8;
            v /= 25;
        }
        if v != 0 {
            return Err(format!("{name}: 第 {} 行简码越界", i + 1));
        }
        let mut s = String::with_capacity(code_len);
        for &dg in &digits[..code_len] {
            s.push((b'a' + dg) as char);
        }
        codes.push(crate::ShortStr::new(&s));
    }
    // 块 3：字码点
    r.next_block()?;
    let cps = unpack_bits(&r.block, n, 18)?;
    // 块 4/5：权重
    let weights: Vec<u32> = if weight_dict {
        r.next_block()?;
        let wtbl = r.u32_table()?;
        r.next_block()?;
        let mut ws = alloc_vec(n, name)?;
        for i in 0..n {
            let ix = r.uvarint_usize()?;
            let w = *wtbl
                .get(ix)
                .ok_or_else(|| format!("{name}: 第 {} 行权重索引越界", i + 1))?;
            ws.push(w);
        }
        ws
    } else {
        r.next_block()?;
        let mut ws = alloc_vec(n, name)?;
        for _ in 0..n {
            ws.push(r.uvarint_u32()?);
        }
        ws
    };
    let mut out = alloc_vec(n, name)?;
    for i in 0..n {
        let ch =
            char::from_u32(cps[i]).ok_or_else(|| format!("{name}: 第 {} 行码点非法", i + 1))?;
        out.push(JianEntry {
            code: std::mem::take(&mut codes[i]),
            ch,
            weight: weights[i],
        });
    }
    Ok(out)
}

/// 解码 `data/wubi86/*.tsv` 打包文件为 [`Wubi86Tables`]。
pub(crate) fn load_wubi86() -> Result<Wubi86Tables, String> {
    let mut r = Reader::new(DATA_WUBI86)?;

    // ---- roots ----
    r.next_block()?;
    let nroots = r.uvarint_usize()?;
    if nroots > MAX_TABLE_ROWS {
        return Err(format!("roots.tsv: 行数超限 {nroots}"));
    }
    let mut roots = alloc_vec(nroots, "roots.tsv")?;
    for _ in 0..nroots {
        let k = r.u8()?;
        let l = r.uvarint_usize()?;
        let t = r.take(l)?;
        let key = char::from_u32(k as u32).ok_or_else(|| "roots.tsv: 键非法".to_string())?;
        let text = std::str::from_utf8(t).map_err(|_| "roots.tsv: 助记词非 UTF-8".to_string())?;
        roots.push(RootEntry {
            key,
            text: text.into(),
        });
    }

    // ---- chars ----
    r.next_block()?;
    let nchars = r.uvarint_usize()?;
    if nchars > MAX_TABLE_ROWS {
        return Err(format!("chars.tsv: 行数超限 {nchars}"));
    }
    r.next_block()?;
    let cps = unpack_bits(&r.block, nchars, 18)?;
    r.next_block()?;
    let mut codes: Vec<crate::ShortStr<5>> = alloc_vec(nchars, "chars.tsv")?;
    let mut key: u32 = 0;
    for i in 0..nchars {
        let d = r.uvarint_u32()?;
        key = key
            .checked_add(d)
            .ok_or_else(|| format!("chars.tsv: 第 {} 行全码累计溢出", i + 1))?;
        let mut v = key;
        let mut digits = [0u8; 4];
        for j in (0..4).rev() {
            digits[j] = (v % 26) as u8;
            v /= 26;
        }
        if v != 0 {
            return Err(format!("chars.tsv: 第 {} 行全码越界", i + 1));
        }
        let mut len = 4usize;
        while len > 0 && digits[len - 1] == 0 {
            len -= 1;
        }
        if len == 0 {
            return Err(format!("chars.tsv: 第 {} 行全码为空", i + 1));
        }
        let mut s = String::with_capacity(len);
        for &dg in &digits[..len] {
            s.push(code_char_from_digit(dg)?);
        }
        codes.push(crate::ShortStr::new(&s));
    }
    r.next_block()?;
    let wtbl = r.u32_table()?;
    r.next_block()?;
    let mask = unpack_bits(&r.block, nchars, 1)?;
    r.next_block()?;
    let mut chars = alloc_vec(nchars, "chars.tsv")?;
    for i in 0..nchars {
        let weight = if mask[i] != 0 {
            let ix = r.uvarint_usize()?;
            *wtbl
                .get(ix)
                .ok_or_else(|| format!("chars.tsv: 第 {} 行权重索引越界", i + 1))?
        } else {
            0
        };
        let ch =
            char::from_u32(cps[i]).ok_or_else(|| format!("chars.tsv: 第 {} 行码点非法", i + 1))?;
        chars.push(CharEntry {
            ch,
            code: std::mem::take(&mut codes[i]),
            weight,
        });
    }

    // ---- jian1/2/3 ----
    let jian1 = read_jian(&mut r, 1, false, "jian1.tsv")?;
    let jian2 = read_jian(&mut r, 2, false, "jian2.tsv")?;
    let jian3 = read_jian(&mut r, 3, true, "jian3.tsv")?;

    if r.pos != r.data.len() {
        return Err(format!(
            "wubi86.pack 尾部有 {} 字节未使用",
            r.data.len().saturating_sub(r.pos)
        ));
    }
    Ok(Wubi86Tables {
        roots,
        chars,
        jian1,
        jian2,
        jian3,
    })
}

/// 解码外部词组包（`dict/base_phrases.pphr`，PPK1）为 [`crate::wubi_phrases::WubiPhrases`]。
pub(crate) fn load_wubi_phrases(data: &[u8]) -> Result<crate::wubi_phrases::WubiPhrases, String> {
    let mut r = Reader::new(data)?;
    // 块 1：条数
    r.next_block()?;
    let n = r.uvarint_usize()?;
    if n > MAX_PHRASE_COUNT {
        return Err(format!("phrases: 条目数超限 {n}"));
    }
    // 块 2：码差分 varint（base-26 4 位）
    r.next_block()?;
    let mut codes: Vec<crate::ShortStr<5>> = alloc_vec(n, "phrases")?;
    let mut acc = 0u32;
    for i in 0..n {
        let d = r.uvarint_u32()?;
        acc = acc
            .checked_add(d)
            .ok_or_else(|| format!("phrases: 第 {} 条码累计溢出", i + 1))?;
        let mut v = acc;
        let mut digits = [0u8; 4];
        for j in (0..4).rev() {
            digits[j] = (v % 26) as u8;
            v /= 26;
        }
        if v != 0 {
            return Err(format!("phrases: 第 {} 条码越界", i + 1));
        }
        let mut s = String::with_capacity(4);
        for &dg in &digits {
            s.push(code_char_from_digit(dg)?);
        }
        codes.push(crate::ShortStr::new(&s));
    }
    // 块 3：文本拼接（len varint + UTF-8）
    r.next_block()?;
    let mut text = String::new();
    let mut spans: Vec<(u32, u16)> = alloc_vec(n, "phrases")?;
    for i in 0..n {
        let l = r.uvarint_usize()?;
        if l == 0 || l > MAX_PHRASE_TEXT_LEN {
            return Err(format!("phrases: 第 {} 条文本长度非法 {l}", i + 1));
        }
        let total = text
            .len()
            .checked_add(l)
            .ok_or_else(|| "phrases: 文本总长度溢出".to_string())?;
        if total > MAX_PHRASE_TEXT_TOTAL {
            return Err(format!("phrases: 文本总长度超限 {total}"));
        }
        let off = u32::try_from(text.len()).map_err(|_| "phrases: 文本偏移超出 u32".to_string())?;
        let l16 =
            u16::try_from(l).map_err(|_| format!("phrases: 第 {} 条文本长度超出 u16", i + 1))?;
        let bytes = r.take(l)?;
        let s = std::str::from_utf8(bytes).map_err(|_| "phrases: 文本非 UTF-8".to_string())?;
        text.try_reserve(l)
            .map_err(|_| format!("phrases: 第 {} 条文本分配失败", i + 1))?;
        text.push_str(s);
        spans.push((off, l16));
    }
    // 块 4：权重 varint
    r.next_block()?;
    let mut entries = alloc_vec(n, "phrases")?;
    for i in 0..n {
        let weight = r.uvarint_u32()?;
        entries.push(crate::wubi_phrases::PhraseEntry {
            code: std::mem::take(&mut codes[i]),
            weight,
            text_off: spans[i].0,
            text_len: spans[i].1,
        });
    }
    if r.pos != r.data.len() {
        return Err(format!(
            "wubi86_phrases.pack 尾部有 {} 字节未使用",
            r.data.len().saturating_sub(r.pos)
        ));
    }
    Ok(crate::wubi_phrases::WubiPhrases {
        entries,
        text: text.into_boxed_str(),
    })
}

/// 解码外部单字拼音包（`dict/pinyin_chars.pack`，PPK1）为 [`PinyinChars`]。
pub(crate) fn load_pinyin_chars(data: &[u8]) -> Result<PinyinChars, String> {
    let mut r = Reader::new(data)?;

    // 块 1：行数、音节数
    r.next_block()?;
    let n = r.uvarint_usize()?;
    let nsyl = r.uvarint_usize()?;
    if n > MAX_PINYIN_ROWS {
        return Err(format!("pinyin_chars.tsv: 行数超限 {n}"));
    }
    if nsyl == 0 || nsyl > MAX_PINYIN_SYLLABLES {
        return Err(format!("pinyin_chars.tsv: 音节数非法 {nsyl}"));
    }
    // 块 2：音节字符串
    r.next_block()?;
    let mut syls: Vec<Box<str>> = alloc_vec(nsyl, "pinyin_chars.tsv")?;
    for i in 0..nsyl {
        let l = r.uvarint_usize()?;
        if l == 0 || l > MAX_PINYIN_SYLLABLE_LEN {
            return Err(format!("pinyin_chars.tsv: 第 {} 个音节长度非法 {l}", i + 1));
        }
        let b = r.take(l)?;
        let s = std::str::from_utf8(b).map_err(|_| "pinyin_chars.tsv: 音节非 UTF-8".to_string())?;
        syls.push(s.into());
    }
    // 块 3：字码点（首行绝对 + 差分）
    r.next_block()?;
    let mut cps = alloc_vec(n, "pinyin_chars.tsv")?;
    let mut cur: u32 = 0;
    for i in 0..n {
        let d = r.uvarint_u32()?;
        cur = if i == 0 {
            d
        } else {
            cur.checked_add(d)
                .ok_or_else(|| format!("pinyin_chars.tsv: 第 {} 行码点累计溢出", i + 1))?
        };
        cps.push(cur);
    }
    // 块 4：音节索引
    r.next_block()?;
    let mut sids = alloc_vec(n, "pinyin_chars.tsv")?;
    for i in 0..n {
        let ix = r.uvarint_usize()?;
        if ix >= syls.len() {
            return Err(format!("pinyin_chars.tsv: 第 {} 行音节索引越界", i + 1));
        }
        sids.push(ix);
    }
    // 块 5：权重
    r.next_block()?;
    let mut weights = alloc_vec(n, "pinyin_chars.tsv")?;
    for _ in 0..n {
        weights.push(r.uvarint_u32()?);
    }
    if r.pos != r.data.len() {
        return Err(format!(
            "pinyin_chars.pack 尾部有 {} 字节未使用",
            r.data.len().saturating_sub(r.pos)
        ));
    }
    let mut rows = alloc_vec(n, "pinyin_chars.tsv")?;
    for i in 0..n {
        let ch = char::from_u32(cps[i])
            .ok_or_else(|| format!("pinyin_chars.tsv: 第 {} 行码点非法", i + 1))?;
        rows.push(PinyinCharRow {
            ch,
            pinyin: crate::ShortStr::from(&*syls[sids[i]]),
            weight: weights[i],
        });
    }
    Ok(PinyinChars { rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_bits_roundtrips_widths() {
        for bits in [1u32, 5, 9, 18] {
            let vals: Vec<u32> = (0..37u32).map(|i| (i * 7919) & ((1 << bits) - 1)).collect();
            let mut bytes = Vec::new();
            let mut acc: u64 = 0;
            let mut n = 0u32;
            for &v in &vals {
                acc |= (v as u64) << n;
                n += bits;
                while n >= 8 {
                    bytes.push((acc & 0xff) as u8);
                    acc >>= 8;
                    n -= 8;
                }
            }
            if n > 0 {
                bytes.push((acc & 0xff) as u8);
            }
            let got = unpack_bits(&bytes, vals.len(), bits).unwrap();
            assert_eq!(got, vals, "bits={bits}");
        }
        assert!(unpack_bits(&[0u8; 1], 100, 18).is_err());
    }

    #[test]
    fn huffman_decode_rejects_short_payload_and_bad_magic() {
        let mut out = Vec::new();
        let lens = [0u8; 256];
        assert!(huffman_decode(&lens, &[], 10, &mut out).is_err());
        assert!(Reader::new(b"NOPE").is_err());
        assert!(Reader::new(b"").is_err());
    }

    fn raw_block(payload: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8];
        v.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        v.extend_from_slice(payload);
        v
    }

    fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
        out
    }

    #[test]
    fn malformed_packed_counts_lengths_and_raw_len_return_err_not_panic() {
        // 原始 E16：首块计数极大，不得 Vec::with_capacity 容量溢出 panic。
        let mut huge = b"PPK1".to_vec();
        huge.extend(raw_block(&varint(u64::MAX)));
        let got = std::panic::catch_unwind(|| crate::wubi_phrases::WubiPhrases::from_bytes(&huge));
        assert!(got.is_ok() && got.unwrap().is_err());
        let mut cap = b"PPK1".to_vec();
        cap.extend(raw_block(&varint(1_000_000)));
        let got = std::panic::catch_unwind(|| crate::wubi_phrases::WubiPhrases::from_bytes(&cap));
        assert!(got.is_ok() && got.unwrap().is_err());

        // 解压声明长度超过硬上限：在分配/解码前拒绝。
        let mut raw_len = b"PPK1".to_vec();
        raw_len.push(1);
        raw_len.extend_from_slice(&u32::MAX.to_le_bytes());
        let got =
            std::panic::catch_unwind(|| crate::wubi_phrases::WubiPhrases::from_bytes(&raw_len));
        assert!(got.is_ok() && got.unwrap().is_err());

        // 单条文本长度 > u16::MAX / >64：拒绝，不截断成 u16。
        let mut long_text = b"PPK1".to_vec();
        long_text.extend(raw_block(&varint(1)));
        long_text.extend(raw_block(&varint(18_279))); // 4 位 base26 全 1 → aaaa
        long_text.extend(raw_block(&varint(65_536)));
        let got =
            std::panic::catch_unwind(|| crate::wubi_phrases::WubiPhrases::from_bytes(&long_text));
        assert!(got.is_ok() && got.unwrap().is_err());
        // 非 UTF-8 文本拒绝。
        let mut bad_utf8 = b"PPK1".to_vec();
        bad_utf8.extend(raw_block(&varint(1)));
        bad_utf8.extend(raw_block(&varint(18_279)));
        let mut b3 = varint(1);
        b3.push(0xff);
        bad_utf8.extend(raw_block(&b3));
        let got =
            std::panic::catch_unwind(|| crate::wubi_phrases::WubiPhrases::from_bytes(&bad_utf8));
        assert!(got.is_ok() && got.unwrap().is_err());

        // pinyin_chars 行数/音节数同样有上限且不 panic。
        let mut py = b"PPK1".to_vec();
        let mut b1 = varint(1_000_000);
        b1.extend(varint(1));
        py.extend(raw_block(&b1));
        let got = std::panic::catch_unwind(|| load_pinyin_chars(&py));
        assert!(got.is_ok() && got.unwrap().is_err());
        let mut py2 = b"PPK1".to_vec();
        let mut b1 = varint(1);
        b1.extend(varint(100_000));
        py2.extend(raw_block(&b1));
        let got = std::panic::catch_unwind(|| load_pinyin_chars(&py2));
        assert!(got.is_ok() && got.unwrap().is_err());
    }
}
