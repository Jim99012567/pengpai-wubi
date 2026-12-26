//! 状态条模型与版面（T2.7，纯逻辑，与绘制后端无关）。
//!
//! 状态条是一个无激活分层窗口：绘制区 208×28 dp（含品牌 LOGO、状态切换与键盘设置入口），
//! 1 dp 边框 `Theme::border`（`#B5C5D2`）、白底、正文/图标色 `Theme::text`（`#4A5061`）。
//! 左侧 24 dp 品牌 LOGO 区，右侧横向均分 5 个按钮（各约 36×26 dp）：
//!
//! | 序号 | 按钮 | 显示文本 |
//! |---|---|---|
//! | 0 | 中/英 | 中文态 `中` / 英文态 `英` |
//! | 1 | 全/半角 | 图标：全角 `●` / 半角 `◐` |
//! | 2 | 标点 | 中文标点 `，。` / 英文标点 `.,` |
//! | 3 | 软键盘 | 键盘图标（机身+键帽+空格键；启动 `PengPaiSettings.exe --keyboard`） |
//! | 4 | 设置 | 齿轮图标（启动 `PengPaiSettings.exe --page=settings`） |
//!
//! 版面输出与候选窗相同的 [`Frame`]（背景/边框矩形/文本），复用 [`crate::Renderer`] 的
//! Direct2D + DirectWrite 与 GDI 回退路径；命中区单独用 [`StatusHit`]（语义与候选窗不同）。

use crate::layout::{BrandMark, FillRect, Frame, Measurer, TextDraw};
use crate::theme::Theme;

/// 状态条逻辑宽度（96 DPI，dp）。
pub const STATUS_WIDTH_DP: f32 = 208.0;
/// 状态条逻辑高度（96 DPI，dp）。
pub const STATUS_HEIGHT_DP: f32 = 28.0;
/// 状态条文本字号（96 DPI，dp）；不随 `candidate.font_size` 变化（状态条高度固定 24dp）。
pub const STATUS_FONT_SIZE_DP: f32 = 14.0;
/// 状态条按钮数量（中/英、全/半、标点、软键盘、设置）。
pub const STATUS_BUTTON_COUNT: usize = 5;
/// 左侧品牌 LOGO 预留宽度（dp）。
const STATUS_LOGO_DP: f32 = 24.0;
/// 品牌 LOGO 边长（dp）。
const STATUS_LOGO_SIZE_DP: f32 = 18.0;
/// 状态条背景色（白）。
pub const STATUS_BG: u32 = 0xFFFFFF;

/// 状态条反映的输入模式快照（来自 `State.modes`，与 compartment 同步）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusModel {
    /// 中文态。
    pub chinese: bool,
    /// 全角态。
    pub full_width: bool,
    /// 中文标点态。
    pub chinese_punct: bool,
}

impl Default for StatusModel {
    /// 与 `pp-core::Config::default().input` / `Modes::default` 一致：中文、半角、中文标点。
    fn default() -> Self {
        Self {
            chinese: true,
            full_width: false,
            chinese_punct: true,
        }
    }
}

impl StatusModel {
    /// 5 个按钮的显示文本（顺序同 [`StatusButton::ALL`]；全/半角用图标符号）。
    pub fn labels(&self) -> [&'static str; STATUS_BUTTON_COUNT] {
        [
            if self.chinese { "中" } else { "英" },
            if self.full_width { "●" } else { "◐" },
            if self.chinese_punct { "，。" } else { ".," },
            "",
            "",
        ]
    }
}

/// 状态条按钮语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusButton {
    /// 中/英切换。
    Mode,
    /// 全/半角切换。
    FullWidth,
    /// 中/英标点切换。
    Punct,
    /// 打开屏幕软键盘。
    Keyboard,
    /// 打开设置程序。
    Settings,
}

impl StatusButton {
    pub const ALL: [Self; STATUS_BUTTON_COUNT] = [
        Self::Mode,
        Self::FullWidth,
        Self::Punct,
        Self::Keyboard,
        Self::Settings,
    ];

    /// 按钮序号（0 起）。
    pub fn index(self) -> usize {
        match self {
            Self::Mode => 0,
            Self::FullWidth => 1,
            Self::Punct => 2,
            Self::Keyboard => 3,
            Self::Settings => 4,
        }
    }

    /// trace 用短名。
    pub fn label(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::FullWidth => "fullwidth",
            Self::Punct => "punct",
            Self::Keyboard => "keyboard",
            Self::Settings => "settings",
        }
    }
}

