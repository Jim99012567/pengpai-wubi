//! 默认皮肤主题 token（T2.5）。
//!
//! 配色与尺寸为项目自绘主题；长度单位是 96 DPI 下的像素（dp），
//! 绘制时统一乘 `dpi / 96.0`。颜色统一为不透明 `0xRRGGBB`。

use pp_core::Config;

/// 候选窗默认主题（0.7 定稿）。
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    // ---- 配色 ----
    /// 背景顶部色（向下渐变到 `bg_low`）。
    pub bg: u32,
    /// 背景底部色。
    pub bg_low: u32,
    /// 1 dp 外边框色。
    pub border: u32,
    /// 输入串行与候选行之间的 1 dp 分隔线色。
    pub divider: u32,
    /// 常规候选/序号/输入串/可用翻页箭头色。
    pub text: u32,
    /// 首候选整项（序号+词+编码提示）与输入光标色。
    pub first: u32,
    /// 拼音来源候选（非首候选）的文字与提示色。
    pub pinyin: u32,
    /// 可用翻页箭头色（与 `text` 相同，单独列出便于换色）。
    pub pager_on: u32,
    /// 禁用翻页箭头色。
    pub pager_off: u32,
    /// 输入串末尾光标色。
    pub caret: u32,
    // ---- 形状与纵向结构（dp）----
    /// 窗口圆角（默认皮肤实测为直角 0）。
    pub radius: f32,
    /// 候选窗总高：1 边框 + 25 输入行 + 1 分隔线 + 28 候选行 + 1 边框 = 56。
    pub height: f32,
    /// 输入串行高。
    pub input_row_h: f32,
    /// 候选行高。
    pub cand_row_h: f32,
    // ---- 横向间距（dp）----
    /// 输入串左内边距。
    pub pad_left_input: f32,
    /// 候选行左内边距。
    pub pad_left_cand: f32,
    /// 输入串右侧留白（光标之后）。
    pub pad_right_input: f32,
    /// 候选项之间的间距（实测 15–17，取 16）。
    pub item_gap: f32,
    /// 序号（`1.`）与候选词之间的间距。
    pub num_word_gap: f32,
    /// 候选词与编码提示之间的间距。
    pub word_hint_gap: f32,
    // ---- 翻页箭头（dp）----
    /// 单个箭头宽。
    pub pager_arrow_w: f32,
    /// 箭头高（实测 x=423..445 / y=35..45）。
    pub pager_arrow_h: f32,
    /// 两箭头间距。
    pub pager_gap: f32,
    /// 右箭头到窗口右缘距离。
    pub pager_right: f32,
    /// 候选内容与箭头区之间的最小留白。
    pub pager_gap_left: f32,
    // ---- 字体 ----
    /// 中文/全角字符字体（设置 `candidate.font`，默认 SimSun）。
    pub font_zh: String,
    /// 英文/数字/半角字符字体（设置 `candidate.font_en`，默认 Arial）。
    pub font_en: String,
    /// 100% 缩放下的像素字号（设置 `candidate.font_size`，默认 16）。
    pub font_size: f32,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            bg: 0xFFFFFF,
            bg_low: 0xFAFCFD,
            border: 0xB5C5D2,
            divider: 0xD8D8D8,
            text: 0x4A5061,
            first: 0xFF0000,
            pinyin: 0x0562B9,
            pager_on: 0x4A5061,
            pager_off: 0xDBE4EB,
            caret: 0xFF0000,
            radius: 0.0,
            height: 56.0,
            input_row_h: 25.0,
            cand_row_h: 28.0,
            pad_left_input: 12.0,
            pad_left_cand: 13.0,
            pad_right_input: 12.0,
            item_gap: 16.0,
            num_word_gap: 6.0,
            word_hint_gap: 5.0,
            pager_arrow_w: 9.0,
            pager_arrow_h: 11.0,
            pager_gap: 4.0,
            pager_right: 10.0,
            pager_gap_left: 10.0,
            font_zh: "SimSun".to_string(),
            font_en: "Arial".to_string(),
            font_size: 16.0,
        }
    }
}

impl Theme {
    /// 由配置生成主题：字体族/字号取 `candidate.*`，其余 token 保持默认皮肤。
    ///
    /// 说明：`candidate.orientation`（竖排）在 T2.5 尚未进入渲染（见任务拆分 §7 观察项，
    /// 竖排样式未采集，留待 T3.1/T3.2 校准）。
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            font_zh: cfg.candidate.font.clone(),
            font_en: cfg.candidate.font_en.clone(),
            font_size: f32::from(cfg.candidate.font_size),
            ..Self::default()
        }
    }
}

