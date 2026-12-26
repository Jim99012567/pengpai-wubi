//! T1.7 `pppy` 格式集成测试：构建器/读取器往返、布局、精确/前缀查询、拒错、
//! 截断穷举、mmap，以及确定性变异 fuzz（同一入口 `fuzz_parse_pppy` 被 cargo-fuzz 目标复用）。

use std::path::PathBuf;

use pp_dict::pppy::*;
use pp_dict::{crc32c, fuzz_parse_pppy};

fn mini_builder() -> PppyBuilder {
    let mut b = PppyBuilder::new();
    b.set_meta("source", "unit-test").unwrap();
    b.set_meta("notes", "mini fixture").unwrap();
    // 全拼
    b.add(KIND_FULL, "ni'hao", "你好", 20728, ENTRY_FLAG_WORD)
        .unwrap();
    b.add(KIND_FULL, "ni'hao", "你好", 20000, ENTRY_FLAG_WORD)
        .unwrap(); // 合并：重复 1 次，取高权重
    b.add(KIND_FULL, "ni'hai", "你还", 3685, ENTRY_FLAG_WORD)
        .unwrap();
    b.add(KIND_FULL, "xi'an", "西安", 5095, ENTRY_FLAG_WORD)
        .unwrap();
    b.add(KIND_FULL, "xi'an", "西岸", 216, ENTRY_FLAG_WORD)
        .unwrap();
    b.add(KIND_FULL, "a'b", "你𠉎", 50, ENTRY_FLAG_WORD)
        .unwrap(); // 非 BMP（3 个 UTF-16 单元）
                   // 简拼
    b.add(KIND_INITIAL, "nh", "你好", 20728, ENTRY_FLAG_WORD)
        .unwrap();
    b.add(KIND_INITIAL, "nh", "女孩", 11831, ENTRY_FLAG_WORD)
        .unwrap();
    b.add(KIND_INITIAL, "an", "安南", 263, ENTRY_FLAG_WORD)
        .unwrap(); // 与单字键 "an" 同键不同 kind
                   // 单字音节
    b.add(KIND_SINGLE, "an", "按", 25812, ENTRY_FLAG_CHAR)
        .unwrap();
    b.add(KIND_SINGLE, "an", "俺", 16897, ENTRY_FLAG_CHAR)
        .unwrap();
    b.add(KIND_SINGLE, "ni", "你", 973526, ENTRY_FLAG_CHAR)
        .unwrap();
    b.add(KIND_SINGLE, "ni", "拟", 100, ENTRY_FLAG_CHAR)
        .unwrap();
    b.add(KIND_SINGLE, "ni", "泥", 100, ENTRY_FLAG_CHAR)
        .unwrap(); // 同权按文本 UTF-16 码序（拟 U+62DF < 泥 U+6CE5）
    b.add(KIND_SINGLE, "n", "嗯", 1, ENTRY_FLAG_CHAR).unwrap();
    b
}

fn mini_built() -> PppyBuilt {
    mini_builder().build().unwrap()
}

fn hdr_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn hdr_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn hdr_u64(b: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}
fn set_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
fn set_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn fix_crc(b: &mut [u8]) {
    let crc = crc32c(&b[0x40..]);
    set_u32(b, 0x38, crc);
}

fn texts(d: &PppyDict, key: &str, kind: u16, limit: usize) -> Vec<(String, u32, u16)> {
    d.exact_hits(key, kind, limit)
        .into_iter()
        .map(|h| (h.text, h.weight, h.flags))
        .collect()
}

// ---------------------------------------------------------------------------
// 构建 / 解析往返与布局
// ---------------------------------------------------------------------------

#[test]
fn empty_dictionary_roundtrip() {
    let mut b = PppyBuilder::new();
    b.set_meta("source", "empty-test").unwrap();
    assert!(b.is_empty());
    let built = b.build().unwrap();
    assert_eq!(built.stats.entry_count, 0);
    assert_eq!(built.stats.key_count, 0);
    assert_eq!(built.stats.unique_strings, 0);
    assert_eq!(built.stats.strings_bytes, 0);
    assert_eq!(built.stats.keypool_bytes, 0);
    assert_eq!(built.stats.duplicates_merged, 0);
    let bytes = built.bytes.clone();
    let d = PppyDict::from_vec(bytes.clone()).unwrap_or_else(|e| panic!("{e}"));
    let h = *d.header();
    assert_eq!((h.major, h.minor), (1, 0));
    assert_eq!(h.reserved, 0);
    assert_eq!(h.keys_off, 0x40);
    assert_eq!(h.entries_off, 0x40);
    assert_eq!(h.keypool_off, 0x40);
    assert_eq!(h.strings_off, 0x40);
    assert_eq!(h.meta_off, 0x40);
    assert_eq!(
        built.bytes.len(),
        h.meta_off as usize + h.meta_bytes as usize
    );
    assert_eq!(h.payload_crc32c, crc32c(&bytes[0x40..]));
    assert_eq!(&bytes[0..4], b"PPPY");
    assert!(d.meta().contains("source=empty-test\n"));
    assert!(d.meta().contains("entry_count=0\n"));
    assert!(d.meta().contains("key_count=0\n"));
    assert!(d.exact_hits("ni'hao", KIND_FULL, 10).is_empty());
    assert!(d.prefix_hits("ni", KIND_INITIAL, 10).is_empty());
    assert!(d.prefix_keys("a", KIND_SINGLE, 10).is_empty());
    assert!(d.entry(0).is_none());
    assert!(d.key_record(0).is_none());
    assert_eq!(d.find_key("a", KIND_SINGLE), None);
    assert_eq!(built.bytes.len(), 64 + built.stats.meta_bytes as usize);
    // 确定性
    let built2 = b.build().unwrap();
    assert_eq!(built.bytes, built2.bytes);
    assert_eq!(built.stats, built2.stats);
}

