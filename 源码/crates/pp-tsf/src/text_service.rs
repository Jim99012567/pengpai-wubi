//! TSF 文本服务：生命周期、TSF 事件与按键管线（T0.4 → T2.3）。
//!
//! T2.2 范围（保留）：
//! - `ITfTextInputProcessorEx`：`Activate`/`ActivateEx`/`Deactivate` 幂等、失败回滚、释放全部
//!   sink/接口引用（Deactivate 后不残留 advise，无泄漏）；
//! - `ITfThreadMgrEventSink`：焦点切换时绑定/解绑焦点上下文上的 `ITfTextEditSink`，上下文压栈/弹出
//!   时重绑顶层上下文；文档管理器初始化/反初始化维护焦点状态；
//! - `ITfTextEditSink`：`OnEndEdit` 只做状态修正（组合对象已消失时清残留缓冲），不写宿主文档；
//! - `ITfCompartmentEventSink`：监听中英（`OPENCLOSE`）、转换模式（全半角/标点位）、简繁（私有），
//!   激活时写回默认模式（`CompartmentSet::initialize`）；
//! - `ITfCompositionSink`：组合被宿主终止时清理输入状态。
//!
//! T2.3 按键管线（`pp-core::Engine` 接线，开发文档 §4.4）：
//! - `OnTestKeyDown/Up` 与 `OnKeyDown/Up` **共用同一纯判定**：`Engine::predict_event` 对当前状态做
//!   只读预测得到 `consumed`，`OnKeyDown` 再以 `Engine::process_event` 真正执行（同一事件路径）；
//!   未消费的按键在 `OnTestKeyDown` 里仍交给引擎观察（空闲数字记 `last_digit` 等簿记，幂等、无提交）。
//! - 映射（`keymap.rs`）：`lParam` bit30 = 长按重复（`KeyEvent.repeat`，行为同首次；数字/退格等自然可重复）、
//!   扫描码/扩展位区分左右修饰键；`ToUnicodeEx` + 跟踪到的修饰键合成与布局一致的可打印字符
//!   （Shift+数字/标点等；直连通道无物理键盘状态时也一致）；`Ctrl/Alt/Win` 组合键的 `ch` 置空、
//!   由状态机统一过滤（仅 `keys.toggle_punct` 如 `Ctrl+.` 生效）；`Shift+Space` 转
//!   `InputEvent::ToggleFullWidth`（长按重复只吞不切）。
//! - 修饰键单按：`KeyTracker` 跟踪按下/抬起，期间未按其它键/修饰键则抬起时合成
//!   `InputEvent::ModifierTap`（默认 `CtrlLeft` 切中/英）；`OnTestKeyUp` 先释放跟踪并预测是否消费，
//!   `OnKeyUp` 才真正执行；组合（Ctrl+C、Ctrl+Shift 等）会取消候选。
//! - 模式同步：每次事件前把 `modes`（compartment 单一真源）写入引擎 `State` 的四个模式位；
//!   引擎输出 `mode` 变化（单按切中英、`Ctrl+.` 切标点、`Shift+Space` 切全半角）时更新 `modes`
//!   并经 `CompartmentSet::write_modes` 写回线程级 compartment。
//! - 编辑操作：由 `EngineOutput`（`commit`/`composition`）与当前是否有组合推导 `EditOp`
//!   （`Start/Update/Commit/Insert/Cancel`），由 `edit.rs` 的编辑会话执行（同步优先，
//!   `TF_E_SYNCHRONOUS` 降级异步；失败回滚输入状态并返回未消费）。
//!
//! T2.4 组合串与编辑会话：
//! - 显示属性：`display_attr.rs` 实现 `ITfDisplayAttributeProvider`/`ITfDisplayAttributeInfo`/
//!   `IEnumTfDisplayAttributeInfo`（组合串点状下划线 `TF_LS_DOT`/`TF_ATTR_INPUT`），激活时注册
//!   `GUID_DISPLAY_ATTRIBUTE_INPUT` 的 atom，开始/更新组合时把 `GUID_PROP_ATTRIBUTE` 设到组合范围，
//!   提交/取消/终止时清除；同时设置 `GUID_PROP_LANGID=0x0804`。
//! - 光标：开始/更新组合后选区折叠到组合串末尾；`commit.caret_back>0`（标点自动配对）在提交/插入
//!   后把光标左移 `caret_back` 个单元（如 `（）` 之间），下一段组合/输入落在括号内。
//! - 边界：只读文档（`TF_SD_READONLY`）、上下文禁用（`GUID_COMPARTMENT_KEYBOARD_DISABLED`）、
//!   密码输入范围（`GUID_PROP_INPUTSCOPE` 含 `IS_PASSWORD`，按上下文缓存）→ 全部按键放行不组字；
//!   失焦/反激活/切换文档时仍在组合态 → 同步提交首选候选（不丢字）；`OnCompositionTerminated`
//!   （宿主终止，TSF 先于焦点切换回调）用 `ecWrite` 把组合串写回首选（无候选保留原文）并清属性；
//!   `Update` 与当前组合串相同则跳过编辑会话（翻页等不重复 SetText）。

use crate::compartment::{CompartmentKind, CompartmentSet, Modes};
use crate::config_runtime::{ReloadOutcome, RuntimeConfig};
use crate::edit::RequestStatus;
use crate::factory::ObjectGuard;
use crate::keymap::{modifier_slot, overlay_mods, KeyMeta, KeyTracker};
use crate::langbar::LangBarEntry;
use crate::trace;
use crate::user_runtime::RuntimeUser;
use pp_core::{
    Config, Engine, EngineOutput, InputEvent, KeyEvent, ModifierKey, Modifiers, PinyinLookup,
    WubiIndex,
};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows::core::{implement, ComObjectInterface, IUnknown, Interface, Ref, Result, BOOL, GUID};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_EMPTY, VT_UNKNOWN};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetKeyboardState, ToUnicodeEx, VK_CAPITAL, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT, VK_SPACE,
};

/// CapsLock 当前是否为开启态（`GetKeyState` 低位 toggle 位；高位只在按住瞬间为 1）。
fn caps_lock_toggled() -> bool {
    unsafe { (i32::from(GetKeyState(VK_CAPITAL.0 as i32)) & 1) != 0 }
}

/// 字母键（VK_A..=VK_Z）：CapsLock 开启时直通宿主输出大写字母而不进入五笔组合。
fn is_ascii_letter_vk(vk_code: u32) -> bool {
    (0x41..=0x5A).contains(&vk_code)
}
use windows::Win32::UI::TextServices::{
    IEnumTfDisplayAttributeInfo, ITfCompartmentEventSink, ITfCompartmentEventSink_Impl,
    ITfCompartmentMgr, ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext,
    ITfDisplayAttributeInfo, ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl,
    ITfDocumentMgr, ITfEditRecord, ITfEditSession, ITfEditSession_Impl, ITfInputScope,
    ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfSource, ITfTextEditSink,
    ITfTextEditSink_Impl, ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl,
    ITfTextInputProcessor_Impl, ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl,
    InputScope, GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_PROP_INPUTSCOPE, IS_PASSWORD,
    TF_DEFAULT_SELECTION, TF_ES_ASYNCDONTCARE, TF_ES_READ, TF_ES_SYNC, TF_SD_READONLY,
    TF_SELECTION, TF_SELECTIONSTYLE, TF_S_ASYNC,
};
use windows::Win32::UI::WindowsAndMessaging::MB_OK;

/// `ToUnicodeEx` 缓存键：`(HKL, vk, scan, shift, caps lock)`。
type CharCacheKey = (isize, u32, u8, bool, bool);

/// 每个文本服务实例的唯一编号（仅用于 trace 区分多实例：TSF 自动激活实例 + 自测直连实例）。
static NEXT_SVC_ID: AtomicU32 = AtomicU32::new(1);

/// 引擎类型：内嵌五笔索引 + 懒加载拼音词典 + 运行时用户层（T2.10 `RuntimeUser`）。
type CoreEngine = Engine<'static, RuntimeUser>;

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 物理修饰键状态（真实宿主下与 `KeyTracker` 取并集；直连通道物理状态为空，由跟踪器提供）。
fn physical_mods() -> Modifiers {
    unsafe fn down(vk_code: i32) -> bool {
        (i32::from(GetKeyState(vk_code)) & 0x8000) != 0
    }
    unsafe {
        Modifiers {
            ctrl: down(VK_CONTROL.0 as i32),
            alt: down(VK_MENU.0 as i32),
            win: down(VK_LWIN.0 as i32) || down(VK_RWIN.0 as i32),
            shift: down(VK_SHIFT.0 as i32),
        }
    }
}

/// 一个按键事件映射到引擎的结果。
enum MappedKey {
    /// 交给引擎的 `InputEvent`。
    Event(InputEvent),
    /// 消费但无引擎事件（`Shift+Space` 长按重复：只吞不切）。
    ConsumeNoop,
    /// 显隐状态栏快捷键（`Ctrl+Shift+S`，默认快捷键；不进引擎，仅 TSF 层处理）。
    ToggleStatusBar,
    /// 造词面板快捷键（`keys.phrase_panel`，默认 `Ctrl+Shift+Z`；不进引擎，仅 TSF 层处理）。
    TogglePhrasePanel,
}

/// 引擎输出对应的编辑操作（纯数据；COM 层 `apply_edit` 执行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditOp {
    /// 开始组合并显示 `raw`。
    Start { raw: String },
    /// 更新组合串。
    Update(String),
    /// 提交并结束组合；`then` 为随后立即开启的新组合串（`fifth_commits_first`）。
    Commit {
        text: String,
        caret_back: u8,
        then: Option<String>,
    },
    /// 无组合时直接插入（空闲标点/全角空格等）。
    Insert { text: String, caret_back: u8 },
    /// 取消组合（清空组合区文本并结束）。
    Cancel,
}

impl EditOp {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            EditOp::Start { .. } => "start",
            EditOp::Update(_) => "update",
            EditOp::Commit { .. } => "commit",
            EditOp::Insert { .. } => "insert",
            EditOp::Cancel => "cancel",
        }
    }
}

/// 一次按键在 TSF 层的计算结果（非 COM 部分）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyCalc {
    /// 是否消费该键（`OnKeyDown/Up` 返回给 TSF 的 BOOL）。
    pub(crate) eaten: bool,
    /// 需要执行的编辑操作（无变化为 `None`）。
    pub(crate) op: Option<EditOp>,
    /// 引擎输出（trace/测试）。
    pub(crate) output: EngineOutput,
    /// 本次是否改变了输入模式并写回 compartment。
    pub(crate) mode_changed: bool,
    /// 本次按键是「显示/隐藏状态栏」快捷键（`dispatch_edit` 执行切换）。
    pub(crate) toggle_statusbar: bool,
}

impl KeyCalc {
    fn unconsumed() -> Self {
        Self {
            eaten: false,
            op: None,
            output: EngineOutput::default(),
            mode_changed: false,
            toggle_statusbar: false,
        }
    }
}

/// 由引擎输出与「当前是否有组合」推导编辑操作（`Update` 不比较文本，重复 SetText 由宿主幂等处理）。
pub(crate) fn derive_op(out: &EngineOutput, comp_active: bool) -> Option<EditOp> {
    match (&out.commit, &out.composition) {
        (Some(commit), Some(comp)) => Some(EditOp::Commit {
            text: commit.text.to_string(),
            caret_back: commit.caret_back,
            then: Some(comp.text.clone()),
        }),
        (Some(commit), None) => {
            if comp_active {
                Some(EditOp::Commit {
                    text: commit.text.to_string(),
                    caret_back: commit.caret_back,
                    then: None,
                })
            } else {
                Some(EditOp::Insert {
                    text: commit.text.to_string(),
                    caret_back: commit.caret_back,
                })
            }
        }
        (None, Some(comp)) => {
            if comp_active {
                Some(EditOp::Update(comp.text.clone()))
            } else {
                Some(EditOp::Start {
                    raw: comp.text.clone(),
                })
            }
        }
        (None, None) => {
            if comp_active {
                Some(EditOp::Cancel)
            } else {
                None
            }
        }
    }
}

pub(crate) struct State {
    /// 实例编号（trace 用；0 = 未初始化）。
    pub(crate) svc_id: u32,
    active: Cell<bool>,
    pub(crate) tid: Cell<u32>,
    /// 激活时的 `ITfThreadMgr`（幂等判定/释放）。
    thread_mgr: RefCell<Option<ITfThreadMgr>>,
    /// 线程管理器 sink advise：`(ITfSource, cookie)`。
    thread_advice: RefCell<Option<(ITfSource, u32)>>,
    keystroke_mgr: RefCell<Option<ITfKeystrokeMgr>>,
    key_sink_advised: Cell<bool>,
    pub(crate) composition: RefCell<Option<ITfComposition>>,
    /// 组合逻辑状态（T2.4）：Start 已派发/成功（含异步排队）→ true；提交/取消/终止/回滚 → false。
    comp_logical: Cell<bool>,
    /// 当前组合串文本（`Update` 同文本去重；失焦/终止提交参考）。
    comp_text: RefCell<String>,
    /// 组合串显示属性 atom（`GUID_DISPLAY_ATTRIBUTE_INPUT` 的 TfGuidAtom；0=不可用）。
    pub(crate) attr_atom: Cell<u32>,
    /// 最近一次引擎输出中的首个候选（失焦/宿主终止组合时默认提交首选，不丢字）。
    last_first_candidate: RefCell<Option<String>>,
    /// 密码输入范围探测缓存：按上下文地址分别记录确认结果与在飞探测令牌；未知期间 fail-closed。
    scope_cache: RefCell<std::collections::HashMap<usize, bool>>,
    scope_probes: RefCell<std::collections::HashMap<usize, u64>>,
    scope_probe_seq: Cell<u64>,
    /// H-07：异步编辑会话代次与当前编辑上下文；焦点/上下文/新组合生命周期失效旧会话。
    edit_generation: Cell<u64>,
    edit_ctx_key: Cell<usize>,
    edit_ctx: RefCell<Option<ITfContext>>,
    /// M-02：在飞 DeferredEdit 的 (ctx, comp) 键集合，防止同一旧组合被重复排队提交/取消。
    pub(crate) deferred_pending: RefCell<std::collections::HashSet<(usize, usize)>>,
    // ---- T2.2 ----
    /// 当前焦点文档管理器（`OnSetFocus` 非空时记录）。
    focus_dm: RefCell<Option<ITfDocumentMgr>>,
    /// 当前绑定的顶层上下文（`focus_dm.GetTop()`）。
    pub(crate) focus_ctx: RefCell<Option<ITfContext>>,
    /// 上下文 `ITfSource` 上的 `ITfTextEditSink` advise：`(ITfSource, cookie)`。
    edit_advice: RefCell<Option<(ITfSource, u32)>>,
    /// 线程级模式 compartment 集合（激活时绑定，Deactivate 时解绑）。
    compartments: RefCell<Option<CompartmentSet>>,
    /// 当前输入模式（中英/全半角/标点/简繁）——compartment 的本地单一真源。
    modes: Cell<Modes>,
    /// `OnEndEdit` 回调计数（trace/诊断）。
    edit_events: Cell<u64>,
    // ---- T2.3 ----
    /// `pp-core` 引擎（状态机 + 内嵌五笔索引 + 用户层接口；`Config::default()`）。
    pub(crate) engine: RefCell<CoreEngine>,
    /// 修饰键跟踪 + 单按候选。
    tracker: Cell<KeyTracker>,
    /// `OnTestKeyUp` 预测到的单按结果，供随后的 `OnKeyUp` 真正执行。
    pending_tap_up: Cell<Option<ModifierKey>>,
    // ---- T2.6 ----
    /// 最近一次按键事件所在上下文（鼠标回调取上下文：焦点上下文缺失时兜底）。
    pub(crate) last_ctx: RefCell<Option<ITfContext>>,
    /// 候选窗 UI（懒创建；失焦/无候选隐藏，Deactivate 销毁）。
    pub(crate) ui: RefCell<Option<crate::candidate::CandidateUi>>,
    /// 候选窗创建失败后禁用 UI（不重试、不影响输入）。
    pub(crate) ui_disabled: Cell<bool>,
    /// 异步 TSF 光标探测：是否已有在途请求 / 最近取得的屏幕坐标矩形。
    pub(crate) anchor_probe_inflight: Cell<bool>,
    pub(crate) async_anchor: RefCell<Option<windows::Win32::Foundation::RECT>>,
    /// 上次异步探测光标的时间（同一次组合内 100ms 节流，避免每键反复请求编辑会话拖慢热路径）。
    pub(crate) anchor_probe_last: RefCell<Option<std::time::Instant>>,
    /// T4.4：挂起的候选窗异步刷新（最新模型+锚点；窗口过程收到 `WindowEvent::Refresh` 后应用）。
    pub(crate) ui_pending: RefCell<Option<crate::candidate::PendingUiRefresh>>,
    /// `OnTestKeyDown` 已完成本键用户层同步（`calc_key_down` 复用，避免同键重复 stat 日志文件）。
    test_synced: Cell<bool>,
    /// T4.4：`ToUnicodeEx` 结果缓存（键=(HKL, vk, scan, shift, caps lock)，仅缓存成功可打印字符；
    /// 布局/大小写锁变化自然换键，上限 256 项）。
    char_cache: RefCell<std::collections::HashMap<CharCacheKey, Option<char>>>,
    // ---- T2.7 ----
    /// 本实例的弱自引用（语言栏/状态条回调需要 Rc 时由 `{..}.upgrade()` 取得）。
    pub(crate) self_weak: RefCell<Weak<State>>,
    /// 配置运行时（`%APPDATA%\PengPaiWubi\config.ini` / `PP_CONFIG_PATH`）。
    pub(crate) config: RefCell<RuntimeConfig>,
    /// 语言栏项（`AddItem` 成功时保存；`Deactivate` 移除）。
    pub(crate) langbar: RefCell<Option<LangBarEntry>>,
    /// 是否已尝试过 `AddItem`（首次失败只记一次 trace；获焦时静默重试）。
    pub(crate) langbar_attempted: Cell<bool>,
    /// 状态条窗口（懒创建；`statusbar.show=true` 时显示；`Deactivate` 销毁）。
    pub(crate) status_ui: RefCell<Option<crate::status_bar::StatusUi>>,
    // ---- T3.6 ----
    /// 造词面板（`Ctrl+Shift+Z` 开/关；无激活分层窗口 + 本地五笔组合；失焦/反激活销毁）。
    pub(crate) phrase_panel: RefCell<Option<crate::phrase_panel::PhrasePanelUi>>,
}

