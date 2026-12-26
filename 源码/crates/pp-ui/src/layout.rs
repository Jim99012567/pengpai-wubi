//! 候选条版面计算（纯逻辑，与绘制后端无关）。
//!
//! `build_frame` 把 [`CandidateBar`] + [`Theme`] + DPI 缩放换算成像素级绘制指令 [`Frame`]：
//! 背景（渐变）、边框/分隔线/光标矩形、翻页三角、以及带位置的文本（序号/候选词/提示/输入串）。
//! 绘制后端（Direct2D 或 GDI 回退）只消费 `Frame`，不参与布局；这样两种后端版式一致，
//! 且版面可在无图形设备时用固定宽度测量器做确定性单测。
//!
//! 几何（96 DPI，来自 `docs/ui-baseline.md` §1.2）：
//! `y=0` 上边框 1px；`1..26` 输入串行（25px）；`y=26` 分隔线 1px；`27..55` 候选行（28px）；
//! `y=55` 下边框 1px；总高 56px。DPI 缩放时按 `round(dp * dpi/96)` 取整，总高与行高
//! 由总高反推，保证各段之和等于总高（150% → 84px：边框 2 + 输入行 38 + 分隔线 1 + 候选行 41 + 边框 2）。

use crate::model::CandidateBar;
use crate::theme::Theme;

/// 文本宽度测量器（D2D 后端用 DirectWrite，GDI 后端/回退用 GDI）。
pub trait Measurer {
    /// 测量整段文本在 `font_px` 像素字号下的宽度（像素，未取整）。
    /// 实现内部按字符是否为 ASCII 分别使用英文字体与中文字体。
    fn width(&mut self, text: &str, font_px: f32) -> f32;
}

/// 实色填充矩形（像素坐标，`x..x+w`、`y..y+h`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub color: u32,
}

/// 翻页箭头三角（指向左或右的实心三角形，占据 `x..x+w`、`y..y+h`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Triangle {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub color: u32,
    pub point_left: bool,
}

impl Triangle {
    /// 三个顶点（相对窗口的像素坐标）。
    pub fn points(&self) -> [(i32, i32); 3] {
        let mid = self.y + self.h / 2;
        if self.point_left {
            [
                (self.x + self.w, self.y),
                (self.x + self.w, self.y + self.h),
                (self.x, mid),
            ]
        } else {
            [
                (self.x, self.y),
                (self.x, self.y + self.h),
                (self.x + self.w, mid),
            ]
        }
    }
}

/// 一段单行文本的绘制指令。`x/y/w/h` 为版面矩形（`w` 含 2px 余量，避免末字被裁）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDraw {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub color: u32,
}

/// 命中区域语义（T2.6 鼠标交互）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    /// 当前页第 `index` 项（0 起，对应当前页显示序号 `index+1`）。
    Item(usize),
    /// 上一页箭头。
    PrevPage,
    /// 下一页箭头。
    NextPage,
    /// 造词面板右上角关闭按钮（其它窗口不使用）。
    Close,
}

/// 鼠标命中矩形（窗口客户区像素坐标，`x..x+w`、`y..y+h`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitArea {
    pub kind: HitKind,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl HitArea {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// 候选窗输入行右上角品牌角标（用户自供 `logo/` 派生；像素坐标，尺寸随 DPI 等比）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrandMark {
    pub x: i32,
    pub y: i32,
    pub size: i32,
}

// 角标边长（96dpi 下 16px；150% 为 24px）；输入行右侧预留「间隔+角标」宽度，
// 避免长输入串压住角标；窗口被 `max_width` 夹取到放不下时省略（不覆盖输入文字）。
const BRAND_MARK_DP: f32 = 16.0;
const BRAND_MARK_GAP_DP: f32 = 4.0;
const BRAND_MARK_RIGHT_DP: f32 = 6.0;

