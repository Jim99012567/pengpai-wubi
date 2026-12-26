//! T1.10 导入器与用户词库集成测试：入库/重复导入幂等/保留已有高权重/合并 flags/干跑/
//! 墓碑复活/自动编码标记落盘（ppwb flags）/导出 round-trip（用户词库与 ppwb）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pp_dict::{
    apply_to_store, export_ppwb_rows, export_text, export_user_rows, import_text, parse_journal,
    validate_ppwb, ApplyStats, ImportReport, PpwbBuilder, PpwbDict, ReportContext,
    TextImportOptions, UserStore, ENTRY_FLAG_AUTO, ENTRY_FLAG_PHRASE, JOURNAL_FILE, SNAPSHOT_FILE,
    USER_FLAG_AUTO_CODED, USER_FLAG_IMPORTED, USER_FLAG_MANUAL, USER_FLAG_PINYIN_LEARN,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "pp_import_store_{}_{}_{}",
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

fn opts() -> TextImportOptions {
    TextImportOptions::default()
}

#[test]
fn apply_import_fresh_store_and_reimport_is_idempotent() {
    let tmp = TempDir::new("fresh");
    let mut store = UserStore::open(tmp.path(), 100).unwrap();
    let doc = import_text("abrk 节操\naajt 工蜂\n", &opts());
    assert_eq!(doc.stats.valid, 2);
    let apply = apply_to_store(&mut store, &doc.entries, 100, false).unwrap();
    assert_eq!(
        apply,
        ApplyStats {
            added: 2,
            updated: 0,
            unchanged: 0
        }
    );
    // entries 按文本 UTF-16 排序：工(U+5DE5) < 节(U+8282)
    let es = store.entries();
    assert_eq!(es.len(), 2);
    assert_eq!(es[0].text, "工蜂");
    assert_eq!(es[0].wubi_code, "aajt");
    assert_eq!(es[0].weight, 1);
    assert_eq!(es[0].flags, USER_FLAG_MANUAL | USER_FLAG_IMPORTED);
    assert_eq!(es[0].pinyin_key, "gong'feng");
    assert_eq!(es[0].updated_at, 100);
    assert_eq!(es[1].text, "节操");
    assert_eq!(es[1].wubi_code, "abrk");
    assert_eq!(es[1].pinyin_key, "jie'cao");

    store.flush(101).unwrap();
    let j = parse_journal(&fs::read(tmp.path().join(JOURNAL_FILE)).unwrap()).unwrap();
    assert_eq!(j.records.len(), 2);
    assert_eq!(j.tail_bytes, 0);
    let snap = fs::read(tmp.path().join(SNAPSHOT_FILE)).unwrap();
    validate_ppwb(&snap).unwrap();
    let pd = PpwbDict::open(tmp.path().join(SNAPSHOT_FILE)).unwrap();
    let r = pd.exact_range("aajt").unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(pd.entry_text(r.start).unwrap(), "工蜂");

    // 再次导入完全相同的内容：0 新增/0 更新/2 未变，且不产生任何写入（时间戳/日志/修订不变）
    let rev = store.revision();
    let apply2 = apply_to_store(&mut store, &doc.entries, 500, false).unwrap();
    assert_eq!(
        apply2,
        ApplyStats {
            added: 0,
            updated: 0,
            unchanged: 2
        }
    );
    assert_eq!(store.revision(), rev);
    let es2 = store.entries();
    assert_eq!(es2[0].updated_at, 100);
    assert_eq!(es2[1].updated_at, 100);
}

