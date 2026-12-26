//! `pppy`（拼音词库，v1）格式：常量、只读视图 / 只读映射、校验、构建器与查询。
//!
//! 规范见开发文档 §6.3（T1.7 落地注记回写了 Header 字段偏移、段顺序、排序键、`build_id` 口径
//! 与查询语义）。安全约定与 `ppwb` 相同：解析/校验/访问器对任意输入（截断、错偏移、错 CRC、
//! 畸形条目等）一律返回 `Err` 或 `None`，绝不 panic、不越界。

use std::collections::{BTreeMap, HashMap, HashSet};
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
pub const MAGIC: [u8; 4] = *b"PPPY";
/// 当前主版本（不兼容变更才递增）。
pub const MAJOR: u16 = 1;
/// 当前次版本。
pub const MINOR: u16 = 0;
/// Header 长度（0x00–0x3F）。
pub const HEADER_SIZE: usize = 64;
/// payload CRC32C 的覆盖起点（Header 之后）。
pub const HEADER_OFFSET: u32 = 0x40;
/// `KeyRec` 记录长度。
pub const KEY_RECORD_SIZE: usize = 16;
/// `EntryRec` 记录长度。
pub const ENTRY_SIZE: usize = 12;
/// 键最大字节长度（`a`–`z` 与 `'`）。
pub const MAX_KEY_LEN: usize = 64;
/// 词条文本最大长度（UTF-16 code units）。
pub const MAX_TEXT_UNITS: usize = 32;

/// 键种类：全拼（音节以 `'` 连接）。
pub const KIND_FULL: u16 = 1;
/// 键种类：简拼（各音节首字母连写）。
pub const KIND_INITIAL: u16 = 2;
/// 键种类：单字音节（如 `ni`）。
pub const KIND_SINGLE: u16 = 3;
/// 键种类合法值集合。
pub const KIND_MIN: u16 = KIND_FULL;
/// 键种类合法值集合。
pub const KIND_MAX: u16 = KIND_SINGLE;

/// Entry flags bit0：来自词表（词组/多字词）。
pub const ENTRY_FLAG_WORD: u16 = 1 << 0;
/// Entry flags bit1：来自单字表（单字）。
pub const ENTRY_FLAG_CHAR: u16 = 1 << 1;
/// Entry flags 合法位掩码（高位版本保留，当前必须为 0）。
pub const ENTRY_FLAG_MASK: u16 = ENTRY_FLAG_WORD | ENTRY_FLAG_CHAR;

/// 前缀查询最多扫描的键记录数。
pub const PREFIX_MAX_KEYS: usize = 256;
/// 前缀查询每个键最多取的条目数。
pub const PREFIX_PER_KEY_LIMIT: usize = 30;
/// 查询默认候选上限。
pub const DEFAULT_QUERY_LIMIT: usize = 30;
/// 查询候选上限的硬上限（调用方传更大值会被截到此值）。
pub const MAX_QUERY_LIMIT: usize = 100;

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

/// `pppy` 解析/校验错误（任何异常都不 panic，返回本枚举）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PppyError {
    /// 文件长度不足 64 字节 Header。
    TooShort { len: usize, need: usize },
    /// 魔数不是 `PPPY`。
    BadMagic,
    /// 主版本不支持（当前仅 1）。
    UnsupportedVersion { major: u16, minor: u16 },
    /// Header 字段值非法（保留位非 0 / strings_bytes 奇数等），附字段名。
    BadHeader(&'static str),
    /// 段起点未 8 字节对齐，附字段名。
    Misaligned(&'static str),
    /// 段越界或相互重叠（含文件长度不足），附说明。
    OutOfBounds(&'static str),
    /// payload CRC32C 不符。
    CrcMismatch { stored: u32, computed: u32 },
    /// 第 `index` 条 KeyRec 非法。
    BadKeyRecord { index: u32, reason: &'static str },
    /// 键池非法（字节集/布局）。
    BadKeypool(&'static str),
    /// 第 `index` 条 EntryRec 非法。
    BadEntry { index: u32, reason: &'static str },
    /// entries 段未被键记录完全覆盖。
    BadEntries(&'static str),
    /// Meta 段不是合法 UTF-8。
    BadMetaUtf8,
    /// 文件读取/映射失败。
    Io(String),
}

impl fmt::Display for PppyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PppyError::TooShort { len, need } => {
                write!(f, "文件过短: {len} 字节（至少 {need} 字节）")
            }
            PppyError::BadMagic => write!(f, "魔数不是 PPPY"),
            PppyError::UnsupportedVersion { major, minor } => {
                write!(f, "不支持的版本 {major}.{minor}（当前 1.x）")
            }
            PppyError::BadHeader(what) => write!(f, "Header 非法: {what}"),
            PppyError::Misaligned(what) => write!(f, "段起点未 8 字节对齐: {what}"),
            PppyError::OutOfBounds(what) => write!(f, "段越界/重叠: {what}"),
            PppyError::CrcMismatch { stored, computed } => {
                write!(
                    f,
                    "payload CRC32C 不符: 存 0x{stored:08X}，算 0x{computed:08X}"
                )
            }
            PppyError::BadKeyRecord { index, reason } => {
                write!(f, "KeyRec #{index} 非法: {reason}")
            }
            PppyError::BadKeypool(what) => write!(f, "键池非法: {what}"),
            PppyError::BadEntry { index, reason } => {
                write!(f, "Entry #{index} 非法: {reason}")
            }
            PppyError::BadEntries(what) => write!(f, "entries 段非法: {what}"),
            PppyError::BadMetaUtf8 => write!(f, "meta 段不是合法 UTF-8"),
            PppyError::Io(msg) => write!(f, "IO 错误: {msg}"),
        }
    }
}

impl std::error::Error for PppyError {}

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
// Header / KeyRec / EntryRec
// ---------------------------------------------------------------------------

/// `pppy` Header（64 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PppyHeader {
    pub major: u16,
    pub minor: u16,
    pub build_id: u64,
    pub entry_count: u32,
    pub key_count: u32,
    pub keys_off: u32,
    pub entries_off: u32,
    pub strings_off: u32,
    pub strings_bytes: u32,
    pub keypool_off: u32,
    pub keypool_bytes: u32,
    pub meta_off: u32,
    pub meta_bytes: u32,
    pub payload_crc32c: u32,
    pub reserved: u32,
}

impl PppyHeader {
    fn decode(b: &[u8]) -> Self {
        Self {
            major: rd_u16(b, 0x04),
            minor: rd_u16(b, 0x06),
            build_id: rd_u64(b, 0x08),
            entry_count: rd_u32(b, 0x10),
            key_count: rd_u32(b, 0x14),
            keys_off: rd_u32(b, 0x18),
            entries_off: rd_u32(b, 0x1C),
            strings_off: rd_u32(b, 0x20),
            strings_bytes: rd_u32(b, 0x24),
            keypool_off: rd_u32(b, 0x28),
            keypool_bytes: rd_u32(b, 0x2C),
            meta_off: rd_u32(b, 0x30),
            meta_bytes: rd_u32(b, 0x34),
            payload_crc32c: rd_u32(b, 0x38),
            reserved: rd_u32(b, 0x3C),
        }
    }

    /// 编码为 64 字节小端 Header（含魔数）。
    pub fn encode(&self) -> [u8; HEADER_SIZE] {
        let mut b = [0u8; HEADER_SIZE];
        b[0..4].copy_from_slice(&MAGIC);
        put_u16(&mut b, 0x04, self.major);
        put_u16(&mut b, 0x06, self.minor);
        put_u64(&mut b, 0x08, self.build_id);
        put_u32(&mut b, 0x10, self.entry_count);
        put_u32(&mut b, 0x14, self.key_count);
        put_u32(&mut b, 0x18, self.keys_off);
        put_u32(&mut b, 0x1C, self.entries_off);
        put_u32(&mut b, 0x20, self.strings_off);
        put_u32(&mut b, 0x24, self.strings_bytes);
        put_u32(&mut b, 0x28, self.keypool_off);
        put_u32(&mut b, 0x2C, self.keypool_bytes);
        put_u32(&mut b, 0x30, self.meta_off);
        put_u32(&mut b, 0x34, self.meta_bytes);
        put_u32(&mut b, 0x38, self.payload_crc32c);
        put_u32(&mut b, 0x3C, self.reserved);
        b
    }
}

/// `KeyRec`（16 字节）：键池偏移 + 键种类 + 该键条目区间。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyRecord {
    /// 键池中的字节偏移。
    pub key_off: u32,
    /// 键字节长度（1–64）。
    pub key_len: u16,
    /// 键种类（1 全拼 / 2 简拼 / 3 单字音节）。
    pub kind: u16,
    /// 该键第一条 EntryRec 的全局下标。
    pub entries_start: u32,
    /// 该键条目数（≤ u16::MAX；构建器保证 ≥1）。
    pub entries_count: u16,
    pub reserved: u16,
}

impl KeyRecord {
    fn decode(b: &[u8]) -> Self {
        Self {
            key_off: rd_u32(b, 0),
            key_len: rd_u16(b, 4),
            kind: rd_u16(b, 6),
            entries_start: rd_u32(b, 8),
            entries_count: rd_u16(b, 12),
            reserved: rd_u16(b, 14),
        }
    }

    fn encode(&self) -> [u8; KEY_RECORD_SIZE] {
        let mut b = [0u8; KEY_RECORD_SIZE];
        put_u32(&mut b, 0, self.key_off);
        put_u16(&mut b, 4, self.key_len);
        put_u16(&mut b, 6, self.kind);
        put_u32(&mut b, 8, self.entries_start);
        put_u16(&mut b, 12, self.entries_count);
        put_u16(&mut b, 14, self.reserved);
        b
    }
}

/// `EntryRec`（12 字节）：字符串池偏移 + 文本长度 + flags + 权重（文本在池中另行取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EntryRecord {
    /// 字符串池中的 UTF-16 code unit 偏移。
    pub str_off: u32,
    /// 文本长度（code units，1–32）。
    pub str_len: u16,
    /// 标志位（见 `ENTRY_FLAG_*`）。
    pub flags: u16,
    /// 原始权重（大者优先）。
    pub weight: u32,
}

