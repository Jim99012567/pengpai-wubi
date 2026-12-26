//! 引擎基准工具（T1.3 初测 → T1.12 扩展）。
//!
//! 子命令：
//! - `bench wubi [--passes <n>]`
//!   内嵌五笔 86 字表 `WubiIndex::query`：全部 1/2/3 位 a–y 码 + 抽样 4 位全码 + 随机 4 位 +
//!   真实全码改 1/2 个 z 模板；另单列极端 Z（z/zz/zzz/zzzz，不进总体 P99）。
//! - `bench dict [--ppwb <file>] [--passes <n>]`
//!   `ppwb` 词库访问：精确码 + 全码文本读取、1–3 位前缀区间、TopK 行、TopK+区间补齐 top100、
//!   4 位码 starts 区间取 top100。
//! - `bench pinyin [--pppy <file>] [--passes <n>]`
//!   `PppyDict` 精确/前缀查询（全拼/简拼/单字）与 `query_pinyin_channel`（DP 切分 + tier 合并）。
//! - `bench mixed [--pppy <file>] [--passes <n>]`
//!   `query_mixed`：五笔短码（1–4 位）+ 拼音全拼/简拼/单字前缀输入的混输合并。
//! - `bench engine [--pppy <file>] [--user-dir <dir>] [--passes <n>]`
//!   `Engine::process_key` 每键延迟：纯五笔 / 混输（无用户层）/ 混输 + 820 条用户词；另测
//!   用户层直接调用（bonus / wubi_hits / pinyin_hits）与含学习写盘的提交流（单独行，不计入纯引擎 P99）。
//! - `bench write [--user-dir <dir>] [--iters <n>]`
//!   `UserStore` 写入/落盘路径：open、maybe_flush 空转、refresh 无变化/有追加、upsert、learn、flush。
//! - `bench all [--pppy <file>] [--user-dir <dir>] [--passes <n>]`
//!   运行全部套件；纯引擎（查询类）总体 P99 > 1000 µs 时退出码 1。
//!
//! 所有套件同时输出 P50/P99/max 延迟与每次操作分配次数/字节（全局计数分配器，见 [`alloc`]）。
//! `--user-dir` 指向已落盘的用户词库目录（`user.ppjb`/`user.ppwb`，例如由 `ppwb-convert import`
//! 导入后得到）；缺省时用内嵌拼音词表合成 820 条多字词（不依赖外部文件）。
//!
//! 退出码：0 = 达标/成功；1 = 未达标或运行失败；2 = 用法错误。

mod alloc;
mod report;

use std::collections::HashSet;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use pp_core::{
    query_mixed, query_pinyin_channel, vk, Config, Engine, InitialMode, KeyEvent, NoBoost,
    PinyinChars, PinyinLookup, PinyinWords, QueryOptions, Wubi86Tables, WubiIndex,
};
use pp_dict::{
    auto_encode_wubi, derive_pinyin_key, PppyBuilder, PppyDict, PpwbBuilder, PpwbDict, UserStore,
    ENTRY_FLAG_CHAR, ENTRY_FLAG_JIAN, ENTRY_FLAG_WORD, KIND_FULL, KIND_INITIAL, KIND_SINGLE,
    USER_FLAG_IMPORTED, USER_FLAG_MANUAL,
};
use report::{measure, measure_each, print_table, Measured, OpStats, Rng};

#[global_allocator]
static GLOBAL: alloc::CountingAlloc = alloc::CountingAlloc;

const NOW: u64 = 1_800_000_000;
const USER_DEFAULT_COUNT: usize = 820;

fn usage() -> &'static str {
    "用法:
  bench wubi   [--passes <n>]
  bench dict   [--ppwb <file>] [--passes <n>]
  bench pinyin [--pppy <file>] [--passes <n>]
  bench mixed  [--pppy <file>] [--passes <n>]
  bench engine [--pppy <file>] [--user-dir <dir>] [--passes <n>]
  bench write  [--user-dir <dir>] [--iters <n>]
  bench all    [--pppy <file>] [--user-dir <dir>] [--passes <n>]
"
}

#[derive(Default)]
struct Args {
    passes: Option<usize>,
    pppy: Option<PathBuf>,
    ppwb: Option<PathBuf>,
    user_dir: Option<PathBuf>,
    iters: Option<usize>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let value = |i: usize| -> Result<&str, String> {
            args.get(i + 1)
                .map(String::as_str)
                .ok_or_else(|| format!("{flag} 缺少参数"))
        };
        match flag {
            "--passes" => {
                let v = value(i)?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("--passes 不是非负整数: {v}"))?;
                if n == 0 {
                    return Err("--passes 必须 >= 1".to_string());
                }
                out.passes = Some(n);
                i += 2;
            }
            "--iters" => {
                let v = value(i)?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("--iters 不是非负整数: {v}"))?;
                if n == 0 {
                    return Err("--iters 必须 >= 1".to_string());
                }
                out.iters = Some(n);
                i += 2;
            }
            "--pppy" => {
                out.pppy = Some(PathBuf::from(value(i)?));
                i += 2;
            }
            "--ppwb" => {
                out.ppwb = Some(PathBuf::from(value(i)?));
                i += 2;
            }
            "--user-dir" => {
                out.user_dir = Some(PathBuf::from(value(i)?));
                i += 2;
            }
            other => return Err(format!("未知参数: {other}")),
        }
    }
    Ok(out)
}

/// 套件结果：`pure` 为纯引擎查询样本（合并计算综合 P99），写入路径不计入。
struct Outcome {
    pure: Measured,
    failed: bool,
}

impl Outcome {
    fn from_pure(pure: Measured) -> Self {
        let p99 = pure.stats().p99_us;
        Self {
            pure,
            failed: p99 > 1000.0,
        }
    }
}

fn finish_single(outcome: &Outcome) -> bool {
    if outcome.pure.ns.is_empty() {
        return !outcome.failed;
    }
    let s = outcome.pure.stats();
    if s.p99_us <= 1000.0 {
        println!(
            "\n[ok] 总体 P99 = {:.2} us <= 1000 us（1 ms，n={}）",
            s.p99_us, s.n
        );
    } else {
        println!(
            "\n[fail] 总体 P99 = {:.2} us > 1000 us（1 ms，n={}）",
            s.p99_us, s.n
        );
    }
    !outcome.failed
}

