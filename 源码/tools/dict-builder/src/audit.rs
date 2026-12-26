//! 候选可见性全量审计器（M1，仅开发工具 dict-builder 使用，不进任何 DLL/安装包）。
//!
//! 设计要点：
//! - 全部查询进程内复用产品同一套 API：`query_candidates` / `query_mixed` / `WubiIndex` /
//!   `PinyinLookup` / `LexiconBoost` / `LexiconPinyin` / `UserLayer`，不复制排序实现；
//! - 基准取运行时实际候选（运行时索引会过滤极生僻项），源 TSV 只用于枚举键/码与 quick 选高频子集；
//! - 输出确定性 JSON（无时间戳/随机性，按 kind/profile/input/text/reason 稳定排序）；
//! - 基线 `scripts/audit-baseline.json`：未登记发现或基线 stale 均失败（退出码 1），用法错误 2；
//! - 不读取真实用户词库/近期表；`synthetic-user`/`recent` 为内存/临时目录合成夹具。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pp_core::pinyin_query::pinyin_has_longer_continuation;
use pp_core::{
    query_candidates, query_mixed, query_pinyin_channel, AutoPhraseRequest, Candidate, Config,
    Engine, KeyEvent, LearnRequest, LexiconBoost, LexiconError, LexiconPinyin, NoBoost, NoLexicon,
    PinyinHit, PinyinLookup, QueryOptions, State, SyllableTable, UserLayer, UserLexicon,
    UserWubiHit, WordState, WubiIndex, WubiPhrases, MAX_PINYIN_BUFFER_LEN, MIXED_MAX_CANDIDATES,
    PINYIN_CHANNEL_LIMIT, PY_KIND_FULL, PY_KIND_INITIAL, PY_KIND_SINGLE, RECENCY_BONUS_RECENT,
    RECENT_SCOPE_MIXED, USER_WEIGHT_CAP, USER_WEIGHT_FACTOR,
};
use pp_dict::{PppyDict, UserStore, USER_FLAG_MANUAL};

/// 混输完整音节 3–4 位里高权重五笔三级简码优先的通用阈值（按项目实测基线校准，非官方阈值）。
pub const HIGH_JIAN3_WEIGHT: u32 = 30_000_000;
/// “前 N 页”默认值。
pub const DEFAULT_PAGES: usize = 3;
pub const DEFAULT_PAGE_SIZE: usize = 8;
pub const DEFAULT_TOP: usize = 8;
pub const DEFAULT_WORD_TOP: usize = 2;
pub const DEFAULT_WUBI_TOP: usize = 5;
pub const DEFAULT_WORD_KEYS_QUICK: usize = 500;
pub const DEFAULT_WUBI_CODES_QUICK: usize = 500;
pub const DEFAULT_AUTO_CODES_QUICK: usize = 500;
pub const DEFAULT_DICT_PATH: &str = r"target/audit/base_pinyin.pppy";
/// 动态调频 recent 合成夹具的固定时钟（Unix 秒）。
pub const FIXTURE_NOW: u64 = 1_800_000_000;
/// 与 pp-tsf 运行期一致：永久累计选中次数上限、频次步长与固定纪元。
pub const RECENT_COUNT_CAP: u32 = 64;
pub const RECENT_COUNT_STRIDE: u32 = 64_000_000;
pub const RECENT_EPOCH_SECS: u64 = 1_767_225_600;
pub const RECENT_TIME_UNIT_SECS: u64 = 4;
pub const RECENT_BONUS_BOUND: u32 =
    RECENT_COUNT_CAP * RECENT_COUNT_STRIDE + (RECENT_COUNT_STRIDE - 1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    PinyinSingle,
    PinyinWords,
    WubiShort,
    WubiAll,
    Mixed,
    PinyinInitial,
    PinyinPrefix,
    AutoCommit,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::PinyinSingle => "pinyin-single",
            Kind::PinyinWords => "pinyin-words",
            Kind::WubiShort => "wubi-short",
            Kind::WubiAll => "wubi-all",
            Kind::Mixed => "mixed",
            Kind::PinyinInitial => "pinyin-initial",
            Kind::PinyinPrefix => "pinyin-prefix",
            Kind::AutoCommit => "auto-commit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Clean,
    SyntheticUser,
    Recent,
    Config,
}

impl Profile {
    fn name(self) -> &'static str {
        match self {
            Profile::Clean => "clean",
            Profile::SyntheticUser => "synthetic-user",
            Profile::Recent => "recent",
            Profile::Config => "config",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditOptions {
    pub dict: PathBuf,
    pub data_dir: PathBuf,
    pub pages: usize,
    pub page_size: usize,
    pub top: usize,
    pub word_top: usize,
    pub wubi_top: usize,
    pub word_keys: usize,
    pub wubi_codes: usize,
    pub auto_codes: usize,
    pub full: bool,
    pub kinds: Vec<Kind>,
    pub profiles: Vec<Profile>,
    pub baseline: Option<PathBuf>,
    pub json: Option<PathBuf>,
}

impl Default for AuditOptions {
    fn default() -> Self {
        Self {
            dict: default_dict_path(),
            data_dir: default_data_dir(),
            pages: DEFAULT_PAGES,
            page_size: DEFAULT_PAGE_SIZE,
            top: DEFAULT_TOP,
            word_top: DEFAULT_WORD_TOP,
            wubi_top: DEFAULT_WUBI_TOP,
            word_keys: DEFAULT_WORD_KEYS_QUICK,
            wubi_codes: DEFAULT_WUBI_CODES_QUICK,
            auto_codes: DEFAULT_AUTO_CODES_QUICK,
            full: false,
            kinds: vec![
                Kind::PinyinSingle,
                Kind::PinyinWords,
                Kind::WubiShort,
                Kind::WubiAll,
                Kind::Mixed,
                Kind::PinyinInitial,
                Kind::PinyinPrefix,
                Kind::AutoCommit,
            ],
            profiles: vec![
                Profile::Clean,
                Profile::SyntheticUser,
                Profile::Recent,
                Profile::Config,
            ],
            baseline: None,
            json: None,
        }
    }
}

fn default_dict_path() -> PathBuf {
    match std::env::var("PP_PINYIN_DICT") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(DEFAULT_DICT_PATH),
    }
}

fn default_data_dir() -> PathBuf {
    let cwd = PathBuf::from("data");
    if cwd.is_dir() {
        cwd
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
    }
}

pub fn parse_args(args: &[String]) -> Result<AuditOptions, String> {
    let mut opts = AuditOptions::default();
    let mut kind_tokens: Vec<String> = Vec::new();
    let mut profile_tokens: Vec<String> = Vec::new();
    let mut i = 0usize;
    let take = |args: &[String], i: usize, flag: &str| -> Result<String, String> {
        args.get(i + 1)
            .cloned()
            .ok_or_else(|| format!("{flag} 缺少参数"))
    };
    let parse_usize = |v: &str, flag: &str| -> Result<usize, String> {
        v.parse::<usize>()
            .map_err(|_| format!("{flag} 不是非负整数: {v}"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--dict" => {
                opts.dict = PathBuf::from(take(args, i, "--dict")?);
                i += 2;
            }
            "--data-dir" => {
                opts.data_dir = PathBuf::from(take(args, i, "--data-dir")?);
                i += 2;
            }
            "--pages" => {
                opts.pages = parse_usize(&take(args, i, "--pages")?, "--pages")?;
                i += 2;
            }
            "--page-size" => {
                opts.page_size = parse_usize(&take(args, i, "--page-size")?, "--page-size")?;
                i += 2;
            }
            "--top" => {
                opts.top = parse_usize(&take(args, i, "--top")?, "--top")?;
                i += 2;
            }
            "--word-top" => {
                opts.word_top = parse_usize(&take(args, i, "--word-top")?, "--word-top")?;
                i += 2;
            }
            "--wubi-top" => {
                opts.wubi_top = parse_usize(&take(args, i, "--wubi-top")?, "--wubi-top")?;
                i += 2;
            }
            "--word-keys" => {
                opts.word_keys = parse_usize(&take(args, i, "--word-keys")?, "--word-keys")?;
                i += 2;
            }
            "--wubi-codes" => {
                opts.wubi_codes = parse_usize(&take(args, i, "--wubi-codes")?, "--wubi-codes")?;
                i += 2;
            }
            "--auto-codes" => {
                opts.auto_codes = parse_usize(&take(args, i, "--auto-codes")?, "--auto-codes")?;
                i += 2;
            }
            "--kind" => {
                kind_tokens.extend(
                    take(args, i, "--kind")?
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                );
                i += 2;
            }
            "--profile" => {
                profile_tokens.extend(
                    take(args, i, "--profile")?
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                );
                i += 2;
            }
            "--full" => {
                opts.full = true;
                i += 1;
            }
            "--quick" => {
                opts.full = false;
                i += 1;
            }
            "--baseline" => {
                opts.baseline = Some(PathBuf::from(take(args, i, "--baseline")?));
                i += 2;
            }
            "--json" => {
                opts.json = Some(PathBuf::from(take(args, i, "--json")?));
                i += 2;
            }
            "-h" | "--help" => return Err("audit-visibility 用法见主命令 usage".to_string()),
            other => return Err(format!("audit-visibility 未知参数: {other}")),
        }
    }
    if opts.pages == 0 {
        return Err("--pages 必须 >= 1".to_string());
    }
    if opts.page_size == 0 {
        return Err("--page-size 必须 >= 1".to_string());
    }
    if opts.top == 0 || opts.word_top == 0 || opts.wubi_top == 0 {
        return Err("--top/--word-top/--wubi-top 必须 >= 1".to_string());
    }
    let mut kf = [false; 8];
    if kind_tokens.is_empty() {
        kf = [true; 8];
    } else {
        for t in &kind_tokens {
            match t.as_str() {
                "all" => kf = [true; 8],
                "pinyin-single" => kf[0] = true,
                "pinyin-words" => kf[1] = true,
                "wubi-short" => kf[2] = true,
                "wubi-all" => kf[3] = true,
                "mixed" => kf[4] = true,
                "pinyin-initial" => kf[5] = true,
                "pinyin-prefix" => kf[6] = true,
                "auto-commit" => kf[7] = true,
                other => return Err(format!("--kind 非法: {other}")),
            }
        }
    }
    opts.kinds = [
        (kf[0], Kind::PinyinSingle),
        (kf[1], Kind::PinyinWords),
        (kf[2], Kind::WubiShort),
        (kf[3], Kind::WubiAll),
        (kf[4], Kind::Mixed),
        (kf[5], Kind::PinyinInitial),
        (kf[6], Kind::PinyinPrefix),
        (kf[7], Kind::AutoCommit),
    ]
    .into_iter()
    .filter_map(|(on, k)| on.then_some(k))
    .collect();
    let mut pf = [false; 4];
    if profile_tokens.is_empty() {
        pf = [true; 4];
    } else {
        for t in &profile_tokens {
            match t.as_str() {
                "all" => pf = [true; 4],
                "clean" => pf[0] = true,
                "synthetic-user" => pf[1] = true,
                "recent" => pf[2] = true,
                "config" => pf[3] = true,
                other => return Err(format!("--profile 非法: {other}")),
            }
        }
    }
    opts.profiles = [
        (pf[0], Profile::Clean),
        (pf[1], Profile::SyntheticUser),
        (pf[2], Profile::Recent),
        (pf[3], Profile::Config),
    ]
    .into_iter()
    .filter_map(|(on, p)| on.then_some(p))
    .collect();
    Ok(opts)
}

// ---------------------------------------------------------------------------
// 输入分类（与产品 segment_pinyin / complete_single_syllable 同口径）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputClass {
    Len1,
    Complete2,
    Complete3to4,
    CompleteLong,
    NonComplete,
    Apostrophe,
    Long,
    Invalid,
}

impl InputClass {
    pub fn pure_pinyin(self) -> bool {
        matches!(
            self,
            InputClass::Apostrophe | InputClass::Long | InputClass::CompleteLong
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            InputClass::Len1 => "len1",
            InputClass::Complete2 => "complete2",
            InputClass::Complete3to4 => "complete3to4",
            InputClass::CompleteLong => "complete5plus",
            InputClass::NonComplete => "noncomplete",
            InputClass::Apostrophe => "apostrophe",
            InputClass::Long => "long>4",
            InputClass::Invalid => "invalid",
        }
    }
}

/// 分类输入（与 `query_mixed` 的 wubi_applicable / complete_single_syllable 完全同口径）。
pub fn classify_input(input: &str) -> InputClass {
    if input.is_empty()
        || input.len() > MAX_PINYIN_BUFFER_LEN
        || !input.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'')
    {
        return InputClass::Invalid;
    }
    if input.contains('\'') {
        return InputClass::Apostrophe;
    }
    let n = input.len();
    if n == 1 {
        return InputClass::Len1;
    }
    let complete = matches!(n, 2..=4) && SyllableTable::embedded().lookup(input).is_some();
    if complete {
        return if n == 2 {
            InputClass::Complete2
        } else {
            InputClass::Complete3to4
        };
    }
    if n <= 4 {
        InputClass::NonComplete
    } else if SyllableTable::embedded().lookup(input).is_some() {
        // 5–6 位完整音节（chang/zhuang 等）：len>4，纯拼音通道。
        InputClass::CompleteLong
    } else {
        InputClass::Long
    }
}

// ---------------------------------------------------------------------------
// 数据/报告结构
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: String,
    pub profile: String,
    pub input: String,
    pub text: String,
    pub expected_source: String,
    pub source: Option<String>,
    pub weight: u32,
    pub dict_rank: u32,
    pub position: Option<usize>,
    pub page: Option<usize>,
    pub slot: Option<usize>,
    pub expected_pages: usize,
    pub reason: String,
}

impl Finding {
    fn key(&self) -> (&str, &str, &str, &str) {
        (&self.kind, &self.profile, &self.input, &self.text)
    }
}

#[derive(Debug, Default)]
struct ScanOutput {
    findings: Vec<Finding>,
    checks: BTreeMap<String, usize>,
    coverage: BTreeMap<String, BTreeMap<String, usize>>,
    errors: Vec<String>,
}