impl State {
    #[cfg(test)]
    pub(crate) fn new(svc_id: u32) -> Self {
        Self::with_pinyin(svc_id, None)
    }

    /// 运行时构造（TSF `TextService::new` 用）：按 `PP_PPY_PATH` / 安装目录懒加载基础拼音词典；
    /// 词典缺失时返回 `None` → 纯五笔（优雅降级，见 `dict_runtime`）；同时按 `PP_USER_DIR` /
    /// `%APPDATA%\PengPaiWubi\user` 打开用户词库（失败退化无用户层，不阻塞输入，见 `user_runtime`）。
    pub(crate) fn new_runtime(svc_id: u32) -> Self {
        crate::dict_runtime::configure_phrases();
        Self::build(
            svc_id,
            crate::dict_runtime::base_pinyin(),
            RuntimeUser::open_from_env(svc_id),
        )
    }

    /// 指定基础拼音词典构造（`None` = 纯五笔；单测可注入迷你词典/mock；用户层禁用不触盘）。
    #[cfg(test)]
    pub(crate) fn with_pinyin(svc_id: u32, pinyin: Option<&'static dyn PinyinLookup>) -> Self {
        Self::build(svc_id, pinyin, RuntimeUser::disabled(svc_id))
    }

    fn build(svc_id: u32, pinyin: Option<&'static dyn PinyinLookup>, user: RuntimeUser) -> Self {
        let engine = Engine::new(Config::default(), WubiIndex::embedded(), pinyin, user);
        Self {
            svc_id,
            active: Cell::new(false),
            tid: Cell::new(0),
            thread_mgr: RefCell::new(None),
            thread_advice: RefCell::new(None),
            keystroke_mgr: RefCell::new(None),
            key_sink_advised: Cell::new(false),
            composition: RefCell::new(None),
            comp_logical: Cell::new(false),
            comp_text: RefCell::new(String::new()),
            attr_atom: Cell::new(0),
            last_first_candidate: RefCell::new(None),
            scope_cache: RefCell::new(std::collections::HashMap::new()),
            scope_probes: RefCell::new(std::collections::HashMap::new()),
            scope_probe_seq: Cell::new(0),
            edit_generation: Cell::new(0),
            edit_ctx_key: Cell::new(0),
            edit_ctx: RefCell::new(None),
            deferred_pending: RefCell::new(std::collections::HashSet::new()),
            focus_dm: RefCell::new(None),
            focus_ctx: RefCell::new(None),
            edit_advice: RefCell::new(None),
            compartments: RefCell::new(None),
            modes: Cell::new(Modes::default()),
            edit_events: Cell::new(0),
            engine: RefCell::new(engine),
            tracker: Cell::new(KeyTracker::default()),
            pending_tap_up: Cell::new(None),
            last_ctx: RefCell::new(None),
            ui: RefCell::new(None),
            ui_disabled: Cell::new(false),
            anchor_probe_inflight: Cell::new(false),
            async_anchor: RefCell::new(None),
            anchor_probe_last: RefCell::new(None),
            ui_pending: RefCell::new(None),
            test_synced: Cell::new(false),
            char_cache: RefCell::new(std::collections::HashMap::new()),
            self_weak: RefCell::new(Weak::new()),
            config: RefCell::new(RuntimeConfig::new()),
            langbar: RefCell::new(None),
            langbar_attempted: Cell::new(false),
            status_ui: RefCell::new(None),
            phrase_panel: RefCell::new(None),
        }
    }

    /// 当前模式快照（中/英、全/半、标点、简繁）。
    pub(crate) fn modes(&self) -> Modes {
        self.modes.get()
    }

    /// 是否已激活（语言栏/状态条回调保护）。
    pub(crate) fn is_active(&self) -> bool {
        self.active.get()
    }

    /// 本实例的弱引用（由 `TextService::new` 在 `Rc` 构造后写入）。
    pub(crate) fn weak(&self) -> Weak<State> {
        self.self_weak.borrow().clone()
    }

    /// 线程管理器引用（`Deactivate` 移除语言栏项时需在清空之前取用）。
    pub(crate) fn thread_mgr_handle(&self) -> Option<ITfThreadMgr> {
        self.thread_mgr.borrow().clone()
    }

    /// 清空引擎输入（缓冲/页/`last_digit`/首选候选缓存；不动组合引用与模式位/词库）。
    fn clear_engine_input(&self) {
        {
            let mut e = self.engine.borrow_mut();
            let s = e.state_mut();
            s.buffer.clear();
            s.page = 0;
            s.last_digit = false;
        }
        *self.last_first_candidate.borrow_mut() = None;
    }

    /// 用户层事件前（按键线程）：收集落盘线程结果 + 合并其他进程写入（不阻塞）。
    fn sync_user_before(&self, now: u64) {
        let mut e = self.engine.borrow_mut();
        if e.user_mut().sync_before(now) {
            e.invalidate_prediction();
        }
    }

    /// 用户层事件后（按键线程）：按节流条件派发短命落盘线程（不等待完成）。
    fn sync_user_after(&self, now: u64) {
        self.engine.borrow_mut().user_mut().sync_after(now);
    }

    /// 反激活收尾：等待落盘线程结束并同步 `flush` 用户词库。
    fn shutdown_user(&self, tag: &str) {
        self.engine
            .borrow_mut()
            .user_mut()
            .shutdown(tag, now_secs());
    }

    /// 是否处于（逻辑）组合态（含异步会话排队中）。
    pub(crate) fn has_composition(&self) -> bool {
        self.comp_logical.get()
    }

    /// 标记组合开始/更新为 `raw`（编辑会话执行成功或异步派发时调用）。
    pub(crate) fn note_composition_text(&self, raw: &str) {
        self.comp_logical.set(true);
        *self.comp_text.borrow_mut() = raw.to_string();
    }

    /// 标记组合结束（提交/取消/回滚）。
    pub(crate) fn note_composition_ended(&self) {
        self.comp_logical.set(false);
        self.comp_text.borrow_mut().clear();
        *self.async_anchor.borrow_mut() = None;
        *self.anchor_probe_last.borrow_mut() = None;
    }

    /// H-07：开始一次编辑请求前记录上下文；`Start` 或上下文切换会递增代次，使旧异步会话失效。
    pub(crate) fn begin_edit_request(&self, ctx: &ITfContext, op: &EditOp) -> u64 {
        self.begin_edit_request_key(
            ctx.as_raw() as usize,
            matches!(op, EditOp::Start { .. }),
            Some(ctx),
        )
    }

    pub(crate) fn begin_edit_request_key(
        &self,
        ctx_key: usize,
        start: bool,
        ctx: Option<&ITfContext>,
    ) -> u64 {
        let ctx_changed = self.edit_ctx_key.get() != ctx_key;
        if start || ctx_changed {
            self.edit_generation
                .set(self.edit_generation.get().wrapping_add(1));
        }
        self.edit_ctx_key.set(ctx_key);
        *self.edit_ctx.borrow_mut() = ctx.cloned();
        self.edit_generation.get()
    }

    pub(crate) fn edit_session_generation(&self) -> u64 {
        self.edit_generation.get()
    }

    /// 异步编辑会话执行前校验：代次与上下文必须仍是当前请求所对应的。
    pub(crate) fn edit_session_valid(&self, generation: u64, ctx: &ITfContext) -> bool {
        self.edit_session_valid_key(generation, ctx.as_raw() as usize)
    }

    pub(crate) fn edit_session_valid_key(&self, generation: u64, ctx_key: usize) -> bool {
        self.edit_generation.get() == generation
            && ctx_key != 0
            && self.edit_ctx_key.get() == ctx_key
    }

    /// H-07：焦点丢失/上下文切换/重置/新组合生命周期：递增代次并清空当前编辑上下文。
    pub(crate) fn invalidate_edit_context(&self) {
        self.edit_generation
            .set(self.edit_generation.get().wrapping_add(1));
        self.edit_ctx_key.set(0);
        *self.edit_ctx.borrow_mut() = None;
    }

    /// 编辑会话失败回滚（宿主侧组合已清理）：复位组合逻辑状态与引擎输入。
    pub(crate) fn rollback_edit_state(&self) {
        self.note_composition_ended();
        self.clear_engine_input();
    }

    /// 清空输入：丢弃组合引用、复位组合逻辑状态与引擎输入（不动模式位/词库）。
    fn reset_input(&self) {
        self.invalidate_edit_context();
        self.composition.borrow_mut().take();
        self.note_composition_ended();
        *self.async_anchor.borrow_mut() = None;
        self.anchor_probe_inflight.set(false);
        self.clear_engine_input();
        crate::candidate::hide_ui(self, "reset-input");
    }

    /// 失焦 / 宿主终止组合 / 反激活：清引擎输入（走 `FocusLost` 事件以同步复位自动造词串）、
    /// 清组合引用与逻辑状态、复位修饰键跟踪（不写宿主文档）。
    fn reset_for_focus_loss(&self, now: u64) {
        self.invalidate_edit_context();
        self.sync_user_before(now);
        {
            let mut e = self.engine.borrow_mut();
            let _ = e.process_event(&InputEvent::FocusLost, now);
            e.clear_effects();
            let _ = e.take_error();
            let s = e.state_mut();
            s.buffer.clear();
            s.page = 0;
            s.last_digit = false;
        }
        self.composition.borrow_mut().take();
        self.note_composition_ended();
        *self.last_first_candidate.borrow_mut() = None;
        self.tracker.set(KeyTracker::default());
        self.pending_tap_up.set(None);
        crate::candidate::hide_ui(self, "focus-loss");
        crate::phrase_panel::close_if_open(self, "focus-loss");
    }

    /// 失焦/宿主终止组合时默认提交的文本：当前缓冲的首选候选（与空格选词一致），
    /// 无候选时为原码（不丢字）；缓冲为空返回 `None`。
    fn focus_commit_text(&self) -> Option<String> {
        let buf = self.engine.borrow().state().buffer.clone();
        if buf.is_empty() {
            return None;
        }
        let first = self.last_first_candidate.borrow().clone();
        Some(first.unwrap_or(buf))
    }

    fn invalidate_input_scope(&self) {
        self.scope_cache.borrow_mut().clear();
        self.scope_probes.borrow_mut().clear();
    }

    fn invalidate_input_scope_ctx(&self, key: usize) {
        self.scope_cache.borrow_mut().remove(&key);
        self.scope_probes.borrow_mut().remove(&key);
    }

