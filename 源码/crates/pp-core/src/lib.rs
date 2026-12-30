//! 鹏派五笔核心引擎（纯逻辑，无 Win32 依赖）。
//!
//! 当前进度（M1）：
//! - T1.1：公共类型 [`types`]（`KeyEvent/Modifiers/Candidate/Source/EngineOutput/ModeFlags` 等）
//!   与配置模型 [`config`]（行保真 INI 文档、类型化 `Config`、mtime 节流重载 `ConfigStore`）。
//! - T1.2：五笔 86 基础字表 [`wubi86`]（`data/wubi86/*.tsv` 解析、校验、统计与编译期内嵌）。
//! - T1.3：五笔查询与候选组装 [`wubi_query`]（简码/全码/前缀合并、Z 万能键、加成排序、分页切片）。
//! - T1.5：五笔状态机 [`state_machine`]（纯函数 `step()`：输入/数字选/翻页/空格/回车/Esc/退格/标点/Tab/
//!   中英切换/失焦/模式事件）与中文标点映射 [`punct`]（D10 基线，按默认行为逐键实测）。
//! - T1.6：拼音基础数据 [`pinyin`]（`data/pinyin/{syllables,pinyin_chars,pinyin_words}.tsv` 解析、校验、
//!   内嵌音节表/单字表；词表解析校验；`lve/lue` 兼容别名；GB2312 全字覆盖）。
//! - T1.8：拼音通道 [`pinyin_query`]（音节 DP 切分、`PinyinLookup` 抽象、全拼/简拼/单字 tier 合并、
//!   五笔优先的混输合并 [`query_mixed`]）。
//! - T1.9：用户学习加权与最近使用加成 [`user_boost`]（`score = base + user_weight * 8 + recency`，
//!   拼音通道 tier 内按有效权重重排）。
//! - T1.11：自动造词与引擎集成——[`auto_phrase`]（词组编码规则 + 连续单字造词跟踪）、
//!   [`lexicon`]（`UserLexicon` 抽象、加成/拼音叠加适配、用户五笔命中合并）、
//!   [`engine`]（`Engine::process_key/process_event`：状态机 + 词典 + 用户层 + 学习/造词副作用）。

pub mod auto_phrase;
pub mod config;
pub mod engine;
pub mod lexicon;
mod packed;
pub mod pinyin;
pub mod pinyin_query;
pub mod punct;
pub mod s2t;
mod shortstr;
pub mod state_machine;
pub mod types;
pub mod user_boost;
pub mod wubi86;
pub mod wubi_phrases;
pub mod wubi_query;

pub use auto_phrase::{
    auto_encode_wubi, derive_pinyin_key, is_valid_pinyin_key, is_wubi_char, wubi_full_code,
    AutoPhrase, AutoPhraseTracker, AUTO_PHRASE_INTERVAL_SECS, AUTO_PHRASE_MAX_CHARS,
    AUTO_PHRASE_MIN_CHARS, AUTO_PHRASE_WEIGHT, MAX_PINYIN_KEY_BYTES,
};
pub use config::{
    CandidateConfig, Config, ConfigError, ConfigStore, DebugConfig, DictConfig, EnterAction,
    IniDoc, InitialMode, InputConfig, InvalidSetting, KeysConfig, Orientation, ReloadResult,
    StatusbarConfig, ToggleModeKey, TrayConfig, DEFAULT_CHECK_INTERVAL, KNOWN_KEYS,
};
pub use engine::{Engine, EngineEffect, MAX_EFFECTS_LOG};
pub use lexicon::{
    AutoPhraseRequest, LearnRequest, LexiconBoost, LexiconError, LexiconPinyin, NoLexicon,
    UserLayer, UserLexicon, UserWubiHit, WordState, RECENT_SCOPE_MIXED, RECENT_SCOPE_PINYIN,
    RECENT_SCOPE_WUBI, USER_WUBI_HIT_LIMIT,
};
pub use pinyin::{
    PinyinCharRow, PinyinChars, PinyinCharsStats, PinyinWordRow, PinyinWords, PinyinWordsStats,
    SyllableEntry, SyllableStats, SyllableTable, MAX_SYLLABLE_LEN, MAX_WORD_LEN, PINYIN_CHARS_FILE,
    PINYIN_WORDS_FILE, SYLLABLES_FILE,
};
pub use pinyin_query::{
    query_mixed, query_pinyin_channel, segment_pinyin, MixedQuery, PinyinChannelResult, PinyinHit,
    PinyinLookup, Segmentation, MAX_PINYIN_BUFFER_LEN, MAX_PINYIN_SYLLABLES, MIXED_MAX_CANDIDATES,
    PINYIN_CHANNEL_LIMIT, PINYIN_TIER_LIMIT, PY_FLAG_CHAR, PY_FLAG_WORD, PY_KIND_FULL,
    PY_KIND_INITIAL, PY_KIND_SINGLE,
};
pub use punct::{full_width_char, is_punct_char, map_chinese, map_punct, PunctOptions, PunctOut};
pub use shortstr::ShortStr;
pub use state_machine::{
    query_candidates, step, step_with, step_with_dicts, step_with_layers, step_with_pinyin,
    InputEvent, ModifierKey, State, CAND2_KEY, CAND3_KEY, MAX_BUFFER_LEN, WUBI_CODE_LEN,
};
pub use types::{
    vk, Candidate, CandidatePage, Commit, Composition, EngineOutput, KeyEvent, ModeFlags,
    Modifiers, Source,
};
pub use user_boost::{
    recency_bonus, user_bonus, RECENCY_BONUS_DAY, RECENCY_BONUS_RECENT, RECENCY_BONUS_WEEK,
    RECENCY_WINDOW_DAY_SECS, RECENCY_WINDOW_RECENT_SECS, RECENCY_WINDOW_WEEK_SECS, USER_WEIGHT_CAP,
    USER_WEIGHT_FACTOR,
};
pub use wubi86::{
    CharEntry, JianEntry, RootEntry, Wubi86Stats, Wubi86Tables, CHARS_FILE, JIAN1_FILE, JIAN2_FILE,
    JIAN3_FILE, ROOTS_FILE, ROOT_KEYS,
};
pub use wubi_phrases::{PhraseEntry, WubiPhrases};
pub use wubi_query::{
    merge_user_wubi_hits, merge_user_wubi_hits_with_boost, BonusTable, CandidateBoost, NoBoost,
    QueryOptions, WubiIndex, WubiQueryResult, DEFAULT_MAX_CANDIDATES, MAX_CODE_LEN,
    MAX_Z_WILDCARDS,
};