impl ScanOutput {
    fn add_check(&mut self, kind: &str) {
        *self.checks.entry(kind.to_string()).or_insert(0) += 1;
    }
    fn cov(&mut self, group: &str, key: &str, n: usize) {
        *self
            .coverage
            .entry(group.to_string())
            .or_default()
            .entry(key.to_string())
            .or_insert(0) += n;
    }
    fn error(&mut self, msg: String) {
        self.errors.push(msg);
    }
}

fn page_slot(pos: usize, page_size: usize) -> (usize, usize) {
    (pos / page_size + 1, pos % page_size + 1)
}

/// 通用可见性检查：期望项在候选列表前 `pages*page_size` 位内可见则通过（返回 true），
/// 否则追加一条 Finding（position/page/slot 记录实际位置；未出现在整份候选列表则为 null）。
#[allow(clippy::too_many_arguments)]
fn check_visible(
    out: &mut ScanOutput,
    kind: &str,
    profile: &str,
    input: &str,
    text: &str,
    expected_source: &str,
    weight: u32,
    dict_rank: u32,
    candidates: &[Candidate],
    pages: usize,
    page_size: usize,
    reason: &str,
) -> bool {
    let limit = pages.saturating_mul(page_size);
    let pos = candidates.iter().position(|c| c.text.as_ref() == text);
    if pos.is_some_and(|p| p < limit) {
        return true;
    }
    let (position, page, slot) = match pos {
        Some(p) => {
            let (pg, sl) = page_slot(p, page_size);
            (Some(p), Some(pg), Some(sl))
        }
        None => (None, None, None),
    };
    out.findings.push(Finding {
        kind: kind.to_string(),
        profile: profile.to_string(),
        input: input.to_string(),
        text: text.to_string(),
        expected_source: expected_source.to_string(),
        source: pos.map(|p| candidates[p].source.label().to_string()),
        weight,
        dict_rank,
        position,
        page,
        slot,
        expected_pages: pages,
        reason: reason.to_string(),
    });
    false
}

#[allow(clippy::too_many_arguments)]
fn rule_finding(
    out: &mut ScanOutput,
    kind: &str,
    profile: &str,
    input: &str,
    text: &str,
    expected_source: &str,
    weight: u32,
    candidates: &[Candidate],
    pages: usize,
    page_size: usize,
    reason: &str,
) {
    let pos = candidates.iter().position(|c| c.text.as_ref() == text);
    let (position, page, slot) = match pos {
        Some(p) => {
            let (pg, sl) = page_slot(p, page_size);
            (Some(p), Some(pg), Some(sl))
        }
        None => (None, None, None),
    };
    out.findings.push(Finding {
        kind: kind.to_string(),
        profile: profile.to_string(),
        input: input.to_string(),
        text: text.to_string(),
        expected_source: expected_source.to_string(),
        source: pos.map(|p| candidates[p].source.label().to_string()),
        weight,
        dict_rank: 0,
        position,
        page,
        slot,
        expected_pages: pages,
        reason: reason.to_string(),
    });
}

fn tsv_rows(path: &Path) -> Result<Vec<Vec<String>>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    let mut rows = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        rows.push(line.split('\t').map(str::to_string).collect());
    }
    Ok(rows)
}

fn col<'a>(row: &'a [String], idx: usize, file: &str) -> Result<&'a str, String> {
    row.get(idx)
        .map(String::as_str)
        .ok_or_else(|| format!("{file} 列不足: {row:?}"))
}

fn parse_weight(s: &str, file: &str) -> Result<u32, String> {
    s.parse::<u32>()
        .map_err(|_| format!("{file} 权重非法: {s}"))
}

/// 与 pp-core 生僻单字过滤规则同步的门槛（pinyin_chars.pack 主音权重尺度）。
const RARE_PINYIN_SINGLE_WEIGHT: u32 = 15;
const RARE_WUBI_FULL_WEIGHT: u32 = 15;
const RARE_WUBI_PREFIX_WEIGHT: u32 = 100;

fn pinyin_weight(text: &str) -> Option<u32> {
    let mut it = text.chars();
    let ch = it.next()?;
    if it.next().is_some() {
        return None;
    }
    let chars = pp_core::PinyinChars::embedded();
    if chars.rows.is_empty() {
        return None;
    }
    Some(chars.primary(ch).map_or(0, |r| r.weight))
}

fn rare_wubi_excluded(c: &Candidate) -> bool {
    let threshold = match c.source {
        pp_core::Source::WubiPrefix => RARE_WUBI_PREFIX_WEIGHT,
        pp_core::Source::WubiFull => RARE_WUBI_FULL_WEIGHT,
        _ => return false,
    };
    pinyin_weight(&c.text).is_some_and(|w| w < threshold)
}