// ---------------------------------------------------------------------------
// 公共：临时目录 / 配置 / pinyin 词典 / 用户词库准备
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self, String> {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "pp_bench_{}_{}_{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).map_err(|e| format!("创建临时目录 {} 失败: {e}", p.display()))?;
        Ok(Self(p))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bench_cfg(mixed: bool, auto_commit_unique4: bool) -> Config {
    let mut c = Config::default();
    c.input.initial_mode = InitialMode::Chinese;
    c.input.mixed_pinyin = mixed;
    c.input.auto_commit_unique4 = auto_commit_unique4;
    c.input.auto_phrase = false;
    c
}

fn load_pinyin_words() -> Result<PinyinWords, String> {
    let text = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/pinyin/pinyin_words.tsv"
    ));
    PinyinWords::parse(text)
        .map_err(|e| format!("解析内嵌 pinyin_words.tsv 失败: {}", e.join("; ")))
}

/// 构建真实 `PppyDict`（内嵌 `data/pinyin` 三表同 `dict-builder build-pppy` 逻辑）或打开 `--pppy`。
fn build_pinyin_dict(pppy: Option<&Path>) -> Result<(PppyDict, PinyinWords), String> {
    let words = load_pinyin_words()?;
    let dict = if let Some(p) = pppy {
        PppyDict::open(p).map_err(|e| format!("打开 {} 失败: {e}", p.display()))?
    } else {
        let chars = PinyinChars::embedded();
        let mut b = PppyBuilder::new();
        for row in &words.rows {
            b.add(
                KIND_FULL,
                &row.full_key(),
                &row.word,
                row.weight,
                ENTRY_FLAG_WORD,
            )
            .map_err(|e| e.to_string())?;
            b.add(
                KIND_INITIAL,
                &row.initial_key(),
                &row.word,
                row.weight,
                ENTRY_FLAG_WORD,
            )
            .map_err(|e| e.to_string())?;
        }
        let mut buf = [0u8; 4];
        for row in &chars.rows {
            let text: &str = row.ch.encode_utf8(&mut buf);
            b.add(KIND_SINGLE, &row.pinyin, text, row.weight, ENTRY_FLAG_CHAR)
                .map_err(|e| e.to_string())?;
        }
        let built = b.build().map_err(|e| e.to_string())?;
        PppyDict::from_vec(built.bytes).map_err(|e| e.to_string())?
    };
    Ok((dict, words))
}

/// 由内嵌拼音词表合成 N 条多字词（文本、五笔码、拼音键），用于无 `--user-dir` 时的用户层基准。
fn synthetic_entries(count: usize) -> Result<Vec<(String, String, String)>, String> {
    let words = load_pinyin_words()?;
    let mut out = Vec::with_capacity(count);
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for row in &words.rows {
        if out.len() >= count {
            break;
        }
        let word = row.word.as_ref();
        if word.chars().count() < 2 {
            continue;
        }
        let Some(code) = auto_encode_wubi(word) else {
            continue;
        };
        let py = derive_pinyin_key(word);
        if py.is_empty() {
            continue;
        }
        if !seen.insert((word.to_string(), code.clone())) {
            continue;
        }
        out.push((word.to_string(), code, py));
    }
    if out.len() < count {
        return Err(format!("合成用户词条不足: {} < {count}", out.len()));
    }
    Ok(out)
}

