//! T1.4 `ppwb` 格式集成测试：构建器/读取器往返、边界与拒错、确定性、mmap、穷举映射、
//! 以及确定性变异 fuzz（同一入口 `fuzz_parse_ppwb` 被 cargo-fuzz 目标复用）。

use std::ops::Range;
use std::path::PathBuf;

use pp_dict::ppwb::*;
use pp_dict::{crc32c, fuzz_parse_ppwb};

fn mini_builder() -> PpwbBuilder {
    let mut b = PpwbBuilder::new();
    b.set_meta("source", "unit-test").unwrap();
    b.set_meta("notes", "mini fixture").unwrap();
    b.add("a", "工", 100, ENTRY_FLAG_JIAN).unwrap();
    b.add("aaa", "工", 300, ENTRY_FLAG_JIAN).unwrap();
    b.add("aaaa", "工", 551, 0).unwrap();
    b.add("wq", "你", 600, ENTRY_FLAG_JIAN).unwrap();
    b.add("wqiy", "你", 1490, 0).unwrap();
    b.add("wqin", "您", 3090, 0).unwrap();
    b.add("wqvb", "您好", 50, ENTRY_FLAG_PHRASE).unwrap();
    b.add("ab", "你", 100, 0).unwrap();
    b.add("abc", "你", 100, 0).unwrap();
    b.add("x", "𠉎", 7, 0).unwrap();
    b
}

fn mini_built() -> PpwbBuilt {
    mini_builder().build().unwrap()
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
    let crc = crc32c(&b[0x50..]);
    set_u32(b, 0x48, crc);
}

fn entries_in(d: &PpwbDict, r: Range<u32>) -> Vec<(String, u32, u16)> {
    r.map(|i| {
        let e = d.entry(i).expect("entry in range");
        (d.entry_text(i).expect("text"), e.weight, e.flags)
    })
    .collect()
}

// ---------------------------------------------------------------------------
// 构建 / 解析往返
// ---------------------------------------------------------------------------