#[test]
fn mini_roundtrip_and_layout() {
    let built = mini_built();
    let bytes = &built.bytes;
    // 原始 add 14 行，去重 1 次 → 14 条；键记录：a'b, an×2, n, nh, ni, ni'hai, ni'hao, xi'an = 9
    assert_eq!(built.stats.entry_count, 14);
    assert_eq!(built.stats.duplicates_merged, 1);
    assert_eq!(built.stats.key_count, 9);
    assert_eq!(built.stats.file_bytes, bytes.len());
    let d = PppyDict::from_vec(bytes.clone()).unwrap();
    let h = *d.header();
    assert_eq!((h.major, h.minor), (1, 0));
    assert_eq!(h.entry_count, 14);
    assert_eq!(h.key_count, 9);
    assert_eq!(h.keys_off, 0x40);
    assert_eq!(h.entries_off, 0x40 + 9 * 16);
    assert!(h.entries_off as usize + 14 * 12 <= h.keypool_off as usize);
    assert_eq!(h.keypool_off % 8, 0);
    assert_eq!(h.strings_off % 8, 0);
    assert_eq!(h.meta_off % 8, 0);
    assert_eq!(
        h.strings_off as usize,
        (h.keypool_off as usize + h.keypool_bytes as usize).div_ceil(8) * 8
    );
    assert_eq!(
        h.meta_off as usize,
        (h.strings_off as usize + h.strings_bytes as usize).div_ceil(8) * 8
    );
    assert_eq!(bytes.len(), h.meta_off as usize + h.meta_bytes as usize);
    assert_eq!(h.payload_crc32c, crc32c(&bytes[0x40..]));
    assert_eq!(h.build_id, built.stats.build_id);
    assert_ne!(h.build_id, 0);
    assert_eq!(h.keypool_bytes, built.stats.keypool_bytes);
    assert_eq!(h.strings_bytes, built.stats.strings_bytes);
    assert_eq!(built.stats.strings_bytes % 2, 0);
    // 键池内容 = 唯一键按字节序升序连接
    let kp = &bytes[h.keypool_off as usize..(h.keypool_off + h.keypool_bytes) as usize];
    // 唯一键按字节序：a'b, an, n, nh, ni, ni'hai, ni'hao, xi'an
    assert_eq!(kp, b"a'bannnhnini'haini'haoxi'an");
    // key 记录：(key, kind) 严格升序；同键共享 key_off；entries 连续
    let mut prev_key: Vec<u8> = Vec::new();
    let mut prev_kind: u16 = 0;
    let mut cursor: u32 = 0;
    let mut kinds: Vec<(String, u16, u16)> = Vec::new();
    for i in 0..h.key_count {
        let r = d.key_record(i).unwrap();
        let k = d.key_str(i).unwrap();
        let kb = k.as_bytes().to_vec();
        if kb == prev_key {
            assert!(r.kind > prev_kind, "同键 kind 必须升序 i={i}");
            let prev = d.key_record(i - 1).unwrap();
            assert_eq!(r.key_off, prev.key_off);
        } else {
            assert!(kb > prev_key, "key 必须升序 i={i} k={k}");
        }
        assert_eq!(r.entries_start, cursor);
        assert!(r.entries_count >= 1);
        cursor += u32::from(r.entries_count);
        prev_key = kb;
        prev_kind = r.kind;
        kinds.push((k.to_string(), r.kind, r.entries_count));
    }
    assert_eq!(cursor, 14);
    assert_eq!(
        kinds,
        vec![
            ("a'b".to_string(), KIND_FULL, 1),
            ("an".to_string(), KIND_INITIAL, 1),
            ("an".to_string(), KIND_SINGLE, 2),
            ("n".to_string(), KIND_SINGLE, 1),
            ("nh".to_string(), KIND_INITIAL, 2),
            ("ni".to_string(), KIND_SINGLE, 3),
            ("ni'hai".to_string(), KIND_FULL, 1),
            ("ni'hao".to_string(), KIND_FULL, 1),
            ("xi'an".to_string(), KIND_FULL, 2),
        ]
    );
    // EntryRec 字段
    let r = d.exact_range("ni'hao", KIND_FULL).unwrap();
    assert_eq!(r.len(), 1);
    let e = d.entry(r.start).unwrap();
    assert_eq!((e.weight, e.flags), (20728, ENTRY_FLAG_WORD));
    assert_eq!(d.entry_text(r.start).as_deref(), Some("你好"));
    // 非 BMP 文本：𠉎 是代理对（2 单元）+ 你 = 3 单元
    let r = d.exact_range("a'b", KIND_FULL).unwrap();
    let e = d.entry(r.start).unwrap();
    assert_eq!(e.str_len, 3);
    let units = d.entry_text_utf16(r.start).unwrap();
    assert_eq!(units.len(), 3);
    assert_eq!(d.entry_text(r.start).as_deref(), Some("你𠉎"));
    assert!(units[1] >= 0xD800 && units[1] <= 0xDBFF && units[2] >= 0xDC00);
    // meta
    let meta = d.meta();
    assert!(meta.contains("source=unit-test\n"), "{meta}");
    assert!(meta.contains("entry_count=14\n"), "{meta}");
    assert!(meta.contains("key_count=9\n"), "{meta}");
    assert!(meta.contains("built_by=pp-dict "), "{meta}");
    // 确定性
    let built2 = mini_builder().build().unwrap();
    assert_eq!(built.bytes, built2.bytes);
    assert_eq!(built.stats, built2.stats);
}

