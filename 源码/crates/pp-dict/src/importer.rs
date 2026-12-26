//! 词库导入/导出（T1.10，开发文档 §6.5 / §6.6）。
//!
//! 纯 Rust 逻辑（不依赖 `encoding_rs`；字节解码/编码在 `pp-convert` EXE 内完成）：
//! - 文本导入 [`import_text`]：已解码的字符串 → 自动识别列序（`编码 词` / `词 编码` /
//!   仅词条自动编码），TAB/空格分隔，可选第三列权重，`#` 注释与空行跳过；编码小写化、文本去
//!   控制/空白字符、非法编码/空词/超长（>32 UTF-16 单元）丢弃计数；同 `(词, 码)` 去重取高权重。
//! - 自动编码 [`auto_encode_wubi`]：按五笔 86 词组取码规则（单字全码；2 字各取前两码；3 字取
//!   「1+1+2」；≥4 字取前 3 字首码 + 末字首码），全部来自内嵌 `data/wubi86` 单字全码表；
//!   无码词条自动编码成功时标 `auto_coded`（入库 flag `USER_FLAG_AUTO_CODED`）。
//! - 拼音键 [`derive_pinyin_key`]：按 `data/pinyin` 单字主音连接 `'`（缺失任一单字拼音或超 64
//!   字节则留空；不阻塞导入）。
//! - 入库 [`apply_to_store`]：经 `UserStore::upsert_word` 合并（保留已有更高权重用户词、flags
//!   按位或、拼音非空更新、墓碑复活）；返回新增/更新/未变计数。
//! - 报告 [`ImportReport`]：`import-report.json`（无 serde，自写确定性 JSON；读入/有效/丢弃分类/
//!   自动编码/合并/入库计数 + 抽检样本 + 丢弃样本）。
//! - 导出 [`export_user_rows`] / [`export_ppwb_rows`] / [`export_text`]：`词\t编码\t权重`
//!   （无码用户词写 `-`），供 round-trip 与备份迁移。

use std::collections::HashMap;

pub use pp_core::auto_phrase::{auto_encode_wubi, derive_pinyin_key};

use crate::ppwb::{slot_code, PpwbDict, SLOT_COUNT};
use crate::user::{
    validate_user_text, validate_wubi_code, UserError, UserStore, USER_FLAG_AUTO_CODED,
    USER_FLAG_IMPORTED, USER_FLAG_MANUAL, USER_FLAG_PINYIN_ONLY, USER_WEIGHT_MAX,
};

/// 报告 schema 版本。
pub const IMPORT_SCHEMA: u32 = 1;
/// 报告抽检样本上限。
pub const REPORT_SAMPLE_LIMIT: usize = 8;
/// 报告丢弃样本上限。
pub const DROPPED_SAMPLE_LIMIT: usize = 8;
/// 丢弃样本原始行最大字符数。
pub const MAX_DROPPED_RAW_CHARS: usize = 80;
/// 无权重列时的默认权重。
pub const DEFAULT_IMPORT_WEIGHT: u32 = 1;

// ---------------------------------------------------------------------------
// 类型
// ---------------------------------------------------------------------------

/// 文本列序（自动识别结果）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextLayout {
    /// `编码 词 [权重]`（常见词典导出文本列序）。
    CodeWord,
    /// `词 编码 [权重]`（通用文本）。
    WordCode,
    /// 仅 `词`（无码来源，自动编码）。
    WordOnly,
}

impl TextLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            TextLayout::CodeWord => "code-word",
            TextLayout::WordCode => "word-code",
            TextLayout::WordOnly => "word-only",
        }
    }
}

/// 文本导入选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextImportOptions {
    /// `#` 开头行视为注释跳过（默认 true）。
    pub allow_comments: bool,
    /// 无码/`-` 词条自动编码（默认 true；关闭则计入 `auto_code_failed`）。
    pub auto_code: bool,
    /// 无权重列时的默认权重（1..=65535；越界按边界取）。
    pub default_weight: u32,
}

impl Default for TextImportOptions {
    fn default() -> Self {
        Self {
            allow_comments: true,
            auto_code: true,
            default_weight: DEFAULT_IMPORT_WEIGHT,
        }
    }
}

/// 解析/去重后的待导入词条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportEntry {
    pub text: String,
    /// 五笔码；当前所有成功解析条目均有码（自动编码失败会丢弃），保留 `Option` 兼容后续来源。
    pub wubi_code: Option<String>,
    /// 拼音键（空串=无；单字主音/多字以 `'` 连接）。
    pub pinyin_key: String,
    /// 权重 1..=65535。
    pub weight: u32,
    /// 五笔码是否由自动编码得到（显式码与自动码同键合并时以显式为准则为 false）。
    pub auto_coded: bool,
}

