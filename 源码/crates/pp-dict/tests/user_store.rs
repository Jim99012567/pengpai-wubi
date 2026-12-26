//! T1.9 用户词库集成测试：持久化/重开、20 条/5 秒节流、日志重放与崩溃恢复（截断/坏 CRC/
//! 坏快照/日志损坏回退 ppwb）、跨进程合并与墓碑不复活、同秒 tie-break、多线程并发合并。

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::thread;

use pp_dict::{
    parse_journal, seed_default_store_if_missing, validate_ppwb, Entry, ParsedJournal, PpwbDict,
    UserError, UserStore, ENTRY_FLAG_AUTO, ENTRY_FLAG_PHRASE, JOURNAL_FILE, LOCK_FILE,
    OP_TOMBSTONE, OP_UPSERT, SNAPSHOT_FILE, THROTTLE_INTERVAL_SECS, THROTTLE_OPS,
    USER_FLAG_AUTO_CODED, USER_FLAG_IMPORTED, USER_FLAG_MANUAL, USER_FLAG_PINYIN_LEARN,
    USER_FLAG_PINYIN_ONLY, USER_WEIGHT_MAX,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "pp_user_store_{}_{}_{}",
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

fn journal(dir: &Path) -> ParsedJournal {
    let bytes = fs::read(dir.join(JOURNAL_FILE)).unwrap();
    parse_journal(&bytes).unwrap()
}

fn snapshot_meta(dir: &Path) -> String {
    let bytes = fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
    let h = validate_ppwb(&bytes).unwrap();
    let s = h.meta_off as usize;
    let e = s + h.meta_bytes as usize;
    String::from_utf8(bytes[s..e].to_vec()).unwrap()
}

fn meta_val(meta: &str, key: &str) -> Option<String> {
    meta.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")).map(|v| v.to_string()))
}

fn ppwb_entry_at(dir: &Path, code: &str) -> (Entry, String) {
    let d = PpwbDict::open(dir.join(SNAPSHOT_FILE)).unwrap();
    let range = d.exact_range(code).expect("码不存在");
    assert_eq!(range.len(), 1, "code={code}");
    let idx = range.start;
    (d.entry(idx).unwrap(), d.entry_text(idx).unwrap())
}

#[test]
fn lifecycle_persist_flush_and_reopen() {
    let tmp = TempDir::new("lifecycle");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 1000).unwrap();
    assert!(s.is_empty());
    assert_eq!(s.revision(), 0);
    assert_eq!(s.pending_ops(), 0);

    // 学习 你好 两次：weight 1 → 2；第二次更新拼音键（非空则更新）
    let e1 = s
        .learn_selection(
            "你好",
            Some("wqvb"),
            Some("ni'hao"),
            USER_FLAG_PINYIN_LEARN,
            1000,
        )
        .unwrap();
    assert_eq!(
        (e1.weight, e1.updated_at, e1.flags),
        (1, 1000, USER_FLAG_PINYIN_LEARN)
    );
    let e2 = s
        .learn_selection("你好", Some("wqvb"), None, USER_FLAG_PINYIN_LEARN, 1005)
        .unwrap();
    assert_eq!((e2.weight, e2.updated_at), (2, 1005));
    assert_eq!(e2.pinyin_key, "ni'hao");

    // 造词面板/导入：显式权重 5 + AUTO_CODED
    let e3 = s
        .upsert_word(
            "鹏派五笔",
            Some("eigt"),
            Some("peng'pai'wu'bi"),
            5,
            USER_FLAG_MANUAL | USER_FLAG_IMPORTED | USER_FLAG_AUTO_CODED,
            1010,
        )
        .unwrap();
    assert_eq!(e3.weight, 5);
    assert_eq!(s.pending_ops(), 3);
    assert_eq!(s.revision(), 3);

    // 未 flush：日志已追加 3 条 ✔；ppwb 尚未生成
    assert!(!dir.join(SNAPSHOT_FILE).exists());
    let j = journal(dir);
    assert_eq!(j.records.len(), 3);
    assert_eq!(j.tail_bytes, 0);
    assert_eq!(
        j.records.iter().map(|r| r.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(j.records[0].op, OP_UPSERT);
    assert_eq!(j.records[1].weight, 2);
    assert_eq!(j.records[2].text, "鹏派五笔");
    assert_eq!(j.records[2].pinyin_key, "peng'pai'wu'bi");

    // 排序：文本 UTF-16 码序（你 U+4F60 < 鹏 U+9E4F）
    let entries = s.entries();
    assert_eq!(
        entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
        vec!["你好", "鹏派五笔"]
    );

    s.flush(1020).unwrap();
    assert_eq!(s.pending_ops(), 0);
    assert_eq!(s.last_flush_at(), 1020);

    // 快照：2 条，flags/weight/extra(updated_at 低 32 位) 映射正确，meta 完整
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "source").as_deref(), Some("user"));
    assert_eq!(meta_val(&meta, "user.schema").as_deref(), Some("1"));
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("3"));
    assert_eq!(meta_val(&meta, "user.active").as_deref(), Some("2"));
    assert_eq!(meta_val(&meta, "user.tombstones").as_deref(), Some("0"));
    assert_eq!(meta_val(&meta, "entry_count").as_deref(), Some("2"));
    let (ent, text) = ppwb_entry_at(dir, "wqvb");
    assert_eq!(text, "你好");
    assert_eq!(ent.weight, 2);
    assert_eq!(ent.flags, ENTRY_FLAG_PHRASE);
    assert_eq!(ent.extra, 1005);
    let (ent, text) = ppwb_entry_at(dir, "eigt");
    assert_eq!(text, "鹏派五笔");
    assert_eq!(ent.weight, 5);
    assert_eq!(ent.flags, ENTRY_FLAG_PHRASE | ENTRY_FLAG_AUTO);
    assert_eq!(ent.extra, 1010);

    // 压缩后的日志：仅 2 条（每词条最新），seq 保留，按 文本 UTF-16 排序
    let j = journal(dir);
    assert_eq!(j.tail_bytes, 0);
    assert_eq!(j.records.len(), 2);
    assert_eq!(
        j.records
            .iter()
            .map(|r| (r.text.as_str(), r.seq, r.weight, r.op))
            .collect::<Vec<_>>(),
        vec![("你好", 2, 2, OP_UPSERT), ("鹏派五笔", 3, 5, OP_UPSERT)]
    );

    // 重开：状态一致、无待刷新、无需重写
    let mut s2 = UserStore::open(dir, 1030).unwrap();
    assert_eq!(s2.entries(), entries);
    assert_eq!(s2.revision(), 3);
    assert_eq!(s2.pending_ops(), 0);
    assert!(!s2.refresh_if_changed().unwrap());
    // 无变更 flush 不改文件
    let before = fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
    s2.flush(1035).unwrap();
    assert_eq!(fs::read(dir.join(SNAPSHOT_FILE)).unwrap(), before);
    assert_eq!(s2.last_flush_at(), 1035);
}

