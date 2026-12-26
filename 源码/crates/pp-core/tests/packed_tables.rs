//! T4.4：打包压缩内嵌表（PPK1）解码结果必须与 data/*.tsv 原文解析逐字段一致。

use std::path::PathBuf;

use pp_core::{
    PinyinChars, Wubi86Tables, CHARS_FILE, JIAN1_FILE, JIAN2_FILE, JIAN3_FILE, PINYIN_CHARS_FILE,
    ROOTS_FILE,
};

fn data_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("data")
        .join(rel)
}

fn read_text(rel: &str) -> String {
    let p = data_path(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("读取 {} 失败: {e}", p.display()))
}

#[test]
fn wubi86_embedded_matches_tsv_parse() {
    let parsed = Wubi86Tables::parse(
        &read_text(&format!("wubi86/{ROOTS_FILE}")),
        &read_text(&format!("wubi86/{CHARS_FILE}")),
        &read_text(&format!("wubi86/{JIAN1_FILE}")),
        &read_text(&format!("wubi86/{JIAN2_FILE}")),
        &read_text(&format!("wubi86/{JIAN3_FILE}")),
    )
    .expect("仓库 data/wubi86/*.tsv 应能通过解析/校验");
    let embedded = Wubi86Tables::embedded();
    assert_eq!(embedded.roots.len(), parsed.roots.len());
    assert_eq!(embedded.chars.len(), parsed.chars.len());
    assert_eq!(embedded.jian1.len(), parsed.jian1.len());
    assert_eq!(embedded.jian2.len(), parsed.jian2.len());
    assert_eq!(embedded.jian3.len(), parsed.jian3.len());
    // 逐字段全量比对（70,391 单字 + 4,211 简码；顺序/权重/全码/码点均须一致）。
    assert_eq!(*embedded, parsed);
    // 与 T1.2 锁定的计数一致。
    assert_eq!(embedded.chars.len(), 70_391);
    assert_eq!(embedded.jian1.len(), 25);
    assert_eq!(embedded.jian2.len(), 616);
    assert_eq!(embedded.jian3.len(), 3_570);
}

#[test]
fn pinyin_chars_embedded_matches_tsv_parse() {
    let parsed = PinyinChars::parse(&read_text(&format!("pinyin/{PINYIN_CHARS_FILE}")))
        .expect("仓库 data/pinyin/pinyin_chars.tsv 应能通过解析");
    let embedded = PinyinChars::embedded();
    assert_eq!(embedded.rows.len(), parsed.rows.len());
    assert_eq!(*embedded, parsed);
    assert_eq!(embedded.rows.len(), 17_064);
    // 主音抽样：一 → yi，〇 → ling。
    assert_eq!(
        embedded.primary('一').map(|r| r.pinyin.as_ref()),
        Some("yi")
    );
    assert_eq!(
        embedded.primary('〇').map(|r| r.pinyin.as_ref()),
        Some("ling")
    );
}
