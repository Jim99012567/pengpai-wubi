//! T3.3 词库管理后端（无 UI 依赖，供设置程序词库页与单测使用）。
//!
//! - 内置库信息：`WubiIndex::embedded().tables()`（五笔字表条目/简码数/来源/许可证）；
//! - 用户词库统计/清空/导出：复用 `UserStore`/`export_user_rows`/`export_text`；
//! - 导入：通用文本词库（UTF-8/BOM、UTF-16 BOM、GB18030），复用
//!   `pp_dict::importer`（`import_text` + `apply_to_store`），
//!   写入 `user.ppjb`/`user.ppwb` 并生成 `<data>/import-report.json`；
//! - 大文件保护：文件 >100 MB 拒绝（`MAX_IMPORT_BYTES`，读取前按元数据大小拦截）；
//! - 自定义词库列表：`dict.custom` 逗号列表；停用项以 `!` 前缀编码；导入 `.ppwb` 校验后
//!   复制到 `<data>/dict/` 并加入列表（TSF 运行时只读加载启用包）；
//! - `.ppwb` 导出：把个人词库 active 且带五笔编码的词条打包为鹏派扩展词库，或把列表中的
//!   词库包另存到用户选择的位置，供重装/换机恢复。
//! - 用户词条管理：搜索/单条删除（写墓碑）/新增（可选自动编码），复用于设置程序的
//!   「用户词库词条管理」窗口；只操作用户词库，不触碰内置字表与词组。

use encoding_rs::GB18030;
use pp_core::{QueryOptions, Source, WubiIndex, WubiPhrases};
use pp_dict::{
    apply_to_store, auto_encode_wubi, derive_pinyin_key, export_text, export_user_rows,
    import_text, validate_ppwb, validate_user_text, validate_wubi_code, ApplyStats, ImportDoc,
    ImportReport, PpwbBuilder, PpwbDict, ReportContext, TextImportOptions, UserEntry, UserStore,
    USER_FLAG_AUTO_CODED, USER_FLAG_AUTO_PHRASE, USER_FLAG_IMPORTED, USER_FLAG_LEARNED,
    USER_FLAG_MANUAL, USER_FLAG_PINYIN_LEARN,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_IMPORT_BYTES: u64 = 100 * 1024 * 1024;
pub const REPORT_FILE: &str = "import-report.json";
/// 「用户词库词条管理」单次最多返回的展示行数（完整匹配数另返）。
pub const USER_WORD_SEARCH_LIMIT: usize = 300;

/// 种子目录（安装目录 `dict/`）：`PP_SEED_DIR` → 本 EXE 同目录 `dict` → 父目录 `dict`。
fn seed_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(v) = std::env::var_os("PP_SEED_DIR") {
        if !v.is_empty() {
            out.push(PathBuf::from(v));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("dict"));
            if let Some(root) = dir.parent() {
                out.push(root.join("dict"));
            }
        }
    }
    out
}

/// 打开用户词库前按需复制默认词库种子（首次运行）；随后正常打开。
fn open_user_store_seeded(user_dir: &Path, now: u64) -> Result<UserStore, String> {
    for sd in seed_dirs() {
        if pp_dict::seed_default_store_if_missing(user_dir, &sd) {
            break;
        }
    }
    UserStore::open(user_dir, now).map_err(|e| e.to_string())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 内置五笔字表信息（编译内嵌，无外部文件依赖）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinInfo {
    pub chars: usize,
    pub phrases: usize,
    pub jian1: usize,
    pub jian2: usize,
    pub jian3: usize,
    pub roots: usize,
    pub source: &'static str,
    pub license: &'static str,
}

pub fn builtin_info() -> BuiltinInfo {
    let t = WubiIndex::embedded().tables();
    BuiltinInfo {
        chars: t.chars.len(),
        phrases: WubiPhrases::configured_count(),
        jian1: t.jian1.len(),
        jian2: t.jian2.len(),
        jian3: t.jian3.len(),
        roots: t.roots.len(),
        source: "rime/rime-wubi wubi86 字表 + rime-pinyin-simp 派生五笔词组",
        license: "LGPL-3.0-only + Apache-2.0",
    }
}

pub fn builtin_summary() -> String {
    let b = builtin_info();
    format!(
        "内置五笔 86 词表：单字 {} / 词组 {}（简码 一级 {} / 二级 {} / 三级 {}；字根 {}）\r\n来源：{}（内嵌）；许可证：{}",
        b.chars, b.phrases, b.jian1, b.jian2, b.jian3, b.roots, b.source, b.license
    )
}

/// 用户词库统计。
pub fn user_summary(user_dir: &Path) -> Result<String, String> {
    // 首次运行：目录尚不存在时也要先尝试复制随包默认词库种子，再统计。
    for sd in seed_dirs() {
        if pp_dict::seed_default_store_if_missing(user_dir, &sd) {
            break;
        }
    }
    if !user_dir.exists() {
        return Ok("用户词库：0 条（尚无数据）".to_string());
    }
    let st = open_user_store_seeded(user_dir, now_secs())?;
    Ok(format!(
        "用户词库：{} 条（墓碑 {}，revision {}）",
        st.len(),
        st.tombstone_count(),
        st.revision()
    ))
}

/// 文本解码（UTF-8 BOM / UTF-16LE/BE BOM / UTF-8 / GB18030）。
pub fn decode_text_bytes(bytes: &[u8]) -> Result<(String, &'static str), String> {
    fn utf16(bytes: &[u8], be: bool) -> Result<String, String> {
        if !bytes.len().is_multiple_of(2) {
            return Err(format!("UTF-16 字节数为奇数: {}", bytes.len()));
        }
        let mut units = Vec::with_capacity(bytes.len() / 2);
        for c in bytes.as_chunks::<2>().0 {
            units.push(if be {
                u16::from_be_bytes(*c)
            } else {
                u16::from_le_bytes(*c)
            });
        }
        String::from_utf16(&units).map_err(|_| "UTF-16 含非法代理对".to_string())
    }
    if let Some(b) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let s = std::str::from_utf8(b).map_err(|e| format!("UTF-8 (BOM) 解码失败: {e}"))?;
        return Ok((
            s.strip_prefix('\u{feff}').unwrap_or(s).to_string(),
            "utf-8-bom",
        ));
    }
    if let Some(b) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let s = utf16(b, false)?;
        return Ok((
            s.strip_prefix('\u{feff}').unwrap_or(&s).to_string(),
            "utf-16le-bom",
        ));
    }
    if let Some(b) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let s = utf16(b, true)?;
        return Ok((
            s.strip_prefix('\u{feff}').unwrap_or(&s).to_string(),
            "utf-16be-bom",
        ));
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok((s.strip_prefix('\u{feff}').unwrap_or(s).to_string(), "utf-8"));
    }
    let (cow, _, errors) = GB18030.decode(bytes);
    if !errors {
        return Ok((
            cow.strip_prefix('\u{feff}').unwrap_or(&cow).to_string(),
            "gb18030",
        ));
    }
    Err("无法识别文本编码（支持 UTF-8 / UTF-16 BOM / GB18030）".to_string())
}

