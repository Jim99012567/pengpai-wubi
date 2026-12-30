//! T3.2 设置程序 Win32 界面（5 页：常规/候选/按键/词库/关于）。
//!
//! 控件 ID（外部自动化/校验稳定约定）：
//! - 页切换按钮 `101..105`（常规/候选/按键/词库/关于）；底部状态 `900`、应用 `901`、关闭 `902`；
//! - 词库页按钮：打开数据目录 `910`、打开用户词库 `911`；信息文本 `920`/`921`；关于文本 `930`；
//! - T3.3 词库管理：导入路径 `940`/浏览 `941`/导入 `942`；导出路径 `943`/导出 `944`；清空 `945`；查看报告 `946`；
//!   自定义列表 `950`/上移 `951`/下移 `952`/移除 `953`/启用停用 `954`/路径 `955`/导入自定义 `956`；
//! - 用户词条管理窗口：入口按钮 `960`；窗口类 `PengPaiUserWordsWnd`，搜索 `971`/搜索 `972`/清空搜索 `973`/
//!   词条表格 `974`/删除所选 `975`/新增词条 `976`/新增编码 `977`/添加 `978`/计数 `979`/关闭 `980`/消息 `981`；
//! - 设置字段：常规 `201..220`、候选 `221..227`、按键 `231..236`（键名与 `settings::` 配置键对应）；
//!   `input.traditional` 为可用复选框（OpenCC 简繁表随包），`keys.toggle_traditional` 可配置快捷键。
//!
//! 交互：控件变化（复选框 BN_CLICKED / 下拉 CBN_SELCHANGE / 编辑 EN_CHANGE）即时校验并原子写入
//! `config.ini`（只写该键，保留注释/未知键/外部修改）；「应用」按钮一次收集全部字段整体校验
//! 后一次原子写回；「关闭」退出。「词库」页含内置/用户词库信息、后台线程导入（进度/报告/大文件拒绝）、导出、
//! 清空（两次确认）、自定义词库列表（启用/排序/移除/导入）；「关于」页为版本/说明。
//! 窗口类 `PengPaiSettingsWnd`；DPI 感知 PMv2（`GetDpiForWindow` 缩放位置/尺寸/字体）。

use crate::dictmgr::{self, CustomItem};
use crate::settings::{env_data_dir, env_user_dir, open_folder, Settings, APP_NAME};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, FrameRect, GetStockObject, InvalidateRect, RoundRect, SelectObject, SetBkMode,
    SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_BOLD,
    FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
    WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, LVCFMT_LEFT, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW,
    LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW, LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE,
    LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_EX_GRIDLINES, ODS_DISABLED, ODS_SELECTED,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, GetSystemMetrics, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsIconic,
    IsWindow, IsZoomed, KillTimer, LoadCursorW, LoadImageW, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowPos,
    SetWindowTextW, ShowWindow, SystemParametersInfoW, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    HICON, HMENU, IDC_ARROW, IDYES, IMAGE_ICON, LR_DEFAULTCOLOR, MB_ICONQUESTION, MB_YESNO, MSG,
    SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYICON, SM_CYSCREEN, SM_CYSMICON, SPI_GETWORKAREA,
    STM_SETICON, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_PAINT,
    WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CHILD, WS_OVERLAPPEDWINDOW,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

pub const WINDOW_CLASS: PCWSTR = w!("PengPaiSettingsWnd");

const PAGE_BUTTON_BASE: i32 = 101;
const ID_STATUS: i32 = 900;
const ID_APPLY: i32 = 901;
const ID_CLOSE: i32 = 902;
const ID_OPEN_DATA: i32 = 910;
const ID_OPEN_USER: i32 = 911;
const ID_DICT_INFO: i32 = 920;
const ID_USER_INFO: i32 = 921;
const ID_PAGE_TITLE: i32 = 109;
const ID_ABOUT: i32 = 930;
/// 关于页左上角品牌标识（静态 SS_ICON，图标资源 ID 1 由 build.rs 嵌入）。
const ID_ABOUT_LOGO: i32 = 931;
const ID_IMPORT_PATH: i32 = 940;
const ID_IMPORT_BROWSE: i32 = 941;
const ID_IMPORT_RUN: i32 = 942;
const ID_EXPORT_PATH: i32 = 943;
const ID_EXPORT_RUN: i32 = 944;
const ID_CLEAR_USER: i32 = 945;
const ID_VIEW_REPORT: i32 = 946;
const ID_CUSTOM_LIST: i32 = 950;
const ID_CUSTOM_UP: i32 = 951;
const ID_CUSTOM_DOWN: i32 = 952;
const ID_CUSTOM_REMOVE: i32 = 953;
const ID_CUSTOM_TOGGLE: i32 = 954;
const ID_CUSTOM_PATH: i32 = 955;
const ID_CUSTOM_ADD: i32 = 956;
const ID_EXPORT_PPWB: i32 = 957;
const ID_CUSTOM_EXPORT: i32 = 958;
/// 用户词条管理窗口入口（设置页词库卡片）。
const ID_MANAGE_WORDS: i32 = 960;
/// 用户词条管理窗口（类 `PengPaiUserWordsWnd`）控件 ID，供自动化/校验稳定使用。
const ID_WM_SEARCH_EDIT: i32 = 971;
const ID_WM_SEARCH_BTN: i32 = 972;
const ID_WM_SEARCH_CLEAR: i32 = 973;
const ID_WM_LIST: i32 = 974;
const ID_WM_DELETE: i32 = 975;
const ID_WM_ADD_WORD: i32 = 976;
const ID_WM_ADD_CODE: i32 = 977;
const ID_WM_ADD_BTN: i32 = 978;
const ID_WM_COUNT: i32 = 979;
const ID_WM_CLOSE: i32 = 980;
const ID_WM_MSG: i32 = 981;
const WORDS_WINDOW_CLASS: PCWSTR = w!("PengPaiUserWordsWnd");
/// 候选页：恢复候选窗跟随光标（清除 `candidate.x/y` 固定位置）。
const ID_RESET_CAND: i32 = 229;
const TIMER_IMPORT: usize = 1;
const TIMER_WORDS_SEARCH: usize = 2;
const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_GETCURSEL: u32 = 0x0188;
const LB_SETCURSEL: u32 = 0x0186;

const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
const BN_CLICKED: u32 = 0;
const CBN_SELCHANGE: u32 = 1;
const EN_KILLFOCUS: u32 = 0x0200;
const EN_CHANGE: u32 = 0x0300;
const WM_SETREDRAW: u32 = 0x000B;

const PAGE_NAMES: [&str; 5] = ["常规", "候选", "按键", "词库", "关于"];
const PAGE_COUNT: usize = 5;

#[derive(Clone, Copy)]
struct ComboOpt {
    value: &'static str,
    label: &'static str,
}

static COUNT_OPTS: [ComboOpt; 7] = [
    ComboOpt {
        value: "3",
        label: "3",
    },
    ComboOpt {
        value: "4",
        label: "4",
    },
    ComboOpt {
        value: "5",
        label: "5",
    },
    ComboOpt {
        value: "6",
        label: "6",
    },
    ComboOpt {
        value: "7",
        label: "7",
    },
    ComboOpt {
        value: "8",
        label: "8（默认）",
    },
    ComboOpt {
        value: "9",
        label: "9",
    },
];
static INIT_OPTS: [ComboOpt; 2] = [
    ComboOpt {
        value: "english",
        label: "英文（默认）",
    },
    ComboOpt {
        value: "chinese",
        label: "中文",
    },
];
static ENTER_OPTS: [ComboOpt; 2] = [
    ComboOpt {
        value: "cancel",
        label: "取消输入（默认）",
    },
    ComboOpt {
        value: "commit_raw",
        label: "提交原码",
    },
];
static TOGGLE_OPTS: [ComboOpt; 4] = [
    ComboOpt {
        value: "ctrl_left",
        label: "左 Ctrl（默认）",
    },
    ComboOpt {
        value: "shift_single",
        label: "Shift 单按",
    },
    ComboOpt {
        value: "shift_left",
        label: "左 Shift",
    },
    ComboOpt {
        value: "off",
        label: "关闭",
    },
];
static ORIENT_OPTS: [ComboOpt; 2] = [
    ComboOpt {
        value: "horizontal",
        label: "横排（默认）",
    },
    ComboOpt {
        value: "vertical",
        label: "竖排（渲染后续）",
    },
];

#[derive(Clone, Copy)]
enum FieldKind {
    Check,
    Edit,
    Combo(&'static [ComboOpt]),
}

#[derive(Clone, Copy)]
struct FieldDef {
    id: i32,
    page: usize,
    col: i32,
    row: i32,
    key: &'static str,
    label: &'static str,
    kind: FieldKind,
}

static FIELDS: &[FieldDef] = &[
    // 常规（page 0）
    FieldDef {
        id: 201,
        page: 0,
        col: 0,
        row: 0,
        key: "input.initial_mode",
        label: "初始状态",
        kind: FieldKind::Combo(&INIT_OPTS),
    },
    FieldDef {
        id: 202,
        page: 0,
        col: 0,
        row: 1,
        key: "input.mixed_pinyin",
        label: "五笔拼音混输",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 203,
        page: 0,
        col: 0,
        row: 2,
        key: "input.mixed_pinyin_full",
        label: "混输全拼",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 204,
        page: 0,
        col: 0,
        row: 3,
        key: "input.mixed_pinyin_initial",
        label: "混输简拼",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 205,
        page: 0,
        col: 0,
        row: 4,
        key: "input.auto_phrase",
        label: "智能造词",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 206,
        page: 0,
        col: 0,
        row: 5,
        key: "input.auto_commit_unique4",
        label: "四码唯一自动上屏",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 207,
        page: 0,
        col: 0,
        row: 6,
        key: "input.beep_on_invalid",
        label: "误码报警（提示音）",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 220,
        page: 0,
        col: 0,
        row: 5,
        key: "input.auto_commit_first4",
        label: "四码连打首选上屏",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 208,
        page: 0,
        col: 0,
        row: 7,
        key: "input.cancel_on_empty",
        label: "空码取消",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 209,
        page: 0,
        col: 1,
        row: 0,
        key: "input.fifth_commits_first",
        label: "第五码首选上屏",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 210,
        page: 0,
        col: 1,
        row: 1,
        key: "input.z_wildcard",
        label: "Z 键万能通配",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 211,
        page: 0,
        col: 1,
        row: 2,
        key: "input.enter_action",
        label: "回车键行为",
        kind: FieldKind::Combo(&ENTER_OPTS),
    },
    FieldDef {
        id: 212,
        page: 0,
        col: 1,
        row: 3,
        key: "input.toggle_mode_key",
        label: "中英切换键",
        kind: FieldKind::Combo(&TOGGLE_OPTS),
    },
    FieldDef {
        id: 213,
        page: 0,
        col: 1,
        row: 4,
        key: "input.chinese_punct",
        label: "中文标点",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 214,
        page: 0,
        col: 1,
        row: 5,
        key: "input.full_width",
        label: "全角输入",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 215,
        page: 0,
        col: 1,
        row: 6,
        key: "input.traditional",
        label: "繁体输出",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 216,
        page: 0,
        col: 0,
        row: 8,
        key: "input.punct_auto_commit",
        label: "标点自动上屏首选",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 217,
        page: 0,
        col: 1,
        row: 7,
        key: "input.punct_auto_pair",
        label: "括号引号自动配对",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 218,
        page: 0,
        col: 1,
        row: 8,
        key: "input.digit_period_as_dot",
        label: "数字后句号变点",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 219,
        page: 0,
        col: 1,
        row: 9,
        key: "tray.enabled",
        label: "启用托盘图标",
        kind: FieldKind::Check,
    },
    // 候选（page 1）
    FieldDef {
        id: 221,
        page: 1,
        col: 0,
        row: 0,
        key: "candidate.count",
        label: "每页候选数",
        kind: FieldKind::Combo(&COUNT_OPTS),
    },
    FieldDef {
        id: 222,
        page: 1,
        col: 0,
        row: 1,
        key: "candidate.orientation",
        label: "候选排列",
        kind: FieldKind::Combo(&ORIENT_OPTS),
    },
    FieldDef {
        id: 223,
        page: 1,
        col: 0,
        row: 2,
        key: "candidate.font_size",
        label: "字号（12–28）",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 224,
        page: 1,
        col: 0,
        row: 3,
        key: "candidate.font",
        label: "中文字体",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 225,
        page: 1,
        col: 0,
        row: 4,
        key: "candidate.font_en",
        label: "英文字体",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 226,
        page: 1,
        col: 0,
        row: 5,
        key: "candidate.show_hint",
        label: "显示编码提示",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 227,
        page: 1,
        col: 1,
        row: 0,
        key: "statusbar.show",
        label: "显示状态栏",
        kind: FieldKind::Check,
    },
    // 按键（page 2）
    FieldDef {
        id: 231,
        page: 2,
        col: 0,
        row: 0,
        key: "keys.page_prev",
        label: "上一页键",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 232,
        page: 2,
        col: 0,
        row: 1,
        key: "keys.page_next",
        label: "下一页键",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 233,
        page: 2,
        col: 0,
        row: 2,
        key: "keys.toggle_punct",
        label: "标点切换键",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 234,
        page: 2,
        col: 0,
        row: 3,
        key: "keys.phrase_panel",
        label: "造词面板键",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 235,
        page: 2,
        col: 0,
        row: 4,
        key: "input.temp_pinyin_key",
        label: "临时拼音键",
        kind: FieldKind::Edit,
    },
    FieldDef {
        id: 236,
        page: 2,
        col: 0,
        row: 5,
        key: "keys.toggle_traditional",
        label: "简繁切换键",
        kind: FieldKind::Edit,
    },
    // 新增（T4.6+ 用户反馈）
    FieldDef {
        id: 230,
        page: 0,
        col: 0,
        row: 9,
        key: "input.dynamic_freq",
        label: "动态调频（按近期输入排序）",
        kind: FieldKind::Check,
    },
    FieldDef {
        id: 228,
        page: 1,
        col: 1,
        row: 1,
        key: "candidate.hidpi",
        label: "高分屏适配（按显示器 DPI）",
        kind: FieldKind::Check,
    },
];

#[derive(Clone, Copy)]
struct FieldCtl {
    def: FieldDef,
    hwnd: HWND,
}

struct ImportShared {
    percent: u32,
    stage: String,
    done: Option<Result<String, String>>,
}

struct ImportJob {
    handle: Option<JoinHandle<()>>,
    shared: Arc<Mutex<ImportShared>>,
}

struct App {
    hwnd: HWND,
    settings: Settings,
    page: usize,
    dpi: u32,
    font: HFONT,
    fields: Vec<FieldCtl>,
    all_controls: Vec<(HWND, usize)>,
    page_buttons: [HWND; PAGE_COUNT],
    apply_btn: HWND,
    close_btn: HWND,
    status: HWND,
    open_data: HWND,
    open_user: HWND,
    dict_info: HWND,
    user_info: HWND,
    about_logo: HWND,
    brand_icon: HWND,
    about: HWND,
    title: HWND,
    brand_title: HWND,
    brand_sub: HWND,
    font_bold: HFONT,
    bg_brush: HBRUSH,
    /// 词库页卡片外的浅灰页面底色（其余页仍用 `bg_brush` 白色）。
    page_brush: HBRUSH,
    side_brush: HBRUSH,
    import_edit: HWND,
    import_browse: HWND,
    import_btn: HWND,
    reset_cand_btn: HWND,
    export_edit: HWND,
    export_btn: HWND,
    clear_btn: HWND,
    report_btn: HWND,
    custom_list: HWND,
    custom_path: HWND,
    custom_up: HWND,
    custom_down: HWND,
    custom_remove: HWND,
    custom_toggle: HWND,
    custom_add: HWND,
    custom_items: Vec<CustomItem>,
    import_job: Option<ImportJob>,
    import_last_msg: String,
    clear_armed_until: Option<Instant>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static UPDATING: Cell<bool> = const { Cell::new(false) };
}
/// 本进程加载的图标句柄（类图标 + 品牌/关于静态控件图标），统一在退出时销毁。
static OWNED_ICONS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

fn track_owned_icon(icon: HICON) -> HICON {
    if !icon.0.is_null() {
        OWNED_ICONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(icon.0 as isize);
    }
    icon
}

fn destroy_owned_icons() {
    let handles: Vec<isize> = {
        let mut owned = OWNED_ICONS.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *owned)
    };
    for handle in handles {
        if handle != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(handle as *mut c_void));
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn px(dpi: u32, v: i32) -> i32 {
    (v as f32 * dpi as f32 / 96.0).round() as i32
}

fn with_updating<F: FnOnce()>(f: F) {
    let prev = UPDATING.with(|u| u.replace(true));
    f();
    UPDATING.with(|u| u.set(prev));
}

fn set_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(w.as_ptr())) };
}

