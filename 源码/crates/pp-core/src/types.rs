//! 引擎公共类型（T1.1）：纯数据、无 Win32 依赖，供 `pp-core` 引擎 / `pp-tsf` / `pp-ui` 共用。
//!
//! 设计约定（与开发文档 §5.1 对应，差异已回写文档）：
//! - `KeyEvent` 的修饰键收拢为 [`Modifiers`]（`mods` 字段），并提供 `ctrl()/alt()/win()/shift()` 便捷访问器；
//! - 所有字符串用 `Box<str>`（不可变、省一次容量字段），组合串快照允许 `String` 方便拼接；
//! - 类型本身不做校验、不持 OS 句柄，派生 `Debug/Clone/PartialEq/Eq` 以便回放快照直接比较。

use std::fmt;

/// 常用虚拟键码（Win32 `VK_*` 数值；`pp-core` 不依赖 windows crate，只约定数值）。
pub mod vk {
    pub const BACK: u32 = 0x08;
    pub const TAB: u32 = 0x09;
    pub const RETURN: u32 = 0x0D;
    pub const SHIFT: u32 = 0x10;
    pub const CONTROL: u32 = 0x11;
    pub const MENU: u32 = 0x12;
    pub const ESCAPE: u32 = 0x1B;
    pub const SPACE: u32 = 0x20;
    pub const PRIOR: u32 = 0x21; // PageUp
    pub const NEXT: u32 = 0x22; // PageDown
    pub const END: u32 = 0x23;
    pub const HOME: u32 = 0x24;
    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const LWIN: u32 = 0x5B;
    pub const RWIN: u32 = 0x5C;
    /// 数字键 `0`（`1..9` = `DIGIT0 + n`）。
    pub const DIGIT0: u32 = 0x30;
    /// 字母键 `A`（小写 `a..z` = `KEY_A + n`）。
    pub const KEY_A: u32 = 0x41;
    // US 布局 OEM 符号键
    pub const OEM_1: u32 = 0xBA; // ;:
    pub const OEM_PLUS: u32 = 0xBB; // =+
    pub const OEM_COMMA: u32 = 0xBC; // ,<
    pub const OEM_MINUS: u32 = 0xBD; // -_
    pub const OEM_PERIOD: u32 = 0xBE; // .>
    pub const OEM_2: u32 = 0xBF; // /?
    pub const OEM_3: u32 = 0xC0; // `~
    pub const OEM_4: u32 = 0xDB; // [{
    pub const OEM_5: u32 = 0xDC; // \|
    pub const OEM_6: u32 = 0xDD; // ]}
    pub const OEM_7: u32 = 0xDE; // '"
}

/// 修饰键状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub win: bool,
    pub shift: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        win: false,
        shift: false,
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        ..Self::NONE
    };
    pub const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };

    /// 是否按住了任意修饰键。
    pub fn any(self) -> bool {
        self.ctrl || self.alt || self.win || self.shift
    }
}

/// 一次按键事件（由 TSF 层从 `WM_KEYDOWN`/`TestKeyDown` 翻译而来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    /// 按键产生的可打印字符（字母统一为小写；非字符键为 `None`）。
    pub ch: Option<char>,
    /// 虚拟键码（见 [`vk`]；无对应时为 0）。
    pub vk: u32,
    /// 修饰键状态。
    pub mods: Modifiers,
    /// 按住不放产生的重复事件。
    pub repeat: bool,
}

impl KeyEvent {
    pub fn new(ch: Option<char>, vk: u32, mods: Modifiers, repeat: bool) -> Self {
        Self {
            ch,
            vk,
            mods,
            repeat,
        }
    }

    /// 无修饰键、非重复的字符键。
    pub fn char(ch: char) -> Self {
        Self {
            ch: Some(ch),
            vk: 0,
            mods: Modifiers::NONE,
            repeat: false,
        }
    }

    /// 无修饰键、非重复的非字符键（控制键/功能键）。
    pub fn key(vk: u32) -> Self {
        Self {
            ch: None,
            vk,
            mods: Modifiers::NONE,
            repeat: false,
        }
    }

    pub fn with_mods(mut self, mods: Modifiers) -> Self {
        self.mods = mods;
        self
    }

    pub fn with_repeat(mut self, repeat: bool) -> Self {
        self.repeat = repeat;
        self
    }

    pub fn ctrl(&self) -> bool {
        self.mods.ctrl
    }
    pub fn alt(&self) -> bool {
        self.mods.alt
    }
    pub fn win(&self) -> bool {
        self.mods.win
    }
    pub fn shift(&self) -> bool {
        self.mods.shift
    }
}

/// 候选来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// 五笔一级简码（1 码）
    WubiJian1,
    /// 五笔二级简码（2 码）
    WubiJian2,
    /// 五笔三级简码（3 码）
    WubiJian3,
    /// 五笔全码（4 码）
    WubiFull,
    /// 五笔词组（4 码，内嵌基础词组表）
    WubiPhrase,
    /// 五笔前缀展开候选（码长 1–3 时的扩展）
    WubiPrefix,
    /// 拼音全拼键候选
    PinyinFull,
    /// 拼音简拼键候选
    PinyinInitial,
    /// 混输（五笔缓冲 ≤4 时追加的拼音通道候选）
    PinyinMixed,
    /// 用户词库条目
    User,
}

