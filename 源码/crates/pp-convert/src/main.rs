//! 鹏派五笔词库工具 CLI（ppwb-convert.exe）。
//!
//! T1.10 / T3.4：
//! - `import`：通用文本（`auto|text|user`；UTF-8 / UTF-16 BOM / GB18030；
//!   `编码 词 [权重]`、`词 编码 [权重]`、仅词条自动编码）写入用户词库并输出 `import-report.json`；
//! - `export`：导出用户词库（`--user-dir`）或 `ppwb`（`--dict`）为 `词\t编码\t权重`
//!   （UTF-8 / UTF-8 BOM / UTF-16LE BOM / UTF-16BE BOM）；
//! - `build`：由 `data/wubi86` 构建 `ppwb`、由 `data/pinyin` 构建 `pppy`（或 `all` 同时产出）；
//! - `verify`：只读校验 `ppwb` / `pppy` / 用户词库目录 / `import-report.json`；
//! - `report`：只读汇总用户词库 / `ppwb` / `pppy` / 导入报告；
//! - `--help`、`help <子命令>`、`<子命令> --help`。退出码：0 成功；1 运行/解析/校验/IO 失败；2 用法错误。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use pp_core::{
    PinyinChars, PinyinWords, SyllableTable, Wubi86Stats, Wubi86Tables, CHARS_FILE, JIAN1_FILE,
    JIAN2_FILE, JIAN3_FILE, PINYIN_CHARS_FILE, PINYIN_WORDS_FILE, ROOTS_FILE, SYLLABLES_FILE,
};
use pp_dict::{
    apply_to_store, export_ppwb_rows, export_text, export_user_rows, import_text, parse_journal,
    slot_code, ApplyStats, ImportDoc, ImportReport, JournalRecord, ParsedJournal, PppyBuilder,
    PppyBuilt, PppyView, PpwbBuilder, PpwbBuilt, PpwbDict, PpwbView, ReportContext,
    TextImportOptions, UserStore, DEFAULT_IMPORT_WEIGHT, DROPPED_SAMPLE_LIMIT, ENTRY_FLAG_AUTO,
    ENTRY_FLAG_CHAR, ENTRY_FLAG_JIAN, ENTRY_FLAG_PHRASE, ENTRY_FLAG_WORD, JOURNAL_FILE, KIND_FULL,
    KIND_INITIAL, KIND_SINGLE, KIND_WUBI86, OP_TOMBSTONE, REPORT_SAMPLE_LIMIT, SLOT_COUNT,
    SNAPSHOT_FILE, USER_FLAG_AUTO_CODED, USER_FLAG_AUTO_PHRASE, USER_FLAG_IMPORTED,
    USER_FLAG_MANUAL, USER_FLAG_PINYIN_LEARN, USER_FLAG_PINYIN_ONLY,
};

const HELP: &str = "\
用法:
  ppwb-convert import [<file>] [--input <file>] [--format auto|text|user]
                      [--user-dir <dir>] [--report <file>] [--now <unix秒>]
                      [--no-comments] [--no-auto-code] [--dry-run] [--quiet]
  ppwb-convert export [--user-dir <dir> | --dict <file.ppwb>] [--format text]
                      [--encoding utf8|utf8bom|utf16le|utf16be] -o <file> [--quiet]
  ppwb-convert build <ppwb|pppy|all> [--data-dir <dir>] [-o <file> | --out-dir <dir>] [--quiet]
  ppwb-convert verify <file> [--kind auto|ppwb|pppy|user|report] [--quiet]
  ppwb-convert verify --user-dir <dir> [--kind user] [--quiet]
  ppwb-convert report [--user-dir <dir> | --dict <file.ppwb> | --pppy <file.pppy> | --import-report <file>]
                      [--quiet]
  ppwb-convert help [<子命令>]
  ppwb-convert <子命令> --help

子命令:
  import   导入通用文本词库（auto/text/user）到用户词库并写 import-report.json
  export   导出用户词库或 ppwb 为 词\\t编码\\t权重 文本（无码用户词编码列写 -）
  build    由 data/wubi86 构建 ppwb、由 data/pinyin 构建 pppy（all 同时产出到 --out-dir）
  verify   只读校验 ppwb / pppy / 用户词库目录 / import-report.json（损坏返回退出码 1）
  report   只读汇总用户词库 / ppwb / pppy / 导入报告

退出码:
  0 成功   1 运行/解析/校验/IO 失败   2 用法错误

说明:
  import 缺省用户目录 %APPDATA%\\PengPaiWubi\\user；缺省报告 <user-dir>\\import-report.json
  （--dry-run 且未给 --report 时不写报告）；文本编码自动识别 UTF-8 / UTF-16 BOM / GB18030；
  export 缺省 --encoding utf8bom；
  build all --out-dir <dir> 产出 <dir>\\base_wubi86.ppwb 与 <dir>\\base_pinyin.pppy；
  子命令帮助：ppwb-convert help <子命令>（或 ppwb-convert <子命令> --help）。
";

const HELP_IMPORT: &str = "\
用法: ppwb-convert import [<file>] [--input <file>] [--format auto|text|user]
                          [--user-dir <dir>] [--report <file>] [--now <unix秒>]
                          [--no-comments] [--no-auto-code] [--dry-run] [--quiet]

导入通用文本词库到用户词库（合并去重），并写 import-report.json。
  <file> / --input <file>   输入文件（位置参数与 --input 二选一）
  --format auto|text|user  auto/text/user 均按通用文本解析（保留 auto 便于兼容脚本）
  --user-dir <dir>          用户词库目录（缺省 %APPDATA%\\PengPaiWubi\\user）
  --report <file>           报告路径（缺省 <user-dir>\\import-report.json；--dry-run 且未给时不写）
  --now <unix秒>            写日志/快照使用的时间（缺省当前时间）
  --no-comments             不跳过 # 注释行（当普通数据解析）
  --no-auto-code            无码/非法码词条不自动编码（直接丢弃）
  --dry-run                 只解析与统计，不打开/写入用户词库、不写缺省报告
  --quiet                   仅输出 [ok] 汇总行

文本列序（自动识别）：编码 词 [权重] / 词 编码 [权重] / 仅词条（自动编码）。
文本编码：UTF-8 BOM、UTF-16LE BOM、UTF-16BE BOM、UTF-8、GB18030。
退出码：0 成功；1 读取/解析/写入失败；2 用法错误。
";

const HELP_EXPORT: &str = "\
用法: ppwb-convert export [--user-dir <dir> | --dict <file.ppwb>] [--format text]
                          [--encoding utf8|utf8bom|utf16le|utf16be] -o <file> [--quiet]

导出用户词库（缺省）或 ppwb 为文本 词\\t编码\\t权重（每行一条，按文本 UTF-16 码序→编码排序）。
  --user-dir <dir>          导出用户词库 active 词条（缺省 %APPDATA%\\PengPaiWubi\\user；无码写 -）
  --dict <file.ppwb>        导出 ppwb 全部条目（原始权重）
  --format text             仅支持 text
  --encoding <enc>          输出编码（缺省 utf8bom；支持 utf8|utf8bom|utf16le|utf16be）
  -o / --output <file>      输出文件（原子替换写）
  --quiet                   保留开关（当前仅输出 [ok] 汇总行）
退出码：0 成功；1 读取/解析/写入失败；2 用法错误。
";

const HELP_BUILD: &str = "\
用法: ppwb-convert build <ppwb|pppy|all> [--data-dir <dir>] [-o <file> | --out-dir <dir>] [--quiet]

由数据表构建内置词库文件（确定性输出，原子写）：
  ppwb   data/wubi86/{roots,chars,jian1,jian2,jian3}.tsv → <out>.ppwb（74,602 条：chars + jian1-3）
  pppy   data/pinyin/{syllables,pinyin_chars,pinyin_words}.tsv → <out>.pppy（全拼+简拼+单字键）
  all    同时构建两份到 --out-dir：base_wubi86.ppwb 与 base_pinyin.pppy
  --data-dir <dir>          data 根（含 wubi86/ 与 pinyin/）或对应表目录；缺省 ./data 或仓库 data/
  -o / --out <file>         单 kind 输出文件（与 --out-dir 二选一）
  --out-dir <dir>           输出目录（单 kind 使用缺省文件名；all 必需）
  --quiet                   不输出 [info] 行
退出码：0 成功；1 数据/构建/写入失败；2 用法错误。
";

const HELP_VERIFY: &str = "\
用法: ppwb-convert verify <file> [--kind auto|ppwb|pppy|user|report] [--quiet]
  ppwb-convert verify --user-dir <dir> [--kind user] [--quiet]

只读校验（不修改/不创建任何文件；损坏返回退出码 1 并在 stderr 给出 [fail] 原因）：
  <file>                    ppwb / pppy / import-report.json 文件，或用户词库目录
  --user-dir <dir>          用户词库目录（等价 verify <dir>）
  --kind auto|ppwb|pppy|user|report
                            auto 按目录 / 魔数 PPWB/PPPY / JSON 对象识别（缺省 auto）
  --quiet                   仅输出 [ok] 汇总行
校验内容：
  ppwb/pppy  全量结构、对齐、CRC32C、排序与边界（等价 validate_*）
  user       user.ppjb Header/记录 CRC/尾部、user.ppwb 结构/CRC/meta；同 revision 时交叉核对
             active/tombstones/条目数；user.ppjb 存在脏尾判失败
  report     schema=1、source/layout 合法、17 项计数齐全非负、valid≤read、样本字段类型与上限
退出码：0 通过；1 校验/读取失败；2 用法错误。
";

const HELP_REPORT: &str = "\
用法: ppwb-convert report [--user-dir <dir> | --dict <file.ppwb> | --pppy <file.pppy> | --import-report <file>]
                          [--quiet]

只读汇总（不修改文件；结构损坏返回退出码 1）：
  --user-dir <dir>          用户词库统计（缺省；active/tombstones/revision、flags 分布、权重、
                            日志与快照状态）——flags/权重需 user.ppjb 存在
  --dict <file.ppwb>        ppwb Header/分段/meta/build_id/CRC 汇总
  --pppy <file.pppy>        pppy Header/分段/meta/build_id/CRC 汇总
  --import-report <file>    import-report.json 摘要（source/计数/样本数）
  --quiet                   仅输出 [ok] 汇总行
退出码：0 成功；1 读取/解析失败；2 用法错误。
";

#[derive(Debug, PartialEq, Eq)]
enum CliErr {
    Usage(String),
    Runtime(String),
}

// ---------------------------------------------------------------------------
// 编码/解码（encoding_rs 仅在 EXE；不进入 DLL）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct DecodedText {
    text: String,
    encoding: &'static str,
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> Result<String, String> {
    if !bytes.len().is_multiple_of(2) {
        return Err(format!("UTF-16 字节数为奇数: {}", bytes.len()));
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.as_chunks::<2>().0 {
        units.push(if big_endian {
            u16::from_be_bytes(*chunk)
        } else {
            u16::from_le_bytes(*chunk)
        });
    }
    String::from_utf16(&units).map_err(|_| "UTF-16 含非法代理对".to_string())
}

fn decode_text_bytes(bytes: &[u8]) -> Result<DecodedText, String> {
    if let Some(body) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let s = std::str::from_utf8(body).map_err(|e| format!("UTF-8 (BOM) 解码失败: {e}"))?;
        let text = s.strip_prefix('\u{feff}').unwrap_or(s);
        return Ok(DecodedText {
            text: text.to_string(),
            encoding: "utf-8-bom",
        });
    }
    if let Some(body) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let text = decode_utf16(body, false)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        return Ok(DecodedText {
            text: text.to_string(),
            encoding: "utf-16le-bom",
        });
    }
    if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let text = decode_utf16(body, true)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        return Ok(DecodedText {
            text: text.to_string(),
            encoding: "utf-16be-bom",
        });
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        let text = s.strip_prefix('\u{feff}').unwrap_or(s);
        return Ok(DecodedText {
            text: text.to_string(),
            encoding: "utf-8",
        });
    }
    let (cow, _, had_errors) = encoding_rs::GB18030.decode(bytes);
    if !had_errors {
        let text = cow.strip_prefix('\u{feff}').unwrap_or(&cow);
        return Ok(DecodedText {
            text: text.to_string(),
            encoding: "gb18030",
        });
    }
    Err("无法识别文本编码（支持 UTF-8 / UTF-16 BOM / GB18030）".to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportEncoding {
    Utf8,
    Utf8Bom,
    Utf16LeBom,
    Utf16BeBom,
}

impl ExportEncoding {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "utf8" | "utf-8" => Ok(ExportEncoding::Utf8),
            "utf8bom" | "utf-8-bom" => Ok(ExportEncoding::Utf8Bom),
            "utf16le" | "utf-16le" => Ok(ExportEncoding::Utf16LeBom),
            "utf16be" | "utf-16be" => Ok(ExportEncoding::Utf16BeBom),
            other => Err(format!(
                "未知导出编码: {other}（支持 utf8|utf8bom|utf16le|utf16be）"
            )),
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            ExportEncoding::Utf8 => "utf8",
            ExportEncoding::Utf8Bom => "utf8bom",
            ExportEncoding::Utf16LeBom => "utf16le",
            ExportEncoding::Utf16BeBom => "utf16be",
        }
    }
}

fn encode_output(text: &str, enc: ExportEncoding) -> Vec<u8> {
    match enc {
        ExportEncoding::Utf8 => text.as_bytes().to_vec(),
        ExportEncoding::Utf8Bom => {
            let mut v = Vec::with_capacity(text.len() + 3);
            v.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            v.extend_from_slice(text.as_bytes());
            v
        }
        ExportEncoding::Utf16LeBom => {
            let mut v = Vec::with_capacity(text.len() * 2 + 2);
            v.extend_from_slice(&[0xFF, 0xFE]);
            for u in text.encode_utf16() {
                v.extend_from_slice(&u.to_le_bytes());
            }
            v
        }
        ExportEncoding::Utf16BeBom => {
            let mut v = Vec::with_capacity(text.len() * 2 + 2);
            v.extend_from_slice(&[0xFE, 0xFF]);
            for u in text.encode_utf16() {
                v.extend_from_slice(&u.to_be_bytes());
            }
            v
        }
    }
}

