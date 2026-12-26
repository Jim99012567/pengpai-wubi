//! `ppwb`（五笔词库，v1）格式：常量、槽位映射、只读视图 / 只读映射、校验与构建器。
//!
//! 规范见开发文档 §6.1 / §6.2；T1.4 落地的细节（校验清单、TopK 排序键、构建器去重与
//! `build_id` 口径等）在开发文档 §6.2 的「T1.4 落地注记」中回写。
//!
//! 安全约定：解析/校验/访问器对任意输入（截断、错偏移、错 CRC、畸形条目等）一律返回 `Err` 或
//! `None`，绝不 panic、不越界（fuzz 目标 `fuzz/fuzz_targets/parse_ppwb.rs` + 变异测试覆盖）。

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::File;
use std::ops::Range;
use std::path::Path;

use memmap2::Mmap;

use crate::crc32c::crc32c;

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 文件魔数。
pub const MAGIC: [u8; 4] = *b"PPWB";
/// 当前主版本（不兼容变更才递增）。
pub const MAJOR: u16 = 1;
/// 当前次版本。
pub const MINOR: u16 = 0;
/// 词库种类：五笔 86。
pub const KIND_WUBI86: u32 = 1;
/// Header 长度（0x00–0x4F）。
pub const HEADER_SIZE: usize = 80;
/// payload CRC32C 的覆盖起点（Header 之后）。
pub const HEADER_OFFSET: u32 = 0x50;
/// 槽位总数（全部 1–4 位 a–z 码）。
pub const SLOT_COUNT: u32 = 475_254;
/// `starts` 元素数（含末尾哨兵）。
pub const STARTS_COUNT: u32 = 475_255;
/// `PrefixTopK` 行数（深度 1–3 前缀节点数）。
pub const TOPK_ROWS: u32 = 18_278;
/// `PrefixTopK` 每行条目数。
pub const TOPK_K: u32 = 32;
/// Entry 记录长度。
pub const ENTRY_SIZE: usize = 16;
/// 单条词条文本最大长度（UTF-16 code units）。
pub const MAX_TEXT_UNITS: usize = 32;
/// `PrefixTopK` 空位填充值。
pub const EMPTY_INDEX: u32 = u32::MAX;

/// Header `flags` bit0：含自动编码词条（Entry flags bit2 任一置位）。
pub const HEADER_FLAG_AUTO: u32 = 1 << 0;

/// Entry `flags` bit0：简码来源（`jian1/2/3.tsv` 的简码词条）。
pub const ENTRY_FLAG_JIAN: u16 = 1 << 0;
/// Entry `flags` bit1：词组。
pub const ENTRY_FLAG_PHRASE: u16 = 1 << 1;
/// Entry `flags` bit2：自动编码。
pub const ENTRY_FLAG_AUTO: u16 = 1 << 2;
/// Entry `flags` bit3：仅拼音/其他保留。
pub const ENTRY_FLAG_PINYIN_ONLY: u16 = 1 << 3;
/// Entry `flags` 合法位掩码（高位版本保留，当前必须为 0）。
pub const ENTRY_FLAG_MASK: u16 =
    ENTRY_FLAG_JIAN | ENTRY_FLAG_PHRASE | ENTRY_FLAG_AUTO | ENTRY_FLAG_PINYIN_ONLY;

/// 层步长 `S(i) = Σ_{k=0..4-i} 26^k`（下标 1..=4）。
pub const S: [u32; 5] = [0, 18_279, 703, 27, 1];
/// TopK 层步长 `T(i) = Σ_{k=0..3-i} 26^k`（下标 1..=3）。
pub const T: [u32; 4] = [0, 703, 27, 1];

// ---------------------------------------------------------------------------
// 槽位 / 行号映射
// ---------------------------------------------------------------------------

/// 码 → 先序槽位编号（`a`–`z`，1–4 位；非法返回 `None`）。
pub fn code_slot(code: &str) -> Option<u32> {
    let b = code.as_bytes();
    if b.is_empty() || b.len() > 4 || b.iter().any(|&c| !c.is_ascii_lowercase()) {
        return None;
    }
    let mut idx: u32 = 0;
    for (i, &c) in b.iter().enumerate() {
        let digit = u32::from(c - b'a');
        if i == 0 {
            idx = digit * S[1];
        } else {
            idx += 1 + digit * S[i + 1];
        }
    }
    Some(idx)
}

/// 槽位编号 → 码（越界返回 `None`）。
pub fn slot_code(slot: u32) -> Option<String> {
    if slot >= SLOT_COUNT {
        return None;
    }
    let mut out = String::new();
    let mut r = slot;
    let mut level = 1usize;
    loop {
        let s = S[level];
        let digit = r / s;
        if digit >= 26 {
            return None;
        }
        out.push((b'a' + digit as u8) as char);
        let rem = r % s;
        if rem == 0 {
            return Some(out);
        }
        r = rem - 1;
        level += 1;
        if level > 4 {
            return None;
        }
    }
}

/// 前缀 → 覆盖的槽位区间（含前缀本身与其所有扩展；1–4 位合法码）。
pub fn prefix_slot_range(prefix: &str) -> Option<Range<u32>> {
    let d = prefix.len();
    let start = code_slot(prefix)?;
    Some(start..start + S[d])
}

/// 1–3 位前缀 → `PrefixTopK` 行号（非法返回 `None`）。
pub fn topk_row(prefix: &str) -> Option<u32> {
    let b = prefix.as_bytes();
    if b.is_empty() || b.len() > 3 || b.iter().any(|&c| !c.is_ascii_lowercase()) {
        return None;
    }
    let mut row: u32 = 0;
    for (i, &c) in b.iter().enumerate() {
        let digit = u32::from(c - b'a');
        if i == 0 {
            row = digit * T[1];
        } else {
            row += 1 + digit * T[i + 1];
        }
    }
    Some(row)
}

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