fn get_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    buf.truncate(n.min(len));
    String::from_utf16_lossy(&buf)
}

/// 页面名解析（`--page`）：接受中英文/编号；未知回落到常规页（0）。
pub fn parse_page(s: &str) -> usize {
    match s.trim().to_ascii_lowercase().as_str() {
        "general" | "settings" | "common" | "常规" | "0" => 0,
        "candidate" | "candidates" | "ui" | "候选" | "1" => 1,
        "keys" | "key" | "hotkey" | "按键" | "2" => 2,
        "dict" | "dictionary" | "lexicon" | "词库" | "3" => 3,
        "about" | "关于" | "4" => 4,
        _ => 0,
    }
}

/// 从本模块嵌入的资源（组图标 ID=1）加载指定像素尺寸的 HICON（`assets/brand/pengpai.ico`）。
fn load_app_icon(hinst: HINSTANCE, cx: i32, cy: i32) -> HICON {
    const APP_ICON_RES: usize = 1;
    let icon = unsafe {
        LoadImageW(
            Some(hinst),
            PCWSTR(APP_ICON_RES as *const u16),
            IMAGE_ICON,
            cx.max(1),
            cy.max(1),
            LR_DEFAULTCOLOR,
        )
    }
    .map(|h| HICON(h.0))
    .unwrap_or_default();
    track_owned_icon(icon)
}

fn ensure_class(hinst: HINSTANCE) -> Result<(), String> {
    static DONE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    DONE.get_or_init(|| unsafe {
        let (cx, cy) = (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON));
        let (sx, sy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: load_app_icon(hinst, cx, cy),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(GetStockObject(WHITE_BRUSH).0),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: WINDOW_CLASS,
            hIconSm: load_app_icon(hinst, sx, sy),
        };
        if RegisterClassExW(&wc) == 0 {
            const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
            let err = windows::Win32::Foundation::GetLastError().0;
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW failed: {err}"));
            }
        }
        Ok(())
    })
    .clone()
}

fn make_font(dpi: u32, bold: bool) -> HFONT {
    let h = -px(dpi, if bold { 17 } else { 14 });
    let face = wide("Microsoft YaHei UI");
    unsafe {
        CreateFontW(
            h,
            0,
            0,
            0,
            if bold {
                FW_BOLD.0 as i32
            } else {
                FW_NORMAL.0 as i32
            },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn create_child(
    parent: HWND,
    hinst: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
) -> Result<HWND, String> {
    let wt = wide(text);
    unsafe {
        CreateWindowExW(
            ex,
            class,
            PCWSTR(wt.as_ptr()),
            style,
            x,
            y,
            w,
            h,
            Some(parent),
            Some(HMENU(id as isize as *mut c_void)),
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW({id}) failed: {e}"))
}

#[allow(clippy::too_many_arguments)]
fn add_ctl(
    app: &mut App,
    parent: HWND,
    hinst: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
    page: usize,
) -> Result<HWND, String> {
    let hwnd = create_child(
        parent,
        hinst,
        class,
        text,
        style,
        WINDOW_EX_STYLE(0),
        x,
        y,
        w,
        h,
        id,
    )?;
    if !app.font.0.is_null() {
        unsafe {
            SendMessageW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
                Some(WPARAM(app.font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
    app.all_controls.push((hwnd, page));
    Ok(hwnd)
}

fn check_style() -> WINDOW_STYLE {
    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(0x0000_0003) // BS_AUTOCHECKBOX
}
fn edit_style() -> WINDOW_STYLE {
    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(0x0080_0000 | 0x0000_0080)
    // WS_BORDER|ES_AUTOHSCROLL
}
fn combo_style() -> WINDOW_STYLE {
    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(0x0000_0003) // CBS_DROPDOWNLIST
}

fn set_ctl_value(app: &mut App, idx: usize, value: &str) {
    let ctl = app.fields[idx];
    let value = value.to_string();
    with_updating(|| match ctl.def.kind {
        FieldKind::Check => {
            let checked = value == "true";
            unsafe {
                SendMessageW(
                    ctl.hwnd,
                    BM_SETCHECK,
                    Some(WPARAM(usize::from(checked))),
                    Some(LPARAM(0)),
                );
            }
        }
        FieldKind::Combo(opts) => {
            let pos = opts.iter().position(|o| o.value == value).unwrap_or(0);
            unsafe {
                SendMessageW(ctl.hwnd, CB_SETCURSEL, Some(WPARAM(pos)), Some(LPARAM(0)));
            }
        }
        FieldKind::Edit => set_text(ctl.hwnd, &value),
    });
}

fn read_ctl_value(app: &App, idx: usize) -> Result<String, String> {
    let ctl = app.fields[idx];
    match ctl.def.kind {
        FieldKind::Check => {
            let v =
                unsafe { SendMessageW(ctl.hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 };
            Ok(if v != 0 {
                "true".to_string()
            } else {
                "false".to_string()
            })
        }
        FieldKind::Combo(opts) => {
            let pos =
                unsafe { SendMessageW(ctl.hwnd, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
            if pos < 0 || (pos as usize) >= opts.len() {
                return Err("未选择有效选项".to_string());
            }
            Ok(opts[pos as usize].value.to_string())
        }
        FieldKind::Edit => Ok(get_text(ctl.hwnd).trim().to_string()),
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn refresh_custom_list(app: &mut App, select: Option<usize>) {
    app.custom_items = dictmgr::parse_custom_list(&app.settings.value("dict.custom"));
    let current = select.or_else(|| {
        let v = unsafe {
            SendMessageW(
                app.custom_list,
                LB_GETCURSEL,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
        }
        .0;
        (v >= 0).then_some(v as usize)
    });
    let items = app.custom_items.clone();
    with_updating(|| unsafe {
        SendMessageW(
            app.custom_list,
            LB_RESETCONTENT,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        );
        for it in &items {
            let label = if it.enabled {
                format!("[启用] {}", it.path)
            } else {
                format!("[停用] {}", it.path)
            };
            let w = wide(&label);
            SendMessageW(
                app.custom_list,
                LB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(w.as_ptr() as isize)),
            );
        }
        if !items.is_empty() {
            let idx = current.unwrap_or(0).min(items.len() - 1);
            SendMessageW(
                app.custom_list,
                LB_SETCURSEL,
                Some(WPARAM(idx)),
                Some(LPARAM(0)),
            );
        }
    });
}

fn refresh_dict_info(app: &mut App) {
    let cfg_path = app
        .settings
        .path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "（未配置：无 APPDATA 且未设置 PP_CONFIG_PATH）".to_string());
    let data = env_data_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "（APPDATA 不可用）".to_string());
    let user = env_user_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "（不可用）".to_string());
    let info = format!(
        "{}\r\n数据目录：{}\r\n配置文件：{}",
        dictmgr::builtin_summary(),
        data,
        cfg_path
    );
    set_text(app.dict_info, &info);
    let user_stat = env_user_dir()
        .map(|p| dictmgr::user_summary(&p))
        .unwrap_or_else(|| Err("无法解析用户目录".to_string()));
    let user_line = match user_stat {
        Ok(s) => format!("{s}\r\n目录：{user}"),
        Err(e) => format!("用户词库读取失败：{e}\r\n目录：{user}"),
    };
    set_text(app.user_info, &user_line);
    refresh_custom_list(app, None);
}

// ===== 用户词库词条管理窗口（搜索 / 删除单条 / 新增） =====

struct WordsDialog {
    hwnd: HWND,
    owner: HWND,
    font: HFONT,
    font_bold: HFONT,
    bg_brush: HBRUSH,
    search_edit: HWND,
    list: HWND,
    add_word: HWND,
    add_code: HWND,
    count_label: HWND,
    msg_label: HWND,
    rows: Vec<dictmgr::UserWordRow>,
    msg_is_error: bool,
    updating: bool,
}

thread_local! {
    static WORDS_DLG: RefCell<Option<WordsDialog>> = const { RefCell::new(None) };
}

#[allow(clippy::too_many_arguments)]
fn words_ctl(
    parent: HWND,
    hinst: HINSTANCE,
    font: HFONT,
    class: PCWSTR,
    text: &str,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
) -> Result<HWND, String> {
    let hwnd = create_child(
        parent,
        hinst,
        class,
        text,
        style,
        WINDOW_EX_STYLE(0),
        x,
        y,
        w,
        h,
        id,
    )?;
    set_ctl_font(hwnd, font);
    Ok(hwnd)
}

fn dialog_btn_style() -> WINDOW_STYLE {
    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(0x0000_0000)
}

fn set_words_msg(d: &mut WordsDialog, msg: &str, is_error: bool) {
    d.msg_is_error = is_error;
    set_text(d.msg_label, msg);
    unsafe {
        let _ = InvalidateRect(Some(d.msg_label), None, true);
    }
}

fn selected_word_index(d: &WordsDialog) -> Option<usize> {
    let idx = unsafe {
        SendMessageW(
            d.list,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
    }
    .0;
    (idx >= 0)
        .then_some(idx as usize)
        .filter(|i| *i < d.rows.len())
}

fn select_word_row(d: &WordsDialog, idx: usize) {
    if idx >= d.rows.len() {
        return;
    }
    unsafe {
        let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
            LVIS_SELECTED.0 | LVIS_FOCUSED.0,
        );
        let mut sel = LVITEMW {
            state,
            stateMask: state,
            ..Default::default()
        };
        SendMessageW(
            d.list,
            LVM_SETITEMSTATE,
            Some(WPARAM(idx)),
            Some(LPARAM(&mut sel as *mut _ as isize)),
        );
        SendMessageW(
            d.list,
            LVM_ENSUREVISIBLE,
            Some(WPARAM(idx)),
            Some(LPARAM(0)),
        );
    }
}

fn update_words_list(d: &mut WordsDialog) {
    unsafe {
        SendMessageW(d.list, WM_SETREDRAW, Some(WPARAM(0)), Some(LPARAM(0)));
        SendMessageW(d.list, LVM_DELETEALLITEMS, Some(WPARAM(0)), Some(LPARAM(0)));
        for (idx, row) in d.rows.iter().enumerate() {
            let mut text = wide(&row.text);
            let mut item = LVITEMW {
                mask: LVIF_TEXT,
                iItem: idx as i32,
                iSubItem: 0,
                pszText: PWSTR(text.as_mut_ptr()),
                cchTextMax: text.len() as i32,
                ..Default::default()
            };
            SendMessageW(
                d.list,
                LVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            let code_text = if row.wubi_code.is_empty() {
                "（无）"
            } else {
                row.wubi_code.as_str()
            };
            let weight_text = row.weight.to_string();
            let subs = [(1, code_text), (2, weight_text.as_str()), (3, row.source)];
            for (sub_idx, val) in subs {
                let mut s = wide(val);
                let mut sub = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: idx as i32,
                    iSubItem: sub_idx,
                    pszText: PWSTR(s.as_mut_ptr()),
                    cchTextMax: s.len() as i32,
                    ..Default::default()
                };
                SendMessageW(
                    d.list,
                    LVM_SETITEMTEXTW,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&mut sub as *mut _ as isize)),
                );
            }
        }
        SendMessageW(d.list, WM_SETREDRAW, Some(WPARAM(1)), Some(LPARAM(0)));
        let _ = InvalidateRect(Some(d.list), None, true);
    }
}

fn refresh_words(d: &mut WordsDialog) {
    let Some(user_dir) = env_user_dir() else {
        d.rows.clear();
        update_words_list(d);
        set_text(d.count_label, "无法解析用户目录");
        set_words_msg(d, "读取失败：无法解析用户目录", true);
        return;
    };
    let query = get_text(d.search_edit);
    match dictmgr::search_user_words(&user_dir, &query, dictmgr::USER_WORD_SEARCH_LIMIT) {
        Ok(res) => {
            d.rows = res.rows;
            update_words_list(d);
            let shown = d.rows.len();
            let count_text = if query.trim().is_empty() {
                if res.total_matches > shown {
                    format!(
                        "用户词库共 {} 条；当前按权重显示前 {} 条，请输入词条、编码或拼音缩小范围。",
                        res.active_total, shown
                    )
                } else {
                    format!("用户词库共 {} 条。", res.active_total)
                }
            } else if res.total_matches > shown {
                format!(
                    "匹配 {} 条，仅显示前 {} 条；请继续输入词条、编码或拼音缩小范围。",
                    res.total_matches, shown
                )
            } else {
                format!(
                    "匹配 {} 条（用户词库共 {} 条）。",
                    res.total_matches, res.active_total
                )
            };
            set_text(d.count_label, &count_text);
        }
        Err(e) => {
            d.rows.clear();
            update_words_list(d);
            set_text(d.count_label, "读取用户词库失败");
            set_words_msg(d, &format!("读取用户词库失败：{e}"), true);
        }
    }
}

fn refresh_main_dict_info() {
    APP.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(app) = guard.as_mut() {
                refresh_dict_info(app);
            }
        }
    });
}

fn words_search_now(d: &mut WordsDialog) {
    set_words_msg(d, "", false);
    refresh_words(d);
}

fn words_delete_selected(hwnd: HWND) {
    let selected = WORDS_DLG.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            g.as_ref().and_then(|d| {
                let idx = selected_word_index(d)?;
                d.rows.get(idx).cloned().map(|row| (idx, row))
            })
        })
    });
    let Some((idx, row)) = selected else {
        WORDS_DLG.with(|cell| {
            if let Ok(mut g) = cell.try_borrow_mut() {
                if let Some(d) = g.as_mut() {
                    set_words_msg(d, "请先在上方列表中选择要删除的词条。", true);
                }
            }
        });
        return;
    };
    let code_disp = if row.wubi_code.is_empty() {
        "（无编码）".to_string()
    } else {
        row.wubi_code.clone()
    };
    let prompt = format!(
        "确定删除用户词条「{}」（编码：{}）？\n\n删除后该词条不再参与候选；内置词表、词组不受影响。",
        row.text, code_disp
    );
    let prompt_w = wide(&prompt);
    let choice = unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(prompt_w.as_ptr()),
            w!("确认删除词条"),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    if choice != IDYES {
        return;
    }
    let Some(user_dir) = env_user_dir() else {
        WORDS_DLG.with(|cell| {
            if let Ok(mut g) = cell.try_borrow_mut() {
                if let Some(d) = g.as_mut() {
                    set_words_msg(d, "删除失败：无法解析用户目录", true);
                }
            }
        });
        return;
    };
    match dictmgr::delete_user_word(&user_dir, &row.text, &row.wubi_code) {
        Ok(_) => {
            WORDS_DLG.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(d) = g.as_mut() {
                        refresh_words(d);
                        if !d.rows.is_empty() {
                            select_word_row(d, idx.min(d.rows.len() - 1));
                        }
                        set_words_msg(
                            d,
                            &format!(
                                "已删除词条「{}」（编码：{}），运行中的输入法会自动合并。",
                                row.text, code_disp
                            ),
                            false,
                        );
                    }
                }
            });
            refresh_main_dict_info();
        }
        Err(e) => {
            WORDS_DLG.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(d) = g.as_mut() {
                        set_words_msg(d, &format!("删除失败：{e}"), true);
                    }
                }
            });
        }
    }
}