// ---------------------------------------------------------------------------
// 路径/工具
// ---------------------------------------------------------------------------

fn default_user_dir() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(a) if !a.is_empty() => PathBuf::from(a).join("PengPaiWubi").join("user"),
        _ => PathBuf::from("user"),
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
        }
    }
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    fs::write(&tmp, bytes).map_err(|e| format!("写入 {} 失败: {e}", tmp.display()))?;
    let mut last: Option<io::Error> = None;
    for attempt in 0..5u32 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
                );
                last = Some(e);
                if !retryable || attempt == 4 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    Err(format!(
        "替换 {} 失败: {}",
        path.display(),
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

// ---------------------------------------------------------------------------
// import
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct ImportArgs {
    input: PathBuf,
    format: String,
    user_dir: PathBuf,
    report: Option<PathBuf>,
    now: u64,
    allow_comments: bool,
    auto_code: bool,
    dry_run: bool,
    quiet: bool,
}

fn parse_import_args(args: &[String]) -> Result<ImportArgs, CliErr> {
    let mut input: Option<PathBuf> = None;
    let mut format = "auto".to_string();
    let mut user_dir: Option<PathBuf> = None;
    let mut report: Option<PathBuf> = None;
    let mut now: Option<u64> = None;
    let mut allow_comments = true;
    let mut auto_code = true;
    let mut dry_run = false;
    let mut quiet = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |i: &mut usize, name: &str| -> Result<String, CliErr> {
            let Some(v) = args.get(*i + 1) else {
                return Err(CliErr::Usage(format!("{name} 缺少参数")));
            };
            *i += 2;
            Ok(v.clone())
        };
        match a {
            "--input" | "-i" => {
                let v = next(&mut i, a)?;
                if input.is_some() {
                    return Err(CliErr::Usage("重复指定输入文件".to_string()));
                }
                input = Some(PathBuf::from(v));
            }
            "--format" => {
                let v = next(&mut i, "--format")?;
                match v.as_str() {
                    "auto" | "text" | "user" => format = v,
                    other => {
                        return Err(CliErr::Usage(format!(
                            "--format 须为 auto|text|user，实为 {other:?}"
                        )));
                    }
                }
            }
            "--user-dir" => {
                user_dir = Some(PathBuf::from(next(&mut i, "--user-dir")?));
            }
            "--report" => {
                report = Some(PathBuf::from(next(&mut i, "--report")?));
            }
            "--now" => {
                let v = next(&mut i, "--now")?;
                let n = v
                    .parse::<u64>()
                    .map_err(|_| CliErr::Usage(format!("--now 不是非负整数: {v}")))?;
                now = Some(n);
            }
            "--no-comments" => {
                allow_comments = false;
                i += 1;
            }
            "--no-auto-code" => {
                auto_code = false;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--quiet" | "-q" => {
                quiet = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(CliErr::Usage(format!("未知参数: {other}")));
            }
            other => {
                if input.is_some() {
                    return Err(CliErr::Usage(format!("多余的参数: {other}")));
                }
                input = Some(PathBuf::from(other));
                i += 1;
            }
        }
    }
    let Some(input) = input else {
        return Err(CliErr::Usage(
            "import 缺少输入文件（<file> 或 --input <file>）".to_string(),
        ));
    };
    Ok(ImportArgs {
        input,
        format,
        user_dir: user_dir.unwrap_or_else(default_user_dir),
        report,
        now: now.unwrap_or_else(unix_now),
        allow_comments,
        auto_code,
        dry_run,
        quiet,
    })
}

fn parse_doc_from_bytes(
    bytes: &[u8],
    format: &str,
    allow_comments: bool,
    auto_code: bool,
) -> Result<(ImportDoc, String, Option<String>), CliErr> {
    let opts = TextImportOptions {
        allow_comments,
        auto_code,
        default_weight: DEFAULT_IMPORT_WEIGHT,
    };
    let text_doc = || -> Result<(ImportDoc, String, Option<String>), CliErr> {
        let dec = decode_text_bytes(bytes).map_err(CliErr::Runtime)?;
        let doc = import_text(&dec.text, &opts);
        Ok((doc, "text".to_string(), Some(dec.encoding.to_string())))
    };
    match format {
        "auto" | "text" | "user" => text_doc(),
        other => Err(CliErr::Usage(format!("不支持的导入格式: {other}"))),
    }
}

fn run_import(args: &ImportArgs) -> Result<String, CliErr> {
    let bytes = read_file_limited(&args.input, MAX_INPUT_FILE_BYTES)
        .map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", args.input.display())))?;
    let input_name = args
        .input
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| args.input.display().to_string());
    let (doc, source_label, encoding_label) =
        parse_doc_from_bytes(&bytes, &args.format, args.allow_comments, args.auto_code)?;
    let apply = if args.dry_run {
        ApplyStats::default()
    } else {
        let mut store = UserStore::open(&args.user_dir, args.now).map_err(|e| {
            CliErr::Runtime(format!(
                "打开用户词库 {} 失败: {e}",
                args.user_dir.display()
            ))
        })?;
        let a = apply_to_store(&mut store, &doc.entries, args.now, false)
            .map_err(|e| CliErr::Runtime(format!("写入用户词库失败: {e}")))?;
        store
            .flush(args.now)
            .map_err(|e| CliErr::Runtime(format!("刷新用户词库失败: {e}")))?;
        a
    };
    let report = ImportReport::from_doc(
        &doc,
        ReportContext {
            source: source_label.clone(),
            input: input_name,
            encoding: encoding_label.clone(),
            dry_run: args.dry_run,
        },
        apply.clone(),
    );
    let report_path: Option<PathBuf> = match &args.report {
        Some(p) => Some(p.clone()),
        None if !args.dry_run => Some(args.user_dir.join("import-report.json")),
        None => None,
    };
    if let Some(rp) = &report_path {
        write_file_atomic(rp, report.to_json().as_bytes()).map_err(CliErr::Runtime)?;
    }
    let mut out = String::new();
    if !args.quiet {
        let _ = writeln!(
            out,
            "# ppwb-convert import file={} format={} source={} encoding={} layout={}",
            args.input.display(),
            args.format,
            source_label,
            encoding_label.as_deref().unwrap_or("-"),
            doc.layout.map(|l| l.as_str()).unwrap_or("-")
        );
    }
    let st = &doc.stats;
    let _ = writeln!(
        out,
        "[ok] read={} valid={} added={} updated={} unchanged={} invalid_code={} invalid_word={} invalid_fields={} too_long={} invalid_weight={} duplicates_merged={} auto_coded={} auto_code_failed={}{}",
        st.read,
        st.valid,
        apply.added,
        apply.updated,
        apply.unchanged,
        st.invalid_code,
        st.invalid_word,
        st.invalid_fields,
        st.too_long,
        st.invalid_weight,
        st.duplicates_merged,
        st.auto_coded,
        st.auto_code_failed,
        if args.dry_run { " dry_run=true" } else { "" }
    );
    if !args.quiet {
        for (i, s) in report.samples.iter().take(5).enumerate() {
            let _ = writeln!(
                out,
                "sample[{}] {}\t{}\t{}",
                i + 1,
                s.text,
                s.code,
                s.weight
            );
        }
        match &report_path {
            Some(rp) => {
                let _ = writeln!(out, "[ok] report={}", rp.display());
            }
            None => {
                let _ = writeln!(out, "[ok] report=(dry-run 未写)");
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// export
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportArgs {
    user_dir: Option<PathBuf>,
    dict: Option<PathBuf>,
    out: PathBuf,
    encoding: ExportEncoding,
    quiet: bool,
}

fn parse_export_args(args: &[String]) -> Result<ExportArgs, CliErr> {
    let mut user_dir: Option<PathBuf> = None;
    let mut dict: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut encoding = ExportEncoding::Utf8Bom;
    let mut quiet = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |i: &mut usize, name: &str| -> Result<String, CliErr> {
            let Some(v) = args.get(*i + 1) else {
                return Err(CliErr::Usage(format!("{name} 缺少参数")));
            };
            *i += 2;
            Ok(v.clone())
        };
        match a {
            "--user-dir" => user_dir = Some(PathBuf::from(next(&mut i, "--user-dir")?)),
            "--dict" => dict = Some(PathBuf::from(next(&mut i, "--dict")?)),
            "-o" | "--output" => out = Some(PathBuf::from(next(&mut i, a)?)),
            "--format" => {
                let v = next(&mut i, "--format")?;
                if v != "text" {
                    return Err(CliErr::Usage(format!("--format 仅支持 text（实为 {v:?}）")));
                }
            }
            "--encoding" => {
                let v = next(&mut i, "--encoding")?;
                encoding = ExportEncoding::parse(&v).map_err(CliErr::Usage)?;
            }
            "--quiet" | "-q" => {
                quiet = true;
                i += 1;
            }
            other => return Err(CliErr::Usage(format!("未知参数: {other}"))),
        }
    }
    let Some(out) = out else {
        return Err(CliErr::Usage("export 缺少 -o <file>".to_string()));
    };
    if user_dir.is_some() && dict.is_some() {
        return Err(CliErr::Usage(
            "--user-dir 与 --dict 不能同时指定".to_string(),
        ));
    }
    Ok(ExportArgs {
        user_dir,
        dict,
        out,
        encoding,
        quiet,
    })
}

fn run_export(args: &ExportArgs) -> Result<String, CliErr> {
    let (rows, source_label) = if let Some(dict_path) = &args.dict {
        let dict = PpwbDict::open(dict_path)
            .map_err(|e| CliErr::Runtime(format!("打开 {} 失败: {e}", dict_path.display())))?;
        (export_ppwb_rows(&dict), "ppwb")
    } else {
        let dir = args.user_dir.clone().unwrap_or_else(default_user_dir);
        // L-07：只读导出不得因 UserStore::open 的默认建目录副作用而在不存在目录上“成功导出 0 行”。
        if !dir.is_dir() {
            return Err(CliErr::Runtime(format!(
                "用户词库目录不存在: {}（请检查 --user-dir；不会自动创建）",
                dir.display()
            )));
        }
        let store = UserStore::open(&dir, unix_now())
            .map_err(|e| CliErr::Runtime(format!("打开用户词库 {} 失败: {e}", dir.display())))?;
        (export_user_rows(&store), "user")
    };
    let text = export_text(&rows);
    let bytes = encode_output(&text, args.encoding);
    write_file_atomic(&args.out, &bytes).map_err(CliErr::Runtime)?;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "[ok] export source={} rows={} encoding={} bytes={} out={}",
        source_label,
        rows.len(),
        args.encoding.as_str(),
        bytes.len(),
        args.out.display()
    );
    let _ = args.quiet; // 当前仅一行汇总；保留开关供后续详细输出
    Ok(out)
}

// ---------------------------------------------------------------------------
// 公共参数辅助
// ---------------------------------------------------------------------------

fn next_value(args: &[String], i: &mut usize, name: &str) -> Result<String, CliErr> {
    let Some(v) = args.get(*i + 1) else {
        return Err(CliErr::Usage(format!("{name} 缺少参数")));
    };
    *i += 2;
    Ok(v.clone())
}

// ---------------------------------------------------------------------------
// build
// ---------------------------------------------------------------------------

fn default_data_dir() -> PathBuf {
    let cwd = PathBuf::from("data");
    if cwd.is_dir() {
        cwd
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
    }
}

fn resolve_table_dir(base: &Path, marker: &str, sub: &str) -> Result<PathBuf, String> {
    if base.join(marker).is_file() {
        return Ok(base.to_path_buf());
    }
    let nested = base.join(sub);
    if nested.join(marker).is_file() {
        return Ok(nested);
    }
    Err(format!(
        "找不到 {sub} 表目录：{}（需含 {marker} 或 {sub}/{marker}）",
        base.display()
    ))
}

fn read_table(dir: &Path, name: &str) -> Result<String, CliErr> {
    let p = dir.join(name);
    let s = fs::read_to_string(&p)
        .map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", p.display())))?;
    Ok(match s.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => s,
    })
}

fn build_ppwb(dir: &Path) -> Result<PpwbBuilt, CliErr> {
    let roots = read_table(dir, ROOTS_FILE)?;
    let chars = read_table(dir, CHARS_FILE)?;
    let jian1 = read_table(dir, JIAN1_FILE)?;
    let jian2 = read_table(dir, JIAN2_FILE)?;
    let jian3 = read_table(dir, JIAN3_FILE)?;
    let tables = Wubi86Tables::parse(&roots, &chars, &jian1, &jian2, &jian3)
        .map_err(|e| CliErr::Runtime(format!("data/wubi86 表校验失败: {}", e.join("; "))))?;
    let _stats: Wubi86Stats = tables
        .validate()
        .map_err(|e| CliErr::Runtime(format!("data/wubi86 表校验失败: {}", e.join("; "))))?;
    let mut b = PpwbBuilder::new();
    b.set_meta(
        "source",
        "rime/rime-wubi wubi86.dict.yaml rev 3c3ae84 (v0.7)",
    )
    .map_err(|e| CliErr::Runtime(format!("ppwb meta 设置失败（source）: {e}")))?;
    b.set_meta("source_license", "LGPL-3.0-only")
        .map_err(|e| CliErr::Runtime(format!("ppwb meta 设置失败（source_license）: {e}")))?;
    b.set_meta(
        "built_by",
        concat!("ppwb-convert ", env!("CARGO_PKG_VERSION")),
    )
    .map_err(|e| CliErr::Runtime(format!("ppwb meta 设置失败（built_by）: {e}")))?;
    b.set_meta(
        "notes",
        "wubi86 single chars (chars.tsv, flags=0) + jian1-3 (flags=JIAN); see data/LICENSES/rime-wubi.md",
    )
    .map_err(|e| CliErr::Runtime(format!("ppwb meta 设置失败（notes）: {e}")))?;
    let mut buf = [0u8; 4];
    for e in &tables.chars {
        let text = e.ch.encode_utf8(&mut buf);
        b.add(&e.code, text, e.weight, 0)
            .map_err(|err| CliErr::Runtime(format!("ppwb 添加单字失败: {err}")))?;
    }
    for list in [&tables.jian1, &tables.jian2, &tables.jian3] {
        for e in list {
            let text = e.ch.encode_utf8(&mut buf);
            b.add(&e.code, text, e.weight, ENTRY_FLAG_JIAN)
                .map_err(|err| CliErr::Runtime(format!("ppwb 添加简码失败: {err}")))?;
        }
    }
    b.build()
        .map_err(|e| CliErr::Runtime(format!("ppwb 构建失败: {e}")))
}

fn build_pppy(dir: &Path) -> Result<PppyBuilt, CliErr> {
    let syll_txt = read_table(dir, SYLLABLES_FILE)?;
    let chars_txt = read_table(dir, PINYIN_CHARS_FILE)?;
    let words_txt = read_table(dir, PINYIN_WORDS_FILE)?;
    let syll = SyllableTable::parse(&syll_txt)
        .map_err(|e| CliErr::Runtime(format!("音节表解析失败: {}", e.join("; "))))?;
    let chars = PinyinChars::parse(&chars_txt)
        .map_err(|e| CliErr::Runtime(format!("单字拼音表解析失败: {}", e.join("; "))))?;
    let words = PinyinWords::parse(&words_txt)
        .map_err(|e| CliErr::Runtime(format!("拼音词表解析失败: {}", e.join("; "))))?;
    syll.validate()
        .map_err(|e| CliErr::Runtime(format!("音节表校验失败: {}", e.join("; "))))?;
    chars
        .validate(&syll)
        .map_err(|e| CliErr::Runtime(format!("单字拼音表校验失败: {}", e.join("; "))))?;
    words
        .validate(&syll)
        .map_err(|e| CliErr::Runtime(format!("拼音词表校验失败: {}", e.join("; "))))?;
    let mut b = PppyBuilder::new();
    b.set_meta(
        "source",
        "rime/rime-pinyin-simp pinyin_simp.dict.yaml rev 615f873 (v0.1) + mozillazg/pinyin-data pinyin.txt rev 5294a27 (v0.16.2)",
    )
    .map_err(|e| CliErr::Runtime(format!("pppy meta 设置失败（source）: {e}")))?;
    b.set_meta("source_license", "Apache-2.0 AND MIT")
        .map_err(|e| CliErr::Runtime(format!("pppy meta 设置失败（source_license）: {e}")))?;
    b.set_meta(
        "built_by",
        concat!("ppwb-convert ", env!("CARGO_PKG_VERSION")),
    )
    .map_err(|e| CliErr::Runtime(format!("pppy meta 设置失败（built_by）: {e}")))?;
    b.set_meta(
        "notes",
        "words -> full key (kind=1) + initial key (kind=2), chars -> single syllable (kind=3); see data/LICENSES/pinyin-simp.md,pinyin-data.md",
    )
    .map_err(|e| CliErr::Runtime(format!("pppy meta 设置失败（notes）: {e}")))?;
    for row in &words.rows {
        let full = row.full_key();
        let initial = row.initial_key();
        b.add(KIND_FULL, &full, &row.word, row.weight, ENTRY_FLAG_WORD)
            .map_err(|e| CliErr::Runtime(format!("pppy 添加全拼失败: {e}")))?;
        b.add(
            KIND_INITIAL,
            &initial,
            &row.word,
            row.weight,
            ENTRY_FLAG_WORD,
        )
        .map_err(|e| CliErr::Runtime(format!("pppy 添加简拼失败: {e}")))?;
    }
    let mut buf = [0u8; 4];
    for row in &chars.rows {
        let text = row.ch.encode_utf8(&mut buf);
        b.add(KIND_SINGLE, &row.pinyin, text, row.weight, ENTRY_FLAG_CHAR)
            .map_err(|e| CliErr::Runtime(format!("pppy 添加单字失败: {e}")))?;
    }
    b.build()
        .map_err(|e| CliErr::Runtime(format!("pppy 构建失败: {e}")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BuildArgs {
    kind: String,
    data_dir: PathBuf,
    out: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    quiet: bool,
}

fn parse_build_args(args: &[String]) -> Result<BuildArgs, CliErr> {
    let mut kind: Option<String> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut quiet = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--data-dir" => {
                data_dir = Some(PathBuf::from(next_value(args, &mut i, "--data-dir")?));
            }
            "-o" | "--out" => {
                out = Some(PathBuf::from(next_value(args, &mut i, a)?));
            }
            "--out-dir" => {
                out_dir = Some(PathBuf::from(next_value(args, &mut i, "--out-dir")?));
            }
            "--quiet" | "-q" => {
                quiet = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(CliErr::Usage(format!("未知参数: {other}")));
            }
            other => {
                if kind.is_some() {
                    return Err(CliErr::Usage(format!("多余的参数: {other}")));
                }
                kind = Some(other.to_string());
                i += 1;
            }
        }
    }
    let Some(kind) = kind else {
        return Err(CliErr::Usage("build 缺少类型（ppwb|pppy|all）".to_string()));
    };
    if !matches!(kind.as_str(), "ppwb" | "pppy" | "all") {
        return Err(CliErr::Usage(format!(
            "build 类型须为 ppwb|pppy|all，实为 {kind:?}"
        )));
    }
    if out.is_some() && out_dir.is_some() {
        return Err(CliErr::Usage(
            "-o/--out 与 --out-dir 不能同时指定".to_string(),
        ));
    }
    if kind == "all" {
        if out.is_some() {
            return Err(CliErr::Usage(
                "build all 不接受 -o <file>，请用 --out-dir <dir>（产出 base_wubi86.ppwb 与 base_pinyin.pppy）"
                    .to_string(),
            ));
        }
        if out_dir.is_none() {
            return Err(CliErr::Usage("build all 缺少 --out-dir <dir>".to_string()));
        }
    } else if out.is_none() && out_dir.is_none() {
        return Err(CliErr::Usage(format!(
            "build {kind} 缺少 -o <file> 或 --out-dir <dir>"
        )));
    }
    Ok(BuildArgs {
        kind,
        data_dir: data_dir.unwrap_or_else(default_data_dir),
        out,
        out_dir,
        quiet,
    })
}

fn run_build(args: &BuildArgs) -> Result<String, CliErr> {
    let mut out = String::new();
    if !args.quiet {
        let _ = writeln!(
            out,
            "[info] build kind={} data={}",
            args.kind,
            args.data_dir.display()
        );
    }
    let single_out = |name: &str| -> Result<PathBuf, CliErr> {
        if let Some(p) = &args.out {
            return Ok(p.clone());
        }
        if let Some(d) = &args.out_dir {
            return Ok(d.join(name));
        }
        Err(CliErr::Usage(
            "缺少 -o <file> 或 --out-dir <dir>".to_string(),
        ))
    };
    let ppwb_path = match args.kind.as_str() {
        "ppwb" => Some(single_out("base_wubi86.ppwb")?),
        "all" => {
            let d = args
                .out_dir
                .as_ref()
                .ok_or_else(|| CliErr::Usage("build all 缺少 --out-dir <dir>".to_string()))?;
            Some(d.join("base_wubi86.ppwb"))
        }
        _ => None,
    };
    let pppy_path = match args.kind.as_str() {
        "pppy" => Some(single_out("base_pinyin.pppy")?),
        "all" => {
            let d = args
                .out_dir
                .as_ref()
                .ok_or_else(|| CliErr::Usage("build all 缺少 --out-dir <dir>".to_string()))?;
            Some(d.join("base_pinyin.pppy"))
        }
        _ => None,
    };
    if let Some(path) = ppwb_path {
        let dir =
            resolve_table_dir(&args.data_dir, CHARS_FILE, "wubi86").map_err(CliErr::Runtime)?;
        let built = build_ppwb(&dir)?;
        write_file_atomic(&path, &built.bytes).map_err(CliErr::Runtime)?;
        let st = &built.stats;
        let _ = writeln!(
            out,
            "[ok] build ppwb entries={} merged_dup={} unique_strings={} strings_bytes={} meta_bytes={} flags=0x{:X} build_id=0x{:016X} crc32c=0x{:08X} file_bytes={} out={}",
            st.entry_count,
            st.duplicates_merged,
            st.unique_strings,
            st.strings_bytes,
            st.meta_bytes,
            st.header_flags,
            st.build_id,
            st.payload_crc32c,
            st.file_bytes,
            path.display()
        );
    }
    if let Some(path) = pppy_path {
        let dir =
            resolve_table_dir(&args.data_dir, SYLLABLES_FILE, "pinyin").map_err(CliErr::Runtime)?;
        let built = build_pppy(&dir)?;
        write_file_atomic(&path, &built.bytes).map_err(CliErr::Runtime)?;
        let st = &built.stats;
        let _ = writeln!(
            out,
            "[ok] build pppy entries={} keys={} merged_dup={} unique_strings={} strings_bytes={} keypool_bytes={} meta_bytes={} build_id=0x{:016X} crc32c=0x{:08X} file_bytes={} out={}",
            st.entry_count,
            st.key_count,
            st.duplicates_merged,
            st.unique_strings,
            st.strings_bytes,
            st.keypool_bytes,
            st.meta_bytes,
            st.build_id,
            st.payload_crc32c,
            st.file_bytes,
            path.display()
        );
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// verify / report：ppwb / pppy
// ---------------------------------------------------------------------------

fn verify_ppwb(path: &Path, quiet: bool) -> Result<String, CliErr> {
    let bytes = fs::read(path)
        .map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", path.display())))?;
    let view = PpwbView::parse(&bytes)
        .map_err(|e| CliErr::Runtime(format!("ppwb 校验失败（{}）: {e}", path.display())))?;
    let h = view.header();
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(out, "ppwb: {}", path.display());
        let _ = writeln!(
            out,
            "version: {}.{} kind={} flags=0x{:X}",
            h.major, h.minor, h.kind, h.flags
        );
        let _ = writeln!(
            out,
            "layout: starts@0x{:X} topk@0x{:X}({}x{}) entries@0x{:X} strings@0x{:X}({} B) meta@0x{:X}({} B)",
            h.starts_off, h.topk_off, h.topk_rows, h.topk_k, h.entries_off, h.strings_off,
            h.strings_bytes, h.meta_off, h.meta_bytes
        );
        let _ = writeln!(
            out,
            "build_id: 0x{:016X} payload_crc32c: 0x{:08X}",
            h.build_id, h.payload_crc32c
        );
        let _ = writeln!(out, "meta:");
        for line in view.meta().lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
    let _ = writeln!(
        out,
        "[ok] verify ppwb file={} version={}.{} kind={} entries={} slots={} build_id=0x{:016X} crc32c=0x{:08X} bytes={}",
        path.display(),
        h.major,
        h.minor,
        h.kind,
        h.entry_count,
        h.slot_count,
        h.build_id,
        h.payload_crc32c,
        bytes.len()
    );
    Ok(out)
}

fn verify_pppy(path: &Path, quiet: bool) -> Result<String, CliErr> {
    let bytes = fs::read(path)
        .map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", path.display())))?;
    let view = PppyView::parse(&bytes)
        .map_err(|e| CliErr::Runtime(format!("pppy 校验失败（{}）: {e}", path.display())))?;
    let h = view.header();
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(out, "pppy: {}", path.display());
        let _ = writeln!(out, "version: {}.{}", h.major, h.minor);
        let _ = writeln!(
            out,
            "layout: keys@0x{:X} entries@0x{:X} keypool@0x{:X}({} B) strings@0x{:X}({} B) meta@0x{:X}({} B)",
            h.keys_off, h.entries_off, h.keypool_off, h.keypool_bytes, h.strings_off,
            h.strings_bytes, h.meta_off, h.meta_bytes
        );
        let _ = writeln!(
            out,
            "build_id: 0x{:016X} payload_crc32c: 0x{:08X}",
            h.build_id, h.payload_crc32c
        );
        let _ = writeln!(out, "meta:");
        for line in view.meta().lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
    let _ = writeln!(
        out,
        "[ok] verify pppy file={} version={}.{} entries={} keys={} build_id=0x{:016X} crc32c=0x{:08X} bytes={}",
        path.display(),
        h.major,
        h.minor,
        h.entry_count,
        h.key_count,
        h.build_id,
        h.payload_crc32c,
        bytes.len()
    );
    Ok(out)
}

fn report_ppwb(path: &Path, quiet: bool) -> Result<String, CliErr> {
    let bytes = fs::read(path)
        .map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", path.display())))?;
    let view = PpwbView::parse(&bytes)
        .map_err(|e| CliErr::Runtime(format!("ppwb 读取/校验失败（{}）: {e}", path.display())))?;
    let h = view.header();
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(
            out,
            "[info] ppwb file={} version={}.{} kind={} flags=0x{:X}",
            path.display(),
            h.major,
            h.minor,
            h.kind,
            h.flags
        );
        let _ = writeln!(
            out,
            "[info] layout entries={} slots={} starts_off=0x{:X} topk_off=0x{:X}({}x{}) entries_off=0x{:X} strings_off=0x{:X} strings_bytes={} meta_off=0x{:X} meta_bytes={}",
            h.entry_count, h.slot_count, h.starts_off, h.topk_off, h.topk_rows, h.topk_k,
            h.entries_off, h.strings_off, h.strings_bytes, h.meta_off, h.meta_bytes
        );
        let _ = writeln!(
            out,
            "[info] build_id=0x{:016X} crc32c=0x{:08X} bytes={}",
            h.build_id,
            h.payload_crc32c,
            bytes.len()
        );
        for line in view.meta().lines() {
            let _ = writeln!(out, "[info] meta {line}");
        }
    }
    let _ = writeln!(
        out,
        "[ok] report ppwb file={} entries={} build_id=0x{:016X} crc32c=0x{:08X} bytes={}",
        path.display(),
        h.entry_count,
        h.build_id,
        h.payload_crc32c,
        bytes.len()
    );
    Ok(out)
}

fn report_pppy(path: &Path, quiet: bool) -> Result<String, CliErr> {
    let bytes = fs::read(path)
        .map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", path.display())))?;
    let view = PppyView::parse(&bytes)
        .map_err(|e| CliErr::Runtime(format!("pppy 读取/校验失败（{}）: {e}", path.display())))?;
    let h = view.header();
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(
            out,
            "[info] pppy file={} version={}.{} entries={} keys={}",
            path.display(),
            h.major,
            h.minor,
            h.entry_count,
            h.key_count
        );
        let _ = writeln!(
            out,
            "[info] layout keys_off=0x{:X} entries_off=0x{:X} keypool_off=0x{:X} keypool_bytes={} strings_off=0x{:X} strings_bytes={} meta_off=0x{:X} meta_bytes={}",
            h.keys_off, h.entries_off, h.keypool_off, h.keypool_bytes, h.strings_off,
            h.strings_bytes, h.meta_off, h.meta_bytes
        );
        let _ = writeln!(
            out,
            "[info] build_id=0x{:016X} crc32c=0x{:08X} bytes={}",
            h.build_id,
            h.payload_crc32c,
            bytes.len()
        );
        for line in view.meta().lines() {
            let _ = writeln!(out, "[info] meta {line}");
        }
    }
    let _ = writeln!(
        out,
        "[ok] report pppy file={} entries={} keys={} build_id=0x{:016X} crc32c=0x{:08X} bytes={}",
        path.display(),
        h.entry_count,
        h.key_count,
        h.build_id,
        h.payload_crc32c,
        bytes.len()
    );
    Ok(out)
}

// ---------------------------------------------------------------------------
// verify / report：用户词库目录（只读）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct JournalReplay {
    records: usize,
    max_seq: u64,
    active: usize,
    tombstones: usize,
    flags: [u64; 6],
    max_weight: u32,
    total_weight: u64,
    distinct_texts: usize,
    active_with_code: usize,
    snapshot_rows: HashMap<(String, String), (u32, u16, u32)>,
}