#[test]
fn empty_dictionary_roundtrip() {
    let mut b = PpwbBuilder::new();
    b.set_meta("source", "empty-test").unwrap();
    assert!(b.is_empty());
    let built = b.build().unwrap();
    assert_eq!(built.stats.entry_count, 0);
    assert_eq!(built.stats.unique_strings, 0);
    assert_eq!(built.stats.strings_bytes, 0);
    let bytes = built.bytes.clone();
    let d = PpwbDict::from_vec(bytes.clone()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(d.entries_len(), 0);
    assert_eq!(d.header().major, 1);
    assert_eq!(d.header().minor, 0);
    assert_eq!(d.header().kind, KIND_WUBI86);
    assert_eq!(d.header().flags, 0);
    assert_eq!(d.header().slot_count, SLOT_COUNT);
    assert_eq!(d.header().starts_count, STARTS_COUNT);
    assert_eq!(d.header().topk_rows, TOPK_ROWS);
    assert_eq!(d.header().topk_k, TOPK_K);
    assert_eq!(d.header().reserved, 0);
    assert_eq!(d.header().payload_crc32c, crc32c(&bytes[0x50..]));
    // starts 全 0
    assert_eq!(d.slot_range(0), Some(0..0));
    assert_eq!(d.slot_range(SLOT_COUNT - 1), Some(0..0));
    assert_eq!(d.exact_range("a"), Some(0..0));
    assert_eq!(d.prefix_range("a"), Some(0..0));
    assert_eq!(d.prefix_range("zzzz"), Some(0..0));
    // topk 全空
    assert_eq!(d.topk_row_indices("a"), Some([EMPTY_INDEX; 32]));
    assert_eq!(d.topk_entries("zzz"), Some(vec![]));
    assert_eq!(d.entry(0), None);
    assert_eq!(d.entry_text(0), None);
    // meta
    let meta = d.meta();
    assert!(meta.contains("source=empty-test\n"), "{meta}");
    assert!(meta.contains("entry_count=0\n"), "{meta}");
    assert!(meta.contains("built_by=pp-dict "), "{meta}");
    // 确定性
    let built2 = b.build().unwrap();
    assert_eq!(built.bytes, built2.bytes);
    assert_eq!(built.stats, built2.stats);
    // 文件最少 4.2MB（475,254 槽 starts + 18,278×32 topk）
    assert!(built.bytes.len() > 4_200_000);
    assert_eq!(built.stats.file_bytes, built.bytes.len());
}

#[test]
fn mini_dict_roundtrip_and_layout() {
    let built = mini_built();
    let bytes = &built.bytes;
    let d = PpwbDict::from_vec(bytes.clone()).unwrap();
    let h = *d.header();
    assert_eq!(h.entry_count, 10);
    assert_eq!(h.flags, 0); // 无 AUTO 词条
    assert_eq!(h.minor, 0);
    assert_eq!(h.reserved, 0);
    assert_eq!(h.payload_crc32c, crc32c(&bytes[0x50..]));
    // 偏移与对齐
    for (name, off) in [
        ("starts", h.starts_off),
        ("topk", h.topk_off),
        ("entries", h.entries_off),
        ("strings", h.strings_off),
        ("meta", h.meta_off),
    ] {
        assert_eq!(off % 8, 0, "{name} 未 8 字节对齐");
        assert!(off as usize <= bytes.len(), "{name} 越界");
    }
    assert_eq!(h.starts_off, 0x50);
    assert_eq!(h.strings_bytes % 2, 0);
    assert_eq!(h.meta_bytes as usize, d.meta().len());
    assert!(h.entries_off as usize + 10 * 16 <= h.strings_off as usize);
    assert_eq!(h.strings_bytes as usize, built.stats.strings_bytes as usize);
    assert_eq!(d.entries_len(), 10);
    // meta 键升序
    let meta = d.meta();
    let keys: Vec<&str> = meta.lines().map(|l| l.split('=').next().unwrap()).collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted);
    assert!(meta.contains("source=unit-test\n"));
    assert!(meta.contains("notes=mini fixture\n"));
    assert!(meta.contains("entry_count=10\n"));

    // 精确匹配 + flags
    assert_eq!(
        entries_in(&d, d.exact_range("a").unwrap()),
        vec![("工".to_string(), 100, ENTRY_FLAG_JIAN)]
    );
    assert_eq!(
        entries_in(&d, d.exact_range("aaaa").unwrap()),
        vec![("工".to_string(), 551, 0)]
    );
    assert_eq!(
        entries_in(&d, d.exact_range("wqvb").unwrap()),
        vec![("您好".to_string(), 50, ENTRY_FLAG_PHRASE)]
    );
    assert_eq!(d.exact_range("aaaa").unwrap().len(), 1);
    // 无此码 → 空区间；非法码 → None
    assert_eq!(d.exact_range("zzzz"), Some(10..10));
    assert_eq!(d.exact_range("A"), None);
    assert_eq!(d.exact_range(""), None);
    assert_eq!(d.exact_range("abcde"), None);

    // 前缀区间：wq → wq(600,你) wqin(3090,您) wqiy(1490,你) wqvb(50,您好)，按槽位升序
    let wq_range = d.prefix_range("wq").unwrap();
    assert_eq!(
        entries_in(&d, wq_range),
        vec![
            ("你".to_string(), 600, ENTRY_FLAG_JIAN),
            ("您".to_string(), 3090, 0),
            ("你".to_string(), 1490, 0),
            ("您好".to_string(), 50, ENTRY_FLAG_PHRASE),
        ]
    );
    // 前缀 "wq" 的槽位区间 = idx("wq")..idx("wq")+703
    let wq_slot = code_slot("wq").unwrap();
    assert_eq!(prefix_slot_range("wq"), Some(wq_slot..wq_slot + 703));
    // 4 位前缀 = 精确区间
    assert_eq!(d.prefix_range("wqiy"), d.exact_range("wqiy"));
    assert_eq!(d.prefix_range("wqiy").unwrap().len(), 1);

    // TopK 行 "wq"：按 weight 降序 您(3090) → 你(1490) → 你(600) → 您好(50)，其余 MAX
    let row = d.topk_row_indices("wq").unwrap();
    let texts: Vec<String> = row
        .iter()
        .take_while(|&&i| i != EMPTY_INDEX)
        .map(|&i| d.entry_text(i).unwrap())
        .collect();
    let weights: Vec<u32> = row
        .iter()
        .take_while(|&&i| i != EMPTY_INDEX)
        .map(|&i| d.entry(i).unwrap().weight)
        .collect();
    assert_eq!(texts, vec!["您", "你", "你", "您好"]);
    assert_eq!(weights, vec![3090, 1490, 600, 50]);
    assert!(row[4..].iter().all(|&v| v == EMPTY_INDEX));

    // TopK 行 "a"：aaaa 工551 → aaa 工300 → 同权 100 按文本码序（你<工）：
    //   ab 你、abc 你（同字同权按 entry 下标升序：ab 在前）、a 工
    let row = d.topk_row_indices("a").unwrap();
    let got: Vec<(String, u32)> = row
        .iter()
        .take_while(|&&i| i != EMPTY_INDEX)
        .map(|&i| (d.entry_text(i).unwrap(), d.entry(i).unwrap().weight))
        .collect();
    assert_eq!(
        got,
        vec![
            ("工".to_string(), 551),
            ("工".to_string(), 300),
            ("你".to_string(), 100),
            ("你".to_string(), 100),
            ("工".to_string(), 100),
        ]
    );
    // 行 "ab"：ab 你(100) 先于 abc 你(100)（entry 下标升序）
    let row_ab = d.topk_entries("ab").unwrap();
    assert_eq!(row_ab.len(), 2);
    assert_eq!(d.entry_text(row_ab[0]).unwrap(), "你");
    assert_eq!(d.entry_text(row_ab[1]).unwrap(), "你");
    assert!(row_ab[0] < row_ab[1]);
    // 行 "b" 空
    assert_eq!(d.topk_row_indices("b").unwrap(), [EMPTY_INDEX; 32]);
    // 4 位前缀没有 topk 行
    assert_eq!(d.topk_row_indices("wqiy"), None);

    // 非 BMP 词条（代理对，str_len=2）
    let xr = d.exact_range("x").unwrap();
    assert_eq!(xr.len(), 1);
    let e = d.entry(xr.start).unwrap();
    assert_eq!(e.str_len, 2);
    assert_eq!(d.entry_text(xr.start).unwrap(), "𠉎");
    assert_eq!(d.entry_text_utf16(xr.start).unwrap(), vec![0xD840, 0xDE4E]);

    // 字符串池去重：工（a/aaa/aaaa）共用同一 str_off
    let offs: Vec<u32> = ["a", "aaa", "aaaa"]
        .iter()
        .map(|c| {
            let r = d.exact_range(c).unwrap();
            d.entry(r.start).unwrap().str_off
        })
        .collect();
    assert_eq!(offs[0], offs[1]);
    assert_eq!(offs[1], offs[2]);
    assert_eq!(built.stats.unique_strings, 5); // 工/你/您/您好/𠉎 五个不同文本

    // 越界访问器返回 None
    assert_eq!(d.entry(10), None);
    assert_eq!(d.entry_text(10), None);
    assert_eq!(d.entry_text_utf16(10), None);
    assert_eq!(d.slot_range(SLOT_COUNT), None);
    assert_eq!(d.slot_range(SLOT_COUNT - 1), Some(10..10));
    assert_eq!(d.exact_range("y"), Some(10..10));
}