#[test]
fn weight_cap_and_entry_validation() {
    let tmp = TempDir::new("cap");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 0).unwrap();
    // 显式权重封顶值 + 再学习仍封顶 65535
    let e = s
        .upsert_word(
            "顶格",
            Some("abcd"),
            None,
            USER_WEIGHT_MAX,
            USER_FLAG_MANUAL,
            1,
        )
        .unwrap();
    assert_eq!(e.weight, USER_WEIGHT_MAX);
    let e = s
        .learn_selection("顶格", Some("abcd"), None, USER_FLAG_MANUAL, 2)
        .unwrap();
    assert_eq!(e.weight, USER_WEIGHT_MAX);

    // 非法参数
    assert!(matches!(
        s.upsert_word("词", None, None, 0, USER_FLAG_MANUAL, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.upsert_word("词", None, None, USER_WEIGHT_MAX + 1, USER_FLAG_MANUAL, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.learn_selection("", None, None, USER_FLAG_MANUAL, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.learn_selection("含 空格", None, None, USER_FLAG_MANUAL, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.learn_selection("词", Some("ABCD"), None, USER_FLAG_MANUAL, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.learn_selection("词", Some("abcde"), None, USER_FLAG_MANUAL, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.learn_selection("词", None, Some("ni''hao"), USER_FLAG_MANUAL, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.learn_selection("词", Some("abcd"), None, USER_FLAG_PINYIN_ONLY, 3),
        Err(UserError::InvalidArgument(_))
    ));
    assert!(matches!(
        s.learn_selection("词", None, None, 0x8000, 3),
        Err(UserError::InvalidArgument(_))
    ));
    // 失败操作不写日志、不改状态（此前已有 upsert + learn 两条写操作）
    assert_eq!(s.pending_ops(), 2);
    assert_eq!(s.revision(), 2);
    assert_eq!(s.len(), 1);
    // 仅拼音词（无五笔码）可入 store，但不进 ppwb 快照
    let e = s
        .upsert_word(
            "纯拼音",
            None,
            Some("chun'pin'yin"),
            3,
            USER_FLAG_PINYIN_ONLY,
            10,
        )
        .unwrap();
    assert!(e.is_pinyin_only());
    s.flush(11).unwrap();
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.active").as_deref(), Some("2"));
    assert_eq!(meta_val(&meta, "entry_count").as_deref(), Some("1"));
    assert!(PpwbDict::open(dir.join(SNAPSHOT_FILE))
        .unwrap()
        .exact_range("abcd")
        .is_some());
}

#[test]
fn throttle_20_ops_or_5_seconds() {
    let tmp = TempDir::new("throttle");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 1000).unwrap();

    // 时间阈值：1 条操作，4 秒未到、5 秒整触发
    s.learn_selection("节流", Some("aaaa"), None, USER_FLAG_MANUAL, 1000)
        .unwrap();
    assert_eq!(s.pending_ops(), 1);
    assert!(!s.needs_flush(1000 + THROTTLE_INTERVAL_SECS - 1));
    assert!(!s.maybe_flush(1004).unwrap());
    assert!(!dir.join(SNAPSHOT_FILE).exists());
    assert!(s.needs_flush(1005));
    assert!(s.maybe_flush(1005).unwrap());
    assert_eq!(s.pending_ops(), 0);
    assert_eq!(s.last_flush_at(), 1005);
    assert!(dir.join(SNAPSHOT_FILE).exists());
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("1"));

    // 条数阈值：19 条不触发（时间未到），第 20 条触发
    for i in 0..(THROTTLE_OPS - 1) {
        s.learn_selection(
            "节流",
            Some("aaaa"),
            None,
            USER_FLAG_MANUAL,
            1006 + u64::from(i),
        )
        .unwrap();
    }
    assert_eq!(s.pending_ops(), 19);
    assert!(!s.needs_flush(1006));
    assert!(!s.maybe_flush(1006).unwrap());
    let rev_before = s.revision();
    assert_eq!(rev_before, 1 + 19);
    // 快照仍旧（revision 1）
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("1"));
    s.learn_selection("节流", Some("aaaa"), None, USER_FLAG_MANUAL, 1025)
        .unwrap();
    assert_eq!(s.pending_ops(), 20);
    assert!(s.needs_flush(1025));
    assert!(s.maybe_flush(1025).unwrap());
    assert_eq!(s.pending_ops(), 0);
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("21"));
    assert_eq!(meta_val(&meta, "user.active").as_deref(), Some("1"));
    let (ent, _) = ppwb_entry_at(dir, "aaaa");
    assert_eq!(ent.weight, 21);
    // 再调用 maybe_flush：无待写 → 不触发
    assert!(!s.maybe_flush(2000).unwrap());
}

#[test]
fn journal_replay_and_torn_tail_recovery() {
    let tmp = TempDir::new("torn");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 100).unwrap();
    // 2 条并 flush（快照 rev 2）
    for (i, (text, code)) in [("甲词", "aaaa"), ("乙词", "bbbb")].iter().enumerate() {
        s.learn_selection(text, Some(code), None, USER_FLAG_MANUAL, 101 + i as u64)
            .unwrap();
    }
    s.flush(110).unwrap();
    // 再学 2 条不 flush（仅日志，rev 4）
    s.learn_selection("丙词", Some("cccc"), None, USER_FLAG_MANUAL, 111)
        .unwrap();
    s.learn_selection("丁词", Some("dddd"), None, USER_FLAG_MANUAL, 112)
        .unwrap();
    drop(s);

    // 重开：日志重放得到 4 条；快照仍是 rev 2（脏，待刷新）
    let mut s2 = UserStore::open(dir, 120).unwrap();
    assert_eq!(s2.len(), 4);
    assert_eq!(s2.revision(), 4);
    assert!(s2.entry("丙词", "cccc").is_some());
    assert!(s2.entry("丁词", "dddd").is_some());
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("2"));
    // 无新操作但快照过期 → flush 也会重写快照
    s2.flush(121).unwrap();
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("4"));
    assert_eq!(meta_val(&meta, "user.active").as_deref(), Some("4"));
    // 日志压缩为 4 条
    assert_eq!(journal(dir).records.len(), 4);
    drop(s2);

    // 追加 2 条不 flush（seq 5/6），然后截断最后一条记录中间 → 重开恢复前 5 条
    let mut s3 = UserStore::open(dir, 130).unwrap();
    s3.learn_selection("戊词", Some("eeee"), None, USER_FLAG_MANUAL, 131)
        .unwrap();
    s3.learn_selection("己词", Some("ffff"), None, USER_FLAG_MANUAL, 132)
        .unwrap();
    drop(s3);
    let full = fs::read(dir.join(JOURNAL_FILE)).unwrap();
    let cut = full.len() - 7; // 落在最后一条记录内部（载荷/CRC 区）
    fs::write(dir.join(JOURNAL_FILE), &full[..cut]).unwrap();
    let mut s4 = UserStore::open(dir, 140).unwrap();
    assert_eq!(s4.len(), 5, "截断尾部应丢弃残缺记录");
    assert!(s4.entry("戊词", "eeee").is_some());
    assert!(s4.entry("己词", "ffff").is_none());
    assert_eq!(s4.revision(), 5);
    // 损坏仍存在（open 不写盘）；下一次写操作前截断修复尾部再追加
    let raw = fs::read(dir.join(JOURNAL_FILE)).unwrap();
    assert_eq!(raw.len(), cut);
    s4.learn_selection("庚词", Some("gggg"), None, USER_FLAG_MANUAL, 141)
        .unwrap();
    let j = journal(dir);
    assert_eq!(j.tail_bytes, 0, "追加后尾部垃圾被截断修复");
    assert_eq!(j.records.len(), 6);
    assert_eq!(j.records.last().unwrap().text, "庚词");
    assert_eq!(j.records.last().unwrap().seq, 6);
    // 重开一致
    let s5 = UserStore::open(dir, 150).unwrap();
    assert_eq!(s5.len(), 6);
    assert!(s5.entry("己词", "ffff").is_none());
    assert!(s5.entry("庚词", "gggg").is_some());
}

