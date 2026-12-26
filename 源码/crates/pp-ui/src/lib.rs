//! 候选窗 / 状态条绘制、DPI 与命中测试。
//!
//! - T2.5：候选窗渲染器（[`Theme`]、[`CandidateBar`]、[`build_frame`]、
//!   [`Renderer`] Direct2D+DirectWrite→DIB 与 GDI 回退、[`CandidateWindow`] 分层窗口）。
//! - T2.6：候选窗定位/交互（`placement` 翻转/夹取/多屏、鼠标点选/滚轮/箭头、DPI/显示器消息）。
//! - T2.7：状态条（[`StatusModel`]/[`build_status_layout`] 4 按钮版面、[`StatusWindow`]
//!   `PengPaiStatusWnd` 分层窗口、点击/拖动/右键事件、[`status_position`] 坐标持久化换算）。

pub mod layout;
pub mod model;
pub mod phrase;
pub mod phrase_window;
pub mod placement;
pub mod render;
pub mod status;
pub mod status_window;
pub mod theme;
pub mod window;

pub use layout::{
    build_frame, BrandMark, FillRect, Frame, HitArea, HitKind, Measurer, TextDraw, Triangle,
};
pub use model::{hint_for, is_pinyin_source, CandidateBar, CandidateItem};
pub use phrase::{
    build_phrase_layout, PhraseField, PhrasePanelModel, PHRASE_HEIGHT_DP, PHRASE_WIDTH_DP,
};
pub use phrase_window::{
    phrase_window_backend, phrase_window_rect, PhraseSnapshot, PhraseWindow, PHRASE_WINDOW_CLASS,
};
pub use placement::{
    dpi_for_rect, pinned_popup_position, place_popup, popup_config_pos, status_config_pos,
    status_position, work_area_for_rect,
};
pub use render::{Backend, RenderStats, Renderer};
pub use status::{
    build_status_layout, StatusButton, StatusHit, StatusLayout, StatusModel, STATUS_BG,
    STATUS_BUTTON_COUNT, STATUS_FONT_SIZE_DP, STATUS_HEIGHT_DP, STATUS_WIDTH_DP,
};
pub use status_window::{
    StatusEvent, StatusEventHandler, StatusSnapshot, StatusWindow, STATUS_WINDOW_CLASS,
};
pub use theme::Theme;
pub use window::{
    mouse_activate_result, window_alive, window_rect, window_styles, CandidateWindow, EventHandler,
    Snapshot, UiError, WindowEvent, WindowStats, CANDIDATE_WINDOW_CLASS,
};