/// `ppwb` 解析/校验错误（任何异常都不 panic，返回本枚举）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PpwbError {
    /// 文件长度不足 80 字节 Header。
    TooShort { len: usize, need: usize },
    /// 魔数不是 `PPWB`。
    BadMagic,
    /// 主版本不支持（当前仅 1）。
    UnsupportedVersion { major: u16, minor: u16 },
    /// 未知 kind（当前仅 1 = wubi86）。
    UnsupportedKind(u32),
    /// Header 字段值非法（保留位非 0 / 固定值不符等），附字段名。
    BadHeader(&'static str),
    /// 段起点未 8 字节对齐，附字段名。
    Misaligned(&'static str),
    /// 段越界或相互重叠（含文件长度不足），附说明。
    OutOfBounds(&'static str),
    /// payload CRC32C 不符。
    CrcMismatch { stored: u32, computed: u32 },
    /// `starts` 数组非法。
    BadStarts(&'static str),
    /// 第 `index` 条 Entry 非法。
    BadEntry { index: u32, reason: &'static str },
    /// 第 `row` 行 TopK 非法。
    BadTopk { row: u32, reason: &'static str },
    /// Meta 段不是合法 UTF-8。
    BadMetaUtf8,
    /// 文件读取/映射失败。
    Io(String),
}

impl fmt::Display for PpwbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PpwbError::TooShort { len, need } => {
                write!(f, "文件过短: {len} 字节（至少 {need} 字节）")
            }
            PpwbError::BadMagic => write!(f, "魔数不是 PPWB"),
            PpwbError::UnsupportedVersion { major, minor } => {
                write!(f, "不支持的版本 {major}.{minor}（当前 1.x）")
            }
            PpwbError::UnsupportedKind(k) => write!(f, "不支持的词库 kind={k}"),
            PpwbError::BadHeader(what) => write!(f, "Header 非法: {what}"),
            PpwbError::Misaligned(what) => write!(f, "段起点未 8 字节对齐: {what}"),
            PpwbError::OutOfBounds(what) => write!(f, "段越界/重叠: {what}"),
            PpwbError::CrcMismatch { stored, computed } => {
                write!(
                    f,
                    "payload CRC32C 不符: 存 0x{stored:08X}，算 0x{computed:08X}"
                )
            }
            PpwbError::BadStarts(what) => write!(f, "starts 非法: {what}"),
            PpwbError::BadEntry { index, reason } => {
                write!(f, "Entry #{index} 非法: {reason}")
            }
            PpwbError::BadTopk { row, reason } => write!(f, "TopK 第 {row} 行非法: {reason}"),
            PpwbError::BadMetaUtf8 => write!(f, "meta 段不是合法 UTF-8"),
            PpwbError::Io(msg) => write!(f, "IO 错误: {msg}"),
        }
    }
}

impl std::error::Error for PpwbError {}

// ---------------------------------------------------------------------------
// 小端读写辅助
// ---------------------------------------------------------------------------

#[inline]
fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn rd_u64(b: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}

#[inline]
fn put_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

// ---------------------------------------------------------------------------
// Header / Entry
// ---------------------------------------------------------------------------

/// `ppwb` Header（80 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PpwbHeader {
    pub major: u16,
    pub minor: u16,
    pub kind: u32,
    pub flags: u32,
    pub build_id: u64,
    pub entry_count: u32,
    pub slot_count: u32,
    pub starts_off: u32,
    pub starts_count: u32,
    pub topk_off: u32,
    pub topk_rows: u32,
    pub topk_k: u32,
    pub entries_off: u32,
    pub strings_off: u32,
    pub strings_bytes: u32,
    pub meta_off: u32,
    pub meta_bytes: u32,
    pub payload_crc32c: u32,
    pub reserved: u32,
}

impl PpwbHeader {
    fn decode(b: &[u8]) -> Self {
        Self {
            major: rd_u16(b, 0x04),
            minor: rd_u16(b, 0x06),
            kind: rd_u32(b, 0x08),
            flags: rd_u32(b, 0x0C),
            build_id: rd_u64(b, 0x10),
            entry_count: rd_u32(b, 0x18),
            slot_count: rd_u32(b, 0x1C),
            starts_off: rd_u32(b, 0x20),
            starts_count: rd_u32(b, 0x24),
            topk_off: rd_u32(b, 0x28),
            topk_rows: rd_u32(b, 0x2C),
            topk_k: rd_u32(b, 0x30),
            entries_off: rd_u32(b, 0x34),
            strings_off: rd_u32(b, 0x38),
            strings_bytes: rd_u32(b, 0x3C),
            meta_off: rd_u32(b, 0x40),
            meta_bytes: rd_u32(b, 0x44),
            payload_crc32c: rd_u32(b, 0x48),
            reserved: rd_u32(b, 0x4C),
        }
    }

    /// 编码为 80 字节小端 Header（含魔数）。
    pub fn encode(&self) -> [u8; HEADER_SIZE] {
        let mut b = [0u8; HEADER_SIZE];
        b[0..4].copy_from_slice(&MAGIC);
        put_u16(&mut b, 0x04, self.major);
        put_u16(&mut b, 0x06, self.minor);
        put_u32(&mut b, 0x08, self.kind);
        put_u32(&mut b, 0x0C, self.flags);
        put_u64(&mut b, 0x10, self.build_id);
        put_u32(&mut b, 0x18, self.entry_count);
        put_u32(&mut b, 0x1C, self.slot_count);
        put_u32(&mut b, 0x20, self.starts_off);
        put_u32(&mut b, 0x24, self.starts_count);
        put_u32(&mut b, 0x28, self.topk_off);
        put_u32(&mut b, 0x2C, self.topk_rows);
        put_u32(&mut b, 0x30, self.topk_k);
        put_u32(&mut b, 0x34, self.entries_off);
        put_u32(&mut b, 0x38, self.strings_off);
        put_u32(&mut b, 0x3C, self.strings_bytes);
        put_u32(&mut b, 0x40, self.meta_off);
        put_u32(&mut b, 0x44, self.meta_bytes);
        put_u32(&mut b, 0x48, self.payload_crc32c);
        put_u32(&mut b, 0x4C, self.reserved);
        b
    }
}

/// Entry 字段（16 字节解码结果；text 在字符串池中另行取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Entry {
    /// 字符串池中的 UTF-16 code unit 偏移。
    pub str_off: u32,
    /// 文本长度（code units，1–32）。
    pub str_len: u16,
    /// 标志位（见 `ENTRY_FLAG_*`）。
    pub flags: u16,
    /// 原始权重（大者优先）。
    pub weight: u32,
    /// 预留（v1 写 0）。
    pub extra: u32,
}