impl Source {
    pub const ALL: [Source; 10] = [
        Source::WubiJian1,
        Source::WubiJian2,
        Source::WubiJian3,
        Source::WubiFull,
        Source::WubiPhrase,
        Source::WubiPrefix,
        Source::PinyinFull,
        Source::PinyinInitial,
        Source::PinyinMixed,
        Source::User,
    ];

    /// 稳定短名（快照/调试/日志用，不随本地化变化）。
    pub fn label(self) -> &'static str {
        match self {
            Source::WubiJian1 => "wubi-j1",
            Source::WubiJian2 => "wubi-j2",
            Source::WubiJian3 => "wubi-j3",
            Source::WubiFull => "wubi-full",
            Source::WubiPhrase => "wubi-phrase",
            Source::WubiPrefix => "wubi-prefix",
            Source::PinyinFull => "pinyin-full",
            Source::PinyinInitial => "pinyin-initial",
            Source::PinyinMixed => "pinyin-mixed",
            Source::User => "user",
        }
    }

    pub fn is_wubi(self) -> bool {
        matches!(
            self,
            Source::WubiJian1
                | Source::WubiJian2
                | Source::WubiJian3
                | Source::WubiFull
                | Source::WubiPhrase
                | Source::WubiPrefix
        )
    }

    pub fn is_pinyin(self) -> bool {
        matches!(
            self,
            Source::PinyinFull | Source::PinyinInitial | Source::PinyinMixed
        )
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 一条候选。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// 候选词文本。
    pub text: Box<str>,
    /// 五笔编码提示（可选）。
    pub wubi_code: Option<Box<str>>,
    /// 拼音（可选，调试/学习用）。
    pub pinyin: Option<Box<str>>,
    /// 排序权重（系统权重 + 用户加成等，具体口径由引擎决定）。
    pub weight: u32,
    /// 来源。
    pub source: Source,
}

impl Candidate {
    pub fn new(text: impl Into<Box<str>>, source: Source) -> Self {
        Self {
            text: text.into(),
            wubi_code: None,
            pinyin: None,
            weight: 0,
            source,
        }
    }

    pub fn with_wubi_code(mut self, code: impl Into<Box<str>>) -> Self {
        self.wubi_code = Some(code.into());
        self
    }

    pub fn with_pinyin(mut self, pinyin: impl Into<Box<str>>) -> Self {
        self.pinyin = Some(pinyin.into());
        self
    }

    pub fn with_weight(mut self, weight: u32) -> Self {
        self.weight = weight;
        self
    }
}

/// 一页候选（`page` 从 0 开始；`total` 为全部候选数而非本页条数）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CandidatePage {
    pub items: Vec<Candidate>,
    pub page: usize,
    pub page_size: usize,
    pub total: usize,
    pub has_prev: bool,
    pub has_next: bool,
}

impl CandidatePage {
    /// 指定每页条数的空页。
    pub fn empty(page_size: usize) -> Self {
        Self {
            items: Vec::new(),
            page: 0,
            page_size,
            total: 0,
            has_prev: false,
            has_next: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
}

/// 一次上屏（提交给宿主插入的文本）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Commit {
    /// 要上屏的文本（词/单字/标点/原码等，可能是多个字符）。
    pub text: Box<str>,
    /// 触发上屏的原始输入串（标点或直接上屏时为空串），供学习/造词使用。
    pub raw: Box<str>,
    /// 上屏后光标需向左回退的字符数（标点自动配对如 `（）` 时为 1，让后续输入落在括号内；0 = 末尾）。
    /// 由宿主/TSF 层在上屏后移动选区，长度按 Unicode 标量值（char）计。
    pub caret_back: u8,
}

impl Commit {
    pub fn new(text: impl Into<Box<str>>, raw: impl Into<Box<str>>) -> Self {
        Self {
            text: text.into(),
            raw: raw.into(),
            caret_back: 0,
        }
    }

    /// 设置上屏后光标回退字符数（自动配对用）。
    pub fn with_caret_back(mut self, caret_back: u8) -> Self {
        self.caret_back = caret_back;
        self
    }
}

/// 当前组合串快照（显示在候选窗输入串行）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Composition {
    /// 组合区文本（原始输入串，含 `'` 分隔符）。
    pub text: String,
    /// 光标位置（字符数，`0..=text.chars().count()`；通常等于末尾）。
    pub caret: usize,
}

impl Composition {
    /// 以光标在末尾构造组合串。
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let caret = text.chars().count();
        Self { text, caret }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

/// 当前模式位（状态栏/渲染用；由引擎按配置与运行态填充）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModeFlags {
    /// 中文态（false = 英文直通/临时英文）。
    pub chinese: bool,
    /// 混输开启（配置快照，便于 UI 展示）。
    pub mixed_pinyin: bool,
    /// 中文标点。
    pub chinese_punct: bool,
    /// 全角。
    pub full_width: bool,
    /// 简转繁（P1 预留；未启用恒为 false）。
    pub traditional: bool,
    /// 临时拼音态（`~` 触发）。
    pub temp_pinyin: bool,
}