    /// 只读文档 / 上下文禁用（`GUID_COMPARTMENT_KEYBOARD_DISABLED`）/ 密码输入范围 →
    /// 全部按键放行、不组字（§4.4/§4.7）。返回阻止原因（用于 trace）。
    pub(crate) fn block_reason(&self, ctx: &ITfContext) -> Option<&'static str> {
        if let Ok(status) = unsafe { ctx.GetStatus() } {
            if (status.dwDynamicFlags & TF_SD_READONLY) != 0 {
                return Some("readonly");
            }
        }
        if let Ok(cm) = ctx.cast::<ITfCompartmentMgr>() {
            if let Ok(comp) = unsafe { cm.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED) } {
                if let Ok(mut var) = unsafe { comp.GetValue() } {
                    let disabled = unsafe {
                        let inner = &*var.Anonymous.Anonymous;
                        if inner.vt == windows::Win32::System::Variant::VT_I4 {
                            inner.Anonymous.lVal != 0
                        } else if inner.vt == VT_BOOL {
                            inner.Anonymous.boolVal.as_bool()
                        } else {
                            false
                        }
                    };
                    crate::edit::clear_variant(&mut var);
                    if disabled {
                        return Some("disabled");
                    }
                }
            }
        }
        if self.password_input(ctx) {
            return Some("password");
        }
        None
    }

    /// 密码输入范围（`GUID_PROP_INPUTSCOPE` 含 `IS_PASSWORD`）按上下文缓存确认结果；
    /// 同步拒绝/异步未决/读取失败均为未知，按 fail-closed 放行按键（不组字/不输出内容 trace），
    /// 同时排队只读异步探测，完成后仅对仍有效的上下文/令牌回填。
    fn password_input(&self, ctx: &ITfContext) -> bool {
        let key = ctx.as_raw() as usize;
        if key == 0 {
            return true;
        }
        if let Some(&pwd) = self.scope_cache.borrow().get(&key) {
            return pwd;
        }
        if self.scope_probes.borrow().contains_key(&key) {
            return true;
        }
        let token = self.scope_probe_seq.get().wrapping_add(1);
        self.scope_probe_seq.set(token);
        self.scope_probes.borrow_mut().insert(key, token);
        let outcome = probe_password_scope(ctx, self.tid.get(), self.weak(), key, token);
        if let Some(pwd) = outcome {
            self.scope_cache.borrow_mut().insert(key, pwd);
            if self.scope_probes.borrow().get(&key) == Some(&token) {
                self.scope_probes.borrow_mut().remove(&key);
            }
        }
        let pwd = outcome.unwrap_or(true);
        trace::trace!(
            "scope probe svc={} ctx=0x{key:x} password={} known={}",
            self.svc_id,
            u8::from(pwd),
            u8::from(outcome.is_some())
        );
        pwd
    }

    /// 把 `modes` 写进引擎 `State` 的四个模式位（每次引擎调用前同步，compartment 为真源）。
    fn sync_modes_to_engine(&self) {
        let m = self.modes.get();
        let mut e = self.engine.borrow_mut();
        {
            let s = e.state();
            // T4.4：模式未变时不走 state_mut（避免无谓推进 revision 使预测缓存失效）。
            if s.chinese == m.chinese
                && s.full_width == m.full_width
                && s.chinese_punct == m.chinese_punct
                && s.traditional == m.traditional
            {
                return;
            }
        }
        let s = e.state_mut();
        s.chinese = m.chinese;
        s.full_width = m.full_width;
        s.chinese_punct = m.chinese_punct;
        s.traditional = m.traditional;
    }

    /// 跟踪到的修饰键 ∪ 物理修饰键（真实宿主用；直连通道物理为空）。
    fn effective_mods(&self) -> Modifiers {
        let t = self.tracker.get().mods();
        let p = physical_mods();
        Modifiers {
            ctrl: t.ctrl || p.ctrl,
            alt: t.alt || p.alt,
            win: t.win || p.win,
            shift: t.shift || p.shift,
        }
    }

    /// 用 `ToUnicodeEx` + 当前键盘布局把虚拟键转成可打印字符（`' '` 或 ASCII 图形字符；控制字符
    /// 返回 `None` 让状态机按 `vk` 归一化）。`overlay_mods` 把跟踪到的修饰键叠进键盘状态表，
    /// 保证直连通道无物理按键状态时 Shift+数字/标点等也能得到正确字符。
    fn translate_char(&self, vk_code: u32, meta: KeyMeta, mods: Modifiers) -> Option<char> {
        // T4.4：同一 (HKL, vk, scan, shift, caps) 的 ToUnicodeEx 结果缓存（其调用 ~50-100 µs，
        // 每键 test+process 各一次）；仅缓存成功的可打印字符（死键/无字符走完整路径保留死键副作用）。
        let hkl = unsafe { GetKeyboardLayout(0) };
        // CapsLock 取 toggle 位（低 bit），不能用高 bit（那只在按住瞬间为 1）；否则缓存键恒为
        // false，开关 CapsLock 后会命中上一次的大小写字符结果。
        let caps = caps_lock_toggled();
        let key = (hkl.0 as isize, vk_code, meta.scan, mods.shift, caps);
        if let Some(hit) = self.char_cache.borrow().get(&key) {
            return *hit;
        }
        let result = unsafe {
            let mut state = [0u8; 256];
            let _ = GetKeyboardState(&mut state);
            overlay_mods(&mut state, mods);
            let mut buf = [0u16; 4];
            let n = ToUnicodeEx(
                vk_code,
                u32::from(meta.scan),
                &state,
                &mut buf,
                0,
                Some(hkl),
            );
            if n == 1 {
                char::from_u32(u32::from(buf[0])).filter(|ch| *ch == ' ' || ch.is_ascii_graphic())
            } else {
                None
            }
        };
        if result.is_some() {
            let mut c = self.char_cache.borrow_mut();
            if c.len() >= 256 {
                c.clear();
            }
            c.insert(key, result);
        }
        result
    }

    /// CapsLock 大写直通键：字母及当前键盘布局产生的 ASCII 标点（不含 Ctrl/Alt/Win 组合）。
    /// 大写模式下空闲标点直接交宿主输出英文半角符号（`,` `.` `;` `'` `[` `]` `!` `(` 等），
    /// 不再经五笔引擎映射成中文全角标点，也不触发中文自动配对。
    fn caps_lock_passthrough(&self, vk_code: u32, meta: KeyMeta) -> bool {
        let mods = self.effective_mods();
        if mods.ctrl || mods.alt || mods.win {
            return false;
        }
        if is_ascii_letter_vk(vk_code) {
            return true;
        }
        self.translate_char(vk_code, meta, mods)
            .is_some_and(|ch| ch.is_ascii_punctuation())
    }

    /// 虚拟键 + 修饰键 → 引擎事件。`Shift+Space` 按 §4.4 转 `ToggleFullWidth`（重复只吞不切）；
    /// 带 Ctrl/Alt/Win 的键 `ch` 置空（由状态机按 `vk` 过滤，`Ctrl+.` 弦匹配不受控制字符影响）。
    fn make_input_event(&self, vk_code: u32, meta: KeyMeta) -> MappedKey {
        let mods = self.effective_mods();
        // 默认快捷键 Ctrl+Shift+S：显示/隐藏状态栏（不进引擎；长按重复只吞不切）。
        if vk_code == 'S' as u32 && mods.ctrl && mods.shift && !mods.alt && !mods.win {
            return if meta.repeat {
                MappedKey::ConsumeNoop
            } else {
                MappedKey::ToggleStatusBar
            };
        }
        // T3.6 造词面板快捷键（`keys.phrase_panel`，默认 Ctrl+Shift+Z）。
        let phrase_spec = self.config.borrow().config().keys.phrase_panel.clone();
        if crate::keymap::chord_matches_spec(&phrase_spec, vk_code, mods) {
            return if meta.repeat {
                MappedKey::ConsumeNoop
            } else {
                MappedKey::TogglePhrasePanel
            };
        }
        if vk_code == VK_SPACE.0 as u32 && mods.shift && !mods.ctrl && !mods.alt && !mods.win {
            return if meta.repeat {
                MappedKey::ConsumeNoop
            } else {
                MappedKey::Event(InputEvent::ToggleFullWidth)
            };
        }
        let ch = if mods.ctrl || mods.alt || mods.win {
            None
        } else {
            self.translate_char(vk_code, meta, mods)
        };
        MappedKey::Event(InputEvent::Key(KeyEvent::new(
            ch,
            vk_code,
            mods,
            meta.repeat,
        )))
    }

    /// 只读预测引擎是否消费（同步模式位到引擎，不改进度/词库/副作用）。
    fn predict_engine(&self, event: &InputEvent, now: u64) -> EngineOutput {
        self.sync_modes_to_engine();
        let e = self.engine.borrow();
        e.predict_event(event, now)
    }

    /// 未消费按键也交给引擎观察（`last_digit`、自动造词复位等簿记），无提交/模式变化；
    /// 与预测同一纯路径、可重复调用。
    fn observe_unconsumed(&self, event: &InputEvent, now: u64) {
        let mut e = self.engine.borrow_mut();
        let out = e.process_event(event, now);
        debug_assert!(
            !out.consumed,
            "observe_unconsumed 收到会被消费的事件: {event:?}"
        );
        e.clear_effects();
        let _ = e.take_error();
    }

    /// 真正执行一个事件：写引擎、按 `output.mode` 同步 `modes` 并写回 compartment、推导编辑操作。
    pub(crate) fn calc_event(&self, event: &InputEvent, comp_active: bool, now: u64) -> KeyCalc {
        self.test_synced.set(false);
        self.calc_event_impl(event, comp_active, now, false)
    }

    /// `skip_user_sync=true`：同一按键的 `OnTestKeyDown` 刚完成用户层同步（无需再次 stat 日志）。
    fn calc_event_impl(
        &self,
        event: &InputEvent,
        comp_active: bool,
        now: u64,
        skip_user_sync: bool,
    ) -> KeyCalc {
        // T2.10：用户层先合并其他进程写入/收集落盘结果，再算本次事件；事件后按节流派发落盘。
        if !skip_user_sync {
            self.sync_user_before(now);
        }
        self.sync_modes_to_engine();
        let before = self.modes.get();
        let out = {
            let mut e = self.engine.borrow_mut();
            e.process_event(event, now)
        };
        self.sync_user_after(now);
        let after = Modes::from_flags(&out.mode);
        let mut mode_changed = false;
        if after != before {
            self.modes.set(after);
            mode_changed = true;
            let comps = self.compartments.borrow();
            if let Some(comps) = comps.as_ref() {
                comps.write_modes(self.tid.get(), &after);
            }
            // 任一来源（键盘/状态条/语言栏）切模式后，语言栏图标与状态条同步刷新。
            crate::langbar::update_langbar(self);
            crate::status_bar::refresh_statusbar(self);
        }
        if out.composition.is_some() {
            *self.last_first_candidate.borrow_mut() =
                out.candidates.items.first().map(|c| c.text.to_string());
        } else {
            *self.last_first_candidate.borrow_mut() = None;
        }
        let op = derive_op(&out, comp_active);
        KeyCalc {
            eaten: out.consumed,
            op,
            output: out,
            mode_changed,
            toggle_statusbar: false,
        }
    }

    /// `OnTestKeyDown` 的纯判定（会更新修饰键跟踪器；不改引擎进度/不产生提交）：
    /// 修饰键本身放行（返回 false）；其它键返回引擎预测的 `consumed`。未消费时让引擎观察簿记。
    pub(crate) fn test_key_down(&self, vk_code: u32, lparam: isize, now: u64) -> bool {
        let meta = KeyMeta::from_lparam(lparam);
        self.pending_tap_up.set(None);
        if !self.active.get() {
            return false;
        }
        self.test_synced.set(false);
        self.sync_user_before(now);
        self.test_synced.set(true);
        let mut tr = self.tracker.get();
        if let Some(slot) = modifier_slot(vk_code, meta) {
            tr.modifier_down(slot, meta.repeat);
            self.tracker.set(tr);
            return false;
        }
        tr.other_key();
        self.tracker.set(tr);
        // 造词面板打开时，所有非修饰键均被面板消费（与 calc_key_down 一致）。
        if crate::phrase_panel::is_open(self) {
            return true;
        }
        // CapsLock 开启（无组合态）：字母与 ASCII 标点直通宿主（大写字母/英文半角符号），不进入五笔。
        if !self.has_composition()
            && caps_lock_toggled()
            && self.caps_lock_passthrough(vk_code, meta)
        {
            return false;
        }
        match self.make_input_event(vk_code, meta) {
            MappedKey::ConsumeNoop => true,
            MappedKey::ToggleStatusBar => true,
            MappedKey::TogglePhrasePanel => true,
            MappedKey::Event(ev) => {
                let consumed = self.predict_engine(&ev, now).consumed;
                if consumed {
                    true
                } else {
                    self.observe_unconsumed(&ev, now);
                    false
                }
            }
        }
    }

    /// `OnKeyDown` 的非 COM 部分：更新跟踪器/引擎/模式并返回 `KeyCalc`（`op` 由 COM 层执行）。
    pub(crate) fn calc_key_down(
        &self,
        vk_code: u32,
        lparam: isize,
        comp_active: bool,
        now: u64,
    ) -> KeyCalc {
        let meta = KeyMeta::from_lparam(lparam);
        if !self.active.get() {
            return KeyCalc::unconsumed();
        }
        let mut tr = self.tracker.get();
        if let Some(slot) = modifier_slot(vk_code, meta) {
            // 修饰键本身不消费；这里幂等记账（宿主只发 OnKeyDown 不调 OnTestKeyDown 时兜底）
            tr.modifier_down(slot, meta.repeat);
            self.tracker.set(tr);
            return KeyCalc::unconsumed();
        }
        tr.other_key();
        self.tracker.set(tr);
        self.pending_tap_up.set(None);
        if crate::phrase_panel::is_open(self) {
            let mods = self.effective_mods();
            let phrase_spec = self.config.borrow().config().keys.phrase_panel.clone();
            if crate::keymap::chord_matches_spec(&phrase_spec, vk_code, mods) {
                if !meta.repeat {
                    crate::phrase_panel::close(self, "hotkey");
                }
            } else if !(mods.ctrl || mods.alt || mods.win) {
                crate::phrase_panel::on_key(self, vk_code, meta.repeat, mods.shift, now);
            }
            return KeyCalc {
                eaten: true,
                ..KeyCalc::unconsumed()
            };
        }
        // CapsLock 开启（无组合态）：字母/ASCII 标点放行给宿主 → 输出大写字母/英文半角符号。
        if !comp_active
            && !self.has_composition()
            && caps_lock_toggled()
            && self.caps_lock_passthrough(vk_code, meta)
        {
            return KeyCalc::unconsumed();
        }
        let skip_user_sync = self.test_synced.replace(false);
        match self.make_input_event(vk_code, meta) {
            MappedKey::ConsumeNoop => KeyCalc {
                eaten: true,
                ..KeyCalc::unconsumed()
            },
            MappedKey::ToggleStatusBar => KeyCalc {
                eaten: true,
                toggle_statusbar: true,
                ..KeyCalc::unconsumed()
            },
            MappedKey::TogglePhrasePanel => {
                if !meta.repeat {
                    crate::phrase_panel::open(self, now);
                }
                KeyCalc {
                    eaten: true,
                    ..KeyCalc::unconsumed()
                }
            }
            MappedKey::Event(ev) => self.calc_event_impl(&ev, comp_active, now, skip_user_sync),
        }
    }

    /// `OnTestKeyUp`：修饰键抬起先在跟踪器上释放并预测单按是否被消费；其它键不消费。
    /// 重复调用（部分宿主对一次 keyup 多次 Test）返回缓存的预测结果。
    pub(crate) fn test_key_up(&self, vk_code: u32, lparam: isize, now: u64) -> bool {
        let meta = KeyMeta::from_lparam(lparam);
        if !self.active.get() {
            return false;
        }
        let Some(slot) = modifier_slot(vk_code, meta) else {
            self.pending_tap_up.set(None);
            return false;
        };
        let mut tr = self.tracker.get();
        if tr.is_down(slot) {
            let tap = tr.modifier_up(slot);
            self.tracker.set(tr);
            self.pending_tap_up.set(tap);
            match tap {
                Some(k) => {
                    self.predict_engine(&InputEvent::ModifierTap(k), now)
                        .consumed
                }
                None => false,
            }
        } else {
            match self.pending_tap_up.get() {
                Some(k) if slot.tap_key() == Some(k) => {
                    self.predict_engine(&InputEvent::ModifierTap(k), now)
                        .consumed
                }
                _ => false,
            }
        }
    }

    /// `OnKeyUp` 的非 COM 部分：非修饰键不消费；修饰键取 `OnTestKeyUp` 暂存的单按（或兜底现场释放）
    /// 走引擎 `ModifierTap`（切中/英等），返回 `KeyCalc`。
    pub(crate) fn calc_key_up(
        &self,
        vk_code: u32,
        lparam: isize,
        comp_active: bool,
        now: u64,
    ) -> KeyCalc {
        let meta = KeyMeta::from_lparam(lparam);
        if !self.active.get() {
            return KeyCalc::unconsumed();
        }
        let Some(slot) = modifier_slot(vk_code, meta) else {
            self.pending_tap_up.set(None);
            return KeyCalc::unconsumed();
        };
        let tap = match self.pending_tap_up.take() {
            Some(k) => Some(k),
            None => {
                let mut tr = self.tracker.get();
                let k = tr.modifier_up(slot);
                self.tracker.set(tr);
                k
            }
        };
        match tap {
            Some(k) => self.calc_event(&InputEvent::ModifierTap(k), comp_active, now),
            None => KeyCalc::unconsumed(),
        }
    }

    /// 是否存在组合引用、逻辑组合或未清引擎缓冲（外部切英文时需要收尾）。
    fn has_composition_input(&self) -> bool {
        self.has_composition()
            || self.composition.borrow().is_some()
            || !self.engine.borrow().state().buffer.is_empty()
    }

    /// 已取消/尝试取消旧组合后，清引擎缓冲/页码与自动造词跟踪器，防切回中文旧码复活。
    fn clear_external_english_engine(&self, now: u64) {
        {
            let mut e = self.engine.borrow_mut();
            // FocusLost 仅用于清空 buffer/page/last_digit 并复位 auto_phrase 串；其输出 commit 丢弃，
            // 不学习/不写用户层、不触发自动造词副作用。
            let _ = e.process_event(&InputEvent::FocusLost, now);
            e.clear_effects();
            let _ = e.take_error();
        }
        *self.last_first_candidate.borrow_mut() = None;
        *self.async_anchor.borrow_mut() = None;
        self.anchor_probe_inflight.set(false);
    }

    /// M-15：外部把 OPENCLOSE 从中文切到英文且当前有组合输入时，取消宿主组合（优先 `EditOp::Cancel`，
    /// 同步被拒走异步降级），并立即清引擎缓冲/自动造词跟踪器；无焦点或取消失败也至少清本地状态。
    fn clear_external_english_composition(
        self: &Rc<Self>,
        ctx: Option<ITfContext>,
        sink: Option<ITfCompositionSink>,
        now: u64,
    ) {
        if let (Some(ctx), Some(sink)) = (ctx, sink) {
            match crate::edit::request_edit(self, &ctx, EditOp::Cancel, sink) {
                crate::edit::RequestStatus::SyncDone => {}
                crate::edit::RequestStatus::AsyncPending => {
                    // 异步取消已排队；沿用 dispatch_edit 的乐观状态，组合引用待 DoEditSession 取走。
                    self.note_composition_ended();
                }
                crate::edit::RequestStatus::Failed => {
                    // 同步/异步均失败：丢弃本地组合引用与逻辑状态，至少不再复活旧缓冲。
                    self.composition.borrow_mut().take();
                    self.note_composition_ended();
                }
            }
        } else {
            self.composition.borrow_mut().take();
            self.note_composition_ended();
        }
        self.clear_external_english_engine(now);
        trace::trace!(
            "external english clears composition svc={} buf_cleared=1",
            self.svc_id
        );
    }

    /// `ITfCompartmentEventSink::OnChange`：按 GUID 辨识种类 → 从已绑定 compartment 读回值 →
    /// 更新本地模式（只读不写，因此不存在写回递归）。未绑定（激活初始化中/Deactivate 后）忽略。
    fn apply_compartment_change(self: &Rc<Self>, kind: CompartmentKind, sink: ITfCompositionSink) {
        let (before, after) = {
            let comps = self.compartments.borrow();
            let Some(comps) = comps.as_ref() else {
                trace::trace!(
                    "compartment change svc={} {kind} ignored (unbound)",
                    self.svc_id
                );
                return;
            };
            let before = self.modes.get();
            (before, comps.apply_change(kind, before))
        };
        let leaving_composition = kind == CompartmentKind::OpenClose
            && before.chinese
            && !after.chinese
            && self.has_composition_input();
        // 未绑定任何文档焦点时忽略外部变化：Chromium/WebView2 在焦点建立前会把线程
        // OPENCLOSE/CONVERSION 清 0（宿主初始化行为），不能当成用户切英文/半角标点；
        // 获得焦点时由 `bind_focus` 写回本实例当前模式（TSF 约定以 TIP 写回为准）。
        if self.focus_dm.borrow().is_none() {
            if leaving_composition {
                self.clear_external_english_composition(None, None, now_secs());
            }
            trace::trace!(
                "compartment change svc={} {kind} ignored (no focus)",
                self.svc_id
            );
            return;
        }
        if leaving_composition {
            let ctx = self.focus_ctx.borrow().clone().or_else(|| unsafe {
                self.composition
                    .borrow()
                    .as_ref()
                    .and_then(|c| c.GetRange().ok())
                    .and_then(|r| r.GetContext().ok())
            });
            self.clear_external_english_composition(ctx, Some(sink), now_secs());
        }
        self.modes.set(after);
        if !after.chinese {
            crate::candidate::hide_ui(self, "compartment-english");
        }
        // 外部（其它实例/宿主）改 compartment：语言栏图标与状态条同步刷新。
        crate::langbar::update_langbar(self);
        crate::status_bar::refresh_statusbar(self);
        trace::trace!(
            "compartment change svc={} {kind} changed={} modes {}",
            self.svc_id,
            u8::from(after != before),
            after.label()
        );
    }
}