#[test]
fn builder_dedup_validation_and_auto_flag() {
    let mut b = PpwbBuilder::new();
    // 输入校验
    assert_eq!(b.add("", "工", 1, 0), Err(BuildError::EmptyCode));
    assert_eq!(
        b.add("A", "工", 1, 0),
        Err(BuildError::InvalidCode("A".into()))
    );
    assert_eq!(
        b.add("abcde", "工", 1, 0),
        Err(BuildError::InvalidCode("abcde".into()))
    );
    assert_eq!(
        b.add("ab1", "工", 1, 0),
        Err(BuildError::InvalidCode("ab1".into()))
    );
    assert_eq!(
        b.add("a", "工", 1, 0x0100),
        Err(BuildError::BadFlags(0x0100))
    );
    assert_eq!(b.add("a", "", 1, 0), Err(BuildError::InvalidText("空文本")));
    for bad in [
        "a b",
        "a\tb",
        "a\nb",
        "a\rb",
        "a\u{0}b",
        "a\u{7f}b",
        "a\u{3000}b",
    ] {
        assert!(
            matches!(b.add("a", bad, 1, 0), Err(BuildError::InvalidText(_))),
            "文本 {bad:?} 应被拒"
        );
    }
    let s33 = "a".repeat(33);
    assert_eq!(
        b.add("a", &s33, 1, 0),
        Err(BuildError::TextTooLong { units: 33 })
    );
    let s32 = "a".repeat(32);
    assert!(b.add("zzzz", &s32, 1, 0).is_ok());
    // 16 个 emoji（每个 2 units）= 32 ok；17 个 = 34 拒
    let e16: String = "😀".repeat(16);
    let e17: String = "😀".repeat(17);
    assert!(b.add("zzzy", &e16, 1, 0).is_ok());
    assert_eq!(
        b.add("zzzx", &e17, 1, 0),
        Err(BuildError::TextTooLong { units: 34 })
    );
    // meta 校验
    assert!(matches!(b.set_meta("", "v"), Err(BuildError::MetaKey(_))));
    assert!(matches!(
        b.set_meta("bad key", "v"),
        Err(BuildError::MetaKey(_))
    ));
    assert!(matches!(b.set_meta("键", "v"), Err(BuildError::MetaKey(_))));
    assert!(matches!(
        b.set_meta("k", "a\nb"),
        Err(BuildError::MetaValue(_))
    ));
    assert!(b.set_meta("source.v1-x_y", "ok").is_ok());

    // 去重合并
    let mut d = PpwbBuilder::new();
    d.add("wq", "你", 100, 0).unwrap();
    d.add("wq", "你", 200, ENTRY_FLAG_PHRASE).unwrap(); // 更高权重替换
    d.add("wq", "你", 200, ENTRY_FLAG_AUTO).unwrap(); // 同权重：flags 合并
    d.add("wq", "你", 50, ENTRY_FLAG_JIAN).unwrap(); // 更低权重：忽略
    d.add("wq", "您", 100, 0).unwrap(); // 不同文本：独立条目
    assert_eq!(d.len(), 2);
    let built = d.build().unwrap();
    assert_eq!(built.stats.entry_count, 2);
    assert_eq!(built.stats.duplicates_merged, 3);
    assert_eq!(built.stats.header_flags, HEADER_FLAG_AUTO);
    let parsed = PpwbDict::from_vec(built.bytes).unwrap();
    assert_eq!(parsed.header().flags, HEADER_FLAG_AUTO);
    assert_eq!(
        entries_in(&parsed, parsed.exact_range("wq").unwrap()),
        vec![
            ("你".to_string(), 200, ENTRY_FLAG_PHRASE | ENTRY_FLAG_AUTO),
            ("您".to_string(), 100, 0),
        ]
    );
}