fn copy_user_files(src: &Path, dst: &Path) -> Result<usize, String> {
    let mut copied = 0usize;
    for name in [pp_dict::JOURNAL_FILE, pp_dict::SNAPSHOT_FILE] {
        let from = src.join(name);
        if from.is_file() {
            fs::copy(&from, dst.join(name))
                .map_err(|e| format!("拷贝 {} 失败: {e}", from.display()))?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// 准备已落盘的用户词库目录：`user_dir` 提供则拷贝其 `user.ppjb`/`user.ppwb`，否则合成并 flush。
fn prepare_flushed_user_dir(
    user_dir: Option<&Path>,
    tag: &str,
    count: usize,
    now: u64,
) -> Result<TempDir, String> {
    let temp = TempDir::new(tag)?;
    if let Some(src) = user_dir {
        let copied = copy_user_files(src, temp.path())?;
        if copied == 0 {
            return Err(format!(
                "用户目录 {} 缺少 user.ppjb/user.ppwb",
                src.display()
            ));
        }
        let store = UserStore::open(temp.path(), now).map_err(|e| e.to_string())?;
        println!(
            "[setup] user-dir {} -> {} 条 active 词条",
            src.display(),
            store.len()
        );
        return Ok(temp);
    }
    let mut store = UserStore::open(temp.path(), now).map_err(|e| e.to_string())?;
    let entries = synthetic_entries(count)?;
    for (i, (text, code, py)) in entries.iter().enumerate() {
        let weight = 1 + (i as u32 % 5);
        store
            .upsert_word(
                text,
                Some(code),
                Some(py),
                weight,
                USER_FLAG_MANUAL | USER_FLAG_IMPORTED,
                now,
            )
            .map_err(|e| format!("合成 upsert {text} 失败: {e}"))?;
    }
    store.flush(now + 1).map_err(|e| e.to_string())?;
    println!("[setup] 合成用户词库 {} 条（flush 完成）", store.len());
    Ok(temp)
}

fn prepare_user_store(
    user_dir: Option<&Path>,
    tag: &str,
    count: usize,
    now: u64,
) -> Result<(TempDir, UserStore), String> {
    let temp = prepare_flushed_user_dir(user_dir, tag, count, now)?;
    let store = UserStore::open(temp.path(), now).map_err(|e| e.to_string())?;
    Ok((temp, store))
}

// ---------------------------------------------------------------------------
// bench wubi
// ---------------------------------------------------------------------------

fn build_wubi_groups() -> Vec<(&'static str, Vec<String>)> {
    let tables = Wubi86Tables::embedded();
    let mut g: Vec<(&'static str, Vec<String>)> = vec![
        ("len1", Vec::new()),
        ("len2", Vec::new()),
        ("len3", Vec::new()),
        ("len4-exact", Vec::new()),
        ("len4-random", Vec::new()),
        ("z-1", Vec::new()),
        ("z-2", Vec::new()),
    ];
    for a in b'a'..=b'y' {
        g[0].1.push((a as char).to_string());
    }
    for a in b'a'..=b'y' {
        for b in b'a'..=b'y' {
            g[1].1.push(format!("{}{}", a as char, b as char));
        }
    }
    for a in b'a'..=b'y' {
        for b in b'a'..=b'y' {
            for c in b'a'..=b'y' {
                g[2].1
                    .push(format!("{}{}{}", a as char, b as char, c as char));
            }
        }
    }
    for e in tables.chars.iter().step_by(11) {
        if e.code.len() == 4 {
            g[3].1.push(e.code.to_string());
        }
    }
    let mut rng = Rng(0x1234_5678_9abc_def0);
    for _ in 0..4000 {
        let s: String = (0..4).map(|_| rng.letter_ay() as char).collect();
        g[4].1.push(s);
    }
    for e in tables.chars.iter().step_by(100) {
        if e.code.len() == 4 {
            let mut s = e.code.to_string();
            s.replace_range(3..4, "z");
            g[5].1.push(s);
            let mut s = e.code.to_string();
            s.replace_range(2..4, "zz");
            g[6].1.push(s);
        }
    }
    g
}

fn run_wubi(passes_arg: Option<usize>) -> Result<Outcome, String> {
    let idx = WubiIndex::embedded();
    let opts = QueryOptions::default();
    let smoke = idx.query("a", opts);
    assert_eq!(
        smoke.candidates.first().map(|c| &*c.text),
        Some("工"),
        "夹具数据异常"
    );

    let groups = build_wubi_groups();
    let total_samples: usize = groups.iter().map(|(_, v)| v.len()).sum();
    let passes = passes_arg.unwrap_or_else(|| 100_000usize.div_ceil(total_samples).max(1));
    println!(
        "== 五笔查询（WubiIndex::embedded；样本 {total_samples} × {passes} passes = {} 次）",
        total_samples * passes
    );
    let mut rows: Vec<(&str, OpStats)> = Vec::new();
    let mut total = Measured::default();
    for (cat, samples) in &groups {
        let m = measure(samples, passes, |code| idx.query(code, opts));
        rows.push((cat, m.stats()));
        total.merge(&m);
    }
    let overall = total.stats();
    rows.push(("overall", overall));
    print_table("wubi", &rows);

    // 极端 Z（全通配）单列：不进总体 P99
    println!("\n== 极端 Z（全通配；单独统计，不进总体 P99）");
    for code in ["z", "zz", "zzz", "zzzz"] {
        let iters = if code == "zzzz" { 5 } else { 10 };
        let samples = vec![code.to_string()];
        let m = measure(&samples, iters, |c| idx.query(c, opts));
        let s = m.stats();
        let r = idx.query(code, opts);
        println!(
            "{:<6} p50={:>8.2}us  p99={:>8.2}us  max={:>8.2}us  allocs={:>6.1}  available={} overflow={}",
            code, s.p50_us, s.p99_us, s.max_us, s.allocs_per_op, r.available, r.z_overflow
        );
    }
    Ok(Outcome::from_pure(total))
}

// ---------------------------------------------------------------------------
// bench dict（ppwb：精确 / 前缀 / TopK / TopK 补齐）
// ---------------------------------------------------------------------------

fn build_wubi_ppwb_dict() -> Result<PpwbDict, String> {
    let tables = Wubi86Tables::embedded();
    let mut b = PpwbBuilder::new();
    b.set_meta("source", "bench-wubi86")
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 4];
    for e in &tables.chars {
        let text: &str = e.ch.encode_utf8(&mut buf);
        b.add(&e.code, text, e.weight, 0)
            .map_err(|e| e.to_string())?;
    }
    for list in [&tables.jian1, &tables.jian2, &tables.jian3] {
        for e in list {
            let text: &str = e.ch.encode_utf8(&mut buf);
            b.add(&e.code, text, e.weight, ENTRY_FLAG_JIAN)
                .map_err(|e| e.to_string())?;
        }
    }
    let built = b.build().map_err(|e| e.to_string())?;
    PpwbDict::from_vec(built.bytes).map_err(|e| e.to_string())
}

/// 代表开发文档 §6.2 的读取策略：1–3 位前缀先读 `PrefixTopK`（≤32 条）→ 不足按
/// `starts` 区间补齐；4 位码无 TopK 行，直接按区间取 top100。
fn topk_fill_entries(dict: &PpwbDict, prefix: &str, limit: usize) -> Vec<u32> {
    let view = dict.view();
    let mut out: Vec<u32> = Vec::with_capacity(limit);
    let mut seen: HashSet<u32> = HashSet::new();
    if let Some(top) = view.topk_entries(prefix) {
        for idx in top {
            if out.len() >= limit {
                return out;
            }
            if seen.insert(idx) {
                out.push(idx);
            }
        }
    }
    if out.len() >= limit {
        return out;
    }
    let Some(range) = view.prefix_range(prefix) else {
        return out;
    };
    let remaining = limit - out.len();
    let mut work: Vec<(u32, u32)> = Vec::new();
    for idx in range {
        if seen.contains(&idx) {
            continue;
        }
        if let Some(e) = view.entry(idx) {
            work.push((e.weight, idx));
        }
    }
    if work.len() > remaining {
        work.select_nth_unstable_by(remaining, |a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        work.truncate(remaining);
    }
    work.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.extend(work.into_iter().map(|(_, idx)| idx));
    out
}

fn range_len(dict: &PpwbDict, prefix: &str) -> usize {
    dict.prefix_range(prefix)
        .map(|r| (r.end - r.start) as usize)
        .unwrap_or(0)
}

fn run_dict(passes_arg: Option<usize>, ppwb: Option<&Path>) -> Result<Outcome, String> {
    let dict = match ppwb {
        Some(p) => {
            println!("[setup] ppwb mmap: {}", p.display());
            PpwbDict::open(p).map_err(|e| format!("打开 {} 失败: {e}", p.display()))?
        }
        None => {
            let t0 = Instant::now();
            let d = build_wubi_ppwb_dict()?;
            println!(
                "[setup] 现场构建 ppwb（内嵌 wubi86 字表）：{} 条，{:.3}s",
                d.entries_len(),
                t0.elapsed().as_secs_f64()
            );
            d
        }
    };
    let view = dict.view();
    {
        let r = view
            .exact_range("wqiy")
            .ok_or_else(|| "ppwb 缺 wqiy".to_string())?;
        assert!(r.end > r.start, "ppwb 精确区间为空");
        assert!(
            view.entry_text_utf16(r.start).is_some(),
            "ppwb 文本读取失败"
        );
        let fill = topk_fill_entries(&dict, "wq", 100);
        let top = view
            .topk_entries("wq")
            .ok_or_else(|| "ppwb 缺 wq TopK".to_string())?;
        assert_eq!(
            &fill[..top.len()],
            &top[..],
            "TopK 补齐前缀应与 TopK 行一致"
        );
        let uniq: HashSet<u32> = fill.iter().copied().collect();
        assert_eq!(uniq.len(), fill.len(), "TopK 补齐不应有重复条目");
        assert_eq!(fill.len(), range_len(&dict, "wq").min(100));
    }

    // 样本：4 位全码（每 11 条抽 1）、全部 1/2/3 位前缀、TopK 对齐前缀、4 位码
    let tables = Wubi86Tables::embedded();
    let exact_codes: Vec<String> = tables
        .chars
        .iter()
        .step_by(11)
        .filter(|e| e.code.len() == 4)
        .map(|e| e.code.to_string())
        .collect();
    let mut prefixes: Vec<String> = Vec::new();
    for a in b'a'..=b'y' {
        prefixes.push((a as char).to_string());
    }
    for a in b'a'..=b'y' {
        for b in b'a'..=b'y' {
            prefixes.push(format!("{}{}", a as char, b as char));
        }
    }
    for a in b'a'..=b'y' {
        for b in b'a'..=b'y' {
            for c in b'a'..=b'y' {
                prefixes.push(format!("{}{}{}", a as char, b as char, c as char));
            }
        }
    }
    let mut fill_prefixes: Vec<String> = Vec::new();
    for (i, p) in prefixes.iter().enumerate() {
        if range_len(&dict, p) <= 32 {
            continue;
        }
        let pick = match p.len() {
            1 => true,
            2 => i.is_multiple_of(5),
            _ => i.is_multiple_of(100),
        };
        if pick {
            fill_prefixes.push(p.clone());
        }
    }
    let range4_codes: Vec<String> = tables
        .chars
        .iter()
        .step_by(55)
        .filter(|e| e.code.len() == 4)
        .map(|e| e.code.to_string())
        .collect();

    let passes = passes_arg.unwrap_or(1);
    println!(
        "== ppwb 访问（exact {} / prefix {} / fill {} / range4 {} 样本 × {passes} passes）",
        exact_codes.len(),
        prefixes.len(),
        fill_prefixes.len(),
        range4_codes.len()
    );
    let mut rows: Vec<(&str, OpStats)> = Vec::new();
    let mut total = Measured::default();

    let m = measure(&exact_codes, passes, |code| {
        let range = view.exact_range(code).expect("4 位码为合法码");
        let e = view.entry(range.start).expect("精确区间非空");
        let text = view.entry_text_utf16(range.start).expect("文本存在");
        (e, text)
    });
    rows.push(("exact-4", m.stats()));
    total.merge(&m);

    let m = measure(&prefixes, passes, |p| view.prefix_range(p));
    rows.push(("prefix-range", m.stats()));
    total.merge(&m);

    let m = measure(&prefixes, passes, |p| view.topk_entries(p));
    rows.push(("topk-row", m.stats()));
    total.merge(&m);

    let m = measure(&fill_prefixes, passes, |p| topk_fill_entries(&dict, p, 100));
    rows.push(("topk-fill100", m.stats()));
    total.merge(&m);

    let m = measure(&range4_codes, passes, |c| topk_fill_entries(&dict, c, 100));
    rows.push(("range4-top100", m.stats()));
    total.merge(&m);

    let overall = total.stats();
    rows.push(("overall", overall));
    print_table("dict", &rows);
    Ok(Outcome::from_pure(total))
}

// ---------------------------------------------------------------------------
// 拼音样本 / bench pinyin / bench mixed
// ---------------------------------------------------------------------------

struct PySamples {
    exact_full: Vec<String>,
    exact_initial: Vec<String>,
    exact_single: Vec<String>,
    prefix_full: Vec<String>,
    prefix_initial: Vec<String>,
    prefix_single: Vec<String>,
    channel_nosep: Vec<String>,
    channel_initial: Vec<String>,
}

fn push_unique(set: &mut HashSet<String>, out: &mut Vec<String>, s: String) {
    if set.insert(s.clone()) {
        out.push(s);
    }
}

fn build_py_samples(words: &PinyinWords) -> PySamples {
    let chars = PinyinChars::embedded();
    let mut s = PySamples {
        exact_full: Vec::new(),
        exact_initial: Vec::new(),
        exact_single: Vec::new(),
        prefix_full: Vec::new(),
        prefix_initial: Vec::new(),
        prefix_single: Vec::new(),
        channel_nosep: Vec::new(),
        channel_initial: Vec::new(),
    };
    let mut set_full = HashSet::new();
    for row in words.rows.iter().step_by(20) {
        push_unique(&mut set_full, &mut s.exact_full, row.full_key());
    }
    let mut set_init = HashSet::new();
    for row in words.rows.iter().step_by(5) {
        push_unique(&mut set_init, &mut s.exact_initial, row.initial_key());
    }
    let mut set_single = HashSet::new();
    for row in &chars.rows {
        push_unique(&mut set_single, &mut s.exact_single, row.pinyin.to_string());
    }
    // 全拼前缀：每 40 词去尾字符 + 固定黄金
    let mut set_pf = HashSet::new();
    for row in words.rows.iter().step_by(40) {
        let k = row.full_key();
        let n = k.chars().count();
        if n >= 2 {
            let p: String = k.chars().take(n - 1).collect();
            if p.contains('\'') && !p.ends_with('\'') {
                push_unique(&mut set_pf, &mut s.prefix_full, p);
            }
        }
    }
    for g in ["ni'ha", "xi'", "zhong'g", "peng'pa", "shi'ji", "gong'zu"] {
        push_unique(&mut set_pf, &mut s.prefix_full, g.to_string());
    }
    // 简拼前缀：去重简拼键去尾字符
    let mut set_pi = HashSet::new();
    for k in &s.exact_initial {
        let n = k.len();
        if n >= 2 && k.is_ascii() {
            let p = &k[..n - 1];
            if !p.is_empty() {
                push_unique(&mut set_pi, &mut s.prefix_initial, p.to_string());
            }
        }
    }
    // 单字音节前缀（1..=3 字符）
    let mut set_ps = HashSet::new();
    for k in &s.exact_single {
        let bytes = k.as_bytes();
        for l in 1..=bytes.len().min(3) {
            if k.is_char_boundary(l) {
                push_unique(&mut set_ps, &mut s.prefix_single, k[..l].to_string());
            }
        }
    }
    // 通道输入：去掉 ' 的长串（>4，常见无分隔全拼）
    let mut set_ns = HashSet::new();
    for row in words.rows.iter().step_by(40) {
        let k = row.full_key().replace('\'', "");
        if k.len() > 4 && k.len() <= 32 {
            push_unique(&mut set_ns, &mut s.channel_nosep, k);
        }
    }
    // 通道输入：唯一简拼键（每 20 词采样）
    let mut set_ci = HashSet::new();
    for row in words.rows.iter().step_by(20) {
        push_unique(&mut set_ci, &mut s.channel_initial, row.initial_key());
    }
    s
}

fn run_pinyin(passes_arg: Option<usize>, pppy: Option<&Path>) -> Result<Outcome, String> {
    let t0 = Instant::now();
    let (dict, words) = build_pinyin_dict(pppy)?;
    println!(
        "[setup] pinyin 词典：{} 条 {} 键（{:.3}s）",
        dict.header().entry_count,
        dict.header().key_count,
        t0.elapsed().as_secs_f64()
    );
    let s = build_py_samples(&words);
    let cfg = bench_cfg(true, false);
    let lookup: &dyn PinyinLookup = &dict;
    // 夹具冒烟
    let h = lookup.exact("ni'hao", KIND_FULL, 5);
    assert!(h.iter().any(|x| x.text == "你好"), "拼音词典夹具异常");
    let ch = query_pinyin_channel("nihao", &cfg, lookup, &NoBoost);
    assert_eq!(
        ch.candidates.first().map(|c| &*c.text),
        Some("你好"),
        "拼音通道夹具异常"
    );

    let passes = passes_arg.unwrap_or(1);
    println!(
        "== 拼音（exact-full {} / exact-initial {} / exact-single {} / prefix-full {} / prefix-initial {} / prefix-single {} / nosep {} / initial {} × {passes} passes）",
        s.exact_full.len(),
        s.exact_initial.len(),
        s.exact_single.len(),
        s.prefix_full.len(),
        s.prefix_initial.len(),
        s.prefix_single.len(),
        s.channel_nosep.len(),
        s.channel_initial.len()
    );
    let mut rows: Vec<(&str, OpStats)> = Vec::new();
    let mut total = Measured::default();

    let cases: Vec<(&str, Measured)> = vec![
        (
            "exact-full",
            measure(&s.exact_full, passes, |k| lookup.exact(k, KIND_FULL, 30)),
        ),
        (
            "exact-initial",
            measure(&s.exact_initial, passes, |k| {
                lookup.exact(k, KIND_INITIAL, 30)
            }),
        ),
        (
            "exact-single",
            measure(&s.exact_single, passes, |k| {
                lookup.exact(k, KIND_SINGLE, 30)
            }),
        ),
        (
            "prefix-full",
            measure(&s.prefix_full, passes, |k| lookup.prefix(k, KIND_FULL, 30)),
        ),
        (
            "prefix-initial",
            measure(&s.prefix_initial, passes, |k| {
                lookup.prefix(k, KIND_INITIAL, 30)
            }),
        ),
        (
            "prefix-single",
            measure(&s.prefix_single, passes, |k| {
                lookup.prefix(k, KIND_SINGLE, 30)
            }),
        ),
        (
            "channel-full",
            measure(&s.exact_full, passes, |k| {
                query_pinyin_channel(k, &cfg, lookup, &NoBoost)
            }),
        ),
        (
            "channel-nosep",
            measure(&s.channel_nosep, passes, |k| {
                query_pinyin_channel(k, &cfg, lookup, &NoBoost)
            }),
        ),
        (
            "channel-initial",
            measure(&s.channel_initial, passes, |k| {
                query_pinyin_channel(k, &cfg, lookup, &NoBoost)
            }),
        ),
        (
            "channel-single",
            measure(&s.prefix_single, passes, |k| {
                query_pinyin_channel(k, &cfg, lookup, &NoBoost)
            }),
        ),
    ];
    for (name, m) in &cases {
        rows.push((name, m.stats()));
        total.merge(m);
    }
    rows.push(("overall", total.stats()));
    print_table("pinyin", &rows);
    Ok(Outcome::from_pure(total))
}

fn build_mixed_wubi_groups() -> Vec<(&'static str, Vec<String>)> {
    let tables = Wubi86Tables::embedded();
    let mut g: Vec<(&'static str, Vec<String>)> = vec![
        ("wubi-len1", Vec::new()),
        ("wubi-len2", Vec::new()),
        ("wubi-len3", Vec::new()),
        ("wubi-len4", Vec::new()),
        ("wubi-len4-random", Vec::new()),
    ];
    for a in b'a'..=b'y' {
        g[0].1.push((a as char).to_string());
    }
    for a in b'a'..=b'y' {
        for b in b'a'..=b'y' {
            g[1].1.push(format!("{}{}", a as char, b as char));
        }
    }
    let mut n = 0usize;
    for a in b'a'..=b'y' {
        for b in b'a'..=b'y' {
            for c in b'a'..=b'y' {
                if n.is_multiple_of(10) {
                    g[2].1
                        .push(format!("{}{}{}", a as char, b as char, c as char));
                }
                n += 1;
            }
        }
    }
    for e in tables.chars.iter().step_by(50) {
        if e.code.len() == 4 {
            g[3].1.push(e.code.to_string());
        }
    }
    let mut rng = Rng(0xdead_beef_1234_5678);
    for _ in 0..500 {
        let s: String = (0..4).map(|_| rng.letter_ay() as char).collect();
        g[4].1.push(s);
    }
    g
}

fn run_mixed(passes_arg: Option<usize>, pppy: Option<&Path>) -> Result<Outcome, String> {
    let (dict, words) = build_pinyin_dict(pppy)?;
    let ps = build_py_samples(&words);
    let idx = WubiIndex::embedded();
    let cfg = bench_cfg(true, false);
    let lookup: &dyn PinyinLookup = &dict;
    // 夹具冒烟
    let r = query_mixed("nihao", &cfg, idx, &NoBoost, lookup);
    assert_eq!(
        r.candidates.first().map(|c| &*c.text),
        Some("你好"),
        "混输夹具异常（nihao）"
    );
    let r = query_mixed("wq", &cfg, idx, &NoBoost, lookup);
    assert_eq!(
        r.candidates.first().map(|c| &*c.text),
        Some("你"),
        "混输夹具异常（wq）"
    );

    let mut groups = build_mixed_wubi_groups();
    groups.push(("pinyin-quote", ps.exact_full.clone()));
    groups.push(("pinyin-nosep", ps.channel_nosep.clone()));
    groups.push(("pinyin-initial", ps.channel_initial.clone()));
    groups.push(("pinyin-single", ps.prefix_single.clone()));
    let total_samples: usize = groups.iter().map(|(_, v)| v.len()).sum();
    let passes = passes_arg.unwrap_or(1);
    println!("== 混输 query_mixed（样本 {total_samples} × {passes} passes）");
    let mut rows: Vec<(&str, OpStats)> = Vec::new();
    let mut total = Measured::default();
    for (cat, samples) in &groups {
        let m = measure(samples, passes, |buf| {
            query_mixed(buf, &cfg, idx, &NoBoost, lookup)
        });
        rows.push((cat, m.stats()));
        total.merge(&m);
    }
    rows.push(("overall", total.stats()));
    print_table("mixed", &rows);
    Ok(Outcome::from_pure(total))
}

// ---------------------------------------------------------------------------
// bench engine
// ---------------------------------------------------------------------------

fn push_seq(events: &mut Vec<KeyEvent>, text: &str) {
    for ch in text.chars() {
        events.push(KeyEvent::char(ch));
    }
    events.push(KeyEvent::key(vk::ESCAPE));
}

fn run_engine(
    passes_arg: Option<usize>,
    pppy: Option<&Path>,
    user_dir: Option<&Path>,
) -> Result<Outcome, String> {
    let (dict, words) = build_pinyin_dict(pppy)?;
    let ps = build_py_samples(&words);
    let idx = WubiIndex::embedded();
    let passes = passes_arg.unwrap_or(2);

    // 按键流：五笔短码序列 + 拼音（带 ' 全拼 / 无分隔长全拼 / 简拼 / 单字前缀）序列，每串以 Esc 结束
    let wg = build_wubi_groups();
    let mut wubi_texts: Vec<String> = Vec::new();
    wubi_texts.extend(wg[0].1.iter().cloned());
    wubi_texts.extend(wg[1].1.iter().step_by(12).cloned());
    wubi_texts.extend(wg[2].1.iter().step_by(300).cloned());
    wubi_texts.extend(wg[3].1.iter().step_by(120).cloned());
    let mut wubi_events: Vec<KeyEvent> = Vec::new();
    for t in &wubi_texts {
        push_seq(&mut wubi_events, t);
    }

    let mut py_texts: Vec<String> = Vec::new();
    py_texts.extend(ps.exact_full.iter().step_by(40).cloned());
    py_texts.extend(ps.channel_nosep.iter().step_by(20).cloned());
    py_texts.extend(ps.channel_initial.iter().step_by(20).cloned());
    py_texts.extend(ps.prefix_single.iter().step_by(8).cloned());
    let mut py_events: Vec<KeyEvent> = Vec::new();
    for t in &py_texts {
        push_seq(&mut py_events, t);
    }
    let mut all_events = wubi_events.clone();
    all_events.extend(py_events.iter().cloned());

    // 夹具冒烟：nihao 候选含 你好
    {
        let mut smoke = Engine::new(
            bench_cfg(true, false),
            idx,
            Some(&dict as &dyn PinyinLookup),
            pp_core::NoLexicon,
        );
        let mut out = None;
        for ch in "nihao".chars() {
            out = Some(smoke.process_key(&KeyEvent::char(ch), NOW));
        }
        let last = out.expect("nihao 至少一键");
        assert!(
            last.candidates.items.iter().any(|c| &*c.text == "你好"),
            "Engine 混输夹具异常"
        );
    }

    println!(
        "== Engine::process_key 每键（wubi 序列 {} 串/{} 键；全部序列 {} 串/{} 键；{passes} passes）",
        wubi_texts.len(),
        wubi_events.len(),
        wubi_texts.len() + py_texts.len(),
        all_events.len()
    );
    let mut rows: Vec<(&str, OpStats)> = Vec::new();
    let mut total = Measured::default();

    // 1) 纯五笔（无拼音、无用户层）
    {
        let mut eng = Engine::new(bench_cfg(false, false), idx, None, pp_core::NoLexicon);
        for ev in &wubi_events {
            black_box(eng.process_key(ev, NOW));
        }
        let m = measure(&wubi_events, passes, |ev| eng.process_key(ev, NOW));
        rows.push(("engine-wubi", m.stats()));
        total.merge(&m);
    }
    // 2) 混输（基础拼音，无用户层）
    {
        let mut eng = Engine::new(
            bench_cfg(true, false),
            idx,
            Some(&dict as &dyn PinyinLookup),
            pp_core::NoLexicon,
        );
        for ev in &all_events {
            black_box(eng.process_key(ev, NOW));
        }
        let m = measure(&all_events, passes, |ev| eng.process_key(ev, NOW));
        rows.push(("engine-mixed-base", m.stats()));
        total.merge(&m);
    }
    // 3) 混输 + 用户层（820 条真实/合成用户词）
    let (_user_temp, store) = prepare_user_store(user_dir, "engine", USER_DEFAULT_COUNT, NOW)?;
    let user_len = store.len();
    let mut eng = Engine::new(
        bench_cfg(true, false),
        idx,
        Some(&dict as &dyn PinyinLookup),
        store,
    );
    for ev in &all_events {
        black_box(eng.process_key(ev, NOW));
    }
    let m = measure(&all_events, passes, |ev| eng.process_key(ev, NOW));
    rows.push(("engine-mixed-user820", m.stats()));
    total.merge(&m);
    assert_eq!(eng.user().len(), user_len, "查询流不应写入用户词库");
    assert!(eng.effects().is_empty(), "查询流不应产生学习/造词效果");

    // 用户层直接调用（定位热点用）
    let entries = eng.user().entries();
    let bonus_samples: Vec<&str> = entries
        .iter()
        .step_by((entries.len() / 200).max(1))
        .map(|e| e.text.as_str())
        .collect();
    let wubi_inputs: Vec<String> = {
        let mut v = Vec::new();
        v.extend(wg[0].1.iter().cloned());
        v.extend(wg[1].1.iter().step_by(12).cloned());
        v.extend(wg[2].1.iter().step_by(300).cloned());
        v.extend(wg[3].1.iter().step_by(120).cloned());
        v
    };
    let py_exact_samples: Vec<&String> = ps.exact_full.iter().step_by(10).collect();
    let py_prefix_samples: Vec<&String> = ps.prefix_full.iter().step_by(4).collect();
    let py_initial_samples: Vec<&String> = ps.channel_initial.iter().step_by(8).collect();
    let user_store = eng.user();
    let m_bonus = measure(&bonus_samples, passes, |t| user_store.bonus_at(t, NOW));
    let m_wubi = measure(&wubi_inputs, passes, |input| {
        user_store.wubi_hits(input, NOW, 100)
    });
    let m_py_exact = measure(&py_exact_samples, passes, |k| {
        user_store.pinyin_hits(k, KIND_FULL, true, 30)
    });
    let m_py_prefix = measure(&py_prefix_samples, passes, |k| {
        user_store.pinyin_hits(k, KIND_FULL, false, 30)
    });
    let m_py_initial = measure(&py_initial_samples, passes, |k| {
        user_store.pinyin_hits(k, KIND_INITIAL, true, 30)
    });
    rows.push(("user-bonus@820", m_bonus.stats()));
    rows.push(("user-wubi-hits@820", m_wubi.stats()));
    rows.push(("user-py-exact@820", m_py_exact.stats()));
    rows.push(("user-py-prefix@820", m_py_prefix.stats()));
    rows.push(("user-py-initial@820", m_py_initial.stats()));
    // 直接调用行不并入总体（Engine 行已含其开销）

    // 4) 含学习写盘的提交流（空格选词 → learn → 追加日志；单独行，不计入纯引擎 P99）
    {
        let (_commit_temp, commit_store) =
            prepare_user_store(user_dir, "engine_commit", USER_DEFAULT_COUNT, NOW)?;
        let before = commit_store.len();
        let mut eng = Engine::new(
            bench_cfg(true, false),
            idx,
            Some(&dict as &dyn PinyinLookup),
            commit_store,
        );
        let phrases = [
            "nihao", "zhongguo", "gongzuo", "pengyou", "shijie", "jintian", "xuexi", "zhongwen",
            "shuru", "ceshi",
        ];
        let mut commit_events: Vec<KeyEvent> = Vec::new();
        for _ in 0..2 {
            for p in phrases {
                for ch in p.chars() {
                    commit_events.push(KeyEvent::char(ch));
                }
                commit_events.push(KeyEvent::key(vk::SPACE));
            }
        }
        let m_commit = measure(&commit_events, 2, |ev| eng.process_key(ev, NOW));
        assert!(!eng.effects().is_empty(), "提交流应产生学习效果");
        assert!(eng.user().len() >= before, "学习不应减少用户词条");
        rows.push(("engine-commit-learn", m_commit.stats()));
    }

    rows.push(("overall", total.stats()));
    print_table("engine", &rows);
    Ok(Outcome::from_pure(total))
}

// ---------------------------------------------------------------------------
// bench write
// ---------------------------------------------------------------------------

fn run_write(iters_arg: Option<usize>, user_dir: Option<&Path>) -> Result<Outcome, String> {
    let now = NOW;
    let iters = iters_arg.unwrap_or(200);
    let user_temp = prepare_flushed_user_dir(user_dir, "write_open", USER_DEFAULT_COUNT, now)?;
    let base_store = UserStore::open(user_temp.path(), now).map_err(|e| e.to_string())?;
    println!(
        "== UserStore 写入路径（open 词条数 {}，iters={iters}）",
        base_store.len()
    );
    drop(base_store);

    let open_n = 9usize;
    let m_open = measure_each(open_n, |_| {
        UserStore::open(user_temp.path(), now).map(|s| s.len())
    });
    let mut store = UserStore::open(user_temp.path(), now).map_err(|e| e.to_string())?;
    let m_maybeflush = measure_each(iters, |_| store.maybe_flush(now));
    let m_refresh_nochange = measure_each(iters, |_| store.refresh_if_changed());

    // 全新目录：upsert-new ×820 → learn-update ×iters → flush 周期 → refresh-after-append
    let entries = synthetic_entries(USER_DEFAULT_COUNT)?;
    let work_temp = TempDir::new("write_ops")?;
    let mut wstore = UserStore::open(work_temp.path(), now).map_err(|e| e.to_string())?;
    let m_upsert = measure_each(entries.len(), |i| {
        let (t, c, p) = &entries[i];
        wstore.upsert_word(
            t,
            Some(c),
            Some(p),
            1 + (i as u32 % 5),
            USER_FLAG_MANUAL | USER_FLAG_IMPORTED,
            now,
        )
    });
    let learn_n = iters.min(entries.len());
    let m_learn = measure_each(learn_n, |i| {
        let (t, c, p) = &entries[i];
        wstore.learn_selection(t, Some(c), Some(p), USER_FLAG_MANUAL, now + 10 + i as u64)
    });

    let cycles = 5usize;
    let mut ns = Vec::with_capacity(cycles);
    let mut allocs = 0u64;
    let mut bytes = 0u64;
    for k in 0..cycles {
        for j in 0..20usize {
            let (t, c, p) = &entries[(k * 20 + j) % entries.len()];
            wstore
                .learn_selection(
                    t,
                    Some(c),
                    Some(p),
                    USER_FLAG_MANUAL,
                    now + 100 + (k * 20 + j) as u64,
                )
                .map_err(|e| e.to_string())?;
        }
        alloc::start();
        let t0 = Instant::now();
        let r = wstore.flush(now + 200 + k as u64);
        let dt = t0.elapsed().as_nanos() as u64;
        let c = alloc::stop();
        r.map_err(|e| e.to_string())?;
        ns.push(dt);
        allocs += c.allocs;
        bytes += c.bytes;
    }
    let m_flush = Measured {
        ns,
        allocs,
        alloc_ops: cycles,
        bytes,
    };

    let mut other = UserStore::open(work_temp.path(), now + 300).map_err(|e| e.to_string())?;
    let refresh_n = 20usize;
    let mut ns2 = Vec::with_capacity(refresh_n);
    let mut a2 = 0u64;
    let mut b2 = 0u64;
    for k in 0..refresh_n {
        let (t, c, p) = &entries[k % entries.len()];
        other
            .learn_selection(t, Some(c), Some(p), USER_FLAG_MANUAL, now + 400 + k as u64)
            .map_err(|e| e.to_string())?;
        alloc::start();
        let t0 = Instant::now();
        let r = wstore.refresh_if_changed();
        let dt = t0.elapsed().as_nanos() as u64;
        let c = alloc::stop();
        r.map_err(|e| e.to_string())?;
        ns2.push(dt);
        a2 += c.allocs;
        b2 += c.bytes;
    }
    let m_refresh_append = Measured {
        ns: ns2,
        allocs: a2,
        alloc_ops: refresh_n,
        bytes: b2,
    };

    let rows: Vec<(&str, OpStats)> = vec![
        ("open-820", m_open.stats()),
        ("maybe-flush-noop", m_maybeflush.stats()),
        ("refresh-nochange", m_refresh_nochange.stats()),
        ("upsert-new", m_upsert.stats()),
        ("learn-update", m_learn.stats()),
        ("flush-820", m_flush.stats()),
        ("refresh-after-append", m_refresh_append.stats()),
    ];
    print_table("write", &rows);
    Ok(Outcome {
        pure: Measured::default(),
        failed: false,
    })
}

// ---------------------------------------------------------------------------
// bench all
// ---------------------------------------------------------------------------

fn run_all(args: &Args) -> Result<bool, String> {
    let mut suite_outcomes: Vec<(&'static str, Outcome)> = Vec::new();

    let w = run_wubi(args.passes)?;
    suite_outcomes.push(("wubi", w));
    let d = run_dict(args.passes, args.ppwb.as_deref())?;
    suite_outcomes.push(("dict", d));
    let p = run_pinyin(args.passes, args.pppy.as_deref())?;
    suite_outcomes.push(("pinyin", p));
    let m = run_mixed(args.passes, args.pppy.as_deref())?;
    suite_outcomes.push(("mixed", m));
    let e = run_engine(args.passes, args.pppy.as_deref(), args.user_dir.as_deref())?;
    suite_outcomes.push(("engine", e));
    let wri = run_write(args.iters, args.user_dir.as_deref())?;
    suite_outcomes.push(("write", wri));

    let mut combined = Measured::default();
    let mut any_failed = false;
    println!("\n== 纯引擎验收汇总（查询类套件；不含写入路径/极端 Z）");
    for (name, o) in &suite_outcomes {
        if o.pure.ns.is_empty() {
            println!(
                "{:<8} （写入路径，不计入纯引擎 P99）  failed={}",
                name, o.failed
            );
        } else {
            let s = o.pure.stats();
            println!(
                "{:<8} p50={:>9.2}us  p99={:>9.2}us  max={:>9.2}us  n={:<7} allocs/op={:>5.1}  {}",
                name,
                s.p50_us,
                s.p99_us,
                s.max_us,
                s.n,
                s.allocs_per_op,
                if s.p99_us <= 1000.0 { "ok" } else { "FAIL" }
            );
            combined.merge(&o.pure);
            any_failed |= o.failed;
        }
    }
    let cs = combined.stats();
    let ok = cs.p99_us <= 1000.0 && !any_failed;
    println!(
        "{:<8} p50={:>9.2}us  p99={:>9.2}us  max={:>9.2}us  n={:<7} allocs/op={:>5.1}  {}",
        "combined",
        cs.p50_us,
        cs.p99_us,
        cs.max_us,
        cs.n,
        cs.allocs_per_op,
        if cs.p99_us <= 1000.0 { "ok" } else { "FAIL" }
    );
    if ok {
        println!(
            "\n[ok] 纯引擎综合 P99 = {:.2} us <= 1000 us（1 ms）",
            cs.p99_us
        );
    } else {
        println!(
            "\n[fail] 纯引擎综合 P99 = {:.2} us > 1000 us（1 ms）",
            cs.p99_us
        );
    }
    Ok(ok)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        print!("{}", usage());
        return ExitCode::SUCCESS;
    };
    if cmd == "-h" || cmd == "--help" {
        print!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let parsed = match parse_args(&args[1..]) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let result: Result<bool, String> = match cmd {
        "wubi" => run_wubi(parsed.passes).map(|o| finish_single(&o)),
        "dict" => run_dict(parsed.passes, parsed.ppwb.as_deref()).map(|o| finish_single(&o)),
        "pinyin" => run_pinyin(parsed.passes, parsed.pppy.as_deref()).map(|o| finish_single(&o)),
        "mixed" => run_mixed(parsed.passes, parsed.pppy.as_deref()).map(|o| finish_single(&o)),
        "engine" => run_engine(
            parsed.passes,
            parsed.pppy.as_deref(),
            parsed.user_dir.as_deref(),
        )
        .map(|o| finish_single(&o)),
        "write" => run_write(parsed.iters, parsed.user_dir.as_deref()).map(|_| true),
        "all" => run_all(&parsed),
        other => {
            eprintln!("未知子命令: {other}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("错误: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_ok_and_errors() {
        let a = parse_args(&v(&[
            "--passes",
            "3",
            "--pppy",
            "x.pppy",
            "--ppwb",
            "y.ppwb",
            "--user-dir",
            "U:/d",
            "--iters",
            "50",
        ]))
        .unwrap();
        assert_eq!(a.passes, Some(3));
        assert_eq!(a.pppy.as_deref(), Some(Path::new("x.pppy")));
        assert_eq!(a.ppwb.as_deref(), Some(Path::new("y.ppwb")));
        assert_eq!(a.user_dir.as_deref(), Some(Path::new("U:/d")));
        assert_eq!(a.iters, Some(50));
        assert!(parse_args(&v(&["--passes"])).is_err());
        assert!(parse_args(&v(&["--passes", "0"])).is_err());
        assert!(parse_args(&v(&["--passes", "x"])).is_err());
        assert!(parse_args(&v(&["--iters", "0"])).is_err());
        assert!(parse_args(&v(&["--unknown"])).is_err());
        assert!(parse_args(&v(&[])).is_ok());
    }

    #[test]
    fn usage_lists_all_subcommands() {
        let u = usage();
        for cmd in ["wubi", "dict", "pinyin", "mixed", "engine", "write", "all"] {
            assert!(u.contains(cmd), "usage 缺 {cmd}");
        }
    }
}