/// 只读探测 `GUID_PROP_INPUTSCOPE` 是否含 `IS_PASSWORD`（独立只读编辑会话；结果三态：`None`=未知）。
#[implement(ITfEditSession)]
struct ScopeProbe {
    ctx: ITfContext,
    result: Rc<Cell<Option<bool>>>,
    st: Weak<State>,
    ctx_key: usize,
    token: u64,
    _guard: ObjectGuard,
}

impl ITfEditSession_Impl for ScopeProbe_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        ffi_catch_com!({
            let res = read_password_scope(&self.ctx, ec);
            self.result.set(res);
            if let Some(st) = self.st.upgrade() {
                let valid = st.scope_probes.borrow().get(&self.ctx_key) == Some(&self.token);
                if valid {
                    if let Some(v) = res {
                        st.scope_cache.borrow_mut().insert(self.ctx_key, v);
                    }
                    st.scope_probes.borrow_mut().remove(&self.ctx_key);
                }
            }
            Ok(())
        })
    }
}

/// 同步优先探测；拒绝同步/异步未决时排队只读异步探测并返回 `None`（未知期间由调用方 fail-closed）。
fn probe_password_scope(
    ctx: &ITfContext,
    tid: u32,
    st: Weak<State>,
    ctx_key: usize,
    token: u64,
) -> Option<bool> {
    let out = Rc::new(Cell::new(None));
    let probe = ScopeProbe {
        ctx: ctx.clone(),
        result: out.clone(),
        st: st.clone(),
        ctx_key,
        token,
        _guard: ObjectGuard::new(),
    };
    let session: ITfEditSession = probe.into();
    match unsafe { ctx.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READ) } {
        Ok(hr) => {
            if out.get().is_some() {
                return out.get();
            }
            if hr == TF_S_ASYNC {
                return None;
            }
            if hr.ok().is_err() {
                trace::trace!("scope probe request failed hr={hr:?}");
            }
        }
        Err(e) => {
            trace::trace!("scope probe request failed {e:?}");
        }
    }
    // 同步被拒或未执行：排队异步只读会话；结果在 DoEditSession 中按令牌回填。
    let async_out = Rc::new(Cell::new(None));
    let async_probe = ScopeProbe {
        ctx: ctx.clone(),
        result: async_out,
        st: st.clone(),
        ctx_key,
        token,
        _guard: ObjectGuard::new(),
    };
    let async_session: ITfEditSession = async_probe.into();
    match unsafe { ctx.RequestEditSession(tid, &async_session, TF_ES_ASYNCDONTCARE | TF_ES_READ) } {
        Ok(_) => {}
        Err(e) => {
            if let Some(s) = st.upgrade() {
                if s.scope_probes.borrow().get(&ctx_key) == Some(&token) {
                    s.scope_probes.borrow_mut().remove(&ctx_key);
                }
            }
            trace::trace!("scope probe async request failed {e:?}");
        }
    }
    out.get()
}

fn read_password_scope(ctx: &ITfContext, ec: u32) -> Option<bool> {
    unsafe {
        let mut sel = [TF_SELECTION {
            range: ManuallyDrop::new(None),
            style: TF_SELECTIONSTYLE::default(),
        }];
        let mut fetched = 0u32;
        let sel_res = ctx.GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched);
        if sel_res.is_err() || fetched == 0 {
            trace::trace!("scope read selection failed res={sel_res:?} fetched={fetched}");
            ManuallyDrop::drop(&mut sel[0].range);
            return None;
        }
        let result = (|| -> Option<bool> {
            let range = (*sel[0].range).as_ref()?;
            // TSF 约定：输入范围由应用通过 ITextStoreACP/ITfContextOwner 属性提供，
            // TIP 侧读 `ITfContext::GetAppProperty(GUID_PROP_INPUTSCOPE)`（不是 ITfProperty）。
            let prop = match ctx.GetAppProperty(&GUID_PROP_INPUTSCOPE) {
                Ok(p) => p,
                Err(e) => {
                    trace::trace!("scope read GetAppProperty failed {e:?}");
                    return None;
                }
            };
            match prop.GetValue(ec, range) {
                Ok(mut var) => {
                    let res = variant_is_password(&var);
                    crate::edit::clear_variant(&mut var);
                    trace::trace!("scope read GetValue res={res:?}");
                    res
                }
                // 属性读取失败不能直接当作“非密码”：仅当枚举确认该选区没有任何输入范围属性时判干净，
                // 存在范围但读取失败/枚举失败保持未知由调用方 fail-closed 并重试。
                // TSF 规范：选区没有输入范围属性时 GetValue 返回 E_FAIL（等价“无范围”→非密码）；
                // 其他读取错误（锁/访问等）保持未知，fail-closed 并按代次重试。
                Err(e) if e.code() == windows::Win32::Foundation::E_FAIL => Some(false),
                Err(e) => {
                    trace::trace!("scope read GetValue failed {e:?}");
                    None
                }
            }
        })();
        ManuallyDrop::drop(&mut sel[0].range);
        result
    }
}

fn variant_is_password(var: &VARIANT) -> Option<bool> {
    unsafe {
        let inner = &*var.Anonymous.Anonymous;
        if inner.vt == VT_EMPTY {
            return Some(false);
        }
        if inner.vt != VT_UNKNOWN {
            return None;
        }
        let unk_opt = &*inner.Anonymous.punkVal;
        let unk = unk_opt.as_ref()?;
        let scope = unk.cast::<ITfInputScope>().ok()?;
        let mut ptr: *mut InputScope = std::ptr::null_mut();
        let mut count: u32 = 0;
        if scope.GetInputScopes(&mut ptr, &mut count).is_err() {
            if !ptr.is_null() {
                CoTaskMemFree(Some(ptr as *const c_void));
            }
            return None;
        }
        if count == 0 {
            if !ptr.is_null() {
                CoTaskMemFree(Some(ptr as *const c_void));
            }
            return Some(false);
        }
        if ptr.is_null() {
            return None;
        }
        let list = std::slice::from_raw_parts(ptr, count as usize);
        let pwd = list.contains(&IS_PASSWORD);
        CoTaskMemFree(Some(ptr as *const c_void));
        Some(pwd)
    }
}

/// 执行 `calc.op`（无则不执行；`Update` 同文本跳过）；失败时重置输入并返回未消费
/// （保持状态与宿主文档一致）。
pub(crate) fn dispatch_edit(
    st: &Rc<State>,
    ctx: &ITfContext,
    calc: KeyCalc,
    sink: ITfCompositionSink,
    tag: &str,
) -> bool {
    let op_label = calc.op.as_ref().map_or("-", EditOp::label);
    trace::trace!(
        "{tag} calc svc={} eaten={} op={op_label} buf={:?} cand={} commit={:?} mixed={}",
        st.svc_id,
        u8::from(calc.eaten),
        st.engine.borrow().state().buffer,
        calc.output.candidates.total,
        calc.output
            .commit
            .as_ref()
            .map(|c| c.text.to_string())
            .unwrap_or_default(),
        u8::from(calc.output.mode.mixed_pinyin),
    );
    // T2.8：引擎 `beep` 输出（空码/输入超限/第五码忽略/二三候选缺位等，已受 `input.beep_on_invalid`
    // 控制）在此统一触发系统提示音，trace 记录以便独立校验。
    if calc.output.beep {
        trace::trace!("beep svc={} tag={tag}", st.svc_id);
        let _ = unsafe { MessageBeep(MB_OK) };
    }
    if calc.toggle_statusbar {
        trace::trace!("{tag} hotkey=statusbar-toggle svc={}", st.svc_id);
        crate::status_bar::toggle_statusbar(st);
    }
    let Some(op) = calc.op.as_ref() else {
        return calc.eaten;
    };
    let op = op.clone();
    if let EditOp::Update(text) = &op {
        if st.has_composition() && *st.comp_text.borrow() == *text {
            trace::trace!(
                "{tag} edit skip svc={} op=update same_text={text:?}",
                st.svc_id
            );
            // 翻页等不重发 SetText，但候选窗内容/位置需随引擎输出刷新。
            crate::candidate::refresh_ui(st, ctx, &calc.output);
            return calc.eaten;
        }
    }
    let res = crate::edit::request_edit(st, ctx, op.clone(), sink);
    let eaten = match res {
        RequestStatus::SyncDone => {
            crate::candidate::refresh_ui(st, ctx, &calc.output);
            calc.eaten
        }
        RequestStatus::AsyncPending => {
            match &op {
                EditOp::Start { raw } | EditOp::Update(raw) => st.note_composition_text(raw),
                EditOp::Commit {
                    then: Some(raw), ..
                } => st.note_composition_text(raw),
                EditOp::Commit { then: None, .. } | EditOp::Cancel => st.note_composition_ended(),
                EditOp::Insert { .. } => {}
            }
            crate::candidate::refresh_ui(st, ctx, &calc.output);
            calc.eaten
        }
        RequestStatus::Failed => {
            trace::trace!("{tag} edit failed svc={}; reset input", st.svc_id);
            st.reset_input();
            false
        }
    };
    eaten
}

/// 输入被阻止（只读/禁用/密码框）：取消残留组合（尽力）、清输入、放行按键。
fn handle_blocked(
    st: &Rc<State>,
    ctx: &ITfContext,
    reason: &'static str,
    sink: ITfCompositionSink,
) -> bool {
    if st.has_composition() {
        let comp = st.composition.borrow().clone();
        let status = crate::edit::request_edit_sync(st, ctx, EditOp::Cancel, sink);
        if !matches!(status, RequestStatus::SyncDone) {
            if let Some(comp) = comp {
                if st.composition.borrow().is_some() {
                    let _ = crate::edit::request_deferred_cancel(st, ctx, comp);
                }
            }
        }
    }
    st.reset_input();
    st.tracker.set(KeyTracker::default());
    st.pending_tap_up.set(None);
    trace::trace!("OnKeyDown blocked svc={} reason={reason}", st.svc_id);
    false
}

fn handle_key_down(
    st: &Rc<State>,
    ctx: &ITfContext,
    vk_code: u32,
    lparam: isize,
    sink: ITfCompositionSink,
    now: u64,
) -> bool {
    let comp_active = st.has_composition();
    let calc = st.calc_key_down(vk_code, lparam, comp_active, now);
    dispatch_edit(st, ctx, calc, sink, "OnKeyDown")
}

fn handle_key_up(
    st: &Rc<State>,
    ctx: &ITfContext,
    vk_code: u32,
    lparam: isize,
    sink: ITfCompositionSink,
    now: u64,
) -> bool {
    let comp_active = st.has_composition();
    let calc = st.calc_key_up(vk_code, lparam, comp_active, now);
    if !calc.eaten && calc.op.is_none() {
        return false;
    }
    dispatch_edit(st, ctx, calc, sink, "OnKeyUp")
}