#[test]
fn apply_preserves_existing_higher_weight_and_merges_flags() {
    let tmp = TempDir::new("merge");
    let mut store = UserStore::open(tmp.path(), 10).unwrap();
    // 已有用户学习词：工蜂 学 5 次（PINYIN_LEARN，权重 5）
    let mut last = None;
    for _ in 0..5 {
        last = Some(
            store
                .learn_selection(
                    "工蜂",
                    Some("aajt"),
                    Some("gong'feng"),
                    USER_FLAG_PINYIN_LEARN,
                    50,
                )
                .unwrap(),
        );
    }
    assert_eq!(last.unwrap().weight, 5);
    // 已有导入词：节操 权重 2、flags 已含 IMPORTED|MANUAL
    store
        .upsert_word(
            "节操",
            Some("abrk"),
            Some("jie'cao"),
            2,
            USER_FLAG_MANUAL | USER_FLAG_IMPORTED,
            50,
        )
        .unwrap();
    // 已有低权重导入词：词甲（权重 1），导入给权重 5 → 取高
    store
        .upsert_word(
            "词甲",
            Some("abcd"),
            None,
            1,
            USER_FLAG_MANUAL | USER_FLAG_IMPORTED,
            50,
        )
        .unwrap();

    let doc = import_text("aajt 工蜂 1\nabrk 节操 1\nabcd 词甲 5\n", &opts());
    let apply = apply_to_store(&mut store, &doc.entries, 200, false).unwrap();
    // 工蜂：权重保持 5、flags 4|33=37（变化）→ updated；节操：权重 2/同 flags/同拼音 → unchanged；
    // 词甲：权重 1→5、pinyin 空→"ci'jia" → updated
    assert_eq!(
        apply,
        ApplyStats {
            added: 0,
            updated: 2,
            unchanged: 1
        }
    );
    let e = store.entry("工蜂", "aajt").unwrap();
    assert_eq!(e.weight, 5, "不覆盖已有更高权重");
    assert_eq!(
        e.flags,
        USER_FLAG_PINYIN_LEARN | USER_FLAG_MANUAL | USER_FLAG_IMPORTED
    );
    assert_eq!(e.pinyin_key, "gong'feng");
    assert_eq!(e.updated_at, 200);
    let e = store.entry("节操", "abrk").unwrap();
    assert_eq!((e.weight, e.updated_at), (2, 50), "未变词条不改时间戳");
    let e = store.entry("词甲", "abcd").unwrap();
    assert_eq!(e.weight, 5);
    assert_eq!(e.pinyin_key, "ci'jia");
}

#[test]
fn dry_run_does_not_modify_store() {
    let tmp = TempDir::new("dry");
    let mut store = UserStore::open(tmp.path(), 10).unwrap();
    store
        .learn_selection("原有词", Some("aaaa"), None, USER_FLAG_MANUAL, 20)
        .unwrap();
    let before = store.entries();
    let rev = store.revision();
    let pending = store.pending_ops();
    let doc = import_text("abcd 新词\neeee 另一词\n", &opts());
    let apply = apply_to_store(&mut store, &doc.entries, 100, true).unwrap();
    assert_eq!(apply, ApplyStats::default());
    assert_eq!(store.entries(), before);
    assert_eq!(store.revision(), rev);
    assert_eq!(store.pending_ops(), pending);
    assert!(store.entry("新词", "abcd").is_none());
}

#[test]
fn auto_coded_flags_in_store_and_ppwb() {
    let tmp = TempDir::new("autocode");
    let mut store = UserStore::open(tmp.path(), 100).unwrap();
    let doc = import_text("你好\n", &opts());
    assert_eq!(doc.layout, Some(pp_dict::TextLayout::WordOnly));
    assert!(doc.entries[0].auto_coded);
    let apply = apply_to_store(&mut store, &doc.entries, 100, false).unwrap();
    assert_eq!(apply.added, 1);
    let e = store.entry("你好", "wqvb").unwrap();
    assert_eq!(
        e.flags,
        USER_FLAG_MANUAL | USER_FLAG_IMPORTED | USER_FLAG_AUTO_CODED
    );
    assert_eq!(e.pinyin_key, "ni'hao");
    store.flush(101).unwrap();
    let pd = PpwbDict::open(tmp.path().join(SNAPSHOT_FILE)).unwrap();
    let r = pd.exact_range("wqvb").unwrap();
    assert_eq!(r.len(), 1);
    let ent = pd.entry(r.start).unwrap();
    assert_eq!(ent.flags, ENTRY_FLAG_PHRASE | ENTRY_FLAG_AUTO);
    let meta = pd.meta().to_string();
    assert!(meta.contains("source=user"));
    assert!(meta.contains("user.active=1"));
}