fn words_add_from_fields() {
    let pair = WORDS_DLG.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            g.as_ref()
                .map(|d| (get_text(d.add_word), get_text(d.add_code)))
        })
    });
    let Some((word, code)) = pair else {
        return;
    };
    let Some(user_dir) = env_user_dir() else {
        WORDS_DLG.with(|cell| {
            if let Ok(mut g) = cell.try_borrow_mut() {
                if let Some(d) = g.as_mut() {
                    set_words_msg(d, "添加失败：无法解析用户目录", true);
                }
            }
        });
        return;
    };
    match dictmgr::add_user_word(&user_dir, &word, &code) {
        Ok(added) => {
            let msg = format!(
                "已添加词条「{}」，编码 {}（{}），已写入用户词库。",
                added.text,
                added.wubi_code,
                if added.auto_coded {
                    "自动编码"
                } else {
                    "手工编码"
                }
            );
            WORDS_DLG.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(d) = g.as_mut() {
                        d.updating = true;
                        set_text(d.search_edit, &added.text);
                        d.updating = false;
                        refresh_words(d);
                        if !d.rows.is_empty() {
                            select_word_row(d, 0);
                        }
                        set_text(d.add_word, "");
                        set_text(d.add_code, "");
                        set_words_msg(d, &msg, false);
                    }
                }
            });
            refresh_main_dict_info();
        }
        Err(e) => {
            WORDS_DLG.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(d) = g.as_mut() {
                        set_words_msg(d, &format!("添加失败：{e}"), true);
                    }
                }
            });
        }
    }
}

fn handle_words_command(hwnd: HWND, id: i32, code: u32) {
    match id {
        ID_WM_SEARCH_BTN if code == BN_CLICKED => {
            WORDS_DLG.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(d) = g.as_mut() {
                        words_search_now(d);
                    }
                }
            });
        }
        ID_WM_SEARCH_CLEAR if code == BN_CLICKED => {
            WORDS_DLG.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(d) = g.as_mut() {
                        d.updating = true;
                        set_text(d.search_edit, "");
                        d.updating = false;
                        words_search_now(d);
                    }
                }
            });
        }
        ID_WM_SEARCH_EDIT if code == EN_CHANGE => {
            let arm = WORDS_DLG.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|d| !d.updating))
                    .unwrap_or(false)
            });
            if arm {
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_WORDS_SEARCH, 250, None);
                }
            }
        }
        ID_WM_DELETE if code == BN_CLICKED => words_delete_selected(hwnd),
        ID_WM_ADD_BTN if code == BN_CLICKED => words_add_from_fields(),
        ID_WM_CLOSE if code == BN_CLICKED => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        _ => {}
    }
}

unsafe extern "system" fn words_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            handle_words_command(hwnd, id, code);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_WORDS_SEARCH {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_WORDS_SEARCH);
                }
                WORDS_DLG.with(|cell| {
                    if let Ok(mut g) = cell.try_borrow_mut() {
                        if let Some(d) = g.as_mut() {
                            words_search_now(d);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let ctl = HWND(lparam.0 as *mut c_void);
            let mut result = LRESULT(0);
            WORDS_DLG.with(|cell| {
                if let Ok(g) = cell.try_borrow() {
                    if let Some(d) = g.as_ref() {
                        let fg = if msg == WM_CTLCOLORSTATIC && ctl == d.msg_label && d.msg_is_error
                        {
                            colorref(190, 42, 42)
                        } else if msg == WM_CTLCOLORSTATIC && ctl == d.count_label {
                            colorref(COL_MUTED.0, COL_MUTED.1, COL_MUTED.2)
                        } else {
                            colorref(COL_TEXT.0, COL_TEXT.1, COL_TEXT.2)
                        };
                        let _ = SetBkMode(hdc, TRANSPARENT);
                        let _ = SetTextColor(hdc, fg);
                        result = LRESULT(d.bg_brush.0 as isize);
                    }
                }
            });
            result
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let state = WORDS_DLG.with(|cell| cell.borrow_mut().take());
            if let Some(d) = state {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_WORDS_SEARCH);
                    if IsWindow(Some(d.owner)).as_bool() {
                        let _ = EnableWindow(d.owner, true);
                        let _ = SetForegroundWindow(d.owner);
                    }
                    if !d.font.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(d.font.0));
                    }
                    if !d.font_bold.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(d.font_bold.0));
                    }
                    let _ = DeleteObject(HGDIOBJ(d.bg_brush.0));
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ensure_words_class(hinst: HINSTANCE) -> Result<(), String> {
    static DONE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    DONE.get_or_init(|| unsafe {
        let (cx, cy) = (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON));
        let (sx, sy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(words_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: load_app_icon(hinst, cx, cy),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: WORDS_WINDOW_CLASS,
            hIconSm: load_app_icon(hinst, sx, sy),
        };
        if RegisterClassExW(&wc) == 0 {
            const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
            let err = windows::Win32::Foundation::GetLastError().0;
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW(words) failed: {err}"));
            }
        }
        Ok(())
    })
    .clone()
}