/// 导入解析统计（文本/二进制共用；`read` 为文本非空非注释行数或二进制记录数）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportStats {
    pub read: u64,
    pub valid: u64,
    pub invalid_code: u64,
    pub invalid_word: u64,
    pub invalid_fields: u64,
    pub too_long: u64,
    pub invalid_weight: u64,
    pub sanitized: u64,
    pub weight_adjusted: u64,
    pub duplicates_merged: u64,
    pub auto_coded: u64,
    pub auto_code_failed: u64,
    pub comments_skipped: u64,
    pub blank_skipped: u64,
}

/// 丢弃样本（最多 [`DROPPED_SAMPLE_LIMIT`] 条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedSample {
    /// 1 起行号（文本）或 1 起记录号（二进制）。
    pub at: u64,
    pub reason: &'static str,
    /// 原始行/词条文本（截断到 [`MAX_DROPPED_RAW_CHARS`] 字符）。
    pub raw: String,
}

/// 一次导入的解析产物（未入库）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDoc {
    pub entries: Vec<ImportEntry>,
    /// 文本列序；二进制为 `None`。
    pub layout: Option<TextLayout>,
    pub stats: ImportStats,
    pub dropped: Vec<DroppedSample>,
}

/// 入库统计。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApplyStats {
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
}

/// 文本中一条通过基础校验的原始记录。
struct RawRecord {
    at: u64,
    text: String,
    code_raw: Option<String>,
    weight: u32,
}

// ---------------------------------------------------------------------------
// 校验/清洗工具
// ---------------------------------------------------------------------------

fn clamp_weight(w: u32) -> (u32, bool) {
    if w == 0 || w > USER_WEIGHT_MAX {
        (w.clamp(1, USER_WEIGHT_MAX), true)
    } else {
        (w, false)
    }
}

fn truncate_raw(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= MAX_DROPPED_RAW_CHARS {
            break;
        }
        out.push(ch);
    }
    out
}

fn push_dropped(dropped: &mut Vec<DroppedSample>, at: u64, reason: &'static str, raw: &str) {
    if dropped.len() < DROPPED_SAMPLE_LIMIT {
        dropped.push(DroppedSample {
            at,
            reason,
            raw: truncate_raw(raw),
        });
    }
}

/// 去除词条内控制字符与空白字符；返回 `(cleaned, changed)`。
fn clean_word(raw: &str) -> (String, bool) {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect();
    let changed = cleaned != raw;
    (cleaned, changed)
}

fn is_code_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_alphabetic())
}

// ---------------------------------------------------------------------------
// 文本导入
// ---------------------------------------------------------------------------

fn detect_layout(rows: &[(u64, Vec<String>, String)]) -> Option<TextLayout> {
    if rows.is_empty() {
        return None;
    }
    if rows.iter().all(|(_, f, _)| f.len() == 1) {
        return Some(TextLayout::WordOnly);
    }
    let mut code_first = 0usize;
    let mut word_first = 0usize;
    for (_, f, _) in rows {
        if f.len() == 2 || f.len() == 3 {
            if is_code_token(&f[0]) {
                code_first += 1;
            }
            if is_code_token(&f[1]) {
                word_first += 1;
            }
        }
    }
    if word_first > code_first {
        Some(TextLayout::WordCode)
    } else {
        Some(TextLayout::CodeWord)
    }
}