#[test]
fn builder_extra_and_piny_in_only_flags_roundtrip() {
    let mut b = PpwbBuilder::new();
    b.add_with_extra("ab", "词", 5, ENTRY_FLAG_PINYIN_ONLY, 0xDEAD_BEEF)
        .unwrap();
    let built = b.build().unwrap();
    let d = PpwbDict::from_vec(built.bytes).unwrap();
    let r = d.exact_range("ab").unwrap();
    assert_eq!(r.len(), 1);
    let e = d.entry(r.start).unwrap();
    assert_eq!(e.extra, 0xDEAD_BEEF);
    assert_eq!(e.flags, ENTRY_FLAG_PINYIN_ONLY);
    assert_eq!(d.entry_text(r.start).as_deref(), Some("词"));
}

// ---------------------------------------------------------------------------
// Header / 几何 / CRC 拒错
// ---------------------------------------------------------------------------

#[test]
fn rejects_short_and_bad_header() {
    let good = mini_built().bytes;
    // 过短
    assert_eq!(
        PpwbView::parse(&[]).unwrap_err(),
        PpwbError::TooShort { len: 0, need: 80 }
    );
    assert_eq!(
        PpwbView::parse(&good[..79]).unwrap_err(),
        PpwbError::TooShort { len: 79, need: 80 }
    );
    assert!(matches!(
        PpwbDict::from_vec(good[..10].to_vec()).unwrap_err(),
        PpwbError::TooShort { .. }
    ));

    let mut b = good.clone();
    b[0] = b'X';
    assert_eq!(PpwbView::parse(&b).unwrap_err(), PpwbError::BadMagic);

    let mut b = good.clone();
    set_u16(&mut b, 0x04, 2);
    assert_eq!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::UnsupportedVersion { major: 2, minor: 0 }
    );

    // 次版本宽松：minor=1 仍可读
    let mut b = good.clone();
    set_u16(&mut b, 0x06, 1);
    assert!(PpwbView::parse(&b).is_ok());

    let mut b = good.clone();
    set_u32(&mut b, 0x08, 2);
    assert_eq!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::UnsupportedKind(2)
    );

    let mut b = good.clone();
    set_u32(&mut b, 0x0C, 2);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadHeader(_)
    ));

    let mut b = good.clone();
    set_u32(&mut b, 0x4C, 1);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadHeader(_)
    ));

    for (off, val) in [
        (0x1Cusize, 1u32), // slot_count
        (0x24, 2),         // starts_count
        (0x2C, 3),         // topk_rows
        (0x30, 4),         // topk_k
        (0x3C, 3),         // strings_bytes 奇数
    ] {
        let mut b = good.clone();
        set_u32(&mut b, off, val);
        assert!(
            matches!(PpwbView::parse(&b).unwrap_err(), PpwbError::BadHeader(_)),
            "off=0x{off:X} val={val}"
        );
    }

    // 对齐
    for off in [0x20usize, 0x28, 0x34, 0x38, 0x40] {
        let mut b = good.clone();
        let orig = hdr_u32(&b, off);
        set_u32(&mut b, off, orig + 1);
        assert!(
            matches!(PpwbView::parse(&b).unwrap_err(), PpwbError::Misaligned(_)),
            "off=0x{off:X}"
        );
    }

    // starts_off < 0x50
    let mut b = good.clone();
    set_u32(&mut b, 0x20, 0x48);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::OutOfBounds(_)
    ));

    // 段重叠 / 越界
    let mut b = good.clone();
    let entries_off = hdr_u32(&b, 0x34);
    set_u32(&mut b, 0x28, entries_off); // topk 与 entries 同起点 → topk 越界/重叠
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::OutOfBounds(_)
    ));

    let mut b = good.clone();
    let sb = hdr_u32(&b, 0x3C);
    set_u32(&mut b, 0x3C, sb + 4); // 多 4 字节 → 越过 meta_off 重叠
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::OutOfBounds(_)
    ));

    let mut b = good.clone();
    set_u32(&mut b, 0x44, u32::MAX); // meta_bytes
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::OutOfBounds(_)
    ));

    let mut b = good.clone();
    set_u32(&mut b, 0x18, 100_000); // entry_count 导致 entries 段越界
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::OutOfBounds(_)
    ));

    // CRC：改存储值 / 改 payload 一个字节
    let mut b = good.clone();
    let stored = hdr_u32(&b, 0x48);
    set_u32(&mut b, 0x48, stored ^ 1);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::CrcMismatch { .. }
    ));

    let mut b = good.clone();
    let n = b.len();
    b[n - 1] ^= 0x01;
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::CrcMismatch { .. }
    ));

    // 截断：头尾及每个段边界附近采样，全部 Err
    let h = *PpwbView::parse(&good).unwrap().header();
    let mut cuts: Vec<usize> = (0..=96).collect();
    for off in [
        h.starts_off,
        h.topk_off,
        h.entries_off,
        h.strings_off,
        h.meta_off,
        good.len() as u32,
    ] {
        for d in [-16i64, -8, -4, -2, -1] {
            let c = off as i64 + d;
            if c >= 0 {
                cuts.push(c as usize);
            }
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    for c in cuts {
        if c >= good.len() {
            continue;
        }
        assert!(
            PpwbView::parse(&good[..c]).is_err(),
            "截断到 {c} 字节应返回 Err"
        );
    }
}

#[test]
fn rejects_deep_corruption_even_with_fixed_crc() {
    let good = mini_built().bytes;
    let h = *PpwbView::parse(&good).unwrap().header();
    let starts_off = h.starts_off as usize;
    let entries_off = h.entries_off as usize;
    let strings_off = h.strings_off as usize;
    let meta_off = h.meta_off as usize;
    let topk_off = h.topk_off as usize;

    // starts[0] != 0
    let mut b = good.clone();
    set_u32(&mut b, starts_off, 1);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadStarts(_)
    ));

    // starts 非单调：starts[2] = 0 < starts[1] = 1（slot1 区间 1..0 → BadStarts）
    let mut b = good.clone();
    assert_eq!(hdr_u32(&b, starts_off + 4), 1);
    set_u32(&mut b, starts_off + 8, 0);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadStarts(_)
    ));

    // 哨兵 != entry_count
    let mut b = good.clone();
    let sentinel_off = starts_off + (SLOT_COUNT as usize) * 4;
    set_u32(&mut b, sentinel_off, h.entry_count + 1);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadStarts(_)
    ));

    // starts 某元素 > entry_count
    let mut b = good.clone();
    set_u32(&mut b, starts_off + 4, h.entry_count + 1);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadStarts(_)
    ));

    // Entry：str_off 越界 / str_len=0 / str_len=33 / 保留 flags / 非法 UTF-16
    let e0 = entries_off;
    for (off, val) in [
        (e0, u32::MAX),
        (e0 + 4, 0u32),
        (e0 + 4, 33),
        (e0 + 8, 0x0100),
    ] {
        let mut b = good.clone();
        if off == e0 + 8 {
            set_u16(&mut b, e0 + 6, 0x0100);
        } else {
            set_u32(&mut b, off, val);
        }
        fix_crc(&mut b);
        assert!(
            matches!(PpwbView::parse(&b).unwrap_err(), PpwbError::BadEntry { .. }),
            "off=+{} val={val}",
            off - e0
        );
    }
    // 非法 UTF-16：把 entry#0 指向的池单元改成孤立高代理 0xD800
    let mut b = good.clone();
    let r0 = entries_in(&PpwbDict::from_vec(good.clone()).unwrap(), 0..10);
    assert_eq!(r0.len(), 10);
    let e0_meta = PpwbDict::from_vec(good.clone()).unwrap().entry(0).unwrap();
    let unit_off = strings_off + (e0_meta.str_off as usize) * 2;
    set_u16(&mut b, unit_off, 0xD800);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadEntry { reason, .. } if reason.contains("UTF-16")
    ));

    // 槽内排序：找到有 2+ 条目的槽（"a" 槽只有 1 条？ mini 里 "a"=工；找 "wqiy"? 1 条。
    // 用 entry_count 找槽：直接构造一个同槽双条目的字典来测排序。
    let mut sb = PpwbBuilder::new();
    sb.add("aaaa", "啊", 100, 0).unwrap();
    sb.add("aaaa", "阿", 100, 0).unwrap();
    sb.add("aaaa", "哎", 200, 0).unwrap();
    let sgood = sb.build().unwrap().bytes;
    let sh = *PpwbView::parse(&sgood).unwrap().header();
    let s_entries = sh.entries_off as usize;
    let sd = PpwbDict::from_vec(sgood.clone()).unwrap();
    assert_eq!(
        entries_in(&sd, sd.exact_range("aaaa").unwrap()),
        vec![
            ("哎".to_string(), 200, 0),
            ("啊".to_string(), 100, 0),
            ("阿".to_string(), 100, 0)
        ]
    );
    // 破坏 weight 降序：把首条（哎 200）改成 50
    let mut b = sgood.clone();
    set_u32(&mut b, s_entries + 8, 50);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadEntry { reason, .. } if reason.contains("weight")
    ));
    // 破坏同权文本序：交换两条同权 100 的 Entry（16 字节记录）
    let mut b = sgood.clone();
    let (i1, i2) = (s_entries + 16, s_entries + 32);
    let first: Vec<u8> = b[i1..i1 + 16].to_vec();
    let second: Vec<u8> = b[i2..i2 + 16].to_vec();
    b[i1..i1 + 16].copy_from_slice(&second);
    b[i2..i2 + 16].copy_from_slice(&first);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadEntry { reason, .. } if reason.contains("UTF-16 码序")
    ));

    // 重复同权同文本允许（校验不拒绝）
    // meta 非法 UTF-8
    let mut b = good.clone();
    let meta_len = h.meta_bytes as usize;
    assert!(meta_len >= 2);
    b[meta_off] = 0xFF;
    b[meta_off + 1] = 0xFE;
    fix_crc(&mut b);
    assert_eq!(PpwbView::parse(&b).unwrap_err(), PpwbError::BadMetaUtf8);

    // TopK：下标越界；空位后仍有条目
    let mut b = good.clone();
    set_u32(&mut b, topk_off, h.entry_count); // 第一行第一个槽越界
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadTopk { .. }
    ));

    let mut b = good.clone();
    set_u32(&mut b, topk_off, EMPTY_INDEX);
    set_u32(&mut b, topk_off + 5 * 4, 0);
    fix_crc(&mut b);
    assert!(matches!(
        PpwbView::parse(&b).unwrap_err(),
        PpwbError::BadTopk { reason, .. } if reason.contains("空位")
    ));
}

