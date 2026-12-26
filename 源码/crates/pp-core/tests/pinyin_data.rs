//! T1.6 拼音数据集成测试：从仓库 `data/pinyin/*.tsv` 读盘解析校验（与内嵌表逐项一致），
//! 并用真实数据验证 T1.8 验收用例所依赖的键构造/查询样例：
//! `nihao→你好`、`nh→你好`、`zgrm→中国人民`、`xi'an→西安`、`lve/lue` 兼容、单字音节键、多音字、缺失字回退。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use pp_core::{
    PinyinChars, PinyinWords, SyllableTable, Wubi86Tables, MAX_SYLLABLE_LEN, PINYIN_CHARS_FILE,
    PINYIN_WORDS_FILE, SYLLABLES_FILE,
};

fn repo_pinyin_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/pinyin")
}

fn read_text(name: &str) -> String {
    let p = repo_pinyin_dir().join(name);
    let s =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("读取 {} 失败: {e}", p.display()));
    s.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(s)
}

struct Loaded {
    syll: SyllableTable,
    chars: PinyinChars,
    words: PinyinWords,
}

fn load_disk() -> Loaded {
    let syll = SyllableTable::parse(&read_text(SYLLABLES_FILE)).unwrap();
    let chars = PinyinChars::parse(&read_text(PINYIN_CHARS_FILE)).unwrap();
    let words = PinyinWords::parse(&read_text(PINYIN_WORDS_FILE)).unwrap();
    Loaded { syll, chars, words }
}

#[test]
fn disk_data_valid_and_matches_embedded() {
    let d = load_disk();
    assert_eq!(&d.syll, SyllableTable::embedded());
    assert_eq!(&d.chars, PinyinChars::embedded());

    let ss = d.syll.validate().unwrap();
    assert_eq!((ss.syllables, ss.aliases), (427, 2));
    let cs = d.chars.validate(&d.syll).unwrap();
    assert_eq!(
        (cs.rows, cs.chars, cs.polyphone_chars, cs.max_readings),
        (17064, 16486, 537, 4)
    );
    assert_eq!((cs.zero_weight_rows, cs.max_weight), (1731, 4_828_294));
    let ws = d.words.validate(&d.syll).unwrap();
    assert_eq!(
        (ws.rows, ws.unique_words, ws.multi_reading_words),
        (48078, 47953, 125)
    );
    assert_eq!((ws.len2, ws.len3, ws.len4), (34072, 7379, 6627));
    assert_eq!((ws.max_word_len, ws.max_syllables), (4, 4));
    assert_eq!((ws.min_weight, ws.max_weight), (1, 373_855));
}