fn build_words_controls(
    hwnd: HWND,
    owner: HWND,
    dpi: u32,
    font: HFONT,
    font_bold: HFONT,
    bg_brush: HBRUSH,
) -> Result<WordsDialog, String> {
    let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let hinst = HINSTANCE(hinst.0);
    let title = words_ctl(
        hwnd,
        hinst,
        font_bold,
        w!("STATIC"),
        "用户词库 · 词条管理",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 14),
        px(dpi, 840),
        px(dpi, 26),
        -1,
    )?;
    set_ctl_font(title, font_bold);
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "管理个人词库中的全部词条：选词学习、智能造词、手工造词/新增与导入都会显示在这里。\r\n删除仅作用于用户词库（写墓碑，智能造词不会自动重建同词条）；内置字表与词组只读、不受影响。",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 42),
        px(dpi, 840),
        px(dpi, 40),
        -1,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "搜索：",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 92),
        px(dpi, 44),
        px(dpi, 20),
        -1,
    )?;
    let search_edit = words_ctl(
        hwnd,
        hinst,
        font,
        w!("EDIT"),
        "",
        edit_style(),
        px(dpi, 66),
        px(dpi, 88),
        px(dpi, 600),
        px(dpi, 26),
        ID_WM_SEARCH_EDIT,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("BUTTON"),
        "搜索",
        dialog_btn_style(),
        px(dpi, 674),
        px(dpi, 88),
        px(dpi, 72),
        px(dpi, 26),
        ID_WM_SEARCH_BTN,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("BUTTON"),
        "清空搜索",
        dialog_btn_style(),
        px(dpi, 754),
        px(dpi, 88),
        px(dpi, 106),
        px(dpi, 26),
        ID_WM_SEARCH_CLEAR,
    )?;
    let count_label = words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 118),
        px(dpi, 840),
        px(dpi, 20),
        ID_WM_COUNT,
    )?;
    let list = words_ctl(
        hwnd,
        hinst,
        font,
        w!("SysListView32"),
        "",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WINDOW_STYLE(0x0001 | 0x0004 | 0x0008),
        px(dpi, 20),
        px(dpi, 142),
        px(dpi, 840),
        px(dpi, 260),
        ID_WM_LIST,
    )?;
    let headers = [
        ("词条", px(dpi, 460)),
        ("编码", px(dpi, 95)),
        ("权重", px(dpi, 80)),
        ("来源", px(dpi, 185)),
    ];
    for (i, (label, width)) in headers.into_iter().enumerate() {
        let mut text = wide(label);
        let mut col = LVCOLUMNW {
            mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
            fmt: LVCFMT_LEFT,
            cx: width,
            pszText: PWSTR(text.as_mut_ptr()),
            cchTextMax: 0,
            iSubItem: i as i32,
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(i)),
                Some(LPARAM(&mut col as *mut _ as isize)),
            );
        }
    }
    let ex = LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES | LVS_EX_DOUBLEBUFFER;
    unsafe {
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex as isize)),
        );
    }
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "选中一行后点右侧按钮删除；删除写墓碑并从候选移除，运行中的输入法会自动合并。",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 416),
        px(dpi, 690),
        px(dpi, 20),
        -1,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("BUTTON"),
        "删除所选词条",
        dialog_btn_style(),
        px(dpi, 724),
        px(dpi, 410),
        px(dpi, 136),
        px(dpi, 30),
        ID_WM_DELETE,
    )?;
    let add_title = words_ctl(
        hwnd,
        hinst,
        font_bold,
        w!("STATIC"),
        "新增用户词条（可选）",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 448),
        px(dpi, 420),
        px(dpi, 22),
        -1,
    )?;
    set_ctl_font(add_title, font_bold);
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "词条",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 482),
        px(dpi, 40),
        px(dpi, 20),
        -1,
    )?;
    let add_word = words_ctl(
        hwnd,
        hinst,
        font,
        w!("EDIT"),
        "",
        edit_style(),
        px(dpi, 62),
        px(dpi, 478),
        px(dpi, 220),
        px(dpi, 26),
        ID_WM_ADD_WORD,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "五笔编码（留空自动编码）",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 298),
        px(dpi, 482),
        px(dpi, 200),
        px(dpi, 20),
        -1,
    )?;
    let add_code = words_ctl(
        hwnd,
        hinst,
        font,
        w!("EDIT"),
        "",
        edit_style(),
        px(dpi, 504),
        px(dpi, 478),
        px(dpi, 106),
        px(dpi, 26),
        ID_WM_ADD_CODE,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("BUTTON"),
        "添加词条",
        dialog_btn_style(),
        px(dpi, 622),
        px(dpi, 477),
        px(dpi, 120),
        px(dpi, 28),
        ID_WM_ADD_BTN,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "添加为手工词条（权重 1），立即写入用户词库；已存在的用户词条或内置词条会被拒绝。",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 514),
        px(dpi, 840),
        px(dpi, 20),
        -1,
    )?;
    let msg_label = words_ctl(
        hwnd,
        hinst,
        font,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 20),
        px(dpi, 540),
        px(dpi, 724),
        px(dpi, 20),
        ID_WM_MSG,
    )?;
    words_ctl(
        hwnd,
        hinst,
        font,
        w!("BUTTON"),
        "关闭",
        dialog_btn_style(),
        px(dpi, 770),
        px(dpi, 552),
        px(dpi, 90),
        px(dpi, 32),
        ID_WM_CLOSE,
    )?;
    let mut d = WordsDialog {
        hwnd,
        owner,
        font,
        font_bold,
        bg_brush,
        search_edit,
        list,
        add_word,
        add_code,
        count_label,
        msg_label,
        rows: Vec::new(),
        msg_is_error: false,
        updating: false,
    };
    set_words_msg(
        &mut d,
        "提示：删除只作用于用户词库，不影响内置词表与词组；智能造词生成的词条同样在列表中。",
        false,
    );
    refresh_words(&mut d);
    Ok(d)
}

fn build_words_dialog(hwnd: HWND, owner: HWND, dpi: u32) -> Result<WordsDialog, String> {
    let font = make_font(dpi, false);
    let font_bold = make_font(dpi, true);
    let bg_brush = unsafe { CreateSolidBrush(colorref(255, 255, 255)) };
    match build_words_controls(hwnd, owner, dpi, font, font_bold, bg_brush) {
        Ok(d) => Ok(d),
        Err(e) => {
            unsafe {
                if !font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
                if !font_bold.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(font_bold.0));
                }
                let _ = DeleteObject(HGDIOBJ(bg_brush.0));
            }
            Err(e)
        }
    }
}

fn open_words_dialog(owner: HWND, dpi: u32) -> Result<(), String> {
    let existing = WORDS_DLG.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|d| d.hwnd))
    });
    if let Some(h) = existing {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
        return Ok(());
    }
    let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let hinst = HINSTANCE(hinst.0);
    ensure_words_class(hinst)?;
    let w = px(dpi, 896);
    let h = px(dpi, 650);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(owner, &mut rc);
    }
    let x = (rc.left + rc.right - w) / 2;
    let y = (rc.top + rc.bottom - h) / 2;
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WORDS_WINDOW_CLASS,
            w!("鹏派五笔 · 用户词库词条管理"),
            WS_OVERLAPPEDWINDOW & !WINDOW_STYLE(0x0002_0000 | 0x0001_0000 | 0x0004_0000),
            x,
            y,
            w,
            h,
            Some(owner),
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("创建词条管理窗口失败: {e}"))?;
    let d = match build_words_dialog(hwnd, owner, dpi) {
        Ok(d) => d,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(e);
        }
    };
    WORDS_DLG.with(|cell| {
        *cell.borrow_mut() = Some(d);
    });
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = EnableWindow(owner, false);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
    }
    Ok(())
}

fn pick_file(owner: HWND, title: &str, filter: &str, save: bool) -> Option<String> {
    let tw = wide(title);
    let filter_w: Vec<u16> = filter
        .split('|')
        .flat_map(|part| part.encode_utf16().chain(std::iter::once(0)))
        .chain(std::iter::once(0))
        .collect();
    let mut buf = [0u16; 1024];
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter_w.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(tw.as_ptr()),
        ..Default::default()
    };
    let flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    ofn.Flags = if save {
        flags | OFN_OVERWRITEPROMPT
    } else {
        flags
    };
    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut ofn).as_bool()
        } else {
            GetOpenFileNameW(&mut ofn).as_bool()
        }
    };
    if !ok {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// 另存文件对话框（默认扩展名 `.ppwb`，带覆盖确认与路径检查）。
fn pick_save_file(owner: HWND, title: &str, filter: &str, default_name: &str) -> Option<String> {
    let tw = wide(title);
    let filter_w: Vec<u16> = filter
        .split('|')
        .flat_map(|part| part.encode_utf16().chain(std::iter::once(0)))
        .chain(std::iter::once(0))
        .collect();
    let ext_w = wide("ppwb");
    let mut buf = [0u16; 1024];
    let max_units = buf.len().saturating_sub(1);
    for (slot, unit) in buf
        .iter_mut()
        .take(max_units)
        .zip(default_name.encode_utf16())
    {
        *slot = unit;
    }
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter_w.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(tw.as_ptr()),
        lpstrDefExt: PCWSTR(ext_w.as_ptr()),
        Flags: OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    let ok = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// 保证另存包路径以 `.ppwb` 结尾（无扩展名或其他扩展名均改为 `.ppwb`）。
fn ensure_ppwb_path(raw: &str) -> std::path::PathBuf {
    let mut path = std::path::PathBuf::from(raw);
    let has = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("ppwb"));
    if !has {
        path.set_extension("ppwb");
    }
    path
}

fn start_import(app: &mut App) {
    if app.import_job.is_some() {
        set_status(app, "导入进行中，请稍候…");
        return;
    }
    let src = PathBuf::from(get_text(app.import_edit).trim());
    if src.as_os_str().is_empty() {
        set_status(app, "导入失败：请先选择要导入的文件");
        return;
    }
    if let Err(e) = dictmgr::check_import_file_size(&src) {
        set_status(app, &format!("导入失败：{e}"));
        return;
    }
    let (Some(user_dir), Some(data_dir)) = (env_user_dir(), env_data_dir()) else {
        set_status(app, "导入失败：无法解析用户/数据目录");
        return;
    };
    let report = data_dir.join(dictmgr::REPORT_FILE);
    let now = unix_now_secs();
    let shared = Arc::new(Mutex::new(ImportShared {
        percent: 0,
        stage: "准备导入".to_string(),
        done: None,
    }));
    let sh2 = Arc::clone(&shared);
    let handle = std::thread::Builder::new()
        .name("pengpai-settings-import".to_string())
        .spawn(move || {
            let sh3 = Arc::clone(&sh2);
            let res = dictmgr::import_file_with_progress(
                &src,
                &user_dir,
                &report,
                now,
                &move |pct, stage| {
                    if let Ok(mut g) = sh3.lock() {
                        if g.done.is_none() {
                            g.percent = pct;
                            g.stage = stage.to_string();
                        }
                    }
                },
            );
            if let Ok(mut g) = sh2.lock() {
                g.percent = 100;
                g.stage = "完成".to_string();
                g.done = Some(match &res {
                    Ok(o) => Ok(o.summary()),
                    Err(e) => Err(e.clone()),
                });
            }
        });
    match handle {
        Ok(h) => {
            app.import_job = Some(ImportJob {
                handle: Some(h),
                shared,
            });
            app.import_last_msg.clear();
            unsafely_set_timer(app.hwnd);
            set_status(app, "导入中…（后台线程，不阻塞输入法）");
            refresh_dict_info(app);
        }
        Err(e) => set_status(app, &format!("导入失败：无法启动后台线程: {e}")),
    }
}

fn unsafely_set_timer(hwnd: HWND) {
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_IMPORT, 50, None);
    }
}

fn poll_import(app: &mut App) {
    let state = {
        let Some(job) = app.import_job.as_ref() else {
            return;
        };
        let Ok(g) = job.shared.lock() else {
            return;
        };
        (g.done.is_some(), g.percent, g.stage.clone())
    };
    let (done, pct, stage) = state;
    if !done {
        let msg = format!("导入中 {}% — {}", pct, stage);
        if msg != app.import_last_msg {
            app.import_last_msg = msg.clone();
            set_status(app, &msg);
            refresh_dict_info(app);
        }
        return;
    }
    let Some(mut job) = app.import_job.take() else {
        return;
    };
    if let Some(h) = job.handle.take() {
        let _ = h.join();
    }
    unsafe {
        let _ = KillTimer(Some(app.hwnd), TIMER_IMPORT);
    }
    let outcome = job
        .shared
        .lock()
        .ok()
        .and_then(|mut g| g.done.take())
        .unwrap_or_else(|| Err("导入线程无结果".to_string()));
    match outcome {
        Ok(summary) => {
            app.import_last_msg = summary.clone();
            set_status(app, &summary);
        }
        Err(e) => {
            app.import_last_msg = format!("导入失败：{e}");
            set_status(app, &app.import_last_msg);
        }
    }
    refresh_dict_info(app);
}

fn do_export(app: &mut App) {
    let path = PathBuf::from(get_text(app.export_edit).trim());
    if path.as_os_str().is_empty() {
        set_status(app, "导出失败：请填写导出文件路径");
        return;
    }
    let Some(user_dir) = env_user_dir() else {
        set_status(app, "导出失败：无法解析用户目录");
        return;
    };
    match dictmgr::export_user_file(&path, &user_dir) {
        Ok(n) => set_status(
            app,
            &format!("导出完成（文本）：{n} 条 → {}", path.display()),
        ),
        Err(e) => set_status(app, &format!("导出失败：{e}")),
    }
}