// ---------------------------------------------------------------------------
// 映射 / mmap
// ---------------------------------------------------------------------------

#[test]
fn slot_roundtrip_all_475254() {
    let mut seen = vec![false; SLOT_COUNT as usize];
    for slot in 0..SLOT_COUNT {
        let code = slot_code(slot).unwrap_or_else(|| panic!("slot {slot} 无码"));
        assert!(!code.is_empty() && code.len() <= 4);
        assert_eq!(code_slot(&code), Some(slot), "code {code}");
        seen[slot as usize] = true;
        // 前缀区间终点不得超过总槽数
        let r = prefix_slot_range(&code).unwrap();
        assert!(r.start <= slot && r.end > slot && r.end <= SLOT_COUNT);
        let _ = code;
    }
    assert!(seen.iter().all(|&x| x));
    assert_eq!(slot_code(SLOT_COUNT), None);
    // 每个 1–3 位前缀恰有一行 topk，总行数 18278
    let mut rows = vec![false; TOPK_ROWS as usize];
    for len in 1..=3usize {
        let mut buf = vec![b'a'; len];
        let total = 26usize.pow(len as u32);
        for i in 0..total {
            let mut x = i;
            for p in (0..len).rev() {
                buf[p] = b'a' + (x % 26) as u8;
                x /= 26;
            }
            let p = std::str::from_utf8(&buf).unwrap();
            let row = topk_row(p).unwrap() as usize;
            assert!(
                row < TOPK_ROWS as usize && !rows[row],
                "prefix {p} row {row}"
            );
            rows[row] = true;
        }
    }
    assert!(rows.iter().all(|&x| x));
}