#[test]
fn import_resurrects_tombstone_with_import_weight() {
    let tmp = TempDir::new("resurrect");
    let mut store = UserStore::open(tmp.path(), 10).unwrap();
    store
        .upsert_word(
            "甲词",
            Some("abcd"),
            Some("jia'ci"),
            3,
            USER_FLAG_MANUAL,
            20,
        )
        .unwrap();
    assert!(store.delete_entry("甲词", Some("abcd"), 30).unwrap());
    assert!(store.is_deleted("甲词", "abcd"));
    let doc = import_text("abcd 甲词 1\n", &opts());
    let apply = apply_to_store(&mut store, &doc.entries, 100, false).unwrap();
    assert_eq!(
        apply,
        ApplyStats {
            added: 1,
            updated: 0,
            unchanged: 0
        }
    );
    let e = store.entry("甲词", "abcd").unwrap();
    assert_eq!(e.weight, 1);
    assert_eq!(e.flags, USER_FLAG_MANUAL | USER_FLAG_IMPORTED);
    assert_eq!(e.pinyin_key, "jia'ci");
}

#[test]
fn export_user_store_roundtrip() {
    let tmp = TempDir::new("roundtrip");
    let mut store = UserStore::open(tmp.path(), 100).unwrap();
    // 显式码导入 + 自动编码导入（词 编码 权重 导出格式混合）
    let doc1 = import_text("abrk\t节操\t2\naajt\t工蜂\t1\n", &opts());
    assert_eq!(doc1.layout, Some(pp_dict::TextLayout::CodeWord));
    apply_to_store(&mut store, &doc1.entries, 100, false).unwrap();
    let doc2 = import_text("你好\n", &opts());
    apply_to_store(&mut store, &doc2.entries, 100, false).unwrap();
    // 纯拼音用户词（无五笔码）：导出为 `-`，再导入会自动编码
    store
        .upsert_word(
            "纯拼音词",
            None,
            Some("chun'pin'yin'ci"),
            3,
            pp_dict::USER_FLAG_PINYIN_ONLY,
            100,
        )
        .unwrap();
    store.flush(101).unwrap();

    let rows = export_user_rows(&store);
    assert_eq!(rows.len(), 4);
    let text = export_text(&rows);
    assert_eq!(
        text,
        "你好\twqvb\t1\n工蜂\taajt\t1\n纯拼音词\t-\t3\n节操\tabrk\t2\n"
    );
    // 导出文本再解析：词 编码 权重 → WordCode 布局
    let back = import_text(&text, &opts());
    assert_eq!(back.layout, Some(pp_dict::TextLayout::WordCode));
    assert_eq!(back.stats.valid, 4);
    assert_eq!(back.stats.auto_coded, 1, "纯拼音词 `-` 自动编码为五笔码");
    let lookup = |doc: &pp_dict::ImportDoc, word: &str| -> pp_dict::ImportEntry {
        doc.entries
            .iter()
            .find(|e| e.text == word)
            .unwrap_or_else(|| panic!("缺 {word}"))
            .clone()
    };
    for (word, code, weight) in [
        ("你好", "wqvb", 1),
        ("工蜂", "aajt", 1),
        ("节操", "abrk", 2),
    ] {
        let e = lookup(&back, word);
        assert_eq!(e.wubi_code.as_deref(), Some(code), "{word}");
        assert_eq!(e.weight, weight, "{word}");
    }
    let pure = lookup(&back, "纯拼音词");
    assert_eq!(pure.weight, 3);
    assert!(pure.auto_coded);
    assert_eq!(pure.wubi_code.as_deref(), Some("xruy"));
    assert_eq!(pure.pinyin_key, "chun'pin'yin'ci");

    // 导入回全新用户目录：条目/码/权重/拼音一致
    let tmp2 = TempDir::new("roundtrip2");
    let mut store2 = UserStore::open(tmp2.path(), 300).unwrap();
    let apply = apply_to_store(&mut store2, &back.entries, 300, false).unwrap();
    assert_eq!(apply.added, 4);
    assert_eq!(store2.entry("工蜂", "aajt").unwrap().weight, 1);
    assert_eq!(store2.entry("节操", "abrk").unwrap().weight, 2);
    assert_eq!(store2.entry("节操", "abrk").unwrap().pinyin_key, "jie'cao");
    assert_eq!(store2.entry("你好", "wqvb").unwrap().pinyin_key, "ni'hao");
    assert_eq!(store2.entry("纯拼音词", "xruy").unwrap().weight, 3);
}