impl Entry {
    fn decode(b: &[u8]) -> Self {
        Self {
            str_off: rd_u32(b, 0),
            str_len: rd_u16(b, 4),
            flags: rd_u16(b, 6),
            weight: rd_u32(b, 8),
            extra: rd_u32(b, 12),
        }
    }

    fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut b = [0u8; ENTRY_SIZE];
        put_u32(&mut b, 0, self.str_off);
        put_u16(&mut b, 4, self.str_len);
        put_u16(&mut b, 6, self.flags);
        put_u32(&mut b, 8, self.weight);
        put_u32(&mut b, 12, self.extra);
        b
    }
}

// ---------------------------------------------------------------------------
// 校验
// ---------------------------------------------------------------------------

/// 校验整个 `ppwb` 缓冲区并返回解析出的 Header；任何异常返回 `Err`（不 panic）。
pub fn validate_ppwb(data: &[u8]) -> Result<PpwbHeader, PpwbError> {
    if data.len() < HEADER_SIZE {
        return Err(PpwbError::TooShort {
            len: data.len(),
            need: HEADER_SIZE,
        });
    }
    if data[0..4] != MAGIC {
        return Err(PpwbError::BadMagic);
    }
    let h = PpwbHeader::decode(&data[..HEADER_SIZE]);
    if h.major != MAJOR {
        return Err(PpwbError::UnsupportedVersion {
            major: h.major,
            minor: h.minor,
        });
    }
    if h.kind != KIND_WUBI86 {
        return Err(PpwbError::UnsupportedKind(h.kind));
    }
    if h.flags & !HEADER_FLAG_AUTO != 0 {
        return Err(PpwbError::BadHeader("flags 保留位非 0"));
    }
    if h.reserved != 0 {
        return Err(PpwbError::BadHeader("reserved 非 0"));
    }
    if h.slot_count != SLOT_COUNT {
        return Err(PpwbError::BadHeader("slot_count 必须为 475254"));
    }
    if h.starts_count != STARTS_COUNT {
        return Err(PpwbError::BadHeader("starts_count 必须为 475255"));
    }
    if h.topk_rows != TOPK_ROWS {
        return Err(PpwbError::BadHeader("topk_rows 必须为 18278"));
    }
    if h.topk_k != TOPK_K {
        return Err(PpwbError::BadHeader("topk_k 必须为 32"));
    }
    if h.starts_off < HEADER_OFFSET {
        return Err(PpwbError::OutOfBounds("starts_off < 0x50"));
    }
    for (name, off) in [
        ("starts_off", h.starts_off),
        ("topk_off", h.topk_off),
        ("entries_off", h.entries_off),
        ("strings_off", h.strings_off),
        ("meta_off", h.meta_off),
    ] {
        if !off.is_multiple_of(8) {
            return Err(PpwbError::Misaligned(name));
        }
    }
    if !h.strings_bytes.is_multiple_of(2) {
        return Err(PpwbError::BadHeader("strings_bytes 必须为偶数"));
    }
    let file_len = data.len() as u64;
    let ends = |off: u32, size: u64, name: &'static str| -> Result<u64, PpwbError> {
        let end = u64::from(off)
            .checked_add(size)
            .ok_or(PpwbError::OutOfBounds("段偏移溢出"))?;
        if end > file_len {
            return Err(PpwbError::OutOfBounds(name));
        }
        Ok(end)
    };
    let starts_len = u64::from(h.starts_count) * 4;
    let topk_len = u64::from(h.topk_rows) * u64::from(h.topk_k) * 4;
    let entries_len = u64::from(h.entry_count) * ENTRY_SIZE as u64;
    let starts_end = ends(h.starts_off, starts_len, "starts 段越界")?;
    if u64::from(h.topk_off) < starts_end {
        return Err(PpwbError::OutOfBounds("topk 段位于 starts 段之前/重叠"));
    }
    let topk_end = ends(h.topk_off, topk_len, "topk 段越界")?;
    if u64::from(h.entries_off) < topk_end {
        return Err(PpwbError::OutOfBounds("entries 段位于 topk 段之前/重叠"));
    }
    let entries_end = ends(h.entries_off, entries_len, "entries 段越界")?;
    if u64::from(h.strings_off) < entries_end {
        return Err(PpwbError::OutOfBounds("strings 段位于 entries 段之前/重叠"));
    }
    let strings_end = ends(h.strings_off, u64::from(h.strings_bytes), "strings 段越界")?;
    if u64::from(h.meta_off) < strings_end {
        return Err(PpwbError::OutOfBounds("meta 段位于 strings 段之前/重叠"));
    }
    let _meta_end = ends(h.meta_off, u64::from(h.meta_bytes), "meta 段越界")?;

    // payload CRC32C（覆盖 file[0x50..]）
    let computed = crc32c(&data[HEADER_OFFSET as usize..]);
    if computed != h.payload_crc32c {
        return Err(PpwbError::CrcMismatch {
            stored: h.payload_crc32c,
            computed,
        });
    }

    let meta = &data[h.meta_off as usize..h.meta_off as usize + h.meta_bytes as usize];
    if std::str::from_utf8(meta).is_err() {
        return Err(PpwbError::BadMetaUtf8);
    }

    // starts
    let starts_off = h.starts_off as usize;
    let starts = &data[starts_off..starts_off + starts_len as usize];
    if rd_u32(starts, 0) != 0 {
        return Err(PpwbError::BadStarts("starts[0] 必须为 0"));
    }
    if rd_u32(starts, (SLOT_COUNT as usize) * 4) != h.entry_count {
        return Err(PpwbError::BadStarts(
            "starts[末尾哨兵] 必须等于 entry_count",
        ));
    }

    // entries + 每槽内排序检查（weight 降序，同权重文本 UTF-16 码序升序）
    let pool_units = h.strings_bytes / 2;
    let strings_off = h.strings_off as usize;
    let pool = &data[strings_off..strings_off + h.strings_bytes as usize];
    let entries_off = h.entries_off as usize;
    let entries_bytes = &data[entries_off..entries_off + entries_len as usize];

    let mut prev_end: u32 = 0;
    for slot in 0..SLOT_COUNT as usize {
        let start = rd_u32(starts, slot * 4);
        let end = rd_u32(starts, (slot + 1) * 4);
        if start < prev_end {
            return Err(PpwbError::BadStarts("starts 非单调递增"));
        }
        if end < start {
            return Err(PpwbError::BadStarts("starts 非单调递增"));
        }
        if end > h.entry_count {
            return Err(PpwbError::BadStarts("starts 元素超过 entry_count"));
        }
        prev_end = end;
        let mut prev_weight: Option<u32> = None;
        let mut prev_units: Vec<u16> = Vec::new();
        for idx in start..end {
            let e = Entry::decode(
                &entries_bytes[(idx as usize) * ENTRY_SIZE..(idx as usize + 1) * ENTRY_SIZE],
            );
            let bad = |reason: &'static str| PpwbError::BadEntry { index: idx, reason };
            if e.str_len == 0 || usize::from(e.str_len) > MAX_TEXT_UNITS {
                return Err(bad("str_len 须在 1..=32"));
            }
            if e.flags & !ENTRY_FLAG_MASK != 0 {
                return Err(bad("flags 保留位非 0"));
            }
            let unit_end = u64::from(e.str_off) + u64::from(e.str_len);
            if unit_end > u64::from(pool_units) {
                return Err(bad("字符串超出池范围"));
            }
            let mut units: Vec<u16> = Vec::with_capacity(usize::from(e.str_len));
            for j in 0..u32::from(e.str_len) {
                let off = ((e.str_off + j) as usize) * 2;
                units.push(rd_u16(pool, off));
            }
            if char::decode_utf16(units.iter().copied()).any(|r| r.is_err()) {
                return Err(bad("文本不是合法 UTF-16"));
            }
            if let Some(pw) = prev_weight {
                if e.weight > pw {
                    return Err(bad("槽内未按 weight 降序"));
                }
                if e.weight == pw && prev_units > units {
                    return Err(bad("同权重未按文本 UTF-16 码序升序"));
                }
            }
            prev_weight = Some(e.weight);
            prev_units = units;
        }
    }

    // topk：下标合法；空位（u32::MAX）只能出现在尾部
    let topk_len_usize = topk_len as usize;
    let topk_off = h.topk_off as usize;
    let topk = &data[topk_off..topk_off + topk_len_usize];
    for row in 0..TOPK_ROWS as usize {
        let mut filler = false;
        for k in 0..TOPK_K as usize {
            let v = rd_u32(topk, (row * 32 + k) * 4);
            if v == EMPTY_INDEX {
                filler = true;
            } else {
                let bad = |reason: &'static str| PpwbError::BadTopk {
                    row: row as u32,
                    reason,
                };
                if filler {
                    return Err(bad("空位之后仍有非空条目"));
                }
                if v >= h.entry_count {
                    return Err(bad("entry 下标越界"));
                }
            }
        }
    }

    Ok(h)
}