/// 状态条按钮命中矩形（客户区像素坐标，`x..x+w`、`y..y+h`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusHit {
    pub button: StatusButton,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl StatusHit {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// 状态条一帧版面：绘制指令 + 5 个按钮命中区。
#[derive(Debug, Clone, PartialEq)]
pub struct StatusLayout {
    pub frame: Frame,
    pub hits: [StatusHit; STATUS_BUTTON_COUNT],
}

impl StatusLayout {
    /// 客户区坐标 `(x, y)` 命中的按钮。
    pub fn hit_test(&self, x: i32, y: i32) -> Option<StatusButton> {
        self.hits
            .iter()
            .find(|h| h.contains(x, y))
            .map(|h| h.button)
    }
}

/// 计算状态条版面（96 DPI：158×24，边框 1px；DPI 缩放按 `round(dp * dpi/96)`）。
pub fn build_status_layout(
    model: &StatusModel,
    theme: &Theme,
    dpi: u32,
    measurer: &mut dyn Measurer,
) -> StatusLayout {
    let dpi = dpi.clamp(96, 480);
    let s = dpi as f32 / 96.0;
    let px = |dp: f32| -> i32 { (dp * s).round() as i32 };
    let width = px(STATUS_WIDTH_DP).max(8);
    let height = px(STATUS_HEIGHT_DP).max(6);
    let bw = px(1.0).max(1);
    let inner_w = (width - 2 * bw).max(STATUS_BUTTON_COUNT as i32);
    let inner_h = (height - 2 * bw).max(1);
    let font_px = STATUS_FONT_SIZE_DP * s;
    let logo_w = px(STATUS_LOGO_DP).min(inner_w / 3);
    let buttons_w = (inner_w - logo_w).max(STATUS_BUTTON_COUNT as i32);
    let logo_size = px(STATUS_LOGO_SIZE_DP).min(logo_w).max(1);
    let brand = Some(BrandMark {
        x: bw + ((logo_w - logo_size) / 2).max(0),
        y: bw + ((inner_h - logo_size) / 2).max(0),
        size: logo_size,
    });

    // 四边边框矩形（背景由 Frame 的纯色背景填充）。
    let mut rects = vec![
        FillRect {
            x: 0,
            y: 0,
            w: width,
            h: bw,
            color: theme.border,
        },
        FillRect {
            x: 0,
            y: height - bw,
            w: width,
            h: bw,
            color: theme.border,
        },
        FillRect {
            x: 0,
            y: bw,
            w: bw,
            h: (height - 2 * bw).max(0),
            color: theme.border,
        },
        FillRect {
            x: width - bw,
            y: bw,
            w: bw,
            h: (height - 2 * bw).max(0),
            color: theme.border,
        },
    ];

    let labels = model.labels();
    let mut texts = Vec::with_capacity(STATUS_BUTTON_COUNT);
    // 默认占位；下面循环覆盖。
    let mut hits = [StatusHit {
        button: StatusButton::Mode,
        x: bw,
        y: bw,
        w: 1,
        h: inner_h,
    }; STATUS_BUTTON_COUNT];

    for (i, button) in StatusButton::ALL.into_iter().enumerate() {
        let bx0 = bw
            + logo_w
            + ((i as f32 * buttons_w as f32) / STATUS_BUTTON_COUNT as f32).round() as i32;
        let bx1 = bw
            + logo_w
            + (((i + 1) as f32 * buttons_w as f32) / STATUS_BUTTON_COUNT as f32).round() as i32;
        let bw_i = (bx1 - bx0).max(1);
        hits[i] = StatusHit {
            button,
            x: bx0,
            y: bw,
            w: bw_i,
            h: inner_h,
        };
        if matches!(button, StatusButton::Keyboard | StatusButton::Settings) {
            add_icon_rects(
                &mut rects,
                hits[i],
                button,
                theme.text,
                STATUS_BG,
                px(1.0).max(1),
            );
        } else {
            let label = labels[i];
            let tw = measurer.width(label, font_px).round() as i32;
            // 文本布局框：横向居中（+2px 余量防末字被裁），纵向占满内区由后端垂直居中。
            let w = (tw + 2).min(bw_i).max(1);
            let x = bx0 + ((bw_i - w) / 2).max(0);
            texts.push(TextDraw {
                text: label.to_string(),
                x,
                y: bw,
                w,
                h: inner_h,
                color: theme.text,
            });
        }
    }

    let frame = Frame {
        width,
        height,
        bg_top: STATUS_BG,
        bg_bottom: STATUS_BG,
        radius: 0,
        font_px,
        rects,
        tris: Vec::new(),
        texts,
        hits: Vec::new(),
        brand,
    };
    StatusLayout { frame, hits }
}

/// 键盘/齿轮图标：用实色矩形拼出矢量图标，随 DPI 以 1dp 单位等比缩放。
fn add_icon_rects(
    rects: &mut Vec<FillRect>,
    hit: StatusHit,
    button: StatusButton,
    color: u32,
    bg: u32,
    k: i32,
) {
    let mut put = |x: i32, y: i32, w: i32, h: i32, c: u32| {
        rects.push(FillRect {
            x,
            y,
            w,
            h,
            color: c,
        });
    };
    if button == StatusButton::Keyboard {
        let x0 = hit.x + (hit.w - 16 * k) / 2;
        let y0 = hit.y + (hit.h - 11 * k) / 2;
        put(x0, y0, 16 * k, 11 * k, color);
        for row in 0..2 {
            for col in [2, 5, 8, 11] {
                put(x0 + col * k, y0 + (2 + 3 * row) * k, 2 * k, 2 * k, bg);
            }
        }
        put(x0 + 2 * k, y0 + 8 * k, 2 * k, k, bg);
        put(x0 + 5 * k, y0 + 8 * k, 6 * k, k, bg);
        put(x0 + 12 * k, y0 + 8 * k, 2 * k, k, bg);
    } else {
        let x0 = hit.x + (hit.w - 16 * k) / 2;
        let y0 = hit.y + (hit.h - 16 * k) / 2;
        put(x0 + 3 * k, y0 + 3 * k, 10 * k, 10 * k, color);
        put(x0 + 6 * k, y0 + k, 4 * k, 2 * k, color);
        put(x0 + 6 * k, y0 + 13 * k, 4 * k, 2 * k, color);
        put(x0 + k, y0 + 6 * k, 2 * k, 4 * k, color);
        put(x0 + 13 * k, y0 + 6 * k, 2 * k, 4 * k, color);
        for (dx, dy) in [(2, 2), (12, 2), (2, 12), (12, 12)] {
            put(x0 + dx * k, y0 + dy * k, 2 * k, 2 * k, color);
        }
        put(x0 + 6 * k, y0 + 6 * k, 4 * k, 4 * k, bg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 固定宽度测量器：ASCII 8px、非 ASCII 14px（按 16px 字号设计的原值；这里用 1 字符宽度近似）。
    struct HalfMeasurer;
    impl Measurer for HalfMeasurer {
        fn width(&mut self, text: &str, font_px: f32) -> f32 {
            text.chars()
                .map(|c| if c.is_ascii() { font_px * 0.5 } else { font_px })
                .sum()
        }
    }

    #[test]
    fn default_model_and_labels() {
        let m = StatusModel::default();
        assert!(m.chinese && !m.full_width && m.chinese_punct);
        assert_eq!(m.labels(), ["中", "◐", "，。", "", ""]);
        let m = StatusModel {
            chinese: false,
            full_width: true,
            chinese_punct: false,
        };
        assert_eq!(m.labels(), ["英", "●", ".,", "", ""]);
        assert_eq!(StatusButton::ALL.len(), STATUS_BUTTON_COUNT);
        for (i, b) in StatusButton::ALL.into_iter().enumerate() {
            assert_eq!(b.index(), i);
            assert!(!b.label().is_empty());
        }
    }

    #[test]
    fn layout_geometry_at_96dpi() {
        let theme = Theme::default();
        let mut m = HalfMeasurer;
        let layout = build_status_layout(&StatusModel::default(), &theme, 96, &mut m);
        let f = &layout.frame;
        assert_eq!((f.width, f.height), (208, 28));
        assert_eq!(f.bg_top, 0xFFFFFF);
        assert_eq!(f.bg_bottom, 0xFFFFFF);
        assert_eq!(f.font_px, 14.0);
        assert!(f.tris.is_empty() && f.hits.is_empty());
        // 边框：上/下 208×1，左/右 1×26，颜色 #B5C5D2。
        assert_eq!(
            &f.rects[..4],
            &[
                FillRect {
                    x: 0,
                    y: 0,
                    w: 208,
                    h: 1,
                    color: 0xB5C5D2
                },
                FillRect {
                    x: 0,
                    y: 27,
                    w: 208,
                    h: 1,
                    color: 0xB5C5D2
                },
                FillRect {
                    x: 0,
                    y: 1,
                    w: 1,
                    h: 26,
                    color: 0xB5C5D2
                },
                FillRect {
                    x: 207,
                    y: 1,
                    w: 1,
                    h: 26,
                    color: 0xB5C5D2
                },
            ]
        );
        // 左侧 LOGO 24px，右侧 182px 分 5 个按钮（36/37px）。
        let xs: Vec<(i32, i32)> = layout.hits.iter().map(|h| (h.x, h.w)).collect();
        assert_eq!(xs, vec![(25, 36), (61, 37), (98, 36), (134, 37), (171, 36)]);
        for h in &layout.hits {
            assert_eq!((h.y, h.h), (1, 26));
        }
        assert_eq!(
            f.brand,
            Some(BrandMark {
                x: 4,
                y: 5,
                size: 18
            })
        );
        // 命中边界。
        assert_eq!(layout.hit_test(0, 5), None, "左边框不命中");
        assert_eq!(layout.hit_test(208, 5), None, "右边框外不命中");
        assert_eq!(layout.hit_test(25, 1), Some(StatusButton::Mode));
        assert_eq!(layout.hit_test(60, 26), Some(StatusButton::Mode));
        assert_eq!(layout.hit_test(61, 1), Some(StatusButton::FullWidth));
        assert_eq!(layout.hit_test(98, 11), Some(StatusButton::Punct));
        assert_eq!(layout.hit_test(134, 1), Some(StatusButton::Keyboard));
        assert_eq!(layout.hit_test(171, 26), Some(StatusButton::Settings));
        assert_eq!(layout.hit_test(206, 26), Some(StatusButton::Settings));
        // 文本：3 段（中/英、全/半图标、标点），软键盘与设置使用矩形矢量图标。
        assert_eq!(f.texts.len(), 3);
        let texts: Vec<&str> = f.texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, vec!["中", "◐", "，。"]);
        for (i, t) in f.texts.iter().enumerate() {
            assert_eq!(t.color, 0x4A5061);
            assert_eq!((t.y, t.h), (1, 26));
            let hit = &layout.hits[i];
            assert!(
                t.x >= hit.x && t.x + t.w <= hit.x + hit.w,
                "text {i} 超出按钮"
            );
            let center_text = t.x + t.w / 2;
            let center_btn = hit.x + hit.w / 2;
            assert!((center_text - center_btn).abs() <= 1, "text {i} 未居中");
        }
        // 中文单字宽 14px → 文本框 16 宽：按钮 36，居中 x = 25 + (36-16)/2 = 35。
        assert_eq!(f.texts[0].x, 35);
        assert_eq!(f.texts[0].w, 16);
        // 键盘/齿轮图标完全落在各自按钮命中区内。
        for (i, hit) in layout.hits.iter().enumerate().skip(3) {
            let icon: Vec<&FillRect> = f
                .rects
                .iter()
                .filter(|r| {
                    r.x >= hit.x
                        && r.y >= hit.y
                        && r.x + r.w <= hit.x + hit.w
                        && r.y + r.h <= hit.y + hit.h
                })
                .collect();
            assert!(
                icon.len() >= 8,
                "图标按钮 {i} 缺少矩形绘制指令: {}",
                icon.len()
            );
        }
    }

    #[test]
    fn layout_scales_at_150_and_200_percent() {
        let theme = Theme::default();
        let mut m = HalfMeasurer;
        let l150 = build_status_layout(&StatusModel::default(), &theme, 144, &mut m);
        let f = &l150.frame;
        // 208*1.5=312, 28*1.5=42, 边框 round(1*1.5)=2。
        assert_eq!((f.width, f.height), (312, 42));
        assert_eq!(f.font_px, 21.0);
        assert_eq!(f.rects[0].h, 2);
        assert_eq!(f.rects[2].w, 2);
        assert_eq!(l150.hits[0].x, 38);
        assert_eq!(l150.hits[0].y, 2);
        assert_eq!(l150.hits[0].h, 38);
        // LOGO 36px 后 272px 五等分：54/55/54/55/54，总和=272。
        let sum: i32 = l150.hits.iter().map(|h| h.w).sum();
        assert_eq!(sum, 272);
        assert_eq!(l150.hits[0].w, 54);

        let l200 = build_status_layout(
            &StatusModel {
                chinese: false,
                full_width: true,
                chinese_punct: false,
            },
            &theme,
            192,
            &mut m,
        );
        assert_eq!((l200.frame.width, l200.frame.height), (416, 56));
        assert_eq!(l200.frame.font_px, 28.0);
        let labels: Vec<&str> = l200.frame.texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(labels, vec!["英", "●", ".,"]);
    }

    #[test]
    fn tiny_size_does_not_panic() {
        // dpi 下界夹到 96；极端缩放时布局仍有正尺寸与合法命中区。
        let theme = Theme::default();
        let mut m = HalfMeasurer;
        let l = build_status_layout(&StatusModel::default(), &theme, 10, &mut m);
        assert_eq!((l.frame.width, l.frame.height), (208, 28));
        let l = build_status_layout(&StatusModel::default(), &theme, 480, &mut m);
        assert!(l.frame.width > 700 && l.frame.height >= 120);
        for h in &l.hits {
            assert!(h.w > 0 && h.h > 0);
        }
    }
}
