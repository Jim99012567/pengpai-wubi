//! 候选窗定位（T2.6）：光标矩形下方优先、越界翻转上方、夹到显示器工作区；多屏/DPI 查询。
//!
//! `place_popup` 为纯函数（可单测）；`work_area_for_rect`/`dpi_for_rect` 通过
//! `MonitorFromRect`（`MONITOR_DEFAULTTONEAREST`）取锚点所在显示器的工作区与有效 DPI。

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

/// 计算候选窗左上角位置（物理像素，屏幕坐标）。
///
/// - `anchor`：光标矩形（TSF `GetTextExt` 或 `GetGUIThreadInfo` 的 `rcCaret`）。
/// - `size`：候选窗像素尺寸。
/// - `work`：所在显示器工作区（不含任务栏）。
/// - `gap`：候选窗与光标矩形的垂直间距。
///
/// 规则：默认贴锚点下沿（`anchor.bottom + gap`）左对齐；下方放不下则翻到锚点上方
/// （`anchor.top - gap - h`）；两者都放不下取下方并夹入工作区；水平/垂直最终夹到工作区内
/// （窗口比工作区还大时贴工作区左上）。
pub fn place_popup(anchor: RECT, size: (i32, i32), work: RECT, gap: i32) -> (i32, i32) {
    let w = size.0.max(1);
    let h = size.1.max(1);
    let gap = gap.max(0);
    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    let x = anchor.left.clamp(work.left, max_x);
    let below = anchor.bottom + gap;
    let above = anchor.top - gap - h;
    let y_pref = if below + h <= work.bottom {
        below
    } else if above >= work.top {
        above
    } else {
        below
    };
    let y = y_pref.clamp(work.top, max_y);
    (x, y)
}