#[test]
fn mmap_open_and_io_errors() {
    let built = mini_built();
    let dir = std::env::temp_dir();
    let path = dir.join(format!("ppwb_test_{}.ppwb", std::process::id()));
    std::fs::write(&path, &built.bytes).unwrap();
    let d = PpwbDict::open(&path).unwrap();
    assert_eq!(d.header().entry_count, 10);
    assert_eq!(d.header().build_id, built.stats.build_id);
    let r = d.exact_range("wqvb").unwrap();
    assert_eq!(d.entry_text(r.start).as_deref(), Some("您好"));
    assert_eq!(
        entries_in(&d, d.prefix_range("wq").unwrap()),
        entries_in(
            &PpwbDict::from_vec(built.bytes.clone()).unwrap(),
            d.prefix_range("wq").unwrap()
        )
    );
    assert_eq!(
        d.meta(),
        PpwbDict::from_vec(built.bytes.clone()).unwrap().meta()
    );
    // 视图与字典一致
    let v = d.view();
    assert_eq!(v.header(), d.header());
    assert_eq!(v.topk_row_indices("wq"), d.topk_row_indices("wq"));
    std::fs::remove_file(&path).unwrap();

    // 不存在的文件
    let missing = dir.join(format!("ppwb_missing_{}.ppwb", std::process::id()));
    match PpwbDict::open(&missing) {
        Err(PpwbError::Io(_)) => {}
        other => panic!("expected Io, got {other:?}"),
    }
    // 过短文件
    let short = dir.join(format!("ppwb_short_{}.ppwb", std::process::id()));
    std::fs::write(&short, b"PPWB").unwrap();
    match PpwbDict::open(&short) {
        Err(PpwbError::TooShort { len: 4, need: 80 }) => {}
        other => panic!("expected TooShort, got {other:?}"),
    }
    std::fs::remove_file(&short).unwrap();
}