#[test]
fn bad_crc_tail_and_corrupt_snapshot_recovery() {
    let tmp = TempDir::new("badcrc");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 100).unwrap();
    s.learn_selection("词一", Some("aaaa"), None, USER_FLAG_MANUAL, 101)
        .unwrap();
    s.flush(102).unwrap();
    s.learn_selection("词二", Some("bbbb"), None, USER_FLAG_MANUAL, 103)
        .unwrap();
    s.learn_selection("词三", Some("cccc"), None, USER_FLAG_MANUAL, 104)
        .unwrap();
    drop(s);

    // 翻转最后一条记录 CRC 的 1 个 bit → 该记录被丢弃，前面仍有效
    let mut raw = fs::read(dir.join(JOURNAL_FILE)).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 0x80;
    fs::write(dir.join(JOURNAL_FILE), &raw).unwrap();
    let mut s2 = UserStore::open(dir, 110).unwrap();
    assert_eq!(s2.len(), 2);
    assert!(s2.entry("词一", "aaaa").is_some());
    assert!(s2.entry("词二", "bbbb").is_some());
    assert!(s2.entry("词三", "cccc").is_none());
    assert_eq!(s2.revision(), 2);
    // 追加新词修复尾部
    s2.learn_selection("词四", Some("dddd"), None, USER_FLAG_MANUAL, 111)
        .unwrap();
    assert_eq!(journal(dir).tail_bytes, 0);

    // 快照损坏（翻 1 字节）：仍可从日志加载；flush 重建出合法快照
    s2.flush(112).unwrap();
    let mut snap = fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
    let idx = snap.len() / 2;
    snap[idx] ^= 0x01;
    fs::write(dir.join(SNAPSHOT_FILE), &snap).unwrap();
    assert!(validate_ppwb(&snap).is_err());
    let mut s3 = UserStore::open(dir, 120).unwrap();
    assert_eq!(s3.len(), 3);
    assert!(s3.entry("词四", "dddd").is_some());
    s3.flush(121).unwrap();
    assert!(validate_ppwb(&fs::read(dir.join(SNAPSHOT_FILE)).unwrap()).is_ok());
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("3"));
}

#[test]
fn corrupt_journal_header_falls_back_to_ppwb_snapshot() {
    let tmp = TempDir::new("fallback");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 100).unwrap();
    s.upsert_word(
        "你好",
        Some("wqvb"),
        Some("ni'hao"),
        7,
        USER_FLAG_MANUAL | USER_FLAG_AUTO_CODED,
        101,
    )
    .unwrap();
    s.upsert_word(
        "鹏派五笔",
        Some("eigt"),
        Some("peng'pai'wu'bi"),
        5,
        USER_FLAG_MANUAL,
        102,
    )
    .unwrap();
    s.upsert_word("将被删", Some("abcd"), None, 1, USER_FLAG_MANUAL, 103)
        .unwrap();
    s.delete_entry("将被删", Some("abcd"), 104).unwrap();
    s.flush(105).unwrap();
    drop(s);

    // 把日志 Header 魔数改坏（模拟 Header 损坏）→ 回退 ppwb 快照
    let mut jb = fs::read(dir.join(JOURNAL_FILE)).unwrap();
    jb[0] = b'X';
    fs::write(dir.join(JOURNAL_FILE), &jb).unwrap();

    let mut s2 = UserStore::open(dir, 200).unwrap();
    // ppwb 仅含 active 五笔词条（2 条）：五笔词条恢复（文本/码/权重/updated_at 存于 extra），
    // 拼音键按单字主音重建，flags 映射 MANUAL|AUTO_CODED；墓碑（将被删）无法从快照恢复。
    assert_eq!(s2.len(), 2);
    assert_eq!(s2.revision(), 2);
    let e = s2.entry("你好", "wqvb").unwrap();
    assert_eq!(e.weight, 7);
    assert_eq!(e.updated_at, 101);
    assert_eq!(e.flags, USER_FLAG_MANUAL | USER_FLAG_AUTO_CODED);
    assert_eq!(e.pinyin_key, "ni'hao");
    let e = s2.entry("鹏派五笔", "eigt").unwrap();
    assert_eq!(e.weight, 5);
    assert_eq!(e.flags, USER_FLAG_MANUAL);
    assert_eq!(e.pinyin_key, "peng'pai'wu'bi");
    assert!(s2.entry("将被删", "abcd").is_none());

    // 下一次写操作整写压缩日志（含新词），而不是在坏日志后追加
    s2.learn_selection("新词", Some("hhhh"), None, USER_FLAG_MANUAL, 201)
        .unwrap();
    let j = journal(dir);
    assert_eq!(j.tail_bytes, 0);
    assert_eq!(j.records.len(), 3);
    assert_eq!(j.records.iter().filter(|r| r.text == "新词").count(), 1);
    s2.flush(202).unwrap();
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.active").as_deref(), Some("3"));
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("3"));

    // 两文件都损坏/缺失 → 空库但不报错、可正常学习
    let tmp2 = TempDir::new("bothbad");
    fs::write(tmp2.path().join(JOURNAL_FILE), b"not a journal").unwrap();
    fs::write(tmp2.path().join(SNAPSHOT_FILE), b"not a snapshot").unwrap();
    let mut s3 = UserStore::open(tmp2.path(), 1).unwrap();
    assert!(s3.is_empty());
    s3.learn_selection("重启词", Some("kkkk"), None, USER_FLAG_MANUAL, 2)
        .unwrap();
    assert_eq!(s3.len(), 1);
    s3.flush(3).unwrap();
    assert!(validate_ppwb(&fs::read(tmp2.path().join(SNAPSHOT_FILE)).unwrap()).is_ok());
}