#[derive(Debug, Clone)]
struct JournalInfo {
    replay: JournalReplay,
    valid_len: usize,
    tail_bytes: usize,
}

#[derive(Debug, Clone)]
struct SnapshotInfo {
    entry_count: u32,
    build_id: u64,
    crc32c: u32,
    bytes: usize,
    revision: u64,
    active: u32,
    tombstones: u32,
    built_by: String,
    rows: HashMap<(String, String), (u32, u16, u32)>,
}

#[derive(Debug, Clone)]
struct UserInspect {
    dir: PathBuf,
    journal: Option<JournalInfo>,
    snapshot: Option<SnapshotInfo>,
}

fn replay_journal(parsed: &ParsedJournal) -> JournalReplay {
    let mut latest: HashMap<(&str, &str), &JournalRecord> = HashMap::new();
    for r in &parsed.records {
        let key = (r.text.as_str(), r.wubi_code.as_str());
        match latest.get(&key) {
            Some(prev) if (r.updated_at, r.seq) <= (prev.updated_at, prev.seq) => {}
            _ => {
                latest.insert(key, r);
            }
        }
    }
    let mut rep = JournalReplay {
        records: parsed.records.len(),
        max_seq: parsed.records.iter().map(|r| r.seq).max().unwrap_or(0),
        ..Default::default()
    };
    let mut texts: HashSet<&str> = HashSet::new();
    for r in latest.values() {
        if r.op == OP_TOMBSTONE {
            rep.tombstones += 1;
            continue;
        }
        rep.active += 1;
        if r.flags & USER_FLAG_MANUAL != 0 {
            rep.flags[0] += 1;
        }
        if r.flags & USER_FLAG_AUTO_PHRASE != 0 {
            rep.flags[1] += 1;
        }
        if r.flags & USER_FLAG_PINYIN_LEARN != 0 {
            rep.flags[2] += 1;
        }
        if r.flags & USER_FLAG_AUTO_CODED != 0 {
            rep.flags[3] += 1;
        }
        if r.flags & USER_FLAG_PINYIN_ONLY != 0 {
            rep.flags[4] += 1;
        }
        if r.flags & USER_FLAG_IMPORTED != 0 {
            rep.flags[5] += 1;
        }
        rep.max_weight = rep.max_weight.max(r.weight);
        rep.total_weight = rep.total_weight.saturating_add(u64::from(r.weight));
        texts.insert(r.text.as_str());
        if r.flags & USER_FLAG_PINYIN_ONLY == 0 && !r.wubi_code.is_empty() {
            rep.active_with_code += 1;
            let mut pf: u16 = 0;
            if r.text.chars().count() > 1 {
                pf |= ENTRY_FLAG_PHRASE;
            }
            if r.flags & USER_FLAG_AUTO_CODED != 0 {
                pf |= ENTRY_FLAG_AUTO;
            }
            rep.snapshot_rows.insert(
                (r.text.clone(), r.wubi_code.clone()),
                (r.weight, pf, r.updated_at as u32),
            );
        }
    }
    rep.distinct_texts = texts.len();
    rep
}

