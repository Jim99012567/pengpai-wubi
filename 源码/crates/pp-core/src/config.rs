//! 配置模型（T1.1，开发文档 §5.6）。
//!
//! - 格式：UTF-8（容忍 BOM）、`[section]` + `key = value`、`#`/`;` 注释（整行，或值后以空白分隔的行内注释）；
//! - 文档模型 [`IniDoc`] 按行保真：未知 section/key、注释、空行、无法解析的行、BOM、行尾风格（LF/CRLF/无尾换行）
//!   全部原样保留，`IniDoc::parse` → `to_text` 对任意输入逐字节往返一致（fuzz 目标 `parse_config` 不 panic）；
//! - 类型化配置 [`Config`]：42 个已知键（[`KNOWN_KEYS`]），非法值逐项回退默认并记入 `invalid`（供设置界面提示）；
//! - 重载策略 [`ConfigStore`]：`load()` 强读（Activate 时）；`reload_if_due()` 每 `interval`（默认 2 秒）比对
//!   `(mtime, len)`，变了才重读；重读失败保留旧配置。
//!
//! 说明：键名/section 名按 ASCII 不区分大小写匹配（保留原文拼写用于回写）；`IniDoc::get`/`set` 以「最后一次出现」为准。

use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::types::ModeFlags;

/// 配置检查默认间隔（组合开始时距上次检查超过该值才查 mtime）。
pub const DEFAULT_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// 全部已知配置键（规范全名，`section.key`）。
pub const KNOWN_KEYS: [&str; 42] = [
    "input.mixed_pinyin",
    "input.mixed_pinyin_full",
    "input.mixed_pinyin_initial",
    "input.z_wildcard",
    "input.enter_action",
    "input.toggle_mode_key",
    "input.initial_mode",
    "input.auto_phrase",
    "input.auto_commit_unique4",
    "input.auto_commit_first4",
    "input.beep_on_invalid",
    "input.cancel_on_empty",
    "input.fifth_commits_first",
    "input.punct_auto_commit",
    "input.punct_auto_pair",
    "input.digit_period_as_dot",
    "input.chinese_punct",
    "input.full_width",
    "input.traditional",
    "input.temp_pinyin_key",
    "input.dynamic_freq",
    "candidate.count",
    "candidate.orientation",
    "candidate.font",
    "candidate.font_en",
    "candidate.font_size",
    "candidate.show_hint",
    "candidate.x",
    "candidate.y",
    "candidate.hidpi",
    "statusbar.show",
    "statusbar.embed_langbar",
    "statusbar.x",
    "statusbar.y",
    "keys.page_prev",
    "keys.page_next",
    "keys.toggle_punct",
    "keys.toggle_traditional",
    "keys.phrase_panel",
    "tray.enabled",
    "dict.custom",
    "debug.log",
];

// ---------------------------------------------------------------------------
// 枚举型配置值
// ---------------------------------------------------------------------------

/// 回车行为：`cancel` 取消输入（默认）/ `commit_raw` 上屏原码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnterAction {
    Cancel,
    CommitRaw,
}

impl EnterAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            EnterAction::Cancel => "cancel",
            EnterAction::CommitRaw => "commit_raw",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cancel" => Some(Self::Cancel),
            "commit_raw" => Some(Self::CommitRaw),
            _ => None,
        }
    }
}

/// 中英切换键：`ctrl_left`（默认）/ `shift_single` / `shift_left` / `off`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToggleModeKey {
    CtrlLeft,
    ShiftSingle,
    ShiftLeft,
    Off,
}

impl ToggleModeKey {
    pub const fn as_str(self) -> &'static str {
        match self {
            ToggleModeKey::CtrlLeft => "ctrl_left",
            ToggleModeKey::ShiftSingle => "shift_single",
            ToggleModeKey::ShiftLeft => "shift_left",
            ToggleModeKey::Off => "off",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ctrl_left" => Some(Self::CtrlLeft),
            "shift_single" => Some(Self::ShiftSingle),
            "shift_left" => Some(Self::ShiftLeft),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// 初始中/英态：`english`（默认）/ `chinese`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InitialMode {
    English,
    Chinese,
}

impl InitialMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            InitialMode::English => "english",
            InitialMode::Chinese => "chinese",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "english" => Some(Self::English),
            "chinese" => Some(Self::Chinese),
            _ => None,
        }
    }
}

/// 候选排列方向：`horizontal`（默认）/ `vertical`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

impl Orientation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Orientation::Horizontal => "horizontal",
            Orientation::Vertical => "vertical",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// 类型化配置
// ---------------------------------------------------------------------------

