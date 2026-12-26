//! T1.8 真实数据混输集成测试：用 `data/pinyin` 现场构建 `PppyDict`（经 `PinyinLookup` 适配给
//! `pp-core` 混输状态机），验证真实 pppy 查询、黄金用例、五笔优先/拼音追加与开关退化。

use std::path::PathBuf;
use std::sync::OnceLock;

use pp_core::{
    query_mixed, query_pinyin_channel, step_with_pinyin, vk, Config, InputEvent, KeyEvent, NoBoost,
    PinyinChars, PinyinLookup, PinyinWords, Source, State, SyllableTable, WubiIndex, PY_KIND_FULL,
    PY_KIND_INITIAL, PY_KIND_SINGLE,
};
use pp_dict::{
    PppyBuilder, PppyDict, ENTRY_FLAG_CHAR, ENTRY_FLAG_WORD, KIND_FULL, KIND_INITIAL, KIND_SINGLE,
};

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/pinyin")
}

/// 用仓库 `data/pinyin` 三表现场构建真实 `PppyDict`（与 `dict-builder build-pppy` 同逻辑）。
fn real_dict() -> &'static PppyDict {
    static DICT: OnceLock<PppyDict> = OnceLock::new();
    DICT.get_or_init(|| {
        let dir = data_dir();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let syll = SyllableTable::parse(&read(pp_core::SYLLABLES_FILE)).unwrap();
        syll.validate().unwrap();
        let chars = PinyinChars::parse(&read(pp_core::PINYIN_CHARS_FILE)).unwrap();
        chars.validate(&syll).unwrap();
        let words = PinyinWords::parse(&read(pp_core::PINYIN_WORDS_FILE)).unwrap();
        words.validate(&syll).unwrap();
        let mut b = PppyBuilder::new();
        for row in &words.rows {
            b.add(
                KIND_FULL,
                &row.full_key(),
                &row.word,
                row.weight,
                ENTRY_FLAG_WORD,
            )
            .unwrap();
            b.add(
                KIND_INITIAL,
                &row.initial_key(),
                &row.word,
                row.weight,
                ENTRY_FLAG_WORD,
            )
            .unwrap();
        }
        let mut buf = [0u8; 4];
        for row in &chars.rows {
            let text: &str = row.ch.encode_utf8(&mut buf);
            b.add(KIND_SINGLE, &row.pinyin, text, row.weight, ENTRY_FLAG_CHAR)
                .unwrap();
        }
        let built = b.build().unwrap();
        PppyDict::from_vec(built.bytes).unwrap()
    })
}

fn cfg() -> Config {
    Config::default()
}

fn key(c: char) -> InputEvent {
    InputEvent::Key(KeyEvent::char(c))
}

fn type_real(st: &State, s: &str, c: &Config) -> (State, pp_core::EngineOutput) {
    let dict = real_dict();
    let mut cur = st.clone();
    let mut last = None;
    for ch in s.chars() {
        let ev = if ch == ' ' {
            InputEvent::Key(KeyEvent::key(vk::SPACE))
        } else {
            key(ch)
        };
        let (n, o) = step_with_pinyin(&cur, &ev, c, dict);
        cur = n;
        last = Some(o);
    }
    (cur, last.expect("至少一键"))
}

fn channel_texts(buf: &str, c: &Config) -> Vec<(String, u32, Source)> {
    let r = query_pinyin_channel(buf, c, real_dict(), &NoBoost);
    r.candidates
        .iter()
        .map(|x| (x.text.to_string(), x.weight, x.source))
        .collect()
}

// ---------------------------------------------------------------------------
// 拼音通道（真实数据）
// ---------------------------------------------------------------------------

