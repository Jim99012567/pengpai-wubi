//! 用户词库与学习（T1.9，开发文档 §5.5 / §6.2 用户层）。
//!
//! # 数据模型
//!
//! 每条用户词条 [`UserEntry`] = `(text, wubi_code, pinyin_key, weight, flags, updated_at)`：
//! - 身份键 `(text, wubi_code)`（`wubi_code` 可空；同文本不同码是两条独立词条，与 `ppwb`
//!   `(code, text)` 去重口径一致；学习/合并按身份键进行）；
//! - `weight` 1..=65535（选中一次 +1；`0` 仅用于墓碑）；`updated_at` Unix 秒；
//! - `flags` 见 `USER_FLAG_*`：来源（手动/自动造词/拼音学习/导入）、是否自动编码、是否仅拼音。
//!
//! # 文件（目录 `%APPDATA%\PengPaiWubi\user\`）
//!
//! - `user.ppjb`（追加日志，权威源）：16 字节 Header（`PPJB` + major/minor + header_size +
//!   CRC32C）+ 追加记录（`len u32` + payload + `crc32c(payload) u32`，payload 固定前缀见
//!   [`JournalRecord::decode`]）。每条记录含 `seq`（序号）、`updated_at`、`op`（upsert/tombstone）、
//!   `flags/weight/wubi_code/pinyin_key/text`。截断尾部/坏 CRC/垃圾尾字节在 [`parse_journal`]
//!   中丢弃（`valid_len` 之前的记录仍有效），下次写入前截断修复。
//! - `user.ppwb`（重建式快照）：标准 `ppwb` v1，仅收录「active + 非 PINYIN_ONLY + 五笔码非空」
//!   的词条；`flags` 映射：多字词 → `ENTRY_FLAG_PHRASE`，`USER_FLAG_AUTO_CODED` → `ENTRY_FLAG_AUTO`；
//!   `weight` = 用户权重；`extra` = `updated_at` 低 32 位。Meta：`source=user`、
//!   `user.schema=1`、`user.revision=<max seq>`、`user.active=<active 词条数>`、
//!   `user.tombstones=<墓碑数>`、`entry_count=<ppwb 条目数>`。快照可从日志完整重建；
//!   日志 Header 损坏/缺失时回退读 `user.ppwb`（五笔词条可恢复，拼音键按单字主音重建，墓碑丢失）。
//!
//! # 并发 / 落盘
//!
//! - 所有磁盘写与变更都先取 `user.lock` 的独占文件锁（`std::fs::File::try_lock`，重试
//!   [`LOCK_TIMEOUT_MS`] 毫秒），锁内先比较 `(mtime, len)` 重新载入并合并其他进程的改动，
//!   再追加日志/写快照；合并规则：同身份键取较大 `(updated_at, seq)`（后写者胜，墓碑同样参与）。
//! - 每次写操作（learn/upsert/delete）先追加一条日志（代价小、崩溃可恢复）；`user.ppwb` 重建与
//!   日志压缩按 [`THROTTLE_OPS`]=20 条 或 [`THROTTLE_INTERVAL_SECS`]=5 秒 节流（[`UserStore::needs_flush`]
//!   / [`UserStore::maybe_flush`]，由调用方工作线程驱动，不常驻线程）。
//! - 快照/压缩日志均写 `<name>.tmp` 后 `fs::rename` 原子替换；墓碑在 v1 永久保留（压缩日志时保留，
//!   防止旧进程/旧快照把已删词写回）。
//! - 写入顺序：先 `user.ppwb` 后 `user.ppjb`；任一时刻崩溃，日志仍含完整状态（或旧日志重放得到同状态）。

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub use pp_core::UserWubiHit;
use pp_core::{
    user_bonus, AutoPhraseRequest, CandidateBoost, LearnRequest, LexiconError, LexiconPinyin,
    PinyinChars, PinyinHit, PinyinLookup, UserLexicon, WordState, PY_FLAG_CHAR, PY_FLAG_WORD,
    PY_KIND_FULL, PY_KIND_INITIAL, PY_KIND_SINGLE, RECENCY_BONUS_RECENT, USER_WEIGHT_CAP,
    USER_WEIGHT_FACTOR,
};

use crate::crc32c::crc32c;
use crate::ppwb::{
    slot_code, validate_ppwb, BuildError, Entry, PpwbBuilder, PpwbBuilt, PpwbView, ENTRY_FLAG_AUTO,
    ENTRY_FLAG_PHRASE, ENTRY_FLAG_PINYIN_ONLY, MAX_TEXT_UNITS, SLOT_COUNT,
};

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 追加日志文件名。
pub const JOURNAL_FILE: &str = "user.ppjb";
/// 重建式快照文件名。
pub const SNAPSHOT_FILE: &str = "user.ppwb";
/// 互斥锁文件名。
pub const LOCK_FILE: &str = "user.lock";

/// 日志魔数。
pub const JOURNAL_MAGIC: [u8; 4] = *b"PPJB";
/// 日志主版本。
pub const JOURNAL_MAJOR: u16 = 1;
/// 日志次版本。
pub const JOURNAL_MINOR: u16 = 0;
/// 日志 Header 长度。
pub const JOURNAL_HEADER_SIZE: usize = 16;
/// 记录 payload 固定前缀长度（seq+updated_at+op+flags+weight+wl+pl+tu）。
pub const JOURNAL_PAYLOAD_MIN: usize = 27;
/// 记录 payload 上限（27+4+64+64=159，留余量）。
pub const JOURNAL_MAX_PAYLOAD: usize = 256;
/// 拼音键最大字节数（与 `pppy` 键上限一致）。
pub const MAX_PINYIN_KEY_LEN: usize = 64;

/// 操作类型：新增/更新（active）。
pub const OP_UPSERT: u8 = 1;
/// 操作类型：删除墓碑（deleted）。
pub const OP_TOMBSTONE: u8 = 2;

/// 词条来源：手动造词/造词面板/手动导入。
pub const USER_FLAG_MANUAL: u16 = 1 << 0;
/// 词条来源：自动造词（T1.11）。
pub const USER_FLAG_AUTO_PHRASE: u16 = 1 << 1;
/// 词条来源：选择拼音/混输候选学习。
pub const USER_FLAG_PINYIN_LEARN: u16 = 1 << 2;
/// 五笔码为自动编码。
pub const USER_FLAG_AUTO_CODED: u16 = 1 << 3;
/// 仅拼音词（不进入五笔索引；五笔码必须为空）。
pub const USER_FLAG_PINYIN_ONLY: u16 = 1 << 4;
/// 外部导入（T1.10 文本导入）。
pub const USER_FLAG_IMPORTED: u16 = 1 << 5;
/// 自动选词学习（五笔/混输选词；可被容量淘汰，不等同于手工造词 MANUAL）。
pub const USER_FLAG_LEARNED: u16 = 1 << 6;
/// 合法 flags 掩码。
pub const USER_FLAG_MASK: u16 = USER_FLAG_MANUAL
    | USER_FLAG_AUTO_PHRASE
    | USER_FLAG_PINYIN_LEARN
    | USER_FLAG_AUTO_CODED
    | USER_FLAG_PINYIN_ONLY
    | USER_FLAG_IMPORTED
    | USER_FLAG_LEARNED;

/// 用户权重上限（与 `pp_core::user_boost::USER_WEIGHT_CAP` 一致）。
pub const USER_WEIGHT_MAX: u32 = 65_535;

/// 自动学习词条的 active 容量上限（T4.5 长稳调优）：随机/长期输入下用户词库不再无界增长
/// （8h soak 实测无上限时 388 万键新增 ~2.2 万词、快照 4.2 MB、私有内存 +4.6 MB 且落盘峰值抖动）。
///
/// 达到上限后，每次经 [`UserStore::learn_selection`] 新增词条前淘汰一条最低价值词条
/// （仅自动学习词条：权重升序 → `updated_at` 升序 → 文本 UTF-16 → 码字节序；手动/导入/自动造词
/// 词条受保护，无自动学习词条可淘汰时允许暂时超限）。淘汰仅从内存 `slots` 移除，
/// 下一次 `flush` 的快照与压缩日志即不再包含它（不写墓碑：与显式删除不同，淘汰词条在
/// 落盘前崩溃/其它进程旧快照下可能短暂回归，随后继续按容量淘汰）。
pub const MAX_USER_ENTRIES: usize = 8192;
/// 落盘节流：累计写操作条数阈值。
pub const THROTTLE_OPS: u32 = 20;
/// 落盘节流：距上次刷新的时间阈值（秒）。
pub const THROTTLE_INTERVAL_SECS: u64 = 5;
/// 获取文件锁的最长等待（毫秒）。
pub const LOCK_TIMEOUT_MS: u64 = 3_000;
/// 获取文件锁的重试间隔（毫秒）。
pub const LOCK_RETRY_MS: u64 = 2;

/// 快照 meta 键（用户层扩展）。
pub const META_SCHEMA: &str = "user.schema";
pub const META_REVISION: &str = "user.revision";
pub const META_ACTIVE: &str = "user.active";
pub const META_TOMBSTONES: &str = "user.tombstones";

// ---------------------------------------------------------------------------
// 错误与校验
// ---------------------------------------------------------------------------

/// 用户词库错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserError {
    Io(String),
    BadHeader(String),
    BadRecord(String),
    LockTimeout,
    InvalidArgument(String),
    Build(String),
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UserError::Io(e) => write!(f, "IO 错误: {e}"),
            UserError::BadHeader(e) => write!(f, "日志 Header 非法: {e}"),
            UserError::BadRecord(e) => write!(f, "日志记录非法: {e}"),
            UserError::LockTimeout => write!(f, "获取 user.lock 超时"),
            UserError::InvalidArgument(e) => write!(f, "参数非法: {e}"),
            UserError::Build(e) => write!(f, "构建/校验失败: {e}"),
        }
    }
}

impl std::error::Error for UserError {}

impl From<io::Error> for UserError {
    fn from(e: io::Error) -> Self {
        UserError::Io(e.to_string())
    }
}

impl From<BuildError> for UserError {
    fn from(e: BuildError) -> Self {
        UserError::Build(e.to_string())
    }
}

fn invalid(msg: impl Into<String>) -> UserError {
    UserError::InvalidArgument(msg.into())
}

fn bad_record(msg: impl Into<String>) -> UserError {
    UserError::BadRecord(msg.into())
}

/// 校验词条文本（1–32 个 UTF-16 单元，不含控制/空白字符；与 `ppwb` 规则一致）。
pub fn validate_user_text(text: &str) -> Result<(), UserError> {
    if text.is_empty() {
        return Err(invalid("文本为空"));
    }
    let mut units = 0usize;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            return Err(invalid("文本含控制或空白字符"));
        }
        units += ch.len_utf16();
    }
    if units > MAX_TEXT_UNITS {
        return Err(invalid(format!("文本超过 {MAX_TEXT_UNITS} 个 UTF-16 单元")));
    }
    Ok(())
}

/// 校验五笔码：空串（无码）或 1–4 位小写 `a`–`z`。
pub fn validate_wubi_code(code: &str) -> Result<(), UserError> {
    if code.is_empty() {
        return Ok(());
    }
    if code.len() > 4 || !code.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(invalid(format!("五笔码须为 1–4 位 a–z: {code:?}")));
    }
    Ok(())
}

/// 校验拼音键：空串（无拼音）或 1–64 字节 `a`–`z`/`'`（`'` 不首尾、不连续）。
pub fn validate_pinyin_key(key: &str) -> Result<(), UserError> {
    if key.is_empty() {
        return Ok(());
    }
    if key.len() > MAX_PINYIN_KEY_LEN {
        return Err(invalid(format!("拼音键超过 {MAX_PINYIN_KEY_LEN} 字节")));
    }
    let b = key.as_bytes();
    if !b.iter().all(|&c| c.is_ascii_lowercase() || c == b'\'') {
        return Err(invalid(format!("拼音键只能含 a–z 与 ': {key:?}")));
    }
    if b[0] == b'\'' || b[b.len() - 1] == b'\'' || key.contains("''") {
        return Err(invalid(format!("拼音键含非法分隔符: {key:?}")));
    }
    Ok(())
}

fn validate_fields_raw(text: &str, code: &str, pinyin: &str, flags: u16) -> Result<(), String> {
    validate_user_text(text).map_err(|e| e.to_string())?;
    validate_wubi_code(code).map_err(|e| e.to_string())?;
    validate_pinyin_key(pinyin).map_err(|e| e.to_string())?;
    if flags & !USER_FLAG_MASK != 0 {
        return Err(format!("flags 含保留位: 0x{flags:04X}"));
    }
    if flags & USER_FLAG_PINYIN_ONLY != 0 && !code.is_empty() {
        return Err("仅拼音词（PINYIN_ONLY）不能带五笔码".to_string());
    }
    Ok(())
}