// ---------------------------------------------------------------------------
// 只读视图 / 映射
// ---------------------------------------------------------------------------

/// 借用一个已校验的 `ppwb` 缓冲区做随机访问（零拷贝）。
#[derive(Debug, Clone, Copy)]
pub struct PpwbView<'a> {
    data: &'a [u8],
    header: PpwbHeader,
}

impl<'a> PpwbView<'a> {
    /// 校验并构造视图。
    pub fn parse(data: &'a [u8]) -> Result<Self, PpwbError> {
        let header = validate_ppwb(data)?;
        Ok(Self { data, header })
    }

    pub fn header(&self) -> &PpwbHeader {
        &self.header
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn entries_len(&self) -> u32 {
        self.header.entry_count
    }

    fn bytes(&self, off: u32, len: u32) -> &'a [u8] {
        self.data
            .get(off as usize..)
            .and_then(|s| s.get(..len as usize))
            .unwrap_or(&[])
    }

    /// `starts[slot]`（越界返回 `None`）。
    pub fn starts_value(&self, slot: u32) -> Option<u32> {
        if slot >= STARTS_COUNT {
            return None;
        }
        let b = self.bytes(self.header.starts_off, STARTS_COUNT * 4);
        b.get((slot as usize) * 4..(slot as usize + 1) * 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    /// 第 `idx` 条 Entry 元数据（越界返回 `None`）。
    pub fn entry(&self, idx: u32) -> Option<Entry> {
        if idx >= self.header.entry_count {
            return None;
        }
        let b = self.bytes(self.header.entries_off, self.header.entry_count * 16);
        let s = b.get((idx as usize) * 16..(idx as usize + 1) * 16)?;
        Some(Entry::decode(s))
    }

    /// 第 `idx` 条文本的 UTF-16 code units（越界返回 `None`）。
    pub fn entry_text_utf16(&self, idx: u32) -> Option<Vec<u16>> {
        let e = self.entry(idx)?;
        let pool = self.bytes(self.header.strings_off, self.header.strings_bytes);
        let mut out = Vec::with_capacity(usize::from(e.str_len));
        for j in 0..u32::from(e.str_len) {
            let off = ((e.str_off.checked_add(j)?) as usize).checked_mul(2)?;
            let s = pool.get(off..off + 2)?;
            out.push(u16::from_le_bytes([s[0], s[1]]));
        }
        Some(out)
    }

    /// 第 `idx` 条文本（`String`；越界或非法 UTF-16 返回 `None`，校验通过的文件不会出现后者）。
    pub fn entry_text(&self, idx: u32) -> Option<String> {
        let units = self.entry_text_utf16(idx)?;
        String::from_utf16(&units).ok()
    }

    /// Meta 文本（已校验 UTF-8）。
    pub fn meta(&self) -> &'a str {
        let b = self.bytes(self.header.meta_off, self.header.meta_bytes);
        std::str::from_utf8(b).unwrap_or("")
    }

    /// 槽位 `slot` 的精确词条区间（`starts[slot]..starts[slot+1]`）。
    pub fn slot_range(&self, slot: u32) -> Option<Range<u32>> {
        if slot >= SLOT_COUNT {
            return None;
        }
        let a = self.starts_value(slot)?;
        let b = self.starts_value(slot + 1)?;
        Some(a..b)
    }

    /// 码的精确匹配词条区间（合法码但无词条时返回空区间；非法码返回 `None`）。
    pub fn exact_range(&self, code: &str) -> Option<Range<u32>> {
        let slot = code_slot(code)?;
        self.slot_range(slot)
    }

    /// 前缀覆盖的词条区间（前缀下全部槽位的连续区间，已按槽位/权重排好；1–4 位；非法码 `None`）。
    pub fn prefix_range(&self, prefix: &str) -> Option<Range<u32>> {
        let slots = prefix_slot_range(prefix)?;
        let a = self.starts_value(slots.start)?;
        let b = self.starts_value(slots.end)?;
        Some(a..b)
    }

    /// 1–3 位前缀的 `PrefixTopK` 行（32 个 entry 下标，空位为 `u32::MAX`）；非法前缀 `None`。
    pub fn topk_row_indices(&self, prefix: &str) -> Option<[u32; 32]> {
        let row = topk_row(prefix)?;
        if row >= TOPK_ROWS {
            return None;
        }
        let b = self.bytes(self.header.topk_off, TOPK_ROWS * TOPK_K * 4);
        let base = (row as usize) * 32 * 4;
        let s = b.get(base..base + 32 * 4)?;
        let mut out = [EMPTY_INDEX; 32];
        for (k, item) in out.iter_mut().enumerate() {
            *item = u32::from_le_bytes([s[k * 4], s[k * 4 + 1], s[k * 4 + 2], s[k * 4 + 3]]);
        }
        Some(out)
    }

    /// 1–3 位前缀的 TopK 有效条目下标（去掉空位填充）。
    pub fn topk_entries(&self, prefix: &str) -> Option<Vec<u32>> {
        let row = self.topk_row_indices(prefix)?;
        Some(row.into_iter().take_while(|&v| v != EMPTY_INDEX).collect())
    }

    /// fuzz 用：对已通过校验的输入把各访问器都跑一遍（验证不 panic、不越界）。
    pub fn fuzz_touch(&self) {
        let _ = self.meta();
        let n = self.header.entry_count;
        for idx in [0u32, n / 2, n.saturating_sub(1)] {
            if idx < n {
                let _ = self.entry(idx);
                let _ = self.entry_text(idx);
                let _ = self.entry_text_utf16(idx);
            }
        }
        for code in ["a", "zzzz", "wqiy", "aba", "z", ""] {
            let _ = self.exact_range(code);
            let _ = self.prefix_range(code);
            let _ = self.topk_row_indices(code);
            let _ = self.topk_entries(code);
        }
        let _ = self.slot_range(0);
        let _ = self.slot_range(SLOT_COUNT - 1);
        let _ = self.starts_value(STARTS_COUNT);
    }
}

/// fuzz 入口：任意输入都不得 panic；校验通过时顺带触达全部访问器。
pub fn fuzz_parse_ppwb(data: &[u8]) {
    if let Ok(v) = PpwbView::parse(data) {
        v.fuzz_touch();
    }
}

enum Backing {
    Owned(Vec<u8>),
    Mapped(Mmap),
}

/// 只读 `ppwb` 词库（持有内存或文件映射；打开即完成全量校验）。
pub struct PpwbDict {
    backing: Backing,
    header: PpwbHeader,
}

impl fmt::Debug for PpwbDict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PpwbDict")
            .field("header", &self.header)
            .finish()
    }
}