#[test]
fn export_ppwb_rows_and_import_back() {
    let mut b = PpwbBuilder::new();
    b.add("abrk", "节操", 2, 0).unwrap();
    b.add("aajt", "工蜂", 5, 0).unwrap();
    b.add("aaaa", "工", 1000, 0).unwrap();
    let built = b.build().unwrap();
    let dict = PpwbDict::from_vec(built.bytes).unwrap();
    let rows = export_ppwb_rows(&dict);
    assert_eq!(
        rows.iter()
            .map(|r| (r.word.as_str(), r.code.as_str(), r.weight))
            .collect::<Vec<_>>(),
        vec![
            ("工", "aaaa", 1000),
            ("工蜂", "aajt", 5),
            ("节操", "abrk", 2)
        ]
    );
    let text = export_text(&rows);
    assert_eq!(text, "工\taaaa\t1000\n工蜂\taajt\t5\n节操\tabrk\t2\n");
    let doc = import_text(&text, &opts());
    assert_eq!(doc.layout, Some(pp_dict::TextLayout::WordCode));
    assert_eq!(doc.stats.valid, 3);
    assert_eq!(doc.entries[0].weight, 1000);
    assert_eq!(doc.entries[2].wubi_code.as_deref(), Some("abrk"));
}

#[test]
fn report_from_realistic_flow_roundtrips_document_counts() {
    let tmp = TempDir::new("report");
    let mut store = UserStore::open(tmp.path(), 1800000000).unwrap();
    let text = "# 注释\nabrk 节操\nbad! 词\n你好\n";
    let doc = import_text(
        text,
        &TextImportOptions {
            allow_comments: true,
            auto_code: true,
            default_weight: 1,
        },
    );
    // 混合单列/双列：布局 CodeWord；bad! 非法码；你好 为单字段 → invalid_fields
    assert_eq!(doc.stats.read, 3);
    assert_eq!(doc.stats.valid, 1);
    assert_eq!(doc.stats.invalid_code, 1);
    assert_eq!(doc.stats.invalid_fields, 1);
    let apply = apply_to_store(&mut store, &doc.entries, 1800000000, false).unwrap();
    let report = ImportReport::from_doc(
        &doc,
        ReportContext {
            source: "text".into(),
            input: "sample.txt".into(),
            encoding: Some("utf-8".into()),
            dry_run: false,
        },
        apply,
    );
    let json = report.to_json();
    // 独立 JSON 结构片段检查（Python 侧另有 json.loads 全量校验）
    assert!(json.contains("\"read\": 3,"));
    assert!(json.contains("\"valid\": 1,"));
    assert!(json.contains("\"invalid_code\": 1,"));
    assert!(json.contains("\"invalid_fields\": 1,"));
    assert!(json.contains("\"store_added\": 1,"));
    assert!(json.contains("\"samples\": ["));
    assert!(json.contains("\"text\": \"节操\""));
}