impl EntryRecord {
    fn decode(b: &[u8]) -> Self {
        Self {
            str_off: rd_u32(b, 0),
            str_len: rd_u16(b, 4),
            flags: rd_u16(b, 6),
            weight: rd_u32(b, 8),
        }
    }

    fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut b = [0u8; ENTRY_SIZE];
        put_u32(&mut b, 0, self.str_off);
        put_u16(&mut b, 4, self.str_len);
        put_u16(&mut b, 6, self.flags);
        put_u32(&mut b, 8, self.weight);
        b
    }
}

/// 键形状校验：kind ∈ 1..=3；非空；≤64 字节；只含 `a`–`z`/`'`；`'` 不在首尾且不连续；
/// 全拼键必须含 `'`，简拼/单字键不得含 `'`。
fn key_shape_ok(key: &[u8], kind: u16) -> Result<(), &'static str> {
    if !(KIND_MIN..=KIND_MAX).contains(&kind) {
        return Err("kind 须为 1/2/3");
    }
    if key.is_empty() {
        return Err("空键");
    }
    if key.len() > MAX_KEY_LEN {
        return Err("key 超过 64 字节");
    }
    if !key.iter().all(|&b| b.is_ascii_lowercase() || b == b'\'') {
        return Err("key 含非 a-z/' 字节");
    }
    if key[0] == b'\'' || key[key.len() - 1] == b'\'' {
        return Err("key 首尾不能是 '");
    }
    let mut prev_apos = false;
    let mut has_apos = false;
    for &b in key {
        if b == b'\'' {
            if prev_apos {
                return Err("key 含连续 ''");
            }
            has_apos = true;
        }
        prev_apos = b == b'\'';
    }
    if kind == KIND_FULL && !has_apos {
        return Err("全拼键须含 '");
    }
    if kind != KIND_FULL && has_apos {
        return Err("简拼/单字键不能含 '");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 校验
// ---------------------------------------------------------------------------

/// 校验整个 `pppy` 缓冲区并返回解析出的 Header；任何异常返回 `Err`（不 panic）。
pub fn validate_pppy(data: &[u8]) -> Result<PppyHeader, PppyError> {
    if data.len() < HEADER_SIZE {
        return Err(PppyError::TooShort {
            len: data.len(),
            need: HEADER_SIZE,
        });
    }
    if data[0..4] != MAGIC {
        return Err(PppyError::BadMagic);
    }
    let h = PppyHeader::decode(&data[..HEADER_SIZE]);
    if h.major != MAJOR {
        return Err(PppyError::UnsupportedVersion {
            major: h.major,
            minor: h.minor,
        });
    }
    if h.reserved != 0 {
        return Err(PppyError::BadHeader("reserved 非 0"));
    }
    for (name, off) in [
        ("keys_off", h.keys_off),
        ("entries_off", h.entries_off),
        ("keypool_off", h.keypool_off),
        ("strings_off", h.strings_off),
        ("meta_off", h.meta_off),
    ] {
        if !off.is_multiple_of(8) {
            return Err(PppyError::Misaligned(name));
        }
    }
    if !h.strings_bytes.is_multiple_of(2) {
        return Err(PppyError::BadHeader("strings_bytes 必须为偶数"));
    }
    if h.keys_off < HEADER_OFFSET {
        return Err(PppyError::OutOfBounds("keys_off < 0x40"));
    }
    let file_len = data.len() as u64;
    let ends = |off: u32, size: u64, name: &'static str| -> Result<u64, PppyError> {
        let end = u64::from(off)
            .checked_add(size)
            .ok_or(PppyError::OutOfBounds("段偏移溢出"))?;
        if end > file_len {
            return Err(PppyError::OutOfBounds(name));
        }
        Ok(end)
    };
    let keys_len = u64::from(h.key_count) * KEY_RECORD_SIZE as u64;
    let entries_len = u64::from(h.entry_count) * ENTRY_SIZE as u64;
    let keys_end = ends(h.keys_off, keys_len, "keys 段越界")?;
    if u64::from(h.entries_off) < keys_end {
        return Err(PppyError::OutOfBounds("entries 段位于 keys 段之前/重叠"));
    }
    let entries_end = ends(h.entries_off, entries_len, "entries 段越界")?;
    if u64::from(h.keypool_off) < entries_end {
        return Err(PppyError::OutOfBounds("keypool 段位于 entries 段之前/重叠"));
    }
    let keypool_end = ends(h.keypool_off, u64::from(h.keypool_bytes), "keypool 段越界")?;
    if u64::from(h.strings_off) < keypool_end {
        return Err(PppyError::OutOfBounds("strings 段位于 keypool 段之前/重叠"));
    }
    let strings_end = ends(h.strings_off, u64::from(h.strings_bytes), "strings 段越界")?;
    if u64::from(h.meta_off) < strings_end {
        return Err(PppyError::OutOfBounds("meta 段位于 strings 段之前/重叠"));
    }
    let _meta_end = ends(h.meta_off, u64::from(h.meta_bytes), "meta 段越界")?;

    // payload CRC32C（覆盖 file[0x40..]）
    let computed = crc32c(&data[HEADER_OFFSET as usize..]);
    if computed != h.payload_crc32c {
        return Err(PppyError::CrcMismatch {
            stored: h.payload_crc32c,
            computed,
        });
    }

    let meta = &data[h.meta_off as usize..h.meta_off as usize + h.meta_bytes as usize];
    if std::str::from_utf8(meta).is_err() {
        return Err(PppyError::BadMetaUtf8);
    }

    // 键池字节集
    let keypool = &data[h.keypool_off as usize..h.keypool_off as usize + h.keypool_bytes as usize];
    if keypool
        .iter()
        .any(|&b| !(b.is_ascii_lowercase() || b == b'\''))
    {
        return Err(PppyError::BadKeypool("含非 a-z/' 字节"));
    }

    let keys_off = h.keys_off as usize;
    let entries_off = h.entries_off as usize;
    let strings_off = h.strings_off as usize;
    let pool = &data[strings_off..strings_off + h.strings_bytes as usize];
    let pool_units = h.strings_bytes / 2;
    let entries_bytes = &data[entries_off..entries_off + entries_len as usize];

    let mut entry_cursor: u64 = 0;
    let mut pool_cursor: usize = 0;
    let mut prev: Option<(u32, u16, u16)> = None; // (key_off, key_len, kind)
    for i in 0..h.key_count as usize {
        let rec = KeyRecord::decode(&data[keys_off + i * 16..keys_off + (i + 1) * 16]);
        let bad = |reason: &'static str| PppyError::BadKeyRecord {
            index: i as u32,
            reason,
        };
        if rec.reserved != 0 {
            return Err(bad("reserved 非 0"));
        }
        if !(KIND_MIN..=KIND_MAX).contains(&rec.kind) {
            return Err(bad("kind 须为 1/2/3"));
        }
        if rec.key_len == 0 || usize::from(rec.key_len) > MAX_KEY_LEN {
            return Err(bad("key_len 须在 1..=64"));
        }
        if rec.entries_count == 0 {
            return Err(bad("entries_count 不能为 0"));
        }
        let koff = rec.key_off as usize;
        let klen = usize::from(rec.key_len);
        let Some(kend) = koff.checked_add(klen) else {
            return Err(bad("key 偏移溢出"));
        };
        if kend > keypool.len() {
            return Err(bad("key 超出 keypool"));
        }
        let kb = &keypool[koff..kend];
        key_shape_ok(kb, rec.kind).map_err(bad)?;
        match prev {
            None => {
                if koff != 0 {
                    return Err(PppyError::BadKeypool("首个 key 的 key_off 必须为 0"));
                }
                pool_cursor = kend;
            }
            Some((poff, plen, pkind)) => {
                let pb = &keypool[poff as usize..poff as usize + usize::from(plen)];
                match kb.cmp(pb) {
                    std::cmp::Ordering::Less => return Err(bad("key 未按字节序升序")),
                    std::cmp::Ordering::Equal => {
                        if rec.kind <= pkind {
                            return Err(bad("同键 kind 重复/未升序"));
                        }
                        if rec.key_off != poff || rec.key_len != plen {
                            return Err(bad("同键 key_off/key_len 不一致"));
                        }
                    }
                    std::cmp::Ordering::Greater => {
                        if koff != pool_cursor {
                            return Err(PppyError::BadKeypool("keypool 未按唯一键顺序连续存放"));
                        }
                        pool_cursor = kend;
                    }
                }
            }
        }
        prev = Some((rec.key_off, rec.key_len, rec.kind));

        // 条目区间必须与前一键记录首尾相接（无空洞/重叠）
        if u64::from(rec.entries_start) != entry_cursor {
            return Err(bad("entries_start 未与前一键记录连续"));
        }
        let e_end = entry_cursor + u64::from(rec.entries_count);
        if e_end > u64::from(h.entry_count) {
            return Err(bad("entries_count 超出 entry_count"));
        }
        let mut prev_weight: Option<u32> = None;
        // T4.4：栈上定长缓冲替代每条目 Vec 分配（113k 次堆分配 → 0；校验从 ~15 ms 降到 ~3 ms）。
        let mut prev_units = [0u16; MAX_TEXT_UNITS];
        let mut prev_len = 0usize;
        for idx in entry_cursor..e_end {
            let e = EntryRecord::decode(
                &entries_bytes[(idx as usize) * ENTRY_SIZE..(idx as usize + 1) * ENTRY_SIZE],
            );
            let bad_e = |reason: &'static str| PppyError::BadEntry {
                index: idx as u32,
                reason,
            };
            let n = usize::from(e.str_len);
            if n == 0 || n > MAX_TEXT_UNITS {
                return Err(bad_e("str_len 须在 1..=32"));
            }
            if e.flags & !ENTRY_FLAG_MASK != 0 {
                return Err(bad_e("flags 保留位非 0"));
            }
            let unit_end = u64::from(e.str_off) + u64::from(e.str_len);
            if unit_end > u64::from(pool_units) {
                return Err(bad_e("字符串超出池范围"));
            }
            let mut units = [0u16; MAX_TEXT_UNITS];
            for (j, slot) in units[..n].iter_mut().enumerate() {
                let off = (e.str_off as usize + j) * 2;
                *slot = rd_u16(pool, off);
            }
            if char::decode_utf16(units[..n].iter().copied()).any(|r| r.is_err()) {
                return Err(bad_e("文本不是合法 UTF-16"));
            }
            if let Some(pw) = prev_weight {
                if e.weight > pw {
                    return Err(bad_e("键内未按 weight 降序"));
                }
                if e.weight == pw && prev_units[..prev_len] >= units[..n] {
                    return Err(bad_e(
                        "同权重未按文本 UTF-16 码序严格升序（或同键文本重复）",
                    ));
                }
            }
            prev_weight = Some(e.weight);
            prev_units[..n].copy_from_slice(&units[..n]);
            prev_len = n;
        }
        entry_cursor = e_end;
    }
    if entry_cursor != u64::from(h.entry_count) {
        return Err(PppyError::BadEntries("entries 段未被键记录完全覆盖"));
    }
    if pool_cursor != keypool.len() {
        return Err(PppyError::BadKeypool("keypool 含未引用尾部字节"));
    }

    Ok(h)
}