impl PpwbDict {
    /// 从内存缓冲区构造（全量校验）。
    pub fn from_vec(data: Vec<u8>) -> Result<Self, PpwbError> {
        let header = validate_ppwb(&data)?;
        Ok(Self {
            backing: Backing::Owned(data),
            header,
        })
    }

    /// 只读映射打开文件并全量校验（`memmap2::Mmap`；不支持写入映射）。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PpwbError> {
        let path = path.as_ref();
        let file =
            File::open(path).map_err(|e| PpwbError::Io(format!("{}: {e}", path.display())))?;
        let len = file
            .metadata()
            .map_err(|e| PpwbError::Io(format!("{}: {e}", path.display())))?
            .len();
        if (len as usize) < HEADER_SIZE {
            return Err(PpwbError::TooShort {
                len: len as usize,
                need: HEADER_SIZE,
            });
        }
        // SAFETY: 只读映射；词库文件由安装器/构建器原子替换（新文件新 inode/句柄），本进程不写入。
        let map = unsafe { Mmap::map(&file) }
            .map_err(|e| PpwbError::Io(format!("{}: mmap 失败: {e}", path.display())))?;
        let header = validate_ppwb(&map)?;
        Ok(Self {
            backing: Backing::Mapped(map),
            header,
        })
    }

    fn bytes(&self) -> &[u8] {
        match &self.backing {
            Backing::Owned(v) => v,
            Backing::Mapped(m) => m,
        }
    }

    /// 借用视图（已校验，无需再 parse）。
    pub fn view(&self) -> PpwbView<'_> {
        PpwbView {
            data: self.bytes(),
            header: self.header,
        }
    }

    pub fn header(&self) -> &PpwbHeader {
        &self.header
    }

    pub fn entries_len(&self) -> u32 {
        self.header.entry_count
    }

    pub fn meta(&self) -> &str {
        self.view().meta()
    }

    pub fn entry(&self, idx: u32) -> Option<Entry> {
        self.view().entry(idx)
    }

    pub fn entry_text(&self, idx: u32) -> Option<String> {
        self.view().entry_text(idx)
    }

    pub fn entry_text_utf16(&self, idx: u32) -> Option<Vec<u16>> {
        self.view().entry_text_utf16(idx)
    }

    pub fn slot_range(&self, slot: u32) -> Option<Range<u32>> {
        self.view().slot_range(slot)
    }

    pub fn exact_range(&self, code: &str) -> Option<Range<u32>> {
        self.view().exact_range(code)
    }

    pub fn prefix_range(&self, prefix: &str) -> Option<Range<u32>> {
        self.view().prefix_range(prefix)
    }

    pub fn topk_row_indices(&self, prefix: &str) -> Option<[u32; 32]> {
        self.view().topk_row_indices(prefix)
    }

    pub fn topk_entries(&self, prefix: &str) -> Option<Vec<u32>> {
        self.view().topk_entries(prefix)
    }
}