/// 失焦/反激活/切换文档时若仍在组合态：用当前首选（或原码）同步提交到旧上下文（不丢字）。
fn try_commit_composition(svc: &TextService_Impl, st: &Rc<State>, tag: &str) -> bool {
    if !st.has_composition() {
        return false;
    }
    // 组合归属优先：取组合 range 所属上下文；异步/无范围时回退焦点上下文。
    let comp = st.composition.borrow().clone();
    let comp_ctx = comp
        .as_ref()
        .and_then(|c| unsafe { c.GetRange().ok().and_then(|r| r.GetContext().ok()) });
    let ctx = comp_ctx.or_else(|| st.focus_ctx.borrow().clone());
    let Some(ctx) = ctx else {
        return false;
    };
    let Some(text) = st.focus_commit_text() else {
        // 有组合但没有可提交文本：至少尝试异步取消旧组合，避免残留。
        if let Some(comp) = comp {
            let _ = crate::edit::request_deferred_cancel(st, &ctx, comp);
        }
        return false;
    };
    let sink: ITfCompositionSink =
        ComObjectInterface::<ITfCompositionSink>::as_interface_ref(svc).to_owned();
    let status = crate::edit::request_edit_sync(
        st,
        &ctx,
        EditOp::Commit {
            text: text.clone(),
            caret_back: 0,
            then: None,
        },
        sink,
    );
    let mut ok = matches!(status, RequestStatus::SyncDone);
    let mut deferred = false;
    if !ok {
        // M-02：同步提交被拒/失败时，独立排队旧上下文异步提交；调用方随后可安全清理新状态，
        // DeferredEdit 持有旧 comp/ctx 完成旧文档上屏（不丢字、不污染新上下文）。
        if let Some(comp) = comp {
            deferred = crate::edit::request_deferred_commit(st, &ctx, comp, text.clone());
            ok = false;
        }
    }
    trace::trace!(
        "{tag}: focus-loss commit svc={} text={text:?} ok={} deferred={}",
        st.svc_id,
        u8::from(ok),
        u8::from(deferred)
    );
    crate::candidate::hide_ui(st, tag);
    ok
}

#[implement(
    ITfTextInputProcessorEx,
    ITfThreadMgrEventSink,
    ITfTextEditSink,
    ITfKeyEventSink,
    ITfCompositionSink,
    ITfCompartmentEventSink,
    ITfDisplayAttributeProvider
)]
pub(crate) struct TextService(Rc<State>, #[allow(dead_code)] ObjectGuard);

impl TextService {
    pub(crate) fn new() -> Self {
        // H-08：State 字段声明在计数守卫之前 → 析构时先释放 State（线程/窗口/COM 清理），再由
        // ObjectGuard Drop 归还对象计数，避免另一线程在清理尚未完成时看到 0 而卸载 DLL。
        let guard = ObjectGuard::new();
        let id = NEXT_SVC_ID.fetch_add(1, Ordering::SeqCst);
        trace::trace!("svc created id={id}");
        let st = Rc::new(State::new_runtime(id));
        *st.self_weak.borrow_mut() = Rc::downgrade(&st);
        Self(st, guard)
    }

    #[cfg(test)]
    pub(crate) fn state_weak(&self) -> Weak<State> {
        Rc::downgrade(&self.0)
    }
}

/// 绑定/初始化模式 compartment（线程级）。失败不阻塞激活：记 trace、返回 `None` 走默认模式。
fn bind_compartments(
    svc: &TextService_Impl,
    tm: &ITfThreadMgr,
    tid: u32,
    defaults: Modes,
) -> (Option<CompartmentSet>, Modes) {
    let sink: ITfCompartmentEventSink =
        ComObjectInterface::<ITfCompartmentEventSink>::as_interface_ref(svc).to_owned();
    let sink_unk: IUnknown = match sink.cast() {
        Ok(u) => u,
        Err(e) => {
            trace::trace!("Activate: compartment sink cast failed {e:?} (defaults)");
            return (None, defaults);
        }
    };
    let set = match CompartmentSet::bind(tm, &sink_unk) {
        Ok(s) => s,
        Err(e) => {
            trace::trace!("Activate: compartment bind failed {e:?} (continue with defaults)");
            return (None, defaults);
        }
    };
    // 此时 State 尚未保存 set/modes：SetValue 同步回调 OnChange 会看到“未绑定”而忽略，
    // 初始化完成后由调用方写入最终 modes，避免重入竞争。
    let modes = set.initialize(tid, defaults);
    trace::trace!("Activate: compartments bound; modes {}", modes.label());
    (Some(set), modes)
}

fn activate(
    svc: &TextService_Impl,
    st: &Rc<State>,
    ptim: Ref<'_, ITfThreadMgr>,
    tid: u32,
) -> Result<()> {
    if ptim.is_null() {
        return Ok(());
    }
    if st.active.get() {
        // 幂等：同一线程管理器与 tid 再次 Activate/ActivateEx 直接成功（不重复挂 sink）；
        // 不同线程/ tid 则完整停用后重绑。
        let same = {
            let cur = st.thread_mgr.borrow();
            match (cur.as_ref(), ptim.as_ref()) {
                (Some(old), Some(new)) => old.as_raw() == new.as_raw() && st.tid.get() == tid,
                _ => false,
            }
        };
        if same {
            trace::trace!("Activate: idempotent svc={} same tid={tid}", st.svc_id);
            return Ok(());
        }
        trace::trace!(
            "Activate: svc={} re-activate on different thread/tid; deactivate first",
            st.svc_id
        );
        deactivate(svc, st);
    }
    let tm = ptim.ok()?.clone();
    trace::trace!("Activate: svc={} tid={tid}", st.svc_id);
    // T2.7：`Activate` 时加载配置（`%APPDATA%\PengPaiWubi\config.ini` / `PP_CONFIG_PATH`）；
    // 失败保留默认配置，不阻塞激活。
    let load = st.config.borrow_mut().load(Instant::now());
    trace::trace!(
        "Activate: config load result={} svc={}",
        load.label(),
        st.svc_id
    );
    apply_config_to_engine(st);
    log_config_applied(st, "Activate");

    let source: ITfSource = match tm.cast() {
        Ok(s) => s,
        Err(e) => {
            trace::trace!("Activate: QI ITfSource failed {e:?}");
            return Err(e);
        }
    };
    let tsink: ITfThreadMgrEventSink =
        ComObjectInterface::<ITfThreadMgrEventSink>::as_interface_ref(svc).to_owned();
    let tsink_unk: IUnknown = tsink.cast()?;
    let thread_cookie = match unsafe { source.AdviseSink(&ITfThreadMgrEventSink::IID, &tsink_unk) }
    {
        Ok(c) => c,
        Err(e) => {
            trace::trace!("Activate: AdviseSink(thread) failed {e:?}");
            return Err(e);
        }
    };
    trace::trace!("Activate: thread sink advised cookie={thread_cookie}");

    let km: ITfKeystrokeMgr = match tm.cast() {
        Ok(k) => k,
        Err(e) => {
            trace::trace!("Activate: QI ITfKeystrokeMgr failed {e:?}; rollback thread sink");
            let _ = unsafe { source.UnadviseSink(thread_cookie) };
            return Err(e);
        }
    };
    let ksink: ITfKeyEventSink =
        ComObjectInterface::<ITfKeyEventSink>::as_interface_ref(svc).to_owned();
    let key_ok = match unsafe { km.AdviseKeyEventSink(tid, &ksink, true) } {
        Ok(()) => {
            trace::trace!("Activate: key sink advised");
            true
        }
        Err(e) => {
            // 非致命：key sink 挂接失败时仍保留激活状态（T0.6 进程内直调 OnKeyDown 的通道依赖此行为；
            // 真实宿主中 TSF 自己发起 Activate 时该调用正常成功）。缺少 key sink 时仅收不到按键。
            trace::trace!("Activate: AdviseKeyEventSink failed {e:?} (continue without key sink)");
            false
        }
    };

    let defaults = Modes::from_config(&st.config.borrow().config().input);
    let (comps, modes) = bind_compartments(svc, &tm, tid, defaults);
    let attr_atom = match crate::display_attr::register_atom() {
        Ok(atom) => atom,
        Err(e) => {
            trace::trace!("Activate: display attr register_atom failed {e:?} (attr disabled)");
            0
        }
    };

    st.tid.set(tid);
    st.thread_mgr.replace(Some(tm));
    st.thread_advice.replace(Some((source, thread_cookie)));
    st.keystroke_mgr.replace(Some(km));
    st.key_sink_advised.set(key_ok);
    st.edit_events.set(0);
    *st.compartments.borrow_mut() = comps;
    st.modes.set(modes);
    st.tracker.set(KeyTracker::default());
    st.pending_tap_up.set(None);
    st.attr_atom.set(attr_atom);
    st.invalidate_input_scope();
    st.reset_input();
    st.ui_disabled.set(false);
    st.last_ctx.borrow_mut().take();
    st.active.set(true);
    // T2.7：语言栏项（失败非致命）+ 状态条（按配置显隐；默认隐藏）。
    crate::langbar::create_langbar(st);
    crate::status_bar::refresh_statusbar(st);
    trace::trace!(
        "Activate: done svc={} tid={tid} key_sink={} comps={} modes {}",
        st.svc_id,
        u8::from(key_ok),
        u8::from(st.compartments.borrow().is_some()),
        modes.label()
    );
    trace::trace!(
        "Activate: display attr svc={} atom=0x{attr_atom:08x}",
        st.svc_id
    );
    Ok(())
}

/// 解绑焦点上下文上的编辑 sink 并清空焦点引用（幂等）。
fn unbind_edit_sink(st: &State) {
    let advice = st.edit_advice.borrow_mut().take();
    if let Some((src, cookie)) = advice {
        let _ = unsafe { src.UnadviseSink(cookie) };
        trace::trace!("edit sink unadvised");
    }
    st.focus_ctx.borrow_mut().take();
    st.focus_dm.borrow_mut().take();
    st.last_ctx.borrow_mut().take();
    st.invalidate_input_scope();
    st.invalidate_edit_context();
}

/// 把当前配置应用到引擎（`Engine::set_config`；模式位仍以 compartment 为准）。
fn apply_config_to_engine(st: &State) {
    let cfg = st.config.borrow().config().clone();
    let custom = cfg.dict.custom.clone();
    let mut engine = st.engine.borrow_mut();
    // 先按最新 dict.custom 重载自定义 .ppwb 词库，再 set_config（会 bump revision 丢弃预测缓存）。
    engine.user_mut().set_custom_dicts(&custom);
    engine.set_config(cfg);
}

/// 记录当前生效配置摘要（不含路径等环境信息）。
fn log_config_applied(st: &State, tag: &str) {
    let cfg = st.config.borrow().config().clone();
    trace::trace!(
        "config applied tag={tag} svc={} statusbar_show={} x={:?} y={:?} mixed={} mixed_full={} mixed_initial={}",
        st.svc_id,
        u8::from(cfg.statusbar.show),
        cfg.statusbar.x,
        cfg.statusbar.y,
        u8::from(cfg.input.mixed_pinyin),
        u8::from(cfg.input.mixed_pinyin_full),
        u8::from(cfg.input.mixed_pinyin_initial),
    );
}

/// 配置加载/重载后的统一刷新：引擎配置、候选窗主题、状态条（显隐/主题/坐标）、语言栏。
fn reload_apply_config(st: &State, tag: &str) {
    apply_config_to_engine(st);
    crate::candidate::apply_theme_from_config(st);
    crate::candidate::reposition_after_config(st);
    crate::status_bar::refresh_statusbar(st);
    crate::langbar::update_langbar(st);
    log_config_applied(st, tag);
}

/// 按键/焦点切换时按 2 秒节流检查配置文件变化；重载成功才刷新引擎/UI。
/// 配置里 `input.traditional` 发生变化（设置页勾选/取消）时同步当前模式并写回 compartment；
/// 仅当该配置值真的变化才采纳，避免外部热切换后的运行态被无关配置重载覆盖。
fn sync_traditional_from_config(st: &State, enabled: bool) {
    let mut m = st.modes.get();
    if m.traditional == enabled {
        return;
    }
    m.traditional = enabled;
    st.modes.set(m);
    if let Some(comps) = st.compartments.borrow().as_ref() {
        comps.write_modes(st.tid.get(), &m);
    }
    crate::status_bar::refresh_statusbar(st);
    crate::langbar::update_langbar(st);
    trace::trace!(
        "config traditional sync svc={} traditional={} modes {}",
        st.svc_id,
        u8::from(enabled),
        m.label()
    );
}

fn reload_config_if_due(st: &State) {
    let old_trad = st.config.borrow().config().input.traditional;
    let outcome = st.config.borrow_mut().reload_if_due(Instant::now());
    if outcome == ReloadOutcome::Reloaded {
        let new_trad = st.config.borrow().config().input.traditional;
        if new_trad != old_trad {
            sync_traditional_from_config(st, new_trad);
        }
        reload_apply_config(st, "reload");
    }
}

/// 语言栏/状态条按钮触发的模式切换：与键盘/鼠标共用 `calc_event`（更新模式并写回
/// compartment）+ `dispatch_edit`（组合提交/候选窗刷新）路径。
pub(crate) fn toggle_input_mode(st: &Rc<State>, event: InputEvent, tag: &str) -> bool {
    if !st.active.get() {
        return false;
    }
    let comp_active = st.has_composition();
    let calc = st.calc_event(&event, comp_active, now_secs());
    let eaten = match crate::candidate::current_context(st) {
        Some(ctx) => {
            let sink: ITfCompositionSink = crate::candidate::UiCompositionSink::new().into();
            dispatch_edit(st, &ctx, calc, sink, tag)
        }
        None => {
            // 无焦点上下文（例如点击语言栏时宿主焦点短暂丢失）：模式已更新并写回 compartment，
            // 无法上屏的提交文本丢弃并清输入，避免残留。
            if calc.op.is_some() {
                st.reset_input();
            }
            calc.eaten
        }
    };
    trace::trace!("{tag} svc={} eaten={}", st.svc_id, u8::from(eaten));
    eaten
}

/// `OnSetFocus` 非空：取顶层上下文，挂 `ITfTextEditSink`（同一上下文重复通知幂等跳过）。
fn bind_focus(svc: &TextService_Impl, st: &Rc<State>, dm: &ITfDocumentMgr) {
    reload_config_if_due(st);
    // 语言栏项首次 AddItem 可能因 profile 尚未激活失败：获焦时静默重试一次。
    crate::langbar::create_langbar(st);
    let ctx = match unsafe { dm.GetTop() } {
        Ok(c) => c,
        Err(e) => {
            trace::trace!("OnSetFocus: dm.GetTop failed {e:?}");
            unbind_edit_sink(st);
            return;
        }
    };
    {
        let cur = st.focus_ctx.borrow();
        let advice = st.edit_advice.borrow();
        if let Some(cur_ctx) = cur.as_ref() {
            if cur_ctx.as_raw() == ctx.as_raw() && advice.is_some() {
                trace::trace!("OnSetFocus: same context (unchanged)");
                return;
            }
        }
    }
    // M-01：顶层上下文切换（含 OnPushContext/OnPopContext 重绑）前，先在旧 focus_ctx 上
    // 同步提交当前组合；若旧上下文已不可提交（异步/只读/拒绝同步），安全取消并清旧输入，
    // 避免旧组合残留或把旧编码带入新上下文。
    if st.has_composition() {
        let settled = try_commit_composition(svc, st, "bind_focus switch");
        if !settled {
            trace::trace!(
                "bind_focus switch: old composition settle failed svc={}; reset old input",
                st.svc_id
            );
            st.reset_for_focus_loss(now_secs());
        }
    }
    unbind_edit_sink(st);
    *st.focus_dm.borrow_mut() = Some(dm.clone());
    *st.focus_ctx.borrow_mut() = Some(ctx.clone());
    st.invalidate_input_scope();

    let source: ITfSource = match ctx.cast() {
        Ok(s) => s,
        Err(e) => {
            trace::trace!("OnSetFocus: ctx QI ITfSource failed {e:?}");
            return;
        }
    };
    let sink: ITfTextEditSink =
        ComObjectInterface::<ITfTextEditSink>::as_interface_ref(svc).to_owned();
    let sink_unk: IUnknown = match sink.cast() {
        Ok(u) => u,
        Err(e) => {
            trace::trace!("OnSetFocus: edit sink cast failed {e:?}");
            return;
        }
    };
    match unsafe { source.AdviseSink(&ITfTextEditSink::IID, &sink_unk) } {
        Ok(cookie) => {
            *st.edit_advice.borrow_mut() = Some((source, cookie));
            trace::trace!("OnSetFocus: edit sink advised cookie={cookie}");
        }
        Err(e) => {
            trace::trace!("OnSetFocus: AdviseSink(edit) failed {e:?}");
        }
    }
    // 获得文档焦点时把本实例当前模式写回线程 compartment：宿主（如 Chromium/WebView2）
    // 在焦点建立前可能把 OPENCLOSE/CONVERSION 重置为 0；TSF 约定以 TIP 写回为准。
    let modes = st.modes.get();
    {
        let comps = st.compartments.borrow();
        if let Some(comps) = comps.as_ref() {
            comps.write_modes(st.tid.get(), &modes);
            trace::trace!("OnSetFocus: modes reasserted {}", modes.label());
        }
    }
}

/// 上下文栈变化（`OnPushContext`/`OnPopContext`）后按最新顶层上下文重绑编辑 sink。
fn rebind_focus(svc: &TextService_Impl, st: &Rc<State>) {
    let dm = st.focus_dm.borrow().clone();
    if let Some(dm) = dm {
        bind_focus(svc, st, &dm);
    }
}

fn deactivate(svc: &TextService_Impl, st: &Rc<State>) {
    if !st.active.replace(false) {
        trace::trace!(
            "Deactivate: already inactive svc={} (idempotent)",
            st.svc_id
        );
        return;
    }
    let tid = st.tid.get();
    trace::trace!("Deactivate: begin svc={} tid={tid}", st.svc_id);
    st.invalidate_edit_context();
    // 0) 仍在组合态：先尝试同步提交首选（不丢字）
    if st.has_composition() {
        try_commit_composition(svc, st, "Deactivate");
    }
    // 0b) T2.10：用户词库收尾（等在飞落盘线程结束 + 同步 flush，幂等）
    st.shutdown_user("Deactivate");
    // 1) 焦点编辑 sink
    unbind_edit_sink(st);
    // 1b) 语言栏项（需在线程管理器释放前 RemoveItem）
    crate::langbar::remove_langbar(st);
    // 2) 模式 compartment sink（先取出再解绑，避免持有 RefCell 借用跨 COM 调用）
    let comps = st.compartments.borrow_mut().take();
    if let Some(mut comps) = comps {
        comps.unadvise();
    }
    // 3) key sink（仅当激活时成功挂上才解绑）
    let key_advised = st.key_sink_advised.replace(false);
    let km = st.keystroke_mgr.borrow_mut().take();
    if let (true, Some(km)) = (key_advised, km) {
        let _ = unsafe { km.UnadviseKeyEventSink(tid) };
    }
    // 4) 线程管理器 sink
    let advice = st.thread_advice.borrow_mut().take();
    if let Some((src, cookie)) = advice {
        let _ = unsafe { src.UnadviseSink(cookie) };
    }
    st.thread_mgr.borrow_mut().take();
    st.edit_events.set(0);
    st.modes.set(Modes::default());
    st.tracker.set(KeyTracker::default());
    st.pending_tap_up.set(None);
    st.attr_atom.set(0);
    st.invalidate_input_scope();
    st.reset_input();
    crate::candidate::drop_ui(st);
    crate::status_bar::drop_status_ui(st);
    crate::phrase_panel::close(st, "deactivate");
    st.last_ctx.borrow_mut().take();
    trace::trace!("Deactivate: done svc={}", st.svc_id);
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32) -> Result<()> {
        ffi_catch_com!(activate(self, &self.0, ptim, tid))
    }

    fn Deactivate(&self) -> Result<()> {
        ffi_catch_com!({
            deactivate(self, &self.0);
            Ok(())
        })
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32, dwflags: u32) -> Result<()> {
        ffi_catch_com!({
            trace::trace!("ActivateEx flags=0x{dwflags:x}");
            activate(self, &self.0, ptim, tid)
        })
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        ffi_catch_com!({
            let ptr = pdim.as_ref().map_or(std::ptr::null_mut(), |d| d.as_raw());
            trace::trace!("OnInitDocumentMgr dm={ptr:p}");
            Ok(())
        })
    }

    fn OnUninitDocumentMgr(&self, pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        ffi_catch_com!({
            let st = &self.0;
            let ptr = pdim.as_ref().map_or(std::ptr::null_mut(), |d| d.as_raw());
            let is_focus = match (pdim.as_ref(), st.focus_dm.borrow().as_ref()) {
                (Some(dm), Some(cur)) => dm.as_raw() == cur.as_raw(),
                _ => false,
            };
            trace::trace!("OnUninitDocumentMgr dm={ptr:p} focus={is_focus}");
            if is_focus {
                if st.has_composition() {
                    try_commit_composition(self, st, "OnUninitDocumentMgr");
                }
                unbind_edit_sink(st);
                st.reset_for_focus_loss(now_secs());
            }
            Ok(())
        })
    }

    fn OnSetFocus(
        &self,
        pdimfocus: Ref<'_, ITfDocumentMgr>,
        pdimprevfocus: Ref<'_, ITfDocumentMgr>,
    ) -> Result<()> {
        ffi_catch_com!({
            let st = &self.0;
            let prev_ptr = pdimprevfocus
                .as_ref()
                .map_or(std::ptr::null_mut(), |d| d.as_raw());
            match pdimfocus.as_ref() {
                Some(dm) => {
                    let ptr = dm.as_raw();
                    trace::trace!("OnSetFocus dm={ptr:p} prev={prev_ptr:p}");
                    let switching = match st.focus_dm.borrow().as_ref() {
                        Some(cur) => cur.as_raw() != dm.as_raw(),
                        None => false,
                    };
                    if switching && st.has_composition() {
                        try_commit_composition(self, st, "OnSetFocus switch");
                    }
                    bind_focus(self, st, dm);
                }
                None => {
                    trace::trace!("OnSetFocus null (focus lost) prev={prev_ptr:p}");
                    if st.has_composition() {
                        try_commit_composition(self, st, "OnSetFocus null");
                    }
                    unbind_edit_sink(st);
                    st.reset_for_focus_loss(now_secs());
                }
            }
            Ok(())
        })
    }

    fn OnPushContext(&self, pic: Ref<'_, ITfContext>) -> Result<()> {
        ffi_catch_com!({
            let ptr = pic.as_ref().map_or(std::ptr::null_mut(), |c| c.as_raw());
            trace::trace!("OnPushContext ctx={ptr:p}");
            rebind_focus(self, &self.0);
            Ok(())
        })
    }

    fn OnPopContext(&self, pic: Ref<'_, ITfContext>) -> Result<()> {
        ffi_catch_com!({
            let ptr = pic.as_ref().map_or(std::ptr::null_mut(), |c| c.as_raw());
            trace::trace!("OnPopContext ctx={ptr:p}");
            rebind_focus(self, &self.0);
            Ok(())
        })
    }
}