/// 一帧完整绘制指令。
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub width: i32,
    pub height: i32,
    /// 背景纵向渐变顶色。
    pub bg_top: u32,
    /// 背景纵向渐变底色（与顶色相同则为纯色）。
    pub bg_bottom: u32,
    /// 圆角半径（像素；默认皮肤为 0）。
    pub radius: i32,
    /// 本帧实际字号（像素，`font_size * dpi/96`；文本后端按此选字体）。
    pub font_px: f32,
    /// 实色矩形（边框/分隔线/光标），按绘制顺序。
    pub rects: Vec<FillRect>,
    /// 翻页三角（◀ 在前、▶ 在后）。
    pub tris: Vec<Triangle>,
    /// 文本（输入串、序号、候选词、提示），按绘制顺序。
    pub texts: Vec<TextDraw>,
    /// 鼠标命中区域：已排入的候选项（按页序号）+ 可用翻页箭头（禁用的不加入）。
    pub hits: Vec<HitArea>,
    /// 候选窗品牌角标（状态条/造词面板为 `None`）。
    pub brand: Option<BrandMark>,
}

impl Frame {
    /// 窗口客户区坐标 `(x, y)` 的命中目标。
    pub fn hit_test(&self, x: i32, y: i32) -> Option<HitKind> {
        self.hits.iter().find(|h| h.contains(x, y)).map(|h| h.kind)
    }
}

/// 候选项内部几何（未按最大宽度裁剪前）。
struct ItemGeom {
    num: String,
    x_num: i32,
    num_w: i32,
    word: String,
    x_word: i32,
    word_w: i32,
    hint: Option<(String, i32, i32)>,
    x_end: i32,
    num_color: u32,
    text_color: u32,
}