/// 解析并去重文本词库（已解码为 `&str`；BOM 字符容忍）。
///
/// 列序：全为单字段 → [`TextLayout::WordOnly`]（自动编码）；否则按第 1/2 字段像「1–4 位字母
/// 码」的行数判定 `CodeWord` / `WordCode`（平局默认 `CodeWord`）。
pub fn import_text(text: &str, options: &TextImportOptions) -> ImportDoc {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut stats = ImportStats::default();
    let mut dropped: Vec<DroppedSample> = Vec::new();
    let mut rows: Vec<(u64, Vec<String>, String)> = Vec::new();
    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_no = idx as u64 + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            stats.blank_skipped += 1;
            continue;
        }
        if options.allow_comments && trimmed.starts_with('#') {
            stats.comments_skipped += 1;
            continue;
        }
        let mut fields: Vec<String> = if trimmed.contains('\t') {
            trimmed.split('\t').map(|s| s.trim().to_string()).collect()
        } else {
            trimmed.split_whitespace().map(|s| s.to_string()).collect()
        };
        if trimmed.contains('\t') {
            while fields.last().is_some_and(|x| x.is_empty()) {
                fields.pop();
            }
        }
        rows.push((line_no, fields, truncate_raw(trimmed)));
    }
    stats.read = rows.len() as u64;
    let layout = detect_layout(&rows);
    let mut raw_records: Vec<RawRecord> = Vec::new();
    if let Some(layout) = layout {
        for (line_no, fields, raw) in &rows {
            let (word_raw, code_raw, weight) = match layout {
                TextLayout::WordOnly => {
                    if fields.len() != 1 {
                        stats.invalid_fields += 1;
                        push_dropped(&mut dropped, *line_no, "invalid_fields", raw);
                        continue;
                    }
                    let (w, adjusted) = clamp_weight(options.default_weight);
                    if adjusted {
                        stats.weight_adjusted += 1;
                    }
                    (fields[0].as_str(), None, w)
                }
                TextLayout::CodeWord | TextLayout::WordCode => {
                    if fields.len() != 2 && fields.len() != 3 {
                        stats.invalid_fields += 1;
                        push_dropped(&mut dropped, *line_no, "invalid_fields", raw);
                        continue;
                    }
                    let (code_s, word_s) = if layout == TextLayout::CodeWord {
                        (fields[0].as_str(), fields[1].as_str())
                    } else {
                        (fields[1].as_str(), fields[0].as_str())
                    };
                    let weight = if fields.len() == 3 {
                        match fields[2].parse::<u32>() {
                            Ok(w) => {
                                let (w, adjusted) = clamp_weight(w);
                                if adjusted {
                                    stats.weight_adjusted += 1;
                                }
                                w
                            }
                            Err(_) => {
                                stats.invalid_weight += 1;
                                push_dropped(&mut dropped, *line_no, "invalid_weight", raw);
                                continue;
                            }
                        }
                    } else {
                        let (w, adjusted) = clamp_weight(options.default_weight);
                        if adjusted {
                            stats.weight_adjusted += 1;
                        }
                        w
                    };
                    let code = if code_s == "-" || code_s.is_empty() {
                        None
                    } else {
                        let lower = code_s.to_ascii_lowercase();
                        if lower.is_empty() || validate_wubi_code(&lower).is_err() {
                            stats.invalid_code += 1;
                            push_dropped(&mut dropped, *line_no, "invalid_code", raw);
                            continue;
                        }
                        Some(lower)
                    };
                    (word_s, code, weight)
                }
            };
            let (cleaned, changed) = clean_word(word_raw);
            if changed {
                stats.sanitized += 1;
            }
            if cleaned.is_empty() || validate_user_text(&cleaned).is_err() {
                // 先区分超长与空/非法
                if cleaned.encode_utf16().count() > 32 && !cleaned.is_empty() {
                    stats.too_long += 1;
                    push_dropped(&mut dropped, *line_no, "too_long", raw);
                } else {
                    stats.invalid_word += 1;
                    push_dropped(&mut dropped, *line_no, "invalid_word", raw);
                }
                continue;
            }
            raw_records.push(RawRecord {
                at: *line_no,
                text: cleaned,
                code_raw,
                weight,
            });
        }
    }
    let entries = resolve_records(raw_records, options.auto_code, &mut stats, &mut dropped);
    ImportDoc {
        entries,
        layout,
        stats,
        dropped,
    }
}

fn resolve_records(
    rows: Vec<RawRecord>,
    auto_code: bool,
    stats: &mut ImportStats,
    dropped: &mut Vec<DroppedSample>,
) -> Vec<ImportEntry> {
    let mut entries: Vec<ImportEntry> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for raw in rows {
        let (code, auto_coded) = match raw.code_raw {
            Some(c) => (c, false),
            None => {
                if !auto_code {
                    stats.auto_code_failed += 1;
                    push_dropped(dropped, raw.at, "auto_code_failed", &raw.text);
                    continue;
                }
                match auto_encode_wubi(&raw.text) {
                    Some(c) => {
                        stats.auto_coded += 1;
                        (c, true)
                    }
                    None => {
                        stats.auto_code_failed += 1;
                        push_dropped(dropped, raw.at, "auto_code_failed", &raw.text);
                        continue;
                    }
                }
            }
        };
        let pinyin_key = derive_pinyin_key(&raw.text);
        let key = (raw.text.clone(), code.clone());
        if let Some(&idx) = index.get(&key) {
            let e: &mut ImportEntry = &mut entries[idx];
            if raw.weight > e.weight {
                e.weight = raw.weight;
            }
            if e.pinyin_key.is_empty() && !pinyin_key.is_empty() {
                e.pinyin_key = pinyin_key;
            }
            // 显式码与自动码同键合并：以显式码为准（不标 auto）
            e.auto_coded &= auto_coded;
            stats.duplicates_merged += 1;
        } else {
            index.insert(key, entries.len());
            entries.push(ImportEntry {
                text: raw.text,
                wubi_code: Some(code),
                pinyin_key,
                weight: raw.weight,
                auto_coded,
            });
        }
    }
    stats.valid = entries.len() as u64;
    entries
}