fn inspect_snapshot(path: &Path) -> Result<SnapshotInfo, String> {
    let bytes = fs::read(path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    let view = PpwbView::parse(&bytes).map_err(|e| format!("user.ppwb 校验失败: {e}"))?;
    let h = view.header();
    if h.kind != KIND_WUBI86 {
        return Err(format!(
            "user.ppwb kind={} 非法（应为 {KIND_WUBI86}）",
            h.kind
        ));
    }
    let mut meta = BTreeMap::new();
    for line in view.meta().lines() {
        if let Some((k, v)) = line.split_once('=') {
            meta.insert(k.to_string(), v.to_string());
        }
    }
    let get = |k: &str| -> Result<&str, String> {
        meta.get(k)
            .map(String::as_str)
            .ok_or_else(|| format!("user.ppwb meta 缺少 {k}"))
    };
    if get("source")? != "user" {
        return Err(format!("user.ppwb meta source 非法: {:?}", get("source")?));
    }
    if get("user.schema")? != "1" {
        return Err(format!(
            "user.ppwb meta user.schema 非法: {:?}",
            get("user.schema")?
        ));
    }
    let parse_num = |key: &str| -> Result<u64, String> {
        let v = get(key)?;
        v.parse::<u64>()
            .map_err(|_| format!("user.ppwb meta {key} 不是非负整数: {v:?}"))
    };
    let revision = parse_num("user.revision")?;
    let active_u64 = parse_num("user.active")?;
    let tomb_u64 = parse_num("user.tombstones")?;
    let active = u32::try_from(active_u64)
        .map_err(|_| format!("user.ppwb meta user.active 超出 u32: {active_u64}"))?;
    let tombstones = u32::try_from(tomb_u64)
        .map_err(|_| format!("user.ppwb meta user.tombstones 超出 u32: {tomb_u64}"))?;
    let entry_meta = parse_num("entry_count")?;
    if entry_meta != u64::from(h.entry_count) {
        return Err(format!(
            "user.ppwb meta entry_count={entry_meta} 与 header.entry_count={} 不符",
            h.entry_count
        ));
    }
    if active < h.entry_count {
        return Err(format!(
            "user.ppwb meta user.active={active} 小于快照条目数 {}",
            h.entry_count
        ));
    }
    let mut rows: HashMap<(String, String), (u32, u16, u32)> = HashMap::new();
    for slot in 0..SLOT_COUNT {
        let Some(range) = view.slot_range(slot) else {
            return Err(format!("user.ppwb 槽位 {slot} 区间越界"));
        };
        if range.is_empty() {
            continue;
        }
        let Some(code) = slot_code(slot) else {
            return Err(format!("user.ppwb 槽位 {slot} 无法解码为五笔码"));
        };
        for idx in range {
            let e = view
                .entry(idx)
                .ok_or_else(|| format!("user.ppwb 条目 {idx} 越界"))?;
            let text = view
                .entry_text(idx)
                .ok_or_else(|| format!("user.ppwb 条目 {idx} 文本无效"))?;
            rows.insert((text, code.clone()), (e.weight, e.flags, e.extra));
        }
    }
    if rows.len() != h.entry_count as usize {
        return Err(format!(
            "user.ppwb 条目数 {} 与 header.entry_count={} 不符",
            rows.len(),
            h.entry_count
        ));
    }
    Ok(SnapshotInfo {
        entry_count: h.entry_count,
        build_id: h.build_id,
        crc32c: h.payload_crc32c,
        bytes: bytes.len(),
        revision,
        active,
        tombstones,
        built_by: meta.get("built_by").cloned().unwrap_or_default(),
        rows,
    })
}

fn inspect_user_dir(dir: &Path) -> Result<UserInspect, String> {
    let md = fs::metadata(dir).map_err(|e| format!("无法访问用户目录 {}: {e}", dir.display()))?;
    if !md.is_dir() {
        return Err(format!("不是用户词库目录: {}", dir.display()));
    }
    let jb = dir.join(JOURNAL_FILE);
    let pw = dir.join(SNAPSHOT_FILE);
    let journal = if jb.is_file() {
        let bytes = fs::read(&jb).map_err(|e| format!("读取 {} 失败: {e}", jb.display()))?;
        let parsed = parse_journal(&bytes).map_err(|e| format!("user.ppjb 解析失败: {e}"))?;
        let replay = replay_journal(&parsed);
        Some(JournalInfo {
            replay,
            valid_len: parsed.valid_len,
            tail_bytes: parsed.tail_bytes,
        })
    } else {
        None
    };
    let snapshot = if pw.is_file() {
        Some(inspect_snapshot(&pw)?)
    } else {
        None
    };
    if journal.is_none() && snapshot.is_none() {
        return Err(format!(
            "用户词库不存在（未找到 {JOURNAL_FILE} 或 {SNAPSHOT_FILE}）: {}",
            dir.display()
        ));
    }
    Ok(UserInspect {
        dir: dir.to_path_buf(),
        journal,
        snapshot,
    })
}

fn verify_user(dir: &Path, quiet: bool) -> Result<String, CliErr> {
    let info = inspect_user_dir(dir).map_err(CliErr::Runtime)?;
    if let Some(j) = &info.journal {
        if j.tail_bytes > 0 {
            return Err(CliErr::Runtime(format!(
                "user.ppjb 尾部 {} 字节损坏/截断（有效前缀 {} 字节）",
                j.tail_bytes, j.valid_len
            )));
        }
    }
    if let (Some(j), Some(s)) = (&info.journal, &info.snapshot) {
        if s.revision == j.replay.max_seq {
            if u64::from(s.active) != j.replay.active as u64 {
                return Err(CliErr::Runtime(format!(
                    "user.ppwb meta user.active={} 与日志重放 active={} 不一致（revision={}）",
                    s.active, j.replay.active, s.revision
                )));
            }
            if u64::from(s.tombstones) != j.replay.tombstones as u64 {
                return Err(CliErr::Runtime(format!(
                    "user.ppwb meta user.tombstones={} 与日志重放 tombstones={} 不一致（revision={}）",
                    s.tombstones, j.replay.tombstones, s.revision
                )));
            }
            if s.entry_count as usize != j.replay.active_with_code {
                return Err(CliErr::Runtime(format!(
                    "user.ppwb 条目数 {} 与日志重放五笔活动词 {} 不一致（revision={}）",
                    s.entry_count, j.replay.active_with_code, s.revision
                )));
            }
            for ((text, code), exp) in &j.replay.snapshot_rows {
                match s.rows.get(&(text.clone(), code.clone())) {
                    None => {
                        return Err(CliErr::Runtime(format!(
                            "user.ppwb 缺少日志重放词条: text={text} code={code}（revision={}）",
                            s.revision
                        )));
                    }
                    Some(got) if got != exp => {
                        return Err(CliErr::Runtime(format!(
                            "user.ppwb 词条不一致: text={text} code={code} 快照(weight={},flags=0x{:X},extra={}) != 日志(weight={},flags=0x{:X},extra={})（revision={}）",
                            got.0, got.1, got.2, exp.0, exp.1, exp.2, s.revision
                        )));
                    }
                    _ => {}
                }
            }
            for (text, code) in s.rows.keys() {
                if !j
                    .replay
                    .snapshot_rows
                    .contains_key(&(text.clone(), code.clone()))
                {
                    return Err(CliErr::Runtime(format!(
                        "user.ppwb 多出日志中不存在的词条: text={text} code={code}（revision={}）",
                        s.revision
                    )));
                }
            }
        }
    }
    let (active, tombstones, revision) = if let Some(j) = &info.journal {
        (j.replay.active, j.replay.tombstones, j.replay.max_seq)
    } else if let Some(s) = &info.snapshot {
        (s.active as usize, s.tombstones as usize, s.revision)
    } else {
        return Err(CliErr::Runtime(format!(
            "用户词库不存在: {}",
            info.dir.display()
        )));
    };
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(out, "user: {}", info.dir.display());
        if let Some(j) = &info.journal {
            let _ = writeln!(
                out,
                "journal: records={} revision={} valid_len={} tail_bytes={} active={} tombstones={}",
                j.replay.records,
                j.replay.max_seq,
                j.valid_len,
                j.tail_bytes,
                j.replay.active,
                j.replay.tombstones
            );
        } else {
            let _ = writeln!(out, "journal: (缺少 {JOURNAL_FILE})");
        }
        if let Some(s) = &info.snapshot {
            let stale = info
                .journal
                .as_ref()
                .is_some_and(|j| j.replay.max_seq != s.revision);
            let _ = writeln!(
                out,
                "snapshot: entries={} revision={} active={} tombstones={} stale={} build_id=0x{:016X} crc32c=0x{:08X} bytes={}",
                s.entry_count,
                s.revision,
                s.active,
                s.tombstones,
                if stale { 1 } else { 0 },
                s.build_id,
                s.crc32c,
                s.bytes
            );
        } else {
            let _ = writeln!(out, "snapshot: (缺少 {SNAPSHOT_FILE})");
        }
    }
    let _ = writeln!(
        out,
        "[ok] verify user dir={} active={} tombstones={} revision={} journal_records={} snapshot_entries={}",
        info.dir.display(),
        active,
        tombstones,
        revision,
        info.journal.as_ref().map_or(0, |j| j.replay.records),
        info.snapshot.as_ref().map_or(0, |s| s.entry_count)
    );
    Ok(out)
}