fn validate_fields(text: &str, code: &str, pinyin: &str, flags: u16) -> Result<(), UserError> {
    validate_fields_raw(text, code, pinyin, flags).map_err(UserError::InvalidArgument)
}

// ---------------------------------------------------------------------------
// 字节读写小工具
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

// ---------------------------------------------------------------------------
// 日志 Header / 记录 / 解析
// ---------------------------------------------------------------------------

/// `user.ppjb` Header（16 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalHeader {
    pub major: u16,
    pub minor: u16,
    pub header_size: u32,
}

/// 编码日志 Header（`PPJB` + major/minor/header_size + CRC32C[0..12]）。
pub fn encode_journal_header() -> [u8; JOURNAL_HEADER_SIZE] {
    let mut b = [0u8; JOURNAL_HEADER_SIZE];
    b[0..4].copy_from_slice(&JOURNAL_MAGIC);
    b[4..6].copy_from_slice(&JOURNAL_MAJOR.to_le_bytes());
    b[6..8].copy_from_slice(&JOURNAL_MINOR.to_le_bytes());
    b[8..12].copy_from_slice(&(JOURNAL_HEADER_SIZE as u32).to_le_bytes());
    let crc = crc32c(&b[0..12]);
    b[12..16].copy_from_slice(&crc.to_le_bytes());
    b
}

/// 解码并校验日志 Header；魔数/版本/长度/CRC 任一不符返回 `Err`。
pub fn decode_journal_header(data: &[u8]) -> Result<JournalHeader, UserError> {
    if data.len() < JOURNAL_HEADER_SIZE {
        return Err(UserError::BadHeader(format!(
            "日志过短: {} < {JOURNAL_HEADER_SIZE}",
            data.len()
        )));
    }
    if data[0..4] != JOURNAL_MAGIC {
        return Err(UserError::BadHeader("魔数不是 PPJB".to_string()));
    }
    let major = rd_u16(data, 4);
    let minor = rd_u16(data, 6);
    let header_size = rd_u32(data, 8);
    let stored_crc = rd_u32(data, 12);
    let computed = crc32c(&data[0..12]);
    if stored_crc != computed {
        return Err(UserError::BadHeader(format!(
            "Header CRC32C 不符: 存 0x{stored_crc:08X} / 算 0x{computed:08X}"
        )));
    }
    if major != JOURNAL_MAJOR {
        return Err(UserError::BadHeader(format!(
            "不支持的版本 {major}.{minor}"
        )));
    }
    if header_size as usize != JOURNAL_HEADER_SIZE {
        return Err(UserError::BadHeader(format!(
            "header_size={header_size}（应为 {JOURNAL_HEADER_SIZE}）"
        )));
    }
    Ok(JournalHeader {
        major,
        minor,
        header_size,
    })
}

/// 一条追加日志记录（完整词条状态或墓碑）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRecord {
    /// 全局单调序号（新操作 = 当前 max_seq + 1；压缩保留各词条最新记录的 seq）。
    pub seq: u64,
    /// 最后更新时间（Unix 秒）。
    pub updated_at: u64,
    /// [`OP_UPSERT`] 或 [`OP_TOMBSTONE`]。
    pub op: u8,
    /// `USER_FLAG_*`（墓碑为 0）。
    pub flags: u16,
    /// 用户权重（upsert 1..=65535；墓碑 0）。
    pub weight: u32,
    /// 五笔码（空串=无）。
    pub wubi_code: String,
    /// 拼音键（空串=无；墓碑为空）。
    pub pinyin_key: String,
    /// 词条文本。
    pub text: String,
}

impl JournalRecord {
    /// 构造 upsert 记录。
    #[allow(clippy::too_many_arguments)]
    pub fn upsert(
        seq: u64,
        updated_at: u64,
        flags: u16,
        weight: u32,
        wubi_code: &str,
        pinyin_key: &str,
        text: &str,
    ) -> Self {
        Self {
            seq,
            updated_at,
            op: OP_UPSERT,
            flags,
            weight,
            wubi_code: wubi_code.to_string(),
            pinyin_key: pinyin_key.to_string(),
            text: text.to_string(),
        }
    }

    /// 构造墓碑记录。
    pub fn tombstone(seq: u64, updated_at: u64, wubi_code: &str, text: &str) -> Self {
        Self {
            seq,
            updated_at,
            op: OP_TOMBSTONE,
            flags: 0,
            weight: 0,
            wubi_code: wubi_code.to_string(),
            pinyin_key: String::new(),
            text: text.to_string(),
        }
    }

    /// 是否为墓碑。
    pub fn is_tombstone(&self) -> bool {
        self.op == OP_TOMBSTONE
    }

    /// 校验字段（记录级规则：op/weight/flags/文本/码/拼音键）。
    pub fn validate(&self) -> Result<(), UserError> {
        let fail = |msg: String| Err(bad_record(msg));
        match self.op {
            OP_UPSERT => {
                if self.weight == 0 || self.weight > USER_WEIGHT_MAX {
                    return fail(format!("upsert 权重越界: {}", self.weight));
                }
            }
            OP_TOMBSTONE => {
                if self.weight != 0 {
                    return fail(format!("墓碑权重须为 0: {}", self.weight));
                }
                if self.flags != 0 {
                    return fail(format!("墓碑 flags 须为 0: 0x{:04X}", self.flags));
                }
                if !self.pinyin_key.is_empty() {
                    return fail("墓碑 pinyin_key 须为空".to_string());
                }
            }
            other => return fail(format!("未知操作类型: {other}")),
        }
        if let Err(e) =
            validate_fields_raw(&self.text, &self.wubi_code, &self.pinyin_key, self.flags)
        {
            return fail(e);
        }
        Ok(())
    }

    /// 编码为一条完整日志记录：`len u32` + payload + `crc32c(payload) u32`。
    ///
    /// payload 布局（小端）：
    /// `seq u64 @0 | updated_at u64 @8 | op u8 @16 | flags u16 @17 | weight u32 @19 |
    ///  wubi_len u8 @23 | pinyin_len u8 @24 | text_units u16 @25 | wubi bytes |
    ///  pinyin bytes | text UTF-16LE units`。
    pub fn encode(&self) -> Result<Vec<u8>, UserError> {
        self.validate()?;
        let wl = self.wubi_code.len();
        let pl = self.pinyin_key.len();
        let units: Vec<u16> = self.text.encode_utf16().collect();
        let payload_len = JOURNAL_PAYLOAD_MIN + wl + pl + units.len() * 2;
        if payload_len > JOURNAL_MAX_PAYLOAD {
            return Err(bad_record(format!("记录载荷过长: {payload_len}")));
        }
        let mut payload = Vec::with_capacity(payload_len);
        payload.extend_from_slice(&self.seq.to_le_bytes());
        payload.extend_from_slice(&self.updated_at.to_le_bytes());
        payload.push(self.op);
        payload.extend_from_slice(&self.flags.to_le_bytes());
        payload.extend_from_slice(&self.weight.to_le_bytes());
        payload.push(wl as u8);
        payload.push(pl as u8);
        payload.extend_from_slice(&(units.len() as u16).to_le_bytes());
        payload.extend_from_slice(self.wubi_code.as_bytes());
        payload.extend_from_slice(self.pinyin_key.as_bytes());
        for u in &units {
            payload.extend_from_slice(&u.to_le_bytes());
        }
        let mut out = Vec::with_capacity(4 + payload_len + 4);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        out.extend_from_slice(&crc32c(&payload).to_le_bytes());
        Ok(out)
    }

    /// 从 payload（不含 `len`/CRC）解码并校验。
    pub fn decode(payload: &[u8]) -> Result<Self, UserError> {
        if payload.len() < JOURNAL_PAYLOAD_MIN {
            return Err(bad_record(format!("载荷过短: {}", payload.len())));
        }
        let seq = rd_u64(payload, 0);
        let updated_at = rd_u64(payload, 8);
        let op = payload[16];
        let flags = rd_u16(payload, 17);
        let weight = rd_u32(payload, 19);
        let wl = payload[23] as usize;
        let pl = payload[24] as usize;
        let tu = rd_u16(payload, 25) as usize;
        if wl > 4 || pl > MAX_PINYIN_KEY_LEN || tu == 0 || tu > MAX_TEXT_UNITS {
            return Err(bad_record(format!("字段长度越界: wl={wl} pl={pl} tu={tu}")));
        }
        let need = JOURNAL_PAYLOAD_MIN + wl + pl + tu * 2;
        if payload.len() != need {
            return Err(bad_record(format!(
                "载荷长度不符: 实际 {} 期望 {need}",
                payload.len()
            )));
        }
        let mut off = JOURNAL_PAYLOAD_MIN;
        let wubi_code = std::str::from_utf8(&payload[off..off + wl])
            .map_err(|_| bad_record("五笔码不是合法 UTF-8"))?
            .to_string();
        off += wl;
        let pinyin_key = std::str::from_utf8(&payload[off..off + pl])
            .map_err(|_| bad_record("拼音键不是合法 UTF-8"))?
            .to_string();
        off += pl;
        let mut units = Vec::with_capacity(tu);
        for i in 0..tu {
            units.push(rd_u16(payload, off + i * 2));
        }
        let text = String::from_utf16(&units).map_err(|_| bad_record("文本不是合法 UTF-16"))?;
        let rec = JournalRecord {
            seq,
            updated_at,
            op,
            flags,
            weight,
            wubi_code,
            pinyin_key,
            text,
        };
        rec.validate()?;
        Ok(rec)
    }
}

/// `parse_journal` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJournal {
    pub header: JournalHeader,
    /// 有效前缀内的全部记录（按文件顺序）。
    pub records: Vec<JournalRecord>,
    /// 有效前缀字节数（`JOURNAL_HEADER_SIZE + Σ record`）。
    pub valid_len: usize,
    /// 有效前缀之后被丢弃的尾部字节数（0=文件完整；>0=截断/坏 CRC/垃圾）。
    pub tail_bytes: usize,
}

/// 解析日志：Header 非法直接 `Err`；记录流在首个「长度越界/越界截断/CRC 不符/解码失败」处停止，
/// 之后的字节计入 `tail_bytes`（崩溃恢复：有效前缀仍可用）。
pub fn parse_journal(data: &[u8]) -> Result<ParsedJournal, UserError> {
    let header = decode_journal_header(data)?;
    let mut records = Vec::new();
    let mut pos = JOURNAL_HEADER_SIZE;
    while data.len().saturating_sub(pos) >= 4 {
        let len = rd_u32(data, pos) as usize;
        if !(JOURNAL_PAYLOAD_MIN..=JOURNAL_MAX_PAYLOAD).contains(&len) {
            break;
        }
        let payload_start = pos + 4;
        let Some(payload_end) = payload_start.checked_add(len) else {
            break;
        };
        let Some(rec_end) = payload_end.checked_add(4) else {
            break;
        };
        if rec_end > data.len() {
            break;
        }
        let payload = &data[payload_start..payload_end];
        let stored_crc = rd_u32(data, payload_end);
        if crc32c(payload) != stored_crc {
            break;
        }
        match JournalRecord::decode(payload) {
            Ok(rec) => records.push(rec),
            Err(_) => break,
        }
        pos = rec_end;
    }
    Ok(ParsedJournal {
        header,
        records,
        valid_len: pos,
        tail_bytes: data.len() - pos,
    })
}

// ---------------------------------------------------------------------------
// 词条与内存槽
// ---------------------------------------------------------------------------

/// 用户词条（对外只含 active 语义；墓碑通过 [`UserStore::tombstones`] 查看，`weight=0`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEntry {
    pub text: String,
    pub wubi_code: String,
    pub pinyin_key: String,
    pub weight: u32,
    pub flags: u16,
    pub updated_at: u64,
}

impl UserEntry {
    /// 是否标记为仅拼音（不进入五笔索引）。
    pub fn is_pinyin_only(&self) -> bool {
        self.flags & USER_FLAG_PINYIN_ONLY != 0
    }

    /// 按本词条文本与 `pinyin_key` 推导可匹配的拼音键（`(kind, key)`）：
    /// - 单字：`kind=3`（单字音节键）= `pinyin_key`；
    /// - 多字且 `pinyin_key` 含 `'`（规范全拼键，如 `ni'hao`）：`kind=1` 全拼键 + `kind=2` 简拼键
    ///   （各音节首字母连写，如 `nh`）；
    /// - 多字且 `pinyin_key` 不含 `'`：视为简拼键（`kind=2`）。
    pub fn pinyin_keys(&self) -> Vec<(u16, String)> {
        if self.pinyin_key.is_empty() {
            return Vec::new();
        }
        let n = self.text.chars().count();
        if n == 1 {
            return vec![(PY_KIND_SINGLE, self.pinyin_key.clone())];
        }
        if self.pinyin_key.contains('\'') {
            let full = self.pinyin_key.clone();
            let mut initial = String::new();
            for seg in full.split('\'') {
                if let Some(b) = seg.bytes().next() {
                    initial.push(b as char);
                }
            }
            let mut out = vec![(PY_KIND_FULL, full)];
            if !initial.is_empty() {
                out.push((PY_KIND_INITIAL, initial));
            }
            out
        } else {
            vec![(PY_KIND_INITIAL, self.pinyin_key.clone())]
        }
    }
}