// ---------------------------------------------------------------------------
// 构建器
// ---------------------------------------------------------------------------

/// 构建错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// 码为空。
    EmptyCode,
    /// 码非法（须 1–4 位小写 a–z）。
    InvalidCode(String),
    /// 文本非法（空串 / 含控制或空白字符）。
    InvalidText(&'static str),
    /// 文本超过 32 个 UTF-16 code unit。
    TextTooLong { units: usize },
    /// flags 含保留位。
    BadFlags(u16),
    /// meta 键非法（须非空，ASCII 字母/数字/`_`/`-`/`.`）。
    MetaKey(String),
    /// meta 值含换行符。
    MetaValue(String),
    /// 词条数超过 u32 上限。
    TooManyEntries,
    /// 产物超过 u32 偏移上限或自检失败（正常不会发生）。
    Internal(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::EmptyCode => write!(f, "码为空"),
            BuildError::InvalidCode(c) => write!(f, "非法码（须 1–4 位 a–z）: {c:?}"),
            BuildError::InvalidText(why) => write!(f, "非法词条文本: {why}"),
            BuildError::TextTooLong { units } => {
                write!(f, "词条文本过长: {units} 个 UTF-16 单元（上限 32）")
            }
            BuildError::BadFlags(v) => write!(f, "flags 含保留位: 0x{v:04X}"),
            BuildError::MetaKey(k) => write!(f, "非法 meta 键: {k:?}"),
            BuildError::MetaValue(k) => write!(f, "meta 值含换行: {k:?}"),
            BuildError::TooManyEntries => write!(f, "词条数超过 u32 上限"),
            BuildError::Internal(msg) => write!(f, "内部错误: {msg}"),
        }
    }
}

impl std::error::Error for BuildError {}

/// 构建统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PpwbBuildStats {
    pub entry_count: u32,
    pub unique_strings: usize,
    pub strings_bytes: u32,
    pub meta_bytes: u32,
    pub build_id: u64,
    pub payload_crc32c: u32,
    pub header_flags: u32,
    pub file_bytes: usize,
    /// 被去重合并的重复 (code, text) 次数。
    pub duplicates_merged: usize,
}

/// 构建产物（字节 + 统计）。
#[derive(Debug, Clone)]
pub struct PpwbBuilt {
    pub bytes: Vec<u8>,
    pub stats: PpwbBuildStats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BuildItem {
    weight: u32,
    flags: u16,
    extra: u32,
}

/// `ppwb` 构建器：收集 `(code, text, weight, flags, extra)` 与元信息，`build()` 生成完整文件字节。
///
/// - 码须 1–4 位小写 `a`–`z`；文本 1–32 个 UTF-16 code unit，不得含控制/空白字符；
/// - 相同 `(code, text)` 去重：保留权重高者；权重相同则合并 flags（按位或）；
/// - 相同输入 → 字节级相同输出（`build_id` 为内容确定性哈希）。
#[derive(Debug, Clone, Default)]
pub struct PpwbBuilder {
    map: HashMap<(String, String), BuildItem>,
    meta: BTreeMap<String, String>,
    duplicates_merged: usize,
}

impl PpwbBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 添加词条（去重合并见类型说明）。
    pub fn add(
        &mut self,
        code: &str,
        text: &str,
        weight: u32,
        flags: u16,
    ) -> Result<(), BuildError> {
        self.add_with_extra(code, text, weight, flags, 0)
    }

    /// 添加词条并指定 `extra` 字段。
    pub fn add_with_extra(
        &mut self,
        code: &str,
        text: &str,
        weight: u32,
        flags: u16,
        extra: u32,
    ) -> Result<(), BuildError> {
        if code.is_empty() {
            return Err(BuildError::EmptyCode);
        }
        if code_slot(code).is_none() {
            return Err(BuildError::InvalidCode(code.to_string()));
        }
        if flags & !ENTRY_FLAG_MASK != 0 {
            return Err(BuildError::BadFlags(flags));
        }
        if text.is_empty() {
            return Err(BuildError::InvalidText("空文本"));
        }
        let mut units = 0usize;
        for ch in text.chars() {
            if ch.is_control() || ch.is_whitespace() {
                return Err(BuildError::InvalidText("含控制或空白字符"));
            }
            units += ch.len_utf16();
        }
        if units > MAX_TEXT_UNITS {
            return Err(BuildError::TextTooLong { units });
        }
        let key = (code.to_string(), text.to_string());
        let item = BuildItem {
            weight,
            flags,
            extra,
        };
        match self.map.get_mut(&key) {
            Some(old) => {
                self.duplicates_merged += 1;
                if item.weight > old.weight {
                    *old = item;
                } else if item.weight == old.weight {
                    old.flags |= item.flags;
                    old.extra = old.extra.max(item.extra);
                }
            }
            None => {
                self.map.insert(key, item);
            }
        }
        Ok(())
    }