/// 解析导入文件字节（不解码/不入库）→ `(ImportDoc, 来源标签, 编码标签)`。
pub fn parse_import(
    bytes: &[u8],
) -> Result<(ImportDoc, &'static str, Option<&'static str>), String> {
    let (text, enc) = decode_text_bytes(bytes)?;
    let doc = import_text(&text, &TextImportOptions::default());
    Ok((doc, "text", Some(enc)))
}

/// 导入结果摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    pub source: String,
    pub encoding: Option<String>,
    pub read: u64,
    pub valid: u64,
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub dropped: usize,
    pub report_path: PathBuf,
}

impl ImportOutcome {
    pub fn summary(&self) -> String {
        let label = match self.source.as_str() {
            "text" => "文本词库",
            other => other,
        };
        format!(
            "导入完成（{label}）：读取 {} / 有效 {} / 新增 {} / 更新 {} / 未变 {} / 丢弃 {}",
            self.read, self.valid, self.added, self.updated, self.unchanged, self.dropped
        )
    }
}

/// 文件大小检查（读取前）。
pub fn check_import_file_size(path: &Path) -> Result<u64, String> {
    let meta = fs::metadata(path).map_err(|e| format!("读取文件信息失败: {e}"))?;
    if !meta.is_file() {
        return Err("不是普通文件".to_string());
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(format!(
            "文件过大（{:.1} MB > 100 MB），已拒绝导入",
            meta.len() as f64 / 1048576.0
        ));
    }
    Ok(meta.len())
}

/// 导入文件：大小检查 → 读取 → 解析 → 入库（`apply_to_store`）→ flush → 写报告 JSON。
/// `progress(percent, stage)` 供后台线程向 UI 汇报（0..=100）。
pub fn import_file_with_progress(
    path: &Path,
    user_dir: &Path,
    report_path: &Path,
    now: u64,
    progress: &dyn Fn(u32, &str),
) -> Result<ImportOutcome, String> {
    progress(5, "检查文件大小");
    let len = check_import_file_size(path)?;
    progress(15, "读取文件");
    let bytes = fs::read(path).map_err(|e| format!("读取文件失败: {e}"))?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err("文件过大（>100 MB），已拒绝导入".to_string());
    }
    progress(35, &format!("解析 {:.1} KB", len as f64 / 1024.0));
    let (doc, source, enc) = parse_import(&bytes)?;
    progress(55, &format!("入库 {} 条", doc.entries.len()));
    let mut store =
        open_user_store_seeded(user_dir, now).map_err(|e| format!("打开用户词库失败: {e}"))?;
    let apply: ApplyStats = apply_to_store(&mut store, &doc.entries, now, false)
        .map_err(|e| format!("写入用户词库失败: {e}"))?;
    progress(85, "刷新词库快照");
    store.flush(now).map_err(|e| format!("刷新词库失败: {e}"))?;
    let input = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "import".to_string());
    let report = ImportReport::from_doc(
        &doc,
        ReportContext {
            source: source.to_string(),
            input,
            encoding: enc.map(str::to_string),
            dry_run: false,
        },
        apply.clone(),
    );
    if let Some(parent) = report_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建报告目录失败: {e}"))?;
    }
    crate::settings::atomic_write(report_path, report.to_json().as_bytes())
        .map_err(|e| format!("写报告失败: {e}"))?;
    progress(100, "完成");
    Ok(ImportOutcome {
        source: source.to_string(),
        encoding: enc.map(str::to_string),
        read: doc.stats.read,
        valid: doc.stats.valid,
        added: apply.added,
        updated: apply.updated,
        unchanged: apply.unchanged,
        dropped: doc.dropped.len(),
        report_path: report_path.to_path_buf(),
    })
}