/// 把当前个人词库导出为 `.ppwb` 扩展包（可在自定义词库列表导入，重装/换机恢复）。
fn do_export_ppwb(app: &mut App) {
    let Some(user_dir) = env_user_dir() else {
        set_status(app, "导出 .ppwb 包失败：无法解析用户目录");
        return;
    };
    let Some(raw) = pick_save_file(
        app.hwnd,
        "导出个人词库为 .ppwb 扩展包",
        "鹏派五笔词库包 (*.ppwb)|*.ppwb",
        "PengPaiWubi-用户词库备份.ppwb",
    ) else {
        return;
    };
    let path = ensure_ppwb_path(&raw);
    match dictmgr::export_user_ppwb_file(&path, &user_dir) {
        Ok(o) => {
            let mut msg = format!(
                "已导出 .ppwb 包：{} 条（{} 字节）→ {}",
                o.exported,
                o.bytes,
                path.display()
            );
            if o.skipped > 0 {
                msg.push_str(&format!(
                    "；跳过 {} 条纯拼音/无五笔编码或不合规词条",
                    o.skipped
                ));
            }
            set_status(app, &msg);
        }
        Err(e) => set_status(app, &format!("导出 .ppwb 包失败：{e}")),
    }
}

/// 把自定义词库列表中选中的 `.ppwb` 包另存副本，便于重装/换机/备份。
fn do_custom_export(app: &mut App) {
    let Some(i) = custom_selected(app) else {
        set_status(app, "请先在列表中选择一项");
        return;
    };
    let src = std::path::PathBuf::from(&app.custom_items[i].path);
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("自定义词库");
    let default_name = format!("{stem}-备份.ppwb");
    let Some(raw) = pick_save_file(
        app.hwnd,
        "导出自定义词库包副本",
        "鹏派五笔词库包 (*.ppwb)|*.ppwb",
        &default_name,
    ) else {
        return;
    };
    let dst = ensure_ppwb_path(&raw);
    match dictmgr::export_custom_ppwb_file(&src, &dst) {
        Ok(n) => set_status(
            app,
            &format!("已导出自定义词库包副本：{n} 字节 → {}", dst.display()),
        ),
        Err(e) => set_status(app, &format!("导出自定义词库包失败：{e}")),
    }
}

fn do_clear_user(app: &mut App) {
    let now = Instant::now();
    let armed = app.clear_armed_until.is_some_and(|until| now <= until);
    if !armed {
        app.clear_armed_until = Some(now + Duration::from_secs(5));
        set_status(app, "再次点击「清空用户词库」确认（5 秒内有效）");
        return;
    }
    app.clear_armed_until = None;
    let Some(user_dir) = env_user_dir() else {
        set_status(app, "清空失败：无法解析用户目录");
        return;
    };
    match dictmgr::clear_user_store(&user_dir) {
        Ok(n) => {
            set_status(
                app,
                &format!("已清空用户词库：{n} 条（写入墓碑防复活，词条不再参与候选）"),
            );
            refresh_dict_info(app);
        }
        Err(e) => set_status(app, &format!("清空失败：{e}")),
    }
}

fn do_view_report(app: &mut App) {
    let Some(data_dir) = env_data_dir() else {
        set_status(app, "无数据目录");
        return;
    };
    let report = data_dir.join(dictmgr::REPORT_FILE);
    if !report.is_file() {
        set_status(app, "尚无导入报告（先执行一次导入）");
        return;
    }
    if std::env::var_os("PP_SETTINGS_NO_LAUNCH").is_some() {
        set_status(app, &format!("报告已生成：{}", report.display()));
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        match std::process::Command::new("notepad.exe")
            .arg(&report)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(_) => set_status(app, &format!("已打开报告：{}", report.display())),
            Err(e) => set_status(app, &format!("打开报告失败：{e}")),
        }
    }
}

fn custom_selected(app: &App) -> Option<usize> {
    let v = unsafe {
        SendMessageW(
            app.custom_list,
            LB_GETCURSEL,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
    }
    .0;
    (v >= 0 && (v as usize) < app.custom_items.len()).then_some(v as usize)
}

fn apply_custom_items(app: &mut App, select: Option<usize>) {
    let prev = app.custom_items.clone();
    let raw = match dictmgr::encode_custom_list(&app.custom_items) {
        Ok(r) => r,
        Err(e) => {
            app.custom_items = prev;
            refresh_custom_list(app, select);
            set_status(app, &format!("未应用：{e}"));
            return;
        }
    };
    match app.settings.apply(&[("dict.custom", raw)]) {
        Ok(()) => {
            refresh_custom_list(app, select);
            set_status(app, "自定义词库列表已更新");
        }
        Err(e) => {
            app.custom_items = prev;
            refresh_custom_list(app, select);
            set_status(app, &format!("未应用：{e}"));
        }
    }
}

fn do_custom_add(app: &mut App) {
    let mut src = PathBuf::from(get_text(app.custom_path).trim());
    if src.as_os_str().is_empty() {
        if let Some(p) = pick_file(
            app.hwnd,
            "选择自定义词库（ppwb）",
            "鹏派五笔词库 (*.ppwb)|*.ppwb|所有文件 (*.*)|*.*",
            false,
        ) {
            src = PathBuf::from(&p);
            set_text(app.custom_path, &p);
        } else {
            return;
        }
    }
    let Some(data_dir) = env_data_dir() else {
        set_status(app, "加入失败：无法解析数据目录");
        return;
    };
    match dictmgr::stage_custom_dict(&src, &data_dir) {
        Ok(staged) => {
            if !app.custom_items.iter().any(|it| it.path == staged) {
                app.custom_items.push(CustomItem {
                    path: staged.clone(),
                    enabled: true,
                });
            }
            let n = app.custom_items.len();
            apply_custom_items(app, Some(n.saturating_sub(1)));
            set_text(app.custom_path, &staged);
        }
        Err(e) => set_status(app, &format!("加入自定义词库失败：{e}")),
    }
}

fn switch_page(app: &mut App, page: usize) {
    let page = page.min(PAGE_COUNT - 1);
    app.page = page;
    set_text(app.title, PAGE_TITLES[page]);
    with_updating(|| {
        for (h, p) in &app.all_controls {
            let cmd = if *p == page || *p == usize::MAX {
                SW_SHOW
            } else {
                SW_HIDE
            };
            unsafe {
                let _ = ShowWindow(*h, cmd);
            }
        }
        for (i, h) in app.page_buttons.iter().enumerate() {
            unsafe {
                let _ = EnableWindow(*h, i != page);
                let _ = InvalidateRect(Some(*h), None, true);
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(app.hwnd), None, false);
        }
    });
    if page == 3 {
        refresh_dict_info(app);
    }
}

fn set_status(app: &App, msg: &str) {
    with_updating(|| set_text(app.status, msg));
}

/// 设置页「启用托盘图标」即时启停同目录 `PengPaiTray.exe`：开启=派生托盘（单实例，重复启动会立即退出）；
/// 关闭=`--exit` 通知托盘移出图标并退出。配置已先原子落盘，新启动的托盘也会按 `tray.enabled` 自检。
fn sync_tray_enabled(enabled: bool) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let tray = dir.join("PengPaiTray.exe");
    if !tray.is_file() {
        return;
    }
    if enabled {
        let _ = std::process::Command::new(&tray).spawn();
    } else {
        let _ = std::process::Command::new(&tray).arg("--exit").status();
    }
}

fn apply_single(app: &mut App, idx: usize) {
    let ctl = app.fields[idx];
    let val = match read_ctl_value(app, idx) {
        Ok(v) => v,
        Err(e) => {
            set_status(app, &format!("未应用：{e}"));
            return;
        }
    };
    let key = ctl.def.key;
    if val == app.settings.value(key) {
        return;
    }
    match app.settings.apply(&[(key, val.clone())]) {
        Ok(()) => {
            let norm = app.settings.value(key);
            // 值未规范化变化时不回写控件：SetWindowTextW 会把 EDIT 光标重置到开头。
            if norm != val {
                set_ctl_value(app, idx, &norm);
            }
            set_status(app, &format!("已应用：{key} = {norm}"));
            if key == "tray.enabled" {
                sync_tray_enabled(norm == "true");
            }
            if app.page == 3 {
                refresh_dict_info(app);
            }
        }
        Err(e) => set_status(app, &format!("未应用：{e}")),
    }
}