// ---------------------------------------------------------------------------
// 查询结果
// ---------------------------------------------------------------------------

/// 把 UTF-16LE 字节序列直接解码为 `String`（不产生中间 `Vec<u16>`）。
fn decode_utf16_units(raw: &[u8]) -> Option<String> {
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let mut out = String::with_capacity(raw.len() / 2);
    let chunks = raw.as_chunks::<2>().0;
    let mut i = 0usize;
    while i < chunks.len() {
        let u = u16::from_le_bytes(chunks[i]);
        i += 1;
        if (0xD800..=0xDBFF).contains(&u) {
            if i >= chunks.len() {
                return None;
            }
            let lo = u16::from_le_bytes(chunks[i]);
            i += 1;
            if !(0xDC00..=0xDFFF).contains(&lo) {
                return None;
            }
            let cp = 0x10000 + ((u32::from(u) - 0xD800) << 10) + (u32::from(lo) - 0xDC00);
            out.push(char::from_u32(cp)?);
        } else if (0xDC00..=0xDFFF).contains(&u) {
            return None;
        } else {
            out.push(char::from_u32(u32::from(u))?);
        }
    }
    Some(out)
}

/// 比较两段 UTF-16LE 字节序列（按 UTF-16 code unit 数值升序，与 Vec<u16>::cmp 一致）。
fn cmp_utf16_raw(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let ca = a.as_chunks::<2>().0;
    let cb = b.as_chunks::<2>().0;
    let n = ca.len().min(cb.len());
    for i in 0..n {
        let ux = u16::from_le_bytes(ca[i]);
        let uy = u16::from_le_bytes(cb[i]);
        if ux != uy {
            return ux.cmp(&uy);
        }
    }
    ca.len().cmp(&cb.len())
}

/// 一次拼音查询命中的候选。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PpyHit {
    /// 候选文本（词/单字）。
    pub text: String,
    /// 命中的键（全拼/简拼/单字音节）。
    pub key: String,
    /// 键种类（`KIND_FULL` / `KIND_INITIAL` / `KIND_SINGLE`）。
    pub kind: u16,
    /// Entry flags（`ENTRY_FLAG_WORD` / `ENTRY_FLAG_CHAR`）。
    pub flags: u16,
    /// 权重（大者优先）。
    pub weight: u32,
    /// 全局 EntryRec 下标。
    pub entry_index: u32,
    /// KeyRec 下标。
    pub key_index: u32,
}

// ---------------------------------------------------------------------------
// 只读视图 / 映射
// ---------------------------------------------------------------------------

/// 借用一个已校验的 `pppy` 缓冲区做随机访问与查询（零拷贝）。
#[derive(Debug, Clone, Copy)]
pub struct PppyView<'a> {
    data: &'a [u8],
    header: PppyHeader,
}

impl<'a> PppyView<'a> {
    /// 校验并构造视图。
    pub fn parse(data: &'a [u8]) -> Result<Self, PppyError> {
        let header = validate_pppy(data)?;
        Ok(Self { data, header })
    }