// ---------------------------------------------------------------------------
// 入库
// ---------------------------------------------------------------------------

/// 把解析结果写入用户词库（`USER_FLAG_MANUAL | USER_FLAG_IMPORTED`，自动编码再加
/// `USER_FLAG_AUTO_CODED`；无码加 `USER_FLAG_PINYIN_ONLY`）。
///
/// `dry_run=true` 不修改词库、返回全 0 统计。合并由 `UserStore::upsert_word` 完成：
/// 已有更高权重保留、flags 按位或、拼音非空更新、墓碑复活。
/// `updated` = 已有 active 且权重/flags/拼音键发生变化；`unchanged` = 三者均未变。
pub fn apply_to_store(
    store: &mut UserStore,
    entries: &[ImportEntry],
    now: u64,
    dry_run: bool,
) -> Result<ApplyStats, UserError> {
    let mut stats = ApplyStats::default();
    if dry_run {
        return Ok(stats);
    }
    for e in entries {
        let code = e.wubi_code.as_deref();
        let mut flags = USER_FLAG_MANUAL | USER_FLAG_IMPORTED;
        if e.auto_coded {
            flags |= USER_FLAG_AUTO_CODED;
        }
        if code.is_none() {
            flags |= USER_FLAG_PINYIN_ONLY;
        }
        let code_str = code.unwrap_or("");
        let pinyin = if e.pinyin_key.is_empty() {
            None
        } else {
            Some(e.pinyin_key.as_str())
        };
        let before = store.entry(&e.text, code_str).cloned();
        if let Some(old) = &before {
            // 与 UserStore::upsert_word 合并结果一致则跳过写操作（重复导入零写入、不改时间戳）
            let merged_weight = old.weight.max(e.weight);
            let merged_flags = old.flags | flags;
            let merged_pinyin = if e.pinyin_key.is_empty() {
                old.pinyin_key.as_str()
            } else {
                e.pinyin_key.as_str()
            };
            if merged_weight == old.weight
                && merged_flags == old.flags
                && merged_pinyin == old.pinyin_key
            {
                stats.unchanged += 1;
                continue;
            }
            store.upsert_word(&e.text, code, pinyin, e.weight, flags, now)?;
            stats.updated += 1;
        } else {
            store.upsert_word(&e.text, code, pinyin, e.weight, flags, now)?;
            stats.added += 1;
        }
    }
    Ok(stats)
}

// ---------------------------------------------------------------------------
// 报告 JSON
// ---------------------------------------------------------------------------

/// 报告上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportContext {
    /// `text` 等来源标签。
    pub source: String,
    /// 输入文件名（不含目录；隐私）。
    pub input: String,
    /// 文本编码标签（二进制为 `None`）。
    pub encoding: Option<String>,
    pub dry_run: bool,
}

/// 抽检样本（报告用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportSample {
    pub text: String,
    pub code: String,
    pub weight: u32,
    pub pinyin_key: String,
    pub auto_coded: bool,
}

/// `import-report.json` 数据模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub schema: u32,
    pub source: String,
    pub input: String,
    pub encoding: Option<String>,
    pub layout: Option<String>,
    pub dry_run: bool,
    pub stats: ImportStats,
    pub apply: ApplyStats,
    pub samples: Vec<ReportSample>,
    pub dropped: Vec<DroppedSample>,
}

impl ImportReport {
    pub fn from_doc(doc: &ImportDoc, ctx: ReportContext, apply: ApplyStats) -> Self {
        let samples = doc
            .entries
            .iter()
            .take(REPORT_SAMPLE_LIMIT)
            .map(|e| ReportSample {
                text: e.text.clone(),
                code: e.wubi_code.clone().unwrap_or_default(),
                weight: e.weight,
                pinyin_key: e.pinyin_key.clone(),
                auto_coded: e.auto_coded,
            })
            .collect();
        Self {
            schema: IMPORT_SCHEMA,
            source: ctx.source,
            input: ctx.input,
            encoding: ctx.encoding,
            layout: doc.layout.map(|l| l.as_str().to_string()),
            dry_run: ctx.dry_run,
            stats: doc.stats.clone(),
            apply,
            samples,
            dropped: doc.dropped.clone(),
        }
    }