#[test]
fn crash_between_snapshot_and_journal_compaction_is_consistent() {
    let tmp = TempDir::new("crash_order");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 100).unwrap();
    s.learn_selection("甲", Some("aaaa"), None, USER_FLAG_MANUAL, 101)
        .unwrap();
    s.learn_selection("乙", Some("bbbb"), None, USER_FLAG_MANUAL, 102)
        .unwrap();
    s.flush(103).unwrap();
    let snap_rev2 = fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
    s.learn_selection("丙", Some("cccc"), None, USER_FLAG_MANUAL, 104)
        .unwrap();
    // 此刻快照 rev2 + 日志（压缩的甲乙 + 追加的丙）
    let journal_old = fs::read(dir.join(JOURNAL_FILE)).unwrap();
    let j_old_parsed = parse_journal(&journal_old).unwrap();
    assert_eq!(j_old_parsed.records.len(), 3);
    s.flush(105).unwrap();
    let journal_new = fs::read(dir.join(JOURNAL_FILE)).unwrap();
    let snap_rev3 = fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
    drop(s);

    // 场景 1：快照已换新（rev3）但日志替换前崩溃（日志仍是旧版）→ 重放旧日志得到同一状态
    fs::write(dir.join(SNAPSHOT_FILE), &snap_rev3).unwrap();
    fs::write(dir.join(JOURNAL_FILE), &journal_old).unwrap();
    let s1 = UserStore::open(dir, 110).unwrap();
    assert_eq!(s1.len(), 3);
    assert_eq!(s1.revision(), 3);
    assert!(s1.entry("丙", "cccc").is_some());
    drop(s1);

    // 场景 2：日志已换新（rev3 压缩）但快照还是旧的（rev2）→ 日志权威；快照被判脏并在 flush 重建
    fs::write(dir.join(SNAPSHOT_FILE), &snap_rev2).unwrap();
    fs::write(dir.join(JOURNAL_FILE), &journal_new).unwrap();
    let mut s2 = UserStore::open(dir, 120).unwrap();
    assert_eq!(s2.len(), 3);
    assert_eq!(s2.revision(), 3);
    assert!(s2.entry("丙", "cccc").is_some());
    assert_eq!(
        meta_val(&snapshot_meta(dir), "user.revision").as_deref(),
        Some("2")
    );
    s2.flush(121).unwrap();
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.revision").as_deref(), Some("3"));
    assert_eq!(meta_val(&meta, "user.active").as_deref(), Some("3"));
}