    pub fn header(&self) -> &PppyHeader {
        &self.header
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn key_count(&self) -> u32 {
        self.header.key_count
    }

    pub fn entry_count(&self) -> u32 {
        self.header.entry_count
    }

    fn bytes(&self, off: u32, len: u32) -> &'a [u8] {
        self.data
            .get(off as usize..)
            .and_then(|s| s.get(..len as usize))
            .unwrap_or(&[])
    }

    /// Meta 文本（已校验 UTF-8）。
    pub fn meta(&self) -> &'a str {
        let b = self.bytes(self.header.meta_off, self.header.meta_bytes);
        std::str::from_utf8(b).unwrap_or("")
    }

    /// 第 `idx` 条 KeyRec（越界返回 `None`）。
    pub fn key_record(&self, idx: u32) -> Option<KeyRecord> {
        if idx >= self.header.key_count {
            return None;
        }
        let b = self.bytes(self.header.keys_off, self.header.key_count * 16);
        let s = b.get((idx as usize) * 16..(idx as usize + 1) * 16)?;
        Some(KeyRecord::decode(s))
    }

    /// 第 `idx` 条 KeyRec 的键字节（越界返回 `None`）。
    pub fn key_bytes(&self, idx: u32) -> Option<&'a [u8]> {
        let rec = self.key_record(idx)?;
        let pool = self.bytes(self.header.keypool_off, self.header.keypool_bytes);
        let off = rec.key_off as usize;
        pool.get(off..off + usize::from(rec.key_len))
    }

    /// 第 `idx` 条 KeyRec 的键（ASCII；越界返回 `None`）。
    pub fn key_str(&self, idx: u32) -> Option<&'a str> {
        std::str::from_utf8(self.key_bytes(idx)?).ok()
    }

    /// 第 `idx` 条 EntryRec（越界返回 `None`）。
    pub fn entry(&self, idx: u32) -> Option<EntryRecord> {
        if idx >= self.header.entry_count {
            return None;
        }
        let b = self.bytes(self.header.entries_off, self.header.entry_count * 12);
        let s = b.get((idx as usize) * 12..(idx as usize + 1) * 12)?;
        Some(EntryRecord::decode(s))
    }

    /// 第 `idx` 条文本的 UTF-16LE 原始字节切片（零拷贝；越界返回 `None`）。
    fn entry_units_raw(&self, idx: u32) -> Option<&'a [u8]> {
        let e = self.entry(idx)?;
        let pool = self.bytes(self.header.strings_off, self.header.strings_bytes);
        let start = (e.str_off as usize).checked_mul(2)?;
        let len = usize::from(e.str_len).checked_mul(2)?;
        pool.get(start..start + len)
    }

    /// 第 `idx` 条文本的 UTF-16 code units（越界返回 `None`）。
    pub fn entry_text_utf16(&self, idx: u32) -> Option<Vec<u16>> {
        let raw = self.entry_units_raw(idx)?;
        Some(
            raw.as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect(),
        )
    }

    /// 第 `idx` 条文本（越界或非法 UTF-16 返回 `None`）。
    /// 直接从 UTF-16LE 切片解码，避免 `entry_text_utf16` 的中间 `Vec<u16>` 分配。
    pub fn entry_text(&self, idx: u32) -> Option<String> {
        decode_utf16_units(self.entry_units_raw(idx)?)
    }

    /// 精确查找 `(key, kind)` 对应的 KeyRec 下标；不存在或参数非法返回 `None`。
    pub fn find_key(&self, key: &str, kind: u16) -> Option<u32> {
        key_shape_ok(key.as_bytes(), kind).ok()?;
        let target = key.as_bytes();
        let mut lo: u32 = 0;
        let mut hi: u32 = self.header.key_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = self.key_record(mid)?;
            let kb = self.key_bytes(mid)?;
            let ord = kb.cmp(target).then_with(|| rec.kind.cmp(&kind));
            match ord {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Equal => return Some(mid),
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    /// 精确键的条目区间；不存在或参数非法返回 `None`。
    pub fn exact_range(&self, key: &str, kind: u16) -> Option<Range<u32>> {
        let idx = self.find_key(key, kind)?;
        let rec = self.key_record(idx)?;
        Some(rec.entries_start..rec.entries_start + u32::from(rec.entries_count))
    }

    fn hit_at(&self, key_index: u32, entry_index: u32) -> Option<PpyHit> {
        let rec = self.key_record(key_index)?;
        let e = self.entry(entry_index)?;
        Some(PpyHit {
            text: self.entry_text(entry_index)?,
            key: self.key_str(key_index)?.to_string(),
            kind: rec.kind,
            flags: e.flags,
            weight: e.weight,
            entry_index,
            key_index,
        })
    }

    /// 精确键查询：返回该键前 `limit` 条候选（按 weight 降序 / 文本 UTF-16 码序；上限 100）。
    pub fn exact_hits(&self, key: &str, kind: u16, limit: usize) -> Vec<PpyHit> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(idx) = self.find_key(key, kind) else {
            return Vec::new();
        };
        let Some(rec) = self.key_record(idx) else {
            return Vec::new();
        };
        let limit = limit
            .min(MAX_QUERY_LIMIT)
            .min(usize::from(rec.entries_count));
        let mut out = Vec::with_capacity(limit);
        for j in 0..limit {
            if let Some(h) = self.hit_at(idx, rec.entries_start + j as u32) {
                out.push(h);
            }
        }
        out
    }

    /// 前缀匹配的键记录下标（按 `(key, kind)` 升序；最多 `max_keys` 条且不超过 256）。
    pub fn prefix_keys(&self, prefix: &str, kind: u16, max_keys: usize) -> Vec<u32> {
        let pb = prefix.as_bytes();
        if pb.is_empty()
            || pb.len() > MAX_KEY_LEN
            || !(KIND_MIN..=KIND_MAX).contains(&kind)
            || !pb.iter().all(|&b| b.is_ascii_lowercase() || b == b'\'')
        {
            return Vec::new();
        }
        let max_keys = max_keys.min(PREFIX_MAX_KEYS);
        if max_keys == 0 {
            return Vec::new();
        }
        // lower_bound(key >= prefix)（同键多个 kind 时取最小 kind）
        let mut lo: u32 = 0;
        let mut hi: u32 = self.header.key_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let Some(kb) = self.key_bytes(mid) else {
                return Vec::new();
            };
            if kb < pb {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut out = Vec::new();
        let mut i = lo;
        while i < self.header.key_count {
            let Some(kb) = self.key_bytes(i) else {
                break;
            };
            if !kb.starts_with(pb) {
                break;
            }
            let Some(rec) = self.key_record(i) else {
                break;
            };
            if rec.kind == kind {
                out.push(i);
                if out.len() == max_keys {
                    break;
                }
            }
            i += 1;
        }
        out
    }

    /// 前缀查询：扫描最多 256 个匹配键、每键取前 30 条，按权重合并、按文本去重，返回前 `limit`
    /// 条（`limit` 截到 100）。排序：weight 降序 → 文本 UTF-16 码序 → key 字典序 → kind → entry 下标。
    ///
    /// 扫描阶段只记录 `(entry,key)` 下标与零拷贝切片（不分配文本/键字符串），排序比较直接用
    /// UTF-16LE 原始字节；仅对进入最终结果的候选（≤`limit`，去重前）分配文本与键。
    pub fn prefix_hits(&self, prefix: &str, kind: u16, limit: usize) -> Vec<PpyHit> {
        if limit == 0 {
            return Vec::new();
        }
        let limit = limit.min(MAX_QUERY_LIMIT);
        struct Work<'a> {
            units_raw: &'a [u8],
            key: &'a [u8],
            entry_index: u32,
            key_index: u32,
            weight: u32,
            flags: u16,
            kind: u16,
        }
        let mut work: Vec<Work<'a>> = Vec::new();
        for key_index in self.prefix_keys(prefix, kind, PREFIX_MAX_KEYS) {
            let Some(rec) = self.key_record(key_index) else {
                continue;
            };
            let Some(key) = self.key_bytes(key_index) else {
                continue;
            };
            let n = usize::from(rec.entries_count).min(PREFIX_PER_KEY_LIMIT);
            for j in 0..n {
                let entry_index = rec.entries_start + j as u32;
                let Some(e) = self.entry(entry_index) else {
                    continue;
                };
                let Some(units_raw) = self.entry_units_raw(entry_index) else {
                    continue;
                };
                work.push(Work {
                    units_raw,
                    key,
                    entry_index,
                    key_index,
                    weight: e.weight,
                    flags: e.flags,
                    kind: rec.kind,
                });
            }
        }
        work.sort_unstable_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then_with(|| cmp_utf16_raw(a.units_raw, b.units_raw))
                .then_with(|| a.key.cmp(b.key))
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.entry_index.cmp(&b.entry_index))
        });
        let mut seen: HashSet<Box<[u16]>> = HashSet::new();
        let mut out = Vec::new();
        for w in work {
            let units: Vec<u16> = w
                .units_raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let Some(text) = String::from_utf16(&units).ok() else {
                continue;
            };
            if !seen.insert(units.into_boxed_slice()) {
                continue;
            }
            let Some(key_str) = std::str::from_utf8(w.key).ok() else {
                continue;
            };
            out.push(PpyHit {
                text,
                key: key_str.to_string(),
                kind: w.kind,
                flags: w.flags,
                weight: w.weight,
                entry_index: w.entry_index,
                key_index: w.key_index,
            });
            if out.len() == limit {
                break;
            }
        }
        out
    }

    /// H-01：是否存在去撇号后以 `stripped_prefix` 开头且更长的全拼词/单字音节。
    /// 直接扫描全部键记录，不受 `prefix_keys` 256 键 / `prefix_hits` 100 条权重截断影响。
    pub fn has_longer_continuation(&self, stripped_prefix: &str) -> bool {
        let pb = stripped_prefix.as_bytes();
        if pb.is_empty() || pb.len() > MAX_KEY_LEN || !pb.iter().all(|b| b.is_ascii_lowercase()) {
            return false;
        }
        let gaps = pb.len().saturating_sub(1);
        let mut pat = [0u8; MAX_KEY_LEN + 2];
        for mask in 0u32..(1u32 << gaps) {
            let mut n = 0usize;
            for (i, &b) in pb.iter().enumerate() {
                pat[n] = b;
                n += 1;
                if i < gaps && (mask & (1 << i)) != 0 {
                    pat[n] = b'\'';
                    n += 1;
                }
            }
            let target = &pat[..n];
            let (mut lo, mut hi) = (0u32, self.header.key_count);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                match self.key_bytes(mid) {
                    Some(k) if k < target => lo = mid + 1,
                    _ => hi = mid,
                }
            }
            while lo < self.header.key_count {
                let Some(k) = self.key_bytes(lo) else { break };
                if !k.starts_with(target) {
                    break;
                }
                let Some(rec) = self.key_record(lo) else {
                    break;
                };
                if (rec.kind == KIND_FULL || rec.kind == KIND_SINGLE)
                    && k.iter().filter(|&&b| b != b'\'').count() > pb.len()
                {
                    return true;
                }
                lo += 1;
            }
        }
        false
    }

    /// fuzz 用：对已通过校验的输入把各访问器与查询都跑一遍（验证不 panic、不越界）。
    pub fn fuzz_touch(&self) {
        let _ = self.meta();
        let nk = self.header.key_count;
        let ne = self.header.entry_count;
        for idx in [0u32, nk / 2, nk.saturating_sub(1)] {
            if idx < nk {
                let _ = self.key_record(idx);
                let _ = self.key_bytes(idx);
                let _ = self.key_str(idx);
            }
        }
        for idx in [0u32, ne / 2, ne.saturating_sub(1)] {
            if idx < ne {
                let _ = self.entry(idx);
                let _ = self.entry_text_utf16(idx);
                let _ = self.entry_text(idx);
            }
        }
        for key in ["a", "ni'hao", "zgrm", "niha", ""] {
            for kind in [0u16, 1, 2, 3, 4] {
                let _ = self.find_key(key, kind);
                let _ = self.exact_range(key, kind);
                let _ = self.exact_hits(key, kind, 2);
                let _ = self.prefix_keys(key, kind, 4);
                let _ = self.prefix_hits(key, kind, 2);
            }
        }
        let _ = self.exact_range("ni'hao", KIND_FULL);
        let _ = self.prefix_hits("zz", KIND_FULL, 2);
    }
}