type EntryKey = (String, String); // (text, wubi_code)
/// 文本 → 同文本 active 词条的 `(weight, updated_at)` 列表（加成缓存）。
type BonusMap = HashMap<String, Vec<(u32, u64)>>;

/// 用户层派生拼音索引行（`(kind, key)` 升序；查询时在命中子集上按权重/时间/文本/键排序）。
#[derive(Debug, Clone)]
struct DerivedPinyinRow {
    kind: u16,
    key: String,
    text: String,
    weight: u32,
    updated_at: u64,
    is_char: bool,
    /// 所属词条身份（`UserEntry::wubi_code`；增量删除时区分同文本不同码的槽位）。
    code: String,
}

/// 用户层派生五笔索引行（`code` 字节序升序）。
#[derive(Debug, Clone)]
struct DerivedWubiRow {
    code: String,
    text: String,
    pinyin_key: String,
    weight: u32,
    flags: u16,
    updated_at: u64,
}

/// 用户层查询索引（T1.12：避免每次查询遍历全部词条并逐条派生拼音键）。
#[derive(Debug, Default)]
struct QueryIndex {
    pinyin: Vec<DerivedPinyinRow>,
    wubi: Vec<DerivedWubiRow>,
}

impl QueryIndex {
    fn pinyin_cmp(a: &DerivedPinyinRow, b: &DerivedPinyinRow) -> Ordering {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.key.as_bytes().cmp(b.key.as_bytes()))
            .then_with(|| b.weight.cmp(&a.weight))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| cmp_text_utf16(&a.text, &b.text))
    }

    fn wubi_cmp(a: &DerivedWubiRow, b: &DerivedWubiRow) -> Ordering {
        a.code
            .as_bytes()
            .cmp(b.code.as_bytes())
            .then_with(|| cmp_text_utf16(&a.text, &b.text))
    }

    fn remove_slot_rows(&mut self, e: &UserEntry) {
        self.pinyin
            .retain(|r| !(r.text == e.text && r.code == e.wubi_code));
        self.wubi
            .retain(|r| !(r.text == e.text && r.code == e.wubi_code));
    }

    fn insert_slot_rows(&mut self, e: &UserEntry) {
        let is_char = e.text.chars().count() == 1;
        for (kind, key) in e.pinyin_keys() {
            let row = DerivedPinyinRow {
                kind,
                key,
                text: e.text.clone(),
                weight: e.weight,
                updated_at: e.updated_at,
                is_char,
                code: e.wubi_code.clone(),
            };
            let pos = self
                .pinyin
                .partition_point(|r| Self::pinyin_cmp(r, &row) == Ordering::Less);
            self.pinyin.insert(pos, row);
        }
        if !e.is_pinyin_only() && !e.wubi_code.is_empty() {
            let row = DerivedWubiRow {
                code: e.wubi_code.clone(),
                text: e.text.clone(),
                pinyin_key: e.pinyin_key.clone(),
                weight: e.weight,
                flags: e.flags,
                updated_at: e.updated_at,
            };
            let pos = self
                .wubi
                .partition_point(|r| Self::wubi_cmp(r, &row) == Ordering::Less);
            self.wubi.insert(pos, row);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Slot {
    entry: UserEntry,
    seq: u64,
    deleted: bool,
}

fn cmp_text_utf16(a: &str, b: &str) -> Ordering {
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

fn slot_order(a: &Slot, b: &Slot) -> Ordering {
    cmp_text_utf16(&a.entry.text, &b.entry.text).then_with(|| {
        a.entry
            .wubi_code
            .as_bytes()
            .cmp(b.entry.wubi_code.as_bytes())
    })
}

fn slot_from_record(rec: &JournalRecord) -> Slot {
    if rec.op == OP_TOMBSTONE {
        Slot {
            entry: UserEntry {
                text: rec.text.clone(),
                wubi_code: rec.wubi_code.clone(),
                pinyin_key: String::new(),
                weight: 0,
                flags: 0,
                updated_at: rec.updated_at,
            },
            seq: rec.seq,
            deleted: true,
        }
    } else {
        Slot {
            entry: UserEntry {
                text: rec.text.clone(),
                wubi_code: rec.wubi_code.clone(),
                pinyin_key: rec.pinyin_key.clone(),
                weight: rec.weight,
                flags: rec.flags,
                updated_at: rec.updated_at,
            },
            seq: rec.seq,
            deleted: false,
        }
    }
}

fn insert_if_newer(map: &mut HashMap<EntryKey, Slot>, slot: &Slot) -> bool {
    let key = (slot.entry.text.clone(), slot.entry.wubi_code.clone());
    let newer = match map.get(&key) {
        Some(old) => (slot.entry.updated_at, slot.seq) > (old.entry.updated_at, old.seq),
        None => true,
    };
    if newer {
        map.insert(key, slot.clone());
    }
    newer
}

fn record_for_slot(slot: &Slot) -> JournalRecord {
    if slot.deleted {
        JournalRecord::tombstone(
            slot.seq,
            slot.entry.updated_at,
            &slot.entry.wubi_code,
            &slot.entry.text,
        )
    } else {
        JournalRecord::upsert(
            slot.seq,
            slot.entry.updated_at,
            slot.entry.flags,
            slot.entry.weight,
            &slot.entry.wubi_code,
            &slot.entry.pinyin_key,
            &slot.entry.text,
        )
    }
}

// ---------------------------------------------------------------------------
// 文件戳 / 锁 / 原子替换
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    mtime: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<FileStamp> {
        let md = fs::metadata(path).ok()?;
        Some(FileStamp {
            mtime: md.modified().ok(),
            len: md.len(),
        })
    }
}

/// 目录锁守卫：共享长期持有的 `user.lock` 句柄（T4.4 起不再每次操作 open/close 锁文件）。
struct DirLock {
    file: std::rc::Rc<File>,
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn lock_handle(file: std::rc::Rc<File>) -> Result<DirLock, UserError> {
    let deadline = Instant::now() + Duration::from_millis(LOCK_TIMEOUT_MS);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(DirLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(UserError::LockTimeout);
                }
                std::thread::sleep(Duration::from_millis(LOCK_RETRY_MS));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(UserError::Io(format!("锁定 {LOCK_FILE} 失败: {e}")));
            }
        }
    }
}