/// 引擎一次 `step()` 的输出。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EngineOutput {
    /// 本次要上屏的文本（可能没有）。
    pub commit: Option<Commit>,
    /// 当前组合串（`None` = 无组合/结束组合）。
    pub composition: Option<Composition>,
    /// 当前页候选（无候选时为空页）。
    pub candidates: CandidatePage,
    /// 模式位快照。
    pub mode: ModeFlags,
    /// 本按键是否被引擎消费（true = 宿主不应再处理该键）。
    pub consumed: bool,
    /// 是否蜂鸣（误码/空码/缓冲已满等；由 TSF 层调 `MessageBeep`，是否响由 `input.beep_on_invalid` 决定）。
    pub beep: bool,
}

impl EngineOutput {
    /// 未消费、无输出的空闲输出（只带当前模式位）。
    pub fn idle(mode: ModeFlags) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_and_key_event() {
        let none = Modifiers::NONE;
        assert!(!none.any());
        assert!(Modifiers::CTRL.any() && Modifiers::SHIFT.any());

        let ev = KeyEvent::char('a');
        assert_eq!(ev.ch, Some('a'));
        assert_eq!(ev.vk, 0);
        assert!(!ev.ctrl() && !ev.alt() && !ev.win() && !ev.shift());
        assert!(!ev.repeat);

        let ev2 = KeyEvent::key(vk::SPACE)
            .with_mods(Modifiers::CTRL)
            .with_repeat(true);
        assert_eq!(ev2.ch, None);
        assert_eq!(ev2.vk, vk::SPACE);
        assert!(ev2.ctrl());
        assert!(!ev2.shift());
        assert!(ev2.repeat);
        assert_ne!(ev, ev2);
    }

    #[test]
    fn vk_constants_match_win32() {
        assert_eq!(vk::KEY_A + 25, 0x5A);
        assert_eq!(vk::DIGIT0 + 9, 0x39);
        assert_eq!(vk::OEM_PLUS, 0xBB);
        assert_eq!(vk::SPACE, 0x20);
    }

    #[test]
    fn source_labels_are_unique_and_classified() {
        let mut labels: Vec<&str> = Source::ALL.iter().map(|s| s.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), Source::ALL.len());

        assert!(Source::WubiJian1.is_wubi() && Source::WubiPrefix.is_wubi());
        assert!(!Source::WubiFull.is_pinyin());
        assert!(
            Source::PinyinFull.is_pinyin()
                && Source::PinyinInitial.is_pinyin()
                && Source::PinyinMixed.is_pinyin()
        );
        assert!(!Source::User.is_wubi() && !Source::User.is_pinyin());
        assert_eq!(Source::WubiJian3.to_string(), "wubi-j3");
    }

    #[test]
    fn candidate_builder_and_page() {
        let c = Candidate::new("你好", Source::WubiFull)
            .with_wubi_code("wqvb")
            .with_pinyin("ni'hao")
            .with_weight(100);
        assert_eq!(&*c.text, "你好");
        assert_eq!(c.wubi_code.as_deref(), Some("wqvb"));
        assert_eq!(c.pinyin.as_deref(), Some("ni'hao"));
        assert_eq!(c.weight, 100);

        let page = CandidatePage::empty(8);
        assert!(page.is_empty());
        assert_eq!(page.page_size, 8);
        assert_eq!(page.total, 0);
        assert!(!page.has_prev && !page.has_next);

        let page = CandidatePage {
            items: vec![c],
            page: 0,
            page_size: 8,
            total: 1,
            has_prev: false,
            has_next: false,
        };
        assert_eq!(page.len(), 1);
        assert!(!page.is_empty());
    }

    #[test]
    fn commit_composition_and_output() {
        let commit = Commit::new("你好", "nihao");
        assert_eq!(&*commit.text, "你好");
        assert_eq!(&*commit.raw, "nihao");

        // 光标按字符计数（CJK 每个字 1 个字符）
        let comp = Composition::new("ni'hao");
        assert_eq!(comp.caret, 6);
        assert!(!comp.is_empty());
        let comp_zh = Composition::new("你好a");
        assert_eq!(comp_zh.caret, 3);
        assert!(Composition::default().is_empty());

        let mode = ModeFlags {
            chinese: true,
            mixed_pinyin: true,
            ..ModeFlags::default()
        };
        let out = EngineOutput::idle(mode);
        assert!(!out.consumed);
        assert!(!out.beep);
        assert!(out.commit.is_none());
        assert!(out.composition.is_none());
        assert!(out.candidates.is_empty());
        assert_eq!(out.mode, mode);

        // caret_back 默认 0；自动配对可设为 1
        let c = Commit::new("（）", "");
        assert_eq!(c.caret_back, 0);
        assert_eq!(c.with_caret_back(1).caret_back, 1);
    }
}