// ---------------------------------------------------------------------------
// 查询
// ---------------------------------------------------------------------------

#[test]
fn exact_and_prefix_queries() {
    let built = mini_built();
    let d = PppyDict::from_vec(built.bytes.clone()).unwrap();
    let v = PppyView::parse(&built.bytes).unwrap();
    assert_eq!(v.find_key("an", KIND_INITIAL), Some(1));
    assert_eq!(v.find_key("an", KIND_SINGLE), Some(2));
    assert_eq!(v.find_key("an", KIND_FULL), None);
    assert_eq!(v.exact_range("an", KIND_INITIAL), Some(1..2));
    assert_eq!(v.exact_range("an", KIND_SINGLE), Some(2..4));

    // 精确：同键不同 kind 隔离
    assert_eq!(
        texts(&d, "an", KIND_INITIAL, 10),
        vec![("安南".to_string(), 263, ENTRY_FLAG_WORD)]
    );
    assert_eq!(
        texts(&d, "an", KIND_SINGLE, 10),
        vec![
            ("按".to_string(), 25812, ENTRY_FLAG_CHAR),
            ("俺".to_string(), 16897, ENTRY_FLAG_CHAR)
        ]
    );
    // 同权重文本 UTF-16 码序
    assert_eq!(
        texts(&d, "ni", KIND_SINGLE, 10),
        vec![
            ("你".to_string(), 973526, ENTRY_FLAG_CHAR),
            ("拟".to_string(), 100, ENTRY_FLAG_CHAR),
            ("泥".to_string(), 100, ENTRY_FLAG_CHAR)
        ]
    );
    // limit 截断与 0
    assert_eq!(texts(&d, "ni", KIND_SINGLE, 2).len(), 2);
    assert_eq!(texts(&d, "ni", KIND_SINGLE, 1)[0].0, "你");
    assert!(d.exact_hits("ni", KIND_SINGLE, 0).is_empty());
    assert_eq!(d.exact_hits("ni", KIND_SINGLE, 1000).len(), 3); // 硬上限 100 大于 3 不影响
                                                                // 未命中 / kind 错配
    assert!(d.exact_hits("ni'hao", KIND_INITIAL, 10).is_empty());
    assert!(d.exact_hits("zzz", KIND_INITIAL, 10).is_empty());

    // 前缀：kind=1 "ni'" → ni'hai(3685), ni'hao(20728)
    let p = d.prefix_hits("ni'", KIND_FULL, 10);
    assert_eq!(
        p.iter()
            .map(|h| (h.text.as_str(), h.key.as_str(), h.weight))
            .collect::<Vec<_>>(),
        vec![("你好", "ni'hao", 20728), ("你还", "ni'hai", 3685)]
    );
    // 前缀：kind=1 "a'" → a'b 非 BMP
    let p = d.prefix_hits("a'", KIND_FULL, 10);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].text, "你𠉎");
    // 前缀：kind=2 "n" → "nh" 两条（"nh" 前缀包含 "nh" 自身；"n" 的 kind3 不串入）
    let p = d.prefix_hits("n", KIND_INITIAL, 10);
    assert_eq!(
        p.iter()
            .map(|h| (h.text.as_str(), h.key.as_str()))
            .collect::<Vec<_>>(),
        vec![("你好", "nh"), ("女孩", "nh")]
    );
    // 前缀：kind=3 "n" → "n"(嗯 1), "ni"(你/拟/泥 100..)
    let p = d.prefix_hits("n", KIND_SINGLE, 10);
    assert_eq!(
        p.iter()
            .map(|h| (h.text.as_str(), h.key.as_str()))
            .collect::<Vec<_>>(),
        vec![("你", "ni"), ("拟", "ni"), ("泥", "ni"), ("嗯", "n")]
    );
    // 前缀 limit 与 max_keys
    assert_eq!(d.prefix_hits("n", KIND_SINGLE, 2).len(), 2);
    assert!(d.prefix_hits("n", KIND_SINGLE, 0).is_empty());
    assert_eq!(d.prefix_keys("n", KIND_SINGLE, 1), vec![3]); // 仅 "n" 键（kind3 第一条）
    assert_eq!(d.prefix_keys("n", KIND_SINGLE, 0), Vec::<u32>::new());
    // 前缀：kind=2 "a" 只命中 "an"
    assert_eq!(d.prefix_keys("a", KIND_INITIAL, 10), vec![1]);
    // 非法参数一律空
    for (pfx, kind) in [
        ("", KIND_SINGLE),
        ("N", KIND_SINGLE),
        ("ni'", 0u16),
        ("ni'", 4),
        ("x y", KIND_FULL),
    ] {
        assert!(d.prefix_keys(pfx, kind, 10).is_empty(), "{pfx:?} {kind}");
        assert!(d.prefix_hits(pfx, kind, 10).is_empty(), "{pfx:?} {kind}");
    }
    for (key, kind) in [
        ("", KIND_SINGLE),
        ("Ni", KIND_SINGLE),
        ("ni", 0u16),
        ("ni", 9),
    ] {
        assert!(d.exact_hits(key, kind, 10).is_empty(), "{key:?} {kind}");
        assert_eq!(d.exact_range(key, kind), None);
        assert_eq!(d.find_key(key, kind), None);
    }
}