/// 原子写：写 `<name>.tmp` → `sync_data` → `fs::rename` 替换（Windows 上 `MoveFileExW`
/// `MOVEFILE_REPLACE_EXISTING` 语义；目标被短暂占用时重试几次）。
fn write_synced_temp(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, UserError> {
    // T4.4：快照/日志的慢写阶段已移出文件锁（见 `flush`），临时名加 pid+序号防并发冲突。
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("{name}.{}.{seq}.tmp", std::process::id()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_data()?;
    }
    Ok(tmp)
}

fn replace_with_temp(tmp: &Path, dst: &Path, name: &str) -> Result<(), UserError> {
    let mut last_err: Option<io::Error> = None;
    for attempt in 0..8u32 {
        match fs::rename(tmp, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
                );
                last_err = Some(e);
                if !retryable || attempt == 7 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let _ = fs::remove_file(tmp);
    Err(UserError::Io(format!(
        "替换 {name} 失败: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    )))
}

fn atomic_replace(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), UserError> {
    let dst = dir.join(name);
    let tmp = write_synced_temp(dir, name, bytes)?;
    replace_with_temp(&tmp, &dst, name)
}

// ---------------------------------------------------------------------------
// 磁盘读取与合并
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct PpwbDiskInfo {
    ok: bool,
    revision: Option<u64>,
    entry_count: Option<u32>,
}

struct DiskState {
    slots: HashMap<EntryKey, Slot>,
    max_seq: u64,
    journal_ok: bool,
    journal_valid_len: u64,
    journal_tail_bad: bool,
    /// `None` = 本次未读快照（调用方沿用缓存的快照信息）。
    ppwb: Option<PpwbDiskInfo>,
    stamp_jb: Option<FileStamp>,
    stamp_ppwb: Option<FileStamp>,
}

/// 按单字主音重建词条拼音键（`ppwb` 回退用）；缺任一单字拼音或超长则返回空串。
fn derive_pinyin_key(text: &str) -> String {
    let chars = PinyinChars::embedded();
    let mut sylls: Vec<&str> = Vec::new();
    for ch in text.chars() {
        let Some(row) = chars.primary(ch) else {
            return String::new();
        };
        sylls.push(&*row.pinyin);
    }
    if sylls.is_empty() {
        return String::new();
    }
    let key = if sylls.len() == 1 {
        sylls[0].to_string()
    } else {
        sylls.join("'")
    };
    if key.len() <= MAX_PINYIN_KEY_LEN && validate_pinyin_key(&key).is_ok() {
        key
    } else {
        String::new()
    }
}

fn meta_revision(meta: &str) -> Option<u64> {
    for line in meta.lines() {
        if let Some(v) = line.strip_prefix("user.revision=") {
            return v.trim().parse::<u64>().ok();
        }
    }
    None
}

fn fallback_from_ppwb(view: &PpwbView<'_>, slots: &mut HashMap<EntryKey, Slot>, max_seq: &mut u64) {
    for slot_idx in 0..SLOT_COUNT {
        let Some(range) = view.slot_range(slot_idx) else {
            continue;
        };
        if range.is_empty() {
            continue;
        }
        let Some(code) = slot_code(slot_idx) else {
            continue;
        };
        for idx in range {
            let Some(e): Option<Entry> = view.entry(idx) else {
                continue;
            };
            let Some(text) = view.entry_text(idx) else {
                continue;
            };
            let mut flags = USER_FLAG_MANUAL;
            if e.flags & ENTRY_FLAG_AUTO != 0 {
                flags |= USER_FLAG_AUTO_CODED;
            }
            if e.flags & ENTRY_FLAG_PINYIN_ONLY != 0 {
                flags |= USER_FLAG_PINYIN_ONLY;
            }
            *max_seq += 1;
            // 仅拼音条目不得带五笔码（校验/写日志要求），否则回退快照后用户库永久不可写。
            let wubi_code = if flags & USER_FLAG_PINYIN_ONLY != 0 {
                String::new()
            } else {
                code.clone()
            };
            let slot = Slot {
                entry: UserEntry {
                    text: text.clone(),
                    wubi_code,
                    pinyin_key: derive_pinyin_key(&text),
                    weight: e.weight.clamp(1, USER_WEIGHT_MAX),
                    flags,
                    updated_at: u64::from(e.extra),
                },
                seq: *max_seq,
                deleted: false,
            };
            insert_if_newer(slots, &slot);
        }
    }
}

/// 读取可能不存在的磁盘文件：仅 `NotFound` 视为缺失；其他错误向上返回，绝不折叠为空/损坏。
fn read_stamped(path: &Path) -> Result<Option<(FileStamp, Vec<u8>)>, UserError> {
    let md = match fs::metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(UserError::Io(format!(
                "读取 {} 元数据失败: {e}",
                path.display()
            )))
        }
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(UserError::Io(format!("读取 {} 失败: {e}", path.display()))),
    };
    Ok(Some((
        FileStamp {
            mtime: md.modified().ok(),
            len: md.len(),
        },
        bytes,
    )))
}

fn read_disk_state(dir: &Path, want_ppwb: bool) -> Result<DiskState, UserError> {
    let jpath = dir.join(JOURNAL_FILE);
    let ppath = dir.join(SNAPSHOT_FILE);
    let journal = read_stamped(&jpath)?;
    let stamp_jb = journal.as_ref().map(|(stamp, _)| *stamp);

    let mut slots: HashMap<EntryKey, Slot> = HashMap::new();
    let mut max_seq = 0u64;
    let mut journal_ok = false;
    let mut journal_valid_len = 0u64;
    let mut journal_tail_bad = false;

    if let Some((_, bytes)) = &journal {
        if let Ok(parsed) = parse_journal(bytes) {
            journal_ok = true;
            journal_valid_len = parsed.valid_len as u64;
            journal_tail_bad = parsed.tail_bytes > 0;
            for rec in &parsed.records {
                max_seq = max_seq.max(rec.seq);
                insert_if_newer(&mut slots, &slot_from_record(rec));
            }
        }
    }

    // T4.4：只有调用方要求（open）或日志不可用需回退时才 stat/读取 4MB 级 ppwb 快照；
    // 常规刷新只 stat 小日志（`want_ppwb=false` 时 `stamp_ppwb` 留空，merge_disk 不改本地快照戳）。
    let need_ppwb = want_ppwb || !journal_ok;
    let snapshot = if need_ppwb {
        read_stamped(&ppath)?
    } else {
        None
    };
    let stamp_ppwb = snapshot.as_ref().map(|(stamp, _)| *stamp);
    let mut ppwb: Option<PpwbDiskInfo> = None;
    if need_ppwb {
        let mut info = PpwbDiskInfo::default();
        if let Some((_, bytes)) = &snapshot {
            if let Ok(header) = validate_ppwb(bytes) {
                info.ok = true;
                info.entry_count = Some(header.entry_count);
                let meta_start = header.meta_off as usize;
                let meta_end = meta_start.saturating_add(header.meta_bytes as usize);
                if let Some(meta) = bytes
                    .get(meta_start..meta_end)
                    .and_then(|m| std::str::from_utf8(m).ok())
                {
                    info.revision = meta_revision(meta);
                }
                if !journal_ok {
                    // 日志缺失/Header 损坏：回退到 ppwb 快照（只恢复五笔词条）
                    if let Ok(view) = PpwbView::parse(bytes) {
                        slots.clear();
                        max_seq = 0;
                        fallback_from_ppwb(&view, &mut slots, &mut max_seq);
                    }
                }
            }
        }
        ppwb = Some(info);
    }

    Ok(DiskState {
        slots,
        max_seq,
        journal_ok,
        journal_valid_len,
        journal_tail_bad,
        ppwb,
        stamp_jb,
        stamp_ppwb,
    })
}

// ---------------------------------------------------------------------------
// UserStore
// ---------------------------------------------------------------------------

/// 用户词库（内存状态 + 日志/快照持久化 + 跨进程合并 + 加成查询）。
/// 首次运行种子：用户词库目录尚无 `user.ppjb`/`user.ppwb` 时，从安装目录
/// `dict/defaults.ppjb` + `defaults.ppwb` 复制默认词库（当前发行版为可复现的空开放种子）。
///
/// - 仅当目标目录两个文件都不存在时复制（已有用户数据/已清空后的空库不覆盖）；
/// - 以 `user.lock` 串行化「检查不存在 + 复制/发布」，拿锁后重查，避免双进程同时播种互相覆盖；
/// - 临时文件校验字节数后原子 rename；**先发布日志**（权威，缺快照可按日志重建），后发布快照；
/// - 失败静默返回 `false`（调用方继续按空库/已有日志打开，不阻塞输入）；返回日志是否发布。
pub fn seed_default_store_if_missing(user_dir: &Path, seed_dir: &Path) -> bool {
    let user_j = user_dir.join(JOURNAL_FILE);
    let user_p = user_dir.join(SNAPSHOT_FILE);
    if user_j.exists() || user_p.exists() {
        return false;
    }
    let src_j = seed_dir.join("defaults.ppjb");
    let src_p = seed_dir.join("defaults.ppwb");
    if !src_j.is_file() || !src_p.is_file() {
        return false;
    }
    if fs::create_dir_all(user_dir).is_err() {
        return false;
    }
    let Ok(lock_file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(user_dir.join(LOCK_FILE))
    else {
        return false;
    };
    let Ok(_guard) = lock_handle(std::rc::Rc::new(lock_file)) else {
        return false;
    };
    // 拿锁后重查：等锁期间另一进程/线程可能已发布种子。
    if user_j.exists() || user_p.exists() {
        return false;
    }
    fn copy_atomic(src: &Path, dst: &Path) -> bool {
        let tmp = dst.with_file_name(format!(
            ".{}.seed.tmp",
            dst.file_name().and_then(|s| s.to_str()).unwrap_or("seed")
        ));
        let src_len = match fs::metadata(src) {
            Ok(m) => m.len(),
            Err(_) => return false,
        };
        let copied = match fs::copy(src, &tmp) {
            Ok(n) => n,
            Err(_) => {
                let _ = fs::remove_file(&tmp);
                return false;
            }
        };
        if copied != src_len || fs::metadata(&tmp).map(|m| m.len()).unwrap_or(u64::MAX) != src_len {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        for attempt in 0..5 {
            match fs::rename(&tmp, dst) {
                Ok(()) => return true,
                Err(_) if attempt < 4 => std::thread::sleep(std::time::Duration::from_millis(2)),
                Err(_) => break,
            }
        }
        let _ = fs::remove_file(&tmp);
        false
    }
    if !copy_atomic(&src_j, &user_j) {
        return false;
    }
    // 日志是权威：快照复制失败不回滚日志，由 open 后的 flush 按日志重建快照。
    let _ = copy_atomic(&src_p, &user_p);
    true
}

pub struct UserStore {
    dir: PathBuf,
    slots: HashMap<EntryKey, Slot>,
    max_seq: u64,
    pending_ops: u32,
    /// 尚未确认落盘的本地写序号（升序；`ack_flush` 只清除 `seq <= flushed_revision` 的前缀）。
    /// T4.4：修复「工作线程落盘期间又有新写入 → `max_seq > flushed_revision` → 全部 pending
    /// 保留 → 立即再次触发落盘」的连续落盘循环（每次 ~60 ms 写 4 MB 快照，拖慢按键）。
    pending_seqs: VecDeque<u64>,
    last_flush_at: u64,
    journal_ok: bool,
    journal_valid_len: u64,
    journal_tail_bad: bool,
    dirty_snapshot: bool,
    ppwb_ok: bool,
    ppwb_revision: Option<u64>,
    ppwb_entry_count: Option<u32>,
    stamp_jb: Option<FileStamp>,
    stamp_ppwb: Option<FileStamp>,
    bonus_cache: RefCell<Option<BonusMap>>,
    index_cache: RefCell<Option<QueryIndex>>,
    /// T4.4：常驻 `user.lock` 句柄（每次加锁/解锁复用，避免每次选词学习 open/close 锁文件）。
    lock_file: std::rc::Rc<File>,
    /// T4.4：常驻日志追加句柄（仅在本地追加时复用；日志被替换/合并后置空按需重开）。
    journal_handle: Option<File>,
    /// T4.4：上次按路径 stat 日志的时刻（常规刷新改用常驻句柄 `metadata()` 检测追加，
    /// 仅每 [`JOURNAL_PATH_CHECK_INTERVAL`] 或句柄缺失时按路径核对替换/压缩）。
    last_journal_path_check: Instant,
}

/// 常驻日志句柄刷新时，按路径核对「日志被原子替换」的最大间隔（T4.4）。
const JOURNAL_PATH_CHECK_INTERVAL: Duration = Duration::from_millis(100);

impl fmt::Debug for UserStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserStore")
            .field("dir", &self.dir)
            .field("active", &self.len())
            .field("tombstones", &self.tombstone_count())
            .field("revision", &self.max_seq)
            .field("pending_ops", &self.pending_ops)
            .field("journal_ok", &self.journal_ok)
            .field("dirty_snapshot", &self.dirty_snapshot)
            .finish()
    }
}

impl UserStore {
    /// 打开/创建用户目录并载入状态（缺失=空库；日志损坏回退 ppwb；所有损坏都不阻止打开）。
    ///
    /// `now` 为 Unix 秒，用于初始化落盘节流计时（[`Self::last_flush_at`]）。
    pub fn open(dir: impl AsRef<Path>, now: u64) -> Result<Self, UserError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let lock_file = std::rc::Rc::new(
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join(LOCK_FILE))?,
        );
        // T4.4：4 MB 快照读取 + CRC 校验移出文件锁（原先工作线程 open 持锁 10+ ms 会阻塞
        // 按键线程的选词学习追加）。无锁读完后再短暂加锁核对日志/快照戳未变化；若期间被并发
        // 改写则重试，仍冲突才持锁重读（保证 open 看到一致状态）。
        let jpath = dir.join(JOURNAL_FILE);
        let ppath = dir.join(SNAPSHOT_FILE);
        let mut attempts = 0u32;
        let disk = loop {
            let pre_jb = FileStamp::of(&jpath);
            let pre_pw = FileStamp::of(&ppath);
            let disk = read_disk_state(&dir, true)?;
            let guard = lock_handle(std::rc::Rc::clone(&lock_file))?;
            let cur_jb = FileStamp::of(&jpath);
            let cur_pw = FileStamp::of(&ppath);
            if cur_jb == pre_jb && cur_pw == pre_pw {
                drop(guard);
                break disk;
            }
            if attempts >= 3 {
                // 并发变化持续：持锁重读。
                let disk = read_disk_state(&dir, true)?;
                drop(guard);
                break disk;
            }
            drop(guard);
            attempts += 1;
        };
        let mut store = UserStore {
            dir,
            slots: HashMap::new(),
            max_seq: 0,
            pending_ops: 0,
            pending_seqs: VecDeque::new(),
            last_flush_at: now,
            journal_ok: false,
            journal_valid_len: 0,
            journal_tail_bad: false,
            dirty_snapshot: false,
            ppwb_ok: false,
            ppwb_revision: None,
            ppwb_entry_count: None,
            stamp_jb: None,
            stamp_ppwb: None,
            bonus_cache: RefCell::new(None),
            index_cache: RefCell::new(None),
            lock_file,
            journal_handle: None,
            last_journal_path_check: Instant::now()
                .checked_sub(Duration::from_millis(200))
                .unwrap_or_else(Instant::now),
        };
        store.merge_disk(&disk);
        store.open_journal_handle();
        Ok(store)
    }

    /// 用户目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 当前最大序号（日志 revision）。
    pub fn revision(&self) -> u64 {
        self.max_seq
    }

    /// 待刷新的写操作数（上次 flush 之后累计）。
    pub fn pending_ops(&self) -> u32 {
        self.pending_ops
    }

    /// 上次刷新时刻（Unix 秒；`open` 时初始化为传入的 `now`）。
    pub fn last_flush_at(&self) -> u64 {
        self.last_flush_at
    }

    /// active 词条数。
    pub fn len(&self) -> usize {
        self.slots.values().filter(|s| !s.deleted).count()
    }

    /// 是否无任何 active 词条。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 墓碑数。
    pub fn tombstone_count(&self) -> usize {
        self.slots.values().filter(|s| s.deleted).count()
    }

    /// 全部 active 词条（按 文本 UTF-16 码序 → 五笔码字节序 排序；确定性输出）。
    pub fn entries(&self) -> Vec<UserEntry> {
        let mut v: Vec<&Slot> = self.slots.values().filter(|s| !s.deleted).collect();
        v.sort_by(|a, b| slot_order(a, b));
        v.into_iter().map(|s| s.entry.clone()).collect()
    }

    /// 全部墓碑（`weight=0`；同 [`Self::entries`] 排序）。
    pub fn tombstones(&self) -> Vec<UserEntry> {
        let mut v: Vec<&Slot> = self.slots.values().filter(|s| s.deleted).collect();
        v.sort_by(|a, b| slot_order(a, b));
        v.into_iter().map(|s| s.entry.clone()).collect()
    }

    /// 取一条 active 词条。
    pub fn entry(&self, text: &str, wubi_code: &str) -> Option<&UserEntry> {
        self.slots
            .get(&(text.to_string(), wubi_code.to_string()))
            .filter(|s| !s.deleted)
            .map(|s| &s.entry)
    }

    /// 某文本的全部 active 词条（忽略编码，按五笔码字节序排序）；造词查重用。
    pub fn entries_for_text(&self, text: &str) -> Vec<&UserEntry> {
        let mut v: Vec<&UserEntry> = self
            .slots
            .values()
            .filter(|s| !s.deleted && s.entry.text == text)
            .map(|s| &s.entry)
            .collect();
        v.sort_by(|a, b| a.wubi_code.as_bytes().cmp(b.wubi_code.as_bytes()));
        v
    }

    /// 某文本最短的五笔码（active；无则 `None`）。造词查重热路径用：零分配、不构造 Vec。
    pub fn first_code_for_text(&self, text: &str) -> Option<&str> {
        let mut best: Option<&str> = None;
        for s in self.slots.values() {
            if s.deleted || s.entry.text != text {
                continue;
            }
            let code = s.entry.wubi_code.as_str();
            if best.is_none_or(|b| code.as_bytes() < b.as_bytes()) {
                best = Some(code);
            }
        }
        best
    }

    /// 某身份键当前是否为墓碑（存在且 deleted）。
    pub fn is_deleted(&self, text: &str, wubi_code: &str) -> bool {
        self.slots
            .get(&(text.to_string(), wubi_code.to_string()))
            .is_some_and(|s| s.deleted)
    }

    /// 该身份键的序号（活动/墓碑；不存在返回 `None`）。
    pub fn slot_seq(&self, text: &str, wubi_code: &str) -> Option<u64> {
        self.slots
            .get(&(text.to_string(), wubi_code.to_string()))
            .map(|s| s.seq)
    }

    fn expected_snapshot_count(&self) -> usize {
        self.slots
            .values()
            .filter(|s| !s.deleted && !s.entry.is_pinyin_only() && !s.entry.wubi_code.is_empty())
            .count()
    }

    fn merge_disk(&mut self, disk: &DiskState) {
        let mut changed = false;
        for slot in disk.slots.values() {
            changed |= insert_if_newer(&mut self.slots, slot);
        }
        self.max_seq = self.max_seq.max(disk.max_seq);
        self.journal_ok = disk.journal_ok;
        if disk.journal_ok {
            self.journal_valid_len = disk.journal_valid_len;
            self.journal_tail_bad = disk.journal_tail_bad;
        } else {
            self.journal_valid_len = 0;
            self.journal_tail_bad = false;
        }
        self.stamp_jb = disk.stamp_jb;
        if disk.ppwb.is_some() {
            self.stamp_ppwb = disk.stamp_ppwb;
        }
        // 磁盘日志可能已被其它进程/工作线程压缩替换：丢弃缓存追加句柄，下次写入按需重开新文件。
        self.journal_handle = None;
        if let Some(info) = disk.ppwb {
            self.ppwb_ok = info.ok;
            self.ppwb_revision = info.revision;
            self.ppwb_entry_count = info.entry_count;
        }
        let expected = self.expected_snapshot_count() as u32;
        let snapshot_matches = self.ppwb_ok
            && self.ppwb_revision == Some(self.max_seq)
            && self.ppwb_entry_count == Some(expected);
        self.dirty_snapshot = !snapshot_matches && !self.slots.is_empty();
        if changed {
            *self.bonus_cache.borrow_mut() = None;
            *self.index_cache.borrow_mut() = None;
        }
    }

    /// 打开/复用日志追加句柄（仅当日志可用且尚未持有；供热路径 `metadata()` 快速检测变化）。
    fn open_journal_handle(&mut self) {
        if self.journal_handle.is_some() || !self.journal_ok {
            return;
        }
        let jpath = self.dir.join(JOURNAL_FILE);
        if let Ok(f) = OpenOptions::new().read(true).write(true).open(&jpath) {
            self.journal_handle = Some(f);
        }
    }

    /// 当前磁盘日志是否与已知戳不同（T4.4 热路径）：
    /// 优先用常驻句柄 `metadata()`（句柄查询 ~7 µs，路径 stat ~40 µs+）检测同文件追加；
    /// 每 100 ms（或句柄缺失）按路径 stat 一次，用于发现其它进程/工作线程的原子替换压缩。
    fn journal_changed(&mut self) -> bool {
        let now = Instant::now();
        let due = now.saturating_duration_since(self.last_journal_path_check)
            >= JOURNAL_PATH_CHECK_INTERVAL;
        let cur = if due || self.journal_handle.is_none() {
            self.last_journal_path_check = now;
            FileStamp::of(&self.dir.join(JOURNAL_FILE))
        } else {
            match self.journal_handle.as_ref().and_then(|f| f.metadata().ok()) {
                Some(md) => Some(FileStamp {
                    mtime: md.modified().ok(),
                    len: md.len(),
                }),
                None => {
                    self.last_journal_path_check = now;
                    FileStamp::of(&self.dir.join(JOURNAL_FILE))
                }
            }
        };
        cur != self.stamp_jb
    }

    fn refresh_locked(&mut self) -> Result<bool, UserError> {
        // 持锁重读（写操作/落盘前必须看到一致最新状态）：按路径核对日志戳，不做句柄节流
        // （常驻句柄在其它线程/进程原子替换日志后会指向旧文件）。
        let jb = FileStamp::of(&self.dir.join(JOURNAL_FILE));
        if jb == self.stamp_jb {
            return Ok(false);
        }
        let disk = read_disk_state(&self.dir, false)?;
        self.merge_disk(&disk);
        self.open_journal_handle();
        Ok(true)
    }

    /// 若磁盘日志相对上次读取有变化（`(mtime, len)`），加锁重读并合并其他进程改动。
    /// 返回是否发生了重读。（T4.4：不再 stat 4MB 级快照文件；常规走常驻句柄 `metadata()`。）
    pub fn refresh_if_changed(&mut self) -> Result<bool, UserError> {
        if !self.journal_changed() {
            return Ok(false);
        }
        let _lock = lock_handle(std::rc::Rc::clone(&self.lock_file))?;
        // T4.4：外层已通过路径戳判定变化（可能来自原子替换，常驻句柄仍指向旧文件）；持锁后
        // 直接重读合并，不再用旧句柄二次判定（否则会误判「无变化」而漏合并）。
        let disk = read_disk_state(&self.dir, false)?;
        self.merge_disk(&disk);
        self.open_journal_handle();
        Ok(true)
    }

    /// 学习一次选择：weight + 1（封顶 65535）、更新 `updated_at`、合并 flags/拼音键；
    /// 不存在则新建（weight=1）；已墓碑则复活（weight=1）。持久化一条 upsert 日志。
    ///
    /// `flags` 传来源标记（如 `USER_FLAG_PINYIN_LEARN` / `USER_FLAG_MANUAL`）。
    pub fn learn_selection(
        &mut self,
        text: &str,
        wubi_code: Option<&str>,
        pinyin_key: Option<&str>,
        flags: u16,
        now: u64,
    ) -> Result<UserEntry, UserError> {
        let code = wubi_code.unwrap_or("");
        let py = pinyin_key.unwrap_or("");
        validate_fields(text, code, py, flags)?;
        let _lock = lock_handle(std::rc::Rc::clone(&self.lock_file))?;
        self.refresh_locked()?;
        let key: EntryKey = (text.to_string(), code.to_string());
        let prev = self.slots.get(&key).cloned();
        let seq = self.max_seq + 1;
        let entry = match prev {
            Some(Slot {
                deleted: false,
                entry: old,
                ..
            }) => UserEntry {
                text: old.text,
                wubi_code: old.wubi_code,
                pinyin_key: if py.is_empty() {
                    old.pinyin_key
                } else {
                    py.to_string()
                },
                weight: old.weight.saturating_add(1).min(USER_WEIGHT_MAX),
                flags: old.flags | flags,
                updated_at: now.max(old.updated_at),
            },
            Some(Slot {
                deleted: true,
                entry: old,
                ..
            }) => UserEntry {
                text: old.text,
                wubi_code: old.wubi_code,
                pinyin_key: py.to_string(),
                weight: 1,
                flags,
                updated_at: now.max(old.updated_at),
            },
            None => UserEntry {
                text: text.to_string(),
                wubi_code: code.to_string(),
                pinyin_key: py.to_string(),
                weight: 1,
                flags,
                updated_at: now,
            },
        };
        self.write_slot(
            key,
            Slot {
                entry,
                seq,
                deleted: false,
            },
            true,
        )
    }

    /// 新增/导入词条（显式权重 1..=65535；手动造词、导入器用）。
    ///
    /// 已存在同身份键时合并：权重取较高者、flags 按位或、拼音键非空则更新、`updated_at` 取较新；
    /// 已墓碑则复活（用传入权重）。持久化一条 upsert 日志。
    pub fn upsert_word(
        &mut self,
        text: &str,
        wubi_code: Option<&str>,
        pinyin_key: Option<&str>,
        weight: u32,
        flags: u16,
        now: u64,
    ) -> Result<UserEntry, UserError> {
        let code = wubi_code.unwrap_or("");
        let py = pinyin_key.unwrap_or("");
        validate_fields(text, code, py, flags)?;
        if weight == 0 || weight > USER_WEIGHT_MAX {
            return Err(invalid(format!("权重须在 1..={USER_WEIGHT_MAX}: {weight}")));
        }
        let _lock = lock_handle(std::rc::Rc::clone(&self.lock_file))?;
        self.refresh_locked()?;
        let key: EntryKey = (text.to_string(), code.to_string());
        let prev = self.slots.get(&key).cloned();
        let seq = self.max_seq + 1;
        let entry = match prev {
            Some(Slot {
                deleted: false,
                entry: old,
                ..
            }) => UserEntry {
                text: old.text,
                wubi_code: old.wubi_code,
                pinyin_key: if py.is_empty() {
                    old.pinyin_key
                } else {
                    py.to_string()
                },
                weight: old.weight.max(weight),
                flags: old.flags | flags,
                updated_at: now.max(old.updated_at),
            },
            Some(Slot {
                deleted: true,
                entry: old,
                ..
            }) => UserEntry {
                text: old.text,
                wubi_code: old.wubi_code,
                pinyin_key: py.to_string(),
                weight,
                flags,
                updated_at: now.max(old.updated_at),
            },
            None => UserEntry {
                text: text.to_string(),
                wubi_code: code.to_string(),
                pinyin_key: py.to_string(),
                weight,
                flags,
                updated_at: now,
            },
        };
        self.write_slot(
            key,
            Slot {
                entry,
                seq,
                deleted: false,
            },
            false,
        )
    }

    /// 删除词条（写墓碑；同身份键不存在也写墓碑，防止其他进程/旧快照复活）。
    /// 返回本地此前是否存在 active 词条。
    pub fn delete_entry(
        &mut self,
        text: &str,
        wubi_code: Option<&str>,
        now: u64,
    ) -> Result<bool, UserError> {
        let code = wubi_code.unwrap_or("");
        validate_user_text(text)?;
        validate_wubi_code(code)?;
        let _lock = lock_handle(std::rc::Rc::clone(&self.lock_file))?;
        self.refresh_locked()?;
        let key: EntryKey = (text.to_string(), code.to_string());
        let prev = self.slots.get(&key).cloned();
        let was_active = prev.as_ref().is_some_and(|s| !s.deleted);
        let prev_ts = prev.as_ref().map(|s| s.entry.updated_at).unwrap_or(0);
        let seq = self.max_seq + 1;
        let entry = UserEntry {
            text: text.to_string(),
            wubi_code: code.to_string(),
            pinyin_key: String::new(),
            weight: 0,
            flags: 0,
            updated_at: now.max(prev_ts),
        };
        self.write_slot(
            key,
            Slot {
                entry,
                seq,
                deleted: true,
            },
            false,
        )?;
        Ok(was_active)
    }

    /// 自动学习容量淘汰（T4.5）：仅当 active 词条数达到 [`MAX_USER_ENTRIES`] 时，
    /// 从自动学习词条（非手动/导入/自动造词）中确定性移除一条最低价值槽位。
    /// 不写日志/墓碑、不改 `max_seq`：下一次 `flush` 的压缩日志与快照自然不再包含它。
    fn evict_for_capacity(&mut self, incoming: &EntryKey) {
        if self.slots.len() < MAX_USER_ENTRIES {
            return;
        }
        const PROTECTED: u16 = USER_FLAG_MANUAL | USER_FLAG_IMPORTED | USER_FLAG_AUTO_PHRASE;
        // 配额只统计“可淘汰的自动学习词”；受保护的手工/导入/自动造词不占学习配额。
        let unprotected = self
            .slots
            .values()
            .filter(|s| !s.deleted && (s.entry.flags & PROTECTED) == 0)
            .count();
        if unprotected < MAX_USER_ENTRIES {
            return;
        }
        let victim = self
            .slots
            .iter()
            .filter(|(k, s)| !s.deleted && *k != incoming && (s.entry.flags & PROTECTED) == 0)
            .min_by(|(ka, a), (kb, b)| {
                (a.entry.weight, a.entry.updated_at)
                    .cmp(&(b.entry.weight, b.entry.updated_at))
                    .then_with(|| cmp_text_utf16(&ka.0, &kb.0))
                    .then_with(|| ka.1.as_bytes().cmp(kb.1.as_bytes()))
            })
            .map(|(k, _)| k.clone());
        if let Some(vkey) = victim {
            if let Some(old) = self.slots.remove(&vkey) {
                self.apply_cache_remove(&old);
            }
        }
    }

    /// T4.5：容量淘汰后从加成缓存与查询索引中移除该槽位（与 `apply_cache_delta` 的旧值移除对称）。
    fn apply_cache_remove(&mut self, slot: &Slot) {
        if slot.deleted {
            return;
        }
        {
            let mut bc = self.bonus_cache.borrow_mut();
            if let Some(map) = bc.as_mut() {
                if let Some(list) = map.get_mut(&slot.entry.text) {
                    let pair = (slot.entry.weight, slot.entry.updated_at);
                    if let Some(pos) = list.iter().position(|p| *p == pair) {
                        list.remove(pos);
                    }
                    if list.is_empty() {
                        map.remove(&slot.entry.text);
                    }
                }
            }
        }
        {
            let mut ic = self.index_cache.borrow_mut();
            if let Some(idx) = ic.as_mut() {
                idx.remove_slot_rows(&slot.entry);
            }
        }
    }

    fn write_slot(
        &mut self,
        key: EntryKey,
        slot: Slot,
        enforce_cap: bool,
    ) -> Result<UserEntry, UserError> {
        // T4.5：自动学习新词条且已达容量上限 → 先确定性淘汰最低价值自动学习词条。
        if enforce_cap && !slot.deleted && self.slots.get(&key).is_none_or(|s| s.deleted) {
            self.evict_for_capacity(&key);
        }
        let rec = record_for_slot(&slot);
        let rec_bytes = rec.encode()?;
        let entry = slot.entry.clone();
        let seq = slot.seq;
        // T4.4：缓存已构建时只做单槽位增量更新（避免每次学习后下一键全量重建 ~0.7 ms）。
        let cache_delta =
            if self.bonus_cache.borrow().is_some() || self.index_cache.borrow().is_some() {
                Some((self.slots.get(&key).cloned(), slot.clone()))
            } else {
                None
            };
        if self.journal_ok {
            let jpath = self.dir.join(JOURNAL_FILE);
            if self.journal_handle.is_none() {
                match OpenOptions::new().read(true).write(true).open(&jpath) {
                    Ok(f) => self.journal_handle = Some(f),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        self.journal_ok = false;
                    }
                    Err(e) => {
                        return Err(UserError::Io(format!("追加 {JOURNAL_FILE} 失败: {e}")));
                    }
                }
            }
            if self.journal_ok {
                let valid_len = self.journal_valid_len;
                let res: io::Result<FileStamp> = (|| {
                    let f = self
                        .journal_handle
                        .as_mut()
                        .ok_or_else(|| io::Error::other("日志句柄缺失"))?;
                    // 丢弃上次崩溃遗留的尾部垃圾（若有），从有效前缀末尾追加
                    f.set_len(valid_len)?;
                    f.seek(SeekFrom::Start(valid_len))?;
                    f.write_all(&rec_bytes)?;
                    // T4.4：不在此处 `flush()`（Windows 上为 FlushFileBuffers 全盘同步，实测每次选词
                    // ~1 ms 阻塞按键线程）。写入系统页缓存后对其它进程立即可见；进程崩溃不丢，仅断电
                    // 可能丢最后若干条（快照/压缩日志由后台短命线程与 Deactivate 同步 flush 落盘）。
                    // 复用常驻句柄并以 `File::metadata()`（句柄查询，无路径 open）更新日志戳。
                    let md = f.metadata()?;
                    Ok(FileStamp {
                        mtime: md.modified().ok(),
                        len: md.len(),
                    })
                })();
                match res {
                    Ok(stamp) => {
                        self.journal_valid_len += rec_bytes.len() as u64;
                        self.journal_tail_bad = false;
                        self.stamp_jb = Some(stamp);
                        self.slots.insert(key, slot);
                        self.max_seq = self.max_seq.max(seq);
                        self.finish_local_change();
                        if let Some((old, new)) = &cache_delta {
                            self.apply_cache_delta(old.as_ref(), new);
                        }
                        return Ok(entry);
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        self.journal_ok = false;
                        self.journal_handle = None;
                    }
                    Err(e) => {
                        return Err(UserError::Io(format!("追加 {JOURNAL_FILE} 失败: {e}")));
                    }
                }
            }
        }
        // 日志 Header 损坏/缺失：整写压缩日志（含本次变更），原子替换
        let old_slot = self.slots.insert(key.clone(), slot);
        let old_max = self.max_seq;
        self.max_seq = old_max.max(seq);
        if let Err(e) = self.write_compacted_journal() {
            self.max_seq = old_max;
            match old_slot {
                Some(s) => {
                    self.slots.insert(key, s);
                }
                None => {
                    self.slots.remove(&key);
                }
            }
            self.refresh_stamps_quiet();
            return Err(e);
        }
        self.finish_local_change();
        if let Some((old, new)) = &cache_delta {
            self.apply_cache_delta(old.as_ref(), new);
        }
        Ok(entry)
    }

    fn finish_local_change(&mut self) {
        self.pending_seqs.push_back(self.max_seq);
        self.pending_ops = self.pending_seqs.len() as u32;
        self.dirty_snapshot = true;
    }

    /// T4.4：按单槽位旧值/新值增量更新加成缓存与查询索引（保持排序）。
    fn apply_cache_delta(&mut self, old: Option<&Slot>, new: &Slot) {
        let old_active = old.filter(|s| !s.deleted);
        let new_active = (!new.deleted).then_some(new);
        {
            let mut bc = self.bonus_cache.borrow_mut();
            if let Some(map) = bc.as_mut() {
                if let Some(s) = old_active {
                    if let Some(list) = map.get_mut(&s.entry.text) {
                        let pair = (s.entry.weight, s.entry.updated_at);
                        if let Some(pos) = list.iter().position(|p| *p == pair) {
                            list.remove(pos);
                        }
                        if list.is_empty() {
                            map.remove(&s.entry.text);
                        }
                    }
                }
                if let Some(s) = new_active {
                    map.entry(s.entry.text.clone())
                        .or_default()
                        .push((s.entry.weight, s.entry.updated_at));
                }
            }
        }
        {
            let mut ic = self.index_cache.borrow_mut();
            if let Some(idx) = ic.as_mut() {
                if let Some(s) = old_active {
                    idx.remove_slot_rows(&s.entry);
                }
                if let Some(s) = new_active {
                    idx.insert_slot_rows(&s.entry);
                }
            }
        }
    }

    fn refresh_stamps_quiet(&mut self) {
        self.stamp_jb = FileStamp::of(&self.dir.join(JOURNAL_FILE));
        self.stamp_ppwb = FileStamp::of(&self.dir.join(SNAPSHOT_FILE));
    }

    /// 由已取出的槽位快照构建压缩日志字节（每个词条/墓碑一条最新记录，按 文本 UTF-16 → 五笔码 排序）。
    fn build_journal_for(slots: &[Slot]) -> Result<Vec<u8>, UserError> {
        let mut refs: Vec<&Slot> = slots.iter().collect();
        refs.sort_by(|a, b| slot_order(a, b));
        let mut bytes = Vec::with_capacity(JOURNAL_HEADER_SIZE + refs.len() * 64);
        bytes.extend_from_slice(&encode_journal_header());
        for slot in refs {
            let rec = record_for_slot(slot);
            bytes.extend_from_slice(&rec.encode()?);
        }
        Ok(bytes)
    }

    /// 构建压缩日志字节（每个词条/墓碑一条最新记录，按 文本 UTF-16 → 五笔码 排序）。
    fn build_compacted_journal_bytes(&self) -> Result<Vec<u8>, UserError> {
        let slots: Vec<Slot> = self.slots.values().cloned().collect();
        Self::build_journal_for(&slots)
    }

    /// 写入压缩日志（每个词条/墓碑一条最新记录，按 文本 UTF-16 → 五笔码 排序），原子替换。
    fn write_compacted_journal(&mut self) -> Result<(), UserError> {
        let bytes = self.build_compacted_journal_bytes()?;
        atomic_replace(&self.dir, JOURNAL_FILE, &bytes)?;
        let jpath = self.dir.join(JOURNAL_FILE);
        self.journal_ok = true;
        self.journal_tail_bad = false;
        self.journal_valid_len = bytes.len() as u64;
        self.stamp_jb = FileStamp::of(&jpath);
        self.journal_handle = None;
        Ok(())
    }

    /// 由槽位快照构建 `user.ppwb` 快照（标准 ppwb v1；空库也可构建）。
    fn build_snapshot_for(slots: &[Slot], max_seq: u64) -> Result<PpwbBuilt, UserError> {
        let mut b = PpwbBuilder::new();
        let mut active = 0usize;
        let mut tombstones = 0usize;
        for slot in slots {
            if slot.deleted {
                tombstones += 1;
                continue;
            }
            active += 1;
            if slot.entry.is_pinyin_only() || slot.entry.wubi_code.is_empty() {
                continue;
            }
            let mut pflags: u16 = 0;
            if slot.entry.text.chars().count() > 1 {
                pflags |= ENTRY_FLAG_PHRASE;
            }
            if slot.entry.flags & USER_FLAG_AUTO_CODED != 0 {
                pflags |= ENTRY_FLAG_AUTO;
            }
            b.add_with_extra(
                &slot.entry.wubi_code,
                &slot.entry.text,
                slot.entry.weight,
                pflags,
                slot.entry.updated_at as u32,
            )?;
        }
        b.set_meta("source", "user")?;
        b.set_meta(META_SCHEMA, "1")?;
        b.set_meta(META_REVISION, &max_seq.to_string())?;
        b.set_meta(META_ACTIVE, &active.to_string())?;
        b.set_meta(META_TOMBSTONES, &tombstones.to_string())?;
        Ok(b.build()?)
    }

    /// 是否达到落盘节流条件（20 条写操作 或 距上次刷新 5 秒；由调用方工作线程判断/调用）。
    pub fn needs_flush(&self, now: u64) -> bool {
        self.pending_ops > 0
            && (self.pending_ops >= THROTTLE_OPS
                || now.saturating_sub(self.last_flush_at) >= THROTTLE_INTERVAL_SECS)
    }

    /// 合并写（T4.4 短锁两阶段）：① 短锁内合并其他进程改动并**在内存构建**快照/压缩日志字节；
    /// ② 释放锁后写快照 tmp + `sync_data` + rename（4 MB 级慢 I/O 不再阻塞按键线程的日志追加）；
    /// ③ 短锁内校验日志期间未被追加，未变才原子替换压缩日志（否则保留新日志，避免覆盖其它进程记录）；
    /// ④ 清零节流计数。
    pub fn flush(&mut self, now: u64) -> Result<(), UserError> {
        // 阶段 1：短锁（仅合并磁盘改动 + 克隆槽位快照；4 MB 快照/日志字节在锁外构建）
        let (slots, stamp_at_build, max_seq_at_build) = {
            let _lock = lock_handle(std::rc::Rc::clone(&self.lock_file))?;
            self.refresh_locked()?;
            if self.pending_ops == 0
                && !self.dirty_snapshot
                && self.journal_ok
                && !self.journal_tail_bad
            {
                self.last_flush_at = now;
                return Ok(());
            }
            let slots: Vec<Slot> = self.slots.values().cloned().collect();
            (slots, self.stamp_jb, self.max_seq)
        };
        let built = Self::build_snapshot_for(&slots, max_seq_at_build)?;
        let jbytes = Self::build_journal_for(&slots)?;
        // 阶段 2：锁外慢写快照/压缩日志 tmp + fsync（4 MB 级 I/O 不持锁）
        let stmp = write_synced_temp(&self.dir, SNAPSHOT_FILE, &built.bytes)?;
        let jtmp = write_synced_temp(&self.dir, JOURNAL_FILE, &jbytes)?;
        let sdst = self.dir.join(SNAPSHOT_FILE);
        let jdst = self.dir.join(JOURNAL_FILE);
        // 阶段 3：短锁内核对日志未被其它线程/进程追加后，再原子替换快照与压缩日志。
        // T4.4 修复：快照替换也必须在「日志戳未变」校验内进行——否则并发 flush 时较早开始的
        // 线程可能在较晚线程写入新快照之后用旧槽位快照覆盖（并发回归测试曾出现 active=89≠101）。
        let wrote = {
            let _lock = lock_handle(std::rc::Rc::clone(&self.lock_file))?;
            let cur_jb = FileStamp::of(&jdst);
            if cur_jb == stamp_at_build {
                replace_with_temp(&stmp, &sdst, SNAPSHOT_FILE)?;
                replace_with_temp(&jtmp, &jdst, JOURNAL_FILE)?;
                // 在同一锁内读取新文件戳并重置句柄，防止并发写者追加后与旧 valid_len 配对。
                self.stamp_ppwb = FileStamp::of(&sdst);
                self.ppwb_ok = true;
                self.ppwb_revision = Some(max_seq_at_build);
                self.ppwb_entry_count = Some(built.stats.entry_count);
                self.journal_ok = true;
                self.journal_tail_bad = false;
                self.journal_valid_len = jbytes.len() as u64;
                self.stamp_jb = FileStamp::of(&jdst);
                self.journal_handle = None;
                self.open_journal_handle();
                true
            } else {
                let _ = fs::remove_file(&stmp);
                let _ = fs::remove_file(&jtmp);
                false
            }
        };
        if wrote {
            self.dirty_snapshot = false;
        } else {
            // 期间有其它写入/落盘：本次槽位快照可能已落后，不覆盖磁盘；写入已同步在日志中，
            // 保留 dirty 供后续 flush 压缩（不阻塞调用方，也不制造连续按 20 条重试）。
            self.dirty_snapshot = true;
        }
        self.pending_ops = 0;
        self.pending_seqs.clear();
        self.last_flush_at = now;
        Ok(())
    }

    /// 节流触发时刷新：`needs_flush(now)` 为真才调用 [`Self::flush`]，返回是否执行了刷新。
    pub fn maybe_flush(&mut self, now: u64) -> Result<bool, UserError> {
        if !self.needs_flush(now) {
            return Ok(false);
        }
        self.flush(now)?;
        Ok(true)
    }

    /// 工作线程完成落盘后的确认（T2.10）：若本地最新序号已被该次落盘覆盖（`max_seq <=
    /// flushed_revision`），清空待落盘计数；并推进最近刷新时刻以维持 20 条/5 秒节流。
    ///
    /// 若工作线程落盘后本地又产生了新写入（`max_seq > flushed_revision`），保留 `pending_ops`
    /// （下一次按节流/条数继续落盘），避免把未进快照的本地写入误判为已落盘。
    pub fn ack_flush(&mut self, flushed_revision: u64, now: u64) {
        // 按序号前缀清除（T4.4）：落盘期间新增的写入（seq > flushed_revision）保留为 pending，
        // 已被快照覆盖的写入不再重复计入；随后按剩余 pending 与新的 last_flush_at 正常节流。
        while let Some(&seq) = self.pending_seqs.front() {
            if seq <= flushed_revision {
                self.pending_seqs.pop_front();
            } else {
                break;
            }
        }
        self.pending_ops = self.pending_seqs.len() as u32;
        // 工作线程刚落盘完成：以完成时刻作为最近刷新时刻，剩余少量 pending 至少再等 5 秒才触发
        // 下一次落盘（避免「剩余 1-4 条立即再次触发」的连续落盘循环）。
        self.last_flush_at = self.last_flush_at.max(now);
        // 工作线程可能已原子替换日志（压缩）：丢弃常驻句柄并强制下次按路径核对，
        // 避免主线程继续用指向旧文件的句柄而漏检其它进程随后的写入。
        self.journal_handle = None;
        self.last_journal_path_check = Instant::now()
            .checked_sub(JOURNAL_PATH_CHECK_INTERVAL)
            .unwrap_or_else(Instant::now);
    }

    // ---- 学习加成 ----

    fn ensure_bonus_cache(&self) {
        let mut cache = self.bonus_cache.borrow_mut();
        if cache.is_some() {
            return;
        }
        let mut map: BonusMap = HashMap::new();
        for slot in self.slots.values() {
            if slot.deleted {
                continue;
            }
            map.entry(slot.entry.text.clone())
                .or_default()
                .push((slot.entry.weight, slot.entry.updated_at));
        }
        *cache = Some(map);
    }

    /// 文本 `text` 在时刻 `now` 的用户加成分：同文本多条 active 词条取最大 `user_bonus`。
    /// 公式见 `pp_core::user_boost`（`weight * 8 + recency_bonus`）。
    pub fn bonus_at(&self, text: &str, now: u64) -> u32 {
        self.ensure_bonus_cache();
        let cache = self.bonus_cache.borrow();
        cache
            .as_ref()
            .and_then(|m| m.get(text))
            .map(|list| {
                list.iter()
                    .map(|&(w, ts)| user_bonus(w, ts, now))
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }

    /// 生成实现 [`CandidateBoost`] 的加成视图（五笔 `query_with` / 拼音通道 / `query_mixed` 注入）。
    pub fn boost(&self, now: u64) -> UserBoost<'_> {
        UserBoost { store: self, now }
    }

    // ---- 用户层查询叠加（拼音 / 五笔） ----

    /// 懒构建用户层查询索引（拼音派生键 + 五笔码；按 `(kind,key)` / `code` 排序）。
    fn ensure_index_cache(&self) {
        if self.index_cache.borrow().is_some() {
            return;
        }
        let mut idx = QueryIndex::default();
        for slot in self.slots.values() {
            if slot.deleted {
                continue;
            }
            let e = &slot.entry;
            let is_char = e.text.chars().count() == 1;
            for (kind, key) in e.pinyin_keys() {
                idx.pinyin.push(DerivedPinyinRow {
                    kind,
                    key,
                    text: e.text.clone(),
                    weight: e.weight,
                    updated_at: e.updated_at,
                    is_char,
                    code: e.wubi_code.clone(),
                });
            }
            if !e.is_pinyin_only() && !e.wubi_code.is_empty() {
                idx.wubi.push(DerivedWubiRow {
                    code: e.wubi_code.clone(),
                    text: e.text.clone(),
                    pinyin_key: e.pinyin_key.clone(),
                    weight: e.weight,
                    flags: e.flags,
                    updated_at: e.updated_at,
                });
            }
        }
        idx.pinyin.sort_by(QueryIndex::pinyin_cmp);
        idx.wubi.sort_by(QueryIndex::wubi_cmp);
        *self.index_cache.borrow_mut() = Some(idx);
    }

    /// 用户词条拼音命中（原始权重恒 0，有效分数由外层 `CandidateBoost` 施加）。
    ///
    /// - `kind` 为 `PY_KIND_FULL/INITIAL/SINGLE`（与 `pp_core::pinyin_query` 一致）；
    /// - `exact=true` 键严格相等，`false` 为字节前缀匹配（`key` 非空）；
    /// - 命中按「词条权重降序 → updated_at 降序 → 文本 UTF-16 → key」排序，按文本去重，最多 `limit` 条。
    ///
    /// T1.12：走懒构建的派生索引（`(kind, key)` 有序向量二分定位），不再每次遍历全表派生拼音键。
    pub fn pinyin_hits(&self, key: &str, kind: u16, exact: bool, limit: usize) -> Vec<PinyinHit> {
        if limit == 0 || key.is_empty() {
            return Vec::new();
        }
        self.ensure_index_cache();
        let cache = self.index_cache.borrow();
        let Some(idx) = cache.as_ref() else {
            return Vec::new();
        };
        let target = key.as_bytes();
        let mut rows: Vec<&DerivedPinyinRow> = Vec::new();
        let lo = idx
            .pinyin
            .partition_point(|r| (r.kind, r.key.as_bytes()) < (kind, target));
        let mut i = lo;
        while i < idx.pinyin.len() {
            let r = &idx.pinyin[i];
            if r.kind != kind {
                break;
            }
            let kb = r.key.as_bytes();
            if exact {
                if kb == target {
                    rows.push(r);
                } else if kb > target {
                    break;
                }
            } else if kb.starts_with(target) {
                rows.push(r);
            } else if kb > target {
                break;
            }
            i += 1;
        }
        rows.sort_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| cmp_text_utf16(&a.text, &b.text))
                .then_with(|| a.key.cmp(&b.key))
        });
        let mut seen: HashSet<&str> = HashSet::new();
        let mut out = Vec::new();
        for e in rows {
            if !seen.insert(e.text.as_str()) {
                continue;
            }
            out.push(PinyinHit {
                text: e.text.clone(),
                key: e.key.clone(),
                kind,
                flags: if e.is_char {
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

    /// 用户五笔词条命中（供 T1.11 `Engine` 合并）：五笔码恰等于 `input`（`exact=true`）
    /// 或以 `input` 为前缀；跳过墓碑、仅拼音词与无五笔码词条。
    /// 排序：有效加成降序 → exact 优先 → 文本 UTF-16 → 码字节序；按文本去重，最多 `limit` 条。
    ///
    /// T1.12：走懒构建的派生索引（`code` 字节序有序向量前缀扫描），不再每次遍历全表。
    pub fn wubi_hits(&self, input: &str, now: u64, limit: usize) -> Vec<UserWubiHit> {
        if limit == 0
            || input.is_empty()
            || input.len() > 4
            || !input.bytes().all(|b| b.is_ascii_lowercase())
        {
            return Vec::new();
        }
        self.ensure_index_cache();
        let cache = self.index_cache.borrow();
        let Some(idx) = cache.as_ref() else {
            return Vec::new();
        };
        let target = input.as_bytes();
        let lo = idx.wubi.partition_point(|r| r.code.as_bytes() < target);
        // L-06：前缀扫描阶段只收集借用引用 + 预算加成，不克隆任何字符串、不去重全部命中；
        // 排序后按文本 &str 去重，仅对最终入选的 ≤ limit 条克隆输出字段。
        let mut rows: Vec<(&DerivedWubiRow, u32, bool)> = Vec::new();
        let mut i = lo;
        while i < idx.wubi.len() {
            let r = &idx.wubi[i];
            if !r.code.as_bytes().starts_with(target) {
                break;
            }
            rows.push((r, user_bonus(r.weight, r.updated_at, now), r.code == input));
            i += 1;
        }
        rows.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| cmp_text_utf16(&a.0.text, &b.0.text))
                .then_with(|| a.0.code.cmp(&b.0.code))
        });
        let mut seen: HashSet<&str> = HashSet::new();
        let mut out: Vec<UserWubiHit> = Vec::with_capacity(rows.len().min(limit));
        for (r, bonus, exact) in rows {
            if !seen.insert(r.text.as_str()) {
                continue;
            }
            out.push(UserWubiHit {
                text: r.text.clone(),
                wubi_code: r.code.clone(),
                pinyin_key: r.pinyin_key.clone(),
                weight: r.weight,
                flags: r.flags,
                updated_at: r.updated_at,
                bonus,
                exact,
            });
            if out.len() >= limit {
                break;
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// 加成视图 / 拼音查询叠加
// ---------------------------------------------------------------------------

/// [`CandidateBoost`] 视图：`bonus(text) = UserStore::bonus_at(text, now)`。
#[derive(Debug, Clone, Copy)]
pub struct UserBoost<'a> {
    pub store: &'a UserStore,
    pub now: u64,
}

impl<'a> UserBoost<'a> {
    pub fn new(store: &'a UserStore, now: u64) -> Self {
        Self { store, now }
    }
}

impl CandidateBoost for UserBoost<'_> {
    fn bonus(&self, text: &str) -> u32 {
        self.store.bonus_at(text, self.now)
    }

    fn bonus_bound(&self) -> Option<u32> {
        // `user_bonus` 公式上界：weight<=65535、倍率 8、最近使用加成 <=16。
        Some(USER_WEIGHT_CAP * USER_WEIGHT_FACTOR + RECENCY_BONUS_RECENT)
    }
}

/// 基础拼音词典 + 用户词库的合成 [`PinyinLookup`]（T1.9；T1.11 复用 `pp-core` 的通用
/// [`LexiconPinyin`] 适配器）：基础命中在前（权重高者胜），用户词条（原始权重 0）按文本去重追加；
/// 通道（`query_pinyin_channel`）随后按「原始权重 + 用户加成」在同 tier 内重排。
pub struct UserPinyinLookup<'a> {
    inner: LexiconPinyin<'a, UserStore>,
}

impl<'a> UserPinyinLookup<'a> {
    pub fn new(base: &'a dyn PinyinLookup, store: &'a UserStore) -> Self {
        Self {
            inner: LexiconPinyin::new(base, store),
        }
    }

    pub fn base(&self) -> &'a dyn PinyinLookup {
        self.inner.base()
    }

    pub fn store(&self) -> &'a UserStore {
        self.inner.user()
    }
}