    /// 输出确定性 UTF-8 JSON（2 空格缩进，末尾换行；键顺序固定；非 ASCII 原样保留）。
    pub fn to_json(&self) -> String {
        use std::fmt::Write as _;
        let mut s = String::new();
        let _ = writeln!(s, "{{");
        let _ = writeln!(s, "  \"schema\": {},", self.schema);
        let _ = writeln!(s, "  \"source\": {},", json_str(&self.source));
        let _ = writeln!(s, "  \"input\": {},", json_str(&self.input));
        match &self.encoding {
            Some(e) => {
                let _ = writeln!(s, "  \"encoding\": {},", json_str(e));
            }
            None => {
                let _ = writeln!(s, "  \"encoding\": null,");
            }
        }
        match &self.layout {
            Some(l) => {
                let _ = writeln!(s, "  \"layout\": {},", json_str(l));
            }
            None => {
                let _ = writeln!(s, "  \"layout\": null,");
            }
        }
        let _ = writeln!(s, "  \"dry_run\": {},", self.dry_run);
        let _ = writeln!(s, "  \"counts\": {{");
        let st = &self.stats;
        let items: [(&str, u64); 17] = [
            ("read", st.read),
            ("valid", st.valid),
            ("invalid_code", st.invalid_code),
            ("invalid_word", st.invalid_word),
            ("invalid_fields", st.invalid_fields),
            ("too_long", st.too_long),
            ("invalid_weight", st.invalid_weight),
            ("sanitized", st.sanitized),
            ("weight_adjusted", st.weight_adjusted),
            ("duplicates_merged", st.duplicates_merged),
            ("auto_coded", st.auto_coded),
            ("auto_code_failed", st.auto_code_failed),
            ("comments_skipped", st.comments_skipped),
            ("blank_skipped", st.blank_skipped),
            ("store_added", self.apply.added),
            ("store_updated", self.apply.updated),
            ("store_unchanged", self.apply.unchanged),
        ];
        for (i, (k, v)) in items.iter().enumerate() {
            let comma = if i + 1 == items.len() { "" } else { "," };
            let _ = writeln!(s, "    \"{k}\": {v}{comma}");
        }
        let _ = writeln!(s, "  }},");
        if self.samples.is_empty() {
            let _ = writeln!(s, "  \"samples\": [],");
        } else {
            let _ = writeln!(s, "  \"samples\": [");
            for (i, e) in self.samples.iter().enumerate() {
                let comma = if i + 1 == self.samples.len() { "" } else { "," };
                let _ = writeln!(
                    s,
                    "    {{\"text\": {}, \"code\": {}, \"weight\": {}, \"pinyin_key\": {}, \"auto_coded\": {}}}{comma}",
                    json_str(&e.text),
                    json_str(&e.code),
                    e.weight,
                    json_str(&e.pinyin_key),
                    e.auto_coded
                );
            }
            let _ = writeln!(s, "  ],");
        }
        if self.dropped.is_empty() {
            let _ = writeln!(s, "  \"dropped_samples\": []");
        } else {
            let _ = writeln!(s, "  \"dropped_samples\": [");
            for (i, d) in self.dropped.iter().enumerate() {
                let comma = if i + 1 == self.dropped.len() { "" } else { "," };
                let _ = writeln!(
                    s,
                    "    {{\"at\": {}, \"reason\": {}, \"raw\": {}}}{comma}",
                    d.at,
                    json_str(d.reason),
                    json_str(&d.raw)
                );
            }
            let _ = writeln!(s, "  ]");
        }
        let _ = writeln!(s, "}}");
        s
    }
}

fn json_str(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// 导出
// ---------------------------------------------------------------------------

/// 导出一行（`词\t编码\t权重`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRow {
    pub word: String,
    pub code: String,
    pub weight: u32,
}