/// 状态条逻辑坐标（96 DPI 基准）→ 物理像素左上角（屏幕坐标），夹回工作区。
///
/// 坐标语义（开发文档 §7.2）：
/// - `None`：默认停靠工作区右下角（窗口右/下缘贴工作区右/下缘）；
/// - 非负值：窗口左/上缘相对工作区左/上缘的偏移（× `dpi/96`）；
/// - 负值：窗口左/上缘相对工作区右/下缘的位置（即 `工作区右缘 + 偏移`，如 `-158` 表示贴右缘）；
/// - 结果夹到工作区内（窗口比工作区大时贴左上）。
pub fn status_position(
    cfg_x: Option<i32>,
    cfg_y: Option<i32>,
    size: (i32, i32),
    work: RECT,
    dpi: u32,
) -> (i32, i32) {
    let s = dpi.clamp(96, 480) as f32 / 96.0;
    let w = size.0.max(1);
    let h = size.1.max(1);
    let lp = |v: i32| -> i32 { (v as f32 * s).round() as i32 };
    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    let x = match cfg_x {
        None => work.right - w,
        Some(v) if v >= 0 => work.left + lp(v),
        Some(v) => work.right + lp(v),
    };
    let y = match cfg_y {
        None => work.bottom - h,
        Some(v) if v >= 0 => work.top + lp(v),
        Some(v) => work.bottom + lp(v),
    };
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

/// 物理像素左上角 → 状态条配置逻辑坐标（96 DPI 基准）：
/// 窗口中心在工作区左/上半区用非负偏移（相对左/上缘），否则用负值（相对右/下缘）。
pub fn status_config_pos(
    left: i32,
    top: i32,
    size: (i32, i32),
    work: RECT,
    dpi: u32,
) -> (i32, i32) {
    let s = dpi.clamp(96, 480) as f32 / 96.0;
    let w = size.0.max(1);
    let h = size.1.max(1);
    let conv = |pos: i32, start: i32, end: i32, len: i32| -> i32 {
        let center = pos + len / 2;
        if center <= (start + end) / 2 {
            ((pos - start) as f32 / s).round() as i32
        } else {
            ((pos - end) as f32 / s).round() as i32
        }
    };
    (
        conv(left, work.left, work.right, w),
        conv(top, work.top, work.bottom, h),
    )
}

/// 固定位置候选窗左上角（配置 `candidate.x/y` 为 96 DPI 逻辑屏幕坐标，允许负坐标多屏）；
/// 两者都非空才生效；按当前 DPI 换算为物理像素并夹到所在显示器工作区。
pub fn pinned_popup_position(
    cfg_x: Option<i32>,
    cfg_y: Option<i32>,
    size: (i32, i32),
    dpi: u32,
) -> Option<(i32, i32)> {
    let (Some(lx), Some(ly)) = (cfg_x, cfg_y) else {
        return None;
    };
    let s = dpi.clamp(96, 480) as f32 / 96.0;
    let w = size.0.max(1);
    let h = size.1.max(1);
    let x = (lx as f32 * s).round() as i32;
    let y = (ly as f32 * s).round() as i32;
    let rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    let work = work_area_for_rect(rect);
    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    Some((x.clamp(work.left, max_x), y.clamp(work.top, max_y)))
}

/// 候选窗拖拽结束：物理像素左上角 → 96 DPI 逻辑屏幕坐标（供 `candidate.x/y` 写回）。
pub fn popup_config_pos(left: i32, top: i32, dpi: u32) -> (i32, i32) {
    let s = dpi.clamp(96, 480) as f32 / 96.0;
    (
        (left as f32 / s).round() as i32,
        (top as f32 / s).round() as i32,
    )
}

/// 锚点矩形所在显示器的**工作区**（`rcWork`）；查询失败回退主屏 `0,0..SM_CXSCREEN×SM_CYSCREEN`。
pub fn work_area_for_rect(rc: RECT) -> RECT {
    unsafe {
        let hmon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        if !hmon.0.is_null() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                return mi.rcWork;
            }
        }
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

/// 锚点矩形所在显示器的有效 DPI（`GetDpiForMonitor(MDT_EFFECTIVE_DPI)`）；失败回退 96。
pub fn dpi_for_rect(rc: RECT) -> u32 {
    unsafe {
        let hmon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        if !hmon.0.is_null() {
            let mut dx = 0u32;
            let mut dy = 0u32;
            if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 48 {
                return dx.clamp(96, 480);
            }
        }
    }
    96
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn below_preferred_when_fits() {
        let work = rc(0, 0, 1920, 1040);
        let anchor = rc(100, 100, 118, 118);
        assert_eq!(place_popup(anchor, (300, 56), work, 2), (100, 120));
    }

    #[test]
    fn flips_above_near_bottom() {
        let work = rc(0, 0, 1920, 1040);
        let anchor = rc(100, 1000, 118, 1020);
        // 下方 1022+56=1078 越界 → 上方 1000-2-56=942。
        assert_eq!(place_popup(anchor, (300, 56), work, 2), (100, 942));
    }

    #[test]
    fn clamps_horizontally_to_work_area() {
        let work = rc(0, 0, 1920, 1040);
        let anchor = rc(1800, 100, 1820, 118);
        assert_eq!(place_popup(anchor, (300, 56), work, 2), (1620, 120));
        let anchor_neg = rc(-50, 100, -30, 118);
        assert_eq!(place_popup(anchor_neg, (300, 56), work, 2), (0, 120));
    }

    #[test]
    fn clamps_vertically_when_neither_side_fits() {
        // 工作区高 60、窗高 56：锚点 20..40，下方 42+56=98 越界且上方 -38 越界 → 取下方夹入。
        let work = rc(0, 0, 400, 60);
        let anchor = rc(10, 20, 30, 40);
        assert_eq!(place_popup(anchor, (200, 56), work, 2), (10, 4));
        // 窗口比工作区还大：贴工作区左上。
        let tiny = rc(100, 100, 220, 140);
        assert_eq!(place_popup(anchor, (200, 56), tiny, 2), (100, 100));
        // 刚好放下：below + h == bottom 仍在下方。
        let work2 = rc(0, 0, 400, 100);
        let anchor2 = rc(10, 40, 30, 42);
        assert_eq!(place_popup(anchor2, (200, 56), work2, 2), (10, 44));
    }

    #[test]
    fn respects_second_monitor_work_area() {
        let work2 = rc(1920, 0, 3840, 1080);
        let anchor = rc(2500, 1030, 2518, 1048);
        // 下方 1050+56=1106 越界，上方 1030-2-56=972；x 不越界。
        assert_eq!(place_popup(anchor, (300, 56), work2, 2), (2500, 972));
    }

    #[test]
    fn status_default_docks_bottom_right() {
        let work = rc(0, 0, 1920, 1152);
        assert_eq!(
            status_position(None, None, (158, 24), work, 96),
            (1920 - 158, 1152 - 24)
        );
        // 150%：窗口 237×36 贴工作区右下。
        assert_eq!(
            status_position(None, None, (237, 36), work, 144),
            (1920 - 237, 1152 - 36)
        );
        // 第二显示器工作区（1920..3840）。
        let work2 = rc(1920, 0, 3840, 1080);
        assert_eq!(
            status_position(None, None, (158, 24), work2, 96),
            (3840 - 158, 1080 - 24)
        );
    }

    #[test]
    fn status_positive_and_negative_coordinates() {
        let work = rc(0, 0, 1920, 1152);
        // 非负：相对工作区左上。
        assert_eq!(
            status_position(Some(10), Some(20), (158, 24), work, 96),
            (10, 20)
        );
        // 150%：逻辑偏移 10/20 → 物理 15/30。
        assert_eq!(
            status_position(Some(10), Some(20), (237, 36), work, 144),
            (15, 30)
        );
        // 负值：相对工作区右/下缘（窗口左缘 = 右缘 + 偏移）。
        assert_eq!(
            status_position(Some(-158), Some(-24), (158, 24), work, 96),
            (1920 - 158, 1152 - 24)
        );
        assert_eq!(
            status_position(Some(-220), Some(-50), (158, 24), work, 96),
            (1920 - 220, 1152 - 50)
        );
        // 负值超出左缘（窗口会越过工作区右缘）→ 夹到右缘内。
        assert_eq!(
            status_position(Some(-50), Some(-50), (158, 24), work, 96),
            (1920 - 158, 1152 - 50)
        );
        // 带偏移工作区（第二屏）负值相对其右缘。
        let work2 = rc(1920, 0, 3840, 1080);
        assert_eq!(
            status_position(Some(-158), Some(-24), (158, 24), work2, 96),
            (3840 - 158, 1080 - 24)
        );
    }

    #[test]
    fn status_position_clamps_into_work_area() {
        let work = rc(0, 0, 1920, 1152);
        // 越界正值夹到右/下缘。
        assert_eq!(
            status_position(Some(9000), Some(9000), (158, 24), work, 96),
            (1920 - 158, 1152 - 24)
        );
        // 越界负值（窗口跑到工作区左上之外）夹到左上。
        assert_eq!(
            status_position(Some(-5000), Some(-5000), (158, 24), work, 96),
            (0, 0)
        );
        // 窗口比工作区还大：贴左上。
        let tiny = rc(100, 100, 220, 116);
        assert_eq!(
            status_position(Some(50), Some(5), (158, 24), tiny, 96),
            (100, 100)
        );
    }

    #[test]
    fn status_config_pos_roundtrip() {
        let work = rc(0, 0, 1920, 1152);
        let size = (158, 24);
        // 默认停靠右下 → 负值编码。
        let (x, y) = status_config_pos(1920 - 158, 1152 - 24, size, work, 96);
        assert_eq!((x, y), (-158, -24));
        assert_eq!(
            status_position(Some(x), Some(y), size, work, 96),
            (1920 - 158, 1152 - 24)
        );
        // 左上区域 → 非负编码。
        let (x, y) = status_config_pos(10, 20, size, work, 96);
        assert_eq!((x, y), (10, 20));
        assert_eq!(status_position(Some(x), Some(y), size, work, 96), (10, 20));
        // 中间偏右位置：编码为负值且往返误差 ≤ 1px。
        let left = 1500;
        let top = 600;
        let (x, y) = status_config_pos(left, top, size, work, 96);
        assert!(x < 0 && y < 0, "x={x} y={y}");
        assert_eq!(
            status_position(Some(x), Some(y), size, work, 96),
            (left, top)
        );
        // 150% DPI 往返（物理 237×36）。
        let size150 = (237, 36);
        let left150 = 1920 - 237 - 30; // 120 物理像素 ≈ 80 逻辑偏移
        let (x, y) = status_config_pos(left150, 1080, size150, work, 144);
        let (dx, dy) = (x, y);
        let (rx, ry) = status_position(Some(dx), Some(dy), size150, work, 144);
        assert!((rx - left150).abs() <= 1, "rx={rx} want {left150}");
        assert!((ry - 1080).abs() <= 1, "ry={ry}");
    }

    #[test]
    fn pinned_popup_position_and_roundtrip() {
        // 以实际主屏工作区取一个能容纳窗口的中心点，避免依赖 CI 屏幕分辨率。
        let work = work_area_for_rect(rc(0, 0, 1, 1));
        let avail_w = (work.right - work.left).max(1);
        let avail_h = (work.bottom - work.top).max(1);
        let place_in_work = |w: i32, h: i32| -> (i32, i32) {
            (
                work.left + ((avail_w - w) / 2).max(0),
                work.top + ((avail_h - h) / 2).max(0),
            )
        };
        // 96 DPI：直接使用逻辑坐标；工作区内往返不变。
        let (x, y) = place_in_work(300, 56);
        let (lx, ly) = popup_config_pos(x, y, 96);
        assert_eq!((lx, ly), (x, y));
        assert_eq!(
            pinned_popup_position(Some(lx), Some(ly), (300, 56), 96),
            Some((x, y))
        );
        // 缺任一坐标 → 未固定。
        assert_eq!(pinned_popup_position(Some(lx), None, (300, 56), 96), None);
        // 150%：逻辑坐标 ×1.5；工作区内往返误差 ≤1px。
        let (px, py) = place_in_work(450, 84);
        let (lx, ly) = popup_config_pos(px, py, 144);
        let got = pinned_popup_position(Some(lx), Some(ly), (450, 84), 144).unwrap();
        assert!((got.0 - px).abs() <= 1, "got={got:?} want=({px},{py})");
        assert!((got.1 - py).abs() <= 1, "got={got:?} want=({px},{py})");
        // 纯缩放换算样例（不经过工作区夹取）。
        let (lx, ly) = popup_config_pos(900, 450, 144);
        assert_eq!((lx, ly), (600, 300));
        // 越界（极值）→ 夹回工作区。
        let got = pinned_popup_position(Some(99999), Some(99999), (300, 56), 96).unwrap();
        assert!(
            got.0 >= work.left && got.0 + 300 <= work.right,
            "got={got:?} work={work:?}"
        );
        assert!(
            got.1 >= work.top && got.1 + 56 <= work.bottom,
            "got={got:?} work={work:?}"
        );
    }

    #[test]
    fn work_area_and_dpi_queries_return_sane_values() {
        let probe = rc(100, 100, 118, 118);
        let work = work_area_for_rect(probe);
        assert!(work.right - work.left >= 640, "work={work:?}");
        assert!(work.bottom - work.top >= 480, "work={work:?}");
        assert!(work.left <= 100 && work.right > 100);
        let dpi = dpi_for_rect(probe);
        assert!((96..=480).contains(&dpi), "dpi={dpi}");
    }
}