impl PinyinLookup for UserPinyinLookup<'_> {
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        self.inner.exact(key, kind, limit)
    }

    fn prefix(&self, prefix: &str, kind: u16, limit: usize) -> Vec<PinyinHit> {
        self.inner.prefix(prefix, kind, limit)
    }

    fn available(&self) -> bool {
        self.inner.available()
    }
}

impl UserLexicon for UserStore {
    fn bonus(&self, text: &str, now: u64) -> u32 {
        self.bonus_at(text, now)
    }

    fn bonus_bound(&self, _now: u64) -> Option<u32> {
        Some(USER_WEIGHT_CAP * USER_WEIGHT_FACTOR + RECENCY_BONUS_RECENT)
    }

    fn pinyin_hits(&self, key: &str, kind: u16, exact: bool, limit: usize) -> Vec<PinyinHit> {
        UserStore::pinyin_hits(self, key, kind, exact, limit)
    }

    fn wubi_hits(&self, input: &str, now: u64, limit: usize) -> Vec<UserWubiHit> {
        UserStore::wubi_hits(self, input, now, limit)
    }

    fn word_state(&self, text: &str, wubi_code: &str) -> WordState {
        if self.entry(text, wubi_code).is_some() {
            WordState::Active
        } else if self.is_deleted(text, wubi_code) {
            WordState::Tombstone
        } else {
            WordState::Absent
        }
    }