    /// 设置元信息（`k=v\n` 文本行；键按 ASCII 升序输出）。
    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<(), BuildError> {
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
        {
            return Err(BuildError::MetaKey(key.to_string()));
        }
        if value.contains('\n') || value.contains('\r') {
            return Err(BuildError::MetaValue(key.to_string()));
        }
        self.meta.insert(key.to_string(), value.to_string());
        Ok(())
    }

    /// 词条数（去重后）。
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 生成完整 `ppwb` 字节并自检。
    pub fn build(&self) -> Result<PpwbBuilt, BuildError> {
        let n = self.map.len();
        if n > u32::MAX as usize {
            return Err(BuildError::TooManyEntries);
        }
        // ---- 排序：槽位升序 → weight 降序 → 文本 UTF-16 码序升序 ----
        struct Work {
            slot: u32,
            code: String,
            units: Box<[u16]>,
            weight: u32,
            flags: u16,
            extra: u32,
        }
        let mut entries: Vec<Work> = Vec::with_capacity(n);
        for ((code, text), item) in &self.map {
            let slot = code_slot(code).ok_or_else(|| BuildError::InvalidCode(code.clone()))?;
            let units: Box<[u16]> = text.encode_utf16().collect::<Vec<u16>>().into_boxed_slice();
            entries.push(Work {
                slot,
                code: code.clone(),
                units,
                weight: item.weight,
                flags: item.flags,
                extra: item.extra,
            });
        }
        entries.sort_unstable_by(|a, b| {
            a.slot
                .cmp(&b.slot)
                .then_with(|| b.weight.cmp(&a.weight))
                .then_with(|| a.units.cmp(&b.units))
                .then_with(|| a.flags.cmp(&b.flags))
                .then_with(|| a.extra.cmp(&b.extra))
        });

        // ---- starts ----
        let mut starts = vec![0u32; STARTS_COUNT as usize];
        let mut cursor = 0usize;
        for slot in 0..SLOT_COUNT as usize {
            while cursor < entries.len() && entries[cursor].slot as usize == slot {
                cursor += 1;
            }
            starts[slot + 1] = cursor as u32;
        }

        // ---- 字符串池（按条目顺序首次出现去重；offset 以 UTF-16 单元计）----
        let mut pool: Vec<u16> = Vec::new();
        let mut intern: HashMap<&[u16], (u32, u16)> = HashMap::new();
        let mut records: Vec<Entry> = Vec::with_capacity(n);
        for e in &entries {
            let (str_off, str_len) = match intern.get(&*e.units) {
                Some(v) => *v,
                None => {
                    if pool.len() + e.units.len() > u32::MAX as usize {
                        return Err(BuildError::Internal("字符串池超过 u32 上限".into()));
                    }
                    let off = pool.len() as u32;
                    let len = e.units.len() as u16;
                    pool.extend_from_slice(&e.units);
                    intern.insert(&e.units, (off, len));
                    (off, len)
                }
            };
            records.push(Entry {
                str_off,
                str_len,
                flags: e.flags,
                weight: e.weight,
                extra: e.extra,
            });
        }

        // ---- PrefixTopK（深度 1–3，每行按 weight 降序 / 文本 UTF-16 升序 / entry 下标升序取前 32）----
        fn better(entries: &[Work], a: u32, b: u32) -> bool {
            let ea = &entries[a as usize];
            let eb = &entries[b as usize];
            match ea.weight.cmp(&eb.weight) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => match ea.units.cmp(&eb.units) {
                    std::cmp::Ordering::Less => true,
                    std::cmp::Ordering::Greater => false,
                    std::cmp::Ordering::Equal => a < b,
                },
            }
        }
        let mut rows = vec![[EMPTY_INDEX; 32]; TOPK_ROWS as usize];
        let mut row_len = vec![0u8; TOPK_ROWS as usize];
        for (idx, e) in entries.iter().enumerate() {
            let idx = idx as u32;
            let depth = e.code.len().min(3);
            for k in 1..=depth {
                let row = topk_row(&e.code[..k])
                    .ok_or_else(|| BuildError::InvalidCode(e.code.clone()))?
                    as usize;
                let len = usize::from(row_len[row]);
                if len == 32 && !better(&entries, idx, rows[row][31]) {
                    continue;
                }
                let mut pos = if len < 32 {
                    row_len[row] = (len + 1) as u8;
                    len
                } else {
                    31
                };
                while pos > 0 && better(&entries, idx, rows[row][pos - 1]) {
                    rows[row][pos] = rows[row][pos - 1];
                    pos -= 1;
                }
                rows[row][pos] = idx;
            }
        }

        // ---- meta（键升序）----
        let mut meta = self.meta.clone();
        meta.insert("entry_count".to_string(), n.to_string());
        meta.entry("built_by".to_string())
            .or_insert_with(|| format!("pp-dict {}", env!("CARGO_PKG_VERSION")));
        let mut meta_text = String::new();
        for (k, v) in &meta {
            meta_text.push_str(k);
            meta_text.push('=');
            meta_text.push_str(v);
            meta_text.push('\n');
        }
        let meta_bytes = meta_text.as_bytes();