fn report_user(dir: &Path, quiet: bool) -> Result<String, CliErr> {
    let info = inspect_user_dir(dir).map_err(CliErr::Runtime)?;
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(out, "[info] user dir={}", info.dir.display());
        if let Some(j) = &info.journal {
            let r = &j.replay;
            let _ = writeln!(
                out,
                "[info] journal records={} revision={} valid_len={} tail_bytes={} active={} tombstones={}",
                r.records, r.max_seq, j.valid_len, j.tail_bytes, r.active, r.tombstones
            );
            let _ = writeln!(
                out,
                "[info] flags manual={} auto_phrase={} pinyin_learn={} auto_coded={} pinyin_only={} imported={}",
                r.flags[0], r.flags[1], r.flags[2], r.flags[3], r.flags[4], r.flags[5]
            );
            let _ = writeln!(
                out,
                "[info] weights max={} total={} distinct_texts={} active_with_code={}",
                r.max_weight, r.total_weight, r.distinct_texts, r.active_with_code
            );
        } else {
            let _ = writeln!(
                out,
                "[info] journal missing=1 (flags/weights 仅由 user.ppjb 统计)"
            );
        }
        if let Some(s) = &info.snapshot {
            let stale = info
                .journal
                .as_ref()
                .is_some_and(|j| j.replay.max_seq != s.revision);
            let _ = writeln!(
                out,
                "[info] snapshot entries={} revision={} active={} tombstones={} stale={} build_id=0x{:016X} crc32c=0x{:08X} bytes={} built_by={}",
                s.entry_count,
                s.revision,
                s.active,
                s.tombstones,
                if stale { 1 } else { 0 },
                s.build_id,
                s.crc32c,
                s.bytes,
                s.built_by
            );
        } else {
            let _ = writeln!(out, "[info] snapshot missing=1");
        }
    }
    let (active, tombstones, revision, journal_records, snapshot_entries) =
        if let Some(j) = &info.journal {
            (
                j.replay.active,
                j.replay.tombstones,
                j.replay.max_seq,
                j.replay.records,
                info.snapshot.as_ref().map_or(0, |s| s.entry_count),
            )
        } else if let Some(s) = &info.snapshot {
            (
                s.active as usize,
                s.tombstones as usize,
                s.revision,
                0,
                s.entry_count,
            )
        } else {
            return Err(CliErr::Runtime(format!(
                "用户词库不存在: {}",
                info.dir.display()
            )));
        };
    let _ = writeln!(
        out,
        "[ok] report user dir={} active={} tombstones={} revision={} journal_records={} snapshot_entries={}",
        info.dir.display(),
        active,
        tombstones,
        revision,
        journal_records,
        snapshot_entries
    );
    Ok(out)
}

// ---------------------------------------------------------------------------
// 极简 JSON 解析（仅用于 import-report.json 校验/摘要；不引入新依赖）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Num(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        }
    }
}

fn json_get<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn json_get_str<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a str> {
    match json_get(obj, key)? {
        Json::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn json_get_u64(obj: &[(String, Json)], key: &str) -> Option<u64> {
    json_get(obj, key)?.as_u64()
}

fn json_get_bool(obj: &[(String, Json)], key: &str) -> Option<bool> {
    match json_get(obj, key)? {
        Json::Bool(b) => Some(*b),
        _ => None,
    }
}

/// 导入/报告输入大小上限（100 MiB；边读边截断，避免恶意大文件整体读入）。
const MAX_INPUT_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// 手写 JSON 解析器单项规模上限（正常 import-report 远小于此值）。
const MAX_JSON_STRING_BYTES: usize = 1024 * 1024;
const MAX_JSON_ARRAY_ITEMS: usize = 65_536;

fn read_file_limited(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("文件超过大小上限 {limit} 字节"),
        ));
    }
    Ok(bytes)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, b: u8) -> Result<(), String> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "JSON 语法错误：位置 {} 期望字符 {:?}",
                self.pos, b as char
            ))
        }
    }

    fn parse_lit(&mut self, lit: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("JSON 语法错误：位置 {} 期望 {lit}", self.pos))
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("JSON \\u 转义不完整".to_string());
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "JSON \\u 转义非法 UTF-8".to_string())?;
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("JSON \\u 转义非法: {s}"));
        }
        let v = u32::from_str_radix(s, 16).map_err(|_| format!("JSON \\u 转义非法: {s}"))?;
        self.pos += 4;
        Ok(v)
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out: Vec<u8> = Vec::new();
        loop {
            if out.len() > MAX_JSON_STRING_BYTES {
                return Err(format!(
                    "JSON 字符串过长（上限 {MAX_JSON_STRING_BYTES} 字节）"
                ));
            }
            let Some(b) = self.peek() else {
                return Err("JSON 字符串未结束".to_string());
            };
            self.pos += 1;
            match b {
                b'"' => break,
                b'\\' => {
                    let Some(e) = self.peek() else {
                        return Err("JSON 转义未结束".to_string());
                    };
                    self.pos += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let mut cp = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&cp) {
                                if self.peek() != Some(b'\\') {
                                    return Err("JSON 未配对高代理".to_string());
                                }
                                self.pos += 1;
                                if self.peek() != Some(b'u') {
                                    return Err("JSON 未配对高代理".to_string());
                                }
                                self.pos += 1;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("JSON 非法低代理".to_string());
                                }
                                cp = 0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00);
                            } else if (0xDC00..=0xDFFF).contains(&cp) {
                                return Err("JSON 孤立低代理".to_string());
                            }
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "JSON 非法 Unicode 码点".to_string())?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(format!("JSON 非法转义: \\{}", e as char)),
                    }
                }
                c if c < 0x20 => return Err("JSON 字符串含未转义控制字符".to_string()),
                c => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| "JSON 字符串不是合法 UTF-8".to_string())
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(format!("JSON 数字不允许前导零：位置 {start}"));
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("JSON 数字缺少位数：位置 {start}")),
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(format!("JSON 数字仅支持整数：位置 {start}"));
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "JSON 数字编码错误".to_string())?;
        let n = s
            .parse::<i64>()
            .map_err(|_| format!("JSON 整数超出范围: {s}"))?;
        Ok(Json::Num(n))
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, String> {
        self.expect(b'[')?;
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(arr));
        }
        loop {
            if arr.len() >= MAX_JSON_ARRAY_ITEMS {
                return Err(format!("JSON 数组过长（上限 {MAX_JSON_ARRAY_ITEMS} 项）"));
            }
            let v = self.parse_value(depth + 1)?;
            arr.push(v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("JSON 数组语法错误：位置 {}", self.pos)),
            }
        }
        Ok(Json::Arr(arr))
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json, String> {
        self.expect(b'{')?;
        let mut obj: Vec<(String, Json)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(obj));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("JSON 对象键须为字符串：位置 {}", self.pos));
            }
            let key = self.parse_string()?;
            if !seen.insert(key.clone()) {
                return Err(format!("JSON 对象键重复: {key}"));
            }
            self.skip_ws();
            self.expect(b':')?;
            let val = self.parse_value(depth + 1)?;
            obj.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("JSON 对象语法错误：位置 {}", self.pos)),
            }
        }
        Ok(Json::Obj(obj))
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 32 {
            return Err("JSON 嵌套过深（上限 32）".to_string());
        }
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err("JSON 意外结束".to_string());
        };
        match b {
            b'{' => self.parse_object(depth),
            b'[' => self.parse_array(depth),
            b'"' => Ok(Json::Str(self.parse_string()?)),
            b't' => {
                self.parse_lit("true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.parse_lit("false")?;
                Ok(Json::Bool(false))
            }
            b'n' => {
                self.parse_lit("null")?;
                Ok(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(format!(
                "JSON 语法错误：位置 {} 非法字符 {:?}",
                self.pos, b as char
            )),
        }
    }
}

fn parse_json(text: &str) -> Result<Json, String> {
    let mut p = JsonParser::new(text);
    let v = p.parse_value(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(format!("JSON 末尾有多余内容：位置 {}", p.pos));
    }
    Ok(v)
}

#[derive(Debug, Clone)]
struct ImportReportSummary {
    schema: u64,
    source: String,
    input: String,
    encoding: Option<String>,
    layout: Option<String>,
    dry_run: bool,
    counts: BTreeMap<String, u64>,
    read: u64,
    valid: u64,
    added: u64,
    updated: u64,
    unchanged: u64,
    samples: usize,
    dropped: usize,
}

fn parse_import_report_json(text: &str) -> Result<ImportReportSummary, String> {
    let root = parse_json(text)?;
    let obj = root
        .as_object()
        .ok_or_else(|| "根节点须为 JSON 对象".to_string())?;
    let schema = json_get_u64(obj, "schema").ok_or_else(|| "缺少非负整数 schema".to_string())?;
    if schema != 1 {
        return Err(format!("schema 不支持: {schema}（仅支持 1）"));
    }
    let source = json_get_str(obj, "source")
        .ok_or_else(|| "缺少字符串 source".to_string())?
        .to_string();
    if source != "text" {
        return Err(format!("source 非法: {source:?}"));
    }
    let input = json_get_str(obj, "input")
        .ok_or_else(|| "缺少字符串 input".to_string())?
        .to_string();
    let encoding = match json_get(obj, "encoding") {
        Some(Json::Null) => None,
        Some(Json::Str(s)) => Some(s.clone()),
        Some(_) => return Err("encoding 须为字符串或 null".to_string()),
        None => return Err("缺少 encoding 字段".to_string()),
    };
    let layout = match json_get(obj, "layout") {
        Some(Json::Null) => None,
        Some(Json::Str(s)) => {
            if !matches!(s.as_str(), "code-word" | "word-code" | "word-only") {
                return Err(format!("layout 非法: {s:?}"));
            }
            Some(s.clone())
        }
        Some(_) => return Err("layout 须为字符串或 null".to_string()),
        None => return Err("缺少 layout 字段".to_string()),
    };
    let dry_run = match json_get(obj, "dry_run") {
        Some(Json::Bool(b)) => *b,
        Some(_) => return Err("dry_run 须为布尔".to_string()),
        None => return Err("缺少 dry_run 字段".to_string()),
    };
    let counts_obj = json_get(obj, "counts")
        .ok_or_else(|| "缺少 counts 对象".to_string())?
        .as_object()
        .ok_or_else(|| "counts 须为对象".to_string())?;
    const COUNT_KEYS: [&str; 17] = [
        "read",
        "valid",
        "invalid_code",
        "invalid_word",
        "invalid_fields",
        "too_long",
        "invalid_weight",
        "sanitized",
        "weight_adjusted",
        "duplicates_merged",
        "auto_coded",
        "auto_code_failed",
        "comments_skipped",
        "blank_skipped",
        "store_added",
        "store_updated",
        "store_unchanged",
    ];
    let mut counts = BTreeMap::new();
    for (k, v) in counts_obj {
        if !COUNT_KEYS.contains(&k.as_str()) {
            return Err(format!("counts 含未知键: {k}"));
        }
        let n = v
            .as_u64()
            .ok_or_else(|| format!("counts.{k} 须为非负整数"))?;
        counts.insert(k.clone(), n);
    }
    for k in COUNT_KEYS {
        if !counts.contains_key(k) {
            return Err(format!("counts 缺少键: {k}"));
        }
    }
    let get = |k: &str| counts.get(k).copied().unwrap_or(0);
    let read = get("read");
    let valid = get("valid");
    let added = get("store_added");
    let updated = get("store_updated");
    let unchanged = get("store_unchanged");
    if valid > read {
        return Err(format!("counts.valid={valid} 大于 counts.read={read}"));
    }
    if added.saturating_add(updated).saturating_add(unchanged) > valid {
        return Err("counts.store_* 之和大于 valid".to_string());
    }
    let samples_arr = json_get(obj, "samples")
        .ok_or_else(|| "缺少 samples 数组".to_string())?
        .as_array()
        .ok_or_else(|| "samples 须为数组".to_string())?;
    if samples_arr.len() > REPORT_SAMPLE_LIMIT {
        return Err(format!(
            "samples 条数 {} 超过上限 {REPORT_SAMPLE_LIMIT}",
            samples_arr.len()
        ));
    }
    for (i, item) in samples_arr.iter().enumerate() {
        let so = item
            .as_object()
            .ok_or_else(|| format!("samples[{i}] 须为对象"))?;
        if json_get_str(so, "text").is_none() {
            return Err(format!("samples[{i}].text 须为字符串"));
        }
        if json_get_str(so, "code").is_none() {
            return Err(format!("samples[{i}].code 须为字符串"));
        }
        if json_get_u64(so, "weight").is_none() {
            return Err(format!("samples[{i}].weight 须为非负整数"));
        }
        if json_get_str(so, "pinyin_key").is_none() {
            return Err(format!("samples[{i}].pinyin_key 须为字符串"));
        }
        if json_get_bool(so, "auto_coded").is_none() {
            return Err(format!("samples[{i}].auto_coded 须为布尔"));
        }
    }
    let dropped_arr = json_get(obj, "dropped_samples")
        .ok_or_else(|| "缺少 dropped_samples 数组".to_string())?
        .as_array()
        .ok_or_else(|| "dropped_samples 须为数组".to_string())?;
    if dropped_arr.len() > DROPPED_SAMPLE_LIMIT {
        return Err(format!(
            "dropped_samples 条数 {} 超过上限 {DROPPED_SAMPLE_LIMIT}",
            dropped_arr.len()
        ));
    }
    for (i, item) in dropped_arr.iter().enumerate() {
        let dobj = item
            .as_object()
            .ok_or_else(|| format!("dropped_samples[{i}] 须为对象"))?;
        if json_get_u64(dobj, "at").is_none() {
            return Err(format!("dropped_samples[{i}].at 须为非负整数"));
        }
        if json_get_str(dobj, "reason").is_none() {
            return Err(format!("dropped_samples[{i}].reason 须为字符串"));
        }
        if json_get_str(dobj, "raw").is_none() {
            return Err(format!("dropped_samples[{i}].raw 须为字符串"));
        }
    }
    Ok(ImportReportSummary {
        schema,
        source,
        input,
        encoding,
        layout,
        dry_run,
        counts,
        read,
        valid,
        added,
        updated,
        unchanged,
        samples: samples_arr.len(),
        dropped: dropped_arr.len(),
    })
}

fn read_json_report(path: &Path) -> Result<ImportReportSummary, CliErr> {
    let raw = read_file_limited(path, MAX_INPUT_FILE_BYTES)
        .map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", path.display())))?;
    let text = std::str::from_utf8(&raw)
        .map_err(|e| CliErr::Runtime(format!("{} 不是合法 UTF-8: {e}", path.display())))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    parse_import_report_json(text)
        .map_err(|e| CliErr::Runtime(format!("import-report 校验失败（{}）: {e}", path.display())))
}

fn verify_report(path: &Path, quiet: bool) -> Result<String, CliErr> {
    let s = read_json_report(path)?;
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(out, "import-report: {}", path.display());
        let _ = writeln!(
            out,
            "schema: {} source={} input={} encoding={} layout={} dry_run={}",
            s.schema,
            s.source,
            s.input,
            s.encoding.as_deref().unwrap_or("null"),
            s.layout.as_deref().unwrap_or("null"),
            s.dry_run
        );
        let _ = writeln!(
            out,
            "counts: read={} valid={} invalid_code={} invalid_word={} invalid_fields={} too_long={} invalid_weight={} sanitized={} weight_adjusted={} duplicates_merged={} auto_coded={} auto_code_failed={} comments_skipped={} blank_skipped={} store_added={} store_updated={} store_unchanged={}",
            s.counts.get("read").copied().unwrap_or(0),
            s.counts.get("valid").copied().unwrap_or(0),
            s.counts.get("invalid_code").copied().unwrap_or(0),
            s.counts.get("invalid_word").copied().unwrap_or(0),
            s.counts.get("invalid_fields").copied().unwrap_or(0),
            s.counts.get("too_long").copied().unwrap_or(0),
            s.counts.get("invalid_weight").copied().unwrap_or(0),
            s.counts.get("sanitized").copied().unwrap_or(0),
            s.counts.get("weight_adjusted").copied().unwrap_or(0),
            s.counts.get("duplicates_merged").copied().unwrap_or(0),
            s.counts.get("auto_coded").copied().unwrap_or(0),
            s.counts.get("auto_code_failed").copied().unwrap_or(0),
            s.counts.get("comments_skipped").copied().unwrap_or(0),
            s.counts.get("blank_skipped").copied().unwrap_or(0),
            s.added,
            s.updated,
            s.unchanged
        );
        let _ = writeln!(out, "samples: {} dropped_samples: {}", s.samples, s.dropped);
    }
    let _ = writeln!(
        out,
        "[ok] verify report file={} schema={} source={} read={} valid={} store_added={} store_updated={} store_unchanged={} samples={} dropped={}",
        path.display(),
        s.schema,
        s.source,
        s.read,
        s.valid,
        s.added,
        s.updated,
        s.unchanged,
        s.samples,
        s.dropped
    );
    Ok(out)
}