/// `0xRRGGBB` → (r, g, b)（0–255）。
pub(crate) fn rgb(color: u32) -> (u8, u8, u8) {
    (
        ((color >> 16) & 0xFF) as u8,
        ((color >> 8) & 0xFF) as u8,
        (color & 0xFF) as u8,
    )
}

/// 相对亮度（WCAG 2.x：sRGB 分量线性化后 `0.2126R + 0.7152G + 0.0722B`）。
pub fn relative_luminance(color: u32) -> f64 {
    fn linear(c: u8) -> f64 {
        let s = f64::from(c) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    let (r, g, b) = rgb(color);
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// 前景/背景对比度（WCAG 2.x：`(较亮 + 0.05) / (较暗 + 0.05)`，1.0–21.0）。
pub fn contrast_ratio(fg: u32, bg: u32) -> f64 {
    let a = relative_luminance(fg);
    let b = relative_luminance(bg);
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// `0xRRGGBB` → GDI `COLORREF`（`0x00BBGGRR`）。
pub(crate) fn colorref(color: u32) -> u32 {
    let (r, g, b) = rgb(color);
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_matches_t07_baseline() {
        let t = Theme::default();
        assert_eq!(t.bg, 0xFFFFFF);
        assert_eq!(t.bg_low, 0xFAFCFD);
        assert_eq!(t.border, 0xB5C5D2);
        assert_eq!(t.divider, 0xD8D8D8);
        assert_eq!(t.text, 0x4A5061);
        assert_eq!(t.first, 0xFF0000);
        assert_eq!(t.pinyin, 0x0562B9);
        assert_eq!(t.pager_on, 0x4A5061);
        assert_eq!(t.pager_off, 0xDBE4EB);
        assert_eq!(t.radius, 0.0);
        assert_eq!(t.height, 56.0);
        assert_eq!(t.input_row_h, 25.0);
        assert_eq!(t.cand_row_h, 28.0);
        assert_eq!(t.font_zh, "SimSun");
        assert_eq!(t.font_en, "Arial");
        assert_eq!(t.font_size, 16.0);
    }

    #[test]
    fn from_config_applies_candidate_font_settings() {
        let mut cfg = Config::default();
        cfg.candidate.font = "Microsoft YaHei UI".to_string();
        cfg.candidate.font_en = "Segoe UI".to_string();
        cfg.candidate.font_size = 20;
        let t = Theme::from_config(&cfg);
        assert_eq!(t.font_zh, "Microsoft YaHei UI");
        assert_eq!(t.font_en, "Segoe UI");
        assert_eq!(t.font_size, 20.0);
        // 其余 token 不随配置变化
        assert_eq!(t.border, Theme::default().border);
        assert_eq!(t.height, Theme::default().height);
    }

    #[test]
    fn readability_contrast_ratios() {
        let t = Theme::default();
        // 正文（候选/提示）在亮底两档上均 ≥ 7:1（AAA）
        let text_top = contrast_ratio(t.text, t.bg);
        let text_low = contrast_ratio(t.text, t.bg_low);
        assert!(text_top >= 7.0, "text/bg={text_top:.2}");
        assert!(text_low >= 7.0, "text/bg_low={text_low:.2}");
        // 拼音候选蓝 ≥ 4.5:1（AA）
        let py = contrast_ratio(t.pinyin, t.bg);
        assert!(py >= 4.5, "pinyin/bg={py:.2}");
        // 首候选红保持基线实测 #FF0000（4.0:1：满足大字/图形 3:1，未达普通正文 AA 4.5，记录为已知基线偏差）
        let first = contrast_ratio(t.first, t.bg);
        assert!((3.9..4.5).contains(&first), "first/bg={first:.2}");
        assert_eq!(t.caret, t.first);
        assert_eq!(t.pager_on, t.text);
        // 禁用翻页箭头是装饰性弱提示（不承载正文语义）
        assert!(contrast_ratio(t.pager_off, t.bg) < 2.0);
        // 配色无关系统亮/暗：窗口自带不透明亮底（bg/bg_low），正文/拼音/首候选对比度固定不变
        assert_eq!(t.bg, 0xFFFFFF);
        assert_eq!(t.bg_low, 0xFAFCFD);
    }

    #[test]
    fn color_conversions() {
        assert_eq!(rgb(0xB5C5D2), (0xB5, 0xC5, 0xD2));
        assert_eq!(rgb(0xFF0000), (0xFF, 0, 0));
        assert_eq!(colorref(0x4A5061), 0x61504A);
        assert_eq!(colorref(0x0562B9), 0xB96205);
    }
}