impl ITfTextEditSink_Impl for TextService_Impl {
    /// 只做状态修正，不写宿主文档：组合对象已不存在（宿主终止/外部删除）但引擎缓冲仍有残留 → 丢弃。
    fn OnEndEdit(
        &self,
        pic: Ref<'_, ITfContext>,
        ecreadonly: u32,
        _peditrecord: Ref<'_, ITfEditRecord>,
    ) -> Result<()> {
        ffi_catch_com!({
            let st = &self.0;
            // 同一上下文内选区可能移入/移出密码输入范围；仅失效该上下文的探测缓存，
            // 不把其它上下文的确认结果一起清掉（避免 deny_sync 宿主切上下文首键被 fail-closed）。
            if let Some(ctx) = pic.as_ref() {
                st.invalidate_input_scope_ctx(ctx.as_raw() as usize);
            } else {
                st.invalidate_input_scope();
            }
            let events = st.edit_events.get().saturating_add(1);
            st.edit_events.set(events);
            let has_comp = st.has_composition();
            let buf_len = st.engine.borrow().state().buffer.len();
            if !has_comp && buf_len > 0 {
                st.reset_input();
                trace::trace!("OnEndEdit: composition gone, stale buffer cleared");
            }
            trace::trace!(
                "OnEndEdit svc={} ec={ecreadonly} comp={has_comp} buf={buf_len} events={events}",
                st.svc_id
            );
            Ok(())
        })
    }
}

impl ITfCompartmentEventSink_Impl for TextService_Impl {
    fn OnChange(&self, rguid: *const GUID) -> Result<()> {
        ffi_catch_com!({
            if rguid.is_null() {
                return Ok(());
            }
            let g = unsafe { *rguid };
            match CompartmentKind::from_guid(&g) {
                Some(kind) => {
                    let sink: ITfCompositionSink =
                        ComObjectInterface::<ITfCompositionSink>::as_interface_ref(self).to_owned();
                    self.0.apply_compartment_change(kind, sink);
                }
                None => trace::trace!("compartment change unknown guid ignored"),
            }
            Ok(())
        })
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        ffi_catch_com!({
            trace::trace!(
                "key sink OnSetFocus svc={} fg={}",
                self.0.svc_id,
                fforeground.as_bool()
            );
            if !fforeground.as_bool() {
                // 失焦时清修饰键跟踪，避免 Alt/Ctrl 等状态卡到下次获得焦点。
                self.0.tracker.set(KeyTracker::default());
                self.0.pending_tap_up.set(None);
            }
            Ok(())
        })
    }

    fn OnTestKeyDown(
        &self,
        pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        ffi_catch_com!({
            let st = &self.0;
            if st.active.get() {
                reload_config_if_due(st);
            }
            if let Some(ctx) = pic.as_ref() {
                if st.active.get() {
                    *st.last_ctx.borrow_mut() = Some(ctx.clone());
                }
            }
            let vk_code = wparam.0 as u32;
            let blocked = st.active.get()
                && pic
                    .as_ref()
                    .and_then(|ctx| st.block_reason(ctx))
                    .map(|reason| {
                        trace::trace!("OnTestKeyDown blocked svc={} reason={reason}", st.svc_id);
                        st.tracker.set(KeyTracker::default());
                        st.pending_tap_up.set(None);
                        true
                    })
                    .unwrap_or(false);
            let eaten = if blocked {
                false
            } else {
                st.test_key_down(vk_code, lparam.0, now_secs())
            };
            if trace::is_enabled() {
                trace::trace!(
                    "OnTestKeyDown svc={} vk=0x{vk_code:02x} eaten={}",
                    st.svc_id,
                    u8::from(eaten)
                );
            }
            Ok(eaten.into())
        })
    }

    fn OnTestKeyUp(
        &self,
        pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        ffi_catch_com!({
            let st = &self.0;
            let vk_code = wparam.0 as u32;
            let blocked = st.active.get()
                && pic
                    .as_ref()
                    .map(|ctx| st.block_reason(ctx).is_some())
                    .unwrap_or(false);
            let eaten = if blocked {
                st.tracker.set(KeyTracker::default());
                st.pending_tap_up.set(None);
                false
            } else {
                st.test_key_up(vk_code, lparam.0, now_secs())
            };
            if trace::is_enabled() {
                trace::trace!(
                    "OnTestKeyUp svc={} vk=0x{vk_code:02x} eaten={}",
                    st.svc_id,
                    u8::from(eaten)
                );
            }
            Ok(eaten.into())
        })
    }

    fn OnKeyDown(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        ffi_catch_com!({
            let st = &self.0;
            if let Some(ctx) = pic.as_ref() {
                if st.active.get() {
                    *st.last_ctx.borrow_mut() = Some(ctx.clone());
                }
            }
            let vk_code = wparam.0 as u32;
            let ctx_opt = pic.as_ref();
            // 先判定阻止原因（只读/禁用/密码范围/未知 fail-closed），再决定 trace 是否允许含缓冲内容。
            let blocked_reason = if st.active.get() {
                ctx_opt.and_then(|ctx| st.block_reason(ctx))
            } else {
                None
            };
            // trace 必含 `OnKeyDown svc=<id>` 与 `active=<0|1>`（check_t22 等独立校验依赖该格式）。
            // 密码范围/未知范围/失活时不输出 buf/commit 内容；普通上下文保持原有诊断字段。
            if trace::is_enabled() {
                if !st.active.get() || blocked_reason.is_some() || ctx_opt.is_none() {
                    trace::trace!(
                        "OnKeyDown svc={} vk=0x{vk_code:02x} active={} blocked={}",
                        st.svc_id,
                        u8::from(st.active.get()),
                        u8::from(blocked_reason.is_some())
                    );
                } else {
                    let (buf, modes) = {
                        let e = st.engine.borrow();
                        (e.state().buffer.clone(), st.modes.get())
                    };
                    trace::trace!(
                        "OnKeyDown svc={} vk=0x{vk_code:02x} buf={:?} active={} modes {}",
                        st.svc_id,
                        buf,
                        u8::from(st.active.get()),
                        modes.label()
                    );
                }
            }
            if !st.active.get() {
                return Ok(false.into());
            }
            reload_config_if_due(st);
            let Some(ctx) = ctx_opt else {
                return Ok(false.into());
            };
            let sink: ITfCompositionSink =
                ComObjectInterface::<ITfCompositionSink>::as_interface_ref(self).to_owned();
            if let Some(reason) = blocked_reason {
                let eaten = handle_blocked(st, ctx, reason, sink);
                return Ok(eaten.into());
            }
            let eaten = handle_key_down(st, ctx, vk_code, lparam.0, sink, now_secs());
            Ok(eaten.into())
        })
    }

    fn OnKeyUp(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        ffi_catch_com!({
            let st = &self.0;
            if !st.active.get() {
                return Ok(false.into());
            }
            let Some(ctx) = pic.as_ref() else {
                return Ok(false.into());
            };
            let vk_code = wparam.0 as u32;
            if st.block_reason(ctx).is_some() {
                st.pending_tap_up.set(None);
                return Ok(false.into());
            }
            let sink: ITfCompositionSink =
                ComObjectInterface::<ITfCompositionSink>::as_interface_ref(self).to_owned();
            let eaten = handle_key_up(st, ctx, vk_code, lparam.0, sink, now_secs());
            Ok(eaten.into())
        })
    }

    fn OnPreservedKey(&self, _pic: Ref<'_, ITfContext>, _rguid: *const GUID) -> Result<BOOL> {
        ffi_catch_com!({ Ok(false.into()) })
    }
}