#[allow(dead_code)]
pub fn import_file(
    path: &Path,
    user_dir: &Path,
    report_path: &Path,
) -> Result<ImportOutcome, String> {
    import_file_with_progress(path, user_dir, report_path, now_secs(), &|_, _| {})
}

/// 导出用户词库为文本（`词\t编码\t权重`；UTF-8 无 BOM）。
pub fn export_user_file(path: &Path, user_dir: &Path) -> Result<usize, String> {
    let store = open_user_store_seeded(user_dir, now_secs())
        .map_err(|e| format!("打开用户词库失败: {e}"))?;
    let rows = export_user_rows(&store);
    let text = export_text(&rows);
    crate::settings::atomic_write(path, text.as_bytes())?;
    Ok(rows.len())
}

/// 导出个人词库为自定义词库 `.ppwb` 扩展包的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PpwbExportOutcome {
    /// 写入包内的词条数（同一 `(编码, 词条)` 已由构建器去重）。
    pub exported: usize,
    /// 因纯拼音/无五笔编码/不符合 `ppwb` 规则而跳过的词条数。
    pub skipped: usize,
    pub bytes: usize,
}

/// 把个人词库中的 active 五笔词条导出为鹏派 `.ppwb` 扩展包（文本+编码+权重）。
/// 仅包含 1–4 位小写五笔码且词条符合 `ppwb` 规则的条目；纯拼音/无码条目跳过并计数。
/// 无任何可导出词条时返回错误且不创建/覆盖目标文件。
pub fn export_user_ppwb_file(path: &Path, user_dir: &Path) -> Result<PpwbExportOutcome, String> {
    let store = open_user_store_seeded(user_dir, now_secs())
        .map_err(|e| format!("打开用户词库失败: {e}"))?;
    let entries = store.entries();
    let mut builder = PpwbBuilder::new();
    let mut skipped = 0usize;
    for entry in &entries {
        if entry.is_pinyin_only() || entry.wubi_code.is_empty() {
            skipped += 1;
            continue;
        }
        if builder
            .add(&entry.wubi_code, &entry.text, entry.weight, 0)
            .is_err()
        {
            skipped += 1;
        }
    }
    let exported = builder.len();
    if exported == 0 {
        return Err(format!(
            "用户词库没有可导出的五笔词条（共 {} 条，跳过 {} 条无五笔编码或不符合 .ppwb 规则的词条）",
            entries.len(),
            skipped
        ));
    }
    let built = builder
        .build()
        .map_err(|e| format!("生成 .ppwb 词库包失败: {e}"))?;
    crate::settings::atomic_write(path, &built.bytes)?;
    Ok(PpwbExportOutcome {
        exported,
        skipped,
        bytes: built.bytes.len(),
    })
}

/// 把自定义词库列表中的一个 `.ppwb` 包另存为副本（校验源文件后原子写入目标）。
/// 返回写入字节数；源缺失/不是合法 `ppwb`/目标与源相同均拒绝。
pub fn export_custom_ppwb_file(src: &Path, dst: &Path) -> Result<usize, String> {
    let meta = fs::metadata(src).map_err(|e| format!("读取自定义词库失败: {e}"))?;
    if !meta.is_file() {
        return Err("自定义词库不是文件".to_string());
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err("词库文件过大（>100 MB）".to_string());
    }
    if let (Ok(a), Ok(b)) = (fs::canonicalize(src), fs::canonicalize(dst)) {
        if a == b {
            return Err("导出目标不能与源词库是同一个文件".to_string());
        }
    }
    let bytes = fs::read(src).map_err(|e| format!("读取自定义词库失败: {e}"))?;
    validate_ppwb(&bytes).map_err(|e| format!("不是有效的 ppwb 词库：{e}"))?;
    crate::settings::atomic_write(dst, &bytes)?;
    Ok(bytes.len())
}

/// 清空用户词库：对全部 active 词条写墓碑（跨进程不复活），再 flush 压缩。
pub fn clear_user_store(user_dir: &Path) -> Result<usize, String> {
    let now = now_secs();
    let mut store =
        open_user_store_seeded(user_dir, now).map_err(|e| format!("打开用户词库失败: {e}"))?;
    let entries = store.entries();
    let n = entries.len();
    for e in &entries {
        let code = if e.wubi_code.is_empty() {
            None
        } else {
            Some(e.wubi_code.as_str())
        };
        store
            .delete_entry(&e.text, code, now)
            .map_err(|e| format!("清空失败: {e}"))?;
    }
    if n > 0 || store.revision() > 0 {
        store.flush(now).map_err(|e| format!("刷新词库失败: {e}"))?;
    }
    Ok(n)
}

/// 单条用户词条（展示/管理用；墓碑不返回）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserWordRow {
    pub text: String,
    pub wubi_code: String,
    pub pinyin_key: String,
    pub weight: u32,
    pub flags: u16,
    pub updated_at: u64,
    pub source: &'static str,
}

/// 用户词条搜索结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserWordSearch {
    pub rows: Vec<UserWordRow>,
    /// 过滤条件下的完整匹配数（不受 limit 限制）。
    pub total_matches: usize,
    /// 用户词库 active 总数（不受查询影响）。
    pub active_total: usize,
}

/// 新增词条结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedUserWord {
    pub text: String,
    pub wubi_code: String,
    pub auto_coded: bool,
}