#[test]
fn real_pinyin_channel_golden() {
    let c = cfg();
    let r = query_pinyin_channel("nihao", &c, real_dict(), &NoBoost);
    assert_eq!(
        channel_texts("nihao", &c),
        vec![
            ("你好".to_string(), 20728, Source::PinyinFull),
            ("你好啊".to_string(), 307, Source::PinyinFull),
            ("你好吗".to_string(), 182, Source::PinyinFull),
        ]
    );
    assert_eq!(r.candidates[0].pinyin.as_deref(), Some("ni'hao"));
    assert_eq!(r.segmentation.as_ref().unwrap().complete, vec!["ni", "hao"]);

    // nh：完整简拼 你好/女孩/您好…（混输上下文 → PinyinMixed）
    assert_eq!(
        channel_texts("nh", &c)
            .into_iter()
            .take(3)
            .collect::<Vec<_>>(),
        vec![
            ("你好".to_string(), 20728, Source::PinyinMixed),
            ("女孩".to_string(), 11831, Source::PinyinMixed),
            ("您好".to_string(), 4623, Source::PinyinMixed),
        ]
    );
    let r = query_pinyin_channel("nh", &c, real_dict(), &NoBoost);
    assert_eq!(r.segmentation.as_ref().unwrap().complete, vec!["n"]);
    assert_eq!(
        r.segmentation.as_ref().unwrap().partial.as_deref(),
        Some("h")
    );

    // zgrm：无切分仍走完整简拼 → 中国人民
    assert_eq!(
        channel_texts("zgrm", &c),
        vec![("中国人民".to_string(), 1364, Source::PinyinMixed)]
    );
    assert!(query_pinyin_channel("zgrm", &c, real_dict(), &NoBoost)
        .segmentation
        .is_none());

    // wq：完整简拼 完全/武器…
    assert_eq!(
        channel_texts("wq", &c)
            .into_iter()
            .take(2)
            .collect::<Vec<_>>(),
        vec![
            ("完全".to_string(), 25334, Source::PinyinMixed),
            ("武器".to_string(), 6196, Source::PinyinMixed),
        ]
    );

    // xi'an（含 ' → 纯拼音 PinyinFull）：精确 西安/西岸 先于前缀追加 西安市
    assert_eq!(
        channel_texts("xi'an", &c),
        vec![
            ("西安".to_string(), 5095, Source::PinyinFull),
            ("西岸".to_string(), 216, Source::PinyinFull),
            ("西安市".to_string(), 544, Source::PinyinFull),
        ]
    );
    // xi'：末尾 ' 等待下一音节 → 全拼前缀 "xi'" 命中所有 xi 开头词（喜欢/系统/希望…，含西安）
    let xi_pending = channel_texts("xi'", &c);
    assert_eq!(
        xi_pending
            .iter()
            .take(3)
            .map(|(t, w, _)| (t.as_str(), *w))
            .collect::<Vec<_>>(),
        vec![("喜欢", 72704), ("系统", 56454), ("希望", 50276)]
    );
    assert!(xi_pending.iter().any(|(t, _, _)| t == "西安"));
    // xi'a：全拼前缀 "xi'a" → 西安/喜爱(xi'ai)/西安市/西岸
    assert_eq!(
        channel_texts("xi'a", &c),
        vec![
            ("西安".to_string(), 5095, Source::PinyinFull),
            ("喜爱".to_string(), 2735, Source::PinyinFull),
            ("西安市".to_string(), 544, Source::PinyinFull),
            ("西岸".to_string(), 216, Source::PinyinFull),
        ]
    );
    // niha / nih：前缀 ni'ha / ni'h
    assert_eq!(
        channel_texts("niha", &c)
            .into_iter()
            .take(3)
            .collect::<Vec<_>>(),
        vec![
            ("你好".to_string(), 20728, Source::PinyinMixed),
            ("你还".to_string(), 3685, Source::PinyinMixed),
            ("你好啊".to_string(), 307, Source::PinyinMixed),
        ]
    );
    assert!(channel_texts("niha", &c)
        .iter()
        .any(|(t, w, _)| t == "你还会" && *w == 214));
    assert_eq!(channel_texts("nih", &c)[0].0, "你好");
    assert!(channel_texts("nih", &c).iter().any(|(t, _, _)| t == "你还"));

    // lve / lue 规范等价 → 略
    let a = channel_texts("lve", &c);
    let b = channel_texts("lue", &c);
    assert_eq!(a, b);
    assert_eq!(a[0], ("略".to_string(), 2038, Source::PinyinMixed));
    assert_eq!(
        a.iter().map(|(t, _, _)| t.as_str()).collect::<Vec<_>>(),
        vec!["略", "掠"]
    );

    // n：单字精确 嗯/唔 在前，随后单字前缀追加 你/那/呢…
    let n = channel_texts("n", &c);
    assert_eq!(
        n.iter()
            .take(4)
            .map(|(t, w, _)| (t.as_str(), *w))
            .collect::<Vec<_>>(),
        vec![("嗯", 31982), ("唔", 1126), ("你", 973526), ("那", 269381)]
    );
    // an：同键 kind2 vs kind3（过滤低权重生僻单字后精确单字层 16 条 → 简拼 按钮/爱你… 从 index 16 起）
    let an = channel_texts("an", &c);
    assert_eq!(
        an.iter()
            .take(3)
            .map(|(t, w, _)| (t.as_str(), *w))
            .collect::<Vec<_>>(),
        vec![("按", 25812), ("俺", 16897), ("安", 11597)]
    );
    assert_eq!(an[16].0, "按钮");
    assert_eq!(an[16].1, 4056);
    assert_eq!(
        an.iter()
            .skip(16)
            .take(3)
            .map(|x| (x.0.as_str(), x.1))
            .collect::<Vec<_>>(),
        vec![("按钮", 4056), ("爱你", 3976), ("安宁", 647)]
    );

    // zh：完整简拼（最后/之后/最好…）30 条在前，随后部分音节前缀（中/这/着/找…）
    let zh = channel_texts("zh", &c);
    assert_eq!(
        zh.iter()
            .take(3)
            .map(|(t, w, _)| (t.as_str(), *w))
            .collect::<Vec<_>>(),
        vec![("最后", 38459), ("之后", 37747), ("最好", 22844)]
    );
    assert_eq!(zh[30].0, "中");
    assert_eq!(zh[30].1, 243213);
    assert_eq!(zh[31].0, "这");
    assert_eq!(zh[31].1, 178109);

    // zho：无简拼键 → 全拼前缀（中国…）与单字前缀（中/周…）按权重合并
    let zho = channel_texts("zho", &c);
    assert_eq!(
        zho.iter()
            .take(5)
            .map(|(t, w, _)| (t.as_str(), *w))
            .collect::<Vec<_>>(),
        vec![
            ("中", 243213),
            ("中国", 106588),
            ("中的", 28517),
            ("周", 16297),
            ("重点", 13586)
        ]
    );

    // zhong'guo：全拼精确 中国 → 前缀追加 中国…（中国人民等）
    let zg = channel_texts("zhong'guo", &c);
    assert_eq!(zg[0], ("中国".to_string(), 106588, Source::PinyinFull));
    assert!(zg.iter().any(|(t, _, _)| t == "中国人民"));

    // 开关
    let mut c2 = c.clone();
    c2.input.mixed_pinyin_full = false;
    assert!(query_pinyin_channel("nihao", &c2, real_dict(), &NoBoost)
        .candidates
        .is_empty());
    let mut c3 = c.clone();
    c3.input.mixed_pinyin_initial = false;
    assert!(query_pinyin_channel("nh", &c3, real_dict(), &NoBoost)
        .candidates
        .is_empty());
}