fn apply_all(app: &mut App) {
    let mut updates: Vec<(&'static str, String)> = Vec::with_capacity(app.fields.len());
    for i in 0..app.fields.len() {
        match read_ctl_value(app, i) {
            Ok(v) => updates.push((app.fields[i].def.key, v)),
            Err(e) => {
                set_status(app, &format!("未应用：{}: {e}", app.fields[i].def.key));
                return;
            }
        }
    }
    match app.settings.apply(&updates) {
        Ok(()) => {
            let norms: Vec<String> = app
                .fields
                .iter()
                .map(|c| app.settings.value(c.def.key))
                .collect();
            for (i, v) in norms.iter().enumerate() {
                set_ctl_value(app, i, v);
            }
            set_status(app, "已保存并生效（输入法将在 1–2 秒内自动重载）");
            sync_tray_enabled(app.settings.value("tray.enabled") == "true");
            if app.page == 3 {
                refresh_dict_info(app);
            }
        }
        Err(e) => set_status(app, &format!("未应用：{e}")),
    }
}

const PAGE_TITLES: [&str; PAGE_COUNT] = [
    "常规设置",
    "候选设置",
    "按键设置",
    "词库管理",
    "关于鹏派五笔",
];

fn colorref(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

const COL_NAVY: (u8, u8, u8) = (47, 52, 126);
const COL_NAVY_DARK: (u8, u8, u8) = (35, 39, 98);
const COL_ORANGE: (u8, u8, u8) = (255, 128, 0);
const COL_TEXT: (u8, u8, u8) = (32, 39, 52);
const COL_MUTED: (u8, u8, u8) = (112, 121, 138);
const COL_BORDER: (u8, u8, u8) = (205, 211, 222);

fn nav_btn_style() -> WINDOW_STYLE {
    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(0x0000_000B) // BS_OWNERDRAW
}

fn action_btn_style() -> WINDOW_STYLE {
    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(0x0000_000B) // BS_OWNERDRAW
}

fn fill_rect_color(hdc: HDC, rc: &RECT, color: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(color);
        let _ = FillRect(hdc, rc, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

fn frame_rect_color(hdc: HDC, rc: &RECT, color: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(color);
        let _ = FrameRect(hdc, rc, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

fn set_ctl_font(hwnd: HWND, font: HFONT) {
    if !font.0.is_null() {
        unsafe {
            SendMessageW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}

fn ctl_text(hwnd: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got.min(buf.len())])
    }
}

/// 词库页三张卡片：内置词表（只读）/ 用户词库（个人）/ 自定义词库（扩展词库包）。
/// 卡片位置与 build_app_at 中的控件布局使用同一组逻辑坐标，DPI 缩放通过 px() 同步。
fn paint_dict_cards(app: &App, hdc: HDC) {
    const CARDS: [(i32, i32, i32, i32); 3] = [
        (164, 54, 980, 161),
        (164, 164, 980, 388),
        (164, 392, 980, 578),
    ];
    unsafe {
        let border = CreatePen(PS_SOLID, 1, colorref(221, 227, 238));
        let old_brush = SelectObject(hdc, HGDIOBJ(app.bg_brush.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(border.0));
        for (l, t, r, b) in CARDS {
            let _ = RoundRect(
                hdc,
                px(app.dpi, l),
                px(app.dpi, t),
                px(app.dpi, r),
                px(app.dpi, b),
                px(app.dpi, 12),
                px(app.dpi, 12),
            );
        }
        let _ = SelectObject(hdc, old_pen);
        let _ = SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(border.0));
    }
}

fn paint_shell(app: &App, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(app.hwnd, &mut rc);
        let base = if app.page == 3 {
            app.page_brush
        } else {
            app.bg_brush
        };
        let _ = FillRect(hdc, &rc, base);
        let side_w = px(app.dpi, 156);
        let side = RECT {
            left: 0,
            top: 0,
            right: side_w,
            bottom: rc.bottom,
        };
        let _ = FillRect(hdc, &side, app.side_brush);
        let line = RECT {
            left: side_w,
            top: 0,
            right: side_w + 1,
            bottom: rc.bottom,
        };
        let b = CreateSolidBrush(colorref(226, 230, 238));
        let _ = FillRect(hdc, &line, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
        if app.page == 3 {
            paint_dict_cards(app, hdc);
        }
    }
}

fn draw_owner_button(app: &App, dis: &DRAWITEMSTRUCT) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let id = dis.CtlID as i32;
    let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
    let is_nav = (PAGE_BUTTON_BASE..PAGE_BUTTON_BASE + PAGE_COUNT as i32).contains(&id);
    let selected = is_nav && app.page == (id - PAGE_BUTTON_BASE) as usize;
    let is_primary = matches!(
        id,
        ID_APPLY | ID_IMPORT_RUN | ID_CUSTOM_ADD | ID_MANAGE_WORDS
    );
    let (bg, fg, border, bold) = if is_nav {
        if selected {
            (COL_NAVY, (255, 255, 255), None, true)
        } else if disabled {
            ((244, 246, 250), COL_MUTED, None, false)
        } else {
            ((244, 246, 250), COL_TEXT, None, false)
        }
    } else if disabled {
        (
            (233, 236, 242),
            (154, 163, 178),
            Some((214, 219, 228)),
            false,
        )
    } else if is_primary {
        if pressed {
            (COL_NAVY_DARK, (255, 255, 255), None, true)
        } else {
            (COL_NAVY, (255, 255, 255), None, true)
        }
    } else if pressed {
        ((236, 239, 246), COL_TEXT, Some(COL_BORDER), false)
    } else {
        ((255, 255, 255), COL_TEXT, Some(COL_BORDER), false)
    };
    fill_rect_color(hdc, &rc, colorref(bg.0, bg.1, bg.2));
    if let Some(bd) = border {
        frame_rect_color(hdc, &rc, colorref(bd.0, bd.1, bd.2));
    } else if is_nav && selected {
        // 左侧橙色指示条（品牌橙），强化当前页选中态。
        let bar = RECT {
            left: rc.left + px(app.dpi, 3),
            top: rc.top + px(app.dpi, 8),
            bottom: rc.bottom - px(app.dpi, 8),
            right: rc.left + px(app.dpi, 6),
        };
        fill_rect_color(
            hdc,
            &bar,
            colorref(COL_ORANGE.0, COL_ORANGE.1, COL_ORANGE.2),
        );
    }
    let mut units: Vec<u16> = ctl_text(dis.hwndItem).encode_utf16().collect();
    if !units.is_empty() {
        unsafe {
            let old = SelectObject(
                hdc,
                HGDIOBJ(if bold { app.font_bold.0 } else { app.font.0 }),
            );
            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SetTextColor(hdc, colorref(fg.0, fg.1, fg.2));
            let mut r = rc;
            let fmt = windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
            );
            let _ = DrawTextW(hdc, &mut units, &mut r, fmt);
            let _ = SelectObject(hdc, old);
        }
    }
}

fn build_app(hwnd: HWND, page: usize) -> Result<App, String> {
    build_app_at(hwnd, page, None, None)
}

/// 在指定 DPI 构建整套设置页控件（首次创建与 WM_DPICHANGED 重建共用）。
fn build_app_at(
    hwnd: HWND,
    page: usize,
    dpi_override: Option<u32>,
    settings: Option<Settings>,
) -> Result<App, String> {
    let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let hinst = HINSTANCE(hinst.0);
    let raw_dpi = dpi_override.unwrap_or_else(|| unsafe { GetDpiForWindow(hwnd) });
    let dpi = if raw_dpi == 0 {
        96
    } else {
        raw_dpi.clamp(96, 480)
    };
    let font = make_font(dpi, false);
    let font_bold = make_font(dpi, true);
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }.ok();
    let cw = rect.right - rect.left;
    let ch = rect.bottom - rect.top;
    let (bg_brush, page_brush, side_brush) = unsafe {
        (
            CreateSolidBrush(colorref(255, 255, 255)),
            CreateSolidBrush(colorref(244, 246, 250)),
            CreateSolidBrush(colorref(244, 246, 250)),
        )
    };
    let mut app = App {
        hwnd,
        settings: settings.unwrap_or_else(Settings::load),
        page,
        dpi,
        font,
        font_bold,
        bg_brush,
        page_brush,
        side_brush,
        fields: Vec::new(),
        all_controls: Vec::new(),
        page_buttons: [HWND::default(); PAGE_COUNT],
        apply_btn: HWND::default(),
        close_btn: HWND::default(),
        status: HWND::default(),
        open_data: HWND::default(),
        open_user: HWND::default(),
        dict_info: HWND::default(),
        user_info: HWND::default(),
        about_logo: HWND::default(),
        brand_icon: HWND::default(),
        about: HWND::default(),
        title: HWND::default(),
        brand_title: HWND::default(),
        brand_sub: HWND::default(),
        import_edit: HWND::default(),
        import_browse: HWND::default(),
        import_btn: HWND::default(),
        reset_cand_btn: HWND::default(),
        export_edit: HWND::default(),
        export_btn: HWND::default(),
        clear_btn: HWND::default(),
        report_btn: HWND::default(),
        custom_list: HWND::default(),
        custom_path: HWND::default(),
        custom_up: HWND::default(),
        custom_down: HWND::default(),
        custom_remove: HWND::default(),
        custom_toggle: HWND::default(),
        custom_add: HWND::default(),
        custom_items: Vec::new(),
        import_job: None,
        import_last_msg: String::new(),
        clear_armed_until: None,
    };
    // ---- 左侧品牌区 ----
    let brand_icon = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0000_0003), // SS_ICON
        px(dpi, 16),
        px(dpi, 24),
        px(dpi, 38),
        px(dpi, 38),
        106,
        usize::MAX,
    )?;
    app.brand_icon = brand_icon;
    let hic = load_app_icon(hinst, px(dpi, 38), px(dpi, 38));
    if !hic.0.is_null() {
        unsafe {
            SendMessageW(
                brand_icon,
                STM_SETICON,
                Some(WPARAM(hic.0 as usize)),
                Some(LPARAM(0)),
            );
        }
    }
    app.brand_title = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "鹏派五笔",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 62),
        px(dpi, 23),
        px(dpi, 90),
        px(dpi, 26),
        -1,
        usize::MAX,
    )?;
    set_ctl_font(app.brand_title, app.font_bold);
    app.brand_sub = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "输入法设置",
        WS_CHILD | WS_VISIBLE,
        px(dpi, 63),
        px(dpi, 48),
        px(dpi, 90),
        px(dpi, 18),
        -1,
        usize::MAX,
    )?;
    // ---- 左侧页导航（自绘） ----
    for (i, name) in PAGE_NAMES.iter().enumerate() {
        let h = add_ctl(
            &mut app,
            hwnd,
            hinst,
            w!("BUTTON"),
            name,
            nav_btn_style(),
            px(dpi, 12),
            px(dpi, 88 + 44 * i as i32),
            px(dpi, 132),
            px(dpi, 38),
            PAGE_BUTTON_BASE + i as i32,
            usize::MAX,
        )?;
        app.page_buttons[i] = h;
    }
    // ---- 内容区标题 ----
    let x0 = px(dpi, 176);
    app.title = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 18),
        px(dpi, 760),
        px(dpi, 32),
        ID_PAGE_TITLE,
        usize::MAX,
    )?;
    set_ctl_font(app.title, app.font_bold);
    // ---- 字段（两列） ----
    let col_w = px(dpi, 388);
    let y0 = px(dpi, 58);
    let row_h = px(dpi, 36);
    let ctl_w = px(dpi, 170);
    for def in FIELDS.iter().copied() {
        let mut cx = x0 + def.col * col_w;
        let cy = y0 + def.row * row_h;
        // 「四码唯一自动上屏」右侧并排「四码连打首选上屏」：两项共用左列第 5 行，收窄宽度防重叠。
        let mut check_w = px(dpi, 340);
        if def.id == 206 {
            check_w = px(dpi, 170);
        } else if def.id == 220 {
            cx = x0 + px(dpi, 176);
            check_w = px(dpi, 196);
        }
        let hwnd = match def.kind {
            FieldKind::Check => add_ctl(
                &mut app,
                hwnd,
                hinst,
                w!("BUTTON"),
                def.label,
                check_style(),
                cx,
                cy,
                check_w,
                px(dpi, 26),
                def.id,
                def.page,
            )?,
            FieldKind::Combo(_) => {
                add_ctl(
                    &mut app,
                    hwnd,
                    hinst,
                    w!("STATIC"),
                    def.label,
                    WS_CHILD | WS_VISIBLE,
                    cx,
                    cy + px(dpi, 4),
                    px(dpi, 132),
                    px(dpi, 22),
                    -1,
                    def.page,
                )?;
                add_ctl(
                    &mut app,
                    hwnd,
                    hinst,
                    w!("COMBOBOX"),
                    "",
                    combo_style(),
                    cx + px(dpi, 136),
                    cy,
                    ctl_w,
                    px(dpi, 200),
                    def.id,
                    def.page,
                )?
            }
            FieldKind::Edit => {
                add_ctl(
                    &mut app,
                    hwnd,
                    hinst,
                    w!("STATIC"),
                    def.label,
                    WS_CHILD | WS_VISIBLE,
                    cx,
                    cy + px(dpi, 4),
                    px(dpi, 132),
                    px(dpi, 22),
                    -1,
                    def.page,
                )?;
                add_ctl(
                    &mut app,
                    hwnd,
                    hinst,
                    w!("EDIT"),
                    "",
                    edit_style(),
                    cx + px(dpi, 136),
                    cy + px(dpi, 1),
                    ctl_w,
                    px(dpi, 24),
                    def.id,
                    def.page,
                )?
            }
        };
        app.fields.push(FieldCtl { def, hwnd });
        if let FieldKind::Combo(opts) = def.kind {
            for o in opts {
                let w = wide(o.label);
                unsafe {
                    SendMessageW(
                        hwnd,
                        CB_ADDSTRING,
                        Some(WPARAM(0)),
                        Some(LPARAM(w.as_ptr() as isize)),
                    );
                }
            }
        }
    }
    // 候选页：恢复候选窗跟随光标（清除 candidate.x/y）
    app.reset_cand_btn = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "恢复候选窗跟随光标",
        action_btn_style(),
        x0,
        y0 + px(dpi, 6 * 36),
        px(dpi, 184),
        px(dpi, 32),
        ID_RESET_CAND,
        1,
    )?;
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "提示：按住候选窗任意位置拖动可固定到新位置；此按钮恢复光标跟随。",
        WS_CHILD | WS_VISIBLE,
        x0 + px(dpi, 196),
        y0 + px(dpi, 6 * 36 + 6),
        px(dpi, 580),
        px(dpi, 22),
        -1,
        1,
    )?;

    // ---- 词库页（page 3）----
    let note_id = -1;
    let card_title_1 = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "内置词库（只读）",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 58),
        px(dpi, 500),
        px(dpi, 20),
        note_id,
        3,
    )?;
    set_ctl_font(card_title_1, app.font_bold);
    app.dict_info = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 77),
        px(dpi, 788),
        px(dpi, 80),
        ID_DICT_INFO,
        3,
    )?;
    let card_title_2 = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "用户词库（个人词库）",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 170),
        px(dpi, 500),
        px(dpi, 20),
        note_id,
        3,
    )?;
    set_ctl_font(card_title_2, app.font_bold);
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "学习、智能造词、手工词条与所有导入都合并到个人词库；上方内置词表只读。\r\n换机/重装请用「导出 .ppwb 包…」；删除单条仅影响本词库，「清空」会清空整个词库。",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 191),
        px(dpi, 788),
        px(dpi, 38),
        note_id,
        3,
    )?;
    app.user_info = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 230),
        px(dpi, 788),
        px(dpi, 38),
        ID_USER_INFO,
        3,
    )?;
    // 文本词库（.txt/.csv）
    let y_user = px(dpi, 269);
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "文本词库(.txt)：",
        WS_CHILD | WS_VISIBLE,
        x0,
        y_user + px(dpi, 4),
        px(dpi, 112),
        px(dpi, 22),
        -1,
        3,
    )?;
    app.import_edit = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("EDIT"),
        "",
        edit_style(),
        x0 + px(dpi, 120),
        y_user,
        px(dpi, 470),
        px(dpi, 24),
        ID_IMPORT_PATH,
        3,
    )?;
    app.import_browse = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "浏览…",
        action_btn_style(),
        x0 + px(dpi, 598),
        y_user,
        px(dpi, 64),
        px(dpi, 26),
        ID_IMPORT_BROWSE,
        3,
    )?;
    app.import_btn = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "导入文本词库",
        action_btn_style(),
        x0 + px(dpi, 670),
        y_user,
        px(dpi, 120),
        px(dpi, 26),
        ID_IMPORT_RUN,
        3,
    )?;
    // 导出行
    let y_exp = px(dpi, 297);
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "文本导出到：",
        WS_CHILD | WS_VISIBLE,
        x0,
        y_exp + px(dpi, 4),
        px(dpi, 112),
        px(dpi, 22),
        -1,
        3,
    )?;
    app.export_edit = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("EDIT"),
        "",
        edit_style(),
        x0 + px(dpi, 120),
        y_exp,
        px(dpi, 410),
        px(dpi, 24),
        ID_EXPORT_PATH,
        3,
    )?;
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "导出 .ppwb 包…",
        action_btn_style(),
        x0 + px(dpi, 538),
        y_exp,
        px(dpi, 124),
        px(dpi, 26),
        ID_EXPORT_PPWB,
        3,
    )?;
    app.export_btn = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "导出文本(.txt)",
        action_btn_style(),
        x0 + px(dpi, 670),
        y_exp,
        px(dpi, 120),
        px(dpi, 26),
        ID_EXPORT_RUN,
        3,
    )?;
    // 清空 / 查看报告 / 打开目录
    let y_act = px(dpi, 326);
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "管理用户词条…",
        action_btn_style(),
        x0,
        y_act,
        px(dpi, 136),
        px(dpi, 28),
        ID_MANAGE_WORDS,
        3,
    )?;
    app.clear_btn = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "清空用户词库（点两次确认）",
        action_btn_style(),
        x0 + px(dpi, 144),
        y_act,
        px(dpi, 206),
        px(dpi, 28),
        ID_CLEAR_USER,
        3,
    )?;
    app.report_btn = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "查看报告",
        action_btn_style(),
        x0 + px(dpi, 358),
        y_act,
        px(dpi, 88),
        px(dpi, 28),
        ID_VIEW_REPORT,
        3,
    )?;
    app.open_data = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "打开数据目录",
        action_btn_style(),
        x0 + px(dpi, 454),
        y_act,
        px(dpi, 112),
        px(dpi, 28),
        ID_OPEN_DATA,
        3,
    )?;
    app.open_user = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "打开用户词库",
        action_btn_style(),
        x0 + px(dpi, 574),
        y_act,
        px(dpi, 112),
        px(dpi, 28),
        ID_OPEN_USER,
        3,
    )?;
    // 自定义词库区
    let card_title_3 = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "自定义词库（.ppwb 扩展词库包）",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 398),
        px(dpi, 500),
        px(dpi, 20),
        -1,
        3,
    )?;
    set_ctl_font(card_title_3, app.font_bold);
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "这里是鹏派扩展词库包（.ppwb）：用上方「导出 .ppwb 包…」备份个人词库，也可导入已有或他人分享的包。\r\n上移/下移决定启用后的候选优先级；启用/停用针对整包，移除不删文件；通用文本词库请先用上方导入。",
        WS_CHILD | WS_VISIBLE,
        x0,
        px(dpi, 418),
        px(dpi, 788),
        px(dpi, 38),
        -1,
        3,
    )?;
    let y_list = px(dpi, 462);
    app.custom_list = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("LISTBOX"),
        "",
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x00A0_0001),
        x0,
        y_list,
        px(dpi, 560),
        px(dpi, 70),
        ID_CUSTOM_LIST,
        3,
    )?;
    let bx = x0 + px(dpi, 572);
    let bx2 = x0 + px(dpi, 680);
    app.custom_up = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "上移",
        action_btn_style(),
        bx,
        y_list,
        px(dpi, 100),
        px(dpi, 24),
        ID_CUSTOM_UP,
        3,
    )?;
    app.custom_down = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "下移",
        action_btn_style(),
        bx2,
        y_list,
        px(dpi, 100),
        px(dpi, 24),
        ID_CUSTOM_DOWN,
        3,
    )?;
    app.custom_remove = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "移除",
        action_btn_style(),
        bx,
        y_list + px(dpi, 28),
        px(dpi, 100),
        px(dpi, 24),
        ID_CUSTOM_REMOVE,
        3,
    )?;
    app.custom_toggle = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "启用/停用",
        action_btn_style(),
        bx2,
        y_list + px(dpi, 28),
        px(dpi, 100),
        px(dpi, 24),
        ID_CUSTOM_TOGGLE,
        3,
    )?;
    let y_path = px(dpi, 536);
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "词库文件：",
        WS_CHILD | WS_VISIBLE,
        x0,
        y_path + px(dpi, 4),
        px(dpi, 72),
        px(dpi, 20),
        -1,
        3,
    )?;
    app.custom_path = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("EDIT"),
        "",
        edit_style(),
        x0 + px(dpi, 76),
        y_path,
        px(dpi, 426),
        px(dpi, 24),
        ID_CUSTOM_PATH,
        3,
    )?;
    app.custom_add = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "导入 .ppwb 到列表",
        action_btn_style(),
        x0 + px(dpi, 630),
        y_path,
        px(dpi, 160),
        px(dpi, 26),
        ID_CUSTOM_ADD,
        3,
    )?;
    add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "导出选中包…",
        action_btn_style(),
        x0 + px(dpi, 510),
        y_path,
        px(dpi, 112),
        px(dpi, 26),
        ID_CUSTOM_EXPORT,
        3,
    )?;
    // ---- 关于页（page 4）----
    let y0 = px(dpi, 58);
    let logo_px = px(dpi, 72);
    app.about_logo = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0000_0003 | 0x0000_0200),
        x0,
        y0,
        logo_px,
        logo_px,
        ID_ABOUT_LOGO,
        4,
    )?;
    let hicon = load_app_icon(hinst, logo_px, logo_px);
    if !hicon.0.is_null() {
        unsafe {
            SendMessageW(
                app.about_logo,
                STM_SETICON,
                Some(WPARAM(hicon.0 as usize)),
                Some(LPARAM(0)),
            );
        }
    }
    let about_text = format!(
        "{APP_NAME}\r\n版本 {}（Rust / TSF）\r\n\r\n86 版五笔输入法：支持五笔拼音混输、自绘候选窗与状态栏、本地用户词库。\r\n\r\n配置与词库默认保存在本机（%APPDATA%\\PengPaiWubi）。\r\n当前版本无需注册账号，核心输入功能可离线使用，不包含广告或遥测组件。\r\n首次运行会初始化本地用户词库；内置五笔/拼音基础词典随安装包提供。\r\n五笔码表 rime-wubi（LGPL-3.0-only）\r\n拼音词表 rime-pinyin-simp（Apache-2.0）+ pinyin-data（MIT）\r\n界面为鹏派五笔项目自绘；品牌名称与标识归项目权利人所有。\r\n开源许可证：GNU GPL v3（详见随附 LICENSE）\r\n项目主页：https://gitee.com/coolglay/pengpai-wubi\r\n",
        env!("CARGO_PKG_VERSION")
    );
    app.about = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        &about_text,
        WS_CHILD | WS_VISIBLE,
        x0 + px(dpi, 92),
        y0,
        px(dpi, 700),
        px(dpi, 360),
        ID_ABOUT,
        4,
    )?;
    // ---- 底部状态/应用/关闭 ----
    let by = ch - px(dpi, 50);
    app.status = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0000_2000),
        px(dpi, 24),
        by - px(dpi, 10),
        cw - px(dpi, 220),
        px(dpi, 50),
        ID_STATUS,
        usize::MAX,
    )?;
    app.apply_btn = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "应用",
        action_btn_style(),
        cw - px(dpi, 190),
        by,
        px(dpi, 80),
        px(dpi, 34),
        ID_APPLY,
        usize::MAX,
    )?;
    app.close_btn = add_ctl(
        &mut app,
        hwnd,
        hinst,
        w!("BUTTON"),
        "关闭",
        action_btn_style(),
        cw - px(dpi, 102),
        by,
        px(dpi, 80),
        px(dpi, 34),
        ID_CLOSE,
        usize::MAX,
    )?;
    // 初始值填充
    with_updating(|| {
        for i in 0..app.fields.len() {
            let key = app.fields[i].def.key;
            let v = app.settings.value(key);
            set_ctl_value(&mut app, i, &v);
        }
    });
    let path_txt = app
        .settings
        .path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "未配置路径".to_string());
    let init_msg = match &app.settings.last_error {
        Some(e) => format!("{e}（当前使用默认值） · {path_txt}"),
        None => format!("配置：{path_txt}"),
    };
    set_text(app.status, &init_msg);
    if let Some(data) = env_data_dir() {
        set_text(
            app.export_edit,
            &data.join("user-export.txt").display().to_string(),
        );
    }
    switch_page(&mut app, page);
    Ok(app)
}