// ---------------------------------------------------------------------------
// 构建器校验与去重
// ---------------------------------------------------------------------------

#[test]
fn builder_rules_and_dedup() {
    let mut b = PppyBuilder::new();
    assert_eq!(
        b.add(0, "a", "你", 1, 0),
        Err(PppyBuildError::InvalidKind(0))
    );
    assert_eq!(
        b.add(KIND_SINGLE, "", "你", 1, 0),
        Err(PppyBuildError::EmptyKey)
    );
    assert!(matches!(
        b.add(KIND_FULL, "nihao", "你好", 1, 0),
        Err(PppyBuildError::InvalidKey(_))
    ));
    assert!(matches!(
        b.add(KIND_INITIAL, "n'i", "你", 1, 0),
        Err(PppyBuildError::InvalidKey(_))
    ));
    assert_eq!(
        b.add(KIND_SINGLE, "ni", "", 1, 0),
        Err(PppyBuildError::InvalidText("空文本"))
    );
    assert!(matches!(
        b.add(KIND_SINGLE, "ni", "你 好", 1, 0),
        Err(PppyBuildError::InvalidText(_))
    ));
    assert_eq!(
        b.add(KIND_SINGLE, "ni", "你", 1, 0x8000),
        Err(PppyBuildError::BadFlags(0x8000))
    );
    let long = "字".repeat(33);
    assert_eq!(
        b.add(KIND_SINGLE, "ni", &long, 1, 0),
        Err(PppyBuildError::TextTooLong { units: 33 })
    );
    // 32 单元（含非 BMP）合法
    let ok32 = "𠉎".repeat(16);
    b.add(KIND_SINGLE, "ni", &ok32, 1, 0).unwrap();
    assert!(b.set_meta("bad key", "v").is_err());
    assert!(b.set_meta("ok", "v\nx").is_err());

    // 同 (kind,key,text) 去重：高权重胜；同权重合并 flags；不同 kind 不合并
    let mut b = PppyBuilder::new();
    b.add(KIND_SINGLE, "ni", "你", 10, ENTRY_FLAG_WORD).unwrap();
    b.add(KIND_SINGLE, "ni", "你", 10, ENTRY_FLAG_CHAR).unwrap();
    b.add(KIND_SINGLE, "ni", "你", 5, 0).unwrap();
    b.add(KIND_INITIAL, "an", "你", 99, ENTRY_FLAG_WORD)
        .unwrap(); // 不同 kind 独立
    let built = b.build().unwrap();
    assert_eq!(built.stats.duplicates_merged, 2);
    assert_eq!(built.stats.entry_count, 2);
    assert_eq!(built.stats.key_count, 2);
    let d = PppyDict::from_vec(built.bytes).unwrap();
    assert_eq!(
        texts(&d, "ni", KIND_SINGLE, 5),
        vec![("你".to_string(), 10, ENTRY_FLAG_WORD | ENTRY_FLAG_CHAR)]
    );
    assert_eq!(
        texts(&d, "an", KIND_INITIAL, 5),
        vec![("你".to_string(), 99, ENTRY_FLAG_WORD)]
    );
}

// ---------------------------------------------------------------------------
// mmap / IO
// ---------------------------------------------------------------------------

#[test]
fn mmap_and_io_errors() {
    let built = mini_built();
    let dir = std::env::temp_dir();
    let path = dir.join(format!("pppy_test_{}.pppy", std::process::id()));
    std::fs::write(&path, &built.bytes).unwrap();
    let d = PppyDict::open(&path).unwrap();
    assert_eq!(d.header().entry_count, 14);
    assert_eq!(d.exact_hits("ni'hao", KIND_FULL, 10)[0].text, "你好");
    assert_eq!(d.prefix_hits("n", KIND_SINGLE, 10).len(), 4);
    assert_eq!(d.meta(), PppyView::parse(&built.bytes).unwrap().meta());
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(PppyDict::open(&path), Err(PppyError::Io(_))));
    // 短文件
    let short = dir.join(format!("pppy_short_{}.pppy", std::process::id()));
    std::fs::write(&short, b"PPPY").unwrap();
    assert!(matches!(
        PppyDict::open(&short),
        Err(PppyError::TooShort { len: 4, need: 64 })
    ));
    std::fs::remove_file(&short).unwrap();
}

