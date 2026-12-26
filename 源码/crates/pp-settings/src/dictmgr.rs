//! T3.3 词库管理后端（无 UI 依赖，供设置程序词库页与单测使用）。
//!
//! - 内置库信息：`WubiIndex::embedded().tables()`（五笔字表条目/简码数/来源/许可证）；
//! - 用户词库统计/清空/导出：复用 `UserStore`/`export_user_rows`/`export_text`；
//! - 导入：通用文本词库（UTF-8/BOM、UTF-16 BOM、GB18030），复用
//!   `pp_dict::importer`（`import_text` + `apply_to_store`），
//!   写入 `user.ppjb`/`user.ppwb` 并生成 `<data>/import-report.json`；
//! - 大文件保护：文件 >100 MB 拒绝（`MAX_IMPORT_BYTES`，读取前按元数据大小拦截）；
//! - 自定义词库列表：`dict.custom` 逗号列表；停用项以 `!` 前缀编码（仅列表管理；
//!   TSF 多词典加载留后续）；导入 `.ppwb` 校验后复制到 `<data>/dict/` 并加入列表。

use encoding_rs::GB18030;
use pp_core::{WubiIndex, WubiPhrases};
use pp_dict::{
    apply_to_store, export_text, export_user_rows, import_text, validate_ppwb, ApplyStats,
    ImportDoc, ImportReport, PpwbDict, ReportContext, TextImportOptions, UserStore,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_IMPORT_BYTES: u64 = 100 * 1024 * 1024;
pub const REPORT_FILE: &str = "import-report.json";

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
        "内置五笔 86 词表：单字 {} / 词组 {}（简码 一级 {} / 二级 {} / 三级 {}；字根 {}）\r\n来源：{}（内嵌）\r\n许可证：{}",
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
}