#[test]
fn cross_process_merge_and_tombstone_never_resurrects() {
    let tmp = TempDir::new("xproc");
    let dir = tmp.path();
    // 两个独立 store 实例模拟两个宿主进程（文件锁按句柄互斥）
    let mut a = UserStore::open(dir, 100).unwrap();
    let mut b = UserStore::open(dir, 100).unwrap();

    // 1) A 学词并 flush；B（内存陈旧）随后学词 → 写入前锁内合并 A 的改动
    a.learn_selection("甲词", Some("aaaa"), None, USER_FLAG_MANUAL, 101)
        .unwrap();
    a.flush(102).unwrap();
    b.learn_selection("乙词", Some("bbbb"), None, USER_FLAG_MANUAL, 103)
        .unwrap();
    b.flush(104).unwrap();
    assert!(b.entry("甲词", "aaaa").is_some(), "B 写前应已合并 A 的词");
    assert!(b.entry("乙词", "bbbb").is_some());
    drop(a);
    let c = UserStore::open(dir, 110).unwrap();
    assert_eq!(c.len(), 2);
    assert!(c.entry("甲词", "aaaa").is_some());
    assert!(c.entry("乙词", "bbbb").is_some());
    drop(c);

    // 2) A 重新打开（有甲乙）学丙；B 陈旧时学丁 → B 合并丙
    let mut a = UserStore::open(dir, 120).unwrap();
    a.learn_selection("丙词", Some("cccc"), None, USER_FLAG_MANUAL, 121)
        .unwrap();
    a.flush(122).unwrap();
    b.learn_selection("丁词", Some("dddd"), None, USER_FLAG_MANUAL, 123)
        .unwrap();
    assert!(b.entry("丙词", "cccc").is_some(), "B 写前应已合并 A 的丙词");
    b.flush(124).unwrap();

    // 3) A 刷新看到丁词后删除；B 内存里仍有 active 丁词
    assert!(a.refresh_if_changed().unwrap());
    assert!(a.entry("丁词", "dddd").is_some());
    assert!(a.delete_entry("丁词", Some("dddd"), 125).unwrap());
    a.flush(126).unwrap();
    assert!(a.is_deleted("丁词", "dddd"));
    assert!(b.entry("丁词", "dddd").is_some(), "B 刷新前仍持有旧状态");
    // B 即使不学新词，直接 flush 也只先合并墓碑，不得把丁词写回
    b.flush(127).unwrap();
    assert!(b.entry("丁词", "dddd").is_none());
    assert!(b.is_deleted("丁词", "dddd"));
    // B 再做别的操作也不复活
    b.learn_selection("戊词", Some("eeee"), None, USER_FLAG_MANUAL, 128)
        .unwrap();
    b.flush(129).unwrap();
    drop(a);
    drop(b);

    let d = UserStore::open(dir, 140).unwrap();
    assert_eq!(d.len(), 4); // 甲乙丙戊
    assert!(d.entry("甲词", "aaaa").is_some());
    assert!(d.entry("乙词", "bbbb").is_some());
    assert!(d.entry("丙词", "cccc").is_some());
    assert!(d.entry("戊词", "eeee").is_some());
    assert!(d.entry("丁词", "dddd").is_none());
    assert!(d.is_deleted("丁词", "dddd"));
    assert_eq!(d.tombstone_count(), 1);
    // 压缩日志保留墓碑；快照不含墓碑词条
    let j = journal(dir);
    assert!(j
        .records
        .iter()
        .any(|r| r.text == "丁词" && r.op == OP_TOMBSTONE));
    let meta = snapshot_meta(dir);
    assert_eq!(meta_val(&meta, "user.tombstones").as_deref(), Some("1"));
    let snap = PpwbDict::open(dir.join(SNAPSHOT_FILE)).unwrap();
    assert!(snap.exact_range("dddd").unwrap().is_empty());
    assert_eq!(snap.exact_range("aaaa").unwrap().len(), 1);
    drop(snap);
    drop(d);

    // 4) 同秒 tie-break：删除（ts=200, seq 高）胜过旧 active（ts=200, seq 低）；
    //    再学习（ts=200, seq 更高）复活；陈旧进程写入更早时钟的其他词不得复活墓碑
    let tmp2 = TempDir::new("samesecond");
    let dir2 = tmp2.path();
    let mut g = UserStore::open(dir2, 200).unwrap();
    g.learn_selection("同秒词", Some("ffff"), None, USER_FLAG_MANUAL, 200)
        .unwrap();
    g.flush(200).unwrap();
    let mut h = UserStore::open(dir2, 200).unwrap();
    assert!(h.delete_entry("同秒词", Some("ffff"), 200).unwrap());
    h.flush(200).unwrap();
    drop(h);
    assert!(g.entry("同秒词", "ffff").is_some(), "g 仍持有旧 active");
    let other = g
        .learn_selection("别的词", Some("gggg"), None, USER_FLAG_MANUAL, 150)
        .unwrap();
    assert_eq!(other.updated_at, 150);
    g.flush(150).unwrap();
    assert!(g.is_deleted("同秒词", "ffff"));
    assert!(g.entry("同秒词", "ffff").is_none());
    // 再次学习同秒词（ts=200=max(now,old)=200、seq 最大）→ 复活
    let revived = g
        .learn_selection("同秒词", Some("ffff"), None, USER_FLAG_MANUAL, 200)
        .unwrap();
    assert_eq!(revived.weight, 1);
    assert!(g.entry("同秒词", "ffff").is_some());
    assert!(!g.is_deleted("同秒词", "ffff"));
    g.flush(200).unwrap();
    let k = UserStore::open(dir2, 210).unwrap();
    assert!(k.entry("同秒词", "ffff").is_some());
    assert_eq!(k.entry("同秒词", "ffff").unwrap().weight, 1);
    assert_eq!(k.tombstone_count(), 0);
    drop(k);

    // 5) delete 不存在的词也写墓碑（防旧快照/第三进程复活）
    let mut m = UserStore::open(dir2, 300).unwrap();
    assert!(!m.delete_entry("从未存在", Some("zzzz"), 300).unwrap());
    assert!(m.is_deleted("从未存在", "zzzz"));
    m.flush(301).unwrap();
    let n = UserStore::open(dir2, 310).unwrap();
    assert!(n.is_deleted("从未存在", "zzzz"));
    assert_eq!(n.tombstone_count(), 1);
}

#[test]
fn concurrent_threads_merge_all_entries_and_weights() {
    let tmp = TempDir::new("threads");
    let dir = tmp.path().to_path_buf();
    let _ = UserStore::open(&dir, 1000).unwrap();
    let mut handles = Vec::new();
    for tid in 0..4u32 {
        let dir = dir.clone();
        handles.push(thread::spawn(move || {
            let mut s = UserStore::open(&dir, 1000 + u64::from(tid)).unwrap();
            for j in 0..25u32 {
                let text = format!("词{tid}-{j:02}");
                s.learn_selection(
                    &text,
                    Some("abcd"),
                    None,
                    USER_FLAG_MANUAL,
                    1006 + u64::from(j),
                )
                .unwrap();
                // 中途穿插一次节流刷新（与其它线程的写并发），其余等结尾 flush 以控制 4MB 级快照写盘次数
                if j == 12 {
                    s.maybe_flush(1006 + u64::from(j)).unwrap();
                }
            }
            // 共享词：4 线程各学 10 次 → 总权重 40
            let mut last = 0;
            for k in 0..10u32 {
                last = s
                    .learn_selection(
                        "共同词",
                        Some("gggg"),
                        Some("gong'tong'ci"),
                        USER_FLAG_MANUAL,
                        2000 + u64::from(k),
                    )
                    .unwrap()
                    .weight;
            }
            s.flush(2100).unwrap();
            last
        }));
    }
    let observed: Vec<u32> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    // 并发下各线程最后一次看到的权重 ≤ 40，且最后完成者看到 40（不丢更新、不重复计数）
    assert!(observed.iter().all(|&w| w <= 40));
    assert_eq!(observed.iter().max().copied(), Some(40));

    let s = UserStore::open(dir.as_path(), 3000).unwrap();
    assert_eq!(s.len(), 4 * 25 + 1);
    for tid in 0..4u32 {
        for j in 0..25u32 {
            let text = format!("词{tid}-{j:02}");
            let e = s
                .entry(&text, "abcd")
                .unwrap_or_else(|| panic!("缺 {text}"));
            assert_eq!(e.weight, 1);
            assert_eq!(e.flags, USER_FLAG_MANUAL);
        }
    }
    let common = s.entry("共同词", "gggg").unwrap();
    assert_eq!(common.weight, 40);
    assert_eq!(common.pinyin_key, "gong'tong'ci");
    // 日志/快照均完整合法
    let j = journal(dir.as_path());
    assert_eq!(j.tail_bytes, 0);
    assert_eq!(j.records.len(), 4 * 25 + 1);
    let meta = snapshot_meta(dir.as_path());
    assert_eq!(meta_val(&meta, "user.active").as_deref(), Some("101"));
    let rev: u64 = meta_val(&meta, "user.revision").unwrap().parse().unwrap();
    assert_eq!(rev, s.revision());
}