/// 运行时 ground truth（拼音精确层），按权重降序/文本码序稳定排序后取前 limit 条。
fn expected_pinyin_hits(
    lookup: &dyn PinyinLookup,
    key: &str,
    kind: u16,
    limit: usize,
) -> Vec<PinyinHit> {
    let mut hits = lookup.exact(key, kind, limit.max(1));
    // 权重 0（补充的极生僻/扩展字）不属于“高频应有可见性”期望；只在不足 K 时也不要求其可见。
    hits.retain(|h| h.weight > 0);
    // 与产品生僻单字过滤规则同步：精确单字层低权重字（<15）被过滤；若整层都低权重则保留原 top1。
    if kind == PY_KIND_SINGLE && !pp_core::PinyinChars::embedded().rows.is_empty() {
        let mut all = hits.clone();
        hits.retain(|h| h.weight >= RARE_PINYIN_SINGLE_WEIGHT);
        if hits.is_empty() {
            if let Some(top) = all.drain(..).next() {
                hits.push(top);
            }
        }
    }
    hits.sort_by(|a, b| {
        b.weight
            .cmp(&a.weight)
            .then_with(|| a.text.encode_utf16().cmp(b.text.encode_utf16()))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    hits.truncate(limit);
    hits
}

/// 运行时 ground truth（拼音前缀层），按权重降序/文本码序稳定排序后取前 limit 条。
fn expected_pinyin_prefix_hits(
    lookup: &dyn PinyinLookup,
    prefix: &str,
    kind: u16,
    limit: usize,
) -> Vec<PinyinHit> {
    let mut hits = lookup.prefix(prefix, kind, limit.max(1));
    hits.retain(|h| h.weight > 0);
    hits.sort_by(|a, b| {
        b.weight
            .cmp(&a.weight)
            .then_with(|| a.text.encode_utf16().cmp(b.text.encode_utf16()))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    hits.truncate(limit);
    hits
}

struct ScanCtx<'a> {
    dict: &'a PppyDict,
    lookup: &'a dyn PinyinLookup,
    index: &'static WubiIndex<'static>,
    cfg: Config,
    data_dir: &'a Path,
    opts: &'a AuditOptions,
}

// ---------------------------------------------------------------------------
// clean 静态规则扫描
// ---------------------------------------------------------------------------

fn scan_clean(ctx: &ScanCtx<'_>, out: &mut ScanOutput, kinds: &[Kind]) {
    let phrases_path = ctx.data_dir.join("wubi86").join("phrases.pphr");
    if phrases_path.is_file() {
        pp_core::wubi_phrases::set_configured_path(Some(phrases_path));
    }
    let pinyin_single_keys = match load_pinyin_single_keys(ctx, out) {
        Ok(k) => k,
        Err(e) => {
            out.error(e);
            return;
        }
    };
    if kinds.contains(&Kind::PinyinSingle) {
        scan_pinyin_single(ctx, out, &pinyin_single_keys);
    }
    if kinds.contains(&Kind::PinyinWords) {
        if let Err(e) = scan_pinyin_words(ctx, out) {
            out.error(e);
        }
    }
    if kinds.contains(&Kind::WubiShort) {
        if let Err(e) = scan_wubi_short(ctx, out) {
            out.error(e);
        }
    }
    if kinds.contains(&Kind::WubiAll) {
        if let Err(e) = scan_wubi_all(ctx, out) {
            out.error(e);
        }
    }
    if kinds.contains(&Kind::Mixed) {
        if let Err(e) = scan_mixed(ctx, out, &pinyin_single_keys) {
            out.error(e);
        }
    }
    if kinds.contains(&Kind::PinyinInitial) {
        if let Err(e) = scan_pinyin_initial(ctx, out) {
            out.error(e);
        }
    }
    if kinds.contains(&Kind::PinyinPrefix) {
        if let Err(e) = scan_pinyin_prefix(ctx, out) {
            out.error(e);
        }
    }
    if kinds.contains(&Kind::AutoCommit) {
        if let Err(e) = scan_auto_commit(ctx, out) {
            out.error(e);
        }
    }
}

fn load_pinyin_single_keys(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<Vec<String>, String> {
    let path = ctx.data_dir.join("pinyin").join("pinyin_chars.tsv");
    let rows = tsv_rows(&path)?;
    let mut keys = BTreeSet::new();
    for row in &rows {
        let key = col(row, 1, "pinyin_chars.tsv")?;
        keys.insert(key.to_string());
    }
    let mut len_counts: BTreeMap<String, usize> = BTreeMap::new();
    for key in &keys {
        *len_counts
            .entry(classify_input(key).label().to_string())
            .or_insert(0) += 1;
    }
    out.cov("pinyin_single_keys", "total", keys.len());
    for (class, n) in &len_counts {
        out.cov("pinyin_single_keys", class, *n);
    }
    Ok(keys.into_iter().collect())
}

fn scan_pinyin_single(ctx: &ScanCtx<'_>, out: &mut ScanOutput, keys: &[String]) {
    let kind = "pinyin-single";
    for key in keys {
        let class = classify_input(key);
        // 1 位（a/e/m/n/o）五笔优先且其 wubi 通道可占满上限，拼音单字不要求混输可见；
        // 由 mixed 类别的 len1 不变量（五笔优先）审计，不计入 pinyin-single 可见性期望。
        if class == InputClass::Len1 {
            continue;
        }
        out.add_check(kind);
        let cands = query_candidates(key, &ctx.cfg, ctx.index, &NoBoost, Some(ctx.lookup), None);
        let expected = expected_pinyin_hits(ctx.lookup, key, PY_KIND_SINGLE, ctx.opts.top);
        for (i, hit) in expected.iter().enumerate() {
            let _ = check_visible(
                out,
                kind,
                "clean",
                key,
                &hit.text,
                "pinyin-single",
                hit.weight,
                (i + 1) as u32,
                &cands,
                ctx.opts.pages,
                ctx.opts.page_size,
                "not-visible-in-first-N-pages",
            );
        }
    }
}

fn scan_pinyin_words(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<(), String> {
    let kind = "pinyin-words";
    let path = ctx.data_dir.join("pinyin").join("pinyin_words.tsv");
    let rows = tsv_rows(&path)?;
    let mut max_weight: BTreeMap<String, u32> = BTreeMap::new();
    for row in &rows {
        let key = col(row, 0, "pinyin_words.tsv")?.replace(' ', "'");
        let w = parse_weight(col(row, 2, "pinyin_words.tsv")?, "pinyin_words.tsv")?;
        let e = max_weight.entry(key).or_insert(0);
        if w > *e {
            *e = w;
        }
    }
    let mut keys: Vec<(String, u32)> = max_weight.into_iter().collect();
    keys.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.cov("pinyin_word_keys", "total", keys.len());
    let selected = if ctx.opts.full || ctx.opts.word_keys == 0 {
        keys.len()
    } else {
        ctx.opts.word_keys.min(keys.len())
    };
    out.cov("pinyin_word_keys", "selected", selected);
    keys.truncate(selected);
    for (key, _) in keys {
        out.add_check(kind);
        let cands = query_candidates(&key, &ctx.cfg, ctx.index, &NoBoost, Some(ctx.lookup), None);
        let expected = expected_pinyin_hits(ctx.lookup, &key, PY_KIND_FULL, ctx.opts.word_top);
        for (i, hit) in expected.iter().enumerate() {
            let _ = check_visible(
                out,
                kind,
                "clean",
                &key,
                &hit.text,
                "pinyin-full",
                hit.weight,
                (i + 1) as u32,
                &cands,
                ctx.opts.pages,
                ctx.opts.page_size,
                "not-visible-in-first-N-pages",
            );
        }
    }
    Ok(())
}

fn load_wubi_short_codes(ctx: &ScanCtx<'_>) -> Result<Vec<String>, String> {
    let dir = ctx.data_dir.join("wubi86");
    let mut codes = BTreeSet::new();
    for file in ["jian1.tsv", "jian2.tsv", "jian3.tsv"] {
        for row in tsv_rows(&dir.join(file))? {
            let code = col(&row, 0, file)?;
            if !code.is_empty() && code.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
                codes.insert(code.to_string());
            }
        }
    }
    Ok(codes.into_iter().collect())
}

fn scan_wubi_short(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<(), String> {
    let kind = "wubi-short";
    let codes = load_wubi_short_codes(ctx)?;
    out.cov("wubi_short_codes", "total", codes.len());
    out.cov("wubi_short_codes", "selected", codes.len());
    let profile = "clean";
    for code in &codes {
        let class = classify_input(code);
        let pure = query_candidates(code, &ctx.cfg, ctx.index, &NoBoost, None, None);
        let mixed = query_candidates(code, &ctx.cfg, ctx.index, &NoBoost, Some(ctx.lookup), None);
        // ground truth：运行时纯五笔结果里的简码来源项。
        let short_items: Vec<&Candidate> = pure
            .iter()
            .filter(|c| {
                matches!(
                    c.source,
                    pp_core::Source::WubiJian1
                        | pp_core::Source::WubiJian2
                        | pp_core::Source::WubiJian3
                )
            })
            .collect();
        for cand in &short_items {
            out.add_check(kind);
            let _ = check_visible(
                out,
                kind,
                profile,
                code,
                &cand.text,
                cand.source.label(),
                cand.weight,
                1,
                &pure,
                ctx.opts.pages,
                ctx.opts.page_size,
                "wubi-short-not-visible-pure",
            );
            // 混输可见性分类规则。
            let expect_mixed = match class {
                InputClass::Len1 | InputClass::NonComplete => true,
                InputClass::Complete2 => true,
                InputClass::Complete3to4 => cand.weight >= HIGH_JIAN3_WEIGHT,
                _ => false,
            };
            if expect_mixed {
                let _ = check_visible(
                    out,
                    kind,
                    profile,
                    code,
                    &cand.text,
                    cand.source.label(),
                    cand.weight,
                    1,
                    &mixed,
                    ctx.opts.pages,
                    ctx.opts.page_size,
                    "wubi-short-not-visible-mixed",
                );
            } else if class == InputClass::Complete3to4 {
                out.cov("wubi_short_codes", "low_weight_j3_after_pinyin", 1);
            }
        }
    }
    Ok(())
}

struct WubiCodeList {
    codes: Vec<String>,
    total: usize,
    selected: usize,
}

fn load_wubi_all_codes(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<WubiCodeList, String> {
    let dir = ctx.data_dir.join("wubi86");
    let rows = tsv_rows(&dir.join("chars.tsv"))?;
    let mut max_weight: BTreeMap<String, u32> = BTreeMap::new();
    for row in &rows {
        let code = col(row, 1, "chars.tsv")?;
        if code.is_empty() || !code.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
            continue;
        }
        let w = parse_weight(col(row, 2, "chars.tsv")?, "chars.tsv")?;
        let e = max_weight.entry(code.to_string()).or_insert(0);
        if w > *e {
            *e = w;
        }
    }
    let char_codes_total = max_weight.len();
    let phrases_path = dir.join("phrases.pphr");
    let mut phrase_codes = 0usize;
    if ctx.opts.full && phrases_path.is_file() {
        match WubiPhrases::load_from_path(&phrases_path) {
            Ok(ph) => {
                for e in &ph.entries {
                    let code = e.code.as_str();
                    if !code.is_empty() && code.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
                        let entry = max_weight.entry(code.to_string()).or_insert(0);
                        if e.weight > *entry {
                            *entry = e.weight;
                        }
                        phrase_codes += 1;
                    }
                }
            }
            Err(e) => out.error(format!("{}: {e}", phrases_path.display())),
        }
    }
    let mut codes: Vec<(String, u32)> = max_weight.into_iter().collect();
    codes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total = codes.len();
    let selected = if ctx.opts.full || ctx.opts.wubi_codes == 0 {
        total
    } else {
        ctx.opts.wubi_codes.min(total)
    };
    out.cov("wubi_all_codes", "char_codes_total", char_codes_total);
    out.cov("wubi_all_codes", "phrase_entries", phrase_codes);
    out.cov("wubi_all_codes", "total", total);
    out.cov("wubi_all_codes", "selected", selected);
    codes.truncate(selected);
    Ok(WubiCodeList {
        codes: codes.into_iter().map(|(c, _)| c).collect(),
        total,
        selected,
    })
}

fn scan_wubi_all(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<(), String> {
    let kind = "wubi-all";
    let list = load_wubi_all_codes(ctx, out)?;
    let _ = (list.total, list.selected);
    let profile = "clean";
    for code in &list.codes {
        let class = classify_input(code);
        let pure = query_candidates(code, &ctx.cfg, ctx.index, &NoBoost, None, None);
        if pure.is_empty() {
            continue;
        }
        // 权重 0 的极生僻/扩展补全字（常见于 3 位前缀尾巴）不属于高频期望，避免任意零权重字误报。
        let mut expected: Vec<&Candidate> = pure.iter().filter(|c| c.weight > 0).collect();
        expected.sort_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then_with(|| a.text.encode_utf16().cmp(b.text.encode_utf16()))
        });
        expected.truncate(ctx.opts.wubi_top);
        if expected.is_empty() {
            continue;
        }
        for (i, cand) in expected.iter().enumerate() {
            out.add_check(kind);
            let _ = check_visible(
                out,
                kind,
                profile,
                code,
                &cand.text,
                cand.source.label(),
                cand.weight,
                (i + 1) as u32,
                &pure,
                ctx.opts.pages,
                ctx.opts.page_size,
                "wubi-all-not-visible-pure",
            );
        }
        // 混输：仅对规则保证「五笔在拼音前」的输入类做可见性检查。
        let mut mixed_expect: Vec<&Candidate> = match class {
            InputClass::Len1 | InputClass::NonComplete => expected.clone(),
            InputClass::Complete2 => {
                let mut v: Vec<&Candidate> = pure
                    .iter()
                    .filter(|c| c.weight > 0 && !matches!(c.source, pp_core::Source::WubiPrefix))
                    .collect();
                v.sort_by(|a, b| {
                    b.weight
                        .cmp(&a.weight)
                        .then_with(|| a.text.encode_utf16().cmp(b.text.encode_utf16()))
                });
                v.truncate(ctx.opts.wubi_top);
                v
            }
            _ => Vec::new(),
        };
        if !mixed_expect.is_empty() && !code.contains('z') {
            let pinyin_nonempty =
                !pp_core::query_pinyin_channel(code, &ctx.cfg, ctx.lookup, &NoBoost)
                    .candidates
                    .is_empty();
            if pinyin_nonempty {
                mixed_expect.retain(|c| !rare_wubi_excluded(c));
            }
        }
        if !mixed_expect.is_empty() && !code.contains('z') {
            let mixed =
                query_candidates(code, &ctx.cfg, ctx.index, &NoBoost, Some(ctx.lookup), None);
            for cand in mixed_expect {
                out.add_check(kind);
                let _ = check_visible(
                    out,
                    kind,
                    profile,
                    code,
                    &cand.text,
                    cand.source.label(),
                    cand.weight,
                    1,
                    &mixed,
                    ctx.opts.pages,
                    ctx.opts.page_size,
                    "wubi-all-not-visible-mixed",
                );
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// mixed 分类不变量
// ---------------------------------------------------------------------------

fn scan_mixed(
    ctx: &ScanCtx<'_>,
    out: &mut ScanOutput,
    pinyin_keys: &[String],
) -> Result<(), String> {
    let kind = "mixed";
    let profile = "clean";
    let pages = ctx.opts.pages;
    let page_size = ctx.opts.page_size;
    let mut inputs: Vec<String> = pinyin_keys.to_vec();
    for s in [
        "b", "a", "z", "zh", "ch", "sh", "wq", "nh", "zw", "eigt", "fu'gai", "xi'an", "nihao",
        "zhongguo", "zhuang", "shuang", "fu", "deng", "fuga", "denglu",
    ] {
        inputs.push(s.to_string());
    }
    inputs.sort();
    inputs.dedup();
    out.cov("mixed_inputs", "total", inputs.len());
    for input in &inputs {
        let class = classify_input(input);
        out.cov("mixed_inputs", class.label(), 1);
        if class == InputClass::Invalid {
            continue;
        }
        out.add_check(kind);
        let mq = query_mixed(input, &ctx.cfg, ctx.index, &NoBoost, ctx.lookup);
        let cands = &mq.candidates;
        // 1) 去重/上限不变量。
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (idx, c) in cands.iter().enumerate() {
            if seen.insert(c.text.as_ref(), idx).is_some() {
                rule_finding(
                    out,
                    kind,
                    profile,
                    input,
                    c.text.as_ref(),
                    "unique-candidate-text",
                    c.weight,
                    cands,
                    pages,
                    page_size,
                    "duplicate-candidate-text",
                );
            }
        }
        if cands.len() > MIXED_MAX_CANDIDATES {
            rule_finding(
                out,
                kind,
                profile,
                input,
                input,
                "candidate-cap",
                cands.len() as u32,
                cands,
                pages,
                page_size,
                "exceeds-mixed-max-candidates",
            );
        }
        if class.pure_pinyin() && cands.len() > PINYIN_CHANNEL_LIMIT {
            rule_finding(
                out,
                kind,
                profile,
                input,
                input,
                "pinyin-channel-cap",
                cands.len() as u32,
                cands,
                pages,
                page_size,
                "exceeds-pinyin-channel-limit",
            );
        }
        // 2) 分类顺序不变量。
        let first_pinyin = cands.iter().position(|c| c.source.is_pinyin());
        let first_wubi = cands
            .iter()
            .position(|c| c.source.is_wubi() || c.source == pp_core::Source::User);
        match class {
            InputClass::Complete3to4 => {
                if let Some(fp) = first_pinyin {
                    // 拼音前只允许高权重 j3（clean 无用户层）。
                    for (idx, c) in cands.iter().enumerate().take(fp) {
                        let allowed =
                            c.source == pp_core::Source::WubiJian3 && c.weight >= HIGH_JIAN3_WEIGHT;
                        if !allowed {
                            rule_finding(
                                out,
                                kind,
                                profile,
                                input,
                                c.text.as_ref(),
                                "pinyin-or-high-jian3",
                                c.weight,
                                cands,
                                pages,
                                page_size,
                                &format!("wubi-before-pinyin-not-high-jian3(idx={idx})"),
                            );
                        }
                    }
                    // 高权重 j3 不得落到拼音之后。
                    for c in cands.iter().skip(fp) {
                        if c.source == pp_core::Source::WubiJian3 && c.weight >= HIGH_JIAN3_WEIGHT {
                            rule_finding(
                                out,
                                kind,
                                profile,
                                input,
                                c.text.as_ref(),
                                "high-jian3-before-pinyin",
                                c.weight,
                                cands,
                                pages,
                                page_size,
                                "high-jian3-after-pinyin",
                            );
                        }
                    }
                    let ok_first = cands[0].source.is_pinyin()
                        || (cands[0].source == pp_core::Source::WubiJian3
                            && cands[0].weight >= HIGH_JIAN3_WEIGHT);
                    if !ok_first {
                        rule_finding(
                            out,
                            kind,
                            profile,
                            input,
                            cands[0].text.as_ref(),
                            "pinyin-or-high-jian3",
                            cands[0].weight,
                            cands,
                            pages,
                            page_size,
                            "first-candidate-not-pinyin-or-high-jian3",
                        );
                    }
                }
                // 完整音节 Z 通配：有拼音候选时五笔通配必须整体跳过。
                if input.contains('z') && mq.wubi.is_some() && !cands.is_empty() {
                    rule_finding(
                        out,
                        kind,
                        profile,
                        input,
                        input,
                        "z-wildcard-skipped",
                        0,
                        cands,
                        pages,
                        page_size,
                        "z-wildcard-not-skipped-for-complete-syllable",
                    );
                }
            }
            InputClass::Complete2 => {
                let wubi_cands: Vec<&Candidate> = cands
                    .iter()
                    .filter(|c| c.source.is_wubi() || c.source == pp_core::Source::User)
                    .collect();
                let non_prefix: Vec<&Candidate> = wubi_cands
                    .iter()
                    .copied()
                    .filter(|c| !matches!(c.source, pp_core::Source::WubiPrefix))
                    .collect();
                let prefix_only: Vec<&Candidate> = wubi_cands
                    .iter()
                    .copied()
                    .filter(|c| matches!(c.source, pp_core::Source::WubiPrefix))
                    .collect();
                let pinyin_cands: Vec<&Candidate> =
                    cands.iter().filter(|c| c.source.is_pinyin()).collect();
                if !non_prefix.is_empty()
                    && first_pinyin.is_some_and(|fp| {
                        cands
                            .iter()
                            .position(|c| {
                                !matches!(c.source, pp_core::Source::WubiPrefix)
                                    && (c.source.is_wubi() || c.source == pp_core::Source::User)
                            })
                            .is_some_and(|nw| nw > fp)
                    })
                {
                    let offending = cands
                        .iter()
                        .find(|c| {
                            !matches!(c.source, pp_core::Source::WubiPrefix)
                                && (c.source.is_wubi() || c.source == pp_core::Source::User)
                        })
                        .map(|c| c.text.as_ref().to_string())
                        .unwrap_or_default();
                    rule_finding(
                        out,
                        kind,
                        profile,
                        input,
                        &offending,
                        "wubi-nonprefix-before-pinyin",
                        0,
                        cands,
                        pages,
                        page_size,
                        "complete2-pinyin-before-wubi-nonprefix",
                    );
                }
                // 拼音必须先于五笔前缀补全。
                if let (Some(last_py), Some(first_pf)) = (
                    pinyin_cands
                        .iter()
                        .filter_map(|c| cands.iter().position(|x| x.text == c.text))
                        .max(),
                    prefix_only
                        .iter()
                        .filter_map(|c| cands.iter().position(|x| x.text == c.text))
                        .min(),
                ) {
                    if first_pf < last_py {
                        let text = cands[first_pf].text.to_string();
                        rule_finding(
                            out,
                            kind,
                            profile,
                            input,
                            &text,
                            "wubi-prefix-after-pinyin",
                            cands[first_pf].weight,
                            cands,
                            pages,
                            page_size,
                            "complete2-prefix-before-pinyin",
                        );
                    }
                }
                if input.contains('z') && mq.wubi.is_some() && !cands.is_empty() {
                    rule_finding(
                        out,
                        kind,
                        profile,
                        input,
                        input,
                        "z-wildcard-skipped",
                        0,
                        cands,
                        pages,
                        page_size,
                        "z-wildcard-not-skipped-for-complete-syllable",
                    );
                }
            }
            InputClass::Len1 | InputClass::NonComplete => {
                if let (Some(fp), Some(lw)) = (
                    first_pinyin,
                    cands
                        .iter()
                        .rposition(|c| c.source.is_wubi() || c.source == pp_core::Source::User),
                ) {
                    if fp < lw {
                        let text = cands[fp].text.to_string();
                        rule_finding(
                            out,
                            kind,
                            profile,
                            input,
                            &text,
                            "wubi-before-pinyin",
                            cands[fp].weight,
                            cands,
                            pages,
                            page_size,
                            "noncomplete-pinyin-before-wubi",
                        );
                    }
                }
                if first_wubi.is_some_and(|w| w > 0) {
                    let text = cands[0].text.to_string();
                    rule_finding(
                        out,
                        kind,
                        profile,
                        input,
                        &text,
                        "wubi-first",
                        cands[0].weight,
                        cands,
                        pages,
                        page_size,
                        "noncomplete-first-candidate-not-wubi",
                    );
                }
            }
            InputClass::Apostrophe | InputClass::Long | InputClass::CompleteLong => {
                if let Some(c) = cands.iter().find(|c| !c.source.is_pinyin()) {
                    rule_finding(
                        out,
                        kind,
                        profile,
                        input,
                        c.text.as_ref(),
                        "pinyin-only",
                        c.weight,
                        cands,
                        pages,
                        page_size,
                        "pure-pinyin-input-has-wubi-candidate",
                    );
                }
                if mq.wubi.is_some() {
                    rule_finding(
                        out,
                        kind,
                        profile,
                        input,
                        input,
                        "pinyin-only",
                        0,
                        cands,
                        pages,
                        page_size,
                        "pure-pinyin-input-should-not-have-wubi-channel",
                    );
                }
            }
            InputClass::Invalid => {}
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 简拼 / 前缀 / 自动上屏边界 / Config 组合矩阵（M1 扩展）
// ---------------------------------------------------------------------------

/// 简拼（PY_KIND_INITIAL）审计：全部 runtime 简拼键（按最高权重取 quick 子集/full 全量），
/// 直接调用产品拼音通道 query_pinyin_channel（与混输同一实现）检查精确简拼层 ground truth
/// 前 word_top 项在拼音通道候选中存在且相对顺序单调。混输 ≤4 位时五笔/精确全拼层先于简拼层，
/// 因此不把“混输前 N 页可见”作为简拼期望，避免把合法优先级误报为缺失。
fn scan_pinyin_initial(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<(), String> {
    let kind = "pinyin-initial";
    let mut keys: Vec<(String, u32)> = Vec::new();
    for idx in 0..ctx.dict.header().key_count {
        let Some(rec) = ctx.dict.key_record(idx) else {
            continue;
        };
        if rec.kind != PY_KIND_INITIAL {
            continue;
        }
        let Some(k) = ctx.dict.key_str(idx) else {
            continue;
        };
        if k.len() < 2
            || k.len() > MAX_PINYIN_BUFFER_LEN
            || !k.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'')
        {
            continue;
        }
        let w = ctx
            .lookup
            .exact(&k, PY_KIND_INITIAL, 1)
            .first()
            .map_or(0, |h| h.weight);
        if w > 0 {
            keys.push((k, w));
        }
    }
    keys.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    keys.dedup_by(|a, b| a.0 == b.0);
    out.cov("pinyin_initial_keys", "total", keys.len());
    let selected = if ctx.opts.full || ctx.opts.word_keys == 0 {
        keys.len()
    } else {
        ctx.opts.word_keys.min(keys.len())
    };
    out.cov("pinyin_initial_keys", "selected", selected);
    keys.truncate(selected);
    for (key, _) in keys {
        out.add_check(kind);
        let channel = query_pinyin_channel(&key, &ctx.cfg, ctx.lookup, &NoBoost);
        let cands = &channel.candidates;
        let expected = expected_pinyin_hits(ctx.lookup, &key, PY_KIND_INITIAL, ctx.opts.word_top);
        let mut last_pos: Option<usize> = None;
        for hit in &expected {
            let pos = cands.iter().position(|c| c.text.as_ref() == hit.text);
            match pos {
                None => {
                    rule_finding(
                        out,
                        kind,
                        "clean",
                        &key,
                        &hit.text,
                        "pinyin-initial",
                        hit.weight,
                        &[],
                        ctx.opts.pages,
                        ctx.opts.page_size,
                        "initial-tier-expected-missing",
                    );
                }
                Some(p) => {
                    if last_pos.is_some_and(|lp| p < lp) {
                        rule_finding(
                            out,
                            kind,
                            "clean",
                            &key,
                            &hit.text,
                            "pinyin-initial",
                            hit.weight,
                            cands,
                            ctx.opts.pages,
                            ctx.opts.page_size,
                            "initial-tier-order-violation",
                        );
                    }
                    last_pos = Some(p);
                }
            }
        }
    }
    Ok(())
}
/// 前缀补全（PY_KIND_FULL 前缀层）审计：取全拼键去掉末音节最后一个字母作为纯拼音前缀输入
/// （含撇号，避免五笔通道抢位），检查运行时 prefix 层 ground truth 前 word_top 项在前缀候选里
/// 存在且顺序单调（不要求一定在前 N 页，因简拼 tier 可能排在完整前缀之前）。
fn scan_pinyin_prefix(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<(), String> {
    let kind = "pinyin-prefix";
    let mut keys: Vec<(String, u32)> = Vec::new();
    for idx in 0..ctx.dict.header().key_count {
        let Some(rec) = ctx.dict.key_record(idx) else {
            continue;
        };
        if rec.kind != PY_KIND_FULL {
            continue;
        }
        let Some(k) = ctx.dict.key_str(idx) else {
            continue;
        };
        if !k.contains('\'') {
            continue;
        }
        let Some(last) = k.rsplit('\'').next() else {
            continue;
        };
        if last.len() < 2 {
            continue;
        }
        let w = ctx
            .lookup
            .exact(&k, PY_KIND_FULL, 1)
            .first()
            .map_or(0, |h| h.weight);
        if w > 0 {
            keys.push((k.to_string(), w));
        }
    }
    keys.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    keys.dedup_by(|a, b| a.0 == b.0);
    out.cov("pinyin_prefix_keys", "total", keys.len());
    let selected = if ctx.opts.full || ctx.opts.word_keys == 0 {
        keys.len()
    } else {
        ctx.opts.word_keys.min(keys.len())
    };
    out.cov("pinyin_prefix_keys", "selected", selected);
    keys.truncate(selected);
    for (key, _) in keys {
        let Some(last_ch) = key.chars().last() else {
            continue;
        };
        let Some(input) = key.strip_suffix(last_ch) else {
            continue;
        };
        if input.len() < 2 || !input.ends_with(|c: char| c.is_ascii_lowercase()) {
            continue;
        }
        let expected =
            expected_pinyin_prefix_hits(ctx.lookup, input, PY_KIND_FULL, ctx.opts.word_top);
        if expected.is_empty() {
            continue;
        }
        out.add_check(kind);
        let cands = query_candidates(input, &ctx.cfg, ctx.index, &NoBoost, Some(ctx.lookup), None);
        for hit in &expected {
            let pos = cands.iter().position(|c| c.text.as_ref() == hit.text);
            if pos.is_none() {
                rule_finding(
                    out,
                    kind,
                    "clean",
                    input,
                    &hit.text,
                    "pinyin-full-prefix",
                    hit.weight,
                    &cands,
                    ctx.opts.pages,
                    ctx.opts.page_size,
                    "prefix-expected-missing",
                );
            }
        }
    }
    Ok(())
}

fn load_auto_commit_codes(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<Vec<String>, String> {
    let dir = ctx.data_dir.join("wubi86");
    let rows = tsv_rows(&dir.join("chars.tsv"))?;
    let mut max_weight: BTreeMap<String, u32> = BTreeMap::new();
    let mut add = |code: &str, w: u32| {
        if code.len() == 4 && code.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
            let e = max_weight.entry(code.to_string()).or_insert(0);
            if w > *e {
                *e = w;
            }
        }
    };
    for row in &rows {
        let code = col(row, 1, "chars.tsv")?;
        let w = parse_weight(col(row, 2, "chars.tsv")?, "chars.tsv")?;
        add(code, w);
    }
    if ctx.opts.full {
        let phrases_path = dir.join("phrases.pphr");
        if phrases_path.is_file() {
            match WubiPhrases::load_from_path(&phrases_path) {
                Ok(ph) => {
                    for e in &ph.entries {
                        add(e.code.as_str(), e.weight);
                    }
                }
                Err(e) => out.error(format!("{}: {e}", phrases_path.display())),
            }
        }
    }
    let mut codes: Vec<(String, u32)> = max_weight.into_iter().collect();
    codes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total = codes.len();
    let selected = if ctx.opts.full || ctx.opts.auto_codes == 0 {
        total
    } else {
        ctx.opts.auto_codes.min(total)
    };
    out.cov("auto_commit_codes", "total", total);
    out.cov("auto_commit_codes", "selected", selected);
    codes.truncate(selected);
    Ok(codes.into_iter().map(|(c, _)| c).collect())
}

/// H-01 独立基准：直接扫描词典全部 FULL/SINGLE 键，建立“可续写前缀”集合，不复用被测函数。
fn independent_longer_prefixes(dict: &PppyDict) -> std::collections::HashSet<Vec<u8>> {
    let mut prefixes = std::collections::HashSet::new();
    for idx in 0..dict.view().key_count() {
        let Some(rec) = dict.key_record(idx) else {
            continue;
        };
        if rec.kind != 1 && rec.kind != 3 {
            continue;
        }
        let Some(key) = dict.key_str(idx) else {
            continue;
        };
        let stripped: Vec<u8> = key.bytes().filter(|&b| b != b'\'').collect();
        for len in 1..stripped.len() {
            prefixes.insert(stripped[..len].to_vec());
        }
    }
    prefixes
}

/// 自动上屏边界矩阵：对 4 码候选逐一通过状态机/Engine 实际键入 4 键验证——
/// 五笔唯一且无更长拼音续写 → 第 4 键必须提交该候选；唯一但存在更长全拼音续写（fuga/denglu 类）
/// → 不得提交；多候选/不可用/Z 通配 → 不得提交。另含固定 Z 通配输入。
fn scan_auto_commit(ctx: &ScanCtx<'_>, out: &mut ScanOutput) -> Result<(), String> {
    let kind = "auto-commit";
    let profile = "clean";
    let codes = load_auto_commit_codes(ctx, out)?;
    let mut cases: Vec<String> = codes;
    for z in ["zzzz", "zzza", "zabc", "azzz"] {
        cases.push(z.to_string());
    }
    out.cov("auto_commit_codes", "fixed_z_cases", 4);
    let longer_prefixes = independent_longer_prefixes(ctx.dict);
    for code in &cases {
        out.add_check(kind);
        let wq = ctx
            .index
            .query_with(code, QueryOptions::from_config(&ctx.cfg), &NoBoost);
        let cont = longer_prefixes.contains(code.as_bytes());
        let pure_unique = !wq.invalid_input
            && !wq.z_overflow
            && wq.z_wildcards == 0
            && wq.available == 1
            && wq.candidates.len() == 1;
        // 混输实际 Wubi 通道：拼音通道有候选时会过滤低权重/表外 Wubi 全码/前缀单字，可能只剩 0 条。
        let mq = query_mixed(code, &ctx.cfg, ctx.index, &NoBoost, ctx.lookup);
        let wq_eff = mq.wubi.as_ref();
        let unique_eff = wq_eff.is_some_and(|w| {
            !w.invalid_input
                && !w.z_overflow
                && w.z_wildcards == 0
                && w.available == 1
                && w.candidates.len() == 1
        });
        let expected_commit = unique_eff && !cont;
        if expected_commit {
            out.cov("auto_commit_codes", "expected_commit", 1);
        } else if cont && unique_eff {
            out.cov("auto_commit_codes", "expected_continuation_guard", 1);
        } else if wq.z_wildcards > 0 || wq.z_overflow {
            out.cov("auto_commit_codes", "expected_z_no_commit", 1);
        } else if pure_unique && !unique_eff {
            out.cov("auto_commit_codes", "expected_rare_filtered_no_commit", 1);
        } else {
            out.cov("auto_commit_codes", "expected_non_unique_no_commit", 1);
        }
        let mut eng = Engine::new(ctx.cfg.clone(), ctx.index, Some(ctx.lookup), NoLexicon)
            .with_state(State::new(&ctx.cfg).with_chinese(true));
        let mut last = None;
        for ch in code.chars() {
            last = Some(eng.process_key(&KeyEvent::char(ch), FIXTURE_NOW));
        }
        let Some(out4) = last else {
            continue;
        };
        let empty: Vec<Candidate> = Vec::new();
        if expected_commit {
            let cand = &wq_eff.expect("unique_eff implies Some").candidates[0];
            let ok = out4
                .commit
                .as_ref()
                .is_some_and(|c| c.text.as_ref() == cand.text.as_ref() && c.raw.as_ref() == code);
            if !ok {
                let (text, reason) = match &out4.commit {
                    Some(c) => (c.text.to_string(), "unique4-auto-committed-wrong-text"),
                    None => (cand.text.to_string(), "unique4-not-auto-committed"),
                };
                rule_finding(
                    out,
                    kind,
                    profile,
                    code,
                    &text,
                    cand.source.label(),
                    cand.weight,
                    &empty,
                    ctx.opts.pages,
                    ctx.opts.page_size,
                    reason,
                );
            }
        } else if let Some(c) = &out4.commit {
            let reason = if cont && unique_eff {
                "continuation-guard-broken"
            } else if wq.z_wildcards > 0 || wq.z_overflow {
                "z-wildcard-unexpected-autocommit"
            } else if pure_unique && !unique_eff {
                "rare-filtered-candidate-unexpected-autocommit"
            } else {
                "non-unique4-unexpected-autocommit"
            };
            rule_finding(
                out,
                kind,
                profile,
                code,
                &c.text,
                "no-auto-commit",
                0,
                &empty,
                ctx.opts.pages,
                ctx.opts.page_size,
                reason,
            );
        }
    }
    Ok(())
}

/// Config 组合 profile：mixed_pinyin=false / mixed_pinyin_full=false / mixed_pinyin_initial=false /
/// z_wildcard=false / auto_commit_unique4=false 的行为边界（用产品同一查询/状态机 API）。
fn scan_config_matrix(ctx: &ScanCtx<'_>, out: &mut ScanOutput) {
    let kind = "profile-config";
    let profile = "config";
    let empty: Vec<Candidate> = Vec::new();

    // 1) 关闭混输：结果必须与纯五笔路径一致，且不含任何拼音候选（含撇号输入也不走拼音）。
    let mut cfg_off = ctx.cfg.clone();
    cfg_off.input.mixed_pinyin = false;
    let mixed_off = query_candidates("yu", &cfg_off, ctx.index, &NoBoost, Some(ctx.lookup), None);
    let pure_wubi = query_candidates("yu", &ctx.cfg, ctx.index, &NoBoost, None, None);
    out.add_check(kind);
    if cand_texts(&mixed_off) != cand_texts(&pure_wubi) {
        let offending = mixed_off
            .iter()
            .zip(pure_wubi.iter())
            .find(|(a, b)| a.text != b.text || a.source != b.source)
            .map(|(a, _)| a.text.to_string())
            .unwrap_or_else(|| "yu".to_string());
        rule_finding(
            out,
            kind,
            profile,
            "yu",
            &offending,
            "same-as-pure-wubi",
            0,
            &mixed_off,
            ctx.opts.pages,
            ctx.opts.page_size,
            "mixed-off-differs-from-pure-wubi",
        );
    }
    out.add_check(kind);
    if let Some(c) = mixed_off.iter().find(|c| c.source.is_pinyin()) {
        rule_finding(
            out,
            kind,
            profile,
            "yu",
            c.text.as_ref(),
            "no-pinyin-when-mixed-off",
            0,
            &mixed_off,
            ctx.opts.pages,
            ctx.opts.page_size,
            "mixed-off-has-pinyin-candidate",
        );
    }
    out.add_check(kind);
    let off_apostrophe = query_candidates(
        "fu'gai",
        &cfg_off,
        ctx.index,
        &NoBoost,
        Some(ctx.lookup),
        None,
    );
    if let Some(c) = off_apostrophe.iter().find(|c| c.source.is_pinyin()) {
        rule_finding(
            out,
            kind,
            profile,
            "fu'gai",
            c.text.as_ref(),
            "no-pinyin-when-mixed-off",
            c.weight,
            &off_apostrophe,
            ctx.opts.pages,
            ctx.opts.page_size,
            "mixed-off-apostrophe-has-pinyin-candidate",
        );
    }

    // 2) 关闭全拼只留简拼：yu 的简拼层期望可见；单字精确层首位不应由全拼通道返回。
    let mut cfg_no_full = ctx.cfg.clone();
    cfg_no_full.input.mixed_pinyin_full = false;
    let initial_expected =
        expected_pinyin_hits(ctx.lookup, "yu", PY_KIND_INITIAL, ctx.opts.word_top);
    let cands_no_full = query_candidates(
        "yu",
        &cfg_no_full,
        ctx.index,
        &NoBoost,
        Some(ctx.lookup),
        None,
    );
    out.add_check(kind);
    for (i, hit) in initial_expected.iter().enumerate() {
        let _ = check_visible(
            out,
            kind,
            profile,
            "yu",
            &hit.text,
            "pinyin-initial",
            hit.weight,
            (i + 1) as u32,
            &cands_no_full,
            ctx.opts.pages,
            ctx.opts.page_size,
            "full-disabled-initial-expected-not-visible",
        );
    }
    if let Some(single) = expected_pinyin_hits(ctx.lookup, "yu", PY_KIND_SINGLE, 1).first() {
        let initial_texts: BTreeSet<&str> =
            initial_expected.iter().map(|h| h.text.as_str()).collect();
        if !initial_texts.contains(single.text.as_str()) {
            out.add_check(kind);
            if let Some(c) = cands_no_full
                .iter()
                .find(|c| c.text.as_ref() == single.text.as_str() && c.source.is_pinyin())
            {
                rule_finding(
                    out,
                    kind,
                    profile,
                    "yu",
                    &single.text,
                    "initial-only-no-full-exact",
                    c.weight,
                    &cands_no_full,
                    ctx.opts.pages,
                    ctx.opts.page_size,
                    "full-disabled-returned-single-exact",
                );
            }
        }
    }

    // 3) 关闭简拼只留全拼：简拼 exact 候选不得从拼音通道返回（wqin 的例子）。
    let mut cfg_no_initial = ctx.cfg.clone();
    cfg_no_initial.input.mixed_pinyin_initial = false;
    let initial_hits = expected_pinyin_hits(ctx.lookup, "wqin", PY_KIND_INITIAL, 5);
    let cands_no_initial = query_candidates(
        "wqin",
        &cfg_no_initial,
        ctx.index,
        &NoBoost,
        Some(ctx.lookup),
        None,
    );
    out.add_check(kind);
    for hit in &initial_hits {
        if cands_no_initial
            .iter()
            .any(|c| c.text.as_ref() == hit.text.as_str() && c.source.is_pinyin())
        {
            rule_finding(
                out,
                kind,
                profile,
                "wqin",
                &hit.text,
                "full-only-no-initial",
                hit.weight,
                &cands_no_initial,
                ctx.opts.pages,
                ctx.opts.page_size,
                "initial-disabled-returned-initial",
            );
        }
    }

    // 4) 关闭 Z 通配：zw 不得再展开五笔 Z 通配候选。
    let mut cfg_no_z = ctx.cfg.clone();
    cfg_no_z.input.z_wildcard = false;
    let wq_no_z = ctx
        .index
        .query_with("zw", QueryOptions::from_config(&cfg_no_z), &NoBoost);
    out.add_check(kind);
    if wq_no_z.candidates.iter().any(|c| c.source.is_wubi()) {
        rule_finding(
            out,
            kind,
            profile,
            "zw",
            "zw",
            "no-z-expansion",
            0,
            &empty,
            ctx.opts.pages,
            ctx.opts.page_size,
            "z-disabled-still-expanded",
        );
    }
    let cands_no_z = query_candidates("zw", &cfg_no_z, ctx.index, &NoBoost, Some(ctx.lookup), None);
    out.add_check(kind);
    if let Some(c) = cands_no_z.iter().find(|c| c.source.is_wubi()) {
        rule_finding(
            out,
            kind,
            profile,
            "zw",
            c.text.as_ref(),
            "no-z-expansion",
            c.weight,
            &cands_no_z,
            ctx.opts.pages,
            ctx.opts.page_size,
            "z-disabled-returned-wubi",
        );
    }

    // 5) 关闭四码唯一自动上屏：wqin（唯一 4 码）第 4 键不得提交。
    let mut cfg_no_auto = ctx.cfg.clone();
    cfg_no_auto.input.auto_commit_unique4 = false;
    let mut eng = Engine::new(cfg_no_auto.clone(), ctx.index, Some(ctx.lookup), NoLexicon)
        .with_state(State::new(&cfg_no_auto).with_chinese(true));
    let mut last = None;
    for ch in "wqin".chars() {
        last = Some(eng.process_key(&KeyEvent::char(ch), FIXTURE_NOW));
    }
    out.add_check(kind);
    if let Some(c) = last.and_then(|o| o.commit) {
        rule_finding(
            out,
            kind,
            profile,
            "wqin",
            &c.text,
            "no-auto-commit",
            0,
            &empty,
            ctx.opts.pages,
            ctx.opts.page_size,
            "auto-commit-disabled-still-committed",
        );
    }
}

// ---------------------------------------------------------------------------
// 合成用户词 / recent profile 夹具
// ---------------------------------------------------------------------------

struct TempDirGuard {
    path: PathBuf,
}
impl TempDirGuard {
    fn new(tag: &str) -> Result<Self, String> {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "pp_audit_visibility_{}_{}_{}",
            std::process::id(),
            tag,
            n
        ));
        std::fs::create_dir_all(&path).map_err(|e| format!("创建临时目录失败: {e}"))?;
        Ok(Self { path })
    }
    fn path(&self) -> &Path {
        &self.path
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn cand_texts(cands: &[Candidate]) -> Vec<(&str, pp_core::Source)> {
    cands.iter().map(|c| (c.text.as_ref(), c.source)).collect()
}

/// 动态调频永久累计频次排序键（与 pp-tsf `user_runtime.rs::recent_bonus_value` 同公式；夹具用）。
pub fn recent_bonus_value(last: u64, count: u32, _now: u64) -> u32 {
    let cnt = count.min(RECENT_COUNT_CAP);
    if cnt == 0 {
        return 0;
    }
    let recency = (last.saturating_sub(RECENT_EPOCH_SECS) / RECENT_TIME_UNIT_SECS)
        .min(u64::from(RECENT_COUNT_STRIDE - 1)) as u32;
    cnt * RECENT_COUNT_STRIDE + recency
}

struct RecentLexicon<'a> {
    store: &'a UserStore,
    recent: &'a BTreeMap<String, (u64, u32)>,
    scope: Cell<u8>,
}

impl UserLexicon for RecentLexicon<'_> {
    fn bonus(&self, text: &str, now: u64) -> u32 {
        self.store.bonus_at(text, now)
    }
    fn bonus_bound(&self, _now: u64) -> Option<u32> {
        Some(USER_WEIGHT_CAP * USER_WEIGHT_FACTOR + RECENCY_BONUS_RECENT)
    }
    fn pinyin_hits(&self, key: &str, kind: u16, exact: bool, limit: usize) -> Vec<PinyinHit> {
        UserStore::pinyin_hits(self.store, key, kind, exact, limit)
    }
    fn wubi_hits(&self, input: &str, now: u64, limit: usize) -> Vec<UserWubiHit> {
        UserStore::wubi_hits(self.store, input, now, limit)
    }
    fn word_state(&self, _text: &str, _wubi_code: &str) -> WordState {
        WordState::Absent
    }
    fn learn(&mut self, _req: &LearnRequest) -> Result<bool, LexiconError> {
        Ok(false)
    }
    fn add_auto_phrase(&mut self, _req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
        Ok(false)
    }
    fn set_recent_scope(&self, scope: u8) {
        self.scope.set(scope);
    }
    fn recency_bonus(&self, text: &str, now: u64) -> u32 {
        let scope = self.scope.get();
        let entry = if scope == RECENT_SCOPE_MIXED {
            self.recent.get(text)
        } else {
            let mut key = String::with_capacity(text.len() + 1);
            key.push(char::from(scope));
            key.push_str(text);
            self.recent.get(&key)
        };
        entry.map_or(0, |&(last, cnt)| recent_bonus_value(last, cnt, now))
    }
    fn recency_bound(&self, _now: u64) -> u32 {
        if self.recent.is_empty() {
            0
        } else {
            RECENT_BONUS_BOUND
        }
    }
}

fn scan_synthetic_user(ctx: &ScanCtx<'_>, out: &mut ScanOutput) {
    let kind = "profile-synthetic-user";
    let profile = "synthetic-user";
    let now = FIXTURE_NOW;
    let guard = match TempDirGuard::new("user") {
        Ok(g) => g,
        Err(e) => {
            out.error(e);
            return;
        }
    };
    let mut store = match UserStore::open(guard.path(), now) {
        Ok(s) => s,
        Err(e) => {
            out.error(format!("打开合成用户库失败: {e}"));
            return;
        }
    };
    // 合成夹具：与真实用户数据无关；「增开」fuga 四码唯一是历史 bug 的通用边界样本。
    if let Err(e) = store.upsert_word("增开", Some("fuga"), None, 1, USER_FLAG_MANUAL, now) {
        out.error(format!("写入合成用户词失败: {e}"));
        return;
    }
    let cfg = ctx.cfg.clone();
    let boost = LexiconBoost::new(&store, now).with_dynamic_freq(cfg.input.dynamic_freq);
    let overlay = LexiconPinyin::new(ctx.lookup, &store);
    let overlay_dyn: &dyn PinyinLookup = &overlay;

    // 1) fuga：用户词「增开」应可见（第一页），且自动上屏护栏应识别更长续写 fu'gai。
    out.add_check(kind);
    let cands = query_candidates(
        "fuga",
        &cfg,
        ctx.index,
        &boost,
        Some(overlay_dyn),
        Some(UserLayer::new(&store, now)),
    );
    let _ = check_visible(
        out,
        kind,
        profile,
        "fuga",
        "增开",
        "user",
        1,
        1,
        &cands,
        ctx.opts.pages,
        ctx.opts.page_size,
        "synthetic-user-word-not-visible",
    );
    out.add_check(kind);
    if !pinyin_has_longer_continuation("fuga", overlay_dyn) {
        rule_finding(
            out,
            kind,
            profile,
            "fuga",
            "增开",
            "continuation-guard",
            1,
            &cands,
            ctx.opts.pages,
            ctx.opts.page_size,
            "longer-pinyin-continuation-guard-missing",
        );
    }
    // 2) fu'gai：基础词典词「覆盖」应可见、第一位为拼音。
    out.add_check(kind);
    let fu_gai = query_candidates(
        "fu'gai",
        &cfg,
        ctx.index,
        &boost,
        Some(overlay_dyn),
        Some(UserLayer::new(&store, now)),
    );
    let expected = expected_pinyin_hits(overlay_dyn, "fu'gai", PY_KIND_FULL, 1);
    if let Some(hit) = expected.first() {
        let _ = check_visible(
            out,
            kind,
            profile,
            "fu'gai",
            &hit.text,
            "pinyin-full",
            hit.weight,
            1,
            &fu_gai,
            ctx.opts.pages,
            ctx.opts.page_size,
            "synthetic-user-base-word-not-visible",
        );
    } else {
        out.error("合成夹具：pppy 缺少 fu'gai 基础词".to_string());
    }
    // 3) 续写护栏对照组：fuga/deng 为 true；wqin/eigt 纯简拼/非拼音码为 false。
    for (input, expect) in [
        ("fuga", true),
        ("deng", true),
        ("wqin", false),
        ("eigt", false),
    ] {
        out.add_check(kind);
        let got = pinyin_has_longer_continuation(input, overlay_dyn);
        if got != expect {
            let cands_empty: Vec<Candidate> = Vec::new();
            rule_finding(
                out,
                kind,
                profile,
                input,
                input,
                "continuation-guard",
                0,
                &cands_empty,
                ctx.opts.pages,
                ctx.opts.page_size,
                if expect {
                    "longer-pinyin-continuation-guard-missing"
                } else {
                    "continuation-guard-false-positive"
                },
            );
        }
    }
}

fn scan_recent(ctx: &ScanCtx<'_>, out: &mut ScanOutput) {
    let kind = "profile-recent";
    let profile = "recent";
    let now = FIXTURE_NOW;
    let guard = match TempDirGuard::new("recent") {
        Ok(g) => g,
        Err(e) => {
            out.error(e);
            return;
        }
    };
    let store = match UserStore::open(guard.path(), now) {
        Ok(s) => s,
        Err(e) => {
            out.error(format!("打开合成用户库失败: {e}"));
            return;
        }
    };
    // 1) 公式单测值锁定（与 pp-tsf 运行期公式一致）。
    if recent_bonus_value(now, 1, now)
        != RECENT_COUNT_STRIDE + ((now - RECENT_EPOCH_SECS) / RECENT_TIME_UNIT_SECS) as u32
    {
        out.error("recent_bonus_value 公式与运行时不一致".to_string());
    }
    if recent_bonus_value(now, 0, now) != 0 {
        out.error("recent_bonus_value 未选中次数应为 0".to_string());
    }

    let cfg = ctx.cfg.clone();
    let clean_boost = NoBoost;
    let clean_cands = |input: &str| -> Vec<Candidate> {
        query_candidates(input, &cfg, ctx.index, &clean_boost, Some(ctx.lookup), None)
    };
    let recent_query =
        |input: &str, recent: &BTreeMap<String, (u64, u32)>, dynamic: bool| -> Vec<Candidate> {
            let lex = RecentLexicon {
                store: &store,
                recent,
                scope: Cell::new(RECENT_SCOPE_MIXED),
            };
            let boost = LexiconBoost::new(&lex, now).with_dynamic_freq(dynamic);
            let overlay = LexiconPinyin::new(ctx.lookup, &lex);
            let overlay_dyn: &dyn PinyinLookup = &overlay;
            query_candidates(
                input,
                &cfg,
                ctx.index,
                &boost,
                Some(overlay_dyn),
                Some(UserLayer::new(&lex, now)),
            )
        };
    let mut recent: BTreeMap<String, (u64, u32)> = BTreeMap::new();
    for (text, cnt) in [("牙", 1u32), ("翻", 1), ("不", 1), ("这", 1)] {
        recent.insert(text.to_string(), (now, cnt));
    }

    // 2 位完整音节保留五笔简码固定优先（实测基线：连选牙多次后 ya 仍度第一，牙只在拼音段内提前）。
    out.add_check(kind);
    let clean_ya = clean_cands("ya");
    let recent_ya = recent_query("ya", &recent, true);
    if recent_ya.first().map(|c| c.text.as_ref()) != clean_ya.first().map(|c| c.text.as_ref()) {
        let expected = clean_ya
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_default();
        let got = recent_ya
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_default();
        rule_finding(
            out,
            kind,
            profile,
            "ya",
            &got,
            "wubi-jian2-fixed",
            clean_ya.first().map_or(0, |c| c.weight),
            &recent_ya,
            ctx.opts.pages,
            ctx.opts.page_size,
            "recent-overrides-wubi-shortcode-priority",
        );
        let _ = expected;
    }
    // 3–4 位完整音节近期命中可跨通道提前（sou 杰 / fan 翻）。
    {
        let input = "fan";
        let text = "翻";
        let expected_source = "pinyin-mixed";
        out.add_check(kind);
        let clean = clean_cands(input);
        let with_recent = recent_query(input, &recent, true);
        let clean_weight = clean
            .iter()
            .find(|c| c.text.as_ref() == text)
            .map_or(0, |c| c.weight);
        if with_recent.first().is_none_or(|c| c.text.as_ref() != text) {
            rule_finding(
                out,
                kind,
                profile,
                input,
                text,
                expected_source,
                clean_weight,
                &with_recent,
                ctx.opts.pages,
                ctx.opts.page_size,
                "recent-complete-syllable-not-first",
            );
        }
        if let Some(c) = with_recent.iter().find(|c| c.text.as_ref() == text) {
            if !c.source.is_pinyin() {
                rule_finding(
                    out,
                    kind,
                    profile,
                    input,
                    text,
                    expected_source,
                    clean_weight,
                    &with_recent,
                    ctx.opts.pages,
                    ctx.opts.page_size,
                    "recent-hit-source-not-pinyin",
                );
            }
        }
    }

    // 1 位一级简码必须仍五笔优先：b 近期选过「不」也不能顶掉「了」。
    out.add_check(kind);
    let clean_b = clean_cands("b");
    let recent_b = recent_query("b", &recent, true);
    if let Some(first) = clean_b.first() {
        if recent_b.first().is_none_or(|c| c.text != first.text) {
            let offending = recent_b
                .first()
                .map(|c| c.text.to_string())
                .unwrap_or_default();
            rule_finding(
                out,
                kind,
                profile,
                "b",
                &offending,
                "wubi-j1",
                first.weight,
                &recent_b,
                ctx.opts.pages,
                ctx.opts.page_size,
                "recent-overrides-len1-wubi-first",
            );
        }
    }
    if recent_b
        .iter()
        .position(|c| c.text.as_ref() == "不" && c.source.is_pinyin())
        .is_some_and(|p| p == 0)
    {
        rule_finding(
            out,
            kind,
            profile,
            "b",
            "不",
            "wubi-j1",
            0,
            &recent_b,
            ctx.opts.pages,
            ctx.opts.page_size,
            "recent-overrides-len1-wubi-first",
        );
    }

    // 非完整音节 zh：近期拼音候选「这」不得越过五笔。
    out.add_check(kind);
    let clean_zh = clean_cands("zh");
    let recent_zh = recent_query("zh", &recent, true);
    if let Some(first) = clean_zh.first() {
        if recent_zh.first().is_none_or(|c| c.text != first.text) {
            let offending = recent_zh
                .first()
                .map(|c| c.text.to_string())
                .unwrap_or_default();
            rule_finding(
                out,
                kind,
                profile,
                "zh",
                &offending,
                "wubi-first",
                first.weight,
                &recent_zh,
                ctx.opts.pages,
                ctx.opts.page_size,
                "recent-overrides-noncomplete-wubi-first",
            );
        }
    }
    if let (Some(fp), Some(lw)) = (
        recent_zh.iter().position(|c| c.source.is_pinyin()),
        recent_zh.iter().rposition(|c| c.source.is_wubi()),
    ) {
        if fp < lw {
            let text = recent_zh[fp].text.to_string();
            rule_finding(
                out,
                kind,
                profile,
                "zh",
                &text,
                "wubi-before-pinyin",
                recent_zh[fp].weight,
                &recent_zh,
                ctx.opts.pages,
                ctx.opts.page_size,
                "recent-noncomplete-pinyin-before-wubi",
            );
        }
    }

    // 关闭 input.dynamic_freq：结果必须与 clean 完全一致。
    for input in ["ya", "fan"] {
        out.add_check(kind);
        let clean = clean_cands(input);
        let off = recent_query(input, &recent, false);
        if cand_texts(&clean) != cand_texts(&off) {
            let offending = off
                .iter()
                .zip(clean.iter())
                .find(|(a, b)| a.text != b.text || a.source != b.source)
                .map(|(a, _)| a.text.to_string())
                .unwrap_or_else(|| input.to_string());
            rule_finding(
                out,
                kind,
                profile,
                input,
                &offending,
                "same-as-clean",
                0,
                &off,
                ctx.opts.pages,
                ctx.opts.page_size,
                "dynamic-freq-off-differs-from-clean",
            );
        }
    }

    // 永久有效：30 天前选过的直接候选仍高于未使用候选（次数/时间都不因日期失效）。
    let mut permanent: BTreeMap<String, (u64, u32)> = BTreeMap::new();
    permanent.insert("翻".to_string(), (now.saturating_sub(30 * 86_400), 1));
    out.add_check(kind);
    let permanent_fan = recent_query("fan", &permanent, true);
    if permanent_fan.first().map(|c| c.text.as_ref()) != Some("翻") {
        let offending = permanent_fan
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_default();
        rule_finding(
            out,
            kind,
            profile,
            "fan",
            &offending,
            "permanent-recent-first",
            0,
            &permanent_fan,
            ctx.opts.pages,
            ctx.opts.page_size,
            "permanent-recent-not-first",
        );
    }

    // 模式隔离：混输近期表里的「粟」不得影响纯五笔 sou（与空纯五笔近期表输出一致）。
    let mut pure_cfg = cfg.clone();
    pure_cfg.input.mixed_pinyin = false;
    let pure_query = |recent: &BTreeMap<String, (u64, u32)>| -> Vec<Candidate> {
        let lex = RecentLexicon {
            store: &store,
            recent,
            scope: Cell::new(RECENT_SCOPE_MIXED),
        };
        let boost = LexiconBoost::new(&lex, now).with_dynamic_freq(true);
        query_candidates(
            "sou",
            &pure_cfg,
            ctx.index,
            &boost,
            None,
            Some(UserLayer::new(&lex, now)),
        )
    };
    let mut mixed_recent: BTreeMap<String, (u64, u32)> = BTreeMap::new();
    mixed_recent.insert("粟".to_string(), (now, 4));
    let empty_recent: BTreeMap<String, (u64, u32)> = BTreeMap::new();
    let leaked = pure_query(&mixed_recent);
    let expected_pure = pure_query(&empty_recent);
    out.add_check(kind);
    if cand_texts(&leaked) != cand_texts(&expected_pure) {
        let offending = leaked
            .iter()
            .zip(expected_pure.iter())
            .find(|(a, b)| a.text != b.text || a.source != b.source)
            .map(|(a, _)| a.text.to_string())
            .unwrap_or_else(|| "sou".to_string());
        rule_finding(
            out,
            kind,
            profile,
            "sou",
            &offending,
            "pure-wubi-recent-isolation",
            0,
            &leaked,
            ctx.opts.pages,
            ctx.opts.page_size,
            "mixed-recent-leaked-into-pure-wubi",
        );
    }
}

// ---------------------------------------------------------------------------
// 基线 JSON（极简解析，不引入第三方依赖）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(BTreeMap<String, JVal>),
}

impl JVal {
    fn as_obj(&self) -> Option<&BTreeMap<String, JVal>> {
        match self {
            JVal::Obj(o) => Some(o),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[JVal]> {
        match self {
            JVal::Arr(a) => Some(a),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            JVal::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            JVal::Num(n) => Some(*n),
            _ => None,
        }
    }
}

struct JParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }
    fn parse(mut self) -> Result<JVal, String> {
        self.skip_ws();
        let v = self.value()?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("JSON 尾部有多余字符 @ {}", self.pos));
        }
        Ok(v)
    }
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }
    fn expect(&mut self, lit: &str) -> Result<(), String> {
        let end = self.pos + lit.len();
        if self.bytes.get(self.pos..end) == Some(lit.as_bytes()) {
            self.pos = end;
            Ok(())
        } else {
            Err(format!("JSON 语法错误：位置 {} 期望 {lit}", self.pos))
        }
    }
    fn value(&mut self) -> Result<JVal, String> {
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err("JSON 意外结束".to_string());
        };
        match b {
            b'{' => {
                self.pos += 1;
                let mut map = BTreeMap::new();
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                    return Ok(JVal::Obj(map));
                }
                loop {
                    self.skip_ws();
                    let key = self.string()?;
                    self.skip_ws();
                    self.expect(":")?;
                    let val = self.value()?;
                    map.insert(key, val);
                    self.skip_ws();
                    match self.bytes.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err(format!("JSON 对象语法错误 @ {}", self.pos)),
                    }
                }
                Ok(JVal::Obj(map))
            }
            b'[' => {
                self.pos += 1;
                let mut arr = Vec::new();
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                    return Ok(JVal::Arr(arr));
                }
                loop {
                    arr.push(self.value()?);
                    self.skip_ws();
                    match self.bytes.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err(format!("JSON 数组语法错误 @ {}", self.pos)),
                    }
                }
                Ok(JVal::Arr(arr))
            }
            b'"' => Ok(JVal::Str(self.string()?)),
            b't' => {
                self.expect("true")?;
                Ok(JVal::Bool(true))
            }
            b'f' => {
                self.expect("false")?;
                Ok(JVal::Bool(false))
            }
            b'n' => {
                self.expect("null")?;
                Ok(JVal::Null)
            }
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                while let Some(&c) = self.bytes.get(self.pos) {
                    if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let s = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "JSON 数字非法 UTF-8".to_string())?;
                let n = s
                    .parse::<f64>()
                    .map_err(|_| format!("JSON 数字非法: {s}"))?;
                Ok(JVal::Num(n))
            }
            _ => Err(format!("JSON 非法值 @ {}", self.pos)),
        }
    }
    fn string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("JSON 期望字符串 @ {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err("JSON 字符串未结束".to_string());
            };
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(&e) = self.bytes.get(self.pos) else {
                        return Err("JSON 转义未结束".to_string());
                    };
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| "JSON \\u 转义不完整".to_string())?;
                            let hs = std::str::from_utf8(hex)
                                .map_err(|_| "JSON \\u 转义非法 UTF-8".to_string())?;
                            let v = u32::from_str_radix(hs, 16)
                                .map_err(|_| format!("JSON \\u 转义非法: {hs}"))?;
                            self.pos += 4;
                            out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                        }
                        other => return Err(format!("JSON 未知转义: \\{}", other as char)),
                    }
                }
                _ if b < 0x80 => out.push(b as char),
                _ => {
                    let start = self.pos - 1;
                    let s = std::str::from_utf8(&self.bytes[start..])
                        .map_err(|_| "JSON 字符串非法 UTF-8".to_string())?;
                    let ch = s
                        .chars()
                        .next()
                        .ok_or_else(|| "JSON 字符串非法".to_string())?;
                    self.pos = start + ch.len_utf8();
                    out.push(ch);
                }
            }
        }
    }
}

