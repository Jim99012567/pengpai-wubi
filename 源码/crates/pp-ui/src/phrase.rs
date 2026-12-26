//! 造词面板版面（T3.6，纯逻辑，与绘制后端无关）。
//!
//! 面板为无激活分层窗口（`WS_EX_NOACTIVATE`），显示两字段（词条/编码）、本地编码候选行与
//! 操作/错误提示；键盘输入由 TSF 按键管线拦截后写入面板模型（不抢宿主焦点）。

use crate::layout::{FillRect, Frame, HitArea, HitKind, Measurer, TextDraw};
use crate::theme::Theme;

/// 造词面板逻辑宽度（96 DPI，dp）。
pub const PHRASE_WIDTH_DP: f32 = 480.0;
/// 造词面板逻辑高度（96 DPI，dp）。
pub const PHRASE_HEIGHT_DP: f32 = 148.0;

/// 当前活动字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhraseField {
    Word,
    Code,
}

impl PhraseField {
    pub fn label(self) -> &'static str {
        match self {
            PhraseField::Word => "词条",
            PhraseField::Code => "编码",
        }
    }
}

/// 造词面板模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhrasePanelModel {
    pub field: PhraseField,
    /// 词条文本（已选入/输入的中文或任意合法文本，≤32 UTF-16 单元）。
    pub word: String,
    /// 手动编码（1–4 位 a–z；空 = 保存时自动编码）。
    pub code: String,
    /// 本地编码候选行（如 `wq  候选: 1.你 2.您`）；空时显示自动编码提示。
    pub compose: String,
    /// 底部消息/错误；空时显示默认操作提示。
    pub message: String,
    /// `message` 是否为错误（红字）。
    pub error: bool,
    /// 自动编码提示（词条非空且编码为空时显示，由控制器计算）。
    pub auto_code: String,
}

impl Default for PhrasePanelModel {
    fn default() -> Self {
        Self {
            field: PhraseField::Word,
            word: String::new(),
            code: String::new(),
            compose: String::new(),
            message: String::new(),
            error: false,
            auto_code: String::new(),
        }
    }
}

fn push_box(rects: &mut Vec<FillRect>, x: i32, y: i32, w: i32, h: i32, t: i32, color: u32) {
    rects.push(FillRect {
        x,
        y,
        w,
        h: t,
        color,
    });
    rects.push(FillRect {
        x,
        y: y + h - t,
        w,
        h: t,
        color,
    });
    rects.push(FillRect {
        x,
        y,
        w: t,
        h,
        color,
    });
    rects.push(FillRect {
        x: x + w - t,
        y,
        w: t,
        h,
        color,
    });
}

/// 纯逻辑单测/无测量器的近似宽度：ASCII 0.5em、非 ASCII 1em。
struct HalfCharMeasurer;
impl Measurer for HalfCharMeasurer {
    fn width(&mut self, text: &str, font_px: f32) -> f32 {
        text.chars()
            .map(|c| if c.is_ascii() { 0.5 * font_px } else { font_px })
            .sum()
    }
}

/// 计算面板版面（背景、边框、两字段与提示文本；使用近似测量器并显示光标）。
pub fn build_phrase_layout(model: &PhrasePanelModel, theme: &Theme, dpi: u32) -> Frame {
    let mut measurer = HalfCharMeasurer;
    build_phrase_layout_measured(model, theme, dpi, &mut measurer, true)
}