#[test]
fn adapter_impls_expose_same_hits() {
    let d = real_dict();
    let hit = PinyinLookup::exact(d, "ni'hao", PY_KIND_FULL, 10);
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].text, "你好");
    assert_eq!(hit[0].weight, 20728);
    let v = d.view();
    let hit_v = PinyinLookup::exact(&v, "ni'hao", PY_KIND_FULL, 10);
    assert_eq!(hit, hit_v);
    let p = PinyinLookup::prefix(d, "ni'h", PY_KIND_FULL, 5);
    assert_eq!(p[0].text, "你好");
    let pv = PinyinLookup::prefix(&v, "ni'h", PY_KIND_FULL, 5);
    assert_eq!(p, pv);
    let s = PinyinLookup::exact(d, "lue", PY_KIND_SINGLE, 3);
    assert_eq!(s[0].text, "略");
    let i = PinyinLookup::exact(d, "zgrm", PY_KIND_INITIAL, 3);
    assert_eq!(i[0].text, "中国人民");
}

// ---------------------------------------------------------------------------
// 混输查询（五笔 + 拼音）
// ---------------------------------------------------------------------------

#[test]
fn real_mixed_query_merge() {
    let c = cfg();
    let d = real_dict();
    let idx = WubiIndex::embedded();
    // wq：五笔 100 条（首位 你）在前；追加拼音 完全/武器…（重复「你」被去重）
    let q = query_mixed("wq", &c, idx, &NoBoost, d);
    let wq = q.wubi.as_ref().unwrap();
    assert_eq!(q.candidates[0].text.as_ref(), "你");
    assert_eq!(q.candidates[0].source, Source::WubiJian2);
    let wlen = wq.candidates.len();
    assert_eq!(q.candidates[wlen].text.as_ref(), "完全");
    assert_eq!(q.candidates[wlen].source, Source::PinyinMixed);
    assert_eq!(q.candidates[wlen].weight, 25334);
    // 完全/武器 均存在且「你」只出现一次（五笔那条）
    assert!(q.candidates.iter().any(|x| x.text.as_ref() == "武器"));
    assert_eq!(
        q.candidates
            .iter()
            .filter(|x| x.text.as_ref() == "你")
            .count(),
        1
    );
    assert_eq!(q.candidates.len(), wlen + q.pinyin_added);
    assert_eq!(q.pinyin_added, 30); // 初始键 wq 共 30 条，其中「你」与五笔重复被去重？见下
    let _ = q.pinyin_added;

    // nh / zgrm：五笔通道在前，拼音追加在后
    let q = query_mixed("nh", &c, idx, &NoBoost, d);
    assert_eq!(q.candidates[0].text.as_ref(), "收");
    let wlen = q.wubi.as_ref().unwrap().candidates.len();
    assert_eq!(q.candidates[wlen].text.as_ref(), "你好");
    assert_eq!(q.candidates[wlen].source, Source::PinyinMixed);

    let q = query_mixed("zgrm", &c, idx, &NoBoost, d);
    assert_eq!(q.candidates[0].text.as_ref(), "寶");
    let wlen = q.wubi.as_ref().unwrap().candidates.len();
    assert!(q.candidates[wlen..]
        .iter()
        .any(|x| x.text.as_ref() == "中国人民"));

    // nihao：len>4 只拼音
    let q = query_mixed("nihao", &c, idx, &NoBoost, d);
    assert!(q.wubi.is_none());
    assert_eq!(
        q.candidates
            .iter()
            .map(|x| x.text.as_ref())
            .collect::<Vec<_>>(),
        vec!["你好", "你好啊", "你好吗"]
    );
    assert_eq!(q.pinyin_added, 3);
}