// ---------------------------------------------------------------------------
// 拒错：Header / 几何 / CRC
// ---------------------------------------------------------------------------

#[test]
fn header_and_geometry_errors() {
    let good = mini_built().bytes;
    assert!(PppyView::parse(&good).is_ok());
    // 过短
    for cut in [0usize, 1, 4, 63] {
        assert!(matches!(
            PppyView::parse(&good[..cut]),
            Err(PppyError::TooShort { len: l, need: n }) if l == cut && n == 64
        ));
    }
    // 魔数
    let mut b = good.clone();
    b[0] = b'X';
    assert_eq!(PppyView::parse(&b).unwrap_err(), PppyError::BadMagic);
    // 主版本
    let mut b = good.clone();
    set_u16(&mut b, 0x04, 2);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::UnsupportedVersion { major: 2, minor: 0 })
    ));
    // 次版本宽松（1.x 可读）
    let mut b = good.clone();
    set_u16(&mut b, 0x06, 9);
    assert_eq!(PppyView::parse(&b).unwrap().header().minor, 9);
    // reserved
    let mut b = good.clone();
    set_u32(&mut b, 0x3C, 1);
    assert_eq!(
        PppyView::parse(&b).unwrap_err(),
        PppyError::BadHeader("reserved 非 0")
    );
    // strings_bytes 奇数
    let mut b = good.clone();
    let sb = hdr_u32(&b, 0x24);
    set_u32(&mut b, 0x24, sb + 1);
    assert_eq!(
        PppyView::parse(&b).unwrap_err(),
        PppyError::BadHeader("strings_bytes 必须为偶数")
    );
    // 各段对齐
    for off in [0x18usize, 0x1C, 0x20, 0x28, 0x30] {
        let mut b = good.clone();
        let v = hdr_u32(&b, off) + 1;
        set_u32(&mut b, off, v);
        assert!(
            matches!(PppyView::parse(&b), Err(PppyError::Misaligned(_))),
            "off=0x{off:X}"
        );
    }
    // keys_off < 0x40
    let mut b = good.clone();
    set_u32(&mut b, 0x18, 0x38);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::OutOfBounds(_))
    ));
    // 各段逆序/重叠
    for (off, prev_off) in [
        (0x1Cusize, 0x18usize), // entries_off <= keys_off
        (0x28, 0x1C),           // keypool_off <= entries_off
        (0x20, 0x28),           // strings_off <= keypool_off
        (0x30, 0x20),           // meta_off <= strings_off
    ] {
        let mut b = good.clone();
        let v = hdr_u32(&b, prev_off);
        set_u32(&mut b, off, v);
        assert!(
            matches!(PppyView::parse(&b), Err(PppyError::OutOfBounds(_))),
            "off=0x{off:X}"
        );
    }
    // 段越出文件尾
    let flen = good.len() as u32;
    let mut b = good.clone();
    set_u32(&mut b, 0x34, flen); // meta_bytes 过大
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::OutOfBounds(_))
    ));
    let mut b = good.clone();
    set_u32(&mut b, 0x24, flen); // strings_bytes 过大
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::OutOfBounds(_))
    ));
    let mut b = good.clone();
    set_u32(&mut b, 0x2C, flen); // keypool_bytes 过大
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::OutOfBounds(_))
    ));
    // CRC 不符（翻 payload 字节）
    let mut b = good.clone();
    let mid = 0x40 + (b.len() - 0x40) / 2;
    b[mid] ^= 0x01;
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::CrcMismatch { .. })
    ));
    // meta 非法 UTF-8（修 CRC）
    let mut b = good.clone();
    let mo = hdr_u32(&b, 0x30) as usize;
    b[mo] = 0xFF;
    fix_crc(&mut b);
    assert_eq!(PppyView::parse(&b).unwrap_err(), PppyError::BadMetaUtf8);
}

// ---------------------------------------------------------------------------
// 拒错：键池 / KeyRec / EntryRec 深层损坏（修 CRC）
// ---------------------------------------------------------------------------

