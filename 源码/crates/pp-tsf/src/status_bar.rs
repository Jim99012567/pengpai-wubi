//! T2.7 状态条控制器（`pp-tsf` 侧，每个 `TextService` 实例一份窗口）。
//!
//! - 窗口：`pp_ui::StatusWindow`（`PengPaiStatusWnd`，无激活分层、不抢焦点）；懒创建——
//!   仅当 `config.statusbar.show=true` 时创建并显示；`Deactivate` 销毁。
//! - 模型：`State.modes`（中/英、全/半、标点）→ `StatusModel`；任一来源（键盘、语言栏、
//!   状态条按钮、compartment 外部变化）改变模式后由 [`refresh_statusbar`] 刷新全部 UI。
//! - 交互：`Click(Mode/FullWidth/Punct)` 走与键盘相同的引擎事件路径
//!   （`toggle_input_mode` → `EngineInputEvent::Toggle*` → 写回 compartment）；`Click(Settings)`
//!   启动 `PengPaiSettings.exe --page=settings`；`DragTo/DragEnd` 实时移动窗口并在松手后把
//!   坐标换算为 96 DPI 逻辑坐标写回 `statusbar.x/y`；`ContextMenu` 弹出与语言栏相同的菜单。
//! - 位置：默认工作区右下角；`statusbar.x/y` 语义见 `pp_ui::status_position`
//!   （非负相对工作区左上、负值相对右/下缘，夹回工作区）；DPI 随主屏有效 DPI。

use crate::text_service::State;
use crate::trace;
use pp_core::InputEvent;
use pp_ui::{
    dpi_for_rect, status_config_pos, status_position, work_area_for_rect, StatusButton,
    StatusEvent, StatusModel, StatusWindow, Theme,
};
use std::rc::Rc;
use windows::Win32::Foundation::RECT;

/// 每个 `TextService` 实例的状态条窗口与事件回调。
pub(crate) struct StatusUi {
    pub(crate) window: StatusWindow,
}

fn model_for(st: &State) -> StatusModel {
    let m = st.modes();
    StatusModel {
        chinese: m.chinese,
        full_width: m.full_width,
        chinese_punct: m.chinese_punct,
    }
}

fn create_status_ui(st: &Rc<State>) -> Option<StatusUi> {
    let theme = {
        let cfg = st.config.borrow();
        Theme::from_config(cfg.config())
    };
    let mut window = match StatusWindow::new(theme) {
        Ok(w) => w,
        Err(e) => {
            trace::trace!("status create failed svc={} err={e}", st.svc_id);
            return None;
        }
    };
    let weak = Rc::downgrade(st);
    window.set_event_handler(Some(Rc::new(move |ev| {
        if let Some(st) = weak.upgrade() {
            on_status_event(&st, ev);
        }
    })));
    Some(StatusUi { window })
}

/// `Deactivate`：销毁窗口（下次激活重建）。
pub(crate) fn drop_status_ui(st: &State) {
    let taken = st.status_ui.borrow_mut().take();
    if taken.is_some() {
        trace::trace!("status destroy svc={}", st.svc_id);
    }
}

/// 状态条当前是否可见（语言栏菜单勾选态/测试用）。
pub(crate) fn status_visible(st: &State) -> bool {
    st.status_ui
        .borrow()
        .as_ref()
        .map(|u| u.window.is_visible())
        .unwrap_or(false)
}

/// 按当前配置与模式刷新状态条：显隐、模型（变化才重绘）、主题、DPI、位置。
///
/// 调用时机：`Activate`、模式变化（`calc_event`/compartment `OnChange`）、配置重载、
/// 状态条菜单/快捷键切换显隐、拖动结束。
pub(crate) fn refresh_statusbar(st: &State) {
    let (want_show, cfg_x, cfg_y, theme) = {
        let cfg = st.config.borrow();
        let c = cfg.config();
        (
            c.statusbar.show,
            c.statusbar.x,
            c.statusbar.y,
            Theme::from_config(c),
        )
    };
    let model = model_for(st);
    let Some(st_rc) = st.weak().upgrade() else {
        return;
    };
    let mut slot = st.status_ui.borrow_mut();
    if !want_show {
        if let Some(ui) = slot.as_mut() {
            if ui.window.is_visible() {
                ui.window.hide();
                trace::trace!("status hide svc={} reason=config-hidden", st.svc_id);
            }
        }
        return;
    }
    if slot.is_none() {
        match create_status_ui(&st_rc) {
            Some(ui) => {
                trace::trace!("status create svc={}", st.svc_id);
                *slot = Some(ui);
            }
            None => return,
        }
    }
    let ui = slot.as_mut().expect("status ui just created");
    for ev in ui.window.pump_pending() {
        match ev {
            StatusEvent::DpiChanged(d) => {
                trace::trace!("status dpi svc={} dpi={d}", st.svc_id);
            }
            StatusEvent::DisplayChanged => {
                trace::trace!("status display-change svc={}", st.svc_id);
            }
            _ => {}
        }
    }
    let _ = ui.window.set_theme(theme);
    if let Ok(changed) = ui.window.set_model(&model) {
        if changed {
            trace::trace!(
                "status model svc={} chinese={} full={} punct={} size={}x{}",
                st.svc_id,
                u8::from(model.chinese),
                u8::from(model.full_width),
                u8::from(model.chinese_punct),
                ui.window.size().0,
                ui.window.size().1
            );
        }
    }
    // 主屏工作区/有效 DPI（负值与默认停靠均相对主屏工作区；见开发文档 §7.2）。
    let probe = RECT {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    };
    let work = work_area_for_rect(probe);
    let dpi = dpi_for_rect(probe);
    let _ = ui.window.set_dpi(dpi);
    let size = ui.window.size();
    let (x, y) = status_position(cfg_x, cfg_y, size, work, ui.window.dpi());
    let was_visible = ui.window.is_visible();
    let before_pos = ui.window.position();
    if let Err(e) = ui.window.show_at(x, y) {
        trace::trace!("status show failed svc={} err={e}", st.svc_id);
        return;
    }
    if !was_visible {
        trace::trace!(
            "status show svc={} pos=({x},{y}) size={}x{} dpi={} cfg=({cfg_x:?},{cfg_y:?})",
            st.svc_id,
            size.0,
            size.1,
            ui.window.dpi()
        );
    } else if before_pos != (x, y) {
        trace::trace!(
            "status move svc={} pos=({x},{y}) size={}x{} dpi={}",
            st.svc_id,
            size.0,
            size.1,
            ui.window.dpi()
        );
    }
}