#[test]
fn user_lookup_hits_basic() {
    let tmp = TempDir::new("hits");
    let mut s = UserStore::open(tmp.path(), 1000).unwrap();
    // 自定义多字词（全拼 → 派生全拼 + 简拼）
    s.upsert_word(
        "鹏派五笔",
        Some("eigt"),
        Some("peng'pai'wu'bi"),
        1,
        USER_FLAG_MANUAL,
        1000,
    )
    .unwrap();
    // 单字
    s.upsert_word("你", Some("wqiy"), Some("ni"), 2, USER_FLAG_MANUAL, 1000)
        .unwrap();
    // 仅拼音词（无五笔码）
    s.upsert_word(
        "纯拼音",
        None,
        Some("chun'pin'yin"),
        3,
        USER_FLAG_PINYIN_ONLY,
        1000,
    )
    .unwrap();

    // bonus：weight*8 + recency(16)
    assert_eq!(s.bonus_at("鹏派五笔", 1000), 8 + 16);
    assert_eq!(s.bonus_at("你", 1000), 16 + 16);
    assert_eq!(s.bonus_at("不存在", 1000), 0);
    let b = s.boost(1000);
    use pp_core::CandidateBoost;
    assert_eq!(b.bonus("纯拼音"), 24 + 16);
    // 7 天后 recency=0
    assert_eq!(s.bonus_at("鹏派五笔", 1000 + 604_801), 8);

    // 拼音命中（原始权重 0）
    let full = s.pinyin_hits("peng'pai'wu'bi", 1, true, 30);
    assert_eq!(full.len(), 1);
    assert_eq!(full[0].text, "鹏派五笔");
    assert_eq!(full[0].kind, 1);
    assert_eq!(full[0].weight, 0);
    let init = s.pinyin_hits("ppwb", 2, true, 30);
    assert_eq!(init.len(), 1);
    assert_eq!(init[0].text, "鹏派五笔");
    assert_eq!(init[0].key, "ppwb");
    // 前缀（全拼/简拼/单字）
    let pref = s.pinyin_hits("peng'pai", 1, false, 30);
    assert_eq!(pref.len(), 1);
    let pref_i = s.pinyin_hits("pp", 2, false, 30);
    assert_eq!(pref_i.len(), 1);
    let single = s.pinyin_hits("ni", 3, true, 30);
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].text, "你");
    // 仅拼音词也可查
    let pure = s.pinyin_hits("chun'pin'yin", 1, true, 30);
    assert_eq!(pure[0].text, "纯拼音");
    // 不匹配
    assert!(s.pinyin_hits("xx", 2, true, 30).is_empty());
    assert!(s.pinyin_hits("", 2, false, 30).is_empty());
    assert!(s.pinyin_hits("ni", 3, true, 0).is_empty());

    // 五笔命中：exact / prefix / 无码词不出现 / 仅拼音跳过
    let hits = s.wubi_hits("eigt", 1000, 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "鹏派五笔");
    assert!(hits[0].exact);
    assert_eq!(hits[0].bonus, 24);
    let hits = s.wubi_hits("eig", 1000, 10);
    assert_eq!(hits.len(), 1);
    assert!(!hits[0].exact);
    assert!(s.wubi_hits("zzzz", 1000, 10).is_empty());
    assert!(s.wubi_hits("", 1000, 10).is_empty());
    assert!(s.wubi_hits("EIGT", 1000, 10).is_empty());
    assert!(s.wubi_hits("eigtx", 1000, 10).is_empty());
    // 仅拼音词没有五笔码，不出现
    assert!(s
        .wubi_hits("eigt", 1000, 10)
        .iter()
        .all(|h| h.text != "纯拼音"));

    // 同文本多词条（不同码）加成取最大；wubi_hits 按文本去重
    s.upsert_word("你", Some("wqi"), Some("ni"), 10, USER_FLAG_MANUAL, 1000)
        .unwrap();
    assert_eq!(s.bonus_at("你", 1000), 10 * 8 + 16);
    assert_eq!(
        s.wubi_hits("wq", 1000, 10)
            .iter()
            .filter(|h| h.text == "你")
            .count(),
        1
    );
}

#[test]
fn query_index_cache_invalidates_on_mutations_and_refresh() {
    let tmp = TempDir::new("idx_cache");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 1000).unwrap();
    // 先查询触发空索引缓存
    assert!(s.wubi_hits("wq", 1000, 10).is_empty());
    assert!(s.pinyin_hits("ni'hao", 1, true, 10).is_empty());

    // upsert 后立即可见（拼音全拼/简拼 + 五笔）
    s.upsert_word(
        "你好",
        Some("wqvb"),
        Some("ni'hao"),
        1,
        USER_FLAG_MANUAL,
        1000,
    )
    .unwrap();
    assert_eq!(s.pinyin_hits("ni'hao", 1, true, 10)[0].text, "你好");
    assert_eq!(s.pinyin_hits("nh", 2, true, 10)[0].text, "你好");
    assert_eq!(s.wubi_hits("wqvb", 1000, 10)[0].text, "你好");

    // 新增同码不同文本：命中顺序按权重即时变化
    s.upsert_word(
        "你还",
        Some("wqvb"),
        Some("ni'huan"),
        9,
        USER_FLAG_MANUAL,
        1001,
    )
    .unwrap();
    let pref = s.pinyin_hits("ni'h", 1, false, 10);
    assert_eq!(
        pref.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
        vec!["你还", "你好"]
    );
    assert_eq!(s.wubi_hits("wqvb", 1001, 10)[0].text, "你还");

    // learn 提升 你好 权重后反超（缓存随写入失效重建）
    for i in 0..12 {
        s.learn_selection(
            "你好",
            Some("wqvb"),
            Some("ni'hao"),
            USER_FLAG_MANUAL,
            1002 + i,
        )
        .unwrap();
    }
    assert_eq!(s.wubi_hits("wqvb", 1014, 10)[0].text, "你好");
    assert_eq!(s.pinyin_hits("ni'hao", 1, true, 10)[0].text, "你好");

    // 删除（墓碑）后立即从两路查询消失；复活后恢复
    assert!(s.delete_entry("你还", Some("wqvb"), 1020).unwrap());
    assert!(s
        .pinyin_hits("ni'h", 1, false, 10)
        .iter()
        .all(|h| h.text != "你还"));
    assert!(s
        .wubi_hits("wqvb", 1020, 10)
        .iter()
        .all(|h| h.text != "你还"));
    s.learn_selection(
        "你还",
        Some("wqvb"),
        Some("ni'huan"),
        USER_FLAG_MANUAL,
        1030,
    )
    .unwrap();
    assert!(s
        .wubi_hits("wqvb", 1030, 10)
        .iter()
        .any(|h| h.text == "你还"));

    // 另一进程写入并 flush → refresh_if_changed 合并后查询即时可见
    s.flush(1040).unwrap();
    let mut other = UserStore::open(dir, 1041).unwrap();
    other
        .learn_selection("女孩", Some("wqv"), Some("nv'hai"), USER_FLAG_MANUAL, 1042)
        .unwrap();
    other.flush(1043).unwrap();
    assert!(s.refresh_if_changed().unwrap());
    assert!(s
        .wubi_hits("wqv", 1043, 10)
        .iter()
        .any(|h| h.text == "女孩"));
    assert!(s
        .pinyin_hits("nv'hai", 1, true, 10)
        .iter()
        .any(|h| h.text == "女孩"));
    // 新词经全拼派生简拼键 nh 也可查（前缀/精确）
    assert!(s
        .pinyin_hits("nh", 2, true, 30)
        .iter()
        .any(|h| h.text == "女孩"));
}