#[test]
fn deep_corruption_errors() {
    let good = mini_built().bytes;
    let view = PppyView::parse(&good).unwrap();
    let h = *view.header();
    let keys_off = h.keys_off as usize;
    let entries_off = h.entries_off as usize;
    let keypool_off = h.keypool_off as usize;
    let strings_off = h.strings_off as usize;

    // 键池出现非法字节
    let mut b = good.clone();
    b[keypool_off] = b'A';
    fix_crc(&mut b);
    assert!(matches!(PppyView::parse(&b), Err(PppyError::BadKeypool(_))));

    // 首个 key_off != 0：首键改为 "ban"（keypool[2..5]）且 kind=简拼（形状合法，仅偏移非法）
    let mut b = good.clone();
    set_u32(&mut b, keys_off, 2);
    set_u16(&mut b, keys_off + 4, 3);
    set_u16(&mut b, keys_off + 6, KIND_INITIAL);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeypool("首个 key 的 key_off 必须为 0"))
    ));

    // KeyRec: kind 0 / kind 4 / key_len 0 / key_len 65 / entries_count 0 / reserved != 0
    for (off, v, what) in [
        (keys_off + 6, 0u16, "kind=0"),
        (keys_off + 6, 4, "kind=4"),
        (keys_off + 4, 0, "key_len=0"),
        (keys_off + 4, 65, "key_len=65"),
        (keys_off + 12, 0, "entries_count=0"),
        (keys_off + 14, 1, "reserved"),
    ] {
        let mut b = good.clone();
        set_u16(&mut b, off, v);
        fix_crc(&mut b);
        assert!(
            matches!(PppyView::parse(&b), Err(PppyError::BadKeyRecord { .. })),
            "{what}"
        );
    }

    // 同键 kind 重复（第 3 条记录 "an" kind3 改为 kind2）
    let mut b = good.clone();
    set_u16(&mut b, keys_off + 2 * 16 + 6, KIND_INITIAL);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeyRecord { .. })
    ));

    // 全拼键无 '（"nh" kind2 改为 kind1）
    let mut b = good.clone();
    set_u16(&mut b, keys_off + 4 * 16 + 6, KIND_FULL);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeyRecord { .. })
    ));

    // 键未按字节序升序：把首键 "a'b" 的键池字节改为 "z'b"（形状合法但 > 后一键 "an"）
    let mut b = good.clone();
    b[keypool_off] = b'z';
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeyRecord { .. })
    ));

    // 交换最后两条 KeyRec（ni'hao 与 xi'an）→ 键池不再按序连续存放
    let mut b = good.clone();
    let a = keys_off + 7 * 16;
    let c = keys_off + 8 * 16;
    let mut tmp = [0u8; 16];
    tmp.copy_from_slice(&b[a..a + 16]);
    b.copy_within(c..c + 16, a);
    b[a + 16..a + 32].copy_from_slice(&tmp);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeypool(_)) | Err(PppyError::BadKeyRecord { .. })
    ));

    // 末键 key_len=4 → key "xi'a"（合法）但键池剩 1 字节未引用
    let mut b = good.clone();
    set_u16(&mut b, keys_off + 8 * 16 + 4, 4);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeypool("keypool 含未引用尾部字节"))
    ));

    // entries_start 不连续（首条 entries_start = 1）
    let mut b = good.clone();
    set_u32(&mut b, keys_off + 8, 1);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeyRecord { .. })
    ));

    // entries_count 超出 entry_count
    let mut b = good.clone();
    set_u16(&mut b, keys_off + 8 * 16 + 12, 60000);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadKeyRecord { .. })
    ));

    // entries 段未被键记录完全覆盖（末键少计 1 条）
    let mut b = good.clone();
    set_u16(&mut b, keys_off + 8 * 16 + 12, 1);
    fix_crc(&mut b);
    assert!(matches!(PppyView::parse(&b), Err(PppyError::BadEntries(_))));

    // EntryRec: str_len 0 / 33 / flags 高位 / str_off 越界
    {
        let mut b = good.clone();
        set_u16(&mut b, entries_off + 4, 0);
        fix_crc(&mut b);
        assert!(matches!(
            PppyView::parse(&b),
            Err(PppyError::BadEntry { .. })
        ));
        let mut b = good.clone();
        set_u16(&mut b, entries_off + 4, 33);
        fix_crc(&mut b);
        assert!(matches!(
            PppyView::parse(&b),
            Err(PppyError::BadEntry { .. })
        ));
        let mut b = good.clone();
        set_u16(&mut b, entries_off + 6, 0x8000);
        fix_crc(&mut b);
        assert!(matches!(
            PppyView::parse(&b),
            Err(PppyError::BadEntry { .. })
        ));
        let mut b = good.clone();
        set_u32(&mut b, entries_off, 1_000_000);
        fix_crc(&mut b);
        assert!(matches!(
            PppyView::parse(&b),
            Err(PppyError::BadEntry { .. })
        ));
    }

    // 同键未按 weight 降序（xi'an 第二条权重改成 6000 > 第一条 5095）
    let r = view.exact_range("xi'an", KIND_FULL).unwrap();
    let mut b = good.clone();
    set_u32(&mut b, entries_off + (r.start as usize + 1) * 12 + 8, 6000);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadEntry { .. })
    ));

    // 同权重未按文本码序（"ni" kind3 的 拟/泥 交换记录 → 泥 在 拟 前）
    let r = view.exact_range("ni", KIND_SINGLE).unwrap();
    let mut b = good.clone();
    let p1 = entries_off + (r.start as usize + 1) * 12;
    let p2 = entries_off + (r.start as usize + 2) * 12;
    let mut tmp = [0u8; 12];
    tmp.copy_from_slice(&b[p1..p1 + 12]);
    b.copy_within(p2..p2 + 12, p1);
    b[p1 + 12..p1 + 24].copy_from_slice(&tmp);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadEntry { .. })
    ));

    // 同键同权重同文本重复（第 3 条覆盖为第 2 条）
    let mut b = good.clone();
    b.copy_within(p1..p1 + 12, p2);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadEntry { .. })
    ));

    // 非法 UTF-16（Entry 0 指向的字符串首单元改成孤立高代理 0xD800）
    let e0 = d0_entry(&good);
    let mut b = good.clone();
    let off = strings_off + e0.str_off as usize * 2;
    set_u16(&mut b, off, 0xD800);
    fix_crc(&mut b);
    assert!(matches!(
        PppyView::parse(&b),
        Err(PppyError::BadEntry { .. })
    ));
}