fn parse_json(s: &str) -> Result<JVal, String> {
    JParser::new(s).parse()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BaselineEntry {
    kind: String,
    profile: String,
    input: String,
    text: String,
    reason: String,
}

impl BaselineEntry {
    fn key(&self) -> (&str, &str, &str, &str) {
        (&self.kind, &self.profile, &self.input, &self.text)
    }
}

fn parse_baseline(text: &str, path: &str) -> Result<Vec<BaselineEntry>, String> {
    let v = parse_json(text).map_err(|e| format!("基线 {path} 解析失败: {e}"))?;
    let obj = v
        .as_obj()
        .ok_or_else(|| format!("基线 {path} 顶层须为对象"))?;
    let schema = obj
        .get("schema")
        .and_then(JVal::as_f64)
        .ok_or_else(|| format!("基线 {path} 缺少 schema"))?;
    if schema != 1.0 {
        return Err(format!("基线 {path} schema 不支持: {schema}"));
    }
    let allowed = obj
        .get("allowed")
        .and_then(JVal::as_arr)
        .ok_or_else(|| format!("基线 {path} 缺少 allowed 数组"))?;
    let req = |item: &BTreeMap<String, JVal>, field: &str| -> Result<String, String> {
        item.get(field)
            .and_then(JVal::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("基线 {path} allowed 条目缺少字符串字段 {field}"))
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in allowed {
        let item_obj = item
            .as_obj()
            .ok_or_else(|| format!("基线 {path} allowed 条目须为对象"))?;
        let e = BaselineEntry {
            kind: req(item_obj, "kind")?,
            profile: req(item_obj, "profile")?,
            input: req(item_obj, "input")?,
            text: req(item_obj, "text")?,
            reason: req(item_obj, "reason")?,
        };
        if e.reason.trim().is_empty() {
            return Err(format!("基线 {path} 条目 reason 不能为空: {e:?}"));
        }
        let key = (
            e.kind.clone(),
            e.profile.clone(),
            e.input.clone(),
            e.text.clone(),
        );
        if !seen.insert(key) {
            return Err(format!("基线 {path} 存在重复条目: {e:?}"));
        }
        out.push(e);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// 确定性 JSON 输出
// ---------------------------------------------------------------------------

fn jw_string(s: &str) -> String {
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

fn jw_opt_str(s: Option<&str>) -> String {
    match s {
        Some(v) => jw_string(v),
        None => "null".to_string(),
    }
}

fn jw_opt_usize(n: Option<usize>) -> String {
    match n {
        Some(v) => v.to_string(),
        None => "null".to_string(),
    }
}

struct BaselineComparison {
    path: String,
    allowed: usize,
    matched: usize,
    new_keys: Vec<(String, String, String, String, String)>,
    stale: Vec<BaselineEntry>,
}

fn compare_baseline(
    findings: &[Finding],
    baseline: Option<&(String, Vec<BaselineEntry>)>,
) -> (Vec<Finding>, Option<BaselineComparison>) {
    match baseline {
        None => (findings.to_vec(), None),
        Some((path, allowed)) => {
            let allowed_keys: BTreeSet<(&str, &str, &str, &str)> =
                allowed.iter().map(BaselineEntry::key).collect();
            let finding_keys: BTreeSet<(&str, &str, &str, &str)> =
                findings.iter().map(Finding::key).collect();
            let mut new_findings = Vec::new();
            let mut new_keys = Vec::new();
            for f in findings {
                if !allowed_keys.contains(&f.key()) {
                    new_findings.push(f.clone());
                    new_keys.push((
                        f.kind.clone(),
                        f.profile.clone(),
                        f.input.clone(),
                        f.text.clone(),
                        f.reason.clone(),
                    ));
                }
            }
            let mut stale: Vec<BaselineEntry> = allowed
                .iter()
                .filter(|e| !finding_keys.contains(&e.key()))
                .cloned()
                .collect();
            stale.sort_by(|a, b| a.key().cmp(&b.key()));
            let matched = allowed.len().saturating_sub(stale.len());
            (
                new_findings,
                Some(BaselineComparison {
                    path: path.clone(),
                    allowed: allowed.len(),
                    matched,
                    new_keys,
                    stale,
                }),
            )
        }
    }
}

fn finding_json(f: &Finding, indent: &str) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{indent}{{");
    let _ = writeln!(s, "{indent}  \"kind\": {},", jw_string(&f.kind));
    let _ = writeln!(s, "{indent}  \"profile\": {},", jw_string(&f.profile));
    let _ = writeln!(s, "{indent}  \"input\": {},", jw_string(&f.input));
    let _ = writeln!(s, "{indent}  \"text\": {},", jw_string(&f.text));
    let _ = writeln!(
        s,
        "{indent}  \"expected_source\": {},",
        jw_string(&f.expected_source)
    );
    let _ = writeln!(
        s,
        "{indent}  \"source\": {},",
        jw_opt_str(f.source.as_deref())
    );
    let _ = writeln!(s, "{indent}  \"weight\": {},", f.weight);
    let _ = writeln!(s, "{indent}  \"dict_rank\": {},", f.dict_rank);
    let _ = writeln!(s, "{indent}  \"position\": {},", jw_opt_usize(f.position));
    let _ = writeln!(s, "{indent}  \"page\": {},", jw_opt_usize(f.page));
    let _ = writeln!(s, "{indent}  \"slot\": {},", jw_opt_usize(f.slot));
    let _ = writeln!(s, "{indent}  \"expected_pages\": {},", f.expected_pages);
    let _ = writeln!(s, "{indent}  \"reason\": {}", jw_string(&f.reason));
    let _ = write!(s, "{indent}}}");
    s
}

fn render_json(
    opts: &AuditOptions,
    out: &ScanOutput,
    new_findings: &[Finding],
    cmp: Option<&BaselineComparison>,
    passed: bool,
) -> String {
    let mut s = String::new();
    let mode = if opts.full { "full" } else { "quick" };
    let profiles: Vec<&str> = opts.profiles.iter().map(|p| p.name()).collect();
    let kinds: Vec<&str> = opts.kinds.iter().map(|k| k.name()).collect();
    let _ = writeln!(s, "{{");
    let _ = writeln!(s, "  \"schema\": 1,");
    let _ = writeln!(s, "  \"tool\": \"audit-visibility\",");
    let _ = writeln!(s, "  \"mode\": {},", jw_string(mode));
    let _ = writeln!(s, "  \"thresholds\": {{");
    let _ = writeln!(s, "    \"pages\": {},", opts.pages);
    let _ = writeln!(s, "    \"page_size\": {},", opts.page_size);
    let _ = writeln!(s, "    \"visible_limit\": {},", opts.pages * opts.page_size);
    let _ = writeln!(s, "    \"top\": {},", opts.top);
    let _ = writeln!(s, "    \"word_top\": {},", opts.word_top);
    let _ = writeln!(s, "    \"wubi_top\": {},", opts.wubi_top);
    let _ = writeln!(s, "    \"word_keys\": {},", opts.word_keys);
    let _ = writeln!(s, "    \"wubi_codes\": {}", opts.wubi_codes);
    let _ = writeln!(s, "  }},");
    let _ = writeln!(
        s,
        "  \"kinds\": [{}],",
        kinds
            .iter()
            .map(|k| jw_string(k))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let _ = writeln!(
        s,
        "  \"profiles\": [{}],",
        profiles
            .iter()
            .map(|k| jw_string(k))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let baseline_allowed = cmp.map(|c| c.allowed);
    let baseline_matched = cmp.map(|c| c.matched);
    let _ = writeln!(s, "  \"summary\": {{");
    let _ = writeln!(
        s,
        "    \"status\": {},",
        jw_string(if passed { "pass" } else { "fail" })
    );
    let _ = writeln!(s, "    \"findings_total\": {},", out.findings.len());
    let _ = writeln!(s, "    \"new_findings\": {},", new_findings.len());
    let _ = writeln!(
        s,
        "    \"baseline_allowed\": {},",
        baseline_allowed.map_or("null".to_string(), |v| v.to_string())
    );
    let _ = writeln!(
        s,
        "    \"baseline_matched\": {},",
        baseline_matched.map_or("null".to_string(), |v| v.to_string())
    );
    let _ = writeln!(s, "    \"errors\": {},", out.errors.len());
    let _ = writeln!(s, "    \"checks\": {{");
    let checks: Vec<String> = out
        .checks
        .iter()
        .map(|(k, v)| format!("      {}: {}", jw_string(k), v))
        .collect();
    let _ = writeln!(s, "{}", checks.join(",\n"));
    let _ = writeln!(s, "    }}");
    let _ = writeln!(s, "  }},");
    let _ = writeln!(s, "  \"coverage\": {{");
    let cov_groups: Vec<String> = out
        .coverage
        .iter()
        .map(|(g, m)| {
            let inner: Vec<String> = m
                .iter()
                .map(|(k, v)| format!("{}: {}", jw_string(k), v))
                .collect();
            format!("    {}: {{ {} }}", jw_string(g), inner.join(", "))
        })
        .collect();
    let _ = writeln!(s, "{}", cov_groups.join(",\n"));
    let _ = writeln!(s, "  }},");
    let _ = writeln!(s, "  \"errors\": [");
    let errs: Vec<String> = out
        .errors
        .iter()
        .map(|e| format!("    {}", jw_string(e)))
        .collect();
    let _ = writeln!(s, "{}", errs.join(",\n"));
    let _ = writeln!(s, "  ],");
    let _ = writeln!(
        s,
        "  \"baseline\": {}",
        if cmp.is_some() { "{" } else { "null" }
    );
    if let Some(c) = cmp {
        let _ = writeln!(s, "    \"path\": {},", jw_string(&c.path));
        let _ = writeln!(s, "    \"allowed\": {},", c.allowed);
        let _ = writeln!(s, "    \"matched\": {},", c.matched);
        let stale: Vec<String> = c
            .stale
            .iter()
            .map(|e| {
                format!(
                    "      {{{}}}",
                    [
                        format!("\"kind\": {}", jw_string(&e.kind)),
                        format!("\"profile\": {}", jw_string(&e.profile)),
                        format!("\"input\": {}", jw_string(&e.input)),
                        format!("\"text\": {}", jw_string(&e.text)),
                        format!("\"reason\": {}", jw_string(&e.reason)),
                    ]
                    .join(", ")
                )
            })
            .collect();
        let _ = writeln!(s, "    \"stale\": [{}],", stale.join(", "));
        let new_items: Vec<String> = c
            .new_keys
            .iter()
            .map(|(kind, profile, input, text, _reason)| {
                format!(
                    "      {{\"kind\": {}, \"profile\": {}, \"input\": {}, \"text\": {}}}",
                    jw_string(kind),
                    jw_string(profile),
                    jw_string(input),
                    jw_string(text)
                )
            })
            .collect();
        let _ = writeln!(s, "    \"new\": [{}]", new_items.join(", "));
        let _ = writeln!(s, "  }},");
    } else {
        let _ = writeln!(s, "  ,");
    }
    let _ = writeln!(s, "  \"findings\": [");
    let items: Vec<String> = out
        .findings
        .iter()
        .map(|f| finding_json(f, "    "))
        .collect();
    let _ = writeln!(s, "{}", items.join(",\n"));
    let _ = writeln!(s, "  ],");
    let _ = writeln!(s, "  \"new_findings\": [");
    let new_items: Vec<String> = new_findings
        .iter()
        .map(|f| finding_json(f, "    "))
        .collect();
    let _ = writeln!(s, "{}", new_items.join(",\n"));
    let _ = writeln!(s, "  ]");
    let _ = writeln!(s, "}}");
    s
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

pub struct AuditRun {
    pub json: String,
    pub summary: String,
    pub passed: bool,
}

pub fn run(opts: &AuditOptions) -> Result<AuditRun, String> {
    if !opts.dict.is_file() {
        return Err(format!("找不到拼音词典: {}", opts.dict.display()));
    }
    let dict = pp_dict::PppyDict::open(&opts.dict)
        .map_err(|e| format!("打开拼音词典 {} 失败: {e}", opts.dict.display()))?;
    let lookup: &dyn PinyinLookup = &dict;
    let index = WubiIndex::embedded();
    let cfg = Config::default();
    let ctx = ScanCtx {
        dict: &dict,
        lookup,
        index,
        cfg,
        data_dir: &opts.data_dir,
        opts,
    };
    let mut out = ScanOutput::default();
    if opts.profiles.contains(&Profile::Clean) {
        scan_clean(&ctx, &mut out, &opts.kinds);
    }
    if opts.profiles.contains(&Profile::SyntheticUser) {
        scan_synthetic_user(&ctx, &mut out);
    }
    if opts.profiles.contains(&Profile::Recent) {
        scan_recent(&ctx, &mut out);
    }
    if opts.profiles.contains(&Profile::Config) {
        scan_config_matrix(&ctx, &mut out);
    }
    // 稳定排序：kind → profile → input → text → reason。
    out.findings.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.profile.cmp(&b.profile))
            .then_with(|| a.input.cmp(&b.input))
            .then_with(|| a.text.cmp(&b.text))
            .then_with(|| a.reason.cmp(&b.reason))
    });
    out.errors.sort();
    out.errors.dedup();

    let baseline_loaded: Option<(String, Vec<BaselineEntry>)> = match &opts.baseline {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("读取基线 {} 失败: {e}", path.display()))?;
            let path_str = path.display().to_string();
            let entries = parse_baseline(&text, &path_str)?;
            Some((path_str, entries))
        }
        None => None,
    };
    let (new_findings, cmp) = compare_baseline(&out.findings, baseline_loaded.as_ref());
    let passed = out.errors.is_empty()
        && new_findings.is_empty()
        && cmp.as_ref().is_none_or(|c| c.stale.is_empty());
    let json = render_json(opts, &out, &new_findings, cmp.as_ref(), passed);

    let mut summary = String::new();
    let mode = if opts.full { "full" } else { "quick" };
    let _ = writeln!(
        summary,
        "audit-visibility: mode={mode} pages={} page_size={} top={} word_top={} wubi_top={} profiles={} kinds={}",
        opts.pages,
        opts.page_size,
        opts.top,
        opts.word_top,
        opts.wubi_top,
        opts.profiles
            .iter()
            .map(|p| p.name())
            .collect::<Vec<_>>()
            .join(","),
        opts.kinds
            .iter()
            .map(|k| k.name())
            .collect::<Vec<_>>()
            .join(",")
    );
    for (kind, n) in &out.checks {
        let fcount = out.findings.iter().filter(|f| &f.kind == kind).count();
        let _ = writeln!(summary, "  {kind}: checks={n} findings={fcount}");
    }
    let _ =
        writeln!(
        summary,
        "  findings={} new={} baseline_allowed={} baseline_matched={} baseline_stale={} errors={}",
        out.findings.len(),
        new_findings.len(),
        cmp.as_ref().map_or("-".to_string(), |c| c.allowed.to_string()),
        cmp.as_ref().map_or("-".to_string(), |c| c.matched.to_string()),
        cmp.as_ref().map_or("-".to_string(), |c| c.stale.len().to_string()),
        out.errors.len()
    );
    for f in out.findings.iter().take(20) {
        let pos = match (f.page, f.slot) {
            (Some(p), Some(s)) => format!("p{p}.{s}"),
            _ => "absent".to_string(),
        };
        let _ = writeln!(
            summary,
            "  [{}:{}] input={} expected={} src={} weight={} actual={} reason={}",
            f.kind, f.profile, f.input, f.text, f.expected_source, f.weight, pos, f.reason
        );
    }
    if out.findings.len() > 20 {
        let _ = writeln!(
            summary,
            "  ... 还有 {} 条见 JSON 报告",
            out.findings.len() - 20
        );
    }
    if let Some(c) = &cmp {
        for f in new_findings.iter().take(20) {
            let _ = writeln!(
                summary,
                "  [NEW {}:{}] input={} expected={} reason={}",
                f.kind, f.profile, f.input, f.text, f.reason
            );
        }
        for e in c.stale.iter().take(20) {
            let _ = writeln!(
                summary,
                "  [STALE {}:{}] input={} text={}",
                e.kind, e.profile, e.input, e.text
            );
        }
    }
    for e in &out.errors {
        let _ = writeln!(summary, "  [ERROR] {e}");
    }
    let _ = writeln!(summary, "  result={}", if passed { "PASS" } else { "FAIL" });
    Ok(AuditRun {
        json,
        summary,
        passed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_input_matrix() {
        assert_eq!(classify_input("b"), InputClass::Len1);
        assert_eq!(classify_input("ya"), InputClass::Complete2);
        assert_eq!(classify_input("ta"), InputClass::Complete2);
        assert_eq!(classify_input("gu"), InputClass::Complete2);
        assert_eq!(classify_input("shi"), InputClass::Complete3to4);
        assert_eq!(classify_input("qie"), InputClass::Complete3to4);
        assert_eq!(classify_input("zhuang"), InputClass::CompleteLong);
        assert_eq!(classify_input("chang"), InputClass::CompleteLong);
        assert_eq!(classify_input("wq"), InputClass::NonComplete);
        assert_eq!(classify_input("zh"), InputClass::NonComplete);
        assert_eq!(classify_input("eigt"), InputClass::NonComplete);
        assert_eq!(classify_input("nihao"), InputClass::Long);
        assert_eq!(classify_input("fu'gai"), InputClass::Apostrophe);
        assert_eq!(classify_input("xi'an"), InputClass::Apostrophe);
        assert_eq!(classify_input(""), InputClass::Invalid);
        assert_eq!(classify_input("A"), InputClass::Invalid);
        assert_eq!(classify_input("ab1"), InputClass::Invalid);
    }

    #[test]
    fn parse_args_defaults_and_modes() {
        let o = parse_args(&[]).unwrap();
        assert_eq!(o.pages, 3);
        assert_eq!(o.page_size, 8);
        assert_eq!(o.top, 8);
        assert_eq!(o.word_top, 2);
        assert_eq!(o.wubi_top, 5);
        assert!(!o.full);
        assert_eq!(o.kinds.len(), 8);
        assert_eq!(o.profiles.len(), 4);
        let args: Vec<String> = [
            "--kind",
            "pinyin-single,mixed",
            "--profile",
            "recent",
            "--pages",
            "2",
            "--page-size",
            "5",
            "--full",
            "--baseline",
            "b.json",
            "--json",
            "r.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let o = parse_args(&args).unwrap();
        assert_eq!(o.kinds, vec![Kind::PinyinSingle, Kind::Mixed]);
        assert_eq!(o.profiles, vec![Profile::Recent]);
        assert!(o.full);
        assert_eq!(o.pages, 2);
        assert_eq!(o.page_size, 5);
        assert_eq!(o.baseline.as_deref(), Some(Path::new("b.json")));
        assert_eq!(o.json.as_deref(), Some(Path::new("r.json")));
        let extra: Vec<String> = [
            "--kind",
            "pinyin-initial,pinyin-prefix,auto-commit",
            "--profile",
            "config",
            "--auto-codes",
            "7",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let o = parse_args(&extra).unwrap();
        assert_eq!(
            o.kinds,
            vec![Kind::PinyinInitial, Kind::PinyinPrefix, Kind::AutoCommit]
        );
        assert_eq!(o.profiles, vec![Profile::Config]);
        assert_eq!(o.auto_codes, 7);
        assert!(parse_args(&["--pages".into(), "0".into()]).is_err());
        assert!(parse_args(&["--kind".into(), "bogus".into()]).is_err());
        assert!(parse_args(&["--unknown".into()]).is_err());
        assert!(parse_args(&["--dict".into()]).is_err());
    }

    #[test]
    fn recent_bonus_formula_matches_runtime_semantics() {
        let rec = ((FIXTURE_NOW - RECENT_EPOCH_SECS) / RECENT_TIME_UNIT_SECS) as u32;
        assert_eq!(
            recent_bonus_value(FIXTURE_NOW, 1, FIXTURE_NOW),
            RECENT_COUNT_STRIDE + rec
        );
        assert_eq!(
            recent_bonus_value(FIXTURE_NOW, 64, FIXTURE_NOW),
            64 * RECENT_COUNT_STRIDE + rec
        );
        assert_eq!(recent_bonus_value(FIXTURE_NOW, 0, FIXTURE_NOW), 0);
        // 次数严格优先：多 1 次压过任何最近使用时间差异（与 now 无关，永久有效）。
        let now = FIXTURE_NOW;
        assert!(
            recent_bonus_value(RECENT_EPOCH_SECS, 2, now) > recent_bonus_value(u64::MAX, 1, now)
        );
        // 同次数：最近使用时间新者优先；固定记录不随 now 改变。
        assert!(
            recent_bonus_value(FIXTURE_NOW, 1, now) > recent_bonus_value(FIXTURE_NOW - 10, 1, now)
        );
        assert_eq!(
            recent_bonus_value(FIXTURE_NOW, 1, now),
            recent_bonus_value(FIXTURE_NOW, 1, now + 100_000_000)
        );
        assert_eq!(
            recent_bonus_value(FIXTURE_NOW, 65, now),
            recent_bonus_value(FIXTURE_NOW, 64, now)
        );
        assert_eq!(recent_bonus_value(u64::MAX, 64, now), RECENT_BONUS_BOUND);
    }

    #[test]
    fn check_visible_positions_and_findings() {
        let mut out = ScanOutput::default();
        let cands = vec![
            Candidate::new("甲", pp_core::Source::WubiJian1).with_weight(10),
            Candidate::new("乙", pp_core::Source::PinyinMixed).with_weight(20),
        ];
        assert!(check_visible(
            &mut out,
            "k",
            "clean",
            "in",
            "乙",
            "pinyin-mixed",
            20,
            1,
            &cands,
            1,
            2,
            "r"
        ));
        assert!(out.findings.is_empty());
        assert!(!check_visible(
            &mut out,
            "k",
            "clean",
            "in",
            "乙",
            "pinyin-mixed",
            20,
            1,
            &cands,
            1,
            1,
            "r"
        ));
        assert_eq!(out.findings.len(), 1);
        let f = &out.findings[0];
        assert_eq!(f.position, Some(1));
        assert_eq!(f.page, Some(2));
        assert_eq!(f.slot, Some(1));
        assert_eq!(f.source.as_deref(), Some("pinyin-mixed"));
        assert_eq!(f.dict_rank, 1);
        assert!(!check_visible(
            &mut out,
            "k",
            "clean",
            "in",
            "丙",
            "pinyin-mixed",
            0,
            2,
            &cands,
            3,
            8,
            "r"
        ));
        let f = out.findings.last().unwrap();
        assert_eq!(f.position, None);
        assert_eq!(f.page, None);
        assert_eq!(f.slot, None);
        assert_eq!(f.source, None);
    }

    #[test]
    fn baseline_match_new_stale() {
        let f = |input: &str, text: &str| Finding {
            kind: "pinyin-single".into(),
            profile: "clean".into(),
            input: input.into(),
            text: text.into(),
            expected_source: "pinyin-single".into(),
            source: None,
            weight: 1,
            dict_rank: 1,
            position: None,
            page: None,
            slot: None,
            expected_pages: 3,
            reason: "not-visible-in-first-N-pages".into(),
        };
        let findings = vec![f("ya", "牙"), f("sou", "搜")];
        let allowed = parse_baseline(
            r#"{"schema":1,"allowed":[
                {"kind":"pinyin-single","profile":"clean","input":"ya","text":"牙","reason":"data-limit"},
                {"kind":"pinyin-single","profile":"clean","input":"gu","text":"故","reason":"stale-entry"}
            ]}"#,
            "mem",
        )
        .unwrap();
        let (new_f, cmp) = compare_baseline(&findings, Some(&("mem".to_string(), allowed)));
        assert_eq!(new_f.len(), 1);
        assert_eq!(new_f[0].input, "sou");
        let c = cmp.unwrap();
        assert_eq!(c.allowed, 2);
        assert_eq!(c.matched, 1);
        assert_eq!(c.stale.len(), 1);
        assert_eq!(c.stale[0].input, "gu");
        let (new_f, cmp) = compare_baseline(&findings, None);
        assert_eq!(new_f.len(), 2);
        assert!(cmp.is_none());
    }

    #[test]
    fn baseline_json_rejects_malformed() {
        assert!(parse_baseline("not json", "x").is_err());
        assert!(parse_baseline(r#"{"schema":2,"allowed":[]}"#, "x").is_err());
        assert!(parse_baseline(r#"{"schema":1}"#, "x").is_err());
        assert!(parse_baseline(
            r#"{"schema":1,"allowed":[{"kind":"k","profile":"p","input":"i","text":"t","reason":""}]}"#,
            "x"
        )
        .is_err());
        let dup = r#"{"schema":1,"allowed":[
            {"kind":"k","profile":"p","input":"i","text":"t","reason":"a"},
            {"kind":"k","profile":"p","input":"i","text":"t","reason":"b"}
        ]}"#;
        assert!(parse_baseline(dup, "x").is_err());
    }

    #[test]
    fn json_string_escaping_is_deterministic() {
        assert_eq!(jw_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        let parsed = parse_json(r#"{"a":"中\u6587\"x","n":3,"b":true,"z":null}"#).unwrap();
        let obj = parsed.as_obj().unwrap();
        assert_eq!(obj["a"].as_str(), Some("中文\"x"));
        assert_eq!(obj["n"].as_f64(), Some(3.0));
    }

    #[test]
    fn json_report_is_stable_and_has_required_fields() {
        let opts = AuditOptions {
            kinds: vec![Kind::PinyinSingle],
            profiles: vec![Profile::Clean],
            ..Default::default()
        };
        let mut out = ScanOutput::default();
        out.add_check("pinyin-single");
        out.findings.push(Finding {
            kind: "pinyin-single".into(),
            profile: "clean".into(),
            input: "ya".into(),
            text: "牙".into(),
            expected_source: "pinyin-single".into(),
            source: Some("pinyin-mixed".into()),
            weight: 3233,
            dict_rank: 5,
            position: Some(5),
            page: Some(1),
            slot: Some(6),
            expected_pages: 3,
            reason: "not-visible-in-first-N-pages".into(),
        });
        let (new_f, cmp) = compare_baseline(&out.findings, None);
        let a = render_json(&opts, &out, &new_f, cmp.as_ref(), false);
        let b = render_json(&opts, &out, &new_f, cmp.as_ref(), false);
        assert_eq!(a, b);
        for needle in [
            "\"mode\": \"quick\"",
            "\"kind\": \"pinyin-single\"",
            "\"expected_source\": \"pinyin-single\"",
            "\"dict_rank\": 5",
            "\"page\": 1",
            "\"slot\": 6",
            "\"reason\": \"not-visible-in-first-N-pages\"",
            "\"status\": \"fail\"",
        ] {
            assert!(a.contains(needle), "报告缺少 {needle}: {a}");
        }
        assert!(!a.contains("timestamp"));
    }

    #[test]
    fn run_quick_subset_with_repo_data_and_built_pppy() {
        // 端到端：用仓库公开数据现场构建 pppy（不依赖本机安装词典），跑 pinyin-single+mixed+合成 profiles。
        let data_dir = default_data_dir();
        let (syll, chars, words) =
            crate::load_pinyin_tables(&data_dir.join("pinyin")).expect("仓库拼音数据应可加载");
        let built = crate::build_pinyin_pppy(&chars, &words).expect("构建 pppy 应成功");
        assert!(!syll.is_empty());
        let guard = TempDirGuard::new("e2e").unwrap();
        let dict = guard.path().join("base_pinyin.pppy");
        std::fs::write(&dict, &built.bytes).unwrap();
        let opts = AuditOptions {
            dict,
            data_dir,
            kinds: vec![Kind::PinyinSingle, Kind::Mixed],
            ..Default::default()
        };
        let run = run(&opts).expect("审计主流程应可运行");
        assert!(run.passed, "审计应通过: {}", run.summary);
        assert!(
            run.summary.contains("pinyin-single: checks=410"),
            "{}",
            run.summary
        );
        assert!(run.summary.contains("mixed: checks=430"), "{}", run.summary);
        assert!(
            run.json.contains("\"findings_total\": 0"),
            "{}",
            run.summary
        );
        assert!(
            run.json.contains("\"profile-synthetic-user\": 7"),
            "{}",
            run.summary
        );
        assert!(
            run.json.contains("\"profile-recent\": 8"),
            "{}",
            run.summary
        );
    }
}