/// T1.8 验收/黄金样例：由词表构造 全拼键 / 简拼键 / 单字音节键 索引（pppy 构建时同口径）后查真实样例。
#[test]
fn golden_mixed_input_keys() {
    let d = load_disk();
    let s = &d.syll;
    let c = &d.chars;
    let w = &d.words;

    let mut full: HashMap<String, Vec<(&str, u32)>> = HashMap::new();
    let mut initial: HashMap<String, Vec<(&str, u32)>> = HashMap::new();
    for r in &w.rows {
        full.entry(r.full_key())
            .or_default()
            .push((r.word.as_ref(), r.weight));
        initial
            .entry(r.initial_key())
            .or_default()
            .push((r.word.as_ref(), r.weight));
    }
    for v in full.values_mut() {
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    }
    for v in initial.values_mut() {
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    }
    fn top<'a>(m: &'a HashMap<String, Vec<(&'a str, u32)>>, k: &str) -> Option<&'a str> {
        m.get(k).and_then(|v| v.first().map(|x| x.0))
    }
    fn has(m: &HashMap<String, Vec<(&str, u32)>>, k: &str, word: &str) -> bool {
        m.get(k).is_some_and(|v| v.iter().any(|(x, _)| *x == word))
    }

    // 全拼键（音节以 ' 连接）
    assert_eq!(top(&full, "ni'hao"), Some("你好"));
    assert_eq!(top(&full, "zhong'guo"), Some("中国"));
    assert_eq!(top(&full, "zhong'guo'ren'min"), Some("中国人民"));
    assert_eq!(top(&full, "shu'ru'fa"), Some("输入法"));
    assert_eq!(top(&full, "xi'an"), Some("西安"));
    assert_eq!(top(&full, "yin'hang"), Some("银行"));
    assert_eq!(top(&full, "hang'zhang"), Some("行长"));
    assert!(has(&full, "wu'bi", "五笔"));

    // 简拼键（各音节首字母连写）
    assert_eq!(top(&initial, "nh"), Some("你好"));
    assert_eq!(top(&initial, "zgrm"), Some("中国人民"));
    assert_eq!(top(&initial, "zgr"), Some("中国人"));
    assert_eq!(top(&initial, "srf"), Some("输入法"));
    assert_eq!(top(&initial, "xa"), Some("西安"));
    assert!(has(&initial, "zg", "中国"));
    assert!(has(&initial, "wb", "五笔"));

    // lve / lue 兼容：输入 lve 经音节表规范成 lue → 与词典规范形一致
    assert_eq!(s.lookup("lve"), Some("lue"));
    assert_eq!(s.lookup("lue"), Some("lue"));
    assert_eq!(s.lookup("nve"), Some("nue"));
    assert_eq!(s.lookup("nue"), Some("nue"));
    assert_eq!(c.primary('略').unwrap().pinyin.as_ref(), "lue");
    assert_eq!(c.primary('虐').unwrap().pinyin.as_ref(), "nue");
    assert!(has(&full, "lue'dai", "略带"));
    assert!(has(&full, "lue'duo", "掠夺"));
    // xi'an 的两个音节都在表内（' 视为音节边界，由 T1.8 DP 切分）
    assert!(s.contains("xi") && s.contains("an"));
    // nihao 存在完整音节切分 ni + hao
    assert!(s.contains("ni") && s.contains("hao"));

    // 多音字（权重高者为主音；两读都可查）
    assert_eq!(c.pinyins('行'), vec!["xing", "hang"]);
    assert_eq!(c.pinyins('长'), vec!["chang", "zhang"]);
    assert_eq!(c.pinyins('重'), vec!["zhong", "chong"]);
    assert_eq!(c.pinyins('嗯'), vec!["en", "n", "ng"]);

    // 单字音节键（kind=3 单字）：同音节按权重降序，首位为高频字
    let mut singles: HashMap<&str, Vec<(char, u32)>> = HashMap::new();
    for r in &c.rows {
        singles
            .entry(r.pinyin.as_ref())
            .or_default()
            .push((r.ch, r.weight));
    }
    for v in singles.values_mut() {
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }
    assert_eq!(singles["ni"][0], ('你', 973_526));
    assert_eq!(singles["hao"][0].0, '好');
    assert_eq!(singles["zhong"][0].0, '中');
    assert_eq!(singles["lue"][0].0, '略');
    assert_eq!(singles["nue"][0].0, '虐');
    assert_eq!(singles["lv"][0].0, '率'); // 率 lv 6211 > 绿 lv 4675
    assert!(singles["lv"].iter().any(|(ch, _)| *ch == '绿'));
    assert!(singles["hang"].iter().any(|(ch, _)| *ch == '行'));
    assert!(singles["xing"].iter().any(|(ch, _)| *ch == '行'));
}

#[test]
fn every_syllable_and_token_well_formed() {
    let d = load_disk();
    for e in &d.syll.entries {
        assert!(e.input.len() <= MAX_SYLLABLE_LEN);
        assert!(e.input.bytes().all(|b| b.is_ascii_lowercase()));
        assert_eq!(d.syll.lookup(&e.input), Some(e.canonical.as_ref()));
    }
    // 词/单字拼音全部为规范音节；词音节数 = 词字数
    for r in &d.words.rows {
        let toks: Vec<&str> = r.pinyin.split(' ').collect();
        assert_eq!(toks.len(), r.word.chars().count());
        for t in toks {
            assert!(d.syll.is_canonical(t), "非规范音节 {t}");
        }
    }
    // 词表只有一个汉字集合（无 ASCII/标点混入）
    for r in &d.words.rows {
        assert!(r.word.chars().all(|ch| !ch.is_ascii()), "词 {:?}", r.word);
    }
}

/// 缺失字回退策略与五笔字表覆盖：有拼音的字才进拼音通道；其余字五笔照常。
#[test]
fn missing_char_fallback_and_wubi_coverage() {
    let d = load_disk();
    let wubi = Wubi86Tables::embedded();
    let mut covered = 0usize;
    for e in &wubi.chars {
        if d.chars.primary(e.ch).is_some() {
            covered += 1;
        }
    }
    assert_eq!(covered, 16_486);
    assert_eq!(wubi.chars.len() - covered, 70_391 - 16_486);
    // GB2312 全部汉字在五笔字表中且都有拼音（dict-builder check-pinyin 做 6,763 全量；此处抽检含补全的 14 字）
    for ch in "的一是在不了有和人这中大为上个国我以要他时来用们生到作地于出就分对成会可主发年动同工也能下过子说产种面而方后多定行学法所民得经十三之进着等部度家电力里如水化高自二理起小物现实加量都两体制机当使点从业本去把性好应开它合还因由其些然前外天政四日那社义事平形相全表间样与关各重新线内数正心反你明看原又么利比或但质气第向道命此变条只没结解问意建月公无系军很情者最立代想已通并提直题党程展五果料象员革位入常文总次品式活设及管特件长求老头基资边流路级少图山统接知较将组见计别她手角期根论运农指几九区强放决西被干做必战先回则任取据处队南给色光门即保治北造百规热领七海口东导器压志世金增争济阶油思术极交受联什认六共权收证改清己美再采转更单风切打白教速花带安场身车例真务具万每目至达走积示议声报斗完类八离华名确才科张信马节话米整空元况今集温传土许步群广石记需段研界拉林律叫且究观越织装影算低持音众书布复容儿须际商非验连断深难近矿千周委素技备半办青省列习响约支般史感劳便团往酸历市克何除消构府称太准精值号率族维划选标写存候毛亲快效斯院查江型眼王按格养易置派层片始却专状育厂京识适属圆包火住调满县局照参红细引听该铁价严龙飞匚冫冖阝凵廾擗辶屮肀钅疒衤虍".chars() {
        assert!(d.chars.primary(ch).is_some(), "GB2312 字 {ch} 缺拼音");
    }
    // 五笔字表里的生僻/非 BMP 字无拼音 → 回退：拼音通道无该字，五笔码照常可打
    for ch in ['㠭', '𠉎', '㐂'] {
        assert!(d.chars.primary(ch).is_none(), "{ch} 不应有拼音");
        assert!(wubi.chars.iter().any(|e| e.ch == ch), "{ch} 应在五笔字表");
    }
    // 生僻但已收录的字（龘 da 11）可进拼音通道
    assert_eq!(d.chars.primary('龘').unwrap().pinyin.as_ref(), "da");
}
