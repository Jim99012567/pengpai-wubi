//! 词库格式（`ppwb` / `pppy`）、只读映射、导入导出与校验。
//!
//! 当前进度（M1）：
//! - T1.4：`ppwb`（五笔词库 v1）格式——[`ppwb`] 模块（Header/starts/entries/strings/topk/meta/CRC32C、
//!   只读视图 [`PpwbView`] / 只读映射 [`PpwbDict`]、构建器 [`PpwbBuilder`]、校验 [`validate_ppwb`]）；
//!   [`crc32c`] 为自实现的 CRC-32C（`crc32fast` 是 IEEE CRC-32，不适用）。
//! - T1.7：`pppy`（拼音词库 v1）格式——[`pppy`] 模块（Header/KeyRec/EntryRec/键池/字符串池/meta/CRC32C、
//!   只读视图 [`PppyView`] / 只读映射 [`PppyDict`]、构建器 [`PppyBuilder`]、校验 [`validate_pppy`]、
//!   精确/前缀查询 [`PpyHit`]）；`pppy` 的常量与 `ppwb` 同名者不重复导出到 crate 根，
//!   请用 `pp_dict::pppy::*` 访问。
//! - T1.9：用户层 [`user`]（`user.ppjb` 追加日志 + `user.ppwb` 重建式快照、文件锁、20 条/5 秒
//!   落盘节流、跨进程合并/墓碑不复活、学习加成视图 `UserBoost`/`UserPinyinLookup`）。
//! - T1.10：[`importer`]（通用文本列序识别 + 自动编码 + 去重合并 + `import-report.json`；
//!   用户词库/ppwb 文本导出与 round-trip）。

pub mod crc32c;
pub mod importer;
pub mod pppy;
pub mod ppwb;
pub mod user;

pub use crc32c::{crc32c, crc32c_update};
pub use importer::{
    apply_to_store, auto_encode_wubi, derive_pinyin_key, export_ppwb_rows, export_text,
    export_user_rows, import_text, ApplyStats, DroppedSample, ExportRow, ImportDoc, ImportEntry,
    ImportReport, ImportStats, ReportContext, ReportSample, TextImportOptions, TextLayout,
    DEFAULT_IMPORT_WEIGHT, DROPPED_SAMPLE_LIMIT, IMPORT_SCHEMA, REPORT_SAMPLE_LIMIT,
};
pub use pppy::{
    fuzz_parse_pppy, validate_pppy, EntryRecord, KeyRecord, PppyBuildError, PppyBuildStats,
    PppyBuilder, PppyBuilt, PppyDict, PppyError, PppyHeader, PppyView, PpyHit, DEFAULT_QUERY_LIMIT,
    ENTRY_FLAG_CHAR, ENTRY_FLAG_WORD, KIND_FULL, KIND_INITIAL, KIND_SINGLE, MAX_QUERY_LIMIT,
    PREFIX_MAX_KEYS, PREFIX_PER_KEY_LIMIT,
};
pub use ppwb::{
    code_slot, fuzz_parse_ppwb, prefix_slot_range, slot_code, topk_row, validate_ppwb, BuildError,
    Entry, PpwbBuildStats, PpwbBuilder, PpwbBuilt, PpwbDict, PpwbError, PpwbHeader, PpwbView,
    EMPTY_INDEX, ENTRY_FLAG_AUTO, ENTRY_FLAG_JIAN, ENTRY_FLAG_MASK, ENTRY_FLAG_PHRASE,
    ENTRY_FLAG_PINYIN_ONLY, ENTRY_SIZE, HEADER_FLAG_AUTO, HEADER_OFFSET, HEADER_SIZE, KIND_WUBI86,
    MAGIC, MAJOR, MAX_TEXT_UNITS, MINOR, SLOT_COUNT, STARTS_COUNT, TOPK_K, TOPK_ROWS,
};
pub use user::{
    decode_journal_header, encode_journal_header, parse_journal, seed_default_store_if_missing,
    validate_pinyin_key, validate_user_text, validate_wubi_code, JournalHeader, JournalRecord,
    ParsedJournal, UserBoost, UserEntry, UserError, UserPinyinLookup, UserStore, UserWubiHit,
    JOURNAL_FILE, JOURNAL_HEADER_SIZE, JOURNAL_MAGIC, JOURNAL_MAJOR, JOURNAL_MINOR, LOCK_FILE,
    MAX_USER_ENTRIES, OP_TOMBSTONE, OP_UPSERT, SNAPSHOT_FILE, THROTTLE_INTERVAL_SECS, THROTTLE_OPS,
    USER_FLAG_AUTO_CODED, USER_FLAG_AUTO_PHRASE, USER_FLAG_IMPORTED, USER_FLAG_LEARNED,
    USER_FLAG_MANUAL, USER_FLAG_MASK, USER_FLAG_PINYIN_LEARN, USER_FLAG_PINYIN_ONLY,
    USER_WEIGHT_MAX,
};

// ---------------------------------------------------------------------------
// 混输引擎适配（T1.8）：把 pppy 查询以 pp_core::PinyinLookup 暴露给状态机
// ---------------------------------------------------------------------------

fn to_core_hit(h: PpyHit) -> pp_core::PinyinHit {
    pp_core::PinyinHit {
        text: h.text,
        key: h.key,
        kind: h.kind,
        flags: h.flags,
        weight: h.weight,
    }
}

impl pp_core::PinyinLookup for PppyDict {
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<pp_core::PinyinHit> {
        PppyDict::exact_hits(self, key, kind, limit)
            .into_iter()
            .map(to_core_hit)
            .collect()
    }

    fn prefix(&self, prefix: &str, kind: u16, limit: usize) -> Vec<pp_core::PinyinHit> {
        PppyDict::prefix_hits(self, prefix, kind, limit)
            .into_iter()
            .map(to_core_hit)
            .collect()
    }
    fn has_longer_continuation(&self, stripped_prefix: &str) -> Option<bool> {
        Some(PppyDict::has_longer_continuation(self, stripped_prefix))
    }
}

impl pp_core::PinyinLookup for PppyView<'_> {
    fn exact(&self, key: &str, kind: u16, limit: usize) -> Vec<pp_core::PinyinHit> {
        PppyView::exact_hits(self, key, kind, limit)
            .into_iter()
            .map(to_core_hit)
            .collect()
    }

    fn prefix(&self, prefix: &str, kind: u16, limit: usize) -> Vec<pp_core::PinyinHit> {
        PppyView::prefix_hits(self, prefix, kind, limit)
            .into_iter()
            .map(to_core_hit)
            .collect()
    }
    fn has_longer_continuation(&self, stripped_prefix: &str) -> Option<bool> {
        Some(PppyView::has_longer_continuation(self, stripped_prefix))
    }
}