/// fuzz 入口：任意输入都不得 panic；校验通过时顺带触达全部访问器。
pub fn fuzz_parse_pppy(data: &[u8]) {
    if let Ok(v) = PppyView::parse(data) {
        v.fuzz_touch();
    }
}

enum Backing {
    Owned(Vec<u8>),
    Mapped(Mmap),
}

/// 只读 `pppy` 拼音词库（持有内存或文件映射；打开即完成全量校验）。
pub struct PppyDict {
    backing: Backing,
    header: PppyHeader,
}

impl fmt::Debug for PppyDict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PppyDict")
            .field("header", &self.header)
            .finish()
    }
}

impl PppyDict {
    /// 从内存缓冲区构造（全量校验）。
    pub fn from_vec(data: Vec<u8>) -> Result<Self, PppyError> {
        let header = validate_pppy(&data)?;
        Ok(Self {
            backing: Backing::Owned(data),
            header,
        })
    }

    /// 只读映射打开文件并全量校验（`memmap2::Mmap`；不支持写入映射）。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PppyError> {
        let path = path.as_ref();
        let file =
            File::open(path).map_err(|e| PppyError::Io(format!("{}: {e}", path.display())))?;
        let len = file
            .metadata()
            .map_err(|e| PppyError::Io(format!("{}: {e}", path.display())))?
            .len();
        if (len as usize) < HEADER_SIZE {
            return Err(PppyError::TooShort {
                len: len as usize,
                need: HEADER_SIZE,
            });
        }
        // SAFETY: 只读映射；词库文件由安装器/构建器原子替换（新文件新句柄），本进程不写入。
        let map = unsafe { Mmap::map(&file) }
            .map_err(|e| PppyError::Io(format!("{}: mmap 失败: {e}", path.display())))?;
        let header = validate_pppy(&map)?;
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
    pub fn view(&self) -> PppyView<'_> {
        PppyView {
            data: self.bytes(),
            header: self.header,
        }
    }

    pub fn header(&self) -> &PppyHeader {
        &self.header
    }

    pub fn meta(&self) -> &str {
        self.view().meta()
    }

    pub fn key_record(&self, idx: u32) -> Option<KeyRecord> {
        self.view().key_record(idx)
    }

    pub fn key_bytes(&self, idx: u32) -> Option<Vec<u8>> {
        self.view().key_bytes(idx).map(|b| b.to_vec())
    }

    pub fn key_str(&self, idx: u32) -> Option<String> {
        self.view().key_str(idx).map(str::to_string)
    }

    pub fn entry(&self, idx: u32) -> Option<EntryRecord> {
        self.view().entry(idx)
    }

    pub fn entry_text(&self, idx: u32) -> Option<String> {
        self.view().entry_text(idx)
    }

    pub fn entry_text_utf16(&self, idx: u32) -> Option<Vec<u16>> {
        self.view().entry_text_utf16(idx)
    }

    pub fn find_key(&self, key: &str, kind: u16) -> Option<u32> {
        self.view().find_key(key, kind)
    }

    pub fn exact_range(&self, key: &str, kind: u16) -> Option<Range<u32>> {
        self.view().exact_range(key, kind)
    }

    pub fn exact_hits(&self, key: &str, kind: u16, limit: usize) -> Vec<PpyHit> {
        self.view().exact_hits(key, kind, limit)
    }

    pub fn prefix_keys(&self, prefix: &str, kind: u16, max_keys: usize) -> Vec<u32> {
        self.view().prefix_keys(prefix, kind, max_keys)
    }

    pub fn prefix_hits(&self, prefix: &str, kind: u16, limit: usize) -> Vec<PpyHit> {
        self.view().prefix_hits(prefix, kind, limit)
    }

    pub fn has_longer_continuation(&self, stripped_prefix: &str) -> bool {
        self.view().has_longer_continuation(stripped_prefix)
    }
}