/// 来源标记 → 简短中文标签（用于词条列表）。导入词优先显示「导入」，其次造词/学习。
pub fn user_word_source_label(flags: u16) -> &'static str {
    if flags & USER_FLAG_IMPORTED != 0 {
        "导入"
    } else if flags & USER_FLAG_AUTO_PHRASE != 0 {
        "智能造词"
    } else if flags & USER_FLAG_MANUAL != 0 {
        "手工"
    } else if flags & USER_FLAG_LEARNED != 0 {
        "选词学习"
    } else if flags & USER_FLAG_PINYIN_LEARN != 0 {
        "拼音学习"
    } else {
        "其他"
    }
}

/// 搜索匹配等级（越小越靠前）：0 词条精确、1 词条前缀、2 编码精确、3 编码前缀、
/// 4 词条包含/拼音键包含；空查询全部视为 4（按权重降序展示前 limit 条）。
fn user_word_match_rank(e: &UserEntry, query: &str, q_lower: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(4);
    }
    if e.text == query {
        Some(0)
    } else if e.text.starts_with(query) {
        Some(1)
    } else if !e.wubi_code.is_empty() && e.wubi_code == q_lower {
        Some(2)
    } else if !e.wubi_code.is_empty() && e.wubi_code.starts_with(q_lower) {
        Some(3)
    } else if e.text.contains(query) || (!e.pinyin_key.is_empty() && e.pinyin_key.contains(q_lower))
    {
        Some(4)
    } else {
        None
    }
}

/// 搜索用户词库 active 词条（只读）：按词条包含、五笔编码前缀、拼音键包含匹配，
/// 结果按匹配等级 → 权重降序 → 文本/编码排序，最多返回 `limit` 行。
pub fn search_user_words(
    user_dir: &Path,
    query: &str,
    limit: usize,
) -> Result<UserWordSearch, String> {
    let now = now_secs();
    let store =
        open_user_store_seeded(user_dir, now).map_err(|e| format!("打开用户词库失败: {e}"))?;
    let active_total = store.len();
    let query = query.trim();
    let q_lower = query.to_ascii_lowercase();
    let mut matched: Vec<(u8, UserEntry)> = store
        .entries()
        .into_iter()
        .filter_map(|e| user_word_match_rank(&e, query, &q_lower).map(|r| (r, e)))
        .collect();
    let total_matches = matched.len();
    matched.sort_by(|(ra, a), (rb, b)| {
        ra.cmp(rb)
            .then_with(|| b.weight.cmp(&a.weight))
            .then_with(|| a.text.cmp(&b.text))
            .then_with(|| a.wubi_code.cmp(&b.wubi_code))
    });
    let rows = matched
        .into_iter()
        .take(limit.max(1))
        .map(|(_, e)| UserWordRow {
            source: user_word_source_label(e.flags),
            text: e.text,
            wubi_code: e.wubi_code,
            pinyin_key: e.pinyin_key,
            weight: e.weight,
            flags: e.flags,
            updated_at: e.updated_at,
        })
        .collect();
    Ok(UserWordSearch {
        rows,
        total_matches,
        active_total,
    })
}

/// 删除单条用户词条（按 词+编码 身份键写墓碑并落盘）。返回 `true` 表示此前为 active。
pub fn delete_user_word(user_dir: &Path, text: &str, code: &str) -> Result<bool, String> {
    validate_user_text(text).map_err(|e| format!("词条无效: {e}"))?;
    validate_wubi_code(code).map_err(|e| format!("编码无效: {e}"))?;
    let now = now_secs();
    let mut store =
        open_user_store_seeded(user_dir, now).map_err(|e| format!("打开用户词库失败: {e}"))?;
    if store.entry(text, code).is_none() {
        return Err("词条不存在或已被删除".to_string());
    }
    let removed = store
        .delete_entry(text, Some(code), now)
        .map_err(|e| format!("删除词条失败: {e}"))?;
    store.flush(now).map_err(|e| format!("刷新词库失败: {e}"))?;
    Ok(removed)
}

/// 内置五笔字表/词组按自动编码查同文本；命中返回已有编码（与造词面板查重口径一致）。
fn existing_base_code(word: &str) -> Option<String> {
    let code = auto_encode_wubi(word)?;
    if word.chars().count() == 1 {
        return Some(code);
    }
    let res = WubiIndex::embedded().query(&code, QueryOptions::default().with_max_candidates(256));
    res.candidates
        .iter()
        .any(|c| &*c.text == word && matches!(c.source, Source::WubiPhrase | Source::WubiFull))
        .then_some(code)
}