/// 计算面板版面：`measurer` 测量当前字段末尾光标位置，`caret_on` 控制闪烁可见性。
pub(crate) fn build_phrase_layout_measured(
    model: &PhrasePanelModel,
    theme: &Theme,
    dpi: u32,
    measurer: &mut dyn Measurer,
    caret_on: bool,
) -> Frame {
    let dpi = dpi.clamp(96, 480);
    let s = dpi as f32 / 96.0;
    let px = |dp: f32| -> i32 { (dp * s).round() as i32 };
    let width = px(PHRASE_WIDTH_DP).max(80);
    let height = px(PHRASE_HEIGHT_DP).max(40);
    let bw = px(1.0).max(1);
    let font_px = 15.0 * s;

    let mut rects: Vec<FillRect> = Vec::new();
    // 外边框 4 条 + 标题分隔线。
    push_box(&mut rects, 0, 0, width, height, bw, theme.border);
    rects.push(FillRect {
        x: bw,
        y: px(29.0),
        w: width - 2 * bw,
        h: bw.max(1),
        color: theme.divider,
    });

    let margin = px(12.0);
    let close_w = px(22.0).max(1);
    let close_h = px(24.0).max(1);
    let close_x = width - margin - close_w;
    let close_y = px(2.0);
    let mut texts: Vec<TextDraw> = Vec::new();
    texts.push(TextDraw {
        text: "鹏派造词".to_string(),
        x: px(14.0),
        y: px(6.0),
        w: (width - px(28.0) - close_w).max(1),
        h: px(20.0),
        color: theme.text,
    });
    // 右上角关闭按钮：× 字形 + 命中区（点击隐藏面板，由控制器轮询清理）。
    texts.push(TextDraw {
        text: "×".to_string(),
        x: close_x + px(4.0),
        y: px(4.0),
        w: close_w - px(4.0),
        h: px(20.0),
        color: theme.text,
    });
    let field_w = width - 2 * margin;
    let label_x = margin + px(8.0);
    let text_x = margin + px(52.0);
    let text_w = (width - margin - px(8.0) - text_x).max(20);

    // 词条字段（y 34..66 dp）。
    let word_y = px(35.0);
    let word_h = px(30.0);
    if model.field == PhraseField::Word {
        rects.push(FillRect {
            x: margin,
            y: word_y,
            w: field_w,
            h: word_h,
            color: 0xF2F7FD,
        });
    }
    let word_border = if model.field == PhraseField::Word {
        theme.pinyin
    } else {
        theme.divider
    };
    push_box(
        &mut rects,
        margin,
        word_y,
        field_w,
        word_h,
        bw.max(1),
        word_border,
    );
    texts.push(TextDraw {
        text: "词条".to_string(),
        x: label_x,
        y: word_y + px(6.0),
        w: px(40.0),
        h: px(18.0),
        color: theme.text,
    });
    let (word_text, word_color) = if model.word.is_empty() {
        (
            "输入五笔/拼音混输选字（空格/数字上屏）".to_string(),
            0x7A8494,
        )
    } else {
        (model.word.clone(), theme.text)
    };
    texts.push(TextDraw {
        text: word_text,
        x: text_x,
        y: word_y + px(6.0),
        w: text_w,
        h: px(18.0),
        color: word_color,
    });

    // 编码字段（y 71..99 dp）。
    let code_y = px(71.0);
    let code_h = px(28.0);
    if model.field == PhraseField::Code {
        rects.push(FillRect {
            x: margin,
            y: code_y,
            w: field_w,
            h: code_h,
            color: 0xF2F7FD,
        });
    }
    let code_border = if model.field == PhraseField::Code {
        theme.pinyin
    } else {
        theme.divider
    };
    push_box(
        &mut rects,
        margin,
        code_y,
        field_w,
        code_h,
        bw.max(1),
        code_border,
    );
    texts.push(TextDraw {
        text: "编码".to_string(),
        x: label_x,
        y: code_y + px(5.0),
        w: px(40.0),
        h: px(18.0),
        color: theme.text,
    });
    let (code_text, code_color) = if model.code.is_empty() {
        ("留空自动编码（1–4 位 a–z）".to_string(), 0x7A8494)
    } else {
        (model.code.clone(), theme.text)
    };
    texts.push(TextDraw {
        text: code_text,
        x: text_x,
        y: code_y + px(5.0),
        w: text_w,
        h: px(18.0),
        color: code_color,
    });

    // 活动字段末尾闪烁光标（文字后留 1dp 间距；超出时夹在文本区右缘）。
    if caret_on {
        let (active_text, caret_y, caret_h) = match model.field {
            PhraseField::Word => (model.word.as_str(), word_y + px(6.0), px(18.0)),
            PhraseField::Code => (model.code.as_str(), code_y + px(5.0), px(18.0)),
        };
        let prefix_w = measurer.width(active_text, font_px).round() as i32;
        let caret_w = ((1.25 * s).round() as i32).max(1);
        let gap = if active_text.is_empty() { 0 } else { px(1.0) };
        let max_x = (text_x + text_w - caret_w).max(text_x);
        let caret_x = (text_x + prefix_w + gap).min(max_x);
        rects.push(FillRect {
            x: caret_x,
            y: caret_y,
            w: caret_w,
            h: caret_h.max(1),
            color: theme.caret,
        });
    }

    // 编码/候选行（y 103..121 dp）。
    let compose = if !model.compose.is_empty() {
        model.compose.clone()
    } else if !model.auto_code.is_empty() {
        format!("自动编码：{}", model.auto_code)
    } else {
        String::new()
    };
    if !compose.is_empty() {
        texts.push(TextDraw {
            text: compose,
            x: margin,
            y: px(103.0),
            w: field_w,
            h: px(18.0),
            color: theme.text,
        });
    }

    // 底部提示/消息（y 124..142 dp）。
    let (msg, color) = if model.message.is_empty() {
        (
            "Tab 切换字段 · 空格/数字上屏 · -/= 翻页 · Enter 保存 · Esc/× 关闭".to_string(),
            theme.text,
        )
    } else if model.error {
        (model.message.clone(), theme.first)
    } else {
        (model.message.clone(), theme.text)
    };
    texts.push(TextDraw {
        text: msg,
        x: margin,
        y: px(124.0),
        w: field_w,
        h: px(18.0),
        color,
    });

    let hits = vec![HitArea {
        kind: HitKind::Close,
        x: close_x,
        y: close_y,
        w: close_w,
        h: close_h,
    }];
    Frame {
        width,
        height,
        bg_top: theme.bg,
        bg_bottom: theme.bg_low,
        radius: 0,
        font_px,
        rects,
        tris: Vec::new(),
        texts,
        hits,
        brand: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_dimensions_and_active_field() {
        let theme = Theme::default();
        let m0 = PhrasePanelModel::default();
        let f = build_phrase_layout(&m0, &theme, 96);
        assert_eq!((f.width, f.height), (480, 148));
        assert!(f.texts.iter().any(|t| t.text == "鹏派造词"));
        assert!(f
            .texts
            .iter()
            .any(|t| t.text.contains("输入五笔/拼音混输选字")));
        assert!(f.texts.iter().any(|t| t.text.contains("-/= 翻页")));
        let close = f
            .hits
            .iter()
            .find(|h| h.kind == HitKind::Close)
            .copied()
            .unwrap();
        assert_eq!(
            f.hit_test(close.x + close.w / 2, close.y + close.h / 2),
            Some(HitKind::Close)
        );
        assert_eq!(close.x + close.w, f.width - 12);
        assert!(f.texts.iter().any(|t| t.text == "×"));
        // 默认活动字段为空：光标位于词条文本区起点（12+52=64）且红框可见。
        let caret = f.rects.iter().find(|r| r.color == theme.caret).unwrap();
        assert_eq!((caret.x, caret.y), (64, 41));
        // 切到编码字段并填入内容：词条/编码文本与活动高亮变化
        let m1 = PhrasePanelModel {
            field: PhraseField::Code,
            word: "你好".to_string(),
            code: "wqvb".to_string(),
            compose: "wq 候选: 1.你".to_string(),
            message: "已保存".to_string(),
            error: false,
            auto_code: String::new(),
        };
        let f1 = build_phrase_layout(&m1, &theme, 96);
        assert!(f1.texts.iter().any(|t| t.text == "你好"));
        assert!(f1.texts.iter().any(|t| t.text == "wqvb"));
        assert!(f1.texts.iter().any(|t| t.text.contains("候选")));
        assert!(f1.texts.iter().any(|t| t.text == "已保存"));
        // 编码字段活动且已有内容：光标在 "wqvb" 之后（ASCII 0.5em*4=30；x=64+30+1=95; y=71+5=76）。
        let caret1 = f1.rects.iter().find(|r| r.color == theme.caret).unwrap();
        assert_eq!((caret1.x, caret1.y), (95, 76));
        // 150% DPI 按比例放大
        let f2 = build_phrase_layout(&m0, &theme, 144);
        assert_eq!((f2.width, f2.height), (720, 222));
    }

    #[test]
    fn error_message_uses_red_and_auto_code_hint() {
        let theme = Theme::default();
        let m = PhrasePanelModel {
            word: "你好".to_string(),
            auto_code: "wqvb".to_string(),
            message: "词条为空".to_string(),
            error: true,
            ..PhrasePanelModel::default()
        };
        let f = build_phrase_layout(&m, &theme, 96);
        assert!(f.texts.iter().any(|t| t.text == "自动编码：wqvb"));
        let err = f.texts.iter().find(|t| t.text == "词条为空").unwrap();
        assert_eq!(err.color, theme.first);
    }

    #[test]
    fn caret_blinks_by_flag_and_uses_measured_word_end() {
        let theme = Theme::default();
        let m = PhrasePanelModel {
            word: "微博".to_string(),
            ..PhrasePanelModel::default()
        };
        let mut meas = HalfCharMeasurer;
        let on = build_phrase_layout_measured(&m, &theme, 96, &mut meas, true);
        let caret = on.rects.iter().find(|r| r.color == theme.caret).unwrap();
        assert_eq!(caret.x, 64 + 30 + 1);
        assert_eq!((caret.y, caret.h), (41, 18));
        let off = build_phrase_layout_measured(&m, &theme, 96, &mut meas, false);
        assert!(!off.rects.iter().any(|r| r.color == theme.caret));
        let long = PhrasePanelModel {
            word: "微".repeat(40),
            ..m
        };
        let f = build_phrase_layout_measured(&long, &theme, 96, &mut meas, true);
        let c = f.rects.iter().find(|r| r.color == theme.caret).unwrap();
        assert!(c.x + c.w <= 480 - 12 - 8);
    }
}