// ---------------------------------------------------------------------------
// 构建器
// ---------------------------------------------------------------------------

/// `pppy` 构建错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PppyBuildError {
    /// 键为空。
    EmptyKey,
    /// 键种类非法（须 1/2/3）。
    InvalidKind(u16),
    /// 键非法（附原因）。
    InvalidKey(String),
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
    /// 单个键的条目数超过 u16 上限。
    TooManyEntriesForKey {
        key: String,
        kind: u16,
        count: usize,
    },
    /// 产物超过 u32 偏移上限或自检失败（正常不会发生）。
    Internal(String),
}

impl fmt::Display for PppyBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PppyBuildError::EmptyKey => write!(f, "键为空"),
            PppyBuildError::InvalidKind(k) => write!(f, "非法键种类: {k}（须 1/2/3）"),
            PppyBuildError::InvalidKey(why) => write!(f, "非法键: {why}"),
            PppyBuildError::InvalidText(why) => write!(f, "非法词条文本: {why}"),
            PppyBuildError::TextTooLong { units } => {
                write!(f, "词条文本过长: {units} 个 UTF-16 单元（上限 32）")
            }
            PppyBuildError::BadFlags(v) => write!(f, "flags 含保留位: 0x{v:04X}"),
            PppyBuildError::MetaKey(k) => write!(f, "非法 meta 键: {k:?}"),
            PppyBuildError::MetaValue(k) => write!(f, "meta 值含换行: {k:?}"),
            PppyBuildError::TooManyEntries => write!(f, "词条数超过 u32 上限"),
            PppyBuildError::TooManyEntriesForKey { key, kind, count } => {
                write!(f, "键 {key:?}（kind={kind}）条目数 {count} 超过 u16 上限")
            }
            PppyBuildError::Internal(msg) => write!(f, "内部错误: {msg}"),
        }
    }
}

impl std::error::Error for PppyBuildError {}

/// 构建统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PppyBuildStats {
    pub entry_count: u32,
    pub key_count: u32,
    pub unique_strings: usize,
    pub strings_bytes: u32,
    pub keypool_bytes: u32,
    pub meta_bytes: u32,
    pub build_id: u64,
    pub payload_crc32c: u32,
    pub file_bytes: usize,
    /// 被去重合并的重复 `(kind, key, text)` 次数。
    pub duplicates_merged: usize,
}