    fn learn(&mut self, req: &LearnRequest) -> Result<bool, LexiconError> {
        let flags = if req.from_pinyin {
            if req.wubi_code.is_some() {
                USER_FLAG_PINYIN_LEARN | USER_FLAG_AUTO_CODED
            } else {
                USER_FLAG_PINYIN_LEARN | USER_FLAG_PINYIN_ONLY
            }
        } else {
            USER_FLAG_LEARNED
        };
        self.learn_selection(
            &req.text,
            req.wubi_code.as_deref(),
            req.pinyin_key.as_deref(),
            flags,
            req.now,
        )
        .map(|_| true)
        .map_err(|e| LexiconError::new(e.to_string()))
    }

    fn add_auto_phrase(&mut self, req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
        if self.word_state(&req.text, &req.wubi_code) != WordState::Absent {
            return Ok(false);
        }
        let pinyin = if req.pinyin_key.is_empty() {
            None
        } else {
            Some(req.pinyin_key.as_str())
        };
        self.upsert_word(
            &req.text,
            Some(&req.wubi_code),
            pinyin,
            req.weight,
            USER_FLAG_AUTO_PHRASE | USER_FLAG_AUTO_CODED,
            req.now,
        )
        .map(|_| true)
        .map_err(|e| LexiconError::new(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec_upsert() -> JournalRecord {
        JournalRecord::upsert(
            7,
            1_800_000_000,
            USER_FLAG_MANUAL | USER_FLAG_AUTO_CODED,
            42,
            "eigt",
            "peng'pai'wu'bi",
            "鹏派五笔",
        )
    }

    #[test]
    fn header_roundtrip_and_errors() {
        let h = encode_journal_header();
        assert_eq!(&h[0..4], b"PPJB");
        assert_eq!(h[4..6], 1u16.to_le_bytes());
        assert_eq!(h[6..8], 0u16.to_le_bytes());
        assert_eq!(h[8..12], 16u32.to_le_bytes());
        let parsed = decode_journal_header(&h).unwrap();
        assert_eq!(
            parsed,
            JournalHeader {
                major: 1,
                minor: 0,
                header_size: 16
            }
        );
        // 过短 / 魔数 / CRC / 版本 / header_size
        assert!(matches!(
            decode_journal_header(&h[..15]),
            Err(UserError::BadHeader(_))
        ));
        let mut bad = h;
        bad[0] = b'X';
        assert!(matches!(
            decode_journal_header(&bad),
            Err(UserError::BadHeader(_))
        ));
        let mut bad = h;
        bad[12] ^= 0xFF;
        assert!(matches!(
            decode_journal_header(&bad),
            Err(UserError::BadHeader(_))
        ));
        let mut bad = h;
        bad[4] = 2;
        let crc = crc32c(&bad[0..12]);
        bad[12..16].copy_from_slice(&crc.to_le_bytes());
        assert!(matches!(
            decode_journal_header(&bad),
            Err(UserError::BadHeader(_))
        ));
        let mut bad = h;
        bad[8] = 32;
        let crc = crc32c(&bad[0..12]);
        bad[12..16].copy_from_slice(&crc.to_le_bytes());
        assert!(matches!(
            decode_journal_header(&bad),
            Err(UserError::BadHeader(_))
        ));
    }

    #[test]
    fn record_roundtrip_variants() {
        for rec in [
            rec_upsert(),
            JournalRecord::upsert(1, 0, USER_FLAG_PINYIN_LEARN, 1, "", "", "嗯"),
            JournalRecord::upsert(2, 5, USER_FLAG_PINYIN_ONLY, 65_535, "", "ni'hao", "你好"),
            JournalRecord::tombstone(3, 9, "eigt", "鹏派五笔"),
            JournalRecord::tombstone(4, 9, "", "纯拼音词"),
            // 非 BMP 字符（4 字节 UTF-8 / 代理对）
            JournalRecord::upsert(5, 6, USER_FLAG_MANUAL, 3, "wqiy", "ni", "𠉎"),
        ] {
            let bytes = rec.encode().unwrap();
            let len = rd_u32(&bytes, 0) as usize;
            assert_eq!(bytes.len(), 4 + len + 4);
            let payload = &bytes[4..4 + len];
            assert_eq!(rd_u32(&bytes, 4 + len), crc32c(payload));
            let got = JournalRecord::decode(payload).unwrap();
            assert_eq!(got, rec);
        }
        // 上界：4 位码 + 64 字节拼音 + 32 个 2 字节 UTF-16 单元
        let max_units = "a".repeat(32);
        let max_py = "a".repeat(64);
        let rec = JournalRecord::upsert(1, 1, 0, 1, "abcd", &max_py, &max_units);
        let bytes = rec.encode().unwrap();
        let len = rd_u32(&bytes, 0) as usize;
        assert_eq!(len, JOURNAL_PAYLOAD_MIN + 4 + 64 + 64);
        assert!(len <= JOURNAL_MAX_PAYLOAD);
        assert_eq!(JournalRecord::decode(&bytes[4..4 + len]).unwrap(), rec);
    }

    #[test]
    fn record_decode_validation_rejects() {
        let bytes = rec_upsert().encode().unwrap();
        let len = rd_u32(&bytes, 0) as usize;
        let payload = &bytes[4..4 + len];

        // 载荷过短
        assert!(JournalRecord::decode(&payload[..JOURNAL_PAYLOAD_MIN - 1]).is_err());
        // 长度不符（多 1 字节）
        let mut longer = payload.to_vec();
        longer.push(0);
        assert!(JournalRecord::decode(&longer).is_err());
        // 未知 op
        let mut bad = payload.to_vec();
        bad[16] = 9;
        assert!(JournalRecord::decode(&bad).is_err());
        // upsert 权重 0 / 超界
        let mut bad = payload.to_vec();
        bad[19..23].copy_from_slice(&0u32.to_le_bytes());
        assert!(JournalRecord::decode(&bad).is_err());
        let mut bad = payload.to_vec();
        bad[19..23].copy_from_slice(&(USER_WEIGHT_MAX + 1).to_le_bytes());
        assert!(JournalRecord::decode(&bad).is_err());
        // flags 保留位
        let mut bad = payload.to_vec();
        bad[17..19].copy_from_slice(&0x8000u16.to_le_bytes());
        assert!(JournalRecord::decode(&bad).is_err());
        // 五笔码非小写/超长
        let rec_bad_code = JournalRecord {
            wubi_code: "ABCD".into(),
            ..rec_upsert()
        };
        assert!(rec_bad_code.validate().is_err());
        let rec_bad_code = JournalRecord {
            wubi_code: "abcde".into(),
            ..rec_upsert()
        };
        assert!(rec_bad_code.validate().is_err());
        // 拼音键不合法
        for py in ["ni''hao", "'ni", "ni'", "Ni", "ni hao", "ni-hao"] {
            let rec_bad = JournalRecord {
                pinyin_key: py.into(),
                ..rec_upsert()
            };
            assert!(rec_bad.validate().is_err(), "py={py}");
        }
        // 文本非法：空/空白/控制/超长
        for text in ["", "你 好", "你\n好", "a\u{7}b"] {
            let rec_bad = JournalRecord {
                text: text.into(),
                ..rec_upsert()
            };
            assert!(rec_bad.validate().is_err(), "text={text:?}");
        }
        let rec_long = JournalRecord {
            text: "a".repeat(33),
            ..rec_upsert()
        };
        assert!(rec_long.validate().is_err());
        // 仅拼音 + 非空五笔码 → 拒
        let rec_pin = JournalRecord::upsert(1, 1, USER_FLAG_PINYIN_ONLY, 1, "abcd", "", "你");
        assert!(rec_pin.validate().is_err());
        // 墓碑字段须空/0
        let mut t = JournalRecord::tombstone(1, 1, "eigt", "词");
        t.weight = 1;
        assert!(t.validate().is_err());
        let mut t = JournalRecord::tombstone(1, 1, "eigt", "词");
        t.flags = USER_FLAG_MANUAL;
        assert!(t.validate().is_err());
        let mut t = JournalRecord::tombstone(1, 1, "eigt", "词");
        t.pinyin_key = "ci".into();
        assert!(t.validate().is_err());
        // 编码非法记录也拒
        assert!(rec_pin.encode().is_err());
    }

    #[test]
    fn parse_journal_prefix_truncation_and_corruption() {
        let mut data = encode_journal_header().to_vec();
        let r1 = JournalRecord::upsert(
            1,
            100,
            USER_FLAG_MANUAL,
            1,
            "eigt",
            "peng'pai'wu'bi",
            "鹏派五笔",
        );
        let r2 = JournalRecord::upsert(2, 101, USER_FLAG_PINYIN_LEARN, 2, "", "ni'hao", "你好");
        let r3 = JournalRecord::tombstone(3, 102, "eigt", "鹏派五笔");
        data.extend(r1.encode().unwrap());
        let end1 = data.len();
        data.extend(r2.encode().unwrap());
        let end2 = data.len();
        data.extend(r3.encode().unwrap());
        let end3 = data.len();

        // 完整
        let p = parse_journal(&data).unwrap();
        assert_eq!(p.records, vec![r1.clone(), r2.clone(), r3.clone()]);
        assert_eq!(p.valid_len, end3);
        assert_eq!(p.tail_bytes, 0);

        // 空记录流（仅 Header）合法
        let p = parse_journal(&encode_journal_header()).unwrap();
        assert!(p.records.is_empty());
        assert_eq!(p.valid_len, 16);
        assert_eq!(p.tail_bytes, 0);

        // 截断在任意位置：有效前缀保留（header 之后）
        for cut in [
            15usize,
            16,
            17,
            19,
            end1,
            end1 + 1,
            end1 + 4,
            end2 - 1,
            end2,
            end2 + 5,
            end3 - 1,
        ] {
            let buf = &data[..cut];
            if cut < 16 {
                assert!(parse_journal(buf).is_err());
            } else {
                let p = parse_journal(buf).unwrap();
                assert!(p.valid_len <= cut);
                assert_eq!(p.tail_bytes, cut - p.valid_len);
                if cut >= end1 {
                    assert_eq!(p.records[0], r1);
                }
                if cut >= end2 {
                    assert!(p.records.len() >= 2);
                    assert_eq!(p.records[1], r2);
                }
                if cut < end3 {
                    assert!(p.records.len() <= 2);
                }
            }
        }

        // 尾部垃圾：追加任意字节
        let mut garbage = data.clone();
        garbage.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let p = parse_journal(&garbage).unwrap();
        assert_eq!(p.records, vec![r1.clone(), r2.clone(), r3.clone()]);
        assert_eq!(p.valid_len, end3);
        assert_eq!(p.tail_bytes, 4);

        // 翻 1 字节（记录载荷/CRC/长度字段）：从该记录起视为尾部
        for flip in [end1 + 2, end2 - 1, end1 + 4 + 3] {
            let mut bad = data.clone();
            bad[flip] ^= 0x01;
            let p = parse_journal(&bad).unwrap();
            assert!(p.valid_len >= 16);
            assert!(p.tail_bytes > 0);
            assert_eq!(p.records.len(), 1, "flip at {flip}");
            assert_eq!(p.records[0], r1);
        }
        // 长度字段写成 0 / 超大：在此停止
        for bad_len in [0u32, 3, JOURNAL_MAX_PAYLOAD as u32 + 1, u32::MAX] {
            let mut bad = data[..end1 + 8].to_vec();
            bad[end1..end1 + 4].copy_from_slice(&bad_len.to_le_bytes());
            let p = parse_journal(&bad).unwrap();
            assert_eq!(p.records, vec![r1.clone()]);
            assert_eq!(p.valid_len, end1);
            assert_eq!(p.tail_bytes, 8);
        }
        // Header 损坏 → Err（调用方回退 ppwb）
        let mut bad = data.clone();
        bad[12] ^= 0xFF;
        assert!(matches!(parse_journal(&bad), Err(UserError::BadHeader(_))));
    }

    #[test]
    fn pinyin_keys_derivation() {
        let e = |text: &str, py: &str| UserEntry {
            text: text.into(),
            wubi_code: String::new(),
            pinyin_key: py.into(),
            weight: 1,
            flags: USER_FLAG_MANUAL,
            updated_at: 0,
        };
        // 单字 → 单字音节键
        assert_eq!(
            e("你", "ni").pinyin_keys(),
            vec![(PY_KIND_SINGLE, "ni".to_string())]
        );
        // 多字全拼键 → 全拼 + 简拼
        assert_eq!(
            e("你好", "ni'hao").pinyin_keys(),
            vec![
                (PY_KIND_FULL, "ni'hao".to_string()),
                (PY_KIND_INITIAL, "nh".to_string())
            ]
        );
        assert_eq!(
            e("鹏派五笔", "peng'pai'wu'bi").pinyin_keys(),
            vec![
                (PY_KIND_FULL, "peng'pai'wu'bi".to_string()),
                (PY_KIND_INITIAL, "ppwb".to_string())
            ]
        );
        // 多字无分隔 → 视为简拼键
        assert_eq!(
            e("中国人民", "zgrm").pinyin_keys(),
            vec![(PY_KIND_INITIAL, "zgrm".to_string())]
        );
        // 空拼音键 → 无
        assert!(e("词", "").pinyin_keys().is_empty());
    }

    #[test]
    fn derive_pinyin_key_from_embedded_chars() {
        assert_eq!(derive_pinyin_key("你"), "ni");
        assert_eq!(derive_pinyin_key("你好"), "ni'hao");
        // 含无拼音生僻字 → 空串
        assert_eq!(derive_pinyin_key("𠉎"), "");
        // 输入校验
        assert!(validate_user_text("你好").is_ok());
        assert!(validate_user_text("").is_err());
        assert!(validate_wubi_code("eigt").is_ok());
        assert!(validate_wubi_code("").is_ok());
        assert!(validate_wubi_code("eig").is_ok());
        assert!(validate_wubi_code("EIGT").is_err());
        assert!(validate_wubi_code("eigtx").is_err());
        assert!(validate_pinyin_key("peng'pai'wu'bi").is_ok());
        assert!(validate_pinyin_key("").is_ok());
        assert!(validate_pinyin_key("ni''hao").is_err());
    }
}