#[test]
fn ack_flush_clears_only_acked_prefix_t44() {
    let tmp = TempDir::new("ack_prefix");
    let mut s = UserStore::open(tmp.path(), 1000).unwrap();
    for i in 0..3 {
        s.learn_selection(
            &format!("词{i}"),
            Some("aaaa"),
            None,
            USER_FLAG_MANUAL,
            2000 + i,
        )
        .unwrap();
    }
    assert_eq!(s.pending_ops(), 3);
    let rev3 = s.revision();
    // 模拟工作线程落盘期间按键线程又新增一次写入（revision 超过落盘覆盖值）。
    s.learn_selection("词3", Some("aaaa"), None, USER_FLAG_MANUAL, 2010)
        .unwrap();
    assert_eq!(s.pending_ops(), 4);
    s.ack_flush(rev3, 2005);
    assert_eq!(s.pending_ops(), 1, "仅清除已落盘 revision 覆盖的 3 条");
    assert!(
        !s.needs_flush(2005),
        "剩余 1 条不应立即触发再次落盘（节流 20 条/5 秒）"
    );
    assert!(s.needs_flush(2005 + THROTTLE_INTERVAL_SECS));
    s.ack_flush(s.revision(), 3000);
    assert_eq!(s.pending_ops(), 0);
    assert!(!s.needs_flush(3000));
}

#[test]
fn learn_capacity_cap_evicts_lowest_auto_and_keeps_manual_t45() {
    use pp_dict::MAX_USER_ENTRIES;

    let tmp = TempDir::new("cap");
    let dir = tmp.path();
    let mut s = UserStore::open(dir, 1000).unwrap();
    // 手动词（最早、权重最低但受保护）
    s.upsert_word("手动词", Some("aaaa"), None, 1, USER_FLAG_MANUAL, 100)
        .unwrap();
    // 高频自动学习词（重复学习 3 次，权重 3）
    for k in 0..3 {
        s.learn_selection("高频", Some("aaaa"), None, USER_FLAG_PINYIN_LEARN, 110 + k)
            .unwrap();
    }
    assert_eq!(s.entry("高频", "aaaa").unwrap().weight, 3);
    // 填充自动学习词至学习配额上限（1 条 MANUAL 受保护，不占学习配额）：时间递增，最早的最低价值
    for i in 0..(MAX_USER_ENTRIES - 1) {
        s.learn_selection(
            &format!("词{i}"),
            Some("aaaa"),
            None,
            USER_FLAG_PINYIN_LEARN,
            1000 + i as u64,
        )
        .unwrap();
    }
    assert_eq!(s.len(), MAX_USER_ENTRIES + 1);
    // 构建加成缓存，验证淘汰后同步增量移除
    assert!(s.bonus_at("高频", 5000) > 0);
    assert!(s.bonus_at("词0", 5000) > 0);

    // 第 MAX+1 条：淘汰最低价值的自动学习词「词0」（手动词受保护、高频权重 3 保留）
    s.learn_selection("新词一", Some("aaaa"), None, USER_FLAG_PINYIN_LEARN, 9000)
        .unwrap();
    assert_eq!(s.len(), MAX_USER_ENTRIES + 1);
    assert!(s.entry("词0", "aaaa").is_none());
    assert!(s.entry("手动词", "aaaa").is_some());
    assert!(s.entry("高频", "aaaa").is_some());
    assert!(s.entry("新词一", "aaaa").is_some());
    assert_eq!(s.bonus_at("词0", 5000), 0);
    assert!(s.bonus_at("高频", 5000) > 0);

    // 再新增：淘汰下一条最低价值自动学习词「词1」
    s.learn_selection("新词二", Some("aaaa"), None, USER_FLAG_PINYIN_LEARN, 9001)
        .unwrap();
    assert!(s.entry("词1", "aaaa").is_none());
    assert!(s.entry("词0", "aaaa").is_none());
    assert_eq!(s.len(), MAX_USER_ENTRIES + 1);

    // 反复学习已有词（非新增）不触发淘汰
    for k in 0..4 {
        s.learn_selection("高频", Some("aaaa"), None, USER_FLAG_PINYIN_LEARN, 9010 + k)
            .unwrap();
    }
    assert_eq!(s.len(), MAX_USER_ENTRIES + 1);
    assert!(s.entry("词2", "aaaa").is_some());
    assert_eq!(s.entry("高频", "aaaa").unwrap().weight, 7);

    // 落盘 + 重开：快照/压缩日志不再包含被淘汰词，受保护与高权重词保留
    s.flush(9100).unwrap();
    drop(s);
    let d = UserStore::open(dir, 9200).unwrap();
    assert_eq!(d.len(), MAX_USER_ENTRIES + 1);
    assert!(d.entry("词0", "aaaa").is_none());
    assert!(d.entry("词1", "aaaa").is_none());
    assert!(d.entry("手动词", "aaaa").is_some());
    assert!(d.entry("高频", "aaaa").unwrap().weight == 7);
    assert!(d.entry("新词二", "aaaa").is_some());
    let j = journal(dir);
    assert!(j.records.iter().all(|r| r.text != "词0" && r.text != "词1"));
    let snap = PpwbDict::open(dir.join(SNAPSHOT_FILE)).unwrap();
    let range = snap.exact_range("aaaa").unwrap();
    let texts: Vec<String> = range.clone().map(|i| snap.entry_text(i).unwrap()).collect();
    assert_eq!(texts.len(), MAX_USER_ENTRIES + 1);
    assert!(texts.iter().all(|t| t != "词0" && t != "词1"));
    assert!(texts.iter().any(|t| t == "手动词"));
    assert!(texts.iter().any(|t| t == "高频"));
}