/// 计算候选条版面。`max_width` 为窗口最大宽度（像素；可为 `f32::INFINITY` 表示不限制）。
pub fn build_frame(
    model: &CandidateBar,
    theme: &Theme,
    dpi: u32,
    max_width: f32,
    measurer: &mut dyn Measurer,
) -> Frame {
    let dpi = dpi.clamp(96, 480);
    let s = dpi as f32 / 96.0;
    let px = |dp: f32| -> i32 { (dp * s).round() as i32 };
    let font_px = theme.font_size * s;

    // ---- 纵向结构 ----
    let bw = px(1.0).max(1);
    let div = ((1.0 * s).floor() as i32).max(1);
    let height = px(theme.height).max(bw * 2 + div + 1);
    let input_h = px(theme.input_row_h).max(1);
    let cand_h = (height - bw * 2 - div - input_h).max(1);
    let cand_y = bw + input_h + div;
    // 候选文本的布局框上下各收 2dp（D2D 段落垂直居中按字体的行框而非汉字墨框，
    // 收窄 4dp 后墨框上移 2dp：100% 实测墨迹 y=32..47、150% y=49..71，与 T0.7 基线一致）。
    let cand_text_h = (cand_h - 2 * px(2.0)).max((font_px.round() as i32) + 1);

    // ---- 输入串行 ----
    let x_in = px(theme.pad_left_input);
    let input_w = measurer.width(&model.input, font_px).round() as i32;
    let caret_char = model.caret_char();
    let prefix_w = if caret_char == 0 {
        0
    } else {
        let prefix: String = model.input.chars().take(caret_char).collect();
        measurer.width(&prefix, font_px).round() as i32
    };
    let inset = px(1.0).max(1);
    let caret_w = ((0.75 * s).round() as i32).max(1);
    let caret_x = x_in + prefix_w + if prefix_w > 0 { inset } else { 0 };
    let caret_h = ((font_px * 1.15).round() as i32).min(input_h).max(1);
    let caret_y = bw + (((input_h - caret_h).max(0) as f32) / 2.0).round() as i32;
    let input_extent = input_w.max(prefix_w + if prefix_w > 0 { inset } else { 0 } + caret_w);
    // 品牌角标边长/间隔/右边距（像素）。
    let mark_px = px(BRAND_MARK_DP).max(1);
    let mark_gap = px(BRAND_MARK_GAP_DP);
    let mark_right = px(BRAND_MARK_RIGHT_DP);
    let natural_input = x_in + input_extent + px(theme.pad_right_input) + mark_gap + mark_px;

    // ---- 候选项（先按自然宽度排布）----
    let gap_nw = px(theme.num_word_gap);
    let gap_wh = px(theme.word_hint_gap);
    let gap_item = px(theme.item_gap);
    let x_start = px(theme.pad_left_cand);
    let mut cursor = x_start;
    let mut geoms: Vec<ItemGeom> = Vec::with_capacity(model.items.len());
    for item in &model.items {
        let num = format!("{}.", item.number);
        let num_w = measurer.width(&num, font_px).round() as i32;
        let x_num = cursor;
        let x_word = x_num + num_w + gap_nw;
        let word_w = measurer.width(&item.text, font_px).round() as i32;
        let mut x_end = x_word + word_w;
        let hint = match item.hint.as_deref() {
            Some(h) if !h.is_empty() => {
                let hw = measurer.width(h, font_px).round() as i32;
                let hx = x_end + gap_wh;
                x_end = hx + hw;
                Some((h.to_string(), hx, hw))
            }
            _ => None,
        };
        let num_color = if item.first { theme.first } else { theme.text };
        let text_color = if item.first {
            theme.first
        } else if item.pinyin {
            theme.pinyin
        } else {
            theme.text
        };
        geoms.push(ItemGeom {
            num,
            x_num,
            num_w,
            word: item.text.clone(),
            x_word,
            word_w,
            hint,
            x_end,
            num_color,
            text_color,
        });
        cursor = x_end + gap_item;
    }
    let last_end = if geoms.is_empty() {
        x_start
    } else {
        cursor - gap_item
    };

    // ---- 翻页箭头与窗口宽度 ----
    let aw = px(theme.pager_arrow_w).max(1);
    let ah = px(theme.pager_arrow_h).max(1);
    let pgap = px(theme.pager_gap);
    let pright = px(theme.pager_right);
    let pgap_left = px(theme.pager_gap_left);
    let pager_total = pright + 2 * aw + pgap;
    let natural_cand = last_end + pgap_left + pager_total;
    let natural = natural_input.max(natural_cand);
    let max_w = if max_width.is_finite() {
        max_width.floor().max(1.0) as i32
    } else {
        i32::MAX
    };
    let width = natural.min(max_w).max(1);

    let pager_left_x = (width - pright - 2 * aw - pgap).max(0);
    let pager_right_x = pager_left_x + aw + pgap;
    let arrow_y = cand_y + (cand_h - ah).max(0) / 2;
    let limit = pager_left_x - pgap_left;

    // ---- 生成绘制指令 ----
    let mut rects = Vec::with_capacity(6);
    // 边框四条（同色，直角；radius>0 时后端用圆角路径覆盖）。
    rects.push(FillRect {
        x: 0,
        y: 0,
        w: width,
        h: bw,
        color: theme.border,
    });
    rects.push(FillRect {
        x: 0,
        y: height - bw,
        w: width,
        h: bw,
        color: theme.border,
    });
    rects.push(FillRect {
        x: 0,
        y: 0,
        w: bw,
        h: height,
        color: theme.border,
    });
    rects.push(FillRect {
        x: width - bw,
        y: 0,
        w: bw,
        h: height,
        color: theme.border,
    });
    // 分隔线（内缘之间，不压边框）。
    let div_x = bw;
    let div_w = width - 2 * bw;
    if div_w > 0 {
        rects.push(FillRect {
            x: div_x,
            y: bw + input_h,
            w: div_w,
            h: div,
            color: theme.divider,
        });
    }
    // 输入光标（红色竖线）。
    rects.push(FillRect {
        x: caret_x,
        y: caret_y,
        w: caret_w,
        h: caret_h,
        color: theme.caret,
    });

    let mut texts = Vec::with_capacity(1 + model.items.len() * 3);
    if !model.input.is_empty() {
        texts.push(TextDraw {
            text: model.input.clone(),
            x: x_in,
            y: bw,
            w: input_w.max(1) + 2,
            h: input_h,
            color: theme.text,
        });
    }

    let mut hits: Vec<HitArea> = Vec::new();
    for (idx, g) in geoms.into_iter().enumerate() {
        // 已有候选项排入后遇到超宽项即停止；第一条即使超宽也保留，超宽部分由后端裁剪，
        // 避免极端窄屏（max_width 很小）时候选行完全空白。
        if g.x_end > limit && idx > 0 {
            break;
        }
        // 命中区左右各扩半个项距（相邻项边界相接不重叠），供鼠标点选。
        // L-14：超长首项不得覆盖右侧分页箭头区域（命中/绘制均截至 pager_left_x）。
        let pager_active = model.has_prev || model.has_next;
        let half_gap = gap_item / 2;
        let hx0 = (g.x_num - half_gap).max(bw);
        let right_limit = if pager_active {
            pager_left_x
        } else {
            width - bw
        };
        let hx1 = (g.x_end + half_gap).min(right_limit);
        if hx1 > hx0 {
            hits.push(HitArea {
                kind: HitKind::Item(idx),
                x: hx0,
                y: cand_y,
                w: hx1 - hx0,
                h: cand_h,
            });
        }
        texts.push(TextDraw {
            text: g.num,
            x: g.x_num,
            y: cand_y,
            w: g.num_w.max(1) + 2,
            h: cand_text_h,
            color: g.num_color,
        });
        let text_clip = if pager_active {
            (pager_left_x - g.x_word).max(1)
        } else {
            i32::MAX
        };
        texts.push(TextDraw {
            text: g.word,
            x: g.x_word,
            y: cand_y,
            w: (g.word_w.max(1) + 2).min(text_clip),
            h: cand_text_h,
            color: g.text_color,
        });
        if let Some((h, hx, hw)) = g.hint {
            let hint_clip = if pager_active {
                (pager_left_x - hx).max(1)
            } else {
                i32::MAX
            };
            texts.push(TextDraw {
                text: h,
                x: hx,
                y: cand_y,
                w: (hw.max(1) + 2).min(hint_clip),
                h: cand_text_h,
                color: g.text_color,
            });
        }
    }

    let tris = vec![
        Triangle {
            x: pager_left_x,
            y: arrow_y,
            w: aw,
            h: ah,
            color: if model.has_prev {
                theme.pager_on
            } else {
                theme.pager_off
            },
            point_left: true,
        },
        Triangle {
            x: pager_right_x,
            y: arrow_y,
            w: aw,
            h: ah,
            color: if model.has_next {
                theme.pager_on
            } else {
                theme.pager_off
            },
            point_left: false,
        },
    ];
    // 仅可用箭头可点（禁用箭头由后端画灰，不产生翻页事件）。
    if model.has_prev {
        hits.push(HitArea {
            kind: HitKind::PrevPage,
            x: pager_left_x,
            y: arrow_y,
            w: aw,
            h: ah,
        });
    }
    if model.has_next {
        hits.push(HitArea {
            kind: HitKind::NextPage,
            x: pager_right_x,
            y: arrow_y,
            w: aw,
            h: ah,
        });
    }

    // 输入行右上角品牌角标：仅在窗口宽度容得下（不压输入串/光标、且留在输入行内）时放置。
    let mark_x = width - bw - mark_right - mark_px;
    let mark_y = bw + ((input_h - mark_px).max(0) / 2);
    let brand = if mark_x >= x_in + input_extent + mark_gap
        && mark_y >= bw
        && mark_y + mark_px <= bw + input_h
    {
        Some(BrandMark {
            x: mark_x,
            y: mark_y,
            size: mark_px,
        })
    } else {
        None
    };

    Frame {
        width,
        height,
        bg_top: theme.bg,
        bg_bottom: theme.bg_low,
        radius: (theme.radius * s).round().max(0.0) as i32,
        font_px,
        rects,
        tris,
        texts,
        hits,
        brand,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CandidateItem;

    /// 固定规则测量器：ASCII 0.5em，非 ASCII 1.0em（16px → 8/16，24px → 12/24）。
    struct HalfMeasurer;

    impl Measurer for HalfMeasurer {
        fn width(&mut self, text: &str, font_px: f32) -> f32 {
            text.chars()
                .map(|c| if c.is_ascii() { 0.5 * font_px } else { font_px })
                .sum()
        }
    }

    fn item(number: u32, text: &str, hint: Option<&str>, pinyin: bool) -> CandidateItem {
        CandidateItem {
            number,
            text: text.to_string(),
            hint: hint.map(str::to_string),
            pinyin,
            first: number == 1,
        }
    }

    fn sample_model() -> CandidateBar {
        CandidateBar::new(
            "wqiy",
            vec![
                item(1, "你", None, false),
                item(2, "你或", Some("ak"), false),
                item(3, "你好", Some("(wqvb)"), true),
            ],
            false,
            true,
        )
    }

    #[test]
    fn frame_100pct_exact_geometry() {
        let mut m = HalfMeasurer;
        let theme = Theme::default();
        let frame = build_frame(&sample_model(), &theme, 96, f32::INFINITY, &mut m);
        // 自然宽：最后一项提示结束 265 + 留白 10 + 翻页区 32 = 307。
        assert_eq!(frame.width, 307);
        assert_eq!(frame.height, 56);
        assert_eq!(frame.bg_top, 0xFFFFFF);
        assert_eq!(frame.bg_bottom, 0xFAFCFD);
        assert_eq!(frame.radius, 0);

        // 边框：上/下/左/右 1px。
        assert_eq!(
            &frame.rects[0..4],
            &[
                FillRect {
                    x: 0,
                    y: 0,
                    w: 307,
                    h: 1,
                    color: 0xB5C5D2
                },
                FillRect {
                    x: 0,
                    y: 55,
                    w: 307,
                    h: 1,
                    color: 0xB5C5D2
                },
                FillRect {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 56,
                    color: 0xB5C5D2
                },
                FillRect {
                    x: 306,
                    y: 0,
                    w: 1,
                    h: 56,
                    color: 0xB5C5D2
                },
            ]
        );
        // 分隔线 y=26、内缘 x=1..306 → w=305。
        assert_eq!(
            frame.rects[4],
            FillRect {
                x: 1,
                y: 26,
                w: 305,
                h: 1,
                color: 0xD8D8D8
            }
        );
        // 光标：x=12+32+1=45，y=5（(25-18)/2 四舍五入 4 + 边框 1），高 18，宽 1，纯红。
        assert_eq!(
            frame.rects[5],
            FillRect {
                x: 45,
                y: 5,
                w: 1,
                h: 18,
                color: 0xFF0000
            }
        );
        assert_eq!(frame.rects.len(), 6);

        // 翻页箭头：左 275..(307-32)，右 288..；y=27+(28-11)/2=35。
        assert_eq!(
            frame.tris,
            vec![
                Triangle {
                    x: 275,
                    y: 35,
                    w: 9,
                    h: 11,
                    color: 0xDBE4EB,
                    point_left: true
                },
                Triangle {
                    x: 288,
                    y: 35,
                    w: 9,
                    h: 11,
                    color: 0x4A5061,
                    point_left: false
                },
            ]
        );
        assert_eq!(frame.tris[0].points(), [(284, 35), (284, 46), (275, 40)]);
        assert_eq!(frame.tris[1].points(), [(288, 35), (288, 46), (297, 40)]);

        // 文本顺序：输入串、1. 你、2. 你或 ak、3. 你好 (wqvb)。
        let got: Vec<(&str, i32, i32, i32, i32, u32)> = frame
            .texts
            .iter()
            .map(|t| (t.text.as_str(), t.x, t.y, t.w, t.h, t.color))
            .collect();
        assert_eq!(
            got,
            vec![
                ("wqiy", 12, 1, 34, 25, 0x4A5061),
                ("1.", 13, 27, 18, 24, 0xFF0000),
                ("你", 35, 27, 18, 24, 0xFF0000),
                ("2.", 67, 27, 18, 24, 0x4A5061),
                ("你或", 89, 27, 34, 24, 0x4A5061),
                ("ak", 126, 27, 18, 24, 0x4A5061),
                ("3.", 158, 27, 18, 24, 0x4A5061),
                ("你好", 180, 27, 34, 24, 0x0562B9),
                ("(wqvb)", 217, 27, 50, 24, 0x0562B9),
            ]
        );
    }

    #[test]
    fn frame_150pct_scaling() {
        let mut m = HalfMeasurer;
        let frame = build_frame(
            &sample_model(),
            &Theme::default(),
            144,
            f32::INFINITY,
            &mut m,
        );
        // 150%：总高 84 = 边框 2 + 输入 38 + 分隔 1 + 候选 41 + 边框 2。
        assert_eq!(frame.height, 84);
        assert_eq!(frame.width, 463);
        assert_eq!(
            frame.rects[0],
            FillRect {
                x: 0,
                y: 0,
                w: 463,
                h: 2,
                color: 0xB5C5D2
            }
        );
        assert_eq!(
            frame.rects[1],
            FillRect {
                x: 0,
                y: 82,
                w: 463,
                h: 2,
                color: 0xB5C5D2
            }
        );
        assert_eq!(
            frame.rects[2],
            FillRect {
                x: 0,
                y: 0,
                w: 2,
                h: 84,
                color: 0xB5C5D2
            }
        );
        assert_eq!(
            frame.rects[3],
            FillRect {
                x: 461,
                y: 0,
                w: 2,
                h: 84,
                color: 0xB5C5D2
            }
        );
        // 分隔线 y=2+38=40，1px；光标 x=18+48+2=68，y=2+5=7，h=28。
        assert_eq!(
            frame.rects[4],
            FillRect {
                x: 2,
                y: 40,
                w: 459,
                h: 1,
                color: 0xD8D8D8
            }
        );
        assert_eq!(
            frame.rects[5],
            FillRect {
                x: 68,
                y: 7,
                w: 1,
                h: 28,
                color: 0xFF0000
            }
        );
        // 箭头：y=41+(41-17)/2=53；x = 463-15-28-6=414 与 434。
        assert_eq!(
            frame.tris,
            vec![
                Triangle {
                    x: 414,
                    y: 53,
                    w: 14,
                    h: 17,
                    color: 0xDBE4EB,
                    point_left: true
                },
                Triangle {
                    x: 434,
                    y: 53,
                    w: 14,
                    h: 17,
                    color: 0x4A5061,
                    point_left: false
                },
            ]
        );
        let got: Vec<(&str, i32, i32, i32)> = frame
            .texts
            .iter()
            .map(|t| (t.text.as_str(), t.x, t.y, t.h))
            .collect();
        assert_eq!(
            got,
            vec![
                ("wqiy", 18, 2, 38),
                ("1.", 20, 41, 35),
                ("你", 53, 41, 35),
                ("2.", 101, 41, 35),
                ("你或", 134, 41, 35),
                ("ak", 190, 41, 35),
                ("3.", 238, 41, 35),
                ("你好", 271, 41, 35),
                ("(wqvb)", 327, 41, 35),
            ]
        );
    }

    #[test]
    fn frame_200pct_border_and_divider() {
        let mut m = HalfMeasurer;
        let frame = build_frame(
            &sample_model(),
            &Theme::default(),
            192,
            f32::INFINITY,
            &mut m,
        );
        assert_eq!(frame.height, 112);
        assert_eq!(frame.rects[0].h, 2); // 边框 round(2)=2
        assert_eq!(frame.rects[4].h, 2); // 分隔线 floor(2)=2
        assert_eq!(frame.rects[4].y, 2 + 50);
        assert_eq!(frame.height, 2 + 50 + 2 + 56 + 2);
    }

    #[test]
    fn pager_colors_follow_prev_next() {
        let mut m = HalfMeasurer;
        let theme = Theme::default();
        let mut model = sample_model();
        model.has_prev = true;
        model.has_next = false;
        let f = build_frame(&model, &theme, 96, f32::INFINITY, &mut m);
        assert_eq!(f.tris[0].color, 0x4A5061);
        assert_eq!(f.tris[1].color, 0xDBE4EB);
        model.has_prev = false;
        model.has_next = false;
        let f = build_frame(&model, &theme, 96, f32::INFINITY, &mut m);
        assert_eq!(f.tris[0].color, 0xDBE4EB);
        assert_eq!(f.tris[1].color, 0xDBE4EB);
    }

    #[test]
    fn max_width_clamps_and_drops_overflowing_items() {
        let mut m = HalfMeasurer;
        let frame = build_frame(&sample_model(), &Theme::default(), 96, 200.0, &mut m);
        assert_eq!(frame.width, 200);
        // 翻页区从右缘起占 32px：左箭头 x=168，内容上限 158。
        assert_eq!(frame.tris[0].x, 168);
        let texts: Vec<&str> = frame.texts.iter().map(|t| t.text.as_str()).collect();
        // 第 1 项（结束 51）与第 2 项（结束 142）保留，第 3 项结束 265 超限丢弃。
        assert_eq!(texts, vec!["wqiy", "1.", "你", "2.", "你或", "ak"]);
    }

    #[test]
    fn long_input_widens_window() {
        let mut m = HalfMeasurer;
        let model = CandidateBar::new("nihao", vec![item(1, "你", None, false)], false, false);
        // 输入自然宽：12 + max(40, 40+1+1) + 12 = 66；候选自然宽：13+16+6+16 + 10 + 32 = 93。
        let f = build_frame(&model, &Theme::default(), 96, f32::INFINITY, &mut m);
        assert_eq!(f.width, 93);
        let model2 = CandidateBar::new(
            "woshiyigechangshuru",
            vec![item(1, "你", None, false)],
            false,
            false,
        );
        // 19 个 ASCII 字符 → 152px：12 + (152+1+1) + 12 + 角标间隔4 + 角标16 = 198 > 93。
        let f2 = build_frame(&model2, &Theme::default(), 96, f32::INFINITY, &mut m);
        assert_eq!(f2.width, 12 + 19 * 8 + 1 + 1 + 12 + 4 + 16);
        // 长输入串与角标不重叠：角标位于输入文字（含光标）之后、右边框内。
        let mark = f2.brand.expect("角标应放置");
        assert_eq!((mark.x, mark.y, mark.size), (198 - 1 - 6 - 16, 5, 16));
        assert!(mark.x >= 12 + 19 * 8 + 1 + 1 + 4);
    }

    #[test]
    fn brand_mark_geometry_scales_and_omits_when_clamped() {
        let mut m = HalfMeasurer;
        let theme = Theme::default();
        let f = build_frame(&sample_model(), &theme, 96, f32::INFINITY, &mut m);
        let mark = f.brand.expect("默认候选窗应有品牌角标");
        // 100%：16px 角标在输入行（y=1..25 内）右上角，距右缘 1 边框 + 6 间隔。
        assert_eq!((mark.x, mark.y, mark.size), (307 - 1 - 6 - 16, 5, 16));
        assert!(mark.y >= 1 && mark.y + mark.size <= 1 + 25);
        // 150%：等比 24px（1.5×16），右边距/纵向居中同步缩放。
        let f150 = build_frame(&sample_model(), &theme, 144, f32::INFINITY, &mut m);
        let m150 = f150.brand.expect("150% 角标");
        assert_eq!(m150.size, 24);
        assert_eq!((m150.x, m150.y), (463 - 2 - 9 - 24, 2 + (38 - 24) / 2));
        // 被 max_width 夹取到连输入串+角标都放不下时省略角标（不覆盖文字）。
        let narrow = build_frame(&sample_model(), &theme, 96, 40.0, &mut m);
        assert_eq!(narrow.width, 40);
        assert!(narrow.brand.is_none());
    }

    #[test]
    fn mid_string_caret_positions_after_prefix() {
        let mut m = HalfMeasurer;
        let mut model = sample_model();
        model.input = "ni'hao".to_string();
        model.caret = 2;
        let f = build_frame(&model, &Theme::default(), 96, f32::INFINITY, &mut m);
        // 前缀 "ni" 宽 16 → 光标 x=12+16+1=29；输入文本仍按完整串测宽 48。
        assert_eq!(f.rects[5].x, 29);
        assert_eq!(f.texts[0].text, "ni'hao");
        assert_eq!(f.texts[0].x, 12);
    }

    #[test]
    fn empty_candidates_still_render_input_and_pager() {
        let mut m = HalfMeasurer;
        let model = CandidateBar::new("a", Vec::new(), false, false);
        let f = build_frame(&model, &Theme::default(), 96, f32::INFINITY, &mut m);
        // 候选自然宽：x_start 13 + 留白 10 + 翻页区 32 = 55；输入自然宽：12+max(8,10)+12=34。
        assert_eq!(f.width, 55);
        assert_eq!(f.height, 56);
        assert_eq!(f.texts.len(), 1);
        assert_eq!(f.texts[0].text, "a");
        assert!(f.tris.iter().all(|t| t.color == 0xDBE4EB));
        assert!(f.rects.iter().all(|r| r.x >= 0 && r.y >= 0));
        assert!(f
            .rects
            .iter()
            .all(|r| r.x + r.w <= f.width && r.y + r.h <= f.height));
    }

    #[test]
    fn alternating_ascii_cjk_measured_per_char() {
        let mut m = HalfMeasurer;
        // "a你b": 8 + 16 + 8 = 32。
        assert_eq!(m.width("a你b", 16.0), 32.0);
    }

    #[test]
    fn hit_areas_cover_placed_items_and_enabled_pager() {
        let mut m = HalfMeasurer;
        let theme = Theme::default();
        let model = sample_model(); // 3 项，has_next=true，has_prev=false
        let f = build_frame(&model, &theme, 96, f32::INFINITY, &mut m);
        let kinds: Vec<HitKind> = f.hits.iter().map(|h| h.kind).collect();
        assert_eq!(
            kinds,
            vec![
                HitKind::Item(0),
                HitKind::Item(1),
                HitKind::Item(2),
                HitKind::NextPage
            ]
        );
        // item0：x_num 13 − 项距一半 8 = 5；x_end 51 + 8 = 59 → 宽 54。
        let i0 = f.hits[0];
        assert_eq!((i0.x, i0.y, i0.w, i0.h), (5, 27, 54, 28));
        assert_eq!(f.hit_test(13, 35), Some(HitKind::Item(0)));
        assert_eq!(f.hit_test(58, 40), Some(HitKind::Item(0)));
        assert_eq!(f.hit_test(59, 40), Some(HitKind::Item(1)));
        assert_eq!(f.hit_test(159, 35), Some(HitKind::Item(2)));
        // 右箭头 288..297 × 35..46 命中；左箭头禁用不在 hits 中。
        assert_eq!(f.hit_test(292, 40), Some(HitKind::NextPage));
        assert_eq!(f.hit_test(276, 40), None);
        // 候选行之外（分隔线/输入行）不命中。
        assert_eq!(f.hit_test(20, 20), None);

        let mut model2 = sample_model();
        model2.has_prev = true;
        let f2 = build_frame(&model2, &theme, 96, f32::INFINITY, &mut m);
        assert_eq!(f2.hit_test(278, 40), Some(HitKind::PrevPage));

        // 150%：命中区随缩放（item0 x0=20-12=8，x1=77+12=89，y=41，h=41）。
        let f3 = build_frame(&model, &theme, 144, f32::INFINITY, &mut m);
        let i0_150 = f3.hits[0];
        assert_eq!((i0_150.x, i0_150.y, i0_150.w, i0_150.h), (8, 41, 81, 41));
        assert_eq!(f3.hit_test(90, 50), Some(HitKind::Item(1)));

        // 超宽被夹取丢弃的项无命中区。
        let f4 = build_frame(&model, &theme, 96, 200.0, &mut m);
        let kinds4: Vec<HitKind> = f4.hits.iter().map(|h| h.kind).collect();
        assert_eq!(
            kinds4,
            vec![HitKind::Item(0), HitKind::Item(1), HitKind::NextPage]
        );
        assert_eq!(f4.hit_test(170, 40), None);
    }
}