fn report_import_file(path: &Path, quiet: bool) -> Result<String, CliErr> {
    let s = read_json_report(path)?;
    let mut out = String::new();
    if !quiet {
        let _ = writeln!(
            out,
            "[info] import-report file={} schema={} source={} input={} encoding={} layout={} dry_run={}",
            path.display(),
            s.schema,
            s.source,
            s.input,
            s.encoding.as_deref().unwrap_or("null"),
            s.layout.as_deref().unwrap_or("null"),
            s.dry_run
        );
        let _ = writeln!(
            out,
            "[info] counts read={} valid={} invalid_code={} invalid_word={} invalid_fields={} too_long={} invalid_weight={} sanitized={} weight_adjusted={} duplicates_merged={} auto_coded={} auto_code_failed={} comments_skipped={} blank_skipped={} store_added={} store_updated={} store_unchanged={}",
            s.counts.get("read").copied().unwrap_or(0),
            s.counts.get("valid").copied().unwrap_or(0),
            s.counts.get("invalid_code").copied().unwrap_or(0),
            s.counts.get("invalid_word").copied().unwrap_or(0),
            s.counts.get("invalid_fields").copied().unwrap_or(0),
            s.counts.get("too_long").copied().unwrap_or(0),
            s.counts.get("invalid_weight").copied().unwrap_or(0),
            s.counts.get("sanitized").copied().unwrap_or(0),
            s.counts.get("weight_adjusted").copied().unwrap_or(0),
            s.counts.get("duplicates_merged").copied().unwrap_or(0),
            s.counts.get("auto_coded").copied().unwrap_or(0),
            s.counts.get("auto_code_failed").copied().unwrap_or(0),
            s.counts.get("comments_skipped").copied().unwrap_or(0),
            s.counts.get("blank_skipped").copied().unwrap_or(0),
            s.added,
            s.updated,
            s.unchanged
        );
        let _ = writeln!(
            out,
            "[info] samples={} dropped_samples={}",
            s.samples, s.dropped
        );
    }
    let _ = writeln!(
        out,
        "[ok] report import-report file={} schema={} source={} read={} valid={} store_added={} store_updated={} store_unchanged={} samples={} dropped={}",
        path.display(),
        s.schema,
        s.source,
        s.read,
        s.valid,
        s.added,
        s.updated,
        s.unchanged,
        s.samples,
        s.dropped
    );
    Ok(out)
}

// ---------------------------------------------------------------------------
// verify / report：参数与分发
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct VerifyArgs {
    path: Option<PathBuf>,
    user_dir: Option<PathBuf>,
    kind: String,
    quiet: bool,
}

fn parse_verify_args(args: &[String]) -> Result<VerifyArgs, CliErr> {
    let mut path: Option<PathBuf> = None;
    let mut user_dir: Option<PathBuf> = None;
    let mut kind = "auto".to_string();
    let mut quiet = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--user-dir" => {
                user_dir = Some(PathBuf::from(next_value(args, &mut i, "--user-dir")?));
            }
            "--kind" => {
                let v = next_value(args, &mut i, "--kind")?;
                if !matches!(v.as_str(), "auto" | "ppwb" | "pppy" | "user" | "report") {
                    return Err(CliErr::Usage(format!(
                        "--kind 须为 auto|ppwb|pppy|user|report，实为 {v:?}"
                    )));
                }
                kind = v;
            }
            "--quiet" | "-q" => {
                quiet = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(CliErr::Usage(format!("未知参数: {other}")));
            }
            other => {
                if path.is_some() {
                    return Err(CliErr::Usage(format!("多余的参数: {other}")));
                }
                path = Some(PathBuf::from(other));
                i += 1;
            }
        }
    }
    if path.is_some() && user_dir.is_some() {
        return Err(CliErr::Usage(
            "<file> 与 --user-dir 不能同时指定".to_string(),
        ));
    }
    if path.is_none() && user_dir.is_none() {
        return Err(CliErr::Usage(
            "verify 缺少 <file> 或 --user-dir <dir>".to_string(),
        ));
    }
    if user_dir.is_some() && !matches!(kind.as_str(), "auto" | "user") {
        return Err(CliErr::Usage(format!(
            "--user-dir 仅支持 --kind auto|user，实为 {kind:?}"
        )));
    }
    Ok(VerifyArgs {
        path,
        user_dir,
        kind,
        quiet,
    })
}

fn detect_verify_kind(p: &Path) -> Result<String, CliErr> {
    let md =
        fs::metadata(p).map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", p.display())))?;
    if md.is_dir() {
        return Ok("user".to_string());
    }
    let bytes =
        fs::read(p).map_err(|e| CliErr::Runtime(format!("读取 {} 失败: {e}", p.display())))?;
    if bytes.starts_with(b"PPWB") {
        return Ok("ppwb".to_string());
    }
    if bytes.starts_with(b"PPPY") {
        return Ok("pppy".to_string());
    }
    let json_probe = bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF][..])
        .unwrap_or(&bytes);
    if json_probe
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| *b == b'{')
    {
        return Ok("report".to_string());
    }
    Err(CliErr::Runtime(format!(
        "无法识别 {} 的类型（支持 PPWB/PPPY 魔数、用户词库目录、import-report.json；可用 --kind 指定）",
        p.display()
    )))
}

fn run_verify(args: &VerifyArgs) -> Result<String, CliErr> {
    let (kind, target): (String, PathBuf) = if let Some(dir) = &args.user_dir {
        ("user".to_string(), dir.clone())
    } else {
        let p = args
            .path
            .clone()
            .ok_or_else(|| CliErr::Usage("verify 缺少 <file> 或 --user-dir <dir>".to_string()))?;
        let k = if args.kind == "auto" {
            detect_verify_kind(&p)?
        } else {
            args.kind.clone()
        };
        (k, p)
    };
    match kind.as_str() {
        "ppwb" => verify_ppwb(&target, args.quiet),
        "pppy" => verify_pppy(&target, args.quiet),
        "user" => verify_user(&target, args.quiet),
        "report" => verify_report(&target, args.quiet),
        other => Err(CliErr::Usage(format!("未知校验类型: {other}"))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReportArgs {
    user_dir: Option<PathBuf>,
    dict: Option<PathBuf>,
    pppy: Option<PathBuf>,
    import_report: Option<PathBuf>,
    quiet: bool,
}

fn parse_report_args(args: &[String]) -> Result<ReportArgs, CliErr> {
    let mut user_dir: Option<PathBuf> = None;
    let mut dict: Option<PathBuf> = None;
    let mut pppy: Option<PathBuf> = None;
    let mut import_report: Option<PathBuf> = None;
    let mut quiet = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--user-dir" => {
                user_dir = Some(PathBuf::from(next_value(args, &mut i, "--user-dir")?));
            }
            "--dict" => {
                dict = Some(PathBuf::from(next_value(args, &mut i, "--dict")?));
            }
            "--pppy" => {
                pppy = Some(PathBuf::from(next_value(args, &mut i, "--pppy")?));
            }
            "--import-report" => {
                import_report = Some(PathBuf::from(next_value(args, &mut i, "--import-report")?));
            }
            "--quiet" | "-q" => {
                quiet = true;
                i += 1;
            }
            other => return Err(CliErr::Usage(format!("未知参数: {other}"))),
        }
    }
    let n = [
        user_dir.is_some(),
        dict.is_some(),
        pppy.is_some(),
        import_report.is_some(),
    ]
    .into_iter()
    .filter(|b| *b)
    .count();
    if n > 1 {
        return Err(CliErr::Usage(
            "--user-dir/--dict/--pppy/--import-report 只能指定其中一个".to_string(),
        ));
    }
    Ok(ReportArgs {
        user_dir,
        dict,
        pppy,
        import_report,
        quiet,
    })
}

fn run_report(args: &ReportArgs) -> Result<String, CliErr> {
    if let Some(p) = &args.dict {
        return report_ppwb(p, args.quiet);
    }
    if let Some(p) = &args.pppy {
        return report_pppy(p, args.quiet);
    }
    if let Some(p) = &args.import_report {
        return report_import_file(p, args.quiet);
    }
    let dir = args.user_dir.clone().unwrap_or_else(default_user_dir);
    report_user(&dir, args.quiet)
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

fn help_for(topic: &str) -> Option<&'static str> {
    match topic {
        "import" => Some(HELP_IMPORT),
        "export" => Some(HELP_EXPORT),
        "build" => Some(HELP_BUILD),
        "verify" => Some(HELP_VERIFY),
        "report" => Some(HELP_REPORT),
        _ => None,
    }
}