#[test]
fn unreadable_journal_is_io_error_and_keeps_memory_state() {
    let tmp = TempDir::new("journal_unreadable");
    let mut s = UserStore::open(tmp.path(), 1000).unwrap();
    s.upsert_word("词甲", Some("aaaa"), None, 3, USER_FLAG_MANUAL, 1000)
        .unwrap();
    s.upsert_word("词乙", Some("bbbb"), None, 3, USER_FLAG_MANUAL, 1001)
        .unwrap();
    s.delete_entry("词乙", Some("bbbb"), 1002).unwrap();
    s.flush(1003).unwrap();
    assert_eq!(s.tombstone_count(), 1);
    let jpath = tmp.path().join(JOURNAL_FILE);
    fs::remove_file(&jpath).unwrap();
    fs::create_dir(&jpath).unwrap();
    let err = s.refresh_if_changed().unwrap_err();
    assert!(matches!(err, UserError::Io(_)), "{err:?}");
    assert_eq!(s.tombstone_count(), 1, "瞬时读取错误不得触发快照回退丢墓碑");
    assert!(s.is_deleted("词乙", "bbbb"));
    assert_eq!(s.len(), 1);
    let err = s
        .learn_selection("词丙", Some("cccc"), None, USER_FLAG_MANUAL, 1004)
        .unwrap_err();
    assert!(matches!(err, UserError::Io(_)), "{err:?}");
    assert_eq!(s.tombstone_count(), 1);
    assert!(s.entry("词丙", "cccc").is_none());
    assert_eq!(s.len(), 1);
}

fn make_seed_source(tag: &str) -> (TempDir, TempDir) {
    let build = TempDir::new(&format!("{tag}_build"));
    let mut b = UserStore::open(build.path(), 10).unwrap();
    b.upsert_word("默认", Some("lfdy"), None, 5, USER_FLAG_MANUAL, 10)
        .unwrap();
    b.flush(11).unwrap();
    let seed = TempDir::new(&format!("{tag}_seed"));
    fs::copy(
        build.path().join(JOURNAL_FILE),
        seed.path().join("defaults.ppjb"),
    )
    .unwrap();
    fs::copy(
        build.path().join(SNAPSHOT_FILE),
        seed.path().join("defaults.ppwb"),
    )
    .unwrap();
    (seed, build)
}

fn leftover_seed_temps(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".seed.tmp"))
        .collect()
}

#[test]
fn seed_publishes_validated_files_journal_first_and_never_overwrites() {
    let (seed, _build) = make_seed_source("seed_basic");
    let root = TempDir::new("seed_user");
    let user = root.path().join("user");
    let want_j = fs::read(seed.path().join("defaults.ppjb")).unwrap();
    let want_p = fs::read(seed.path().join("defaults.ppwb")).unwrap();
    assert!(seed_default_store_if_missing(&user, seed.path()));
    assert_eq!(fs::read(user.join(JOURNAL_FILE)).unwrap(), want_j);
    assert_eq!(fs::read(user.join(SNAPSHOT_FILE)).unwrap(), want_p);
    assert!(leftover_seed_temps(&user).is_empty());
    assert!(!seed_default_store_if_missing(&user, seed.path()));
    assert_eq!(fs::read(user.join(JOURNAL_FILE)).unwrap(), want_j);

    // 仅日志存在（缺快照）时不覆盖已有权威日志，也不再写快照。
    let only_j = root.path().join("only_journal");
    fs::create_dir_all(&only_j).unwrap();
    fs::write(only_j.join(JOURNAL_FILE), b"existing-journal").unwrap();
    assert!(!seed_default_store_if_missing(&only_j, seed.path()));
    assert_eq!(
        fs::read(only_j.join(JOURNAL_FILE)).unwrap(),
        b"existing-journal"
    );
    assert!(!only_j.join(SNAPSHOT_FILE).exists());

    // 种子源不完整时不得创建用户目录或日志。
    let bad_seed = root.path().join("bad_seed");
    fs::create_dir_all(&bad_seed).unwrap();
    fs::write(bad_seed.join("defaults.ppjb"), b"j").unwrap();
    let missing_user = root.path().join("missing_user");
    assert!(!seed_default_store_if_missing(&missing_user, &bad_seed));
    assert!(!missing_user.exists());
}

#[test]
fn seed_concurrent_calls_publish_once_under_lock() {
    let (seed, _build) = make_seed_source("seed_race");
    let root = TempDir::new("seed_race_user");
    let user = root.path().join("user");
    fs::create_dir_all(&user).unwrap();
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(user.join(LOCK_FILE))
        .unwrap();
    lock_file.try_lock().unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let finished = std::sync::Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let user = user.clone();
        let seed = seed.path().to_path_buf();
        let barrier = barrier.clone();
        let finished = finished.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let seeded = seed_default_store_if_missing(&user, &seed);
            finished.fetch_add(1, Ordering::SeqCst);
            seeded
        }));
    }
    barrier.wait();
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(
        finished.load(Ordering::SeqCst),
        0,
        "持锁期间播种线程必须等待 user.lock"
    );
    lock_file.unlock().unwrap();
    let results: Vec<bool> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|x| **x).count(), 1, "{results:?}");
    assert_eq!(
        fs::read(user.join(JOURNAL_FILE)).unwrap(),
        fs::read(seed.path().join("defaults.ppjb")).unwrap()
    );
    assert_eq!(
        fs::read(user.join(SNAPSHOT_FILE)).unwrap(),
        fs::read(seed.path().join("defaults.ppwb")).unwrap()
    );
    assert!(leftover_seed_temps(&user).is_empty());
    let s = UserStore::open(&user, 20).unwrap();
    assert!(s.entry("默认", "lfdy").is_some());
}