/// 解析时判定非法并回退默认的键（设置界面据此提示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSetting {
    pub key: String,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputConfig {
    pub mixed_pinyin: bool,
    pub mixed_pinyin_full: bool,
    pub mixed_pinyin_initial: bool,
    pub z_wildcard: bool,
    pub enter_action: EnterAction,
    pub toggle_mode_key: ToggleModeKey,
    pub initial_mode: InitialMode,
    pub auto_phrase: bool,
    pub auto_commit_unique4: bool,
    /// 四码连打首选上屏：四码候选先展示可选；直接输入下一词首键时把当前首选上屏并以新键开组合
    /// （与 `fifth_commits_first` 共用连打上屏路径；默认 false）。
    pub auto_commit_first4: bool,
    pub beep_on_invalid: bool,
    pub cancel_on_empty: bool,
    pub fifth_commits_first: bool,
    pub punct_auto_commit: bool,
    pub punct_auto_pair: bool,
    pub digit_period_as_dot: bool,
    pub chinese_punct: bool,
    pub full_width: bool,
    pub traditional: bool,
    pub temp_pinyin_key: char,
    /// 动态调频：按近期输入排序（最近上屏的词/字在同码/同拼音候选中优先）。
    pub dynamic_freq: bool,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            mixed_pinyin: true,
            mixed_pinyin_full: true,
            mixed_pinyin_initial: true,
            z_wildcard: true,
            enter_action: EnterAction::Cancel,
            toggle_mode_key: ToggleModeKey::CtrlLeft,
            initial_mode: InitialMode::English,
            auto_phrase: false,
            auto_commit_unique4: true,
            auto_commit_first4: false,
            beep_on_invalid: true,
            cancel_on_empty: false,
            fifth_commits_first: false,
            punct_auto_commit: true,
            punct_auto_pair: true,
            digit_period_as_dot: true,
            chinese_punct: true,
            full_width: false,
            traditional: false,
            temp_pinyin_key: '~',
            dynamic_freq: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateConfig {
    /// 每页候选数（3–9）。
    pub count: u8,
    pub orientation: Orientation,
    pub font: String,
    pub font_en: String,
    /// 100% 缩放下的像素字号（12–28）。
    pub font_size: u8,
    pub show_hint: bool,
    /// 固定位置（96 DPI 逻辑屏幕坐标；两者都非空时生效，空=跟随光标）。
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// 高分屏适配：按显示器有效 DPI 缩放候选窗（默认 true；false 固定 96 DPI）。
    pub hidpi: bool,
}

impl Default for CandidateConfig {
    fn default() -> Self {
        Self {
            count: 8,
            orientation: Orientation::Horizontal,
            font: "SimSun".to_string(),
            font_en: "Arial".to_string(),
            font_size: 16,
            show_hint: true,
            x: None,
            y: None,
            hidpi: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusbarConfig {
    pub show: bool,
    pub embed_langbar: bool,
    /// 上次位置（`None` = 未设置；负数为从右/下偏移）。
    pub x: Option<i32>,
    pub y: Option<i32>,
}

impl Default for StatusbarConfig {
    fn default() -> Self {
        Self {
            show: false,
            embed_langbar: true,
            x: None,
            y: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysConfig {
    pub page_prev: String,
    pub page_next: String,
    pub toggle_punct: String,
    /// 简繁输出切换和弦（默认 Ctrl+Shift+F，沿用常见默认按键）。
    pub toggle_traditional: String,
    pub phrase_panel: String,
}

impl Default for KeysConfig {
    fn default() -> Self {
        Self {
            page_prev: "-".to_string(),
            page_next: "=".to_string(),
            toggle_punct: "Ctrl+.".to_string(),
            toggle_traditional: "Ctrl+Shift+F".to_string(),
            phrase_panel: "Ctrl+Shift+Z".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DictConfig {
    /// 启用的自定义词库文件名（逗号分隔，位于用户词库目录）。
    pub custom: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DebugConfig {
    pub log: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayConfig {
    /// 是否启用系统托盘图标（默认 true）；`false` 时托盘程序启动即退出，设置页可即时启停。
    pub enabled: bool,
}

impl Default for TrayConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// 类型化配置（默认值见开发文档 §5.6 表，按常用默认行为校准）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub input: InputConfig,
    pub candidate: CandidateConfig,
    pub statusbar: StatusbarConfig,
    pub keys: KeysConfig,
    pub tray: TrayConfig,
    pub dict: DictConfig,
    pub debug: DebugConfig,
    /// 本次解析中非法并回退默认的键（`set_str` 写入合法值后会从该列表移除对应键）。
    pub invalid: Vec<InvalidSetting>,
}

/// 配置错误。
#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    /// `set_str`/`get_str` 不认识的键。
    UnknownKey(String),
    /// `IniDoc::set` 的键不是 `section.key` 形式。
    BadKey(String),
    /// 值不合法（`set_str` 校验失败，不修改配置）。
    InvalidValue {
        key: String,
        value: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "配置读写失败: {e}"),
            ConfigError::UnknownKey(k) => write!(f, "未知配置键: {k}"),
            ConfigError::BadKey(k) => write!(f, "配置键须为 section.key 形式: {k}"),
            ConfigError::InvalidValue { key, value } => {
                write!(f, "配置值不合法: {key} = {value:?}")
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for ConfigError {
    fn from(e: io::Error) -> Self {
        ConfigError::Io(e)
    }
}

// ---------------------------------------------------------------------------
// 值解析辅助
// ---------------------------------------------------------------------------

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_u8_range(s: &str, lo: u8, hi: u8) -> Option<u8> {
    let v: u8 = s.trim().parse().ok()?;
    (lo..=hi).contains(&v).then_some(v)
}

fn parse_i32(s: &str) -> Option<i32> {
    s.trim().parse().ok()
}

fn parse_single_char(s: &str) -> Option<char> {
    let mut it = s.trim().chars();
    let c = it.next()?;
    if it.next().is_none() && !c.is_control() && !c.is_whitespace() {
        Some(c)
    } else {
        None
    }
}

fn bool_str(v: bool) -> &'static str {
    if v {
        "true"
    } else {
        "false"
    }
}

fn bad_key(key: &str, raw: &str) -> ConfigError {
    ConfigError::InvalidValue {
        key: key.to_string(),
        value: raw.to_string(),
    }
}

/// 写入后能否被 INI 解析器原样回读：拒绝换行与行首/空白后的 `#`、`;`（会被当行内注释截断）。
fn has_ini_comment_marker(s: &str) -> bool {
    if s.contains('\n') || s.contains('\r') {
        return true;
    }
    let mut prev_ws = true;
    for ch in s.chars() {
        if (ch == '#' || ch == ';') && prev_ws {
            return true;
        }
        prev_ws = ch.is_whitespace();
    }
    false
}

fn get_bool(doc: &IniDoc, key: &str, default: bool, invalid: &mut Vec<InvalidSetting>) -> bool {
    match doc.get(key) {
        None => default,
        Some(raw) => match parse_bool(raw) {
            Some(v) => v,
            None => {
                invalid.push(InvalidSetting {
                    key: key.to_string(),
                    raw: raw.to_string(),
                });
                default
            }
        },
    }
}

fn get_enum<T: Copy>(
    doc: &IniDoc,
    key: &str,
    default: T,
    parse: fn(&str) -> Option<T>,
    invalid: &mut Vec<InvalidSetting>,
) -> T {
    match doc.get(key) {
        None => default,
        Some(raw) => match parse(raw) {
            Some(v) => v,
            None => {
                invalid.push(InvalidSetting {
                    key: key.to_string(),
                    raw: raw.to_string(),
                });
                default
            }
        },
    }
}

fn get_u8_range(
    doc: &IniDoc,
    key: &str,
    default: u8,
    lo: u8,
    hi: u8,
    invalid: &mut Vec<InvalidSetting>,
) -> u8 {
    match doc.get(key) {
        None => default,
        Some(raw) => match parse_u8_range(raw, lo, hi) {
            Some(v) => v,
            None => {
                invalid.push(InvalidSetting {
                    key: key.to_string(),
                    raw: raw.to_string(),
                });
                default
            }
        },
    }
}

fn get_nonempty(
    doc: &IniDoc,
    key: &str,
    default: &str,
    invalid: &mut Vec<InvalidSetting>,
) -> String {
    match doc.get(key) {
        None => default.to_string(),
        Some(raw) => {
            let t = raw.trim();
            if t.is_empty() {
                invalid.push(InvalidSetting {
                    key: key.to_string(),
                    raw: raw.to_string(),
                });
                default.to_string()
            } else {
                t.to_string()
            }
        }
    }
}

fn get_char(doc: &IniDoc, key: &str, default: char, invalid: &mut Vec<InvalidSetting>) -> char {
    match doc.get(key) {
        None => default,
        Some(raw) => match parse_single_char(raw) {
            Some(c) => c,
            None => {
                invalid.push(InvalidSetting {
                    key: key.to_string(),
                    raw: raw.to_string(),
                });
                default
            }
        },
    }
}

/// `statusbar.x/y`：缺省或空值 → `None`；非空须为 i32，否则记非法并回退 `None`。
fn get_opt_i32(doc: &IniDoc, key: &str, invalid: &mut Vec<InvalidSetting>) -> Option<i32> {
    let raw = doc.get(key)?;
    if raw.trim().is_empty() {
        return None;
    }
    match parse_i32(raw) {
        Some(v) => Some(v),
        None => {
            invalid.push(InvalidSetting {
                key: key.to_string(),
                raw: raw.to_string(),
            });
            None
        }
    }
}

/// `dict.custom`：逗号分隔，去空白、去空项；空值 = 空列表（合法）。
fn get_csv(doc: &IniDoc, key: &str) -> Vec<String> {
    match doc.get(key) {
        None => Vec::new(),
        Some(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    }
}

impl Config {
    /// 从行保真文档解析类型化配置；非法值逐项回退默认并记入 `invalid`。
    pub fn from_doc(doc: &IniDoc) -> Self {
        let mut invalid = Vec::new();
        let mut cfg = Config::default();

        let d = &Config::default();
        let i = &mut cfg.input;
        i.mixed_pinyin = get_bool(
            doc,
            "input.mixed_pinyin",
            d.input.mixed_pinyin,
            &mut invalid,
        );
        i.mixed_pinyin_full = get_bool(
            doc,
            "input.mixed_pinyin_full",
            d.input.mixed_pinyin_full,
            &mut invalid,
        );
        i.mixed_pinyin_initial = get_bool(
            doc,
            "input.mixed_pinyin_initial",
            d.input.mixed_pinyin_initial,
            &mut invalid,
        );
        i.z_wildcard = get_bool(doc, "input.z_wildcard", d.input.z_wildcard, &mut invalid);
        i.enter_action = get_enum(
            doc,
            "input.enter_action",
            d.input.enter_action,
            EnterAction::parse,
            &mut invalid,
        );
        i.toggle_mode_key = get_enum(
            doc,
            "input.toggle_mode_key",
            d.input.toggle_mode_key,
            ToggleModeKey::parse,
            &mut invalid,
        );
        i.initial_mode = get_enum(
            doc,
            "input.initial_mode",
            d.input.initial_mode,
            InitialMode::parse,
            &mut invalid,
        );
        i.auto_phrase = get_bool(doc, "input.auto_phrase", d.input.auto_phrase, &mut invalid);
        i.auto_commit_first4 = get_bool(
            doc,
            "input.auto_commit_first4",
            d.input.auto_commit_first4,
            &mut invalid,
        );
        i.auto_commit_unique4 = get_bool(
            doc,
            "input.auto_commit_unique4",
            d.input.auto_commit_unique4,
            &mut invalid,
        );
        i.beep_on_invalid = get_bool(
            doc,
            "input.beep_on_invalid",
            d.input.beep_on_invalid,
            &mut invalid,
        );
        i.cancel_on_empty = get_bool(
            doc,
            "input.cancel_on_empty",
            d.input.cancel_on_empty,
            &mut invalid,
        );
        i.fifth_commits_first = get_bool(
            doc,
            "input.fifth_commits_first",
            d.input.fifth_commits_first,
            &mut invalid,
        );
        i.punct_auto_commit = get_bool(
            doc,
            "input.punct_auto_commit",
            d.input.punct_auto_commit,
            &mut invalid,
        );
        i.punct_auto_pair = get_bool(
            doc,
            "input.punct_auto_pair",
            d.input.punct_auto_pair,
            &mut invalid,
        );
        i.digit_period_as_dot = get_bool(
            doc,
            "input.digit_period_as_dot",
            d.input.digit_period_as_dot,
            &mut invalid,
        );
        i.chinese_punct = get_bool(
            doc,
            "input.chinese_punct",
            d.input.chinese_punct,
            &mut invalid,
        );
        i.full_width = get_bool(doc, "input.full_width", d.input.full_width, &mut invalid);
        i.traditional = get_bool(doc, "input.traditional", d.input.traditional, &mut invalid);
        i.temp_pinyin_key = get_char(
            doc,
            "input.temp_pinyin_key",
            d.input.temp_pinyin_key,
            &mut invalid,
        );
        i.dynamic_freq = get_bool(
            doc,
            "input.dynamic_freq",
            d.input.dynamic_freq,
            &mut invalid,
        );

        let c = &mut cfg.candidate;
        c.count = get_u8_range(
            doc,
            "candidate.count",
            d.candidate.count,
            3,
            9,
            &mut invalid,
        );
        c.orientation = get_enum(
            doc,
            "candidate.orientation",
            d.candidate.orientation,
            Orientation::parse,
            &mut invalid,
        );
        c.font = get_nonempty(doc, "candidate.font", &d.candidate.font, &mut invalid);
        c.font_en = get_nonempty(doc, "candidate.font_en", &d.candidate.font_en, &mut invalid);
        c.font_size = get_u8_range(
            doc,
            "candidate.font_size",
            d.candidate.font_size,
            12,
            28,
            &mut invalid,
        );
        c.show_hint = get_bool(
            doc,
            "candidate.show_hint",
            d.candidate.show_hint,
            &mut invalid,
        );
        c.x = get_opt_i32(doc, "candidate.x", &mut invalid);
        c.y = get_opt_i32(doc, "candidate.y", &mut invalid);
        c.hidpi = get_bool(doc, "candidate.hidpi", d.candidate.hidpi, &mut invalid);

        let s = &mut cfg.statusbar;
        s.show = get_bool(doc, "statusbar.show", d.statusbar.show, &mut invalid);
        s.embed_langbar = get_bool(
            doc,
            "statusbar.embed_langbar",
            d.statusbar.embed_langbar,
            &mut invalid,
        );
        s.x = get_opt_i32(doc, "statusbar.x", &mut invalid);
        s.y = get_opt_i32(doc, "statusbar.y", &mut invalid);

        let k = &mut cfg.keys;
        k.page_prev = get_nonempty(doc, "keys.page_prev", &d.keys.page_prev, &mut invalid);
        k.page_next = get_nonempty(doc, "keys.page_next", &d.keys.page_next, &mut invalid);
        k.toggle_punct = get_nonempty(doc, "keys.toggle_punct", &d.keys.toggle_punct, &mut invalid);
        k.toggle_traditional = get_nonempty(
            doc,
            "keys.toggle_traditional",
            &d.keys.toggle_traditional,
            &mut invalid,
        );
        k.phrase_panel = get_nonempty(doc, "keys.phrase_panel", &d.keys.phrase_panel, &mut invalid);
        cfg.tray.enabled = get_bool(doc, "tray.enabled", d.tray.enabled, &mut invalid);
        if k.page_prev == k.page_next {
            // 翻页两键冲突：page_next 回退默认；若仍与 page_prev 冲突，page_prev 也回退默认
            let raw_next = doc.get("keys.page_next").unwrap_or("").to_string();
            invalid.push(InvalidSetting {
                key: "keys.page_next".to_string(),
                raw: raw_next,
            });
            k.page_next = d.keys.page_next.clone();
            if k.page_prev == k.page_next {
                let raw_prev = doc.get("keys.page_prev").unwrap_or("").to_string();
                invalid.push(InvalidSetting {
                    key: "keys.page_prev".to_string(),
                    raw: raw_prev,
                });
                k.page_prev = d.keys.page_prev.clone();
            }
        }

        cfg.dict.custom = get_csv(doc, "dict.custom");
        cfg.debug.log = get_bool(doc, "debug.log", d.debug.log, &mut invalid);

        cfg.invalid = invalid;
        cfg
    }

    /// 从文本解析（等价于 `Config::from_doc(&IniDoc::parse(text))`）。
    pub fn from_text(text: &str) -> Self {
        Self::from_doc(&IniDoc::parse(text))
    }

    /// 读规范键（`section.key`）的当前值，格式与配置文件一致（用于写回 `IniDoc`）。
    pub fn get_str(&self, key: &str) -> Option<String> {
        let s = match key {
            "input.mixed_pinyin" => bool_str(self.input.mixed_pinyin),
            "input.mixed_pinyin_full" => bool_str(self.input.mixed_pinyin_full),
            "input.mixed_pinyin_initial" => bool_str(self.input.mixed_pinyin_initial),
            "input.z_wildcard" => bool_str(self.input.z_wildcard),
            "input.enter_action" => self.input.enter_action.as_str(),
            "input.toggle_mode_key" => self.input.toggle_mode_key.as_str(),
            "input.initial_mode" => self.input.initial_mode.as_str(),
            "input.auto_phrase" => bool_str(self.input.auto_phrase),
            "input.auto_commit_unique4" => bool_str(self.input.auto_commit_unique4),
            "input.beep_on_invalid" => bool_str(self.input.beep_on_invalid),
            "input.auto_commit_first4" => bool_str(self.input.auto_commit_first4),
            "input.cancel_on_empty" => bool_str(self.input.cancel_on_empty),
            "input.fifth_commits_first" => bool_str(self.input.fifth_commits_first),
            "input.punct_auto_commit" => bool_str(self.input.punct_auto_commit),
            "input.punct_auto_pair" => bool_str(self.input.punct_auto_pair),
            "input.digit_period_as_dot" => bool_str(self.input.digit_period_as_dot),
            "input.chinese_punct" => bool_str(self.input.chinese_punct),
            "input.full_width" => bool_str(self.input.full_width),
            "input.traditional" => bool_str(self.input.traditional),
            "input.temp_pinyin_key" => return Some(self.input.temp_pinyin_key.to_string()),
            "input.dynamic_freq" => bool_str(self.input.dynamic_freq),
            "candidate.count" => return Some(self.candidate.count.to_string()),
            "candidate.orientation" => self.candidate.orientation.as_str(),
            "candidate.font" => return Some(self.candidate.font.clone()),
            "candidate.font_en" => return Some(self.candidate.font_en.clone()),
            "candidate.font_size" => return Some(self.candidate.font_size.to_string()),
            "candidate.show_hint" => bool_str(self.candidate.show_hint),
            "candidate.x" => {
                return Some(self.candidate.x.map(|v| v.to_string()).unwrap_or_default())
            }
            "candidate.y" => {
                return Some(self.candidate.y.map(|v| v.to_string()).unwrap_or_default())
            }
            "candidate.hidpi" => bool_str(self.candidate.hidpi),
            "statusbar.show" => bool_str(self.statusbar.show),
            "statusbar.embed_langbar" => bool_str(self.statusbar.embed_langbar),
            "statusbar.x" => {
                return Some(self.statusbar.x.map(|v| v.to_string()).unwrap_or_default())
            }
            "statusbar.y" => {
                return Some(self.statusbar.y.map(|v| v.to_string()).unwrap_or_default())
            }
            "keys.page_prev" => return Some(self.keys.page_prev.clone()),
            "keys.page_next" => return Some(self.keys.page_next.clone()),
            "keys.toggle_punct" => return Some(self.keys.toggle_punct.clone()),
            "keys.toggle_traditional" => return Some(self.keys.toggle_traditional.clone()),
            "keys.phrase_panel" => return Some(self.keys.phrase_panel.clone()),
            "tray.enabled" => bool_str(self.tray.enabled),
            "dict.custom" => return Some(self.dict.custom.join(",")),
            "debug.log" => bool_str(self.debug.log),
            _ => return None,
        };
        Some(s.to_string())
    }

    /// 校验并写入规范键（`section.key`）。失败返回 `Err` 且**不修改**任何字段；
    /// 成功后把该键从 `invalid` 列表移除。
    pub fn set_str(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        let raw = value.trim();
        match key {
            "input.mixed_pinyin" => {
                self.input.mixed_pinyin = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.mixed_pinyin_full" => {
                self.input.mixed_pinyin_full = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.mixed_pinyin_initial" => {
                self.input.mixed_pinyin_initial =
                    parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.z_wildcard" => {
                self.input.z_wildcard = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.enter_action" => {
                self.input.enter_action =
                    EnterAction::parse(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.toggle_mode_key" => {
                self.input.toggle_mode_key =
                    ToggleModeKey::parse(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.initial_mode" => {
                self.input.initial_mode =
                    InitialMode::parse(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.auto_phrase" => {
                self.input.auto_phrase = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.auto_commit_unique4" => {
                self.input.auto_commit_unique4 = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.beep_on_invalid" => {
                self.input.beep_on_invalid = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.auto_commit_first4" => {
                self.input.auto_commit_first4 = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.cancel_on_empty" => {
                self.input.cancel_on_empty = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.fifth_commits_first" => {
                self.input.fifth_commits_first = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.punct_auto_commit" => {
                self.input.punct_auto_commit = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.punct_auto_pair" => {
                self.input.punct_auto_pair = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.digit_period_as_dot" => {
                self.input.digit_period_as_dot = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.chinese_punct" => {
                self.input.chinese_punct = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.full_width" => {
                self.input.full_width = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.traditional" => {
                self.input.traditional = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.temp_pinyin_key" => {
                self.input.temp_pinyin_key =
                    parse_single_char(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "input.dynamic_freq" => {
                self.input.dynamic_freq = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "candidate.count" => {
                self.candidate.count = parse_u8_range(raw, 3, 9).ok_or_else(|| bad_key(key, raw))?
            }
            "candidate.orientation" => {
                self.candidate.orientation =
                    Orientation::parse(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "candidate.font" => {
                if raw.is_empty() || has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.candidate.font = raw.to_string();
            }
            "candidate.font_en" => {
                if raw.is_empty() || has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.candidate.font_en = raw.to_string();
            }
            "candidate.font_size" => {
                self.candidate.font_size =
                    parse_u8_range(raw, 12, 28).ok_or_else(|| bad_key(key, raw))?
            }
            "candidate.show_hint" => {
                self.candidate.show_hint = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "candidate.x" => {
                self.candidate.x = if raw.is_empty() {
                    None
                } else {
                    Some(parse_i32(raw).ok_or_else(|| bad_key(key, raw))?)
                }
            }
            "candidate.y" => {
                self.candidate.y = if raw.is_empty() {
                    None
                } else {
                    Some(parse_i32(raw).ok_or_else(|| bad_key(key, raw))?)
                }
            }
            "candidate.hidpi" => {
                self.candidate.hidpi = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "statusbar.show" => {
                self.statusbar.show = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "statusbar.embed_langbar" => {
                self.statusbar.embed_langbar = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "statusbar.x" => {
                self.statusbar.x = if raw.is_empty() {
                    None
                } else {
                    Some(parse_i32(raw).ok_or_else(|| bad_key(key, raw))?)
                }
            }
            "statusbar.y" => {
                self.statusbar.y = if raw.is_empty() {
                    None
                } else {
                    Some(parse_i32(raw).ok_or_else(|| bad_key(key, raw))?)
                }
            }
            "keys.page_prev" => {
                if raw.is_empty() || raw == self.keys.page_next || has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.keys.page_prev = raw.to_string();
            }
            "keys.page_next" => {
                if raw.is_empty() || raw == self.keys.page_prev || has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.keys.page_next = raw.to_string();
            }
            "keys.toggle_punct" => {
                if raw.is_empty() || has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.keys.toggle_punct = raw.to_string();
            }
            "keys.toggle_traditional" => {
                if raw.is_empty() || has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.keys.toggle_traditional = raw.to_string();
            }
            "keys.phrase_panel" => {
                if raw.is_empty() || has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.keys.phrase_panel = raw.to_string();
            }
            "tray.enabled" => {
                self.tray.enabled = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?
            }
            "dict.custom" => {
                if has_ini_comment_marker(raw) {
                    return Err(bad_key(key, raw));
                }
                self.dict.custom = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "debug.log" => self.debug.log = parse_bool(raw).ok_or_else(|| bad_key(key, raw))?,
            other => return Err(ConfigError::UnknownKey(other.to_string())),
        }
        self.invalid.retain(|x| x.key != key);
        Ok(())
    }

    /// 由配置生成初始模式位（`initial_mode` / 混输 / 标点 / 全角 / 简繁）。
    pub fn initial_mode_flags(&self) -> ModeFlags {
        ModeFlags {
            chinese: self.input.initial_mode == InitialMode::Chinese,
            mixed_pinyin: self.input.mixed_pinyin,
            chinese_punct: self.input.chinese_punct,
            full_width: self.input.full_width,
            traditional: self.input.traditional,
            temp_pinyin: false,
        }
    }
}

// ---------------------------------------------------------------------------
// 行保真 INI 文档
// ---------------------------------------------------------------------------

/// 行保真 INI 文档：保留原始行文本/注释/行尾，供解析与合并写回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IniDoc {
    bom: bool,
    lines: Vec<IniLine>,
    default_eol: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IniLine {
    kind: LineKind,
    /// 行尾：`"\r\n"` / `"\n"` / `""`（文件最后一行无换行）。
    eol: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LineKind {
    /// 空行 / 整行注释 / 无法解析的行 —— 原样保留。
    Raw(String),
    Section {
        raw: String,
        /// 规范 section 名（小写）。
        name: String,
    },
    Entry(EntryLine),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EntryLine {
    /// 所在 section 规范名（小写）；`None` = 位于任何 `[section]` 之前。
    section: Option<String>,
    indent: String,
    key_raw: String,
    /// 规范 key（小写）。
    key: String,
    /// key 与 value 之间的原文（含 `=` 与其前后空白）。
    sep: String,
    /// 值（已去首尾空白；不含行内注释）。
    value: String,
    /// 值之后的行内注释原文（含其前导空白；无则为空串；空值行的「空白+注释」也在此）。
    inline_comment: String,
}

/// 把 `section.key` 拆成小写 `(section, key)`；格式不对返回 `None`。
fn split_full_key(full_key: &str) -> Option<(String, String)> {
    let (sec, key) = full_key.split_once('.')?;
    let sec = sec.trim();
    let key = key.trim();
    if sec.is_empty() || key.is_empty() {
        return None;
    }
    Some((sec.to_ascii_lowercase(), key.to_ascii_lowercase()))
}

impl IniDoc {
    /// 空文档（`default_eol = "\n"`）。
    pub fn new() -> Self {
        Self {
            bom: false,
            lines: Vec::new(),
            default_eol: "\n".to_string(),
        }
    }

    /// 解析文本为行保真文档；任意输入不 panic，且 `parse(text).to_text() == text` 恒成立。
    pub fn parse(text: &str) -> Self {
        let (bom, body) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let mut doc = Self {
            bom,
            lines: Vec::new(),
            default_eol: "\n".to_string(),
        };
        let mut section: Option<String> = None;
        for piece in body.split_inclusive('\n') {
            let (raw, eol) = match piece.strip_suffix('\n') {
                Some(s) if s.ends_with('\r') => (&s[..s.len() - 1], "\r\n"),
                Some(s) => (s, "\n"),
                None => (piece, ""),
            };
            let kind = parse_line(raw, &mut section);
            doc.lines.push(IniLine {
                kind,
                eol: eol.to_string(),
            });
        }
        let crlf = doc.lines.iter().filter(|l| l.eol == "\r\n").count();
        let lf = doc.lines.iter().filter(|l| l.eol == "\n").count();
        if crlf > lf {
            doc.default_eol = "\r\n".to_string();
        }
        doc
    }

    /// 序列化回文本（未改动的行逐字节原样输出）。
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if self.bom {
            out.push('\u{feff}');
        }
        for l in &self.lines {
            match &l.kind {
                LineKind::Raw(raw) | LineKind::Section { raw, .. } => out.push_str(raw),
                LineKind::Entry(e) => {
                    out.push_str(&e.indent);
                    out.push_str(&e.key_raw);
                    out.push_str(&e.sep);
                    out.push_str(&e.value);
                    out.push_str(&e.inline_comment);
                }
            }
            out.push_str(&l.eol);
        }
        out
    }

    /// 读取 `section.key`（规范全名；不区分大小写）；重复键以最后一次出现为准。
    pub fn get(&self, full_key: &str) -> Option<&str> {
        let (sec, key) = split_full_key(full_key)?;
        let mut found = None;
        for l in &self.lines {
            if let LineKind::Entry(e) = &l.kind {
                if e.section.as_deref() == Some(sec.as_str()) && e.key == key {
                    found = Some(e.value.as_str());
                }
            }
        }
        found
    }

    /// 写入 `section.key = value`：已有键 → 就地改值（保留缩进/键名拼写/`=` 两侧空白/行内注释；
    /// 重复键改最后一次出现的那个）；无该键 → 追加到该 section 末尾（必要时新建 section）；无该 section → 文末新建。
    pub fn set(&mut self, full_key: &str, value: &str) -> Result<(), ConfigError> {
        let (sec_orig, key_orig) = full_key
            .split_once('.')
            .ok_or_else(|| ConfigError::BadKey(full_key.to_string()))?;
        let sec_orig = sec_orig.trim();
        let key_orig = key_orig.trim();
        if sec_orig.is_empty() || key_orig.is_empty() {
            return Err(ConfigError::BadKey(full_key.to_string()));
        }
        let value = value.trim();
        if value.contains(['\r', '\n']) {
            return Err(bad_key(full_key, value));
        }
        let sec = sec_orig.to_ascii_lowercase();
        let key = key_orig.to_ascii_lowercase();

        // 1) 已有键：更新最后一次出现
        let mut last_idx = None;
        for (i, l) in self.lines.iter().enumerate() {
            if let LineKind::Entry(e) = &l.kind {
                if e.section.as_deref() == Some(sec.as_str()) && e.key == key {
                    last_idx = Some(i);
                }
            }
        }
        if let Some(i) = last_idx {
            if let LineKind::Entry(e) = &mut self.lines[i].kind {
                e.value = value.to_string();
                // 值后紧跟注释（无空白分隔，如空值行 "x = ; c"）时补一个空格避免粘连
                if !e.inline_comment.is_empty()
                    && !e.inline_comment.starts_with(char::is_whitespace)
                {
                    e.inline_comment.insert(0, ' ');
                }
            }
            return Ok(());
        }

        // 2) section 存在：插入到该 section 块末尾（最后一个同名 section 头之后、下一个 section 头之前）
        let mut header_idx = None;
        for (i, l) in self.lines.iter().enumerate() {
            if let LineKind::Section { name, .. } = &l.kind {
                if *name == sec {
                    header_idx = Some(i);
                }
            }
        }
        let new_entry = LineKind::Entry(EntryLine {
            section: Some(sec.clone()),
            indent: String::new(),
            key_raw: key_orig.to_string(),
            key: key.clone(),
            sep: " = ".to_string(),
            value: value.to_string(),
            inline_comment: String::new(),
        });
        if let Some(h) = header_idx {
            // 插到该 section 块里最后一个 entry 之后（块内尾随的空行/注释视为与下一节的分隔，留在后面）
            let mut at = h + 1;
            for (j, l) in self.lines.iter().enumerate().skip(h + 1) {
                match &l.kind {
                    LineKind::Section { .. } => break,
                    LineKind::Entry(_) => at = j + 1,
                    LineKind::Raw(_) => {}
                }
            }
            self.insert_line(at, new_entry);
            return Ok(());
        }

        // 3) section 不存在：文末新建（必要时先补空行分隔）
        let need_blank = self
            .lines
            .last()
            .map(|l| match &l.kind {
                LineKind::Raw(s) => !s.trim().is_empty(),
                _ => true,
            })
            .unwrap_or(false);
        if need_blank {
            self.push_line(LineKind::Raw(String::new()));
        }
        self.push_line(LineKind::Section {
            raw: format!("[{sec_orig}]"),
            name: sec,
        });
        self.push_line(new_entry);
        Ok(())
    }

    fn insert_line(&mut self, at: usize, kind: LineKind) {
        let eol = self.default_eol.clone();
        if at > 0 {
            let prev = &mut self.lines[at - 1];
            if prev.eol.is_empty() {
                prev.eol = eol.clone();
            }
        }
        self.lines.insert(at, IniLine { kind, eol });
    }

    fn push_line(&mut self, kind: LineKind) {
        let at = self.lines.len();
        self.insert_line(at, kind);
    }
}

impl Default for IniDoc {
    fn default() -> Self {
        Self::new()
    }
}

/// 解析单行（`raw` 不含行尾）。`section` 为当前所在 section 的规范名（遇到 `[section]` 时更新）。
fn parse_line(raw: &str, section: &mut Option<String>) -> LineKind {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
        return LineKind::Raw(raw.to_string());
    }
    if trimmed.len() >= 2 && trimmed.starts_with('[') && trimmed.ends_with(']') {
        let inner = trimmed[1..trimmed.len() - 1].trim();
        if !inner.is_empty() && !inner.contains(']') {
            let name = inner.to_ascii_lowercase();
            *section = Some(name.clone());
            return LineKind::Section {
                raw: raw.to_string(),
                name,
            };
        }
        return LineKind::Raw(raw.to_string());
    }
    let Some(eq) = raw.find('=') else {
        return LineKind::Raw(raw.to_string());
    };
    let left = &raw[..eq];
    let key_raw = left.trim();
    if key_raw.is_empty() || key_raw.chars().any(char::is_whitespace) {
        return LineKind::Raw(raw.to_string());
    }
    let indent_len = raw.len() - raw.trim_start().len();
    let after_eq = &raw[eq + 1..];
    let lead_ws = after_eq.len() - after_eq.trim_start().len();
    let rest = &after_eq[lead_ws..];
    let (value, inline_comment): (String, String) =
        if rest.starts_with('#') || rest.starts_with(';') {
            // 空值 + 行内注释
            (String::new(), rest.to_string())
        } else {
            // 值内行内注释起点：`#`/`;` 且前一字符为空白
            let mut cut = None;
            let mut prev_ws = false;
            for (i, ch) in rest.char_indices() {
                if (ch == '#' || ch == ';') && prev_ws {
                    cut = Some(i);
                    break;
                }
                prev_ws = ch.is_whitespace();
            }
            let val_part = match cut {
                Some(i) => &rest[..i],
                None => rest,
            };
            let v = val_part.trim_end();
            (v.to_string(), rest[v.len()..].to_string())
        };
    let sep = raw[indent_len + key_raw.len()..eq + 1 + lead_ws].to_string();
    LineKind::Entry(EntryLine {
        section: section.clone(),
        indent: raw[..indent_len].to_string(),
        key: key_raw.to_ascii_lowercase(),
        key_raw: key_raw.to_string(),
        sep,
        value,
        inline_comment,
    })
}

// ---------------------------------------------------------------------------
// 带 mtime 重载的配置持有者
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 配置文件并发更新（设置程序与 TSF 共用）
// ---------------------------------------------------------------------------

/// 配置更新锁：对 `<config>.lock` 做独占文件锁，进程内多实例/跨进程串行化读改写。
struct ConfigFileLock {
    file: fs::File,
}

impl Drop for ConfigFileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn lock_config_file(path: &Path) -> Result<ConfigFileLock, ConfigError> {
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "config.ini".into());
    name.push(".lock");
    let lock_path = path.with_file_name(name);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    let deadline = Instant::now() + Duration::from_millis(2000);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(ConfigFileLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(ConfigError::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "config.lock 等待超时",
                    )));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(ConfigError::Io(e)),
        }
    }
}

/// 写唯一临时文件 → `sync_data` → 原子 rename 替换（短暂占用重试 8×5ms）。
fn atomic_write_config(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "config.ini".into());
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let written = (|| -> io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(ConfigError::Io(e));
    }
    let mut last = None;
    for attempt in 0..8u32 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                if attempt == 7 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(ConfigError::Io(
        last.unwrap_or_else(|| io::Error::other("替换配置文件失败")),
    ))
}

/// 在 `<config>.lock` 内完成「读最新文件 → 调用方合并本次键 → 唯一临时文件 + fsync → 原子替换」。
/// 任一步失败不写盘、返回错误（调用方据此回滚内存）；成功返回 updater 结果与写入的文档。
pub fn update_config_doc<T, F>(path: &Path, mutate: F) -> Result<(T, IniDoc), ConfigError>
where
    F: FnOnce(&mut IniDoc) -> Result<T, ConfigError>,
{
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let _lock = lock_config_file(path)?;
    let existing = match fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(ConfigError::Io(e)),
    };
    let mut doc = IniDoc::parse(&existing);
    let out = mutate(&mut doc)?;
    atomic_write_config(path, doc.to_text().as_bytes())?;
    Ok((out, doc))
}

/// `reload_if_due` 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadResult {
    /// 距上次检查不足 `interval`，未查盘。
    NotDue,
    /// 查盘了，文件未变（mtime/长度一致）。
    Unchanged,
    /// 文件已变并成功重读。
    Reloaded,
    /// 文件已变但读/解析失败（或 stat 失败）：保留旧配置。
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    /// 文件字节 FNV-1a：时间戳粒度粗/保留 mtime 时，同长同戳修改也不漏判。
    hash: u64,
}

/// 配置持有者：内存 `Config` + 文件路径 + mtime 检查节流（DLL 进程内一份）。
#[derive(Debug)]
pub struct ConfigStore {
    path: PathBuf,
    config: Config,
    stamp: Option<FileStamp>,
    last_check: Option<Instant>,
    interval: Duration,
}

impl ConfigStore {
    /// 默认间隔 [`DEFAULT_CHECK_INTERVAL`]（2 秒）；未加载时 `config()` 返回默认配置。
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            config: Config::default(),
            stamp: None,
            last_check: None,
            interval: DEFAULT_CHECK_INTERVAL,
        }
    }

    /// 自定义检查间隔（测试/特殊场景用）。
    pub fn with_interval(path: impl Into<PathBuf>, interval: Duration) -> Self {
        let mut s = Self::new(path);
        s.interval = interval;
        s
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 当前配置（尚未成功加载过则为默认配置）。
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// 强制重读（`Activate` 时调用）。成功 → 替换配置并记录 `(mtime, len)`；
    /// 失败 → 返回 `Err` 且**保留旧配置**。无论成败都会更新检查时刻，避免随后立即重复查盘。
    pub fn load(&mut self, now: Instant) -> Result<(), ConfigError> {
        self.last_check = Some(now);
        let (cfg, stamp) = Self::read_from(&self.path)?;
        self.config = cfg;
        self.stamp = Some(stamp);
        Ok(())
    }

    /// 组合开始时调用：距上次检查 ≥ `interval` 才读盘；内容指纹 `(mtime, len, 字节哈希)`
    /// 与上次一致返回 Unchanged，否则重载。到期读取小配置文件本身，确保同 mtime+len 的修改不漏判；
    /// 读失败保留旧配置（并在下个间隔后重试）。
    pub fn reload_if_due(&mut self, now: Instant) -> ReloadResult {
        if let Some(t) = self.last_check {
            if now.saturating_duration_since(t) < self.interval {
                return ReloadResult::NotDue;
            }
        }
        self.last_check = Some(now);
        match Self::read_from(&self.path) {
            Ok((cfg, stamp)) => {
                if self.stamp == Some(stamp) {
                    return ReloadResult::Unchanged;
                }
                self.config = cfg;
                self.stamp = Some(stamp);
                ReloadResult::Reloaded
            }
            Err(_) => ReloadResult::Failed,
        }
    }

    fn fingerprint(bytes: &[u8]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    fn read_from(path: &Path) -> Result<(Config, FileStamp), ConfigError> {
        let bytes = fs::read(path)?;
        let text = String::from_utf8_lossy(&bytes);
        let doc = IniDoc::parse(&text);
        let cfg = Config::from_doc(&doc);
        let modified = fs::metadata(path).ok().and_then(|m| m.modified().ok());
        let stamp = FileStamp {
            modified,
            len: bytes.len() as u64,
            hash: Self::fingerprint(&bytes),
        };
        Ok((cfg, stamp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_path(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "pp_core_cfg_{}_{}_{}.ini",
            std::process::id(),
            tag,
            n
        ))
    }

    struct TempFile(PathBuf);
    impl TempFile {
        fn new(tag: &str, content: &str) -> Self {
            let p = temp_path(tag);
            fs::write(&p, content).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn defaults_match_doc_table() {
        let d = Config::default();
        assert!(d.input.mixed_pinyin && d.input.mixed_pinyin_full && d.input.mixed_pinyin_initial);
        assert!(d.input.z_wildcard);
        assert_eq!(d.input.enter_action, EnterAction::Cancel);
        assert_eq!(d.input.toggle_mode_key, ToggleModeKey::CtrlLeft);
        assert_eq!(d.input.initial_mode, InitialMode::English);
        assert!(!d.input.auto_phrase);
        assert!(d.input.auto_commit_unique4 && d.input.beep_on_invalid);
        assert!(!d.input.cancel_on_empty && !d.input.fifth_commits_first);
        assert!(
            d.input.punct_auto_commit && d.input.punct_auto_pair && d.input.digit_period_as_dot
        );
        assert!(d.input.chinese_punct && !d.input.full_width && !d.input.traditional);
        assert_eq!(d.input.temp_pinyin_key, '~');
        assert!(d.input.dynamic_freq);

        assert_eq!(d.candidate.count, 8);
        assert_eq!(d.candidate.orientation, Orientation::Horizontal);
        assert_eq!(d.candidate.font, "SimSun");
        assert_eq!(d.candidate.font_en, "Arial");
        assert_eq!(d.candidate.font_size, 16);
        assert!(d.candidate.show_hint);
        assert_eq!((d.candidate.x, d.candidate.y), (None, None));
        assert!(d.candidate.hidpi);

        assert!(!d.statusbar.show && d.statusbar.embed_langbar);
        assert_eq!((d.statusbar.x, d.statusbar.y), (None, None));

        assert_eq!(d.keys.page_prev, "-");
        assert_eq!(d.keys.page_next, "=");
        assert_eq!(d.keys.toggle_punct, "Ctrl+.");
        assert_eq!(d.keys.toggle_traditional, "Ctrl+Shift+F");
        assert_eq!(d.keys.phrase_panel, "Ctrl+Shift+Z");

        assert!(d.dict.custom.is_empty());
        assert!(!d.debug.log);
        assert!(d.invalid.is_empty());

        // initial_mode_flags 与配置一致
        let f = d.initial_mode_flags();
        assert!(!f.chinese && f.mixed_pinyin && f.chinese_punct && !f.full_width);
        assert!(!f.traditional && !f.temp_pinyin);
    }

    #[test]
    fn known_keys_all_readable_and_roundtrip_through_set_str() {
        let mut cfg = Config::default();
        for key in KNOWN_KEYS {
            let v = cfg
                .get_str(key)
                .unwrap_or_else(|| panic!("KNOWN_KEYS 中的键 get_str 缺失: {key}"));
            cfg.set_str(key, &v)
                .unwrap_or_else(|e| panic!("默认值回写 {key}={v:?} 失败: {e}"));
        }
        assert_eq!(cfg, Config::default());
        assert!(cfg.get_str("no.such.key").is_none());
        assert!(matches!(
            cfg.set_str("no.such.key", "1"),
            Err(ConfigError::UnknownKey(_))
        ));
    }

    #[test]
    fn parse_bom_crlf_comments_unknown_and_roundtrip() {
        let text = "\u{feff}# 顶部注释\r\n\
                    ; 行注释\r\n\
                    \r\n\
                    [input]\r\n\
                    mixed_pinyin = false ; 行内注释\r\n\
                    unknown_key = keep me\r\n\
                    \r\n\
                    [MyPlugin]\r\n\
                    SomeKey=SomeValue\r\n\
                    \r\n\
                    [candidate]\r\n\
                    count=9\r\n\
                    font =   Microsoft YaHei  \r\n\
                    \r\n\
                    这行不是 kv 也不是 section\r\n\
                    [weird\r\n\
                    font_size = 20\r\n";
        let doc = IniDoc::parse(text);
        // 逐字节往返一致（BOM/CRLF/空白/未知行/无闭合 section 全保真）
        assert_eq!(doc.to_text(), text);

        let cfg = Config::from_doc(&doc);
        assert!(!cfg.input.mixed_pinyin);
        assert_eq!(cfg.candidate.count, 9);
        assert_eq!(cfg.candidate.font, "Microsoft YaHei");
        assert_eq!(cfg.candidate.font_size, 20);
        assert!(cfg.invalid.is_empty(), "invalid = {:?}", cfg.invalid);
        assert_eq!(doc.get("input.unknown_key"), Some("keep me"));
        assert_eq!(doc.get("myplugin.somekey"), Some("SomeValue"));
        // 未知 section 不影响已知键
        assert_eq!(doc.get("keys.page_prev"), None);
    }

    #[test]
    fn empty_values_and_inline_comment_rules() {
        let text = "[statusbar]\n\
                    x =\n\
                    y =   \n\
                    show = # 只有注释，相当于空值\n\
                    [candidate]\n\
                    font =\n\
                    count = ; empty\n\
                    [keys]\n\
                    page_prev =\n\
                    [dict]\n\
                    custom =\n\
                    [debug]\n\
                    log = 0\n";
        let doc = IniDoc::parse(text);
        assert_eq!(doc.to_text(), text);
        let cfg = Config::from_doc(&doc);
        assert_eq!(cfg.statusbar.x, None);
        assert_eq!(cfg.statusbar.y, None);
        // 空 bool → 非法回退默认 false（show=false 与默认同值，但仍记非法）
        assert!(!cfg.statusbar.show);
        assert!(!cfg.debug.log);
        // 空字体 → 非法回退默认
        assert_eq!(cfg.candidate.font, "SimSun");
        // 空 dict.custom → 空列表（合法）
        assert!(cfg.dict.custom.is_empty());
        let keys: Vec<&str> = cfg.invalid.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "candidate.count",
                "candidate.font",
                "statusbar.show",
                "keys.page_prev"
            ]
        );
        assert_eq!(cfg.invalid[1].raw, "");
    }

    #[test]
    fn invalid_values_fallback_per_item() {
        let text = "[input]\n\
                    mixed_pinyin = maybe\n\
                    enter_action = explode\n\
                    temp_pinyin_key = ab\n\
                    initial_mode = CHINESE\n\
                    [candidate]\n\
                    count = 99\n\
                    font_size = 10\n\
                    orientation = diagonal\n\
                    [statusbar]\n\
                    x = left\n\
                    [keys]\n\
                    page_prev = =\n\
                    page_next = =\n";
        let cfg = Config::from_text(text);
        // 非法项逐项回退默认
        assert!(cfg.input.mixed_pinyin);
        assert_eq!(cfg.input.enter_action, EnterAction::Cancel);
        assert_eq!(cfg.input.temp_pinyin_key, '~');
        // 合法项（大小写不敏感）照常生效
        assert_eq!(cfg.input.initial_mode, InitialMode::Chinese);
        assert_eq!(cfg.candidate.count, 8);
        assert_eq!(cfg.candidate.font_size, 16);
        assert_eq!(cfg.candidate.orientation, Orientation::Horizontal);
        assert_eq!(cfg.statusbar.x, None);
        // page_prev == page_next（都是 "="）：page_next 回退默认 "="，仍冲突 → page_prev 回退默认 "-"
        assert_eq!(cfg.keys.page_prev, "-");
        assert_eq!(cfg.keys.page_next, "=");
        let keys: Vec<(&str, &str)> = cfg
            .invalid
            .iter()
            .map(|i| (i.key.as_str(), i.raw.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![
                ("input.mixed_pinyin", "maybe"),
                ("input.enter_action", "explode"),
                ("input.temp_pinyin_key", "ab"),
                ("candidate.count", "99"),
                ("candidate.orientation", "diagonal"),
                ("candidate.font_size", "10"),
                ("statusbar.x", "left"),
                ("keys.page_next", "="),
                ("keys.page_prev", "="),
            ]
        );
    }

    #[test]
    fn bool_spellings_and_csv() {
        let cfg = Config::from_text(
            "[input]\n\
             mixed_pinyin = OFF\n\
             auto_phrase = YES\n\
             z_wildcard = 0\n\
             full_width = On\n\
             [dict]\n\
             custom = a.dict, , b.dict ,\n",
        );
        assert!(!cfg.input.mixed_pinyin);
        assert!(cfg.input.auto_phrase);
        assert!(!cfg.input.z_wildcard);
        assert!(cfg.input.full_width);
        assert!(cfg.invalid.is_empty());
        assert_eq!(cfg.dict.custom, vec!["a.dict", "b.dict"]);
    }

    #[test]
    fn doc_get_last_wins_and_set_updates_last_entry() {
        let text = "[candidate]\n\
                    count = 7\n\
                    count = 9\n";
        let mut doc = IniDoc::parse(text);
        assert_eq!(doc.get("candidate.count"), Some("9"));
        doc.set("candidate.count", "5").unwrap();
        assert_eq!(doc.get("candidate.count"), Some("5"));
        assert_eq!(doc.to_text(), "[candidate]\ncount = 7\ncount = 5\n");
    }

    #[test]
    fn merge_writeback_preserves_unknown_keys_and_comments() {
        let text = "# 用户注释：不要动我\r\n\
                    [input]\r\n\
                    mixed_pinyin = false\r\n\
                    custom_flag = 42\r\n\
                    \r\n\
                    [candidate]\r\n\
                    count=8   ; 旧注释\r\n\
                    font = SimSun\r\n\
                    \r\n\
                    [future_section]\r\n\
                    abc = def\r\n";
        let mut doc = IniDoc::parse(text);
        // 1) 已知键改值：保留缩进/键名拼写/等号空白/行内注释
        doc.set("candidate.count", "9").unwrap();
        // 2) 已知 section 里新增键：插到该 section 末尾（下一个 section 之前）
        doc.set("candidate.show_hint", "false").unwrap();
        // 3) 新 section + 新键：文末追加
        doc.set("statusbar.show", "true").unwrap();
        let out = doc.to_text();
        let expected = "# 用户注释：不要动我\r\n\
                        [input]\r\n\
                        mixed_pinyin = false\r\n\
                        custom_flag = 42\r\n\
                        \r\n\
                        [candidate]\r\n\
                        count=9   ; 旧注释\r\n\
                        font = SimSun\r\n\
                        show_hint = false\r\n\
                        \r\n\
                        [future_section]\r\n\
                        abc = def\r\n\
                        \r\n\
                        [statusbar]\r\n\
                        show = true\r\n";
        assert_eq!(out, expected);
        // 重新解析：新值生效、旧键/未知键仍在
        let cfg = Config::from_doc(&IniDoc::parse(&out));
        assert_eq!(cfg.candidate.count, 9);
        assert!(!cfg.candidate.show_hint);
        assert!(cfg.statusbar.show);
        assert!(!cfg.input.mixed_pinyin);
        assert!(cfg.invalid.is_empty());
    }

    #[test]
    fn doc_set_new_doc_and_no_trailing_newline() {
        let mut doc = IniDoc::new();
        doc.set("candidate.count", "8").unwrap();
        assert_eq!(doc.to_text(), "[candidate]\ncount = 8\n");

        // 原文件最后一行无换行：追加时先补行尾
        let mut doc = IniDoc::parse("[candidate]\ncount = 3");
        doc.set("candidate.count", "4").unwrap();
        assert_eq!(doc.to_text(), "[candidate]\ncount = 4");
        doc.set("candidate.show_hint", "false").unwrap();
        assert_eq!(doc.to_text(), "[candidate]\ncount = 4\nshow_hint = false\n");

        // 已有 section 后面紧跟另一个 section：新键插在二者之间
        let mut doc = IniDoc::parse("[a]\nx = 1\n[b]\ny = 2\n");
        doc.set("a.z", "3").unwrap();
        assert_eq!(doc.to_text(), "[a]\nx = 1\nz = 3\n[b]\ny = 2\n");

        // 空值行带行内注释时写入值，不粘注释
        let mut doc = IniDoc::parse("[statusbar]\nx = ; 待定\n");
        doc.set("statusbar.x", "-10").unwrap();
        assert_eq!(doc.to_text(), "[statusbar]\nx = -10 ; 待定\n");

        // 坏键 / 含换行值拒绝
        assert!(matches!(doc.set("nodot", "1"), Err(ConfigError::BadKey(_))));
        assert!(matches!(
            doc.set("candidate.count", "1\n2"),
            Err(ConfigError::InvalidValue { .. })
        ));
    }

    #[test]
    fn config_set_str_validates_and_clears_invalid() {
        let mut cfg = Config::from_text("[candidate]\ncount = 99\n");
        assert_eq!(cfg.candidate.count, 8);
        assert_eq!(cfg.invalid.len(), 1);

        // 非法值：报错且不改字段、不清 invalid
        let err = cfg.set_str("candidate.count", "10").unwrap_err();
        match &err {
            ConfigError::InvalidValue { key, value } => {
                assert_eq!(key, "candidate.count");
                assert_eq!(value, "10");
            }
            other => panic!("unexpected error {other:?}"),
        }
        assert_eq!(cfg.candidate.count, 8);
        assert_eq!(cfg.invalid.len(), 1);

        // 合法值：写入并移除 invalid
        cfg.set_str("candidate.count", "9").unwrap();
        assert_eq!(cfg.candidate.count, 9);
        assert!(cfg.invalid.is_empty());

        // 翻页键：page_next 设为默认 "=" 合法（与 page_prev "-" 不冲突）；page_prev 设为 "=" 则冲突被拒
        assert!(cfg.set_str("keys.page_next", "=").is_ok());
        assert!(cfg.set_str("keys.page_prev", "=").is_err());
        assert_eq!(cfg.keys.page_prev, "-");
        assert!(cfg.set_str("keys.page_prev", "").is_err());
        assert!(cfg.set_str("candidate.font", "   ").is_err());
        assert!(cfg.set_str("statusbar.x", "12a").is_err());
        assert!(cfg.set_str("statusbar.x", "").is_ok());
        assert_eq!(cfg.statusbar.x, None);
        assert!(cfg.set_str("statusbar.x", "-200").is_ok());
        assert_eq!(cfg.statusbar.x, Some(-200));
        assert!(cfg.set_str("input.temp_pinyin_key", "~~").is_err());
        assert!(cfg.set_str("input.temp_pinyin_key", "`").is_ok());
        assert!(cfg.set_str("dict.custom", " , a.dict , ").is_ok());
        assert_eq!(cfg.dict.custom, vec!["a.dict"]);
    }

    #[test]
    fn parse_and_render_never_panic_byte_exact_roundtrip() {
        let samples = [
            "",
            "\u{feff}",
            "=",
            "[",
            "]",
            "[]",
            "[a",
            "a=",
            "a = b = c",
            " # x",
            "key = ' ; #",
            "key = value # 注释 ; 两个",
            "key = value;not-comment",
            "[中文节]\n键 = 值\n",
            "a=1\r\nb=2\r\n",
            "x\ry",
            "x\ry\n",
            "\r\n\r\n",
            "\n\n\n",
            "[a]\n[a]\nk=v\n",
            "[a]\nk = \u{0}\u{1}\n",
            "key = \"quoted # hash\"\n",
            "   [ spaced ]  \n  k = v  \n",
            "[a=b]\nk=v\n",
            "k\n= v\n",
            "[a]\n = v\n",
            "[]\nk=v\n",
            "[[nested]]\nk=v\n",
            "a=1\nb\nc=2",
        ];
        for s in samples {
            let doc = IniDoc::parse(s);
            assert_eq!(doc.to_text(), s, "roundtrip failed for {s:?}");
            let _ = Config::from_doc(&doc); // 不得 panic
            let mut d2 = doc.clone();
            let _ = d2.set("candidate.count", "7");
            let _ = IniDoc::parse(&d2.to_text());
        }
    }

    #[test]
    fn config_store_reload_policy() {
        let f = TempFile::new("reload", "[candidate]\ncount = 6\n");
        let mut store = ConfigStore::new(f.path());
        // 未加载前是默认配置
        assert_eq!(store.config().candidate.count, 8);

        let t0 = Instant::now();
        store.load(t0).unwrap();
        assert_eq!(store.config().candidate.count, 6);

        // 间隔内：NotDue（即便文件已改；改写为不同长度，避免粗粒度 mtime 让后续 Reloaded 判定偶发失效）
        fs::write(f.path(), "[candidate]\ncount = 7\n\n").unwrap();
        assert_eq!(
            store.reload_if_due(t0 + Duration::from_millis(1999)),
            ReloadResult::NotDue
        );
        assert_eq!(store.config().candidate.count, 6);

        // 到点：mtime/长度变了 → Reloaded
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(store.reload_if_due(t1), ReloadResult::Reloaded);
        assert_eq!(store.config().candidate.count, 7);

        // 文件未变：Unchanged
        assert_eq!(
            store.reload_if_due(t1 + Duration::from_secs(2)),
            ReloadResult::Unchanged
        );

        // 文件被删：Failed，保留旧配置
        fs::remove_file(f.path()).unwrap();
        let t2 = t1 + Duration::from_secs(4);
        assert_eq!(store.reload_if_due(t2), ReloadResult::Failed);
        assert_eq!(store.config().candidate.count, 7);

        // 文件恢复（内容变了）：再次到点 → Reloaded
        fs::write(f.path(), "[candidate]\ncount = 9\n").unwrap();
        assert_eq!(
            store.reload_if_due(t2 + Duration::from_secs(2)),
            ReloadResult::Reloaded
        );
        assert_eq!(store.config().candidate.count, 9);

        // 文件含非法项：仍算 Reloaded（配置层逐项回退，不算读失败）
        fs::write(f.path(), "[candidate]\ncount = 42\n").unwrap();
        assert_eq!(
            store.reload_if_due(t2 + Duration::from_secs(4)),
            ReloadResult::Reloaded
        );
        assert_eq!(store.config().candidate.count, 8);
        assert_eq!(store.config().invalid.len(), 1);

        // load() 时文件不存在：Err 且保留旧配置
        fs::remove_file(f.path()).unwrap();
        let before = store.config().clone();
        assert!(matches!(
            store.load(t2 + Duration::from_secs(6)),
            Err(ConfigError::Io(_))
        ));
        assert_eq!(store.config(), &before);
    }

    #[test]
    fn config_store_with_custom_interval() {
        let f = TempFile::new("interval", "[candidate]\ncount = 5\n");
        let mut store = ConfigStore::with_interval(f.path(), Duration::from_millis(100));
        assert_eq!(store.interval(), Duration::from_millis(100));
        let t0 = Instant::now();
        store.load(t0).unwrap();
        // 改写为不同长度（追加注释行）触发重载；同长度同 mtime 的修改另由内容指纹测试覆盖。
        fs::write(f.path(), "[candidate]\ncount = 4\n# changed\n").unwrap();
        assert_eq!(
            store.reload_if_due(t0 + Duration::from_millis(50)),
            ReloadResult::NotDue
        );
        assert_eq!(
            store.reload_if_due(t0 + Duration::from_millis(100)),
            ReloadResult::Reloaded
        );
        assert_eq!(store.config().candidate.count, 4);
    }

    #[test]
    fn update_config_doc_serializes_and_merges_concurrent_keys() {
        let dir = std::env::temp_dir().join(format!(
            "pp_core_cfg_update_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.ini");
        fs::write(&path, "# keep\n[base]\nold = 1\n").unwrap();
        let mut lock_name = path.file_name().unwrap().to_os_string();
        lock_name.push(".lock");
        let lock_path = path.with_file_name(lock_name);
        let hold = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        hold.try_lock().unwrap();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (p2, d2) = (path.clone(), done.clone());
        let h = std::thread::spawn(move || {
            let r = update_config_doc(&p2, |doc| {
                doc.set("base.waited", "yes")?;
                Ok(())
            });
            d2.store(true, std::sync::atomic::Ordering::SeqCst);
            r
        });
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !done.load(std::sync::atomic::Ordering::SeqCst),
            "update_config_doc 必须等待 config.lock"
        );
        hold.unlock().unwrap();
        h.join().unwrap().unwrap();
        drop(hold);
        let mut handles = Vec::new();
        for t in 0..4 {
            let p = path.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..12 {
                    let key = format!("thread{t}.k{i}");
                    let val = format!("v{t}-{i}");
                    update_config_doc(&p, |doc| {
                        doc.set(&key, &val)?;
                        Ok(())
                    })
                    .unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let doc = IniDoc::parse(&fs::read_to_string(&path).unwrap());
        assert_eq!(doc.get("base.old"), Some("1"));
        assert_eq!(doc.get("base.waited"), Some("yes"));
        for t in 0..4 {
            for i in 0..12 {
                assert_eq!(
                    doc.get(&format!("thread{t}.k{i}")),
                    Some(format!("v{t}-{i}").as_str()),
                    "thread={t} i={i}"
                );
            }
        }
        let leftovers: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_string_values_reject_inline_comment_markers_and_roundtrip_safe() {
        let mut cfg = Config::default();
        let cases = [
            ("candidate.font", "SimSun # x"),
            ("candidate.font_en", ";Arial"),
            ("keys.page_prev", "- ;x"),
            ("keys.page_next", "= ;x"),
            ("keys.toggle_punct", "Ctrl + #"),
            ("keys.toggle_traditional", "Ctrl+Shift+F ; x"),
            ("keys.phrase_panel", "Ctrl+Shift+Z # x"),
            ("dict.custom", "C:\\a # x"),
            ("candidate.font", "SimSun\n# x"),
        ];
        for (key, bad) in cases {
            let before = cfg.clone();
            let err = cfg.set_str(key, bad).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidValue { .. }),
                "{key} {bad:?} err={err:?}"
            );
            assert_eq!(cfg, before, "{key} 拒绝时不得改动配置");
        }
        cfg.set_str("candidate.font", "SimSun#x").unwrap();
        let text = "[candidate]\nfont = SimSun#x\n";
        assert_eq!(Config::from_text(text).candidate.font, "SimSun#x");
        cfg.set_str("keys.toggle_punct", "Ctrl+#").unwrap();
        assert_eq!(
            Config::from_text("[keys]\ntoggle_punct = Ctrl+#\n")
                .keys
                .toggle_punct,
            "Ctrl+#"
        );
        cfg.set_str("dict.custom", "C:\\a#b,C:\\c").unwrap();
        let txt = format!("[dict]\ncustom = {}\n", cfg.get_str("dict.custom").unwrap());
        assert_eq!(
            Config::from_text(&txt).dict.custom,
            vec!["C:\\a#b".to_string(), "C:\\c".to_string()]
        );
    }

    #[test]
    fn reload_detects_same_len_same_mtime_content_change() {
        let f = TempFile::new("same_stamp", "[candidate]\ncount = 5\n");
        let mut store = ConfigStore::new(f.path());
        let t0 = Instant::now();
        store.load(t0).unwrap();
        assert_eq!(store.config().candidate.count, 5);
        let md0 = fs::metadata(f.path()).unwrap();
        let mtime = md0.modified().unwrap();
        let len0 = md0.len();
        fs::write(f.path(), "[candidate]\ncount = 4\n").unwrap();
        let fh = fs::OpenOptions::new().write(true).open(f.path()).unwrap();
        fh.set_modified(mtime).unwrap();
        drop(fh);
        let md1 = fs::metadata(f.path()).unwrap();
        assert_eq!(md1.len(), len0);
        assert_eq!(md1.modified().unwrap(), mtime);
        assert_eq!(
            store.reload_if_due(t0 + Duration::from_secs(3)),
            ReloadResult::Reloaded
        );
        assert_eq!(store.config().candidate.count, 4);
        assert_eq!(
            store.reload_if_due(t0 + Duration::from_secs(6)),
            ReloadResult::Unchanged
        );
    }
}