// ---------------------------------------------------------------------------
// fuzz：种子语料 + 确定性变异（与 cargo-fuzz 目标共用 `fuzz_parse_ppwb`）
// ---------------------------------------------------------------------------

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus/parse_ppwb")
}

/// 生成/刷新 fuzz 种子语料（开发用：`cargo test -p pp-dict --test ppwb_format -- --ignored regenerate_fuzz_corpus`）。
#[test]
#[ignore]
fn regenerate_fuzz_corpus() {
    let dir = corpus_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let empty = {
        let mut b = PpwbBuilder::new();
        b.set_meta("source", "fuzz-seed-empty").unwrap();
        b.build().unwrap()
    };
    std::fs::write(dir.join("seed_empty.ppwb"), &empty.bytes).unwrap();
    std::fs::write(dir.join("seed_mini.ppwb"), &mini_built().bytes).unwrap();
    println!("wrote seeds to {}", dir.display());
}

#[test]
fn fuzz_corpus_seeds_pass() {
    let dir = corpus_dir();
    let mut count = 0usize;
    let mut entries = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("缺少 fuzz 语料目录 {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("ppwb"))
        .collect::<Vec<_>>();
    entries.sort();
    assert!(entries.len() >= 2, "语料种子不足: {entries:?}");
    for p in entries {
        let data = std::fs::read(&p).unwrap();
        let v = PpwbView::parse(&data)
            .unwrap_or_else(|e| panic!("种子 {} 应通过校验: {e}", p.display()));
        v.fuzz_touch();
        fuzz_parse_ppwb(&data);
        count += 1;
    }
    assert!(count >= 2);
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
    match rng.below(12) {
        0 => 0,
        1 => 1,
        2 => 8,
        3 => 80,
        4 => 0x50,
        5 => len as u32,
        6 => len.saturating_sub(1) as u32,
        7 => 0xFFFF_FFFF,
        8 => 0x7FFF_FFFF,
        9 => 2,
        10 => 475_254,
        _ => rng.next() as u32,
    }
}

/// 确定性变异：以语料种子为起点做截断/改头/翻字节/插删，全部喂给 `fuzz_parse_ppwb`（不得 panic）。
/// 便宜操作（头部/几何/截断）跑得多；会走到全量 CRC（4MB+）的负载变异跑得少。
fn run_mutations(cheap_iters: usize, payload_iters: usize, seed: u64) {
    let mut rng = Rng(seed);
    let empty = {
        let mut b = PpwbBuilder::new();
        b.set_meta("source", "fuzz-seed-empty").unwrap();
        b.build().unwrap().bytes
    };
    let mini = mini_built().bytes;
    let seeds = [empty, mini];
    let header_u32_offs = [
        0x04usize, 0x08, 0x0C, 0x18, 0x1C, 0x20, 0x24, 0x28, 0x2C, 0x30, 0x34, 0x38, 0x3C, 0x40,
        0x44, 0x48, 0x4C,
    ];
    let mut ok = 0usize;
    for it in 0..(cheap_iters + payload_iters) {
        let base = &seeds[it % seeds.len()];
        if it < cheap_iters {
            // 便宜变异：只取头部 + 少量字节（≤160B），避免每次复制 4MB 全量缓冲；
            // 偏移字段仍指向原始数值，几何检查会快速拒错。
            let mut buf: Vec<u8> = base[..base.len().min(160)].to_vec();
            let len = buf.len();
            match rng.below(7) {
                0..=2 => {
                    // 改头部 u32 字段
                    let off = header_u32_offs[rng.below(header_u32_offs.len() as u64) as usize];
                    set_u32(&mut buf, off, interesting_u32(&mut rng, len));
                }
                3 => {
                    // 截断（含 0..96 与末尾附近）
                    let cut = match rng.below(4) {
                        0 => rng.below(97) as usize,
                        1 => len.saturating_sub(rng.below(64) as usize),
                        2 => rng.below(len as u64) as usize,
                        _ => len.saturating_sub(1),
                    };
                    buf.truncate(cut);
                }
                4 => {
                    // 头部字节翻转 / 魔数与版本扰动
                    let off = rng.below(80) as usize;
                    buf[off] ^= 1 << rng.below(8);
                }
                5 => {
                    // starts_off 邻近值（未对齐 / 重叠 / 过小）
                    let off = [0x20usize, 0x28, 0x34, 0x38, 0x40][rng.below(5) as usize];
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
                    // 头部插/删字节
                    let off = rng.below(90) as usize;
                    if rng.below(2) == 0 {
                        buf.remove(off);
                    } else {
                        buf.insert(off, rng.next() as u8);
                    }
                }
            }
            fuzz_parse_ppwb(&buf);
            if let Ok(v) = PpwbView::parse(&buf) {
                v.fuzz_touch();
                ok += 1;
            }
            continue;
        }
        // 负载变异（全量缓冲）：截断到段边界附近 / 翻字节 / 修 CRC 后改尾部
        let mut buf = base.clone();
        let len = buf.len();
        {
            match rng.below(3) {
                0 => {
                    let off = hdr_u32(&buf, 0x28) as usize; // topk_off 附近
                    let cut = off.saturating_sub(rng.below(32) as usize);
                    buf.truncate(cut);
                }
                1 => {
                    // 翻 payload 字节但不动 CRC → 应 CrcMismatch
                    let off = 80 + rng.below((len - 80) as u64) as usize;
                    buf[off] ^= 0xFF;
                }
                _ => {
                    // 尾部（meta）改字节并修复 CRC → 可能走到 BadMetaUtf8 / 仍合法
                    let off = len - 1 - rng.below(8) as usize;
                    buf[off] ^= 0x80;
                    fix_crc(&mut buf);
                }
            }
        }
        // 统一入口：绝不 panic
        if let Ok(v) = PpwbView::parse(&buf) {
            v.fuzz_touch();
            ok += 1;
        }
        fuzz_parse_ppwb(&buf);
    }
    assert!(ok < cheap_iters + payload_iters, "变异输入不应全部合法");
}

#[test]
fn fuzz_mutation_harness_light() {
    // 便宜变异 2,500 次 + 重负载变异 24 次（debug 下也要秒级完成）
    run_mutations(2500, 24, 0x1f14_2026);
}

#[test]
#[ignore]
fn fuzz_mutation_harness_heavy() {
    // release 下跑：`cargo test --release -p pp-dict --test ppwb_format -- --ignored fuzz_mutation_harness_heavy --nocapture`
    run_mutations(50_000, 400, 0x7e14_2026);
}

#[test]
fn header_offsets_sanity() {
    let good = mini_built().bytes;
    // build_id 为 64 位内容哈希，非 0
    assert_ne!(hdr_u64(&good, 0x10), 0);
    // starts 起点固定 0x50；固定字段自洽
    assert_eq!(hdr_u32(&good, 0x20), 0x50);
    assert_eq!(hdr_u32(&good, 0x2C), TOPK_ROWS);
}