fn wants_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn run(args: &[String]) -> Result<String, CliErr> {
    let Some(first) = args.first() else {
        return Err(CliErr::Usage("缺少子命令".to_string()));
    };
    let rest = &args[1..];
    match first.as_str() {
        "-h" | "--help" => Ok(HELP.to_string()),
        "help" => match rest.first() {
            None => Ok(HELP.to_string()),
            Some(t) if rest.len() == 1 => help_for(t)
                .map(str::to_string)
                .ok_or_else(|| CliErr::Usage(format!("未知子命令: {t}"))),
            Some(_) => Err(CliErr::Usage("help 只接受一个子命令名".to_string())),
        },
        _ => {
            let Some(help) = help_for(first.as_str()) else {
                return Err(CliErr::Usage(format!("未知子命令: {first}")));
            };
            if wants_help(rest) {
                return Ok(help.to_string());
            }
            match first.as_str() {
                "import" => run_import(&parse_import_args(rest)?),
                "export" => run_export(&parse_export_args(rest)?),
                "build" => run_build(&parse_build_args(rest)?),
                "verify" => run_verify(&parse_verify_args(rest)?),
                "report" => run_report(&parse_report_args(rest)?),
                _ => unreachable!(),
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(s) => {
            print!("{s}");
            ExitCode::SUCCESS
        }
        Err(CliErr::Usage(e)) => {
            eprintln!("错误: {e}\n提示: ppwb-convert --help 或 ppwb-convert help <子命令>");
            ExitCode::from(2)
        }
        Err(CliErr::Runtime(e)) => {
            eprintln!("[fail] {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "pp_convert_test_{}_{}_{}",
                std::process::id(),
                tag,
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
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

    #[test]
    fn decode_and_encode_encodings() {
        let s = "编码\t词\n# 注释\n";
        // UTF-8 无 BOM / 有 BOM
        let d = decode_text_bytes(s.as_bytes()).unwrap();
        assert_eq!((d.text.as_str(), d.encoding), (s, "utf-8"));
        let mut b = vec![0xEF, 0xBB, 0xBF];
        b.extend_from_slice(s.as_bytes());
        let d = decode_text_bytes(&b).unwrap();
        assert_eq!((d.text.as_str(), d.encoding), (s, "utf-8-bom"));
        // UTF-16LE / BE BOM
        let le = encode_output(s, ExportEncoding::Utf16LeBom);
        assert_eq!(&le[..2], &[0xFF, 0xFE]);
        let d = decode_text_bytes(&le).unwrap();
        assert_eq!((d.text.as_str(), d.encoding), (s, "utf-16le-bom"));
        let be = encode_output(s, ExportEncoding::Utf16BeBom);
        assert_eq!(&be[..2], &[0xFE, 0xFF]);
        let d = decode_text_bytes(&be).unwrap();
        assert_eq!((d.text.as_str(), d.encoding), (s, "utf-16be-bom"));
        // UTF-8 BOM 输出
        let u = encode_output(s, ExportEncoding::Utf8Bom);
        assert_eq!(&u[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(decode_text_bytes(&u).unwrap().encoding, "utf-8-bom");
        // GB18030（无 BOM；中文文本在 UTF-8 下非法）
        let (gb, _, had) = encoding_rs::GB18030.encode(s);
        assert!(!had);
        let d = decode_text_bytes(&gb).unwrap();
        assert_eq!((d.text.as_str(), d.encoding), (s, "gb18030"));
        // 非法：UTF-16 奇数长度 / 无法识别字节
        assert!(decode_text_bytes(&[0xFF, 0xFE, 0x41]).is_err());
        assert!(decode_text_bytes(&[0xFF, 0xFF, 0xFF]).is_err());
        // 导出编码解析
        assert_eq!(ExportEncoding::parse("utf8").unwrap(), ExportEncoding::Utf8);
        assert_eq!(
            ExportEncoding::parse("utf8bom").unwrap(),
            ExportEncoding::Utf8Bom
        );
        assert_eq!(
            ExportEncoding::parse("utf16le").unwrap(),
            ExportEncoding::Utf16LeBom
        );
        assert_eq!(
            ExportEncoding::parse("utf16be").unwrap(),
            ExportEncoding::Utf16BeBom
        );
        assert!(ExportEncoding::parse("latin1").is_err());
    }

    #[test]
    fn cli_help_usage_and_errors() {
        assert!(run(&v(&["--help"]))
            .unwrap()
            .contains("ppwb-convert import"));
        assert!(matches!(run(&v(&[])), Err(CliErr::Usage(_))));
        assert!(matches!(run(&v(&["bogus"])), Err(CliErr::Usage(_))));
        assert!(matches!(run(&v(&["import"])), Err(CliErr::Usage(_))));
        assert!(matches!(
            run(&v(&["import", "a.txt", "--format", "xls"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["import", "a.txt", "--now", "abc"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["import", "a.txt", "--bogus"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["export", "--user-dir", "d"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["export", "-o", "x", "--format", "json"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["export", "-o", "x", "--encoding", "latin1"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["export", "-o", "x", "--user-dir", "d", "--dict", "p"])),
            Err(CliErr::Usage(_))
        ));
        // 参数解析：缺省值与覆盖
        let a = parse_import_args(&v(&[
            "in.txt",
            "--format",
            "user",
            "--user-dir",
            "U",
            "--report",
            "R",
            "--now",
            "1800000000",
            "--no-comments",
            "--no-auto-code",
            "--dry-run",
            "--quiet",
        ]))
        .unwrap();
        assert_eq!(
            a,
            ImportArgs {
                input: PathBuf::from("in.txt"),
                format: "user".into(),
                user_dir: PathBuf::from("U"),
                report: Some(PathBuf::from("R")),
                now: 1800000000,
                allow_comments: false,
                auto_code: false,
                dry_run: true,
                quiet: true,
            }
        );
        let a = parse_export_args(&v(&[
            "--dict",
            "base.ppwb",
            "-o",
            "out.txt",
            "--encoding",
            "utf16le",
        ]))
        .unwrap();
        assert_eq!(a.out, PathBuf::from("out.txt"));
        assert_eq!(a.encoding, ExportEncoding::Utf16LeBom);
        assert_eq!(a.dict, Some(PathBuf::from("base.ppwb")));
        assert_eq!(a.user_dir, None);
        // 运行时错误：输入文件不存在
        let e = run(&v(&["import", "no_such_file_xyz.txt", "--dry-run"])).unwrap_err();
        assert!(matches!(e, CliErr::Runtime(_)));
    }

    #[test]
    fn import_text_utf16_then_export_roundtrip() {
        let tmp = TempDir::new("roundtrip");
        let input = tmp.path().join("sample.txt");
        let content = "aajt 工蜂\r\nabrk 节操 2\r\n";
        fs::write(&input, encode_output(content, ExportEncoding::Utf16LeBom)).unwrap();
        let user_dir = tmp.path().join("user");
        let out = run(&v(&[
            "import",
            input.to_str().unwrap(),
            "--user-dir",
            user_dir.to_str().unwrap(),
            "--now",
            "1800000000",
            "--quiet",
        ]))
        .unwrap();
        assert!(
            out.contains("[ok] read=2 valid=2 added=2 updated=0 unchanged=0"),
            "{out}"
        );
        // 缺省报告写入 user-dir/import-report.json
        let report = fs::read_to_string(user_dir.join("import-report.json")).unwrap();
        assert!(report.contains("\"source\": \"text\""));
        assert!(report.contains("\"input\": \"sample.txt\""));
        assert!(report.contains("\"encoding\": \"utf-16le-bom\""));
        assert!(report.contains("\"layout\": \"code-word\""));
        assert!(report.contains("\"read\": 2,"));
        assert!(report.contains("\"store_added\": 2,"));
        assert!(report.contains("\"text\": \"工蜂\""));
        // 用户目录已落盘 ppwb/ppjb
        assert!(user_dir.join("user.ppwb").exists());
        assert!(user_dir.join("user.ppjb").exists());
        // 非 quiet 输出含 header/sample/report 行
        let out2 = run(&v(&[
            "import",
            input.to_str().unwrap(),
            "--user-dir",
            user_dir.to_str().unwrap(),
            "--now",
            "1800000001",
        ]))
        .unwrap();
        assert!(out2.contains("# ppwb-convert import"), "{out2}");
        assert!(out2.contains("[ok] read=2 valid=2 added=0 updated=0 unchanged=2"));
        assert!(out2.contains("sample[1] 工蜂\taajt\t1"), "{out2}");
        assert!(out2.contains("report="), "{out2}");

        // 导出（默认 utf8bom）→ 读回 → 导入全新目录
        let exported = tmp.path().join("export.txt");
        let eout = run(&v(&[
            "export",
            "--user-dir",
            user_dir.to_str().unwrap(),
            "-o",
            exported.to_str().unwrap(),
        ]))
        .unwrap();
        assert!(
            eout.contains("[ok] export source=user rows=2 encoding=utf8bom"),
            "{eout}"
        );
        let raw = fs::read(&exported).unwrap();
        assert_eq!(&raw[..3], &[0xEF, 0xBB, 0xBF]);
        let text = String::from_utf8(raw[3..].to_vec()).unwrap();
        assert_eq!(text, "工蜂\taajt\t1\n节操\tabrk\t2\n");
        let user_dir2 = tmp.path().join("user2");
        let report2 = tmp.path().join("custom-report.json");
        let iout = run(&v(&[
            "import",
            exported.to_str().unwrap(),
            "--user-dir",
            user_dir2.to_str().unwrap(),
            "--report",
            report2.to_str().unwrap(),
            "--now",
            "1800000010",
            "--quiet",
        ]))
        .unwrap();
        assert!(
            iout.contains("[ok] read=2 valid=2 added=2 updated=0 unchanged=0"),
            "{iout}"
        );
        let r2 = fs::read_to_string(&report2).unwrap();
        // 导出格式为 词 编码 权重 → WordCode 布局
        assert!(r2.contains("\"layout\": \"word-code\""));
        assert!(r2.contains("\"encoding\": \"utf-8-bom\""));
        assert!(r2.contains("\"store_added\": 2,"));
    }

    #[test]
    fn import_gb18030_word_only_dry_run_and_no_auto_code() {
        let tmp = TempDir::new("gb");
        let input = tmp.path().join("words-gb.txt");
        let content = "你好\n鹏派五笔\n";
        let (gb, _, had) = encoding_rs::GB18030.encode(content);
        assert!(!had);
        fs::write(&input, &gb).unwrap();

        // 干跑：不建 user 目录/不写缺省报告；显式 --report 写报告且 dry_run=true
        let dry_dir = tmp.path().join("dry_user");
        let dry_report = tmp.path().join("dry-report.json");
        let out = run(&v(&[
            "import",
            input.to_str().unwrap(),
            "--user-dir",
            dry_dir.to_str().unwrap(),
            "--report",
            dry_report.to_str().unwrap(),
            "--dry-run",
            "--quiet",
        ]))
        .unwrap();
        assert!(
            out.contains("read=2 valid=2 added=0 updated=0 unchanged=0"),
            "{out}"
        );
        assert!(out.contains("auto_coded=2"), "{out}");
        assert!(out.contains("dry_run=true"), "{out}");
        assert!(!dry_dir.exists(), "dry-run 不应创建用户目录");
        let rep = fs::read_to_string(&dry_report).unwrap();
        assert!(rep.contains("\"encoding\": \"gb18030\""));
        assert!(rep.contains("\"layout\": \"word-only\""));
        assert!(rep.contains("\"dry_run\": true,"));
        assert!(rep.contains("\"valid\": 2,"));
        assert!(rep.contains("\"auto_coded\": 2,"));
        assert!(rep.contains("\"store_added\": 0,"));
        assert!(rep.contains("\"text\": \"你好\", \"code\": \"wqvb\", \"weight\": 1, \"pinyin_key\": \"ni'hao\", \"auto_coded\": true"));

        // 正式入库：自动编码 + flags AUTO_CODED；报告默认落 user-dir
        let dir = tmp.path().join("user");
        let out = run(&v(&[
            "import",
            input.to_str().unwrap(),
            "--format",
            "text",
            "--user-dir",
            dir.to_str().unwrap(),
            "--now",
            "1800000000",
            "--quiet",
        ]))
        .unwrap();
        assert!(
            out.contains("added=2") && out.contains("auto_coded=2"),
            "{out}"
        );
        let rep = fs::read_to_string(dir.join("import-report.json")).unwrap();
        assert!(rep.contains("\"source\": \"text\""));
        assert!(rep.contains("\"store_added\": 2,"));

        // --no-auto-code：仅词条来源全部计入 auto_code_failed
        let dir2 = tmp.path().join("user_noauto");
        let out = run(&v(&[
            "import",
            input.to_str().unwrap(),
            "--user-dir",
            dir2.to_str().unwrap(),
            "--no-auto-code",
            "--now",
            "1800000000",
            "--quiet",
        ]))
        .unwrap();
        assert!(
            out.contains("read=2 valid=0 added=0") && out.contains("auto_code_failed=2"),
            "{out}"
        );
        let rep = fs::read_to_string(dir2.join("import-report.json")).unwrap();
        assert!(rep.contains("\"auto_code_failed\": 2,"));
        assert!(rep.len() < 4000);
    }

    #[test]
    fn export_ppwb_dict_text() {
        let tmp = TempDir::new("dict");
        let mut b = pp_dict::PpwbBuilder::new();
        b.add("aajt", "工蜂", 5, 0).unwrap();
        b.add("abrk", "节操", 2, 0).unwrap();
        let built = b.build().unwrap();
        let dict_path = tmp.path().join("mini.ppwb");
        fs::write(&dict_path, &built.bytes).unwrap();
        let out_path = tmp.path().join("out.txt");
        let out = run(&v(&[
            "export",
            "--dict",
            dict_path.to_str().unwrap(),
            "-o",
            out_path.to_str().unwrap(),
            "--encoding",
            "utf8",
        ]))
        .unwrap();
        assert!(
            out.contains("[ok] export source=ppwb rows=2 encoding=utf8"),
            "{out}"
        );
        assert_eq!(
            fs::read_to_string(&out_path).unwrap(),
            "工蜂\taajt\t5\n节操\tabrk\t2\n"
        );
        // 缺失 dict 文件 → Runtime 错误
        let e = run(&v(&[
            "export",
            "--dict",
            tmp.path().join("nope.ppwb").to_str().unwrap(),
            "-o",
            out_path.to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(matches!(e, CliErr::Runtime(_)));
    }

    fn data_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
    }

    #[test]
    fn help_cover_all_subcommands() {
        let main_help = run(&v(&["--help"])).unwrap();
        assert!(main_help.contains("ppwb-convert import"));
        assert!(main_help.contains("ppwb-convert export"));
        assert!(main_help.contains("ppwb-convert build <ppwb|pppy|all>"));
        assert!(main_help.contains("ppwb-convert verify"));
        assert!(main_help.contains("ppwb-convert report"));
        assert_eq!(run(&v(&["help"])).unwrap(), main_help);
        assert_eq!(run(&v(&["-h"])).unwrap(), main_help);
        for t in ["import", "export", "build", "verify", "report"] {
            let h1 = run(&v(&[t, "--help"])).unwrap();
            let h2 = run(&v(&["help", t])).unwrap();
            assert!(h1.contains(&format!("ppwb-convert {t}")), "{t}: {h1}");
            assert!(h1.contains("用法:"), "{t}: {h1}");
            assert!(h1.contains("退出码"), "{t}: {h1}");
            assert_eq!(h1, h2);
        }
        assert!(matches!(run(&v(&["help", "bogus"])), Err(CliErr::Usage(_))));
        assert!(matches!(
            run(&v(&["help", "import", "extra"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(run(&v(&["build"])), Err(CliErr::Usage(_))));
        assert!(matches!(
            run(&v(&["build", "bogus", "-o", "x"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(run(&v(&["build", "ppwb"])), Err(CliErr::Usage(_))));
        assert!(matches!(
            run(&v(&["build", "all", "-o", "x"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(run(&v(&["build", "all"])), Err(CliErr::Usage(_))));
        assert!(matches!(
            run(&v(&["build", "ppwb", "-o", "a", "--out-dir", "b"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(run(&v(&["verify"])), Err(CliErr::Usage(_))));
        assert!(matches!(
            run(&v(&["verify", "x", "--kind", "bogus"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["verify", "--user-dir", "d", "--kind", "ppwb"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["verify", "x", "--user-dir", "d"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["report", "--bogus"])),
            Err(CliErr::Usage(_))
        ));
        assert!(matches!(
            run(&v(&["report", "--dict", "a", "--pppy", "b"])),
            Err(CliErr::Usage(_))
        ));
        // 混合 --help 打印帮助且返回 Ok
        assert!(run(&v(&["build", "--help", "ppwb"]))
            .unwrap()
            .contains("ppwb-convert build"));
    }

    #[test]
    fn build_verify_report_real_data_and_corruption() {
        let tmp = TempDir::new("build");
        let data = data_root();
        let ppwb = tmp.path().join("out.ppwb");
        let out = run(&v(&[
            "build",
            "ppwb",
            "--data-dir",
            data.to_str().unwrap(),
            "-o",
            ppwb.to_str().unwrap(),
        ]))
        .unwrap();
        assert!(out.contains("[info] build kind=ppwb"), "{out}");
        assert!(
            out.contains("[ok] build ppwb entries=74602 merged_dup=0"),
            "{out}"
        );
        let vout = run(&v(&["verify", ppwb.to_str().unwrap()])).unwrap();
        assert!(vout.contains("[ok] verify ppwb "), "{vout}");
        assert!(vout.contains("entries=74602"), "{vout}");
        assert!(vout.contains("built_by=ppwb-convert "), "{vout}");
        let vqout = run(&v(&["verify", ppwb.to_str().unwrap(), "--quiet"])).unwrap();
        assert_eq!(vqout.lines().count(), 1, "{vqout}");
        assert!(vqout.starts_with("[ok] verify ppwb "), "{vqout}");
        let r = run(&v(&["report", "--dict", ppwb.to_str().unwrap()])).unwrap();
        assert!(r.contains("[info] meta built_by=ppwb-convert "), "{r}");
        assert!(r.contains("[ok] report ppwb "), "{r}");

        let pppy = tmp.path().join("out.pppy");
        let out = run(&v(&[
            "build",
            "pppy",
            "--data-dir",
            data.to_str().unwrap(),
            "-o",
            pppy.to_str().unwrap(),
            "--quiet",
        ]))
        .unwrap();
        assert!(
            out.contains("[ok] build pppy entries=113124 keys=49610"),
            "{out}"
        );
        assert!(!out.contains("[info]"), "{out}");
        let vout = run(&v(&["verify", pppy.to_str().unwrap()])).unwrap();
        assert!(
            vout.contains("[ok] verify pppy ") && vout.contains("entries=113124 keys=49610"),
            "{vout}"
        );
        let r = run(&v(&["report", "--pppy", pppy.to_str().unwrap()])).unwrap();
        assert!(
            r.contains("[ok] report pppy ")
                && r.contains("entries=113124 keys=49610")
                && r.contains("built_by=ppwb-convert "),
            "{r}"
        );
        // build all --out-dir + 确定性字节一致
        let all_dir = tmp.path().join("all");
        let out = run(&v(&[
            "build",
            "all",
            "--data-dir",
            data.to_str().unwrap(),
            "--out-dir",
            all_dir.to_str().unwrap(),
        ]))
        .unwrap();
        assert!(
            out.contains("[ok] build ppwb ") && out.contains("[ok] build pppy "),
            "{out}"
        );
        assert_eq!(
            fs::read(&ppwb).unwrap(),
            fs::read(all_dir.join("base_wubi86.ppwb")).unwrap()
        );
        assert_eq!(
            fs::read(&pppy).unwrap(),
            fs::read(all_dir.join("base_pinyin.pppy")).unwrap()
        );

        // 损坏 ppwb / pppy → 可读 Runtime 错误
        let mut bad = fs::read(&ppwb).unwrap();
        let mid = bad.len() / 2;
        bad[mid] ^= 0x01;
        let badp = tmp.path().join("bad.ppwb");
        fs::write(&badp, &bad).unwrap();
        let e = run(&v(&["verify", badp.to_str().unwrap()])).unwrap_err();
        match e {
            CliErr::Runtime(m) => assert!(m.contains("ppwb 校验失败"), "{m}"),
            other => panic!("{other:?}"),
        }
        let mut bad = fs::read(&pppy).unwrap();
        bad.truncate(bad.len() - 7);
        let bad_py = tmp.path().join("bad.pppy");
        fs::write(&bad_py, &bad).unwrap();
        let e = run(&v(&["verify", bad_py.to_str().unwrap(), "--kind", "pppy"])).unwrap_err();
        match e {
            CliErr::Runtime(m) => assert!(m.contains("pppy 校验失败"), "{m}"),
            other => panic!("{other:?}"),
        }
        // 缺失数据目录 / 缺失文件 / 未知类型
        let e = run(&v(&[
            "build",
            "ppwb",
            "--data-dir",
            tmp.path().join("nodata").to_str().unwrap(),
            "-o",
            ppwb.to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(matches!(e, CliErr::Runtime(ref m) if m.contains("找不到 wubi86 表目录")));
        let e = run(&v(&[
            "verify",
            tmp.path().join("missing.ppwb").to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(
            matches!(e, CliErr::Runtime(ref m) if m.contains("读取")),
            "{e:?}"
        );
        let unknown = tmp.path().join("data.bin");
        fs::write(&unknown, b"hello world").unwrap();
        let e = run(&v(&["verify", unknown.to_str().unwrap()])).unwrap_err();
        assert!(
            matches!(e, CliErr::Runtime(ref m) if m.contains("无法识别")),
            "{e:?}"
        );
        // 缺 roots 的表目录 → 可读读取错误
        let bad_data = tmp.path().join("baddata");
        fs::create_dir_all(bad_data.join("wubi86")).unwrap();
        fs::write(bad_data.join("wubi86/chars.tsv"), "工\taaaa\t1\n").unwrap();
        let e = run(&v(&[
            "build",
            "ppwb",
            "--data-dir",
            bad_data.to_str().unwrap(),
            "-o",
            ppwb.to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(
            matches!(e, CliErr::Runtime(ref m) if m.contains("roots.tsv")),
            "{e:?}"
        );
    }

    #[test]
    fn verify_user_report_and_import_report() {
        let tmp = TempDir::new("verify_user");
        let input = tmp.path().join("words.txt");
        fs::write(&input, "aajt 工蜂 3\nabrk 节操 2\n").unwrap();
        let user_dir = tmp.path().join("user");
        let out = run(&v(&[
            "import",
            input.to_str().unwrap(),
            "--format",
            "user",
            "--user-dir",
            user_dir.to_str().unwrap(),
            "--now",
            "1800000100",
            "--quiet",
        ]))
        .unwrap();
        assert!(out.contains("[ok] read=2 valid=2 added=2"), "{out}");
        let rep_path = user_dir.join("import-report.json");
        let rep_json = fs::read_to_string(&rep_path).unwrap();
        assert!(rep_json.contains("\"source\": \"text\""), "{rep_json}");
        let jb = fs::read(user_dir.join("user.ppjb")).unwrap();
        let parsed = parse_journal(&jb).unwrap();
        let rev = parsed.records.iter().map(|r| r.seq).max().unwrap_or(0);
        assert!(rev >= 2, "{rev}");

        let vout = run(&v(&["verify", user_dir.to_str().unwrap()])).unwrap();
        assert!(
            vout.contains("[ok] verify user ") && vout.contains("active=2 tombstones=0"),
            "{vout}"
        );
        assert!(vout.contains("snapshot: entries=2"), "{vout}");
        assert!(vout.contains("stale=0"), "{vout}");
        let vqout = run(&v(&[
            "verify",
            "--user-dir",
            user_dir.to_str().unwrap(),
            "--quiet",
        ]))
        .unwrap();
        assert_eq!(vqout.lines().count(), 1, "{vqout}");

        let r = run(&v(&["report", "--user-dir", user_dir.to_str().unwrap()])).unwrap();
        assert!(
            r.contains("[info] flags manual=2 auto_phrase=0 pinyin_learn=0 auto_coded=0 pinyin_only=0 imported=2"),
            "{r}"
        );
        assert!(
            r.contains("[info] weights max=3 total=5 distinct_texts=2 active_with_code=2"),
            "{r}"
        );
        assert!(
            r.contains(&format!(
                "[info] snapshot entries=2 revision={rev} active=2 tombstones=0 stale=0"
            )),
            "{r}"
        );
        assert!(
            r.contains(&format!(
                "[ok] report user dir={} active=2 tombstones=0 revision={rev} journal_records=2 snapshot_entries=2",
                user_dir.display()
            )),
            "{r}"
        );

        // verify/report import-report.json
        let vr = run(&v(&["verify", rep_path.to_str().unwrap()])).unwrap();
        assert!(
            vr.contains("[ok] verify report ")
                && vr.contains("schema=1 source=text read=2 valid=2"),
            "{vr}"
        );
        let rr = run(&v(&[
            "report",
            "--import-report",
            rep_path.to_str().unwrap(),
        ]))
        .unwrap();
        assert!(
            rr.contains("[ok] report import-report ")
                && rr.contains("read=2 valid=2 store_added=2"),
            "{rr}"
        );

        // 日志脏尾：verify 失败；report 仍可读并显示 tail_bytes
        let dirty_dir = tmp.path().join("dirty");
        fs::create_dir_all(&dirty_dir).unwrap();
        let mut jb_junk = jb.clone();
        jb_junk.extend_from_slice(b"JUNK");
        fs::write(dirty_dir.join("user.ppjb"), &jb_junk).unwrap();
        let e = run(&v(&["verify", dirty_dir.to_str().unwrap()])).unwrap_err();
        match e {
            CliErr::Runtime(m) => assert!(m.contains("尾部 4 字节"), "{m}"),
            other => panic!("{other:?}"),
        }
        let r = run(&v(&["report", "--user-dir", dirty_dir.to_str().unwrap()])).unwrap();
        assert!(r.contains("tail_bytes=4"), "{r}");

        // 快照损坏 → verify 失败
        let badsnap = tmp.path().join("badsnap");
        fs::create_dir_all(&badsnap).unwrap();
        fs::write(badsnap.join("user.ppjb"), &jb).unwrap();
        let mut pw = fs::read(user_dir.join("user.ppwb")).unwrap();
        let mid = pw.len() / 2;
        pw[mid] ^= 0x01;
        fs::write(badsnap.join("user.ppwb"), &pw).unwrap();
        let e = run(&v(&["verify", badsnap.to_str().unwrap()])).unwrap_err();
        match e {
            CliErr::Runtime(m) => assert!(m.contains("user.ppwb 校验失败"), "{m}"),
            other => panic!("{other:?}"),
        }

        // 仅快照（无日志）也可校验/汇总
        let snaponly = tmp.path().join("snaponly");
        fs::create_dir_all(&snaponly).unwrap();
        fs::copy(user_dir.join("user.ppwb"), snaponly.join("user.ppwb")).unwrap();
        let vout = run(&v(&[
            "verify",
            "--kind",
            "user",
            snaponly.to_str().unwrap(),
        ]))
        .unwrap();
        assert!(
            vout.contains("[ok] verify user ")
                && vout.contains("journal_records=0 snapshot_entries=2"),
            "{vout}"
        );
        let r = run(&v(&["report", "--user-dir", snaponly.to_str().unwrap()])).unwrap();
        assert!(
            r.contains("[info] journal missing=1") && !r.contains("snapshot missing=1"),
            "{r}"
        );
        assert!(r.contains("active=2 tombstones=0"), "{r}");

        // 缺失目录 / 空目录
        let e = run(&v(&[
            "verify",
            "--user-dir",
            tmp.path().join("nope").to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(
            matches!(e, CliErr::Runtime(ref m) if m.contains("无法访问用户目录")),
            "{e:?}"
        );
        let empty = tmp.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        let e = run(&v(&["verify", empty.to_str().unwrap()])).unwrap_err();
        assert!(
            matches!(e, CliErr::Runtime(ref m) if m.contains("用户词库不存在")),
            "{e:?}"
        );

        // import-report.json 变异逐类拒绝
        let bad_json = tmp.path().join("bad.json");
        let cases = [
            (
                rep_json.replace("\"schema\": 1", "\"schema\": 2"),
                "schema 不支持",
            ),
            (
                rep_json.replace("\"valid\": 2", "\"valid\": 9"),
                "大于 counts.read",
            ),
            (
                rep_json.replace("\"store_added\": 2", "\"store_added\": 9"),
                "store_*",
            ),
            (
                rep_json.replace("\"source\": \"text\"", "\"source\": \"nope\""),
                "source 非法",
            ),
        ];
        for (mutated, needle) in cases {
            assert_ne!(mutated, rep_json, "{needle}");
            fs::write(&bad_json, &mutated).unwrap();
            let e = run(&v(&[
                "verify",
                "--kind",
                "report",
                bad_json.to_str().unwrap(),
            ]))
            .unwrap_err();
            match e {
                CliErr::Runtime(m) => assert!(m.contains(needle), "want {needle:?}: {m}"),
                other => panic!("{other:?}"),
            }
        }
        fs::write(&bad_json, b"{not json").unwrap();
        let e = run(&v(&["verify", bad_json.to_str().unwrap()])).unwrap_err();
        assert!(
            matches!(e, CliErr::Runtime(ref m) if m.contains("import-report 校验失败")),
            "{e:?}"
        );
    }

    #[test]
    fn json_parser_and_report_validation() {
        let text = "{\"a\": \"x\\\", \\u4f60\\u597d \\ud83d\\ude00\", \"b\": [true, false, null, -3, 12], \"c\": {}}";
        let j = parse_json(text).unwrap();
        let obj = j.as_object().unwrap();
        assert_eq!(json_get_str(obj, "a"), Some("x\", 你好 😀"));
        let arr = json_get(obj, "b").unwrap().as_array().unwrap();
        assert_eq!(arr.len(), 5);
        assert_eq!(arr[4].as_u64(), Some(12));
        assert_eq!(arr[3].as_u64(), None);
        assert!(json_get_bool(obj, "missing").is_none());
        for (bad, needle) in [
            ("", "意外结束"),
            ("{", "键须为字符串"),
            ("{\"a\":1,}", "键须为字符串"),
            ("{\"a\":1,\"a\":2}", "键重复"),
            ("{\"a\":1} x", "末尾"),
            ("\"\\ud800\"", "高代理"),
            ("\"\\udc00\"", "低代理"),
            ("1.5", "仅支持整数"),
            ("[1,2", "数组语法错误"),
            ("\"\\q\"", "非法转义"),
            ("01", "前导零"),
            ("-01", "前导零"),
            ("00", "前导零"),
            (r#""\u+123""#, "转义非法"),
            (r#""\u-123""#, "转义非法"),
            (r#""\u12G4""#, "转义非法"),
        ] {
            let e = parse_json(bad).unwrap_err();
            assert!(e.contains(needle), "bad={bad:?} want={needle:?} got={e}");
        }
        let deep = format!("{}1{}", "[".repeat(40), "]".repeat(40));
        assert!(parse_json(&deep).unwrap_err().contains("嵌套过深"));
        let too_many = format!("[{}]", vec!["0"; 65_537].join(","));
        assert!(parse_json(&too_many).unwrap_err().contains("数组过长"));
        let too_long = format!("\"{}\"", "a".repeat(1_048_577));
        assert!(parse_json(&too_long).unwrap_err().contains("字符串过长"));
    }

    #[test]
    fn bounded_file_read_enforces_limit() {
        let tmp = TempDir::new("bounded");
        let p = tmp.path().join("input.bin");
        fs::write(&p, b"123456").unwrap();
        assert_eq!(read_file_limited(&p, 6).unwrap(), b"123456");
        let e = read_file_limited(&p, 5).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("超过大小上限"), "{e}");
    }
}