/// 切换状态栏显隐并持久化 `statusbar.show`。
pub(crate) fn toggle_statusbar(st: &State) {
    let cur = st.config.borrow().config().statusbar.show;
    set_statusbar_show(st, !cur);
}

/// 设置状态栏显隐（写回 `config.ini` 并立即刷新窗口）。
pub(crate) fn set_statusbar_show(st: &State, show: bool) {
    let saved = st.config.borrow_mut().save_status_show(show);
    trace::trace!(
        "status toggle show={} saved={} svc={}",
        u8::from(show),
        u8::from(saved.is_ok()),
        st.svc_id
    );
    refresh_statusbar(st);
}

/// 状态条窗口事件（窗口过程内同步回调；此处不长期持有 `status_ui` 借用）。
fn on_status_event(st: &Rc<State>, ev: StatusEvent) {
    match ev {
        StatusEvent::Click(btn) => {
            trace::trace!("status click svc={} button={}", st.svc_id, btn.label());
            match btn {
                StatusButton::Mode => {
                    crate::text_service::toggle_input_mode(
                        st,
                        InputEvent::ToggleChinese,
                        "StatusClick",
                    );
                }
                StatusButton::FullWidth => {
                    crate::text_service::toggle_input_mode(
                        st,
                        InputEvent::ToggleFullWidth,
                        "StatusClick",
                    );
                }
                StatusButton::Punct => {
                    crate::text_service::toggle_input_mode(
                        st,
                        InputEvent::TogglePunct,
                        "StatusClick",
                    );
                }
                StatusButton::Settings => {
                    crate::langbar::launch_settings(st, "--page=settings", "StatusClick");
                }
                StatusButton::Keyboard => {
                    crate::langbar::launch_settings(st, "--keyboard", "StatusClick");
                }
            }
        }
        StatusEvent::DragTo(x, y) => {
            let mut slot = st.status_ui.borrow_mut();
            if let Some(ui) = slot.as_mut() {
                let _ = ui.window.move_to(x, y);
            }
        }
        StatusEvent::DragEnd { left, top } => {
            let (size, dpi) = {
                let slot = st.status_ui.borrow();
                match slot.as_ref() {
                    Some(ui) => (ui.window.size(), ui.window.dpi()),
                    None => return,
                }
            };
            let rect = RECT {
                left,
                top,
                right: left + size.0,
                bottom: top + size.1,
            };
            let work = work_area_for_rect(rect);
            let (cx, cy) = status_config_pos(left, top, size, work, dpi);
            let saved = st.config.borrow_mut().save_status_pos(Some(cx), Some(cy));
            trace::trace!(
                "status moved svc={} pos=({left},{top}) cfg=({cx},{cy}) saved={}",
                st.svc_id,
                u8::from(saved.is_ok())
            );
            // 按写回后的配置重定位（保证与解码规则一致，并夹回工作区）。
            refresh_statusbar(st);
        }
        StatusEvent::ContextMenu(x, y) => {
            let hwnd = {
                let slot = st.status_ui.borrow();
                slot.as_ref().map(|ui| ui.window.hwnd())
            };
            crate::langbar::show_context_menu(st, x, y, hwnd, "StatusBarMenu");
        }
        // DPI/显示器变化由 `refresh_statusbar` 的 `pump_pending` 消费（不在此回调）。
        StatusEvent::DpiChanged(_) | StatusEvent::DisplayChanged => {}
    }
}