fn find_field_index(app: &App, id: i32) -> Option<usize> {
    app.fields.iter().position(|c| c.def.id == id)
}

fn handle_command(app: &mut App, id: i32, code: u32) {
    if (PAGE_BUTTON_BASE..PAGE_BUTTON_BASE + PAGE_COUNT as i32).contains(&id) {
        if code == BN_CLICKED {
            switch_page(app, (id - PAGE_BUTTON_BASE) as usize);
        }
        return;
    }
    match id {
        ID_APPLY => {
            if code == BN_CLICKED {
                apply_all(app);
            }
            return;
        }
        ID_CLOSE => {
            if code == BN_CLICKED {
                unsafe {
                    // 异步投递 WM_CLOSE：先释放 APP 的可变借用，再走正常销毁/清理。
                    let _ = PostMessageW(Some(app.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
        ID_OPEN_DATA => {
            if code == BN_CLICKED {
                let res = env_data_dir()
                    .ok_or_else(|| "APPDATA 不可用".to_string())
                    .and_then(|p| open_folder(&p));
                match res {
                    Ok(()) => set_status(app, "已打开数据目录"),
                    Err(e) => {
                        set_status(app, &format!("打开失败：{e}"));
                        return;
                    }
                }
                refresh_dict_info(app);
            }
            return;
        }
        ID_OPEN_USER => {
            if code == BN_CLICKED {
                let res = env_user_dir()
                    .ok_or_else(|| "APPDATA 不可用".to_string())
                    .and_then(|p| open_folder(&p));
                match res {
                    Ok(()) => set_status(app, "已打开用户词库目录"),
                    Err(e) => {
                        set_status(app, &format!("打开失败：{e}"));
                        return;
                    }
                }
                refresh_dict_info(app);
            }
            return;
        }
        ID_IMPORT_BROWSE => {
            if code == BN_CLICKED {
                if let Some(p) = pick_file(
                    app.hwnd,
                    "选择文本词库（.txt/.csv）",
                    "文本词库 (*.txt;*.csv)|*.txt;*.csv|所有文件 (*.*)|*.*",
                    false,
                ) {
                    set_text(app.import_edit, &p);
                }
            }
            return;
        }
        ID_IMPORT_RUN => {
            if code == BN_CLICKED {
                start_import(app);
            }
            return;
        }
        ID_RESET_CAND => {
            if code == BN_CLICKED {
                let updates = [
                    ("candidate.x", String::new()),
                    ("candidate.y", String::new()),
                ];
                match app.settings.apply(&updates) {
                    Ok(()) => {
                        set_status(app, "已恢复候选窗跟随光标（输入法将在 1–2 秒内自动重载）")
                    }
                    Err(e) => set_status(app, &format!("未应用：{e}")),
                }
            }
            return;
        }
        ID_EXPORT_RUN => {
            if code == BN_CLICKED {
                do_export(app);
            }
            return;
        }
        ID_EXPORT_PPWB => {
            if code == BN_CLICKED {
                do_export_ppwb(app);
            }
            return;
        }
        ID_CLEAR_USER => {
            if code == BN_CLICKED {
                do_clear_user(app);
            }
            return;
        }
        ID_MANAGE_WORDS => {
            if code == BN_CLICKED {
                if let Err(e) = open_words_dialog(app.hwnd, app.dpi) {
                    set_status(app, &format!("打开词条管理失败：{e}"));
                }
            }
            return;
        }
        ID_VIEW_REPORT => {
            if code == BN_CLICKED {
                do_view_report(app);
            }
            return;
        }
        ID_CUSTOM_UP | ID_CUSTOM_DOWN | ID_CUSTOM_REMOVE | ID_CUSTOM_TOGGLE | ID_CUSTOM_ADD
        | ID_CUSTOM_EXPORT => {
            if code != BN_CLICKED {
                return;
            }
            match id {
                ID_CUSTOM_ADD => do_custom_add(app),
                ID_CUSTOM_EXPORT => do_custom_export(app),
                ID_CUSTOM_TOGGLE => {
                    if let Some(i) = custom_selected(app) {
                        app.custom_items[i].enabled = !app.custom_items[i].enabled;
                        apply_custom_items(app, Some(i));
                    } else {
                        set_status(app, "请先在列表中选择一项");
                    }
                }
                ID_CUSTOM_UP => {
                    if let Some(i) = custom_selected(app) {
                        if i > 0 {
                            app.custom_items.swap(i, i - 1);
                            apply_custom_items(app, Some(i - 1));
                        }
                    } else {
                        set_status(app, "请先在列表中选择一项");
                    }
                }
                ID_CUSTOM_DOWN => {
                    if let Some(i) = custom_selected(app) {
                        if i + 1 < app.custom_items.len() {
                            app.custom_items.swap(i, i + 1);
                            apply_custom_items(app, Some(i + 1));
                        }
                    } else {
                        set_status(app, "请先在列表中选择一项");
                    }
                }
                ID_CUSTOM_REMOVE => {
                    if let Some(i) = custom_selected(app) {
                        app.custom_items.remove(i);
                        apply_custom_items(
                            app,
                            Some(i.min(app.custom_items.len().saturating_sub(1))),
                        );
                    } else {
                        set_status(app, "请先在列表中选择一项");
                    }
                }
                _ => {}
            }
            return;
        }
        _ => {}
    }
    if let Some(idx) = find_field_index(app, id) {
        let kind = app.fields[idx].def.kind;
        let trigger = match kind {
            FieldKind::Check => code == BN_CLICKED,
            FieldKind::Combo(_) => code == CBN_SELCHANGE,
            // 文本输入只在失焦时提交，避免逐字符写盘/热重载与光标干扰；回车/应用由按钮路径处理。
            FieldKind::Edit => code == EN_KILLFOCUS,
        };
        if trigger {
            apply_single(app, idx);
        }
    }
}

fn delete_app_gdi(app: &App) {
    unsafe {
        if !app.font.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(app.font.0));
        }
        if !app.font_bold.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(app.font_bold.0));
        }
        let _ = DeleteObject(HGDIOBJ(app.bg_brush.0));
        let _ = DeleteObject(HGDIOBJ(app.page_brush.0));
        let _ = DeleteObject(HGDIOBJ(app.side_brush.0));
    }
}

/// L-02：DPI 变化时按新 DPI 重建全部控件/字体/刷子，保留当前页、字段可见值、状态文本、
/// 自定义词库输入框与在飞导入任务；销毁旧子控件必须在释放其字体/画刷之前。
fn rebuild_for_dpi(hwnd: HWND, new_dpi: u32) {
    let old = APP.with(|cell| cell.borrow_mut().take());
    let Some(mut old) = old else {
        return;
    };
    let page = old.page;
    let status_text = get_text(old.status);
    let custom_path_text = get_text(old.custom_path);
    let saved_values: Vec<(usize, String)> = (0..old.fields.len())
        .filter_map(|i| read_ctl_value(&old, i).ok().map(|v| (i, v)))
        .collect();
    let import_job = old.import_job.take();
    let import_last_msg = std::mem::take(&mut old.import_last_msg);
    let clear_armed_until = old.clear_armed_until;
    with_updating(|| {
        for (h, _) in old.all_controls.drain(..) {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    });
    delete_app_gdi(&old);
    let settings = old.settings;
    match build_app_at(hwnd, page, Some(new_dpi), Some(settings)) {
        Ok(mut new_app) => {
            with_updating(|| {
                for (i, v) in saved_values {
                    if i < new_app.fields.len() {
                        set_ctl_value(&mut new_app, i, &v);
                    }
                }
            });
            new_app.import_job = import_job;
            new_app.import_last_msg = import_last_msg;
            new_app.clear_armed_until = clear_armed_until;
            set_text(new_app.status, &status_text);
            if !custom_path_text.is_empty() {
                set_text(new_app.custom_path, &custom_path_text);
            }
            APP.with(|cell| {
                *cell.borrow_mut() = Some(new_app);
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
        }
        Err(e) => {
            eprintln!("settings DPI rebuild failed: {e}");
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// WM_SETTINGCHANGE：工作区（任务栏移动/缩放）变化后把窗口夹回可用工作区，避免标题栏/底部按钮越界。
fn clamp_window_to_work_area(hwnd: HWND) {
    let mut wa = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut wa as *mut _ as *mut c_void),
            Default::default(),
        )
    }
    .is_ok();
    if !ok || wa.right <= wa.left || wa.bottom <= wa.top {
        return;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let max_w = wa.right - wa.left;
    let max_h = wa.bottom - wa.top;
    let w = (rc.right - rc.left).min(max_w).max(1);
    let h = (rc.bottom - rc.top).min(max_h).max(1);
    let x = rc.left.min(wa.right - w).max(wa.left);
    let y = rc.top.min(wa.bottom - h).max(wa.top);
    if x != rc.left || y != rc.top || w != rc.right - rc.left || h != rc.bottom - rc.top {
        unsafe {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if UPDATING.with(|u| u.get()) {
                return LRESULT(0);
            }
            APP.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        handle_command(app, id, code);
                    }
                }
            });
            LRESULT(0)
        }
        WM_DRAWITEM => {
            if lparam.0 != 0 {
                APP.with(|cell| {
                    if let Ok(guard) = cell.try_borrow() {
                        if let Some(app) = guard.as_ref() {
                            let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                            draw_owner_button(app, dis);
                        }
                    }
                });
            }
            LRESULT(1)
        }
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut c_void);
            APP.with(|cell| {
                if let Ok(guard) = cell.try_borrow() {
                    if let Some(app) = guard.as_ref() {
                        paint_shell(app, hdc);
                    }
                }
            });
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let painted = APP.with(|cell| {
                if let Ok(guard) = cell.try_borrow() {
                    if let Some(app) = guard.as_ref() {
                        paint_shell(app, hdc);
                        return true;
                    }
                }
                false
            });
            if !painted {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let b = HBRUSH(GetStockObject(WHITE_BRUSH).0);
                let _ = FillRect(hdc, &rc, b);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let ctl = HWND(lparam.0 as *mut c_void);
            let mut result = LRESULT(0);
            APP.with(|cell| {
                if let Ok(guard) = cell.try_borrow() {
                    if let Some(app) = guard.as_ref() {
                        let is_static = msg == WM_CTLCOLORSTATIC;
                        // 侧栏品牌位也是透明图标：静态控件背景必须用侧栏底色（原先落 bg_brush 白底，
                        // 透明区域会露出白色方块）；标题/副标题与图标共用侧栏背景刷。
                        let in_dict_card = app.page == 3
                            && app.all_controls.iter().any(|(h, p)| *h == ctl && *p == 3);
                        let (brush, fg) =
                            if is_static && (ctl == app.brand_title || ctl == app.brand_icon) {
                                (app.side_brush, colorref(COL_NAVY.0, COL_NAVY.1, COL_NAVY.2))
                            } else if is_static && ctl == app.brand_sub {
                                (
                                    app.side_brush,
                                    colorref(COL_MUTED.0, COL_MUTED.1, COL_MUTED.2),
                                )
                            } else if is_static && app.page == 3 && !in_dict_card {
                                (app.page_brush, colorref(COL_TEXT.0, COL_TEXT.1, COL_TEXT.2))
                            } else {
                                (app.bg_brush, colorref(COL_TEXT.0, COL_TEXT.1, COL_TEXT.2))
                            };
                        let _ = SetBkMode(hdc, TRANSPARENT);
                        let _ = SetTextColor(hdc, fg);
                        result = LRESULT(brush.0 as isize);
                    }
                }
            });
            result
        }
        WM_TIMER => {
            if wparam.0 == TIMER_IMPORT {
                APP.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut() {
                        if let Some(app) = guard.as_mut() {
                            poll_import(app);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let words_hwnd = WORDS_DLG.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|d| d.hwnd))
            });
            if let Some(h) = words_hwnd {
                let _ = unsafe { DestroyWindow(h) };
            }
            APP.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        if let Some(job) = app.import_job.take() {
                            if let Some(h) = job.handle {
                                let _ = h.join();
                            }
                        }
                        if !app.font.0.is_null() {
                            let _ = unsafe { DeleteObject(HGDIOBJ(app.font.0)) };
                        }
                        if !app.font_bold.0.is_null() {
                            let _ = unsafe { DeleteObject(HGDIOBJ(app.font_bold.0)) };
                        }
                        let _ = unsafe { DeleteObject(HGDIOBJ(app.bg_brush.0)) };
                        let _ = unsafe { DeleteObject(HGDIOBJ(app.page_brush.0)) };
                        let _ = unsafe { DeleteObject(HGDIOBJ(app.side_brush.0)) };
                    }
                    *guard = None;
                }
            });
            destroy_owned_icons();
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (((wparam.0 >> 16) & 0xFFFF) as u32).clamp(96, 480);
            if lparam.0 != 0 {
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                let w = suggested.right - suggested.left;
                let h = suggested.bottom - suggested.top;
                if w > 0 && h > 0 {
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            suggested.left,
                            suggested.top,
                            w,
                            h,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
            rebuild_for_dpi(hwnd, new_dpi);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let current_dpi = APP.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|a| a.dpi))
            });
            let actual_dpi = unsafe { GetDpiForWindow(hwnd) }.clamp(96, 480);
            if current_dpi.is_some_and(|d| d != actual_dpi) {
                rebuild_for_dpi(hwnd, actual_dpi);
            } else if current_dpi.is_some() {
                let skip = unsafe { IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() };
                if !skip {
                    clamp_window_to_work_area(hwnd);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SIZE | WM_CREATE => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 启动设置窗口并进入消息循环；返回进程退出码。
pub fn run(initial_page: usize) -> i32 {
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => HINSTANCE(h.0),
        Err(_) => return 1,
    };
    if let Err(e) = ensure_class(hinst) {
        let _ = e;
        destroy_owned_icons();
        return 1;
    }
    let dpi = unsafe { GetDpiForSystem() };
    let scale = |v: i32| -> i32 { ((v as f32) * dpi as f32 / 96.0).round() as i32 };
    let mut w = scale(1000);
    let mut h = scale(680);
    let mut x = (unsafe { GetSystemMetrics(SM_CXSCREEN) } - w) / 2;
    let mut y = (unsafe { GetSystemMetrics(SM_CYSCREEN) } - h) / 2;
    let mut wa = RECT::default();
    if unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut wa as *mut _ as *mut c_void),
            Default::default(),
        )
    }
    .is_ok()
        && wa.right > wa.left
        && wa.bottom > wa.top
    {
        let max_w = wa.right - wa.left;
        let max_h = wa.bottom - wa.top;
        w = w.min(max_w);
        h = h.min(max_h);
        x = wa.left + (max_w - w) / 2;
        y = wa.top + (max_h - h) / 2;
    }
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WINDOW_CLASS,
            w!("鹏派五笔 设置"),
            // 固定窗口：去掉最大化/最小化/可调边框（控件按固定布局排布）
            WS_OVERLAPPEDWINDOW & !WINDOW_STYLE(0x0002_0000 | 0x0001_0000 | 0x0004_0000),
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            destroy_owned_icons();
            return 1;
        }
    };
    let app = match build_app(hwnd, initial_page.min(PAGE_COUNT - 1)) {
        Ok(a) => a,
        Err(_) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return 1;
        }
    };
    APP.with(|cell| *cell.borrow_mut() = Some(app));
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
    }
    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    destroy_owned_icons();
    0
}