fn cmp_text_utf16(a: &str, b: &str) -> std::cmp::Ordering {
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

/// 导出格式化为文本：每行 `词\t编码\t权重\n`（无码词编码列写 `-`；不写表头）。
pub fn export_text(rows: &[ExportRow]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for r in rows {
        let code = if r.code.is_empty() { "-" } else { &r.code };
        let _ = writeln!(out, "{}\t{}\t{}", r.word, code, r.weight);
    }
    out
}

/// 用户词库 active 词条 → 导出行（按 文本 UTF-16 → 编码 排序，`UserStore::entries` 已有序）。
pub fn export_user_rows(store: &UserStore) -> Vec<ExportRow> {
    store
        .entries()
        .into_iter()
        .map(|e| ExportRow {
            word: e.text,
            code: e.wubi_code,
            weight: e.weight,
        })
        .collect()
}

/// `ppwb` 词库 → 导出行（全部槽位，按 文本 UTF-16 → 编码 排序；权重为原始权重）。
pub fn export_ppwb_rows(dict: &PpwbDict) -> Vec<ExportRow> {
    let mut rows = Vec::new();
    for slot in 0..SLOT_COUNT {
        let Some(range) = dict.slot_range(slot) else {
            continue;
        };
        if range.is_empty() {
            continue;
        }
        let Some(code) = slot_code(slot) else {
            continue;
        };
        for idx in range {
            let Some(ent) = dict.entry(idx) else {
                continue;
            };
            let Some(text) = dict.entry_text(idx) else {
                continue;
            };
            rows.push(ExportRow {
                word: text,
                code: code.clone(),
                weight: ent.weight,
            });
        }
    }
    rows.sort_by(|a, b| {
        cmp_text_utf16(&a.word, &b.word).then_with(|| a.code.as_bytes().cmp(b.code.as_bytes()))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> TextImportOptions {
        TextImportOptions::default()
    }

    #[test]
    fn text_code_word_layout_comments_weights() {
        let text = "\u{feff}# 注释行\r\n\r\naajt 工蜂\r\nabrk\t节操\t5\r\nadae  葳蕤  0\r\nadng 苦情 70000\r\n";
        let doc = import_text(text, &opts());
        assert_eq!(doc.layout, Some(TextLayout::CodeWord));
        let st = &doc.stats;
        assert_eq!(st.read, 4);
        assert_eq!(st.valid, 4);
        assert_eq!(st.comments_skipped, 1);
        assert_eq!(st.blank_skipped, 2, "CRLF 空行 + 末尾换行");
        assert_eq!(st.weight_adjusted, 2);
        assert_eq!(st.invalid_code + st.invalid_word + st.invalid_fields, 0);
        let e = &doc.entries;
        assert_eq!(e[0].text, "工蜂");
        assert_eq!(e[0].wubi_code.as_deref(), Some("aajt"));
        assert_eq!(e[0].weight, 1);
        assert_eq!(e[0].pinyin_key, "gong'feng");
        assert!(!e[0].auto_coded);
        assert_eq!(e[1].weight, 5);
        assert_eq!(e[2].weight, 1, "0 → 1");
        assert_eq!(e[3].weight, 65535, "超上限 → 65535");
    }

    #[test]
    fn text_word_code_layout_and_invalid_rows() {
        let text = "\
工蜂\taajt\t2
节操 abrk
人 ABCD
你好 Z9
badweight\tabcd\txyz
badfield\t
onlyword
";
        let doc = import_text(text, &opts());
        assert_eq!(doc.layout, Some(TextLayout::WordCode));
        let st = &doc.stats;
        assert_eq!(st.read, 7);
        assert_eq!(st.valid, 3, "工蜂(权重2) + 节操(默认1) + 人(ABCD→abcd)");
        assert_eq!(st.invalid_code, 1, "Z9");
        assert_eq!(st.invalid_fields, 2, "单字段行 badfield/onlyword");
        assert_eq!(st.invalid_weight, 1, "xyz");
        assert_eq!(doc.entries[0].text, "工蜂");
        assert_eq!(doc.entries[0].wubi_code.as_deref(), Some("aajt"));
        assert_eq!(doc.entries[0].weight, 2);
        assert_eq!(doc.entries[1].text, "节操");
        assert_eq!(doc.entries[1].wubi_code.as_deref(), Some("abrk"));
        assert_eq!(doc.entries[1].weight, 1);
        assert_eq!(doc.entries[1].pinyin_key, "jie'cao");
        assert_eq!(doc.entries[2].text, "人");
        assert_eq!(doc.entries[2].wubi_code.as_deref(), Some("abcd"));
    }

    #[test]
    fn text_sanitize_removes_whitespace_and_control() {
        // TAB 分隔：编码字段合法、词字段内含空格/控制字符 → 清洗并计数
        let doc = import_text("ab\t你 好\ncd\t工\u{7}蜂\n", &opts());
        assert_eq!(doc.layout, Some(TextLayout::CodeWord));
        assert_eq!(doc.stats.sanitized, 2);
        assert_eq!(doc.stats.valid, 2);
        assert_eq!(doc.entries[0].text, "你好");
        assert_eq!(doc.entries[1].text, "工蜂");
    }

    #[test]
    fn text_code_word_errors_too_long_and_uppercase() {
        let long_word = "一".repeat(33);
        let text = format!("ab\t你 好\ncd\t工\u{7}蜂\ng1\t词\nabcde\t词\nzzzz\t{long_word}\n");
        let doc = import_text(&text, &opts());
        assert_eq!(doc.layout, Some(TextLayout::CodeWord));
        let st = &doc.stats;
        assert_eq!(st.read, 5);
        assert_eq!(st.valid, 2);
        assert_eq!(st.invalid_code, 2, "g1 与超长码 abcde");
        assert_eq!(st.too_long, 1);
        assert_eq!(st.sanitized, 2);
        assert_eq!(st.invalid_word + st.invalid_fields + st.invalid_weight, 0);
        assert_eq!(doc.entries[0].text, "你好");
        assert_eq!(doc.entries[1].text, "工蜂");

        // 大写编码规范化为小写
        let doc = import_text("AABN\t工也\n", &opts());
        assert_eq!(doc.entries[0].wubi_code.as_deref(), Some("aabn"));
        // 空词（制表分隔空字段被去尾后成为单字段）→ 混合布局下 invalid_fields
        let doc = import_text("ab\t\ncd 词\n", &opts());
        assert_eq!(doc.stats.invalid_fields, 1);
        assert_eq!(doc.stats.valid, 1);
    }

    #[test]
    fn text_word_only_auto_encode_and_pinyin() {
        let text = "你好\n中国人\n鹏派五笔\n中华人民共和国\n节操\n工蜂\n";
        let doc = import_text(text, &opts());
        assert_eq!(doc.layout, Some(TextLayout::WordOnly));
        let pairs: Vec<(&str, &str)> = doc
            .entries
            .iter()
            .map(|e| (e.text.as_str(), e.wubi_code.as_deref().unwrap()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("你好", "wqvb"),
                ("中国人", "klww"),
                ("鹏派五笔", "eigt"),
                ("中华人民共和国", "kwwl"),
                ("节操", "abrk"),
                ("工蜂", "aajt")
            ]
        );
        assert!(doc.entries.iter().all(|e| e.auto_coded));
        assert_eq!(doc.stats.auto_coded, 6);
        assert_eq!(doc.entries[0].pinyin_key, "ni'hao");
        assert_eq!(doc.entries[1].pinyin_key, "zhong'guo'ren");
        assert_eq!(doc.entries[3].pinyin_key, "zhong'hua'ren'min'gong'he'guo");
        assert_eq!(doc.entries[4].pinyin_key, "jie'cao");
        assert_eq!(doc.entries[5].pinyin_key, "gong'feng");
    }

    #[test]
    fn text_missing_code_dash_auto_code_toggle_and_failure() {
        let doc = import_text("-\t你好\n-\t★\n", &opts());
        assert_eq!(doc.layout, Some(TextLayout::CodeWord));
        assert_eq!(doc.stats.valid, 1);
        assert_eq!(doc.stats.auto_coded, 1);
        assert_eq!(doc.stats.auto_code_failed, 1);
        assert_eq!(doc.entries[0].wubi_code.as_deref(), Some("wqvb"));
        assert!(doc.entries[0].auto_coded);
        assert_eq!(doc.dropped.len(), 1);
        assert_eq!(doc.dropped[0].reason, "auto_code_failed");

        let mut o = opts();
        o.auto_code = false;
        let doc = import_text("-\t你好\n", &o);
        assert!(doc.entries.is_empty());
        assert_eq!(doc.stats.auto_code_failed, 1);
        assert_eq!(doc.stats.valid, 0);

        let doc = import_text("你好\n", &o);
        assert_eq!(doc.layout, Some(TextLayout::WordOnly));
        assert_eq!(doc.stats.auto_code_failed, 1);
    }

    #[test]
    fn text_dedup_merge_auto_flag_and_explicit_wins() {
        let text = "你好\nwqvb\t你好\t3\nwqvb\t你好\t5\n";
        let doc = import_text(text, &opts());
        // 全 3 行都有 2/3 字段 → CodeWord（WordOnly 仅当全部单字段）
        assert_eq!(doc.layout, Some(TextLayout::CodeWord));
        assert_eq!(doc.stats.read, 3);
        // 第 1 行单字段 → invalid_fields；第 2/3 行同键合并取高权重 5，显式码覆盖自动标记
        assert_eq!(doc.stats.invalid_fields, 1);
        assert_eq!(doc.stats.valid, 1);
        assert_eq!(doc.stats.duplicates_merged, 1);
        assert_eq!(doc.entries[0].weight, 5);
        assert!(!doc.entries[0].auto_coded);

        // 纯 WordOnly 里的重复词：同键合并取高权重（默认权重相同）
        let doc = import_text("你好\n你好\n", &opts());
        assert_eq!(doc.stats.valid, 1);
        assert_eq!(doc.stats.duplicates_merged, 1);
        assert!(doc.entries[0].auto_coded);
    }

    #[test]
    fn text_pinyin_key_missing_char_is_empty() {
        // 㠭 在五笔字表但不在单字拼音表 → 拼音键留空，不阻塞导入
        let doc = import_text("aaaa\t㠭\n", &opts());
        assert_eq!(doc.layout, Some(TextLayout::CodeWord));
        assert_eq!(doc.stats.valid, 1);
        assert_eq!(doc.entries[0].pinyin_key, "");
        let doc = import_text("aaaa\t㠭工\n", &opts());
        assert_eq!(doc.entries[0].pinyin_key, "");
        // 单字 工 → 主音
        let doc = import_text("aaaa\t工\n", &opts());
        assert_eq!(doc.entries[0].pinyin_key, "gong");
    }

    #[test]
    fn auto_encode_rules_and_failures() {
        assert_eq!(auto_encode_wubi("你").as_deref(), Some("wqiy"));
        assert_eq!(auto_encode_wubi("好").as_deref(), Some("vbg"));
        assert_eq!(auto_encode_wubi("你好").as_deref(), Some("wqvb"));
        assert_eq!(auto_encode_wubi("中国人").as_deref(), Some("klww"));
        assert_eq!(auto_encode_wubi("鹏派五笔").as_deref(), Some("eigt"));
        assert_eq!(auto_encode_wubi("我的电脑").as_deref(), Some("trje"));
        assert_eq!(auto_encode_wubi(""), None);
        assert_eq!(auto_encode_wubi("★"), None);
        assert_eq!(auto_encode_wubi("你好★"), None);
    }

    #[test]
    fn report_json_structure_and_escaping() {
        let text = "aajt 工蜂\nbad! 词\n";
        let doc = import_text(text, &opts());
        let report = ImportReport::from_doc(
            &doc,
            ReportContext {
                source: "text".into(),
                input: "a.txt".into(),
                encoding: Some("utf-8".into()),
                dry_run: false,
            },
            ApplyStats {
                added: 1,
                updated: 0,
                unchanged: 0,
            },
        );
        let json = report.to_json();
        assert!(json.starts_with("{\n  \"schema\": 1,\n  \"source\": \"text\","));
        assert!(json.contains("\"input\": \"a.txt\""));
        assert!(json.contains("\"encoding\": \"utf-8\""));
        assert!(json.contains("\"layout\": \"code-word\""));
        assert!(json.contains("\"read\": 2,"));
        assert!(json.contains("\"valid\": 1,"));
        assert!(json.contains("\"invalid_code\": 1,"));
        assert!(json.contains("\"store_added\": 1,"));
        assert!(json.contains("\"samples\": [\n    {\"text\": \"工蜂\", \"code\": \"aajt\", \"weight\": 1, \"pinyin_key\": \"gong'feng\", \"auto_coded\": false}\n  ],"));
        assert!(json.contains("\"dropped_samples\": [\n    {\"at\": 2, \"reason\": \"invalid_code\", \"raw\": \"bad! 词\"}\n  ]"));
        assert!(json.ends_with("}\n"));

        // 转义：引号/反斜杠/控制字符（直接构造报告样本验证 json_str）
        assert_eq!(json_str("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
        let mut doc2 = doc.clone();
        doc2.entries.clear();
        doc2.dropped.clear();
        doc2.layout = None;
        let r2 = ImportReport::from_doc(
            &doc2,
            ReportContext {
                source: "text".into(),
                input: "x.txt".into(),
                encoding: None,
                dry_run: true,
            },
            ApplyStats::default(),
        );
        let j2 = r2.to_json();
        assert!(j2.contains("\"encoding\": null,"));
        assert!(j2.contains("\"layout\": null,"));
        assert!(j2.contains("\"dry_run\": true,"));
        assert!(j2.contains("\"samples\": [],"));
        assert!(j2.contains("\"dropped_samples\": []\n}\n"));
    }

    #[test]
    fn export_text_formatting() {
        let rows = vec![
            ExportRow {
                word: "工蜂".into(),
                code: "aajt".into(),
                weight: 1,
            },
            ExportRow {
                word: "纯拼音".into(),
                code: String::new(),
                weight: 3,
            },
        ];
        assert_eq!(export_text(&rows), "工蜂\taajt\t1\n纯拼音\t-\t3\n");
        // 导出文本可被 import_text 识别（词 编码 权重 布局）
        let doc = import_text(&export_text(&rows), &opts());
        assert_eq!(doc.layout, Some(TextLayout::WordCode));
        assert_eq!(doc.stats.valid, 2);
        assert_eq!(doc.entries[0].weight, 1);
        assert_eq!(doc.entries[1].weight, 3);
        assert!(doc.entries[1].auto_coded);
    }
}