fn d0_entry(good: &[u8]) -> EntryRecord {
    let v = PppyView::parse(good).unwrap();
    v.entry(0).unwrap()
}

// ---------------------------------------------------------------------------
// 截断穷举：任意前缀都拒错且不 panic
// ---------------------------------------------------------------------------

#[test]
fn every_truncation_is_rejected_without_panic() {
    let good = mini_built().bytes;
    for len in 0..good.len() {
        let part = &good[..len];
        assert!(
            PppyView::parse(part).is_err(),
            "截断到 {len} 字节不应通过校验"
        );
        fuzz_parse_pppy(part);
    }
}

// ---------------------------------------------------------------------------
// 查询上限：前缀最多 256 键、每键 30 条、总上限 100
// ---------------------------------------------------------------------------

#[test]
fn query_limits_are_enforced() {
    // A. 300 个不同单字键（3 字母，全部以 "a" 开头）→ prefix_keys 截到 256、总候选截到 100
    let mut b = PppyBuilder::new();
    let letters: Vec<u8> = b"abcdefghijklmnopqrstuvwxyz".to_vec();
    let mut keys = Vec::new();
    'outer: for &x in &letters {
        for &y in &letters {
            keys.push(format!("a{}{}", x as char, y as char));
            if keys.len() == 300 {
                break 'outer;
            }
        }
    }
    for (i, k) in keys.iter().enumerate() {
        let w = 1_000_000 - i as u32;
        let ch = char::from_u32(0x4E00 + i as u32).unwrap();
        let text = ch.to_string();
        b.add(KIND_SINGLE, k, &text, w, ENTRY_FLAG_CHAR).unwrap();
    }
    // B. 单键 "zh" 150 条 → exact limit 截到 100；prefix 每键只取前 30 条
    for i in 0..150u32 {
        let ch = char::from_u32(0x5E00 + i).unwrap();
        let text = ch.to_string();
        b.add(KIND_SINGLE, "zh", &text, 2_000_000 - i, ENTRY_FLAG_CHAR)
            .unwrap();
    }
    let built = b.build().unwrap();
    let d = PppyDict::from_vec(built.bytes).unwrap();

    let all = d.prefix_keys("a", KIND_SINGLE, 10_000);
    assert_eq!(all.len(), 256, "prefix_keys 必须截到 256 键");
    let hits = d.prefix_hits("a", KIND_SINGLE, 1000); // limit 截到 100
    assert_eq!(hits.len(), 100);
    let hits30 = d.prefix_hits("a", KIND_SINGLE, 30);
    assert_eq!(hits30.len(), 30);
    assert_eq!(hits30[0].weight, 1_000_000);
    assert!(d.prefix_hits("a", KIND_SINGLE, 0).is_empty());

    // 单键 150 条：精确查询 limit 150 被截到 100；默认 30
    let ex = d.exact_hits("zh", KIND_SINGLE, 150);
    assert_eq!(ex.len(), 100);
    assert_eq!(ex[0].weight, 2_000_000);
    assert_eq!(ex[99].weight, 2_000_000 - 99);
    assert_eq!(d.exact_hits("zh", KIND_SINGLE, 30).len(), 30);
    // 前缀查询每键只取前 30 条 → "zh" 键贡献 30 条
    let ph = d.prefix_hits("zh", KIND_SINGLE, 100);
    assert_eq!(ph.len(), 30);
    assert_eq!(ph[0].weight, 2_000_000);
    assert_eq!(ph[29].weight, 2_000_000 - 29);
    // 前缀 "z" 命中 "zh"（30 条）
    let pz = d.prefix_hits("z", KIND_SINGLE, 100);
    assert_eq!(pz.len(), 30);
    assert_eq!(pz[0].key, "zh");
}

// ---------------------------------------------------------------------------
// fuzz：种子语料 + 确定性变异（与 cargo-fuzz 目标共用 `fuzz_parse_pppy`）
// ---------------------------------------------------------------------------

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus/parse_pppy")
}

/// 生成/刷新 fuzz 种子语料（开发用：`cargo test -p pp-dict --test pppy_format -- --ignored regenerate_fuzz_corpus`）。
#[test]
#[ignore]
fn regenerate_fuzz_corpus() {
    let dir = corpus_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let empty = {
        let mut b = PppyBuilder::new();
        b.set_meta("source", "fuzz-seed-empty").unwrap();
        b.build().unwrap()
    };
    std::fs::write(dir.join("seed_empty.pppy"), &empty.bytes).unwrap();
    std::fs::write(dir.join("seed_mini.pppy"), &mini_built().bytes).unwrap();
    println!("wrote seeds to {}", dir.display());
}