// ---------------------------------------------------------------------------
// 状态机真实数据黄金（commit）
// ---------------------------------------------------------------------------

#[test]
fn real_state_machine_golden() {
    let c = cfg();
    // nihao → 你好
    let (st, out) = type_real(&State::new(&c).with_chinese(true), "nihao", &c);
    assert_eq!(st.buffer, "nihao");
    assert_eq!(out.candidates.total, 3);
    assert_eq!(out.candidates.items[0].text.as_ref(), "你好");
    assert_eq!(out.candidates.items[0].source, Source::PinyinFull);
    let (st, o) = type_real(&st, " ", &c);
    assert_eq!(o.commit.as_ref().unwrap().text.as_ref(), "你好");
    assert_eq!(o.commit.as_ref().unwrap().raw.as_ref(), "nihao");
    assert!(st.buffer.is_empty());

    // @xi'an → 西安（' 混输入缓冲作分隔）
    let (st, out) = type_real(&State::new(&c).with_chinese(true), "xi'an", &c);
    assert_eq!(st.buffer, "xi'an");
    assert_eq!(out.candidates.items[0].text.as_ref(), "西安");
    assert_eq!(out.candidates.items[0].source, Source::PinyinFull);
    let (_st, o) = type_real(&st, " ", &c);
    assert_eq!(o.commit.as_ref().unwrap().text.as_ref(), "西安");

    // wq → 五笔首位 你；拼音追加（生僻 WubiPrefix 过滤后候选总数不再用纯五笔 len 比较）
    let (st, out) = type_real(&State::new(&c).with_chinese(true), "wq", &c);
    assert_eq!(out.candidates.items[0].text.as_ref(), "你");
    assert_eq!(out.candidates.items[0].source, Source::WubiJian2);
    assert!(out.candidates.total > 1);
    let (_st, o) = type_real(&st, " ", &c);
    assert_eq!(o.commit.as_ref().unwrap().text.as_ref(), "你");

    // nh / zgrm：五笔优先（首位 收/寶）；拼音通道首位见 real_pinyin_channel_golden
    let (_st, out) = type_real(&State::new(&c).with_chinese(true), "nh", &c);
    assert_eq!(out.candidates.items[0].text.as_ref(), "收");
    let (_st, out) = type_real(&State::new(&c).with_chinese(true), "zgrm", &c);
    assert_eq!(out.candidates.items[0].text.as_ref(), "寶");
    // 4 码词组表启用后候选可能跨页：用完整合并列表验证拼音通道追加「中国人民」。
    let zm = query_mixed("zgrm", &c, WubiIndex::embedded(), &NoBoost, real_dict());
    assert!(zm
        .candidates
        .iter()
        .any(|x| x.text.as_ref() == "中国人民" && x.source == Source::PinyinMixed));

    // wqin：四码唯一自动上屏 您（混输下仍生效）
    let (st, out) = type_real(&State::new(&c).with_chinese(true), "wqin", &c);
    assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "您");
    assert_eq!(out.commit.as_ref().unwrap().raw.as_ref(), "wqin");
    assert!(st.buffer.is_empty());

    // lve / lue：拼音追加部分完全一致（过滤低权重生僻字后 略/掠，首位 略）；五笔通道各自过滤后仍可访问
    let idx = WubiIndex::embedded();
    let q1 = query_mixed("lve", &c, idx, &NoBoost, real_dict());
    let q2 = query_mixed("lue", &c, idx, &NoBoost, real_dict());
    let p1: Vec<&str> = q1
        .candidates
        .iter()
        .filter(|x| x.source == Source::PinyinMixed)
        .map(|x| x.text.as_ref())
        .collect();
    let p2: Vec<&str> = q2
        .candidates
        .iter()
        .filter(|x| x.source == Source::PinyinMixed)
        .map(|x| x.text.as_ref())
        .collect();
    assert_eq!(p1, p2);
    assert_eq!(p1, vec!["略", "掠"]);

    // 失焦提交拼音首选 你好
    let (st, _out) = type_real(&State::new(&c).with_chinese(true), "nihao", &c);
    let dict = real_dict();
    let (st, o) = step_with_pinyin(&st, &InputEvent::FocusLost, &c, dict);
    assert_eq!(o.commit.as_ref().unwrap().text.as_ref(), "你好");
    assert!(st.buffer.is_empty());
}

#[test]
fn real_mixed_off_degrades_to_pure_wubi() {
    let mut c = cfg();
    c.input.mixed_pinyin = false;
    let dict = real_dict();
    // 混输关闭：缓冲上限 4，nihao 的 'o' 被忽略+蜂鸣
    let mut st = State::new(&c).with_chinese(true);
    let mut last = None;
    for ch in "nihao".chars() {
        let (n, o) = step_with_pinyin(&st, &key(ch), &c, dict);
        st = n;
        last = Some(o);
    }
    assert_eq!(st.buffer, "niha");
    assert!(last.unwrap().beep);

    // 关闭混输后 wqin 仍四码唯一自动上屏 您
    let (st, o) = {
        let mut cur = State::new(&c).with_chinese(true);
        let mut last = None;
        for ch in "wqin".chars() {
            let (n, o) = step_with_pinyin(&cur, &key(ch), &c, dict);
            cur = n;
            last = Some(o);
        }
        (cur, last.unwrap())
    };
    assert_eq!(o.commit.as_ref().unwrap().text.as_ref(), "您");
    assert!(st.buffer.is_empty());
}