        // ---- build_id：内容确定性哈希（FNV-1a 64 + splitmix64 收尾，非加密）----
        let build_id = {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            let mut eat = |bytes: &[u8]| {
                for &b in bytes {
                    h ^= u64::from(b);
                    h = h.wrapping_mul(0x0000_0100_0000_01b3);
                }
            };
            eat(b"PPWB");
            eat(&MAJOR.to_le_bytes());
            eat(&MINOR.to_le_bytes());
            eat(&KIND_WUBI86.to_le_bytes());
            eat(&(n as u32).to_le_bytes());
            for e in &entries {
                eat(e.code.as_bytes());
                eat(&[0u8]);
                eat(&(e.units.len() as u32).to_le_bytes());
                for u in &*e.units {
                    eat(&u.to_le_bytes());
                }
                eat(&e.weight.to_le_bytes());
                eat(&e.flags.to_le_bytes());
                eat(&e.extra.to_le_bytes());
            }
            eat(meta_bytes);
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
            h ^= h >> 33;
            h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            h ^= h >> 33;
            h
        };

        let header_flags = if entries.iter().any(|e| e.flags & ENTRY_FLAG_AUTO != 0) {
            HEADER_FLAG_AUTO
        } else {
            0
        };

        // ---- 组装（段起点 8 字节对齐；文件尾不补）----
        let mut out: Vec<u8> = Vec::with_capacity(
            HEADER_SIZE
                + starts.len() * 4
                + rows.len() * 32 * 4
                + records.len() * ENTRY_SIZE
                + pool.len() * 2
                + meta_bytes.len()
                + 64,
        );
        out.resize(HEADER_SIZE, 0);
        let starts_off = out.len() as u32;
        for v in &starts {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let pad8 = |out: &mut Vec<u8>| {
            while !out.len().is_multiple_of(8) {
                out.push(0);
            }
        };
        pad8(&mut out);
        let topk_off = out.len() as u32;
        for row in &rows {
            for &v in row.iter() {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        pad8(&mut out);
        let entries_off = out.len() as u32;
        for r in &records {
            out.extend_from_slice(&r.encode());
        }
        pad8(&mut out);
        let strings_off = out.len() as u32;
        let strings_bytes = (pool.len() * 2) as u32;
        for u in &pool {
            out.extend_from_slice(&u.to_le_bytes());
        }
        pad8(&mut out);
        let meta_off = out.len() as u32;
        out.extend_from_slice(meta_bytes);
        let meta_bytes_u32 = meta_bytes.len() as u32;

        for (name, v) in [
            ("starts_off", starts_off),
            ("topk_off", topk_off),
            ("entries_off", entries_off),
            ("strings_off", strings_off),
            ("strings_bytes", strings_bytes),
            ("meta_off", meta_off),
            ("meta_bytes", meta_bytes_u32),
        ] {
            if v == u32::MAX {
                return Err(BuildError::Internal(format!("{name} 超过 u32 上限")));
            }
        }
        let payload_crc32c = crc32c(&out[HEADER_OFFSET as usize..]);
        let header = PpwbHeader {
            major: MAJOR,
            minor: MINOR,
            kind: KIND_WUBI86,
            flags: header_flags,
            build_id,
            entry_count: n as u32,
            slot_count: SLOT_COUNT,
            starts_off,
            starts_count: STARTS_COUNT,
            topk_off,
            topk_rows: TOPK_ROWS,
            topk_k: TOPK_K,
            entries_off,
            strings_off,
            strings_bytes,
            meta_off,
            meta_bytes: meta_bytes_u32,
            payload_crc32c,
            reserved: 0,
        };
        out[..HEADER_SIZE].copy_from_slice(&header.encode());

        // 自检：产物必须能通过 reader 校验
        let hdr = validate_ppwb(&out)
            .map_err(|e| BuildError::Internal(format!("构建结果未通过校验: {e}")))?;
        debug_assert_eq!(hdr.entry_count, n as u32);

        let stats = PpwbBuildStats {
            entry_count: n as u32,
            unique_strings: intern.len(),
            strings_bytes,
            meta_bytes: meta_bytes_u32,
            build_id,
            payload_crc32c,
            header_flags,
            file_bytes: out.len(),
            duplicates_merged: self.duplicates_merged,
        };
        Ok(PpwbBuilt { bytes: out, stats })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_slot_matches_spec_examples() {
        for (code, slot) in [
            ("a", 0u32),
            ("aa", 1),
            ("aaa", 2),
            ("aaaa", 3),
            ("aaaz", 28),
            ("aab", 29),
            ("ab", 704),
            ("b", 18279),
            ("zz", 474551),
            ("zzzz", 475253),
        ] {
            assert_eq!(code_slot(code), Some(slot), "code={code}");
            assert_eq!(slot_code(slot).as_deref(), Some(code), "slot={slot}");
        }
        assert_eq!(code_slot(""), None);
        assert_eq!(code_slot("A"), None);
        assert_eq!(code_slot("abcde"), None);
        // 槽映射按 26 字母（a–z）：abz = 704 + 1 + 25*27 = 1380
        assert_eq!(code_slot("abz"), Some(1380));
        assert_eq!(slot_code(1380).as_deref(), Some("abz"));
    }

    #[test]
    fn topk_row_matches_spec_examples() {
        for (prefix, row) in [
            ("a", 0u32),
            ("aaa", 2),
            ("aa", 1),
            ("aab", 3),
            ("ab", 28),
            ("b", 703),
            ("zz", 18251),
            ("zzz", 18277),
        ] {
            assert_eq!(topk_row(prefix), Some(row), "prefix={prefix}");
        }
        assert_eq!(topk_row("zzzz"), None);
        assert_eq!(topk_row(""), None);
        assert_eq!(topk_row("A"), None);
    }

    #[test]
    fn prefix_slot_ranges_fit() {
        assert_eq!(prefix_slot_range("a"), Some(0..18279));
        assert_eq!(prefix_slot_range("aa"), Some(1..704));
        assert_eq!(prefix_slot_range("aaa"), Some(2..29));
        assert_eq!(prefix_slot_range("zzzz"), Some(475253..475254));
        assert_eq!(prefix_slot_range("zzz"), Some(475227..475254));
        assert_eq!(prefix_slot_range("zz"), Some(474551..475254));
    }
}