#[test]
fn fuzz_corpus_seeds_pass() {
    let dir = corpus_dir();
    let mut entries = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("缺少 fuzz 语料目录 {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("pppy"))
        .collect::<Vec<_>>();
    entries.sort();
    assert!(entries.len() >= 2, "语料种子不足: {entries:?}");
    for p in entries {
        let data = std::fs::read(&p).unwrap();
        let v = PppyView::parse(&data)
            .unwrap_or_else(|e| panic!("种子 {} 应通过校验: {e}", p.display()));
        v.fuzz_touch();
        fuzz_parse_pppy(&data);
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn interesting_u32(rng: &mut Rng, len: usize) -> u32 {
    match rng.below(10) {
        0 => 0,
        1 => 1,
        2 => 8,
        3 => 0x40,
        4 => len as u32,
        5 => len.saturating_sub(1) as u32,
        6 => 0xFFFF_FFFF,
        7 => 2,
        8 => 2,
        _ => rng.next() as u32,
    }
}

fn run_mutations(cheap_iters: usize, payload_iters: usize, seed: u64) {
    let mut rng = Rng(seed);
    let empty = {
        let mut b = PppyBuilder::new();
        b.set_meta("source", "fuzz-seed-empty").unwrap();
        b.build().unwrap().bytes
    };
    let mini = mini_built().bytes;
    let seeds = [empty, mini];
    let header_u32_offs = [
        0x08usize, 0x10, 0x14, 0x18, 0x1C, 0x20, 0x24, 0x28, 0x2C, 0x30, 0x34, 0x38, 0x3C,
    ];
    let mut ok = 0usize;
    for it in 0..(cheap_iters + payload_iters) {
        let base = &seeds[it % seeds.len()];
        if it < cheap_iters {
            let mut buf = base.clone();
            let len = buf.len();
            match rng.below(7) {
                0..=2 => {
                    let off = header_u32_offs[rng.below(header_u32_offs.len() as u64) as usize];
                    set_u32(&mut buf, off, interesting_u32(&mut rng, len));
                }
                3 => {
                    let cut = match rng.below(4) {
                        0 => rng.below(65) as usize,
                        1 => len.saturating_sub(rng.below(64) as usize),
                        2 => rng.below(len as u64) as usize,
                        _ => len.saturating_sub(1),
                    };
                    buf.truncate(cut);
                }
                4 => {
                    let off = rng.below(64) as usize;
                    buf[off] ^= 1 << rng.below(8);
                }
                5 => {
                    let off = [0x18usize, 0x1C, 0x20, 0x28, 0x30][rng.below(5) as usize];
                    let cur = hdr_u32(&buf, off);
                    let v = cur.wrapping_add(match rng.below(4) {
                        0 => 1,
                        1 => 4,
                        2 => (-8i64) as u32,
                        _ => 8,
                    });
                    set_u32(&mut buf, off, v);
                }
                _ => {
                    let off = rng.below(72) as usize;
                    if rng.below(2) == 0 {
                        buf.remove(off);
                    } else {
                        buf.insert(off, rng.next() as u8);
                    }
                }
            }
            fuzz_parse_pppy(&buf);
            if let Ok(v) = PppyView::parse(&buf) {
                v.fuzz_touch();
                ok += 1;
            }
            continue;
        }
        // 负载变异（全量缓冲）
        let mut buf = base.clone();
        let len = buf.len();
        match rng.below(4) {
            0 => {
                // 截断到段边界附近
                let cut = match rng.below(4) {
                    0 => 0x40 + rng.below(32) as usize,
                    1 => hdr_u32(&buf, 0x1C) as usize,
                    2 => hdr_u32(&buf, 0x28) as usize,
                    _ => len.saturating_sub(rng.below(32) as usize),
                };
                buf.truncate(cut.min(len));
            }
            1 => {
                // 翻 payload 字节但不动 CRC → CrcMismatch
                if len > 0x40 {
                    let off = 0x40 + rng.below((len - 0x40) as u64) as usize;
                    buf[off] ^= 0xFF;
                }
            }
            2 => {
                // 尾部（meta）改字节并修复 CRC → 可能 BadMetaUtf8 / 仍合法
                let off = len - 1 - rng.below(8.min(len) as u64) as usize;
                buf[off] ^= 0x80;
                fix_crc(&mut buf);
            }
            _ => {
                // 头部改字节并修复 CRC（CRC 在 Header 之后，头部本不受 CRC 覆盖）
                let off = rng.below(60) as usize;
                buf[off] ^= 1 << rng.below(8);
            }
        }
        if let Ok(v) = PppyView::parse(&buf) {
            v.fuzz_touch();
            ok += 1;
        }
        fuzz_parse_pppy(&buf);
    }
    assert!(ok < cheap_iters + payload_iters, "变异输入不应全部合法");
}

#[test]
fn fuzz_mutation_harness_light() {
    run_mutations(2500, 300, 0x1f17_2026);
}

#[test]
#[ignore]
fn fuzz_mutation_harness_heavy() {
    run_mutations(50_000, 4000, 0x7e17_2026);
}

#[test]
fn header_offsets_sanity() {
    let good = mini_built().bytes;
    assert_ne!(hdr_u64(&good, 0x08), 0); // build_id
    assert_eq!(hdr_u16(&good, 0x04), 1);
    assert_eq!(hdr_u32(&good, 0x18), 0x40); // keys_off
    assert_eq!(&good[0..4], b"PPPY");
}
