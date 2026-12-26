//! 候选窗显示模型（与 Win32 无关，可独立单测）。
//!
//! `CandidateBar` 是一次重绘所需的全部可见内容：输入串（含光标位置）、当前页候选项
//! （序号/文本/编码提示/来源配色标记）和翻页状态。`pp-tsf` 在 T2.6 把引擎输出
//! （`composition` + `CandidatePage`）转换成本模型交给候选窗。

use pp_core::{Candidate, CandidatePage, Source};

/// 当前页的单个候选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateItem {
    /// 显示序号（1 起，每页重新从 1 开始）。
    pub number: u32,
    /// 候选词文本。
    pub text: String,
    /// 编码提示（已含格式：五笔剩余码如 `n`，拼音来源带括号如 `(wqvb)`）。
    pub hint: Option<String>,
    /// 是否拼音来源（`PinyinFull`/`PinyinInitial`/`PinyinMixed`）：非首候选按 `pinyin` 色绘制。
    pub pinyin: bool,
    /// 是否当前页首候选（整项按 `first` 色绘制）。
    pub first: bool,
}

/// 候选条视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CandidateBar {
    /// 组合串/输入串（显示在输入串行）。
    pub input: String,
    /// 光标位置（字符索引，`0..=input.chars().count()`）。
    pub caret: usize,
    /// 当前页候选项（已按显示顺序）。
    pub items: Vec<CandidateItem>,
    /// 是否有上一页（`◀` 颜色）。
    pub has_prev: bool,
    /// 是否有下一页（`▶` 颜色）。
    pub has_next: bool,
}

/// 拼音来源判定（混输/纯拼音/简拼候选）。
pub fn is_pinyin_source(source: Source) -> bool {
    matches!(
        source,
        Source::PinyinFull | Source::PinyinInitial | Source::PinyinMixed
    )
}

/// 计算单个候选的编码提示（`show_hint=false` 时一律无提示）：
/// - 一/二/三级简码：精确匹配简码，不显示提示（T1.3 对照：`wq` 的 `1.你` 无提示）；
/// - 五笔全码/前缀/用户词：显示相对当前输入串的**剩余编码后缀**（`wqi` 的 `您n`），
///   已精确匹配完成为空则无提示；不以前缀匹配的命中（Z 通配）显示 `(全码)`；
/// - 拼音来源：若带五笔码则显示 `(全码)`（`nihao` 的 `你好 (wqvb)`），无则无提示。
pub fn hint_for(candidate: &Candidate, input: &str, show_hint: bool) -> Option<String> {
    if !show_hint {
        return None;
    }
    match candidate.source {
        Source::WubiJian1 | Source::WubiJian2 | Source::WubiJian3 => None,
        Source::WubiFull | Source::WubiPhrase | Source::WubiPrefix | Source::User => {
            let code = candidate.wubi_code.as_deref()?;
            if code.is_empty() {
                return None;
            }
            match code.strip_prefix(input) {
                Some("") => None,
                Some(rest) => Some(rest.to_string()),
                None => Some(format!("({code})")),
            }
        }
        Source::PinyinFull | Source::PinyinInitial | Source::PinyinMixed => candidate
            .wubi_code
            .as_deref()
            .filter(|code| !code.is_empty())
            .map(|code| format!("({code})")),
    }
}

impl CandidateBar {
    /// 以光标在末尾构造模型。
    pub fn new(
        input: impl Into<String>,
        items: Vec<CandidateItem>,
        has_prev: bool,
        has_next: bool,
    ) -> Self {
        let input = input.into();
        let caret = input.chars().count();
        Self {
            input,
            caret,
            items,
            has_prev,
            has_next,
        }
    }

    /// 由引擎当前页构造：`input` 为组合串，`caret` 为字符索引（`None` = 末尾），
    /// `show_hint` 对应配置 `candidate.show_hint`。
    pub fn from_page(
        input: &str,
        caret: Option<usize>,
        page: &CandidatePage,
        show_hint: bool,
    ) -> Self {
        let len = input.chars().count();
        let caret = caret.unwrap_or(len).min(len);
        let items = page
            .items
            .iter()
            .enumerate()
            .map(|(i, c)| CandidateItem {
                number: i as u32 + 1,
                text: c.text.to_string(),
                hint: hint_for(c, input, show_hint),
                pinyin: is_pinyin_source(c.source),
                first: i == 0,
            })
            .collect();
        Self {
            input: input.to_string(),
            caret,
            items,
            has_prev: page.has_prev,
            has_next: page.has_next,
        }
    }