/// 新增一条手工用户词条（写入用户层，权重 1，保护不被自动容量淘汰；立即落盘）。
/// 编码留空时按五笔词组规则自动编码；同文本已在用户词库或内置词库中存在则拒绝。
pub fn add_user_word(user_dir: &Path, word: &str, code: &str) -> Result<AddedUserWord, String> {
    let word = word.trim();
    let code = code.trim().to_ascii_lowercase();
    validate_user_text(word).map_err(|e| format!("词条无效: {e}"))?;
    let now = now_secs();
    let mut store =
        open_user_store_seeded(user_dir, now).map_err(|e| format!("打开用户词库失败: {e}"))?;
    if let Some(old) = store.entries_for_text(word).first() {
        let old_code = if old.wubi_code.is_empty() {
            "（无编码）"
        } else {
            old.wubi_code.as_str()
        };
        return Err(format!("词条已存在（用户词库：{old_code}）"));
    }
    let (final_code, auto_coded) = if code.is_empty() {
        match auto_encode_wubi(word) {
            Some(c) => (c, true),
            None => return Err("无法自动编码，请填写五笔编码（1–4 位 a–z）".to_string()),
        }
    } else {
        validate_wubi_code(&code).map_err(|e| format!("编码无效: {e}"))?;
        (code, false)
    };
    if let Some(base_code) = existing_base_code(word) {
        return Err(format!("词条已存在（内置词库：{base_code}）"));
    }
    let pinyin_key = derive_pinyin_key(word);
    let mut flags = USER_FLAG_MANUAL;
    if auto_coded {
        flags |= USER_FLAG_AUTO_CODED;
    }
    store
        .upsert_word(word, Some(&final_code), Some(&pinyin_key), 1, flags, now)
        .map_err(|e| format!("写入用户词库失败: {e}"))?;
    store.flush(now).map_err(|e| format!("刷新词库失败: {e}"))?;
    Ok(AddedUserWord {
        text: word.to_string(),
        wubi_code: final_code,
        auto_coded,
    })
}

/// 自定义词库条目：路径 + 是否启用（停用项在 `dict.custom` 中以 `!` 前缀保存）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomItem {
    pub path: String,
    pub enabled: bool,
}

/// 从 `dict.custom` 原始字符串解析列表（保持顺序）。
pub fn parse_custom_list(raw: &str) -> Vec<CustomItem> {
    raw.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| {
            if let Some(rest) = s.strip_prefix('!') {
                let rest = rest.trim();
                CustomItem {
                    path: rest.to_string(),
                    enabled: false,
                }
            } else {
                CustomItem {
                    path: s.to_string(),
                    enabled: true,
                }
            }
        })
        .filter(|c| !c.path.is_empty())
        .collect()
}

/// 编码回 `dict.custom` 字符串（停用项加 `!`；路径中若含逗号则无法表示，返回错误）。
pub fn encode_custom_list(items: &[CustomItem]) -> Result<String, String> {
    for it in items {
        if it.path.is_empty()
            || it.path.contains(',')
            || it.path.starts_with('!')
            || it.path.trim() != it.path
        {
            return Err(format!(
                "自定义词库路径非法（为空/含逗号/首字符! /首尾空白）: {}",
                it.path
            ));
        }
    }
    Ok(items
        .iter()
        .map(|it| {
            if it.enabled {
                it.path.clone()
            } else {
                format!("!{}", it.path)
            }
        })
        .collect::<Vec<_>>()
        .join(","))
}