impl ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(
        &self,
        ecwrite: u32,
        pcomposition: Ref<'_, ITfComposition>,
    ) -> Result<()> {
        ffi_catch_com!({
            let st = &self.0;
            let text = st.focus_commit_text();
            let mut wrote = false;
            let mut cleared_attr = false;
            if let Some(comp) = pcomposition.as_ref() {
                unsafe {
                    if let Ok(range) = comp.GetRange() {
                        if let Ok(ctx) = range.GetContext() {
                            if let Some(text) = text.as_deref() {
                                if range.SetText(ecwrite, 0, &crate::edit::utf16(text)).is_ok() {
                                    wrote = true;
                                }
                            }
                            crate::edit::clear_display_attrs(st, ecwrite, &ctx, &range);
                            cleared_attr = true;
                        }
                    }
                }
            }
            trace::trace!(
                "OnCompositionTerminated svc={} commit={:?} wrote={} attr_cleared={}",
                st.svc_id,
                text,
                u8::from(wrote),
                u8::from(cleared_attr)
            );
            // 宿主已终止组合（TSF 先于焦点切换回调）：用 ecWrite 把组合串写回首选/原文并清显示属性，
            // 复位自动造词串/修饰键跟踪；不调用 EndComposition（TSF 负责终止）。
            st.reset_for_focus_loss(now_secs());
            Ok(())
        })
    }
}

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        ffi_catch_com!({ Ok(crate::display_attr::new_enum()) })
    }

    fn GetDisplayAttributeInfo(&self, guid: *const GUID) -> Result<ITfDisplayAttributeInfo> {
        ffi_catch_com!({ crate::display_attr::get_info(guid) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pp_core::vk;
    use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC};

    const NOW: u64 = 1_800_000_000;
    const VK_LCTRL: u32 = 0xA2;
    const VK_RCTRL: u32 = 0xA3;
    const VK_LSHIFT: u32 = 0xA0;
    const VK_RSHIFT: u32 = 0xA1;
    const VK_LMENU: u32 = 0xA4;
    const VK_LWIN: u32 = 0x5B;

    fn scan_of(vk_code: u32) -> u8 {
        (unsafe { MapVirtualKeyW(vk_code, MAPVK_VK_TO_VSC) } & 0xff) as u8
    }

    fn lparam_down(vk_code: u32, repeat: bool) -> isize {
        let base = 1usize | ((scan_of(vk_code) as usize) << 16);
        (if repeat { base | (1 << 30) } else { base }) as isize
    }

    fn lparam_up(vk_code: u32) -> isize {
        (0xC000_0001usize | ((scan_of(vk_code) as usize) << 16)) as isize
    }

    fn letter_vk(c: char) -> u32 {
        vk::KEY_A + (c.to_ascii_lowercase() as u32 - 'a' as u32)
    }

    fn digit_vk(d: char) -> u32 {
        vk::DIGIT0 + (d as u32 - '0' as u32)
    }

    /// 无 COM 的引擎接线模拟器：每个 down/up 先 `test_*` 再 `calc_*`，断言两者 eaten 一致，
    /// 并把 `EditOp` 应用到「组合是否打开 / 已提交文本」以便表驱动断言。
    struct Sim {
        st: State,
        comp: bool,
        text: String,
        commits: Vec<String>,
        mismatches: Vec<String>,
    }

    impl Sim {
        fn new() -> Self {
            let st = State::new(1);
            st.active.set(true);
            Self {
                st,
                comp: false,
                text: String::new(),
                commits: Vec::new(),
                mismatches: Vec::new(),
            }
        }

        fn apply_op(&mut self, op: &Option<EditOp>) {
            match op {
                None => {}
                Some(EditOp::Start { .. }) => self.comp = true,
                Some(EditOp::Update(_)) => {}
                Some(EditOp::Commit { text, then, .. }) => {
                    self.commits.push(text.clone());
                    self.text.push_str(text);
                    self.comp = then.is_some();
                }
                Some(EditOp::Insert { text, .. }) => {
                    self.commits.push(text.clone());
                    self.text.push_str(text);
                }
                Some(EditOp::Cancel) => self.comp = false,
            }
        }

        fn down(&mut self, vk_code: u32, repeat: bool) -> bool {
            let lp = lparam_down(vk_code, repeat);
            let predicted = self.st.test_key_down(vk_code, lp, NOW);
            let calc = self.st.calc_key_down(vk_code, lp, self.comp, NOW);
            if predicted != calc.eaten {
                self.mismatches.push(format!(
                    "down vk=0x{vk_code:02x} test={predicted} exec={}",
                    calc.eaten
                ));
            }
            self.apply_op(&calc.op);
            predicted
        }

        fn up(&mut self, vk_code: u32) -> bool {
            let lp = lparam_up(vk_code);
            let predicted = self.st.test_key_up(vk_code, lp, NOW);
            let calc = self.st.calc_key_up(vk_code, lp, self.comp, NOW);
            if predicted != calc.eaten {
                self.mismatches.push(format!(
                    "up vk=0x{vk_code:02x} test={predicted} exec={}",
                    calc.eaten
                ));
            }
            self.apply_op(&calc.op);
            predicted
        }

        fn press(&mut self, vk_code: u32) -> bool {
            let eaten = self.down(vk_code, false);
            self.up(vk_code);
            eaten
        }

        fn ch(&mut self, c: char) -> bool {
            let v = letter_vk(c);
            self.press(v)
        }

        fn seq(&mut self, s: &str) -> Vec<bool> {
            s.chars()
                .map(|c| match c {
                    'a'..='z' => self.ch(c),
                    '0'..='9' => {
                        let v = digit_vk(c);
                        self.press(v)
                    }
                    ' ' => {
                        let v = vk::SPACE;
                        self.press(v)
                    }
                    _ => panic!("unsupported sim key {c:?}"),
                })
                .collect()
        }

        fn modes(&self) -> Modes {
            self.st.modes.get()
        }
    }

    /// 表驱动一行：新 Sim 执行闭包，断言无 Test/Exec 不一致，返回是否所有断言通过（失败直接 panic）。
    macro_rules! case {
        ($count:ident, $name:expr, |$sim:ident| $body:block) => {{
            #[allow(unused_mut)]
            let mut $sim = Sim::new();
            $body
            assert!(
                $sim.mismatches.is_empty(),
                "{} 判定不一致: {:?}",
                $name,
                $sim.mismatches
            );
            $count += 1;
        }};
    }

    #[test]
    fn ctrl_shift_s_statusbar_hotkey_consistent() {
        let mut sim = Sim::new();
        // Ctrl 按下 + Shift 按下（修饰键本身不消费）。
        assert!(!sim.down(VK_LCTRL, false));
        assert!(!sim.down(VK_LSHIFT, false));
        // S 按下：Test/Exec 都消费，calc 标记 toggle_statusbar（不产生编辑操作）。
        let s_vk = 'S' as u32;
        let lp = lparam_down(s_vk, false);
        let predicted = sim.st.test_key_down(s_vk, lp, NOW);
        let calc = sim.st.calc_key_down(s_vk, lp, false, NOW);
        assert!(predicted);
        assert!(calc.eaten && calc.toggle_statusbar && calc.op.is_none());
        // 长按重复：只吞不切（toggle_statusbar=false），Test 与 Exec 一致。
        let lp_rep = lparam_down(s_vk, true);
        let calc_rep = sim.st.calc_key_down(s_vk, lp_rep, false, NOW);
        assert!(calc_rep.eaten && !calc_rep.toggle_statusbar);
        assert!(sim.st.test_key_down(s_vk, lp_rep, NOW));
        // 抬起 S/Shift/Ctrl：期间按过其它键，不产生修饰键单按切换。
        assert!(!sim.up(s_vk));
        assert!(!sim.up(VK_LSHIFT));
        assert!(!sim.up(VK_LCTRL));
        assert!(sim.modes().chinese, "快捷键不改中/英态");
        assert!(sim.mismatches.is_empty(), "{:?}", sim.mismatches);
        // 仅 Ctrl+S（无 Shift）不是状态栏快捷键。
        assert!(!sim.down(VK_LCTRL, false));
        let c = sim.st.calc_key_down(s_vk, lp, false, NOW);
        assert!(!c.toggle_statusbar);
        sim.up(s_vk);
        sim.up(VK_LCTRL);
    }

    #[test]
    fn derive_op_matrix() {
        use pp_core::{Commit, Composition, EngineOutput};
        let out = |commit: Option<&str>, comp: Option<&str>| {
            let mut o = EngineOutput::default();
            if let Some(c) = commit {
                o.commit = Some(Commit::new(c, "raw"));
            }
            if let Some(c) = comp {
                o.composition = Some(Composition::new(c));
            }
            o
        };
        // 无组合 + 提交 → Insert
        assert_eq!(
            derive_op(&out(Some("，"), None), false),
            Some(EditOp::Insert {
                text: "，".into(),
                caret_back: 0
            })
        );
        // 有组合 + 提交 → Commit
        assert_eq!(
            derive_op(&out(Some("你"), None), true),
            Some(EditOp::Commit {
                text: "你".into(),
                caret_back: 0,
                then: None
            })
        );
        // 无组合 + 组合串 → Start
        assert_eq!(
            derive_op(&out(None, Some("w")), false),
            Some(EditOp::Start { raw: "w".into() })
        );
        // 有组合 + 组合串 → Update
        assert_eq!(
            derive_op(&out(None, Some("wq")), true),
            Some(EditOp::Update("wq".into()))
        );
        // 有组合 + 都无 → Cancel；无组合 + 都无 → None
        assert_eq!(derive_op(&out(None, None), true), Some(EditOp::Cancel));
        assert_eq!(derive_op(&out(None, None), false), None);
        // 同时提交并开启新组合（fifth_commits_first）
        assert_eq!(
            derive_op(&out(Some("你"), Some("a")), true),
            Some(EditOp::Commit {
                text: "你".into(),
                caret_back: 0,
                then: Some("a".into())
            })
        );
    }

    #[test]
    fn key_pipeline_table_test_and_exec_agree() {
        let mut rows = 0usize;

        // ---- 1) 空闲中文态 26 个字母：全部消费、进入组合缓冲（表驱动 26 行） ----
        for c in 'a'..='z' {
            case!(rows, format!("letter_idle_{c}"), |sim| {
                assert!(sim.ch(c), "字母 {c} 应被消费");
                assert_eq!(sim.st.engine.borrow().state().buffer, c.to_string());
                assert!(sim.comp && sim.text.is_empty());
                assert!(sim.modes().chinese);
            });
        }

        // ---- 2) 空闲中文态 10 个数字：直通（不消费）但引擎记 last_digit；随后 `.` 上屏 "."（10 行） ----
        for d in '0'..='9' {
            case!(rows, format!("digit_idle_dot_{d}"), |sim| {
                let v = digit_vk(d);
                assert!(!sim.press(v), "空闲数字 {d} 不应被消费");
                assert!(sim.text.is_empty() && !sim.comp);
                assert!(sim.st.engine.borrow().state().last_digit);
                assert!(sim.press(vk::OEM_PERIOD), "数字后 . 应消费");
                assert_eq!(sim.text, ".");
                assert!(!sim.st.engine.borrow().state().last_digit);
            });
        }

        // ---- 3) Ctrl+字母 26 组合：一律放行、不启动组合、不切中英（26 行） ----
        for c in 'a'..='z' {
            case!(rows, format!("ctrl_letter_{c}"), |sim| {
                assert!(!sim.down(VK_LCTRL, false));
                assert!(!sim.down(letter_vk(c), false), "Ctrl+{c} 不应消费");
                sim.up(letter_vk(c));
                assert!(!sim.up(VK_LCTRL), "Ctrl+{c} 后 Ctrl 抬起不是单按");
                assert!(sim.text.is_empty() && !sim.comp);
                assert_eq!(sim.st.engine.borrow().state().buffer, "");
                assert!(sim.modes().chinese);
            });
        }

        // ---- 4) Shift+字母 26 组合：按小写入缓冲、Shift 抬起不触发单按（26 行） ----
        for c in 'a'..='z' {
            case!(rows, format!("shift_letter_{c}"), |sim| {
                assert!(!sim.down(VK_LSHIFT, false));
                assert!(sim.down(letter_vk(c), false), "Shift+{c} 应启动组合");
                sim.up(letter_vk(c));
                assert!(!sim.up(VK_LSHIFT));
                assert_eq!(sim.st.engine.borrow().state().buffer, c.to_string());
                assert!(sim.modes().chinese);
            });
        }

        // ---- 5) 自动重复（lParam bit30）26 字母：重复与首次一致（缓冲追加）（26 行） ----
        for c in 'a'..='z' {
            case!(rows, format!("repeat_letter_{c}"), |sim| {
                assert!(sim.down(letter_vk(c), false));
                sim.up(letter_vk(c));
                assert!(sim.down(letter_vk(c), true), "重复 {c} 同首次");
                sim.up(letter_vk(c));
                let want: String = std::iter::repeat_n(c, 2).collect();
                assert_eq!(sim.st.engine.borrow().state().buffer, want);
            });
        }

        // ---- 6) 二级简码/全码提交：wq + 空格 → 你；wqiy + 空格 → 你；wqiy vbg + 空格 → 你好 ----
        case!(rows, "wq_space", |sim| {
            let e = sim.seq("wq ");
            assert_eq!(e, vec![true, true, true]);
            assert_eq!(sim.text, "你");
            assert_eq!(sim.commits, vec!["你".to_string()]);
            assert!(!sim.comp);
        });
        case!(rows, "wqiy_space", |sim| {
            sim.seq("wqiy ");
            assert_eq!(sim.text, "你");
        });
        case!(rows, "wqiy_vbg_space", |sim| {
            sim.seq("wqiy vbg ");
            assert_eq!(sim.text, "你好");
            assert_eq!(sim.commits.len(), 2);
        });

        // ---- 7) 数字选词（wq 页，每页 8 条）：1→你 2→您 5→爸 6→父；0/9 超出不消费（6 行） ----
        for (d, want) in [
            ('1', Some("你")),
            ('2', Some("您")),
            ('5', Some("爸")),
            ('6', Some("父")),
        ] {
            case!(rows, format!("wq_digit_{d}"), |sim| {
                sim.seq("wq");
                let v = digit_vk(d);
                assert!(sim.press(v), "wq + {d} 应消费");
                assert_eq!(sim.text, want.unwrap());
                assert!(!sim.comp);
            });
        }
        for d in ['0', '9'] {
            case!(rows, format!("wq_digit_pass_{d}"), |sim| {
                sim.seq("wq");
                let v = digit_vk(d);
                let buf_before = sim.st.engine.borrow().state().buffer.clone();
                assert!(!sim.press(v), "wq + {d} 超出当前页不应消费");
                assert_eq!(sim.st.engine.borrow().state().buffer, buf_before);
                assert!(sim.comp && sim.text.is_empty());
            });
        }

        // ---- 8) 组合中的控制键（7 行） ----
        case!(rows, "comp_enter_cancel", |sim| {
            sim.seq("wq");
            assert!(sim.press(vk::RETURN));
            assert!(sim.text.is_empty() && !sim.comp);
        });
        case!(rows, "comp_esc_cancel", |sim| {
            sim.seq("wq");
            assert!(sim.press(vk::ESCAPE));
            assert!(sim.text.is_empty() && !sim.comp);
        });
        case!(rows, "comp_tab_raw", |sim| {
            sim.seq("wq");
            assert!(sim.press(vk::TAB));
            assert_eq!(sim.text, "wq");
            assert!(!sim.comp);
        });
        case!(rows, "comp_backspace", |sim| {
            sim.seq("wq");
            assert!(sim.press(vk::BACK));
            assert_eq!(sim.st.engine.borrow().state().buffer, "w");
            assert!(sim.comp && sim.text.is_empty());
            // 删到空结束组合（Cancel）
            assert!(sim.press(vk::BACK));
            assert!(!sim.comp && sim.text.is_empty());
        });
        case!(rows, "comp_space_no_candidate_raw", |sim| {
            // niha 无候选 → 空格上屏原码
            sim.seq("niha");
            let e = sim.st.engine.borrow().state().buffer.clone();
            assert_eq!(e, "niha");
            assert!(sim.press(vk::SPACE));
            assert_eq!(sim.text, "niha");
        });
        case!(rows, "comp_pgdn_page", |sim| {
            sim.seq("wq");
            assert!(sim.press(vk::NEXT));
            assert_eq!(sim.st.engine.borrow().state().page, 1);
            assert!(sim.press(vk::PRIOR));
            assert_eq!(sim.st.engine.borrow().state().page, 0);
        });
        case!(rows, "comp_oem_page_keys", |sim| {
            // 默认 page_next '=' / page_prev '-'
            sim.seq("wq");
            assert!(sim.press(vk::OEM_PLUS));
            assert_eq!(sim.st.engine.borrow().state().page, 1);
            assert!(sim.press(vk::OEM_MINUS));
            assert_eq!(sim.st.engine.borrow().state().page, 0);
            // 翻页后空格 = 第 2 页首选（wq 第 2 页首 = 仰）
            assert!(sim.press(vk::OEM_PLUS));
            assert!(sim.press(vk::SPACE));
            assert_eq!(sim.text, "仰");
        });

        // ---- 9) 四码满后第 5 字母：消费 + 不追加（缓冲保持 4 码） ----
        case!(rows, "buffer_full_fifth_ignored", |sim| {
            sim.seq("wqiy");
            let eaten = sim.down(letter_vk('x'), false);
            sim.up(letter_vk('x'));
            assert!(eaten, "4 码满后的字母仍被消费（蜂鸣忽略）");
            assert_eq!(sim.st.engine.borrow().state().buffer, "wqiy");
            assert!(sim.press(vk::SPACE));
            assert_eq!(sim.text, "你");
        });

        // ---- 10) 中文标点（空闲态）：26 个可打印符号（US 布局 OEM/Shift 数字） ----
        // 用 ToUnicodeEx 由 vk+shift 合成字符；期望值来自 pp-core punct 表（sim-wubi 核对）。
        let idle_punct: &[(u32, bool, &str)] = &[
            (vk::OEM_COMMA, false, "，"),
            (vk::OEM_PERIOD, false, "。"),
            (vk::OEM_1, false, "；"),
            (vk::OEM_7, false, "‘’"),
            (vk::OEM_4, false, "【】"),
            (vk::OEM_6, false, "】"),
            (vk::OEM_2, false, "、"),
            (vk::OEM_MINUS, false, ""),
            (vk::OEM_PLUS, false, ""),
            (vk::OEM_5, false, "、"),
            (vk::OEM_3, false, "·"),
            (digit_vk('1'), true, "！"),
            (digit_vk('2'), true, ""),
            (digit_vk('3'), true, ""),
            (digit_vk('4'), true, "￥"),
            (digit_vk('5'), true, ""),
            (digit_vk('6'), true, "……"),
            (digit_vk('7'), true, ""),
            (digit_vk('8'), true, ""),
            (digit_vk('9'), true, "（）"),
            (digit_vk('0'), true, "）"),
            (vk::OEM_COMMA, true, "《》"),
            (vk::OEM_PERIOD, true, "》"),
            (vk::OEM_1, true, "："),
            (vk::OEM_7, true, "“”"),
            (vk::OEM_PLUS, true, ""),
            (vk::OEM_MINUS, true, "——"),
            (vk::OEM_2, true, "？"),
        ];
        for (i, (key, shift, want)) in idle_punct.iter().enumerate() {
            case!(rows, format!("idle_punct_{i}_{key:02x}"), |sim| {
                if *shift {
                    sim.down(VK_LSHIFT, false);
                }
                let eaten = sim.press(*key);
                if *shift {
                    assert!(!sim.up(VK_LSHIFT));
                }
                assert_eq!(sim.text, *want, "vk=0x{key:02x} shift={shift}");
                assert_eq!(eaten, !want.is_empty());
                assert!(sim.modes().chinese_punct, "标点键不应切换模式");
            });
        }

        // ---- 11) 组合中标点自动上屏（punct_auto_commit）：wq + ',' → 你， ----
        case!(rows, "comp_punct_auto_commit", |sim| {
            sim.seq("wq");
            assert!(sim.press(vk::OEM_COMMA));
            assert_eq!(sim.text, "你，");
            assert!(!sim.comp);
        });

        // ---- 12) 修饰键单按（CtrlLeft 切中/英；CtrlRight/Shift 不切） ----
        case!(rows, "tap_ctrl_left_toggles", |sim| {
            assert!(!sim.down(VK_LCTRL, false));
            assert!(sim.up(VK_LCTRL), "CtrlLeft 单按应被消费（切中英）");
            assert!(!sim.modes().chinese);
            // 英文态字母直通
            assert!(!sim.ch('w'));
            assert!(sim.text.is_empty());
            // 再单按切回中文
            assert!(!sim.down(VK_LCTRL, false));
            assert!(sim.up(VK_LCTRL));
            assert!(sim.modes().chinese);
            assert!(sim.ch('w'));
            assert_eq!(sim.st.engine.borrow().state().buffer, "w");
        });
        case!(rows, "tap_ctrl_right_no_toggle", |sim| {
            assert!(!sim.down(VK_RCTRL, false));
            assert!(!sim.up(VK_RCTRL));
            assert!(sim.modes().chinese);
        });
        case!(rows, "tap_shift_no_toggle_default", |sim| {
            assert!(!sim.down(VK_LSHIFT, false));
            assert!(!sim.up(VK_LSHIFT));
            assert!(!sim.down(VK_RSHIFT, false));
            assert!(!sim.up(VK_RSHIFT));
            assert!(sim.modes().chinese);
        });
        case!(rows, "tap_ctrl_left_commits_composing", |sim| {
            // 组合中单按 CtrlLeft：先提交当前首选（不丢字）再切英文
            sim.seq("wq");
            assert!(!sim.down(VK_LCTRL, false));
            assert!(sim.up(VK_LCTRL));
            assert_eq!(sim.text, "你");
            assert!(!sim.modes().chinese);
            assert!(!sim.comp);
        });
        case!(rows, "ctrl_shift_no_tap", |sim| {
            assert!(!sim.down(VK_LCTRL, false));
            assert!(!sim.down(VK_LSHIFT, false));
            assert!(!sim.down(letter_vk('a'), false));
            sim.up(letter_vk('a'));
            assert!(!sim.up(VK_LSHIFT));
            assert!(!sim.up(VK_LCTRL));
            assert!(sim.modes().chinese);
            assert!(sim.text.is_empty());
        });
        case!(rows, "alt_win_letters_pass", |sim| {
            assert!(!sim.down(VK_LMENU, false));
            assert!(!sim.down(letter_vk('a'), false));
            sim.up(letter_vk('a'));
            assert!(!sim.up(VK_LMENU));
            assert!(!sim.down(VK_LWIN, false));
            assert!(!sim.down(letter_vk('b'), false));
            sim.up(letter_vk('b'));
            assert!(!sim.up(VK_LWIN));
            assert!(sim.modes().chinese && sim.text.is_empty());
            assert_eq!(sim.st.engine.borrow().state().buffer, "");
        });

        // ---- 13) Ctrl+. 切标点（keys.toggle_punct；组合中不提交） ----
        case!(rows, "ctrl_dot_toggles_punct", |sim| {
            assert!(!sim.down(VK_LCTRL, false));
            assert!(sim.press(vk::OEM_PERIOD), "Ctrl+. 应消费");
            assert!(!sim.up(VK_LCTRL));
            assert!(!sim.modes().chinese_punct);
            assert!(sim.modes().chinese);
            // 再按切回
            assert!(!sim.down(VK_LCTRL, false));
            assert!(sim.press(vk::OEM_PERIOD));
            assert!(!sim.up(VK_LCTRL));
            assert!(sim.modes().chinese_punct);
        });
        case!(rows, "ctrl_dot_while_composing", |sim| {
            sim.seq("wq");
            assert!(!sim.down(VK_LCTRL, false));
            assert!(sim.press(vk::OEM_PERIOD));
            assert!(!sim.up(VK_LCTRL));
            assert!(!sim.modes().chinese_punct);
            assert!(sim.text.is_empty() && sim.comp, "Ctrl+. 不提交组合");
        });

        // ---- 14) Shift+Space 切全/半角（重复只吞不切；Shift 不是单按） ----
        case!(rows, "shift_space_toggles_fullwidth", |sim| {
            assert!(!sim.down(VK_LSHIFT, false));
            let eaten = sim.down(vk::SPACE, false);
            sim.up(vk::SPACE);
            assert!(eaten);
            assert!(sim.modes().full_width);
            // 重复 Shift+Space：消费但不切回
            sim.down(VK_LSHIFT, false);
            assert!(sim.down(vk::SPACE, true));
            sim.up(vk::SPACE);
            assert!(sim.modes().full_width);
            assert!(!sim.up(VK_LSHIFT));
            // 再来一次正常切回
            sim.down(VK_LSHIFT, false);
            assert!(sim.down(vk::SPACE, false));
            sim.up(vk::SPACE);
            sim.up(VK_LSHIFT);
            assert!(!sim.modes().full_width);
            assert!(sim.modes().chinese);
        });
        case!(rows, "fullwidth_idle_space_fullwidth_char", |sim| {
            // 全角态中文空闲空格 → U+3000
            sim.down(VK_LSHIFT, false);
            sim.down(vk::SPACE, false);
            sim.up(vk::SPACE);
            sim.up(VK_LSHIFT);
            assert!(sim.modes().full_width);
            assert!(sim.press(vk::SPACE));
            assert_eq!(sim.text, "\u{3000}");
        });

        // ---- 15) 英文态直通（含空格/回车/退格/标点） ----
        case!(rows, "english_state_passes_everything", |sim| {
            sim.down(VK_LCTRL, false);
            sim.up(VK_LCTRL);
            assert!(!sim.modes().chinese);
            for v in [
                letter_vk('a'),
                letter_vk('z'),
                digit_vk('1'),
                digit_vk('0'),
                vk::SPACE,
                vk::RETURN,
                vk::ESCAPE,
                vk::BACK,
                vk::TAB,
                vk::OEM_COMMA,
                vk::OEM_PERIOD,
                vk::PRIOR,
                vk::NEXT,
                vk::LEFT,
                vk::RIGHT,
            ] {
                assert!(!sim.press(v), "英文态 vk=0x{v:02x} 应放行");
            }
            assert!(sim.text.is_empty() && !sim.comp);
            // 回到中文
            sim.down(VK_LCTRL, false);
            sim.up(VK_LCTRL);
            assert!(sim.modes().chinese);
        });

        // ---- 16) 空闲/其它键直通 ----
        for v in [
            vk::SPACE,
            vk::RETURN,
            vk::ESCAPE,
            vk::BACK,
            vk::TAB,
            vk::PRIOR,
            vk::NEXT,
            vk::LEFT,
            vk::RIGHT,
            vk::UP,
            vk::DOWN,
            vk::HOME,
            vk::END,
        ] {
            case!(rows, format!("idle_pass_{v:02x}"), |sim| {
                assert!(!sim.press(v), "空闲 vk=0x{v:02x} 应放行");
                assert!(sim.text.is_empty() && !sim.comp);
            });
        }

        // ---- 17) 英文态后回中文的完整输入（单按切换 → 打码 → 上屏） ----
        case!(rows, "tap_toggle_roundtrip_typing", |sim| {
            // 中→英
            sim.down(VK_LCTRL, false);
            sim.up(VK_LCTRL);
            assert!(!sim.modes().chinese);
            // 英→中
            sim.down(VK_LCTRL, false);
            sim.up(VK_LCTRL);
            assert!(sim.modes().chinese);
            sim.seq("wqiy ");
            assert_eq!(sim.text, "你");
        });

        assert!(rows >= 160, "表驱动组合数应 >= 160，实际 {rows}");
    }

    #[test]
    fn state_default_modes_are_chinese_defaults() {
        let st = State::new(1);
        assert!(!st.active.get());
        assert_eq!(st.modes.get(), Modes::default());
        assert!(st.compartments.borrow().is_none());
        assert!(st.focus_dm.borrow().is_none());
        assert!(st.focus_ctx.borrow().is_none());
        assert!(st.edit_advice.borrow().is_none());
        assert_eq!(st.edit_events.get(), 0);
        assert!(st.engine.borrow().state().buffer.is_empty());
        assert!(!st.tracker.get().any_down());
        // 未激活时 Test/Calc 都放行且不改状态
        assert!(!st.test_key_down(letter_vk('a'), lparam_down(letter_vk('a'), false), NOW));
        let c = st.calc_key_down(
            letter_vk('a'),
            lparam_down(letter_vk('a'), false),
            false,
            NOW,
        );
        assert!(!c.eaten && c.op.is_none());
        assert!(st.engine.borrow().state().buffer.is_empty());
    }

    #[test]
    fn external_english_cleanup_clears_stale_buffer_and_composition() {
        let st = Rc::new(State::new(1));
        {
            let mut e = st.engine.borrow_mut();
            let s = e.state_mut();
            s.chinese = true;
            s.buffer.push_str("wq");
        }
        st.note_composition_text("wq");
        assert!(st.has_composition_input());
        st.clear_external_english_composition(None, None, 123);
        assert!(!st.has_composition());
        assert!(!st.has_composition_input());
        assert!(st.engine.borrow().state().buffer.is_empty());
        assert!(st.last_first_candidate.borrow().is_none());
    }

    #[test]
    fn edit_generation_invalidates_stale_sessions_on_start_context_and_focus() {
        let st = State::new(1);
        let g1 = st.begin_edit_request_key(0x10, true, None);
        assert!(st.edit_session_valid_key(g1, 0x10));
        assert!(!st.edit_session_valid_key(g1, 0x20));
        let g1_update = st.begin_edit_request_key(0x10, false, None);
        assert_eq!(g1_update, g1, "同组合 Update 共享代次");
        let g2 = st.begin_edit_request_key(0x10, true, None);
        assert_ne!(g2, g1);
        assert!(
            !st.edit_session_valid_key(g1, 0x10),
            "新 Start 使旧异步会话失效"
        );
        assert!(st.edit_session_valid_key(g2, 0x10));
        let g3 = st.begin_edit_request_key(0x20, false, None);
        assert_ne!(g3, g2);
        assert!(
            !st.edit_session_valid_key(g2, 0x10),
            "上下文切换使旧上下文会话失效"
        );
        assert!(st.edit_session_valid_key(g3, 0x20));
        st.invalidate_edit_context();
        assert!(
            !st.edit_session_valid_key(g3, 0x20),
            "失焦/重置使全部在飞会话失效"
        );
    }

    #[test]
    fn traditional_config_reload_syncs_runtime_mode_and_engine() {
        let dir = std::env::temp_dir().join(format!("pp_tsf_trad_cfg_{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        std::fs::write(&dir, "[input]\ntraditional = false\n").unwrap();
        let st = Rc::new(State::new(77));
        *st.config.borrow_mut() = crate::config_runtime::RuntimeConfig::with_interval(
            Some(dir.clone()),
            std::time::Duration::ZERO,
        );
        st.config.borrow_mut().load(Instant::now());
        assert!(!st.modes.get().traditional);
        std::fs::write(&dir, "[input]\ntraditional = true\n").unwrap();
        reload_config_if_due(&st);
        assert!(st.modes.get().traditional);
        assert!(st.config.borrow().config().input.traditional);
        st.sync_modes_to_engine();
        {
            let mut e = st.engine.borrow_mut();
            assert!(e.config().input.traditional);
            assert!(e.state().traditional);
            e.state_mut().chinese = true;
            let out = e.process_key(&KeyEvent::char('l'), 100);
            assert_eq!(
                out.candidates.items.first().map(|c| c.text.as_ref()),
                Some("國")
            );
            let out = e.process_key(&KeyEvent::key(pp_core::vk::SPACE), 101);
            assert_eq!(out.commit.as_ref().unwrap().text.as_ref(), "國");
            let _ = e.process_event(&InputEvent::FocusLost, 102);
        }
        std::fs::write(&dir, "[input]\ntraditional = false\n").unwrap();
        reload_config_if_due(&st);
        st.sync_modes_to_engine();
        assert!(!st.modes.get().traditional);
        let mut e = st.engine.borrow_mut();
        let out = e.process_key(&KeyEvent::char('l'), 103);
        assert_eq!(
            out.candidates.items.first().map(|c| c.text.as_ref()),
            Some("国")
        );
        drop(e);
        let _ = std::fs::remove_file(&dir);
    }

    // 注：Activate/Deactivate/compartment/焦点事件由真实 TSF 宿主的 `tsf-host --host store --test t22/t23`
    // 验证：裸测试线程里 ITfKeystrokeMgr::AdviseKeyEventSink 稳定返回 E_INVALIDARG（fForeground true/false
    // 均如此），且 compartment 事件需要真实 ThreadMgr + 消息泵。
}