#[cfg(test)]
mod tests {
    use super::parse_page;

    #[test]
    fn page_aliases_parse() {
        assert_eq!(parse_page("general"), 0);
        assert_eq!(parse_page("settings"), 0);
        assert_eq!(parse_page("常规"), 0);
        assert_eq!(parse_page("candidate"), 1);
        assert_eq!(parse_page("候选"), 1);
        assert_eq!(parse_page("keys"), 2);
        assert_eq!(parse_page("按键"), 2);
        assert_eq!(parse_page("dict"), 3);
        assert_eq!(parse_page("词库"), 3);
        assert_eq!(parse_page("about"), 4);
        assert_eq!(parse_page("关于"), 4);
        assert_eq!(parse_page("unknown"), 0);
    }

    #[test]
    fn traditional_field_enabled_and_label_cleared() {
        let trad = super::FIELDS
            .iter()
            .find(|f| f.key == "input.traditional")
            .expect("input.traditional 应位于常规设置页");
        assert_eq!(trad.label, "繁体输出");
        assert!(matches!(trad.kind, super::FieldKind::Check));
        assert_eq!((trad.page, trad.col, trad.row, trad.id), (0, 1, 6, 215));
        let hotkey = super::FIELDS
            .iter()
            .find(|f| f.key == "keys.toggle_traditional")
            .expect("keys.toggle_traditional 应位于按键设置页");
        assert_eq!(hotkey.label, "简繁切换键");
        assert!(matches!(hotkey.kind, super::FieldKind::Edit));
        assert_eq!(
            (hotkey.page, hotkey.col, hotkey.row, hotkey.id),
            (2, 0, 5, 236)
        );
        let tray = super::FIELDS
            .iter()
            .find(|f| f.key == "tray.enabled")
            .expect("tray.enabled 应位于常规设置页");
        assert_eq!((tray.page, tray.col, tray.row, tray.id), (0, 1, 9, 219));
    }

    #[test]
    fn owned_icon_registry_releases_handles() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;
        super::destroy_owned_icons();
        let hinst = unsafe { super::GetModuleHandleW(None) }.expect("module");
        let owned = super::load_app_icon(super::HINSTANCE(hinst.0), 16, 16);
        assert!(!owned.0.is_null());
        assert_eq!(super::OWNED_ICONS.lock().unwrap().len(), 1);
        super::destroy_owned_icons();
        assert!(super::OWNED_ICONS.lock().unwrap().is_empty());
        assert!(unsafe { DestroyIcon(owned) }.is_err());
    }
}