/// 校验并为自定义词库文件入库：必须是合法 `ppwb`（`validate_ppwb` 全量结构/CRC 校验），
/// 复制到 `data_dir/dict/<文件名>` 并返回目标路径。
pub fn stage_custom_dict(src: &Path, data_dir: &Path) -> Result<String, String> {
    let meta = fs::metadata(src).map_err(|e| format!("读取文件失败: {e}"))?;
    if !meta.is_file() {
        return Err("不是文件".to_string());
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err("词库文件过大（>100 MB）".to_string());
    }
    let bytes = fs::read(src).map_err(|e| format!("读取文件失败: {e}"))?;
    validate_ppwb(&bytes).map_err(|e| format!("不是有效的 ppwb 词库：{e}"))?;
    // 额外确认可只读打开（mmap 校验头/条目索引）
    let _probe = PpwbDict::open(src).map_err(|e| format!("无法打开词库：{e}"))?;
    drop(_probe);
    let name = src
        .file_name()
        .ok_or_else(|| "文件名无效".to_string())?
        .to_string_lossy()
        .into_owned();
    if name.is_empty() || name.starts_with('!') || name.contains(',') || name.trim() != name {
        return Err(format!(
            "自定义词库文件名非法（不能为空/首字符! /含逗号/首尾空白）: {name}"
        ));
    }
    let dir = data_dir.join("dict");
    fs::create_dir_all(&dir).map_err(|e| format!("创建 dict 目录失败: {e}"))?;
    let dst = dir.join(name);
    if src != dst {
        crate::settings::atomic_write(&dst, &bytes)?;
    }
    Ok(dst.to_path_buf().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("pp_dictmgr_{}_{}_{}", std::process::id(), tag, n));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn builtin_counts_and_summary() {
        let b = builtin_info();
        assert_eq!(b.chars, 70_391);
        assert!(b.phrases > 40_000, "phrases={}", b.phrases);
        assert_eq!(b.jian1, 25);
        assert_eq!(b.jian2, 616);
        assert_eq!(b.jian3, 3_570);
        assert_eq!(b.roots, 25);
        assert_eq!(b.license, "LGPL-3.0-only + Apache-2.0");
        let s = builtin_summary();
        assert!(s.contains("70391") || s.contains("70,391"));
        assert!(s.contains("词组"), "{s}");
        assert!(s.contains("LGPL-3.0-only"), "{s}");
    }

    #[test]
    fn decode_encodings() {
        let (t, e) = decode_text_bytes("你好\twqvb\n".as_bytes()).unwrap();
        assert_eq!((t.as_str(), e), ("你好\twqvb\n", "utf-8"));
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("测试".as_bytes());
        assert_eq!(
            decode_text_bytes(&bom).unwrap(),
            ("测试".to_string(), "utf-8-bom")
        );
        let mut le = vec![0xFF, 0xFE];
        for u in "你好".encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text_bytes(&le).unwrap().0, "你好");
        let (gb, _, _) = encoding_rs::GBK.encode("你好");
        let (s, e) = decode_text_bytes(&gb).unwrap();
        assert_eq!((s.as_str(), e), ("你好", "gb18030"));
        assert!(decode_text_bytes(&[0x80, 0xFF]).is_err());
    }

    #[test]
    fn import_export_report_and_clear_roundtrip() {
        let dir = tmp("import");
        let user = dir.join("user");
        let report = dir.join("import-report.json");
        let src = dir.join("words.txt");
        fs::write(&src, "# 注释\nabcd\t导入测试词\t3\nwqvb\t你好\t2\n").unwrap();
        let stages = std::cell::RefCell::new(Vec::new());
        let out = import_file_with_progress(&src, &user, &report, 1000, &|p, s| {
            stages.borrow_mut().push((p, s.to_string()));
        })
        .unwrap();
        assert_eq!(
            (out.read, out.valid, out.added, out.updated, out.unchanged),
            (2, 2, 2, 0, 0)
        );
        assert_eq!(stages.borrow().first().unwrap().0, 5);
        assert_eq!(stages.borrow().last().unwrap().0, 100);
        let json = fs::read_to_string(&report).unwrap();
        assert!(json.contains("\"store_added\": 2"), "{json}");
        assert!(json.contains("\"schema\": 1"), "{json}");
        assert!(json.contains("导入测试词"), "{json}");
        // 用户库 2 条
        let st = UserStore::open(&user, 1001).unwrap();
        assert_eq!(st.len(), 2);
        assert!(st.entry("导入测试词", "abcd").is_some());
        drop(st);
        // 重复导入：未变 2、不新增
        let out2 = import_file(&src, &user, &report).unwrap();
        assert_eq!((out2.added, out2.updated, out2.unchanged), (0, 0, 2));
        // 导出
        let exp = dir.join("export.txt");
        let n = export_user_file(&exp, &user).unwrap();
        assert_eq!(n, 2);
        let txt = fs::read_to_string(&exp).unwrap();
        let joined = txt.lines().collect::<Vec<_>>().join("\n");
        assert!(joined.contains("导入测试词\tabcd\t3"), "{txt}");
        assert!(joined.contains("你好\twqvb\t2"), "{txt}");
        // 清空（墓碑）
        assert_eq!(clear_user_store(&user).unwrap(), 2);
        let st = UserStore::open(&user, 1002).unwrap();
        assert_eq!(st.len(), 0);
        assert_eq!(st.tombstone_count(), 2);
        drop(st);
        // 清空后再次清空为 0（幂等）
        assert_eq!(clear_user_store(&user).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_import_rejected_before_read() {
        let dir = tmp("bin");
        let user = dir.join("user");
        let report = dir.join("r.json");
        // 稀疏 101MB 文件：读取前拒绝
        let big = dir.join("big.txt");
        let f = fs::File::create(&big).unwrap();
        f.set_len(MAX_IMPORT_BYTES + 1).unwrap();
        drop(f);
        let err = check_import_file_size(&big).unwrap_err();
        assert!(err.contains("文件过大"), "{err}");
        let err2 = import_file(&big, &user, &report).unwrap_err();
        assert!(err2.contains("文件过大"), "{err2}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_list_roundtrip_order_toggle_and_stage() {
        assert_eq!(parse_custom_list("").len(), 0);
        let items = vec![
            CustomItem {
                path: "C:/d/a.ppwb".into(),
                enabled: true,
            },
            CustomItem {
                path: "C:/d/b.ppwb".into(),
                enabled: false,
            },
        ];
        let s = encode_custom_list(&items).unwrap();
        assert_eq!(s, "C:/d/a.ppwb,!C:/d/b.ppwb");
        assert_eq!(parse_custom_list(&s), items);
        assert!(encode_custom_list(&[CustomItem {
            path: "a,b".into(),
            enabled: true
        }])
        .is_err());
        // 真实 ppwb 校验（从仓库 data 构建？无内置文件；用最小构建器现场构建小 ppwb）
        let dir = tmp("custom");
        let src = dir.join("mini.ppwb");
        let mut b = pp_dict::PpwbBuilder::new();
        b.add("abcd", "测试", 1, 0).unwrap();
        let built = b.build().unwrap();
        fs::write(&src, &built.bytes).unwrap();
        let staged = stage_custom_dict(&src, &dir.join("data")).unwrap();
        assert!(Path::new(&staged).is_file());
        assert!(staged.replace('\\', "/").ends_with("data/dict/mini.ppwb"));
        // 非法文件拒绝
        let bad = dir.join("bad.ppwb");
        fs::write(&bad, b"not ppwb").unwrap();
        assert!(stage_custom_dict(&bad, &dir.join("data")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_user_words_matches_text_code_pinyin_and_respects_limit() {
        let dir = tmp("word_search");
        let user = dir.join("user");
        {
            let mut st = UserStore::open(&user, 1000).unwrap();
            st.upsert_word(
                "测试词甲",
                Some("abcd"),
                Some("ce'shi'ci'jia"),
                30,
                USER_FLAG_MANUAL | USER_FLAG_IMPORTED,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "测试词乙",
                Some("abce"),
                Some("ce'shi'ci'yi"),
                50,
                USER_FLAG_MANUAL,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "另一词",
                Some("abcd"),
                Some("ling'yi'ci"),
                10,
                USER_FLAG_LEARNED,
                1000,
            )
            .unwrap();
            st.flush(1000).unwrap();
        }
        let by_text = search_user_words(&user, "测试", USER_WORD_SEARCH_LIMIT).unwrap();
        assert_eq!(by_text.active_total, 3);
        assert_eq!(by_text.total_matches, 2);
        assert_eq!(by_text.rows[0].text, "测试词乙");
        assert_eq!(by_text.rows[0].source, "手工");
        assert_eq!(by_text.rows[1].text, "测试词甲");
        assert_eq!(by_text.rows[1].source, "导入");
        let by_code = search_user_words(&user, "ABC", USER_WORD_SEARCH_LIMIT).unwrap();
        assert_eq!(by_code.total_matches, 3);
        // 编码前缀命中优先于拼音/文本包含；同码按权重降序。
        assert_eq!(by_code.rows[0].text, "测试词乙");
        assert_eq!(by_code.rows[1].text, "测试词甲");
        assert_eq!(by_code.rows[2].text, "另一词");
        let by_pinyin = search_user_words(&user, "ce'shi", 1).unwrap();
        assert_eq!(by_pinyin.total_matches, 2);
        assert_eq!(by_pinyin.rows.len(), 1);
        assert_eq!(by_pinyin.rows[0].text, "测试词乙");
        let exact_code = search_user_words(&user, "abcd", USER_WORD_SEARCH_LIMIT).unwrap();
        assert_eq!(exact_code.total_matches, 2);
        let none = search_user_words(&user, "不存在的词", USER_WORD_SEARCH_LIMIT).unwrap();
        assert_eq!(none.total_matches, 0);
        assert!(none.rows.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_user_word_removes_only_selected_entry_and_persists_tombstone() {
        let dir = tmp("word_delete");
        let user = dir.join("user");
        {
            let mut st = UserStore::open(&user, 1000).unwrap();
            st.upsert_word(
                "测试词甲",
                Some("abcd"),
                Some("ce'shi'ci'jia"),
                30,
                USER_FLAG_MANUAL,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "另一词",
                Some("abcd"),
                Some("ling'yi'ci"),
                10,
                USER_FLAG_LEARNED,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "测试词乙",
                Some("abce"),
                Some("ce'shi'ci'yi"),
                50,
                USER_FLAG_MANUAL,
                1000,
            )
            .unwrap();
            st.flush(1000).unwrap();
        }
        assert!(delete_user_word(&user, "测试词甲", "abcd").unwrap());
        let st = UserStore::open(&user, 1001).unwrap();
        assert_eq!(st.len(), 2);
        assert_eq!(st.tombstone_count(), 1);
        assert!(st.entry("测试词甲", "abcd").is_none());
        assert!(st.entry("另一词", "abcd").is_some());
        assert!(st.is_deleted("测试词甲", "abcd"));
        drop(st);
        let err = delete_user_word(&user, "测试词甲", "abcd").unwrap_err();
        assert!(err.contains("不存在"), "{err}");
        // 删除后显式重新添加允许复活该词。
        let added = add_user_word(&user, "测试词甲", "abcd").unwrap();
        assert_eq!(added.wubi_code, "abcd");
        assert!(!added.auto_coded);
        let st = UserStore::open(&user, 1002).unwrap();
        assert_eq!(st.len(), 3);
        assert_eq!(st.tombstone_count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_user_word_auto_codes_checks_duplicates_and_persists() {
        let dir = tmp("word_add");
        let user = dir.join("user");
        let added = add_user_word(&user, "你工", "").unwrap();
        assert_eq!(added.wubi_code, "wqaa");
        assert!(added.auto_coded);
        {
            let st = UserStore::open(&user, 1000).unwrap();
            let e = st.entry("你工", "wqaa").unwrap();
            assert_eq!(e.weight, 1);
            assert_eq!(e.flags & USER_FLAG_MANUAL, USER_FLAG_MANUAL);
            assert_eq!(e.flags & USER_FLAG_AUTO_CODED, USER_FLAG_AUTO_CODED);
            assert!(!e.pinyin_key.is_empty());
        }
        let dup_user = add_user_word(&user, "你工", "").unwrap_err();
        assert!(dup_user.contains("用户词库"), "{dup_user}");
        let dup_base = add_user_word(&user, "你好", "").unwrap_err();
        assert!(dup_base.contains("内置词库"), "{dup_base}");
        let bad_code = add_user_word(&user, "词管测试", "12").unwrap_err();
        assert!(bad_code.contains("编码无效"), "{bad_code}");
        // 手工编码自动规范为小写；空词/空白拒绝。
        let manual = add_user_word(&user, "词管测试", "ZZZZ").unwrap();
        assert_eq!(manual.wubi_code, "zzzz");
        assert!(!manual.auto_coded);
        assert!(add_user_word(&user, " ", "abcd").is_err());
        let st = UserStore::open(&user, 1001).unwrap();
        assert_eq!(st.len(), 2);
        assert!(st.entry("词管测试", "zzzz").is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn smart_phrase_entries_are_searchable_by_text_and_code_and_deletable() {
        let dir = tmp("smart_phrase");
        let user = dir.join("user");
        {
            let mut st = UserStore::open(&user, 1000).unwrap();
            st.upsert_word(
                "智能短语",
                Some("tfab"),
                Some("zhi'neng'duan'yu"),
                8,
                USER_FLAG_AUTO_PHRASE | USER_FLAG_AUTO_CODED,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "普通短语",
                Some("tfcd"),
                Some("pu'tong'duan'yu"),
                3,
                USER_FLAG_MANUAL,
                1000,
            )
            .unwrap();
            st.flush(1000).unwrap();
        }
        let by_text = search_user_words(&user, "短语", USER_WORD_SEARCH_LIMIT).unwrap();
        assert_eq!(by_text.total_matches, 2);
        let smart = by_text.rows.iter().find(|r| r.text == "智能短语").unwrap();
        assert_eq!(smart.source, "智能造词");
        let by_code = search_user_words(&user, "tf", USER_WORD_SEARCH_LIMIT).unwrap();
        assert_eq!(by_code.total_matches, 2);
        assert_eq!(by_code.rows[0].text, "智能短语");
        assert!(delete_user_word(&user, "智能短语", "tfab").unwrap());
        let st = UserStore::open(&user, 1001).unwrap();
        assert!(st.entry("智能短语", "tfab").is_none());
        assert!(st.entry("普通短语", "tfcd").is_some());
        assert!(st.is_deleted("智能短语", "tfab"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_user_ppwb_roundtrip_copy_and_empty_guard() {
        let dir = tmp("export_pkg");
        let user = dir.join("user");
        {
            let mut st = UserStore::open(&user, 1000).unwrap();
            st.upsert_word(
                "测试词甲",
                Some("abcd"),
                Some("ce'shi'ci'jia"),
                30,
                USER_FLAG_MANUAL | USER_FLAG_IMPORTED,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "测试词乙",
                Some("abce"),
                Some("ce'shi'ci'yi"),
                50,
                USER_FLAG_MANUAL,
                1000,
            )
            .unwrap();
            // 同文本双编码均保留；纯拼音与无五笔编码词条导出时跳过。
            st.upsert_word(
                "双码词",
                Some("abcd"),
                Some("shuang'ma'ci"),
                7,
                USER_FLAG_MANUAL,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "双码词",
                Some("abce"),
                Some("shuang'ma'ci"),
                9,
                USER_FLAG_MANUAL,
                1000,
            )
            .unwrap();
            st.upsert_word(
                "纯拼音词",
                None,
                Some("chun'pin'yin'ci"),
                7,
                pp_dict::USER_FLAG_PINYIN_ONLY,
                1000,
            )
            .unwrap();
            st.upsert_word("无码词", None, None, 2, USER_FLAG_MANUAL, 1000)
                .unwrap();
            st.flush(1000).unwrap();
        }
        let out = dir.join("个人词库.ppwb");
        let r = export_user_ppwb_file(&out, &user).unwrap();
        assert_eq!((r.exported, r.skipped), (4, 2));
        assert_eq!(r.bytes, fs::metadata(&out).unwrap().len() as usize);
        let dict = PpwbDict::open(&out).unwrap();
        let mut got: Vec<(String, String, u32)> = pp_dict::export_ppwb_rows(&dict)
            .into_iter()
            .map(|r| (r.code, r.word, r.weight))
            .collect();
        got.sort();
        let mut want = vec![
            ("abcd".to_string(), "测试词甲".to_string(), 30),
            ("abce".to_string(), "测试词乙".to_string(), 50),
            ("abcd".to_string(), "双码词".to_string(), 7),
            ("abce".to_string(), "双码词".to_string(), 9),
        ];
        want.sort();
        assert_eq!(got, want);
        // 导出的包可被自定义词库导入流程接受。
        let staged = stage_custom_dict(&out, &dir.join("data")).unwrap();
        assert!(Path::new(&staged).is_file());
        // 已导入的自定义包可另存副本，字节一致；拒绝源/目标相同。
        let copy = dir.join("copy.ppwb");
        let n = export_custom_ppwb_file(&out, &copy).unwrap();
        assert_eq!(n, r.bytes);
        assert_eq!(fs::read(&out).unwrap(), fs::read(&copy).unwrap());
        let err = export_custom_ppwb_file(&out, &out).unwrap_err();
        assert!(err.contains("同一个文件"), "{err}");
        assert!(export_custom_ppwb_file(&dir.join("missing.ppwb"), &dir.join("x.ppwb")).is_err());
        let corrupt = dir.join("corrupt.ppwb");
        fs::write(&corrupt, b"not ppwb").unwrap();
        let corrupt_copy = dir.join("corrupt-copy.ppwb");
        assert!(export_custom_ppwb_file(&corrupt, &corrupt_copy).is_err());
        assert!(!corrupt_copy.exists());
        // 空词库不得生成空包或覆盖目标。
        let empty = dir.join("empty_user");
        fs::create_dir_all(&empty).unwrap();
        let none = dir.join("none.ppwb");
        let err = export_user_ppwb_file(&none, &empty).unwrap_err();
        assert!(err.contains("没有可导出"), "{err}");
        assert!(!none.exists());
        let existing = dir.join("existing.ppwb");
        fs::write(&existing, b"keep-me").unwrap();
        assert!(export_user_ppwb_file(&existing, &empty).is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"keep-me");
        let _ = fs::remove_dir_all(&dir);
    }
}