/// 构建产物（字节 + 统计）。
#[derive(Debug, Clone)]
pub struct PppyBuilt {
    pub bytes: Vec<u8>,
    pub stats: PppyBuildStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BuildKey {
    kind: u16,
    key: String,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildItem {
    weight: u32,
    flags: u16,
}

/// `pppy` 构建器：收集 `(kind, key, text, weight, flags)` 与元信息，`build()` 生成完整文件字节。
///
/// - `kind` ∈ {1 全拼, 2 简拼, 3 单字音节}；键形状见 [`key_shape_ok`]；
/// - 文本 1–32 个 UTF-16 code unit，不得含控制/空白字符；
/// - 相同 `(kind, key, text)` 去重：保留权重高者；权重相同则合并 flags（按位或）；
/// - 相同输入 → 字节级相同输出（`build_id` 为内容确定性哈希）。
#[derive(Debug, Clone, Default)]
pub struct PppyBuilder {
    map: HashMap<BuildKey, BuildItem>,
    meta: BTreeMap<String, String>,
    duplicates_merged: usize,
}

impl PppyBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 添加词条（去重合并见类型说明）。
    pub fn add(
        &mut self,
        kind: u16,
        key: &str,
        text: &str,
        weight: u32,
        flags: u16,
    ) -> Result<(), PppyBuildError> {
        if !(KIND_MIN..=KIND_MAX).contains(&kind) {
            return Err(PppyBuildError::InvalidKind(kind));
        }
        if key.is_empty() {
            return Err(PppyBuildError::EmptyKey);
        }
        if let Err(reason) = key_shape_ok(key.as_bytes(), kind) {
            return Err(PppyBuildError::InvalidKey(format!("{key:?}（{reason}）")));
        }
        if flags & !ENTRY_FLAG_MASK != 0 {
            return Err(PppyBuildError::BadFlags(flags));
        }
        if text.is_empty() {
            return Err(PppyBuildError::InvalidText("空文本"));
        }
        let mut units = 0usize;
        for ch in text.chars() {
            if ch.is_control() || ch.is_whitespace() {
                return Err(PppyBuildError::InvalidText("含控制或空白字符"));
            }
            units += ch.len_utf16();
        }
        if units > MAX_TEXT_UNITS {
            return Err(PppyBuildError::TextTooLong { units });
        }
        let key = BuildKey {
            kind,
            key: key.to_string(),
            text: text.to_string(),
        };
        let item = BuildItem { weight, flags };
        match self.map.get_mut(&key) {
            Some(old) => {
                self.duplicates_merged += 1;
                if item.weight > old.weight {
                    *old = item;
                } else if item.weight == old.weight {
                    old.flags |= item.flags;
                }
            }
            None => {
                self.map.insert(key, item);
            }
        }
        Ok(())
    }

    /// 设置元信息（`k=v\n` 文本行；键按 ASCII 升序输出）。
    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<(), PppyBuildError> {
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
        {
            return Err(PppyBuildError::MetaKey(key.to_string()));
        }
        if value.contains('\n') || value.contains('\r') {
            return Err(PppyBuildError::MetaValue(key.to_string()));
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

    /// 生成完整 `pppy` 字节并自检。
    pub fn build(&self) -> Result<PppyBuilt, PppyBuildError> {
        let n = self.map.len();
        if n > u32::MAX as usize {
            return Err(PppyBuildError::TooManyEntries);
        }
        // ---- 排序：(key 字节序, kind, weight 降序, 文本 UTF-16 码序, flags) ----
        struct Work {
            key: String,
            kind: u16,
            units: Box<[u16]>,
            weight: u32,
            flags: u16,
        }
        let mut entries: Vec<Work> = Vec::with_capacity(n);
        for (k, item) in &self.map {
            let units: Box<[u16]> = k
                .text
                .encode_utf16()
                .collect::<Vec<u16>>()
                .into_boxed_slice();
            entries.push(Work {
                key: k.key.clone(),
                kind: k.kind,
                units,
                weight: item.weight,
                flags: item.flags,
            });
        }
        entries.sort_unstable_by(|a, b| {
            a.key
                .as_bytes()
                .cmp(b.key.as_bytes())
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| b.weight.cmp(&a.weight))
                .then_with(|| a.units.cmp(&b.units))
                .then_with(|| a.flags.cmp(&b.flags))
        });

        // ---- entries + 字符串池（首次出现去重，offset 以 UTF-16 单元计）+ KeyRec + 键池 ----
        let mut pool: Vec<u16> = Vec::new();
        let mut intern: HashMap<&[u16], (u32, u16)> = HashMap::new();
        let mut records: Vec<EntryRecord> = Vec::with_capacity(n);
        let mut key_recs: Vec<KeyRecord> = Vec::new();
        let mut keypool: Vec<u8> = Vec::new();
        let mut last_key: Option<(String, u32)> = None;
        let mut i = 0usize;
        while i < entries.len() {
            let key = &entries[i].key;
            let kind = entries[i].kind;
            let key_off = match &last_key {
                Some((pk, poff)) if pk == key => *poff,
                _ => {
                    if keypool.len() + key.len() > u32::MAX as usize {
                        return Err(PppyBuildError::Internal("键池超过 u32 上限".into()));
                    }
                    let off = keypool.len() as u32;
                    keypool.extend_from_slice(key.as_bytes());
                    last_key = Some((key.clone(), off));
                    off
                }
            };
            let start = records.len() as u32;
            let mut j = i;
            while j < entries.len() && entries[j].key == *key && entries[j].kind == kind {
                let e = &entries[j];
                let (str_off, str_len) = match intern.get(&*e.units) {
                    Some(v) => *v,
                    None => {
                        if pool.len() + e.units.len() > u32::MAX as usize / 2 {
                            return Err(PppyBuildError::Internal("字符串池超过 u32 上限".into()));
                        }
                        let off = pool.len() as u32;
                        let len = e.units.len() as u16;
                        pool.extend_from_slice(&e.units);
                        intern.insert(&e.units, (off, len));
                        (off, len)
                    }
                };
                records.push(EntryRecord {
                    str_off,
                    str_len,
                    flags: e.flags,
                    weight: e.weight,
                });
                j += 1;
            }
            let count = j - i;
            if count > usize::from(u16::MAX) {
                return Err(PppyBuildError::TooManyEntriesForKey {
                    key: key.clone(),
                    kind,
                    count,
                });
            }
            if key.len() > MAX_KEY_LEN {
                return Err(PppyBuildError::InvalidKey(key.clone()));
            }
            key_recs.push(KeyRecord {
                key_off,
                key_len: key.len() as u16,
                kind,
                entries_start: start,
                entries_count: count as u16,
                reserved: 0,
            });
            i = j;
        }
        if key_recs.len() > u32::MAX as usize {
            return Err(PppyBuildError::TooManyEntries);
        }

        // ---- meta（键升序）----
        let mut meta = self.meta.clone();
        meta.insert("entry_count".to_string(), n.to_string());
        meta.insert("key_count".to_string(), key_recs.len().to_string());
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
        if meta_bytes.len() > u32::MAX as usize {
            return Err(PppyBuildError::Internal("meta 超过 u32 上限".into()));
        }

        // ---- build_id：内容确定性哈希（FNV-1a 64 + splitmix64 收尾，非加密）----
        let build_id = {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            let mut eat = |bytes: &[u8]| {
                for &b in bytes {
                    h ^= u64::from(b);
                    h = h.wrapping_mul(0x0000_0100_0000_01b3);
                }
            };
            eat(b"PPPY");
            eat(&MAJOR.to_le_bytes());
            eat(&MINOR.to_le_bytes());
            eat(&(n as u32).to_le_bytes());
            eat(&(key_recs.len() as u32).to_le_bytes());
            for k in &key_recs {
                let kb = &keypool[k.key_off as usize..k.key_off as usize + usize::from(k.key_len)];
                eat(kb);
                eat(&[0u8]);
                eat(&k.kind.to_le_bytes());
                eat(&u32::from(k.entries_count).to_le_bytes());
            }
            for e in &entries {
                eat(&(e.units.len() as u32).to_le_bytes());
                for u in &*e.units {
                    eat(&u.to_le_bytes());
                }
                eat(&e.weight.to_le_bytes());
                eat(&e.flags.to_le_bytes());
            }
            eat(meta_bytes);
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
            h ^= h >> 33;
            h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            h ^= h >> 33;
            h
        };

        // ---- 组装：Header(64) → keys → entries → keypool → strings → meta（段起点 8 字节对齐）----
        let mut out: Vec<u8> = Vec::with_capacity(
            HEADER_SIZE
                + key_recs.len() * KEY_RECORD_SIZE
                + records.len() * ENTRY_SIZE
                + keypool.len()
                + pool.len() * 2
                + meta_bytes.len()
                + 64,
        );
        out.resize(HEADER_SIZE, 0);
        let keys_off = out.len() as u32;
        for r in &key_recs {
            out.extend_from_slice(&r.encode());
        }
        let entries_off = out.len() as u32;
        for r in &records {
            out.extend_from_slice(&r.encode());
        }
        let pad8 = |out: &mut Vec<u8>| {
            while !out.len().is_multiple_of(8) {
                out.push(0);
            }
        };
        pad8(&mut out);
        let keypool_off = out.len() as u32;
        out.extend_from_slice(&keypool);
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
            ("keys_off", keys_off),
            ("entries_off", entries_off),
            ("keypool_off", keypool_off),
            ("keypool_bytes", keypool.len() as u32),
            ("strings_off", strings_off),
            ("strings_bytes", strings_bytes),
            ("meta_off", meta_off),
            ("meta_bytes", meta_bytes_u32),
        ] {
            if v == u32::MAX {
                return Err(PppyBuildError::Internal(format!("{name} 超过 u32 上限")));
            }
        }
        let payload_crc32c = crc32c(&out[HEADER_OFFSET as usize..]);
        let header = PppyHeader {
            major: MAJOR,
            minor: MINOR,
            build_id,
            entry_count: n as u32,
            key_count: key_recs.len() as u32,
            keys_off,
            entries_off,
            strings_off,
            strings_bytes,
            keypool_off,
            keypool_bytes: keypool.len() as u32,
            meta_off,
            meta_bytes: meta_bytes_u32,
            payload_crc32c,
            reserved: 0,
        };
        out[..HEADER_SIZE].copy_from_slice(&header.encode());

        // 自检：产物必须能通过 reader 校验
        let hdr = validate_pppy(&out)
            .map_err(|e| PppyBuildError::Internal(format!("构建结果未通过校验: {e}")))?;
        debug_assert_eq!(hdr.entry_count, n as u32);

        let stats = PppyBuildStats {
            entry_count: n as u32,
            key_count: key_recs.len() as u32,
            unique_strings: intern.len(),
            strings_bytes,
            keypool_bytes: keypool.len() as u32,
            meta_bytes: meta_bytes_u32,
            build_id,
            payload_crc32c,
            file_bytes: out.len(),
            duplicates_merged: self.duplicates_merged,
        };
        Ok(PppyBuilt { bytes: out, stats })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini() -> PppyBuilder {
        let mut b = PppyBuilder::new();
        b.set_meta("source", "unit-test").unwrap();
        b.add(KIND_FULL, "ni'hao", "你好", 20728, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_FULL, "ni'hao", "你好", 20000, ENTRY_FLAG_WORD)
            .unwrap(); // 合并取高权重，计 1 次重复
        b.add(KIND_FULL, "xi'an", "西安", 5095, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_FULL, "xi'an", "西岸", 216, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_INITIAL, "nh", "你好", 20728, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_INITIAL, "an", "安南", 263, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_SINGLE, "an", "按", 25812, ENTRY_FLAG_CHAR)
            .unwrap();
        b.add(KIND_SINGLE, "an", "俺", 16897, ENTRY_FLAG_CHAR)
            .unwrap();
        b.add(KIND_SINGLE, "ni", "你", 973526, ENTRY_FLAG_CHAR)
            .unwrap();
        b.add(KIND_SINGLE, "n", "嗯", 1, ENTRY_FLAG_CHAR).unwrap();
        b
    }

    #[test]
    fn key_shape_rules() {
        assert!(key_shape_ok(b"a", KIND_SINGLE).is_ok());
        assert!(key_shape_ok(b"ni'hao", KIND_FULL).is_ok());
        assert!(key_shape_ok(b"nh", KIND_INITIAL).is_ok());
        assert!(key_shape_ok(b"nihao", KIND_FULL).is_err()); // 全拼须含 '
        assert!(key_shape_ok(b"n'h", KIND_INITIAL).is_err());
        assert!(key_shape_ok(b"n'h", KIND_SINGLE).is_err());
        assert!(key_shape_ok(b"'a", KIND_FULL).is_err());
        assert!(key_shape_ok(b"a'", KIND_FULL).is_err());
        assert!(key_shape_ok(b"a''b", KIND_FULL).is_err());
        assert!(key_shape_ok(b"", KIND_SINGLE).is_err());
        assert!(key_shape_ok(b"A", KIND_SINGLE).is_err());
        assert!(key_shape_ok(b"a1", KIND_SINGLE).is_err());
        assert!(key_shape_ok(b"a", 0).is_err());
        assert!(key_shape_ok(b"a", 4).is_err());
        let long = vec![b'a'; MAX_KEY_LEN + 1];
        assert!(key_shape_ok(&long, KIND_SINGLE).is_err());
        assert!(key_shape_ok(&long[..MAX_KEY_LEN], KIND_SINGLE).is_ok());
    }

    #[test]
    fn header_roundtrip_all_fields() {
        let h = PppyHeader {
            major: 1,
            minor: 2,
            build_id: 0x1122_3344_5566_7788,
            entry_count: 9,
            key_count: 8,
            keys_off: 0x40,
            entries_off: 0x100,
            strings_off: 0x200,
            strings_bytes: 0x20,
            keypool_off: 0x300,
            keypool_bytes: 0x40,
            meta_off: 0x400,
            meta_bytes: 0x50,
            payload_crc32c: 0xDEAD_BEEF,
            reserved: 0,
        };
        let b = h.encode();
        assert_eq!(b.len(), 64);
        assert_eq!(&b[..4], b"PPPY");
        assert_eq!(PppyHeader::decode(&b), h);
    }

    #[test]
    fn mini_build_and_queries() {
        let b = mini();
        assert_eq!(b.len(), 9);
        let built = b.build().unwrap();
        assert_eq!(built.stats.entry_count, 9);
        assert_eq!(built.stats.key_count, 7); // an×2(nh?不) → an(kind2),an(kind3),n,nh,ni,ni'hao,xi'an
        assert_eq!(built.stats.duplicates_merged, 1);
        assert_eq!(built.stats.unique_strings, 8); // 你好 西安 西岸 安南 按 俺 你 嗯
        let d = PppyDict::from_vec(built.bytes.clone()).unwrap();
        assert_eq!(d.header().major, 1);
        assert_eq!(d.header().minor, 0);
        assert_eq!(d.header().reserved, 0);
        assert_eq!(d.header().payload_crc32c, crc32c(&built.bytes[0x40..]));

        // 精确：同键不同 kind 互不干扰（"an" kind2 vs kind3）
        let h_full = d.exact_hits("ni'hao", KIND_FULL, 10);
        assert_eq!(h_full.len(), 1);
        assert_eq!(h_full[0].text, "你好");
        assert_eq!(h_full[0].weight, 20728);
        assert_eq!(h_full[0].kind, KIND_FULL);
        assert_eq!(h_full[0].flags, ENTRY_FLAG_WORD);
        let h_init = d.exact_hits("an", KIND_INITIAL, 10);
        assert_eq!(h_init[0].text, "安南");
        assert_eq!(h_init[0].kind, KIND_INITIAL);
        let h_single = d.exact_hits("an", KIND_SINGLE, 10);
        assert_eq!(
            h_single.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
            vec!["按", "俺"]
        );
        assert!(h_single.iter().all(|h| h.kind == KIND_SINGLE));
        assert!(d.exact_hits("ni'hao", KIND_INITIAL, 10).is_empty());
        assert!(d.exact_hits("nope", KIND_INITIAL, 10).is_empty());
        assert_eq!(d.exact_hits("ni'hao", KIND_FULL, 0).len(), 0);
        // 同键双条目按 weight 降序
        let xi = d.exact_hits("xi'an", KIND_FULL, 10);
        assert_eq!(
            xi.iter()
                .map(|h| (h.text.as_str(), h.weight))
                .collect::<Vec<_>>(),
            vec![("西安", 5095), ("西岸", 216)]
        );
        // limit 截断
        assert_eq!(d.exact_hits("xi'an", KIND_FULL, 1)[0].text, "西安");

        // 前缀：kind=3 前缀 "n" 命中 "n" 与 "ni"，合并按权重
        let p = d.prefix_hits("n", KIND_SINGLE, 10);
        assert_eq!(
            p.iter()
                .map(|h| (h.text.as_str(), h.key.as_str()))
                .collect::<Vec<_>>(),
            vec![("你", "ni"), ("嗯", "n")]
        );
        // 前缀：kind=2 前缀 "a" 仅命中 "an"（不串到 kind=3 的同名键）
        let pa = d.prefix_hits("a", KIND_INITIAL, 10);
        assert_eq!(pa.len(), 1);
        assert_eq!(pa[0].text, "安南");
        assert_eq!(pa[0].key, "an");
        assert_eq!(pa[0].kind, KIND_INITIAL);
        // 前缀：kind=1 前缀 "ni'" 命中 "ni'hao"
        let pf = d.prefix_hits("ni'", KIND_FULL, 10);
        assert_eq!(pf[0].text, "你好");
        // prefix_keys cap
        assert_eq!(d.prefix_keys("z", KIND_FULL, 10).len(), 0);
        assert_eq!(d.prefix_keys("", KIND_FULL, 10).len(), 0);
    }

    #[test]
    fn empty_dictionary_roundtrip() {
        let mut b = PppyBuilder::new();
        b.set_meta("source", "empty-test").unwrap();
        assert!(b.is_empty());
        let built = b.build().unwrap();
        assert_eq!(built.stats.entry_count, 0);
        assert_eq!(built.stats.key_count, 0);
        assert_eq!(built.stats.strings_bytes, 0);
        assert_eq!(built.stats.keypool_bytes, 0);
        let d = PppyDict::from_vec(built.bytes.clone()).unwrap_or_else(|e| panic!("{e}"));
        assert!(d.meta().contains("source=empty-test\n"));
        assert!(d.meta().contains("entry_count=0\n"));
        assert!(d.meta().contains("key_count=0\n"));
        assert!(d.exact_hits("ni'hao", KIND_FULL, 10).is_empty());
        assert!(d.prefix_hits("ni", KIND_INITIAL, 10).is_empty());
        assert!(d.prefix_keys("a", KIND_SINGLE, 10).is_empty());
        assert_eq!(d.find_key("a", KIND_SINGLE), None);
        assert_eq!(d.exact_range("a", KIND_SINGLE), None);
        assert_eq!(d.entry(0), None);
        assert_eq!(d.key_record(0), None);
        // 空库仅比 64B Header + meta 略大
        assert!(built.bytes.len() < 200);
        // 确定性
        let built2 = b.build().unwrap();
        assert_eq!(built.bytes, built2.bytes);
        assert_eq!(built.stats, built2.stats);
    }

    #[test]
    fn builder_rejects_bad_input() {
        let mut b = PppyBuilder::new();
        assert_eq!(
            b.add(0, "a", "你", 1, 0),
            Err(PppyBuildError::InvalidKind(0))
        );
        assert_eq!(
            b.add(4, "a", "你", 1, 0),
            Err(PppyBuildError::InvalidKind(4))
        );
        assert_eq!(
            b.add(KIND_SINGLE, "", "你", 1, 0),
            Err(PppyBuildError::EmptyKey)
        );
        assert!(matches!(
            b.add(KIND_FULL, "nihao", "你好", 1, 0),
            Err(PppyBuildError::InvalidKey(_))
        ));
        assert!(matches!(
            b.add(KIND_SINGLE, "N", "你", 1, 0),
            Err(PppyBuildError::InvalidKey(_))
        ));
        assert_eq!(
            b.add(KIND_SINGLE, "ni", "", 1, 0),
            Err(PppyBuildError::InvalidText("空文本"))
        );
        assert!(matches!(
            b.add(KIND_SINGLE, "ni", "你 好", 1, 0),
            Err(PppyBuildError::InvalidText(_))
        ));
        assert_eq!(
            b.add(KIND_SINGLE, "ni", "你", 1, 0x8000),
            Err(PppyBuildError::BadFlags(0x8000))
        );
        let long = "字".repeat(MAX_TEXT_UNITS + 1);
        assert_eq!(
            b.add(KIND_SINGLE, "ni", &long, 1, 0),
            Err(PppyBuildError::TextTooLong { units: 33 })
        );
        assert!(b.set_meta("", "x").is_err());
        assert!(b.set_meta("a b", "x").is_err());
        assert!(b.set_meta("ok", "x\ny").is_err());
        assert!(b.is_empty());
    }

    #[test]
    fn dedup_equal_weight_merges_flags_and_keeps_higher() {
        let mut b = PppyBuilder::new();
        b.add(KIND_SINGLE, "ni", "你", 10, ENTRY_FLAG_WORD).unwrap();
        b.add(KIND_SINGLE, "ni", "你", 10, ENTRY_FLAG_CHAR).unwrap();
        b.add(KIND_SINGLE, "ni", "你", 5, 0).unwrap(); // 低权重不覆盖
        let built = b.build().unwrap();
        assert_eq!(built.stats.duplicates_merged, 2);
        let d = PppyDict::from_vec(built.bytes).unwrap();
        let h = d.exact_hits("ni", KIND_SINGLE, 5);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].weight, 10);
        assert_eq!(h[0].flags, ENTRY_FLAG_WORD | ENTRY_FLAG_CHAR);
    }
}