    /// 光标字符索引（钳制到输入串字符数范围内）。
    pub fn caret_char(&self) -> usize {
        self.caret.min(self.input.chars().count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(number: u32, text: &str, hint: Option<&str>, pinyin: bool) -> CandidateItem {
        CandidateItem {
            number,
            text: text.to_string(),
            hint: hint.map(str::to_string),
            pinyin,
            first: number == 1,
        }
    }

    #[test]
    fn pinyin_source_classification() {
        assert!(!is_pinyin_source(Source::WubiJian1));
        assert!(!is_pinyin_source(Source::WubiFull));
        assert!(!is_pinyin_source(Source::WubiPrefix));
        assert!(!is_pinyin_source(Source::User));
        assert!(is_pinyin_source(Source::PinyinFull));
        assert!(is_pinyin_source(Source::PinyinInitial));
        assert!(is_pinyin_source(Source::PinyinMixed));
    }

    #[test]
    fn hint_rules_follow_t13_observation() {
        // 二级简码 wq（你）：不显示提示（即使全码是 wqiy）。
        let jian2 = Candidate::new("你", Source::WubiJian2).with_wubi_code("wqiy");
        assert_eq!(hint_for(&jian2, "wq", true), None);
        // 全码/前缀：显示剩余后缀（您 wqin，输入 wqi → n）。
        let full = Candidate::new("您", Source::WubiFull).with_wubi_code("wqin");
        assert_eq!(hint_for(&full, "wqi", true).as_deref(), Some("n"));
        let prefix = Candidate::new("你或", Source::WubiPrefix).with_wubi_code("wqak");
        assert_eq!(hint_for(&prefix, "wq", true).as_deref(), Some("ak"));
        // 精确匹配全码：无提示。
        let exact = Candidate::new("您", Source::WubiFull).with_wubi_code("wqin");
        assert_eq!(hint_for(&exact, "wqin", true), None);
        // Z 通配等不按前缀匹配：显示 (全码)。
        let zwild = Candidate::new("在", Source::WubiFull).with_wubi_code("dhfd");
        assert_eq!(hint_for(&zwild, "z", true).as_deref(), Some("(dhfd)"));
        // 用户词按五笔码同规则给后缀。
        let user = Candidate::new("鹏派", Source::User).with_wubi_code("eerd");
        assert_eq!(hint_for(&user, "ee", true).as_deref(), Some("rd"));
        assert_eq!(hint_for(&user, "eerd", true), None);
        // 拼音来源：有全码显示 (wqvb)，无则不显示。
        let py = Candidate::new("你好", Source::PinyinMixed).with_wubi_code("wqvb");
        assert_eq!(hint_for(&py, "nihao", true).as_deref(), Some("(wqvb)"));
        let py_no_code = Candidate::new("泥蒿", Source::PinyinMixed);
        assert_eq!(hint_for(&py_no_code, "nihao", true), None);
        // 关闭提示时一律 None。
        assert_eq!(hint_for(&full, "wqi", false), None);
        assert_eq!(hint_for(&py, "nihao", false), None);
        // 无 wubi_code 的五笔候选也不崩。
        let no_code = Candidate::new("工", Source::WubiPrefix);
        assert_eq!(hint_for(&no_code, "a", true), None);
    }

    #[test]
    fn from_page_builds_numbering_pinyin_and_prev_next() {
        let page = CandidatePage {
            items: vec![
                Candidate::new("你", Source::WubiJian2).with_wubi_code("wqiy"),
                Candidate::new("仰泳", Source::WubiPrefix).with_wubi_code("wqiy"),
                Candidate::new("你好", Source::PinyinMixed),
            ],
            page: 1,
            page_size: 3,
            total: 6,
            has_prev: true,
            has_next: true,
        };
        let bar = CandidateBar::from_page("wqiy", None, &page, true);
        assert_eq!(bar.input, "wqiy");
        assert_eq!(bar.caret, 4);
        assert!(bar.has_prev && bar.has_next);
        assert_eq!(
            bar.items,
            vec![
                item(1, "你", None, false),
                item(2, "仰泳", None, false),
                item(3, "你好", None, true),
            ]
        );
        // 关闭提示后仍保留拼音标记与首候选标记。
        let bare = CandidateBar::from_page("wqi", Some(2), &page, false);
        assert_eq!(bare.caret, 2);
        assert!(bare.items[0].first);
        assert!(!bare.items[1].first);
        assert!(bare.items[2].pinyin);
        assert!(bare.items.iter().all(|it| it.hint.is_none()));
    }

    #[test]
    fn caret_is_clamped_to_char_count() {
        let empty = CandidatePage::empty(8);
        let bar = CandidateBar::from_page("ni'hao", Some(99), &empty, true);
        assert_eq!(bar.caret, 6);
        let bar = CandidateBar::new("你好", Vec::new(), false, false);
        assert_eq!(bar.caret, 2);
        assert_eq!(bar.caret_char(), 2);
        let mut b = bar.clone();
        b.caret = 99;
        assert_eq!(b.caret_char(), 2);
    }

    #[test]
    fn empty_page_yields_no_items() {
        let page = CandidatePage::empty(8);
        let bar = CandidateBar::from_page("a", None, &page, true);
        assert!(bar.items.is_empty());
        assert!(!bar.has_prev && !bar.has_next);
        assert_eq!(bar.input, "a");
    }
}
