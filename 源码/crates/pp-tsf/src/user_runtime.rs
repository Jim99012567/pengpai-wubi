//! 用户词库运行时接入（T2.10）：`Engine` 的用户层由 `NoLexicon` 换为真实 `UserStore`。
//!
//! - 路径：`PP_USER_DIR`（自测隔离/便携用，非空优先）→ `%APPDATA%\PengPaiWubi\user`；
//!   两者都不可用、目录创建/打开失败时退化为无用户层（输入不阻塞，不持久化），只记 trace；
//! - 按键线程（STA）：每次事件前 [`RuntimeUser::sync_before`]（收集已完成工作线程结果 +
//!   `refresh_if_changed` 合并其他进程写入）；事件后 [`RuntimeUser::sync_after`] 在达到节流条件
//!   （20 条写操作或 5 秒，`UserStore::needs_flush`）时派发短命落盘线程；
//! - 落盘线程（不常驻）：任务结束即退出，不回调 TSF/不持任何 UI 对象。线程独立
//!   `UserStore::open(dir)`（合并磁盘最新状态）→ `flush(now)`（重建 `user.ppwb` + 压缩
//!   `user.ppjb`，原子替换）→ 把 `(ok, revision, active, elapsed_ms, thread)` 交回按键线程；
//!   按键线程在下次事件 `poll_worker` 中 join + [`UserStore::ack_flush`]；
//! - 反激活 [`RuntimeUser::shutdown`]：等待在飞工作线程结束，再同步 `flush` 收尾（幂等）；
//! - 写盘仍由 `UserStore` 内部的 `user.lock` / 原子替换保护：工作线程被强杀时主文件保持
//!   旧或新的完整版本，重启后日志重放/快照回退均不损坏；墓碑由日志保留不复活。
//!
//! trace（`%TEMP%\pp_tsf_trace_on` 存在时）：
//! `user open ...`、`user learn ...`、`user auto_phrase ...`、`user refresh ...`、
//! `user worker schedule/start/done/collect ...`、`user flush sync ...`。

use crate::custom_dicts::CustomDicts;
use crate::trace;
use pp_core::{
    AutoPhraseRequest, LearnRequest, LexiconError, PinyinHit, UserLexicon, UserWubiHit, WordState,
    RECENT_SCOPE_MIXED, RECENT_SCOPE_PINYIN,
};
use pp_dict::{UserError, UserStore, THROTTLE_INTERVAL_SECS};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::hash::{BuildHasherDefault, Hasher};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::System::Threading::GetCurrentThreadId;

/// 两次自动落盘线程派发的最小间隔（秒；首次不受限；`force` 不受限）。
pub(crate) const MIN_SPAWN_INTERVAL_SECS: u64 = 10;

/// 近期上屏表的键为短中文词（≤64 字），热路径每次按键逐候选查询；用 FNV-1a 代替
/// SipHash 降低单次查询开销（非对抗性键，无 DoS 风险）。
#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }
}

type RecentMap = HashMap<String, (u64, u32), BuildHasherDefault<FastHasher>>;

/// 动态调频（`input.dynamic_freq`）近期上屏记录文件（位于用户词库目录；文本 UTF-8）。
const RECENT_FILE: &str = "recent.tsv";
/// 近期记录最多保留条数（按最近使用淘汰）。
const RECENT_MAX: usize = 4096;
/// 累计选中次数上限（永久累计；超过后同属最高频，由最近使用时间排序）。
const RECENT_COUNT_CAP: u32 = 64;
/// 频次权重步长：每个累计选中次数相当于约 2 年（64M 秒）近期度，频次严格优先于使用时间。
const RECENT_COUNT_STRIDE: u32 = 64_000_000;
/// 最近使用时间的固定纪元（2026-01-01 UTC）；用固定时间戳而非 now，记录相对顺序永久稳定。
const RECENT_EPOCH_SECS: u64 = 1_767_225_600;
/// 最近使用时间粒度 4 秒（64M 档约 8 年；频次才是主键，同次数时新者优先）。
const RECENT_TIME_UNIT_SECS: u64 = 4;
/// 动态调频排序键上界：`64 * 64_000_000 + (64_000_000 - 1)`（见 [`recent_bonus_value`]）。
const RECENT_BONUS_BOUND: u32 = RECENT_COUNT_CAP * RECENT_COUNT_STRIDE + (RECENT_COUNT_STRIDE - 1);

/// 永久累计频次排序键（0 = 从未选中）。
///
/// `count` 为永久累计选中次数（每次上屏 +1，不衰减、不过期、不因重启/迁移归零）；
/// 次数严格优先（步长 64M > 最近使用秒差），同次数时最近使用时间（绝对秒）新者优先。
/// 两项都只依赖记录的`(last,count)`，与`now`无关，时间推进不会翻转显示与提交顺序。
fn recent_bonus_value(last: u64, count: u32, _now: u64) -> u32 {
    let cnt = count.min(RECENT_COUNT_CAP);
    if cnt == 0 {
        return 0;
    }
    let recency = (last.saturating_sub(RECENT_EPOCH_SECS) / RECENT_TIME_UNIT_SECS)
        .min(u64::from(RECENT_COUNT_STRIDE - 1)) as u32;
    cnt * RECENT_COUNT_STRIDE + recency
}

fn prune_recent(map: &mut RecentMap) {
    // 容量上限只用于淘汰最旧记录（通常仅超 1 条）：不排序，避免为 `Vec<...>::sort` 生成
    // 额外单态化代码（DLL 体积预算 1.2MB/1.0MB）。
    while map.len() > RECENT_MAX {
        let mut oldest: Option<(u64, String)> = None;
        for (k, v) in map.iter() {
            if oldest.as_ref().is_none_or(|(ts, _)| v.0 < *ts) {
                oldest = Some((v.0, k.clone()));
            }
        }
        let Some((_, key)) = oldest else {
            break;
        };
        map.remove(&key);
    }
}

fn load_recent_file(dir: &Path) -> RecentMap {
    let mut out = RecentMap::default();
    let Ok(bytes) = std::fs::read(dir.join(RECENT_FILE)) else {
        return out;
    };
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        if line == "v2" {
            continue;
        }
        let mut it = line.splitn(3, '\t');
        let (Some(w), Some(ts), Some(cnt)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        if w.is_empty() || w.chars().count() > 64 {
            continue;
        }
        let (Ok(ts), Ok(cnt)) = (ts.trim().parse::<u64>(), cnt.trim().parse::<u32>()) else {
            continue;
        };
        out.insert(w.to_string(), (ts, cnt.min(999)));
    }
    prune_recent(&mut out);
    out
}

static RECENT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const RECENT_LOCK_FILE: &str = "recent.lock";

fn write_recent_file(dir: &Path, map: &RecentMap) -> Result<(), std::io::Error> {
    // 行序无语义（读取端整表装载），直接按迭代序写出，省去排序代码。
    let mut lines = String::from("v2\n");
    for (w, (ts, cnt)) in map {
        let _ = std::fmt::Write::write_fmt(&mut lines, format_args!("{w}\t{ts}\t{cnt}\n"));
    }
    let path = dir.join(RECENT_FILE);
    // M-09：同进程多实例/并发保存不能用 `<pid>.tmp` 固定名；pid+原子序号+create_new 唯一。
    let (tmp, mut file) = loop {
        let seq = RECENT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{RECENT_FILE}.{}.{seq}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let write_res = file.write_all(lines.as_bytes());
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let mut last_err = None;
    for attempt in 0..3 {
        match std::fs::rename(&tmp, &path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("recent rename failed")))
}

/// M-09：跨进程/同进程多实例最近的独占锁（Windows 共享模式 0；进程退出自动释放句柄）。
/// 读改写全程持有；读取端依靠 rename 原子替换看到旧/新完整文件。
fn acquire_recent_lock(dir: &Path) -> Result<std::fs::File, String> {
    let lock_path = dir.join(RECENT_LOCK_FILE);
    let deadline = Instant::now() + Duration::from_millis(120);
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(&lock_path)
        {
            Ok(f) => return Ok(f),
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(format!("recent lock timeout: {e}"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// 把本实例尚未落盘的选中增量应用到锁内最新磁盘表（同一秒也累加，不丢失并发计数）。
fn apply_recent_deltas(disk: &mut RecentMap, pending: &RecentMap) {
    for (k, (last, delta)) in pending {
        if *delta == 0 {
            continue;
        }
        match disk.get_mut(k) {
            Some(old) => {
                old.1 = old.1.saturating_add(*delta).min(RECENT_COUNT_CAP);
                old.0 = old.0.max(*last);
            }
            None => {
                disk.insert(k.clone(), (*last, (*delta).min(RECENT_COUNT_CAP)));
            }
        }
    }
}

/// 非混输作用域在键前加控制字符（\x01 纯五笔 / \x02 纯拼音），混输沿用原文键以兼容旧 recent.tsv。
fn scoped_recent_key(scope: u8, text: &str) -> String {
    let mut key = String::with_capacity(text.len() + 1);
    if scope != RECENT_SCOPE_MIXED {
        key.push(char::from(scope));
    }
    key.push_str(text);
    key
}

/// 把 `src` 中较新（时间戳更大）的记录合并进 `dst`。
fn merge_recent(dst: &mut RecentMap, src: &RecentMap) {
    for (k, v) in src {
        match dst.get(k) {
            Some(old) if old.0 > v.0 || (old.0 == v.0 && old.1 >= v.1) => {}
            _ => {
                dst.insert(k.clone(), *v);
            }
        }
    }
}

/// 单行化错误文本（trace 一行一条）。
fn sanitize(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// 路径显示为单行（反斜杠→正斜杠，避免 trace 转义）。
fn path_text(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// 默认词库种子目录（安装后 `dict/defaults.ppjb|ppwb`）：`PP_SEED_DIR` 优先，
/// 再按本 DLL 模块路径的 `dict/` 与父目录 `dict/` 解析（安装布局 `x64|x86` 子目录/根目录）。
fn seed_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(v) = crate::test_env_override("PP_SEED_DIR") {
        out.push(PathBuf::from(v));
    }
    if let Ok(m) = pp_installer::current_module_path() {
        let p = PathBuf::from(m);
        if let Some(dir) = p.parent() {
            out.push(dir.join("dict"));
            if let Some(root) = dir.parent() {
                out.push(root.join("dict"));
            }
        }
    }
    out
}

/// 解析用户词库目录（纯函数便于单测）：`PP_USER_DIR` 非空优先，否则
/// `%APPDATA%\PengPaiWubi\user`；都不可用返回 `None`。
pub(crate) fn resolve_user_dir(
    override_val: Option<&OsStr>,
    appdata: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(v) = override_val {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    let appdata = appdata.filter(|v| !v.is_empty())?;
    Some(PathBuf::from(appdata).join("PengPaiWubi").join("user"))
}

/// 落盘线程结果（由工作线程写入、按键线程读取）。
#[derive(Debug, Clone)]
struct WorkerDone {
    job: u64,
    ok: bool,
    revision: u64,
    active: usize,
    elapsed_ms: u128,
    thread: u32,
    error: String,
}

/// 运行时用户层：`Option<UserStore>` + 短命落盘线程句柄/结果槽。
pub(crate) struct RuntimeUser {
    svc_id: u32,
    dir: Option<PathBuf>,
    store: Option<UserStore>,
    worker: Option<JoinHandle<()>>,
    worker_result: Arc<Mutex<Option<WorkerDone>>>,
    next_job: u64,
    /// 落盘失败/派发失败后的退避截止时刻（Unix 秒；期间不重复派发）。
    retry_not_before: u64,
    /// T4.4：已派发落盘线程次数与上次派发时刻；首次按节流立即派发，之后两次派发至少间隔
    /// [`MIN_SPAWN_INTERVAL_SECS`]（日志逐条追加已保证崩溃安全，快照压缩无需每 20 次连跑）。
    flushes_started: u32,
    last_spawn_at: u64,
    /// 创建/激活线程 id（trace 用于确认落盘确实在工作线程）。
    main_thread: u32,
    /// 动态调频：text → (最近上屏 Unix 秒, 次数)。
    recent: RecentMap,
    /// 本实例尚未成功落盘的选中增量（key → (最近选中时间, 次数增量)）；仅在持锁保存成功后清空。
    recent_pending: RecentMap,
    recent_dirty: bool,
    /// 当前查询的动态调频作用域（0 混输 / 1 纯五笔 / 2 纯拼音）；非混输键带控制字符前缀隔离。
    recent_scope: Cell<u8>,
    /// 自定义 .ppwb 词库（dict.custom；列表顺序即优先级）。
    custom: CustomDicts,
}

impl RuntimeUser {
    /// 单测/不持久化场景：无用户层（等同旧 `NoLexicon`），不触碰磁盘。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn disabled(svc_id: u32) -> Self {
        Self {
            svc_id,
            dir: None,
            store: None,
            worker: None,
            worker_result: Arc::new(Mutex::new(None)),
            next_job: 0,
            retry_not_before: 0,
            flushes_started: 0,
            last_spawn_at: 0,
            main_thread: unsafe { GetCurrentThreadId() },
            recent: RecentMap::default(),
            recent_pending: RecentMap::default(),
            recent_dirty: false,
            recent_scope: Cell::new(RECENT_SCOPE_MIXED),
            custom: CustomDicts::empty(),
        }
    }

    /// 运行时入口（`TextService::new` 调用）：按环境解析目录并打开。
    pub(crate) fn open_from_env(svc_id: u32) -> Self {
        let ov = crate::test_env_override("PP_USER_DIR");
        let dir = resolve_user_dir(ov.as_deref(), std::env::var_os("APPDATA").as_deref());
        Self::open_in(dir, svc_id)
    }

    /// 指定目录打开（`None` = 不持久化）；打开失败退化为无用户层（不阻塞输入）。
    pub(crate) fn open_in(dir: Option<PathBuf>, svc_id: u32) -> Self {
        let mut user = Self {
            svc_id,
            dir: None,
            store: None,
            worker: None,
            worker_result: Arc::new(Mutex::new(None)),
            next_job: 0,
            retry_not_before: 0,
            flushes_started: 0,
            last_spawn_at: 0,
            main_thread: unsafe { GetCurrentThreadId() },
            recent: RecentMap::default(),
            recent_pending: RecentMap::default(),
            recent_dirty: false,
            recent_scope: Cell::new(RECENT_SCOPE_MIXED),
            custom: CustomDicts::empty(),
        };
        let Some(d) = dir else {
            trace::trace!("user open svc={svc_id} status=no-path");
            return user;
        };
        let now = crate::text_service::now_secs();
        for sd in seed_dirs() {
            if pp_dict::seed_default_store_if_missing(&d, &sd) {
                trace::trace!(
                    "user seed svc={svc_id} from=\"{}\" dir=\"{}\"",
                    path_text(&sd),
                    path_text(&d)
                );
                break;
            }
        }
        match UserStore::open(&d, now) {
            Ok(store) => {
                trace::trace!(
                    "user open svc={svc_id} status=ok dir=\"{}\" active={} rev={}",
                    path_text(&d),
                    store.len(),
                    store.revision()
                );
                user.recent = load_recent_file(&d);
                user.dir = Some(d);
                user.store = Some(store);
            }
            Err(e) => {
                trace::trace!(
                    "user open svc={svc_id} status=failed dir=\"{}\" err={}",
                    path_text(&d),
                    sanitize(&e.to_string())
                );
            }
        }
        user
    }

    /// 当前用户层存储（单测/诊断；不暴露给生产调用方）。
    #[cfg(test)]
    pub(crate) fn store(&self) -> Option<&UserStore> {
        self.store.as_ref()
    }

    /// 是否有正在运行的落盘线程（单测/诊断）。
    #[cfg(test)]
    pub(crate) fn worker_running(&self) -> bool {
        self.worker.is_some()
    }

    /// 收集已完成的工作线程结果并应用到本地 `UserStore`（不阻塞；仍在运行返回 `None`）。
    fn poll_worker(&mut self, now: u64) -> Option<WorkerDone> {
        let finished = self.worker.as_ref().is_some_and(|h| h.is_finished());
        if !finished {
            return None;
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        let done = self
            .worker_result
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()?;
        let svc = self.svc_id;
        if done.ok {
            if let Some(store) = self.store.as_mut() {
                let before = store.pending_ops();
                store.ack_flush(done.revision, now);
                let after = store.pending_ops();
                trace::trace!(
                    "user worker collect svc={svc} job={} ok=1 rev={} active={} elapsed_ms={} thread={} pending_before={before} pending_after={after}",
                    done.job, done.revision, done.active, done.elapsed_ms, done.thread
                );
            } else {
                trace::trace!(
                    "user worker collect svc={svc} job={} ok=1 rev={} active={} elapsed_ms={} thread={} no_store=1",
                    done.job, done.revision, done.active, done.elapsed_ms, done.thread
                );
            }
            self.retry_not_before = 0;
        } else {
            if let Some(store) = self.store.as_mut() {
                store.ack_flush(0, now);
            }
            self.retry_not_before = now.saturating_add(THROTTLE_INTERVAL_SECS);
            trace::trace!(
                "user worker collect svc={svc} job={} ok=0 rev=0 active=0 elapsed_ms={} thread={} err={}",
                done.job, done.elapsed_ms, done.thread, done.error
            );
        }
        Some(done)
    }

    /// 每个按键/输入事件前（STA 线程）：收集落盘结果；若落盘线程未在跑，合并其他进程改动。
    /// 仅当磁盘 `(mtime, len)` 有变化才加锁重读（日志小、无 4MB 快照读取），不阻塞按键。
    /// 返回是否可能改变了用户层候选结果（合并了其他进程记录/收集了落盘线程）；调用方据此
    /// 作废引擎的 `predict→process` 预测缓存。
    pub(crate) fn sync_before(&mut self, now: u64) -> bool {
        let mut changed = self.poll_worker(now).is_some();
        if self.worker.is_some() {
            return changed;
        }
        let svc = self.svc_id;
        let store_changed = match self.store.as_mut() {
            Some(store) => match store.refresh_if_changed() {
                Ok(changed) => {
                    if changed {
                        trace::trace!(
                            "user refresh svc={svc} changed=1 active={} rev={}",
                            store.len(),
                            store.revision()
                        );
                    }
                    changed
                }
                Err(_) => false,
            },
            None => false,
        };
        if store_changed {
            // 其他 APP/进程选中候选会同步学词并立即写 recent.tsv；合并其累计次数/时间。
            if let Some(dir) = self.dir.clone() {
                let disk = load_recent_file(&dir);
                merge_recent(&mut self.recent, &disk);
                prune_recent(&mut self.recent);
            }
            changed = true;
        }
        changed
    }

    /// 每个按键/输入事件后（STA 线程）：收集结果；满足节流条件且无在飞线程时派发短命落盘线程。
    /// 不等待落盘完成（不阻塞按键）；线程任务结束即退出（不常驻）。
    pub(crate) fn sync_after(&mut self, now: u64) {
        self.poll_worker(now);
        // 选中候选后立即同步合并写回 recent.tsv（几 KB，仅提交事件发生），
        // 保证切到另一 APP 后首个按键即可读到最新累计频次/时间。
        if self.recent_dirty {
            self.save_recent_sync(now);
        }
        self.maybe_spawn_flush(now, false);
    }

    /// 动态调频近期记录收尾落盘（反激活/退出）：同步合并磁盘最新记录并原子写回
    /// `recent.tsv`。常规运行期由 `maybe_spawn_flush` 的短命落盘线程顺带写入（不占按键线程）。
    fn save_recent_sync(&mut self, _now: u64) {
        if !self.recent_dirty {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            self.recent_pending.clear();
            self.recent_dirty = false;
            return;
        };
        let _lock = match acquire_recent_lock(&dir) {
            Ok(g) => g,
            Err(e) => {
                // M-09：锁超时/写失败保持 dirty 与 pending，下次输入事件/收尾自动重试。
                trace::trace!(
                    "recent save svc={} ok=0 phase=lock err={}",
                    self.svc_id,
                    sanitize(&e)
                );
                return;
            }
        };
        // 锁内读取最新磁盘表，再把本实例未落盘的增量累加（同秒不同实例选词不丢计数）。
        let mut merged = load_recent_file(&dir);
        apply_recent_deltas(&mut merged, &self.recent_pending);
        prune_recent(&mut merged);
        match write_recent_file(&dir, &merged) {
            Ok(()) => {
                self.recent = merged;
                self.recent_pending.clear();
                self.recent_dirty = false;
            }
            Err(e) => {
                trace::trace!(
                    "recent save svc={} ok=0 phase=write err={}",
                    self.svc_id,
                    sanitize(&e.to_string())
                );
            }
        }
    }

    /// 强制尽快落盘（造词面板保存等低频手动操作后调用；不阻塞按键，失败退避 5 秒）。
    pub(crate) fn flush_async(&mut self, now: u64) {
        self.maybe_spawn_flush(now, true);
    }

    /// 造词面板保存：手动词条写入用户词库（`UserStore::upsert_word`+日志追加，T1.9 格式），
    /// 内存索引即时生效（下次按键可选），并派发短命落盘线程确保重启保留。
    pub(crate) fn save_phrase(
        &mut self,
        text: &str,
        code: &str,
        pinyin_key: &str,
        weight: u32,
        flags: u16,
        now: u64,
    ) -> Result<(), String> {
        let svc = self.svc_id;
        let res = {
            let Some(store) = self.store.as_mut() else {
                return Err("用户词库不可用".to_string());
            };
            let py = if pinyin_key.is_empty() {
                None
            } else {
                Some(pinyin_key)
            };
            match store.upsert_word(text, Some(code), py, weight, flags, now) {
                Ok(e) => {
                    trace::trace!(
                        "user phrase svc={svc} ok=1 text={text:?} code={:?} weight={} flags={} rev={} pending={}",
                        e.wubi_code,
                        e.weight,
                        e.flags,
                        store.revision(),
                        store.pending_ops()
                    );
                    Ok(())
                }
                Err(e) => {
                    trace::trace!(
                        "user phrase svc={svc} ok=0 text={text:?} code={code:?} err={}",
                        sanitize(&e.to_string())
                    );
                    Err(format!("写入用户词库失败: {e}"))
                }
            }
        };
        if res.is_ok() {
            self.flush_async(now);
        }
        res
    }

    /// 造词查重：用户词库中同文本 active 词条的最短五笔码（忽略编码；无则 `None`）。
    pub(crate) fn word_code_for_text(&self, text: &str) -> Option<String> {
        self.store
            .as_ref()
            .and_then(|s| s.first_code_for_text(text))
            .map(str::to_string)
    }

    /// 派发短命落盘线程：`force=false` 需 `needs_flush` 节流（20 条/5 秒）；`force=true` 立即。
    fn maybe_spawn_flush(&mut self, now: u64, force: bool) {
        if self.worker.is_some() || now < self.retry_not_before {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let Some(store) = self.store.as_ref() else {
            return;
        };
        if !force && !store.needs_flush(now) {
            return;
        }
        // T4.4：连续大量选词（如自测 2400 键 ~900 次学习）时避免每 20 条就重建 4 MB 快照：
        // 首次仍按 20 条/5 秒阈值立即派发，此后两次派发至少间隔 MIN_SPAWN_INTERVAL_SECS。
        if !force
            && self.flushes_started > 0
            && now.saturating_sub(self.last_spawn_at) < MIN_SPAWN_INTERVAL_SECS
        {
            return;
        }
        let pending = store.pending_ops();
        let rev = store.revision();
        let svc = self.svc_id;
        let main_thread = self.main_thread;
        self.next_job += 1;
        let job = self.next_job;
        let result = Arc::clone(&self.worker_result);
        trace::trace!(
            "user worker schedule svc={svc} job={job} pending={pending} rev={rev} force={}",
            u8::from(force)
        );
        let spawned = std::thread::Builder::new()
            .name("pengpai-user-flush".to_string())
            .spawn(move || {
                let started = Instant::now();
                let thread = unsafe { GetCurrentThreadId() };
                trace::trace!(
                    "user worker start svc={svc} job={job} thread={thread} main_thread={main_thread}"
                );
                let res: Result<(u64, usize, u128, u128), UserError> = (|| {
                    let t_open = Instant::now();
                    let mut s = UserStore::open(&dir, now)?;
                    let open_ms = t_open.elapsed().as_millis();
                    let t_flush = Instant::now();
                    s.flush(now)?;
                    let flush_ms = t_flush.elapsed().as_millis();
                    Ok((s.revision(), s.len(), open_ms, flush_ms))
                })();
                let elapsed_ms = started.elapsed().as_millis();
                let done = match res {
                    Ok((revision, active, open_ms, flush_ms)) => {
                        trace::trace!(
                            "user worker done svc={svc} job={job} ok=1 rev={revision} active={active} elapsed_ms={elapsed_ms} thread={thread} err="
                        );
                        let _ = (open_ms, flush_ms);
                        WorkerDone {
                            job,
                            ok: true,
                            revision,
                            active,
                            elapsed_ms,
                            thread,
                            error: String::new(),
                        }
                    }
                    Err(e) => {
                        let error = sanitize(&e.to_string());
                        trace::trace!(
                            "user worker done svc={svc} job={job} ok=0 rev=0 active=0 elapsed_ms={elapsed_ms} thread={thread} err={error}"
                        );
                        WorkerDone {
                            job,
                            ok: false,
                            revision: 0,
                            active: 0,
                            elapsed_ms,
                            thread,
                            error,
                        }
                    }
                };
                *result.lock().unwrap_or_else(|p| p.into_inner()) = Some(done);
            });
        match spawned {
            Ok(handle) => {
                self.worker = Some(handle);
                self.flushes_started = self.flushes_started.saturating_add(1);
                self.last_spawn_at = now;
            }
            Err(e) => {
                self.retry_not_before = now.saturating_add(THROTTLE_INTERVAL_SECS);
                trace::trace!(
                    "user worker spawn_failed svc={svc} job={job} err={}",
                    sanitize(&e.to_string())
                );
            }
        }
    }

    /// 反激活收尾（`Deactivate`）：等待在飞工作线程结束并确认，再同步 `flush` 落盘；
    /// 幂等、失败只记 trace 不阻塞停用。
    pub(crate) fn shutdown(&mut self, tag: &str, now: u64) {
        if self.worker.is_some() {
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
            let done = self
                .worker_result
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(done) = done {
                if done.ok {
                    if let Some(store) = self.store.as_mut() {
                        store.ack_flush(done.revision, now);
                    }
                } else if let Some(store) = self.store.as_mut() {
                    store.ack_flush(0, now);
                }
                trace::trace!(
                    "user worker collect svc={} job={} ok={} rev={} tag={tag} joined=1",
                    self.svc_id,
                    done.job,
                    u8::from(done.ok),
                    done.revision
                );
            }
        }
        self.save_recent_sync(now);
        let svc = self.svc_id;
        let Some(store) = self.store.as_mut() else {
            trace::trace!("user flush sync svc={svc} tag={tag} ok=1 skipped=1 no_store=1");
            return;
        };
        let pending_before = store.pending_ops();
        let rev_before = store.revision();
        if pending_before == 0 && rev_before == 0 {
            trace::trace!(
                "user flush sync svc={svc} tag={tag} ok=1 skipped=1 rev=0 active={}",
                store.len()
            );
            return;
        }
        let started = Instant::now();
        match store.flush(now) {
            Ok(()) => trace::trace!(
                "user flush sync svc={svc} tag={tag} ok=1 skipped=0 rev={} active={} pending_before={pending_before} elapsed_ms={}",
                store.revision(),
                store.len(),
                started.elapsed().as_millis()
            ),
            Err(e) => trace::trace!(
                "user flush sync svc={svc} tag={tag} ok=0 err={}",
                sanitize(&e.to_string())
            ),
        }
    }

    /// 配置中的 dict.custom 变化时重载启用的自定义 .ppwb 词库（相对名解析到 <data>/dict）。
    /// 仅 mmap 只读校验，不触碰用户词库；文件缺失/损坏跳过该词库，不影响输入。
    pub(crate) fn set_custom_dicts(&mut self, specs: &[String]) {
        let cleaned: Vec<String> = specs
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if self.custom.specs() == cleaned.as_slice() {
            return;
        }
        let data_dir = self.dir.as_deref().and_then(Path::parent);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        self.custom = CustomDicts::load(&cleaned, data_dir, exe_dir.as_deref());
        trace::trace!(
            "user custom dicts svc={} enabled={} specs={}",
            self.svc_id,
            self.custom.len(),
            cleaned.len()
        );
    }

    fn log_learn(&self, req: &LearnRequest, res: &Result<bool, LexiconError>) {
        let svc = self.svc_id;
        match res {
            Ok(true) => {
                let code = req.wubi_code.as_deref().unwrap_or("");
                let entry = self.store.as_ref().and_then(|s| s.entry(&req.text, code));
                let (weight, flags) = entry.map_or((0, 0), |e| (e.weight, e.flags));
                trace::trace!(
                    "user learn svc={svc} ok=1 text={:?} code={:?} pinyin={:?} weight={weight} flags={flags}",
                    req.text, req.wubi_code, req.pinyin_key
                );
            }
            Ok(false) => trace::trace!("user learn svc={svc} ok=0 skipped=1 text={:?}", req.text),
            Err(e) => trace::trace!(
                "user learn svc={svc} ok=0 error=1 text={:?} err={}",
                req.text,
                sanitize(&e.to_string())
            ),
        }
    }

    fn log_auto_phrase(&self, req: &AutoPhraseRequest, res: &Result<bool, LexiconError>) {
        let svc = self.svc_id;
        match res {
            Ok(written) => trace::trace!(
                "user auto_phrase svc={svc} written={} text={:?} code={:?} pinyin={:?}",
                u8::from(*written),
                req.text,
                req.wubi_code,
                req.pinyin_key
            ),
            Err(e) => trace::trace!(
                "user auto_phrase svc={svc} written=0 error=1 text={:?} err={}",
                req.text,
                sanitize(&e.to_string())
            ),
        }
    }
}

impl Drop for RuntimeUser {
    fn drop(&mut self) {
        // 防止 DLL 卸载时仍有工作线程在执行本模块代码（正常情况下 Deactivate 已 join）。
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        if self.recent_dirty {
            let now = crate::text_service::now_secs();
            self.save_recent_sync(now);
        }
    }
}

impl UserLexicon for RuntimeUser {
    fn bonus(&self, text: &str, now: u64) -> u32 {
        self.store.as_ref().map_or(0, |s| s.bonus_at(text, now))
    }

    fn pinyin_hits(&self, key: &str, kind: u16, exact: bool, limit: usize) -> Vec<PinyinHit> {
        self.store
            .as_ref()
            .map_or_else(Vec::new, |s| s.pinyin_hits(key, kind, exact, limit))
    }

    fn wubi_hits(&self, input: &str, now: u64, limit: usize) -> Vec<UserWubiHit> {
        let hits = self
            .store
            .as_ref()
            .map_or_else(Vec::new, |s| s.wubi_hits(input, now, limit));
        if self.custom.is_empty() {
            return hits;
        }
        let custom = self.custom.hits(input, limit);
        if custom.is_empty() {
            return hits;
        }
        // 同一文本在用户词库与自定义词库同时命中时只保留 bonus 更高的一条：
        // 用户选中自定义词会学习进用户词库（初始权重 1、bonus 很小），若直接让用户命中覆盖
        // 自定义命中，会把该词的优先级降回普通学习词并打乱自定义词库列表顺序。
        let mut merged: HashMap<String, UserWubiHit> = HashMap::new();
        for h in hits.into_iter().chain(custom) {
            if let Some(old) = merged.get(&h.text) {
                if (old.bonus, old.exact) >= (h.bonus, h.exact) {
                    continue;
                }
            }
            merged.insert(h.text.clone(), h);
        }
        let mut hits: Vec<UserWubiHit> = merged.into_values().collect();
        hits.sort_by(|a, b| {
            b.bonus
                .cmp(&a.bonus)
                .then_with(|| b.exact.cmp(&a.exact))
                .then_with(|| a.text.cmp(&b.text))
                .then_with(|| a.wubi_code.cmp(&b.wubi_code))
        });
        hits.truncate(limit);
        hits
    }

    fn bonus_bound(&self, now: u64) -> Option<u32> {
        self.store
            .as_ref()
            .map_or(Some(0), |s| UserLexicon::bonus_bound(s, now))
    }

    fn set_recent_scope(&self, scope: u8) {
        self.recent_scope.set(scope);
    }

    #[inline]
    fn recency_bonus(&self, text: &str, now: u64) -> u32 {
        let scope = self.recent_scope.get();
        let entry = if scope == RECENT_SCOPE_MIXED {
            // 旧版混输把含撇号/长度>4 的输入误归纯拼音 scope，写入了 \x02+text。
            // 当前产品无显式纯拼音模式：混输读取时把旧 \x02 记录并入普通键（次数饱和相加
            // 封顶 64、last 取较大值），不物理改写/删除旧键；新写入只产生普通键或 \x01。
            let plain = self.recent.get(text).copied();
            let legacy = self
                .recent
                .get(&scoped_recent_key(RECENT_SCOPE_PINYIN, text))
                .copied();
            match (plain, legacy) {
                (Some((p_last, p_cnt)), Some((l_last, l_cnt))) => Some((
                    p_last.max(l_last),
                    p_cnt.saturating_add(l_cnt).min(RECENT_COUNT_CAP),
                )),
                (plain, legacy) => plain.or(legacy),
            }
        } else {
            self.recent.get(&scoped_recent_key(scope, text)).copied()
        };
        entry.map_or(0, |(last, cnt)| recent_bonus_value(last, cnt, now))
    }

    fn recency_bound(&self, _now: u64) -> u32 {
        if self.recent.is_empty() {
            0
        } else {
            RECENT_BONUS_BOUND
        }
    }

    fn record_recent(&mut self, text: &str, now: u64) {
        if text.is_empty() || text.chars().count() > 64 {
            return;
        }
        let key = scoped_recent_key(self.recent_scope.get(), text);
        if let Some(ent) = self.recent.get_mut(&key) {
            ent.1 = ent.1.saturating_add(1).min(RECENT_COUNT_CAP);
            ent.0 = now;
        } else {
            self.recent.insert(key.clone(), (now, 1));
            prune_recent(&mut self.recent);
        }
        // 独立记录未落盘增量：即使本地展示表已含增量，磁盘合并也以增量累加，避免重复计数。
        let pending = self.recent_pending.entry(key).or_insert((now, 0));
        pending.0 = pending.0.max(now);
        pending.1 = pending.1.saturating_add(1).min(RECENT_COUNT_CAP);
        self.recent_dirty = true;
    }

    fn word_state(&self, text: &str, wubi_code: &str) -> WordState {
        self.store
            .as_ref()
            .map_or(WordState::Absent, |s| s.word_state(text, wubi_code))
    }

    fn learn(&mut self, req: &LearnRequest) -> Result<bool, LexiconError> {
        let Some(store) = self.store.as_mut() else {
            return Ok(false);
        };
        let res = UserLexicon::learn(store, req);
        self.log_learn(req, &res);
        res
    }

    fn add_auto_phrase(&mut self, req: &AutoPhraseRequest) -> Result<bool, LexiconError> {
        let Some(store) = self.store.as_mut() else {
            return Ok(false);
        };
        let res = UserLexicon::add_auto_phrase(store, req);
        self.log_auto_phrase(req, &res);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pp_core::{vk, Config, Engine, KeyEvent, State, RECENT_SCOPE_PINYIN, RECENT_SCOPE_WUBI};
    use pp_dict::{USER_FLAG_AUTO_PHRASE, USER_FLAG_LEARNED, USER_FLAG_MANUAL};

    fn temp_dir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "pp_user_runtime_{}_{}_{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn cfg_cn() -> Config {
        let mut c = Config::default();
        c.input.initial_mode = pp_core::InitialMode::Chinese;
        c
    }

    fn type_at(engine: &mut Engine<'_, RuntimeUser>, s: &str, now: u64) -> String {
        let mut out = String::new();
        for ch in s.chars() {
            let k = if ch == ' ' {
                KeyEvent::key(vk::SPACE)
            } else {
                KeyEvent::char(ch)
            };
            if let Some(c) = engine.process_key(&k, now).commit {
                out.push_str(&c.text);
            }
        }
        out
    }

    #[test]
    fn resolve_user_dir_priority_and_fallback() {
        assert_eq!(
            resolve_user_dir(Some(OsStr::new("D:/x/user")), Some(OsStr::new("C:/ad"))),
            Some(PathBuf::from("D:/x/user"))
        );
        assert_eq!(
            resolve_user_dir(Some(OsStr::new("")), Some(OsStr::new("C:/ad"))),
            Some(PathBuf::from("C:/ad").join("PengPaiWubi").join("user"))
        );
        assert_eq!(resolve_user_dir(None, None), None);
        assert_eq!(resolve_user_dir(None, Some(OsStr::new(""))), None);
    }

    #[test]
    fn disabled_user_is_inert_and_open_failure_degrades() {
        let mut u = RuntimeUser::disabled(1);
        let req = LearnRequest {
            text: "你好".into(),
            wubi_code: Some("wqvb".into()),
            pinyin_key: Some("ni'hao".into()),
            from_pinyin: true,
            now: 1,
        };
        assert_eq!(UserLexicon::learn(&mut u, &req), Ok(false));
        assert_eq!(u.bonus("你好", 1), 0);
        assert!(u.store().is_none());

        // 目录位置是一个普通文件 → open 失败退化无用户层（不 panic、不阻塞输入）
        let tmp = temp_dir("bad");
        let file = tmp.join("not_a_dir");
        std::fs::write(&file, b"x").unwrap();
        let bad = RuntimeUser::open_in(Some(file), 2);
        assert!(bad.store().is_none());
        let mut e = Engine::new(cfg_cn(), pp_core::WubiIndex::embedded(), None, bad)
            .with_state(State::new(&cfg_cn()).with_chinese(true));
        assert_eq!(type_at(&mut e, "wqiy ", 10), "你");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn build_custom_ppwb(path: &Path, rows: &[(&str, &str, u32)]) {
        let mut b = pp_dict::PpwbBuilder::new();
        for (code, text, weight) in rows {
            b.add(code, text, *weight, 0).unwrap();
        }
        let built = b.build().unwrap();
        std::fs::write(path, &built.bytes).unwrap();
    }

    #[test]
    fn custom_dicts_load_order_disable_invalid_and_prefix() {
        let data = temp_dir("customdict");
        let user_dir = data.join("user");
        let dict_dir = data.join("dict");
        std::fs::create_dir_all(&dict_dir).unwrap();
        build_custom_ppwb(
            &dict_dir.join("a.ppwb"),
            &[("abcd", "自定义词甲", 10), ("abcx", "前缀词甲", 50)],
        );
        build_custom_ppwb(
            &dict_dir.join("b.ppwb"),
            &[("abcd", "自定义词乙", 60000), ("abcy", "前缀词乙", 5)],
        );
        std::fs::write(dict_dir.join("bad.ppwb"), b"not ppwb").unwrap();

        let mut u = RuntimeUser::open_in(Some(user_dir), 40);
        // 相对名解析到 <data>/dict；停用项(!)与损坏词库跳过；列表顺序即优先级。
        u.set_custom_dicts(&[
            "a.ppwb".to_string(),
            "!b.ppwb".to_string(),
            "bad.ppwb".to_string(),
            "missing.ppwb".to_string(),
        ]);
        let hits = UserLexicon::wubi_hits(&u, "abcd", 1000, 50);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].text, "自定义词甲");
        assert_eq!(hits[0].wubi_code, "abcd");
        assert!(hits[0].exact);
        assert_eq!(hits[0].flags & USER_FLAG_MANUAL, USER_FLAG_MANUAL);
        // 前缀检索（1-3 位输入）也能命中自定义词条，并带回真实五笔码。
        let prefix = UserLexicon::wubi_hits(&u, "abc", 1000, 50);
        assert!(prefix
            .iter()
            .any(|h| h.text == "前缀词甲" && h.wubi_code == "abcx" && !h.exact));
        assert!(!prefix.iter().any(|h| h.text == "自定义词乙"));

        // 启用第二个词库：即使权重更高，列表靠前的词库仍优先；两条都保留。
        u.set_custom_dicts(&["a.ppwb".to_string(), "b.ppwb".to_string()]);
        let hits = UserLexicon::wubi_hits(&u, "abcd", 1000, 50);
        let names: Vec<&str> = hits.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(names, vec!["自定义词甲", "自定义词乙"]);
        assert!(hits[0].bonus > hits[1].bonus);
        // 全部停用/清空后不再产生自定义命中（在用户学习之前验证，用户词库本身为空）。
        u.set_custom_dicts(&["!a.ppwb".to_string(), "!b.ppwb".to_string()]);
        assert!(UserLexicon::wubi_hits(&u, "abcd", 1000, 50).is_empty());
        u.set_custom_dicts(&[]);
        assert!(UserLexicon::wubi_hits(&u, "abcd", 1000, 50).is_empty());
        u.set_custom_dicts(&["a.ppwb".to_string(), "b.ppwb".to_string()]);
        // 用户选中过自定义词后学习进用户词库（低权重），不得把自定义词库的优先级覆盖掉。
        assert_eq!(
            UserLexicon::learn(
                &mut u,
                &LearnRequest {
                    text: "自定义词甲".to_string(),
                    wubi_code: Some("abcd".to_string()),
                    pinyin_key: None,
                    from_pinyin: false,
                    now: 1000,
                }
            ),
            Ok(true)
        );
        let hits = UserLexicon::wubi_hits(&u, "abcd", 1000, 50);
        let names: Vec<&str> = hits.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(names, vec!["自定义词甲", "自定义词乙"]);
        let prefix = UserLexicon::wubi_hits(&u, "abc", 1000, 50);
        assert!(prefix.iter().any(|h| h.text == "前缀词甲"));
        assert!(prefix.iter().any(|h| h.text == "前缀词乙"));

        u.shutdown("test", 1001);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn custom_dict_hits_reach_engine_wubi_candidates_in_order() {
        let data = temp_dir("customengine");
        let user_dir = data.join("user");
        let dict_dir = data.join("dict");
        std::fs::create_dir_all(&dict_dir).unwrap();
        build_custom_ppwb(&dict_dir.join("a.ppwb"), &[("abcd", "自定义词甲", 10)]);
        build_custom_ppwb(&dict_dir.join("b.ppwb"), &[("abcd", "自定义词乙", 60000)]);
        let mut cfg = cfg_cn();
        cfg.input.mixed_pinyin = false;
        cfg.input.dynamic_freq = false;
        let mut user = RuntimeUser::open_in(Some(user_dir), 41);
        user.set_custom_dicts(&["a.ppwb".to_string(), "b.ppwb".to_string()]);
        let mut engine = Engine::new(cfg.clone(), pp_core::WubiIndex::embedded(), None, user)
            .with_state(State::new(&cfg).with_chinese(true));
        let mut out = None;
        for ch in "abcd".chars() {
            out = Some(engine.process_key(&KeyEvent::char(ch), 1000));
        }
        let out = out.unwrap();
        let texts: Vec<String> = out
            .candidates
            .items
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        let ia = texts
            .iter()
            .position(|t| t == "自定义词甲")
            .expect("自定义词甲应出现在候选中");
        let ib = texts
            .iter()
            .position(|t| t == "自定义词乙")
            .expect("自定义词乙应出现在候选中");
        assert!(ia < ib, "列表优先级应保持: {texts:?}");
        engine.user_mut().shutdown("test", 1002);
        let _ = std::fs::remove_dir_all(&data);
    }

    struct EmptyPinyin;
    impl pp_core::PinyinLookup for EmptyPinyin {
        fn exact(&self, _key: &str, _kind: u16, _limit: usize) -> Vec<pp_core::PinyinHit> {
            Vec::new()
        }
        fn prefix(&self, _prefix: &str, _kind: u16, _limit: usize) -> Vec<pp_core::PinyinHit> {
            Vec::new()
        }
    }

    #[test]
    fn custom_dict_hits_enter_mixed_mode_wubi_channel() {
        let data = temp_dir("custommixed");
        let user_dir = data.join("user");
        let dict_dir = data.join("dict");
        std::fs::create_dir_all(&dict_dir).unwrap();
        build_custom_ppwb(&dict_dir.join("a.ppwb"), &[("abcd", "自定义词甲", 10)]);
        build_custom_ppwb(&dict_dir.join("b.ppwb"), &[("abcd", "自定义词乙", 60000)]);
        let mut cfg = cfg_cn();
        cfg.input.mixed_pinyin = true;
        cfg.input.mixed_pinyin_full = true;
        cfg.input.mixed_pinyin_initial = true;
        cfg.input.dynamic_freq = false;
        let mut user = RuntimeUser::open_in(Some(user_dir), 42);
        user.set_custom_dicts(&["a.ppwb".to_string(), "b.ppwb".to_string()]);
        let pinyin: &'static dyn pp_core::PinyinLookup = Box::leak(Box::new(EmptyPinyin));
        let mut engine = Engine::new(
            cfg.clone(),
            pp_core::WubiIndex::embedded(),
            Some(pinyin),
            user,
        )
        .with_state(State::new(&cfg).with_chinese(true));
        let mut out = None;
        for ch in "abcd".chars() {
            out = Some(engine.process_key(&KeyEvent::char(ch), 1000));
        }
        let out = out.unwrap();
        let texts: Vec<String> = out
            .candidates
            .items
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        let ia = texts
            .iter()
            .position(|t| t == "自定义词甲")
            .expect("混合模式应含自定义词甲");
        let ib = texts
            .iter()
            .position(|t| t == "自定义词乙")
            .expect("混合模式应含自定义词乙");
        assert!(ia < ib, "混合模式应保持列表优先级: {texts:?}");
        engine.user_mut().shutdown("test", 1002);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn learn_persists_and_worker_flush_acks_pending() {
        let dir = temp_dir("worker");
        let mut u = RuntimeUser::open_in(Some(dir.clone()), 7);
        assert!(u.store().is_some());
        // 学 20 次 → 达到条数阈值，sync_after 派发短命线程
        for i in 0..20u64 {
            let req = LearnRequest {
                text: "你好".into(),
                wubi_code: Some("wqvb".into()),
                pinyin_key: Some("ni'hao".into()),
                from_pinyin: true,
                now: 100 + i,
            };
            assert_eq!(UserLexicon::learn(&mut u, &req), Ok(true));
        }
        assert_eq!(u.store().unwrap().pending_ops(), 20);
        assert!(u.store().unwrap().needs_flush(119));
        u.sync_after(119);
        assert!(u.worker_running(), "sync_after 应派发落盘线程");
        // 不阻塞：立即返回；随后轮询等待线程完成
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while u.worker_running() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            u.poll_worker(120);
        }
        assert!(!u.worker_running(), "落盘线程应在 5 秒内结束");
        let s = u.store().unwrap();
        assert_eq!(s.pending_ops(), 0, "工作线程结果应清空 pending");
        assert_eq!(s.entry("你好", "wqvb").unwrap().weight, 20);
        assert!(dir.join("user.ppwb").is_file(), "应生成快照");
        let snap = pp_dict::PpwbDict::open(dir.join("user.ppwb")).unwrap();
        assert!(snap.meta().contains("user.revision="));
        assert!(snap.exact_range("wqvb").unwrap().len() == 1);
        drop(snap);
        u.shutdown("Deactivate", 130);
        drop(u);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_refresh_merges_other_process_and_shutdown_flushes() {
        let dir = temp_dir("xproc");
        let mut a = RuntimeUser::open_in(Some(dir.clone()), 1);
        let mut b = RuntimeUser::open_in(Some(dir.clone()), 2);
        assert_eq!(a.bonus("甲词", 1000), 0);
        // 进程 B 学词写入日志（未 flush）
        let req = LearnRequest {
            text: "甲词".into(),
            wubi_code: Some("aaaa".into()),
            pinyin_key: Some("jia'ci".into()),
            from_pinyin: false,
            now: 1000,
        };
        assert_eq!(UserLexicon::learn(&mut b, &req), Ok(true));
        assert!(a.store().unwrap().entry("甲词", "aaaa").is_none());
        // A 按键前 sync_before 合并 B 的日志记录
        a.sync_before(1001);
        assert!(a.store().unwrap().entry("甲词", "aaaa").is_some());
        assert!(a.bonus("甲词", 1001) > 0);
        // A 自己的写入 + B 自动造词合并；A shutdown 同步 flush
        let req2 = AutoPhraseRequest {
            text: "乙词".into(),
            wubi_code: "bbbb".into(),
            pinyin_key: "yi'ci".into(),
            weight: 1,
            now: 1002,
        };
        assert_eq!(
            UserLexicon::add_auto_phrase(
                &mut a,
                &AutoPhraseRequest {
                    text: "丙词".into(),
                    wubi_code: "cccc".into(),
                    pinyin_key: "bing'ci".into(),
                    weight: 1,
                    now: 1002
                }
            ),
            Ok(true)
        );
        assert_eq!(UserLexicon::add_auto_phrase(&mut b, &req2), Ok(true));
        a.shutdown("Deactivate", 1003);
        let mut reopened = UserStore::open(&dir, 2000).unwrap();
        assert!(reopened.entry("甲词", "aaaa").is_some());
        assert!(reopened.entry("乙词", "bbbb").is_some());
        assert!(reopened.entry("丙词", "cccc").is_some());
        assert_eq!(
            reopened.entry("丙词", "cccc").unwrap().flags & USER_FLAG_AUTO_PHRASE,
            USER_FLAG_AUTO_PHRASE
        );
        assert_eq!(
            reopened.entry("甲词", "aaaa").unwrap().flags & USER_FLAG_LEARNED,
            USER_FLAG_LEARNED
        );
        // sync_before 在无变化时稳定
        a.sync_before(1004);
        a.sync_before(1005);
        reopened.refresh_if_changed().unwrap();
        drop(b);
        drop(a);
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_skips_empty_store_and_is_idempotent() {
        let dir = temp_dir("empty");
        let mut u = RuntimeUser::open_in(Some(dir.clone()), 3);
        u.shutdown("Deactivate", 10);
        u.shutdown("Deactivate", 11);
        assert!(!dir.join("user.ppjb").exists());
        assert!(!dir.join("user.ppwb").exists());
        drop(u);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_with_runtime_user_learns_wubi() {
        let dir = temp_dir("engine");
        let cfg = cfg_cn();
        let user = RuntimeUser::open_in(Some(dir.clone()), 4);
        let mut e = Engine::new(cfg.clone(), pp_core::WubiIndex::embedded(), None, user)
            .with_state(State::new(&cfg).with_chinese(true));
        // wqin 唯一四码自动上屏并学习（MANUAL）
        assert_eq!(type_at(&mut e, "wqin", 50), "您");
        let ent = e
            .user()
            .store()
            .unwrap()
            .entry("您", "wqin")
            .cloned()
            .unwrap();
        assert_eq!((ent.weight, ent.flags), (1, USER_FLAG_LEARNED));
        // 再次输入再学一次 → weight 2
        assert_eq!(type_at(&mut e, "wqin", 51), "您");
        let ent = e
            .user()
            .store()
            .unwrap()
            .entry("您", "wqin")
            .cloned()
            .unwrap();
        assert_eq!(ent.weight, 2);
        e.user_mut().shutdown("test", 60);
        drop(e);
        let reopened = UserStore::open(&dir, 100).unwrap();
        assert_eq!(reopened.entry("您", "wqin").unwrap().weight, 2);
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dynamic_freq_recent_selection_reorders_and_persists() {
        let dir = temp_dir("freq");
        let mut cfg = cfg_cn();
        cfg.input.dynamic_freq = true;
        let user = RuntimeUser::open_in(Some(dir.clone()), 21);
        let mut e = Engine::new(cfg.clone(), pp_core::WubiIndex::embedded(), None, user)
            .with_state(State::new(&cfg).with_chinese(true));
        // 输入 wqiy：候选 >= 2；选第 2 个候选（重码冷门字）
        let mut out = None;
        for ch in "wqiy".chars() {
            out = Some(e.process_key(&KeyEvent::char(ch), 100));
        }
        let o = out.unwrap();
        assert!(o.commit.is_none(), "wqiy 有重码不应自动上屏");
        let items = &o.candidates.items;
        assert!(items.len() >= 2, "candidates={:?}", items.len());
        let first_text = items[0].text.to_string();
        let second_text = items[1].text.to_string();
        assert_ne!(first_text, second_text);
        let c = e.process_key(&KeyEvent::char('2'), 101);
        assert_eq!(
            c.commit.as_ref().map(|x| x.text.as_ref()),
            Some(second_text.as_str())
        );

        // 再次输入 wqiy：动态调频把最近选的候选排到第一
        let mut out2 = None;
        for ch in "wqiy".chars() {
            out2 = Some(e.process_key(&KeyEvent::char(ch), 102));
        }
        let o2 = out2.unwrap();
        assert_eq!(o2.candidates.items[0].text.as_ref(), second_text.as_str());
        assert_ne!(second_text, first_text);

        // 反激活落盘；重启后仍能读到近期记录
        e.user_mut().shutdown("test", 103);
        drop(e);
        let probe = RuntimeUser::open_in(Some(dir.clone()), 22);
        probe.set_recent_scope(RECENT_SCOPE_WUBI);
        assert!(UserLexicon::recency_bonus(&probe, &second_text, 104) >= RECENT_COUNT_STRIDE);
        assert!(probe.recency_bound(104) > 0);
        drop(probe);

        // 关闭动态调频：即使有近期记录也按静态权重排序
        cfg.input.dynamic_freq = false;
        let user2 = RuntimeUser::open_in(Some(dir.clone()), 23);
        let mut e2 = Engine::new(cfg.clone(), pp_core::WubiIndex::embedded(), None, user2)
            .with_state(State::new(&cfg).with_chinese(true));
        let mut out3 = None;
        for ch in "wqiy".chars() {
            out3 = Some(e2.process_key(&KeyEvent::char(ch), 110));
        }
        assert_eq!(
            out3.unwrap().candidates.items[0].text.as_ref(),
            first_text.as_str()
        );
        e2.user_mut().shutdown("test", 111);
        drop(e2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dynamic_freq_two_candidates_phrase_reorders_after_user_merge() {
        let dir = temp_dir("freq_two");
        let cfg = cfg_cn();
        let mut e = Engine::new(
            cfg.clone(),
            pp_core::WubiIndex::embedded(),
            None,
            RuntimeUser::open_in(Some(dir.clone()), 31),
        )
        .with_state(State::new(&cfg).with_chinese(true));
        // 造一个非导入的多字用户词「好中」同码 xtgf：与内置词组「终于」形成两候选。
        let req = LearnRequest {
            text: "好中".into(),
            wubi_code: Some("xtgf".into()),
            pinyin_key: None,
            from_pinyin: false,
            now: 90,
        };
        assert_eq!(UserLexicon::learn(e.user_mut(), &req), Ok(true));
        let mut out = None;
        for ch in "xtgf".chars() {
            out = Some(e.process_key(&KeyEvent::char(ch), 100));
        }
        let o = out.unwrap();
        assert!(o.commit.is_none(), "两候选不应四码自动上屏");
        let texts: Vec<String> = o
            .candidates
            .items
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        assert_eq!(&texts[..2], &["好中", "终于"]);
        // 选第二候选「终于」→ 动态调频记录近期上屏。
        let c = e.process_key(&KeyEvent::char('2'), 101);
        assert_eq!(c.commit.as_ref().map(|x| x.text.as_ref()), Some("终于"));
        let mut out2 = None;
        for ch in "xtgf".chars() {
            out2 = Some(e.process_key(&KeyEvent::char(ch), 102));
        }
        let o2 = out2.unwrap();
        assert_eq!(o2.candidates.items[0].text.as_ref(), "终于");
        assert_eq!(o2.candidates.items[1].text.as_ref(), "好中");
        e.user_mut().shutdown("test", 103);
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn word_code_for_text_returns_shortest_active_user_code() {
        let dir = temp_dir("dup_codes");
        let mut u = RuntimeUser::open_in(Some(dir.clone()), 41);
        assert!(u.word_code_for_text("虚标").is_none());
        assert_eq!(
            u.save_phrase("虚标", "bbbb", "", 1, USER_FLAG_MANUAL, 100),
            Ok(())
        );
        assert_eq!(
            u.save_phrase("虚标", "aaaa", "", 1, USER_FLAG_MANUAL, 101),
            Ok(())
        );
        assert_eq!(u.word_code_for_text("虚标").as_deref(), Some("aaaa"));
        assert!(u.word_code_for_text("别词").is_none());
        u.shutdown("test", 102);
        drop(u);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 极简拼音 lookup：只提供「yu」单字精确层与 yu 前缀层（源/云/原）。
    struct YuLookup;
    impl pp_core::PinyinLookup for YuLookup {
        fn exact(&self, key: &str, kind: u16, _limit: usize) -> Vec<pp_core::PinyinHit> {
            if kind == pp_core::PY_KIND_SINGLE && key == "yu" {
                [
                    ("与", 100u32),
                    ("于", 90),
                    ("鱼", 80),
                    ("雨", 70),
                    ("玉", 60),
                    ("欲", 50),
                    ("余", 40),
                ]
                .into_iter()
                .map(|(t, w)| pp_core::PinyinHit {
                    text: t.into(),
                    key: "yu".into(),
                    kind,
                    flags: pp_core::PY_FLAG_CHAR,
                    weight: w,
                })
                .collect()
            } else {
                Vec::new()
            }
        }
        fn prefix(&self, prefix: &str, kind: u16, _limit: usize) -> Vec<pp_core::PinyinHit> {
            if kind == pp_core::PY_KIND_SINGLE && prefix == "yu" {
                [
                    ("源", 1000u32, "yuan"),
                    ("云", 900, "yun"),
                    ("原", 800, "yuan"),
                ]
                .into_iter()
                .map(|(t, w, k)| pp_core::PinyinHit {
                    text: t.into(),
                    key: k.into(),
                    kind,
                    flags: pp_core::PY_FLAG_CHAR,
                    weight: w,
                })
                .collect()
            } else {
                Vec::new()
            }
        }
    }

    /// 极简全拼 lookup：只提供「yi'an」全拼词「议案」，用于混输含撇号作用域回归。
    struct YiAnLookup;
    impl pp_core::PinyinLookup for YiAnLookup {
        fn exact(&self, key: &str, kind: u16, _limit: usize) -> Vec<pp_core::PinyinHit> {
            if kind == pp_core::PY_KIND_FULL && key == "yi'an" {
                vec![pp_core::PinyinHit {
                    text: "议案".into(),
                    key: "yi'an".into(),
                    kind,
                    flags: pp_core::PY_FLAG_WORD,
                    weight: 20000,
                }]
            } else {
                Vec::new()
            }
        }

        fn prefix(&self, _prefix: &str, _kind: u16, _limit: usize) -> Vec<pp_core::PinyinHit> {
            Vec::new()
        }
    }

    #[test]
    fn recent_rank_permanent_frequency_first_and_stable() {
        let t = 1_798_110_000u64;
        // 累计次数严格优先：多选一次永久压过更晚的单次，与 now 无关。
        for now in [t, t + 1, t + 60, t + 604_800, t + 99_999_999] {
            assert!(recent_bonus_value(t, 2, now) > recent_bonus_value(t + 1_000_000, 1, now));
        }
        // 同次数：最近使用时间（绝对秒）新者优先；同记录排序键固定。
        assert!(recent_bonus_value(t + 40, 1, t) > recent_bonus_value(t, 1, t));
        assert_eq!(recent_bonus_value(t, 2, 7), recent_bonus_value(t, 2, 999));
        // 未使用过（count=0）不参与调频；上限 64 次后由最近使用时间排序。
        assert_eq!(recent_bonus_value(t, 0, t), 0);
        assert_eq!(recent_bonus_value(t, 65, t), recent_bonus_value(t, 64, t));
        assert_eq!(recent_bonus_value(u64::MAX, 64, 0), RECENT_BONUS_BOUND);
    }

    #[test]
    fn recent_record_counts_accumulate_permanently() {
        let mut u = RuntimeUser::disabled(1);
        u.record_recent("就", 100);
        u.record_recent("就", 102);
        // 长时间不选也不衰减/不过期；再次选中永久累计。
        u.record_recent("就", 100_000);
        assert_eq!(u.recent.get("就"), Some(&(100_000, 3)));
        for t in 100_001..=100_100 {
            u.record_recent("就", t);
        }
        assert_eq!(u.recent.get("就").map(|x| x.1), Some(RECENT_COUNT_CAP));
    }

    #[test]
    fn dynamic_freq_yu_recent_display_and_space_commit_stay_consistent() {
        let dir = temp_dir("yu_boundary");
        let mut cfg = cfg_cn();
        cfg.input.dynamic_freq = true;
        let lookup = YuLookup;
        let t = 1_798_110_000u64;
        let user = RuntimeUser::open_in(Some(dir.clone()), 1);
        let mut e = Engine::new(
            cfg.clone(),
            pp_core::WubiIndex::embedded(),
            Some(&lookup),
            user,
        )
        .with_state(State::new(&cfg).with_chinese(true));
        {
            let u = e.user_mut();
            u.recent.insert("说".to_string(), (t, 4));
            u.recent.insert("鱼".to_string(), (t - 2, 3));
            u.recent.insert("于".to_string(), (t - 700, 2));
            u.recent.insert("云".to_string(), (t - 22_227, 3));
            u.recent.insert("源".to_string(), (t - 22_574, 3));
            u.recent.insert("原".to_string(), (t - 35_323, 1));
        }
        let mut out = None;
        for ch in "yu".chars() {
            out = Some(e.process_key(&KeyEvent::char(ch), t));
        }
        let o = out.unwrap();
        let texts: Vec<String> = o
            .candidates
            .items
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        assert_eq!(texts[0], "说", "display at t: {texts:?}");
        assert_eq!(texts[1], "鱼", "display at t: {texts:?}");
        // 用户可能 1 秒后才按空格：显示第一与提交文本必须一致。
        let sp = e.process_key(&KeyEvent::key(vk::SPACE), t + 1);
        assert_eq!(sp.commit.as_ref().map(|x| x.text.as_ref()), Some("说"));
        e.user_mut().shutdown("test", t + 2);
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dynamic_freq_yu_select_then_space_commits_new_first() {
        let dir = temp_dir("yu_repro");
        let mut cfg = cfg_cn();
        cfg.input.dynamic_freq = true;
        let lookup = YuLookup;
        let t = 1_798_110_000u64;
        let user = RuntimeUser::open_in(Some(dir.clone()), 1000);
        let mut e = Engine::new(
            cfg.clone(),
            pp_core::WubiIndex::embedded(),
            Some(&lookup),
            user,
        )
        .with_state(State::new(&cfg).with_chinese(true));
        e.user_mut().recent.insert("与".to_string(), (t - 10, 1));
        let mut out = None;
        for ch in "yu".chars() {
            out = Some(e.process_key(&KeyEvent::char(ch), t));
        }
        let o = out.unwrap();
        let texts: Vec<String> = o
            .candidates
            .items
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        // 实测基线：2位完整音节五笔二级简码「说」固定第一；近期「与」只在拼音段内提前到第二。
        assert_eq!(&texts[..2], ["说", "与"]);
        // 数字 2 选「与」并永久累计；再次 yu 仍由五笔简码「说」第一，「与」在拼音段内第一。
        let c = e.process_key(&KeyEvent::char('2'), t + 1);
        assert_eq!(c.commit.as_ref().map(|x| x.text.as_ref()), Some("与"));
        let mut out2 = None;
        for ch in "yu".chars() {
            out2 = Some(e.process_key(&KeyEvent::char(ch), t + 2));
        }
        let o2 = out2.unwrap();
        let texts2: Vec<String> = o2
            .candidates
            .items
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        assert_eq!(&texts2[..2], ["说", "与"]);
        let sp = e.process_key(&KeyEvent::key(vk::SPACE), t + 3);
        assert_eq!(sp.commit.as_ref().map(|x| x.text.as_ref()), Some("说"));
        e.user_mut().shutdown("test", t + 4);
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_file_preserves_counts_and_v2_roundtrips() {
        let dir = temp_dir("recent_v2");
        // 旧 v1 文件（无头）的累计次数也必须保留，不因迁移/重启归零。
        std::fs::write(dir.join("recent.tsv"), "一\t100\t79\n就\t90\t40\n").unwrap();
        let map = load_recent_file(&dir);
        assert_eq!(map.get("一"), Some(&(100, 79)));
        assert_eq!(map.get("就"), Some(&(90, 40)));
        let mut saved = map.clone();
        saved.insert("就".to_string(), (95, 2));
        write_recent_file(&dir, &saved).unwrap();
        let text = std::fs::read_to_string(dir.join("recent.tsv")).unwrap();
        assert!(text.starts_with("v2\n"), "{text}");
        assert_eq!(load_recent_file(&dir), saved);
        // 跨进程合并同一秒：count 取较大者。
        let mut a = map.clone();
        let mut b = map;
        b.insert("就".to_string(), (95, 2));
        a.insert("就".to_string(), (95, 1));
        merge_recent(&mut a, &b);
        assert_eq!(a.get("就"), Some(&(95, 2)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_deltas_add_same_second_and_respect_cap() {
        let mut disk = RecentMap::default();
        disk.insert("词".to_string(), (100, 3));
        disk.insert("满".to_string(), (100, 63));
        let mut pending = RecentMap::default();
        pending.insert("词".to_string(), (100, 2));
        pending.insert("新".to_string(), (99, 4));
        pending.insert("满".to_string(), (101, 5));
        apply_recent_deltas(&mut disk, &pending);
        assert_eq!(disk.get("词"), Some(&(100, 5)), "同秒并发增量应累加");
        assert_eq!(disk.get("新"), Some(&(99, 4)));
        assert_eq!(disk.get("满"), Some(&(101, 64)), "累计次数仍受上限约束");
    }

    #[test]
    fn recent_concurrent_saves_accumulate_without_lost_counts() {
        let dir = temp_dir("recent_concurrent");
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        for id in 1..=2u32 {
            let d = dir.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut u = RuntimeUser::disabled(id);
                u.dir = Some(d.clone());
                u.recent = load_recent_file(&d);
                b.wait();
                for _ in 0..20 {
                    u.record_recent("并发", 1000);
                    u.save_recent_sync(1000);
                }
            }));
        }
        barrier.wait();
        for h in handles {
            h.join().unwrap();
        }
        let map = load_recent_file(&dir);
        assert_eq!(
            map.get("并发"),
            Some(&(1000, 40)),
            "两个实例各 20 次同秒选中，锁内增量合并后应为 40 次，不能丢计数"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_save_failure_keeps_dirty_and_retries() {
        let dir = temp_dir("recent_fail_retry");
        // 用同名目录阻塞 recent.tsv 的原子替换，模拟杀软/索引器锁住文件导致写失败。
        std::fs::create_dir(dir.join("recent.tsv")).unwrap();
        let mut u = RuntimeUser::disabled(1);
        u.dir = Some(dir.clone());
        u.record_recent("失败", 1234);
        u.save_recent_sync(1234);
        assert!(u.recent_dirty, "写失败必须保留脏标记");
        assert_eq!(u.recent_pending.get("失败"), Some(&(1234, 1)));
        std::fs::remove_dir(dir.join("recent.tsv")).unwrap();
        u.save_recent_sync(1234);
        assert!(!u.recent_dirty, "重试成功后才清脏标记");
        assert!(u.recent_pending.is_empty());
        assert_eq!(load_recent_file(&dir).get("失败"), Some(&(1234, 1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_hybrid_multiple_selections_hold_against_later_single_permanently() {
        let t = 1_798_110_000u64;
        let now = t + 10_000_000;
        // 就累计两次（count=2），一 极晚单次（count=1）：永久由就第一。
        assert!(recent_bonus_value(t, 2, now) > recent_bonus_value(t + 1_000_000, 1, now));
        // 同次数时更新的一优先。
        assert!(recent_bonus_value(t, 2, now) < recent_bonus_value(t + 61, 2, now));
    }

    #[test]
    fn recent_refreshes_from_disk_for_cross_app_consistency() {
        let dir = temp_dir("recent_cross");
        let mut a = RuntimeUser::open_in(Some(dir.clone()), 31);
        let mut b = RuntimeUser::open_in(Some(dir.clone()), 32);
        let t = 1_798_110_000u64;
        let learn = |now: u64| pp_core::LearnRequest {
            text: "就".to_string(),
            wubi_code: Some("yidn".to_string()),
            pinyin_key: Some("jiu".to_string()),
            from_pinyin: false,
            now,
        };
        // A（微信）选中「就」：学词日志 + recent 记录同步落盘。
        a.record_recent("就", t);
        let _ = UserLexicon::learn(&mut a, &learn(t));
        a.sync_after(t);
        // B（DSH）此前内存没有「就」；下一次按键前发现用户库变化并合并 recent。
        assert_eq!(b.recent.get("就"), None);
        assert!(b.sync_before(t + 1));
        assert_eq!(b.recent.get("就"), Some(&(t, 1)));
        // B 再选中「就」累计为 2，写盘；A 也能刷新看到永久累计次数。
        b.record_recent("就", t + 2);
        let _ = UserLexicon::learn(&mut b, &learn(t + 2));
        b.sync_after(t + 2);
        assert!(a.sync_before(t + 3));
        assert_eq!(a.recent.get("就"), Some(&(t + 2, 2)));
        a.shutdown("test", t + 4);
        b.shutdown("test", t + 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_scope_keeps_three_keys_wubi_isolated_and_legacy_merged() {
        let dir = temp_dir("recent_scope");
        let t = 1_798_110_000u64;
        let mut u = RuntimeUser::open_in(Some(dir.clone()), 1);
        u.set_recent_scope(RECENT_SCOPE_WUBI);
        u.record_recent("就", t);
        u.set_recent_scope(RECENT_SCOPE_PINYIN);
        u.record_recent("就", t + 1);
        u.set_recent_scope(RECENT_SCOPE_MIXED);
        u.record_recent("就", t + 2);
        u.record_recent("就", t + 3);
        // 存储结构保留：纯五笔 \x01 / 纯拼音 \x02 / 混输原文键（兼容旧 v2）。
        assert_eq!(u.recent.get("\u{1}就"), Some(&(t, 1)));
        assert_eq!(u.recent.get("\u{2}就"), Some(&(t + 1, 1)));
        assert_eq!(u.recent.get("就"), Some(&(t + 3, 2)));
        // 混输读取把旧 \x02 视为历史误归记录：次数相加封顶 64、last 取较大值；
        // 纯五笔仍只读 \x01（不混入 plain / \x02）；显式纯拼音 scope 仍可读 \x02 原始记录。
        assert_eq!(
            UserLexicon::recency_bonus(&u, "就", t + 4),
            recent_bonus_value(t + 3, 3, t + 4)
        );
        u.set_recent_scope(RECENT_SCOPE_WUBI);
        assert_eq!(
            UserLexicon::recency_bonus(&u, "就", t + 4),
            recent_bonus_value(t, 1, t + 4)
        );
        u.set_recent_scope(RECENT_SCOPE_PINYIN);
        assert_eq!(
            UserLexicon::recency_bonus(&u, "就", t + 4),
            recent_bonus_value(t + 1, 1, t + 4)
        );
        u.sync_after(t + 4);
        u.shutdown("test", t + 5);
        drop(u);
        let reopened = RuntimeUser::open_in(Some(dir.clone()), 2);
        reopened.set_recent_scope(RECENT_SCOPE_WUBI);
        assert_eq!(
            UserLexicon::recency_bonus(&reopened, "就", t + 6),
            recent_bonus_value(t, 1, t + 6)
        );
        reopened.set_recent_scope(RECENT_SCOPE_PINYIN);
        assert_eq!(
            UserLexicon::recency_bonus(&reopened, "就", t + 6),
            recent_bonus_value(t + 1, 1, t + 6)
        );
        reopened.set_recent_scope(RECENT_SCOPE_MIXED);
        assert_eq!(
            UserLexicon::recency_bonus(&reopened, "就", t + 6),
            recent_bonus_value(t + 3, 3, t + 6)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_pinyin_merges_into_mixed_with_cap_latest_and_preserves_roundtrip() {
        let dir = temp_dir("recent_legacy_merge");
        let t = 1_798_110_000u64;
        let mut saved = RecentMap::default();
        saved.insert("议案".to_string(), (t - 50, 40));
        saved.insert("\u{2}议案".to_string(), (t - 10, 40));
        saved.insert("\u{1}议案".to_string(), (t - 5, 7));
        saved.insert("\u{2}旧词".to_string(), (t - 20, 5));
        write_recent_file(&dir, &saved).unwrap();
        let mut u = RuntimeUser::open_in(Some(dir.clone()), 1);
        u.set_recent_scope(RECENT_SCOPE_MIXED);
        // plain 40 + 旧 \x02 40 封顶 64；last 取较大值；\x01 不参与混输。
        assert_eq!(
            UserLexicon::recency_bonus(&u, "议案", t),
            recent_bonus_value(t - 10, 64, t)
        );
        // 只有旧 \x02 的词也按历史混输记录参与。
        assert_eq!(
            UserLexicon::recency_bonus(&u, "旧词", t),
            recent_bonus_value(t - 20, 5, t)
        );
        u.set_recent_scope(RECENT_SCOPE_WUBI);
        assert_eq!(
            UserLexicon::recency_bonus(&u, "议案", t),
            recent_bonus_value(t - 5, 7, t)
        );
        // 混输新选择只累加普通键；旧 \x02 原样保留，虚拟合计不重复计入。
        u.set_recent_scope(RECENT_SCOPE_MIXED);
        u.record_recent("议案", t + 1);
        u.record_recent("新词", t + 2);
        assert_eq!(u.recent.get("议案"), Some(&(t + 1, 41)));
        assert_eq!(u.recent.get("\u{2}议案"), Some(&(t - 10, 40)));
        assert_eq!(u.recent.get("新词"), Some(&(t + 2, 1)));
        assert_eq!(u.recent.get("\u{2}新词"), None);
        assert_eq!(
            UserLexicon::recency_bonus(&u, "议案", t + 2),
            recent_bonus_value(t + 1, 64, t + 2)
        );
        u.sync_after(t + 3);
        u.shutdown("test", t + 4);
        drop(u);
        // 写回/重开不丢旧 \x02，也不产生新的 \x02；混输累计仍只算一次。
        let raw = std::fs::read_to_string(dir.join("recent.tsv")).unwrap();
        assert!(raw.starts_with("v2\n"), "{raw:?}");
        assert!(raw.contains("\u{1}议案\t"), "{raw:?}");
        assert!(raw.contains("\u{2}议案\t"), "{raw:?}");
        assert!(raw.contains("\u{2}旧词\t"), "{raw:?}");
        assert!(!raw.contains("\u{2}新词\t"), "{raw:?}");
        let reopened = RuntimeUser::open_in(Some(dir.clone()), 2);
        reopened.set_recent_scope(RECENT_SCOPE_MIXED);
        assert_eq!(
            UserLexicon::recency_bonus(&reopened, "议案", t + 5),
            recent_bonus_value(t + 1, 64, t + 5)
        );
        assert_eq!(
            UserLexicon::recency_bonus(&reopened, "旧词", t + 5),
            recent_bonus_value(t - 20, 5, t + 5)
        );
        assert_eq!(
            UserLexicon::recency_bonus(&reopened, "新词", t + 5),
            recent_bonus_value(t + 2, 1, t + 5)
        );
        reopened.set_recent_scope(RECENT_SCOPE_WUBI);
        assert_eq!(UserLexicon::recency_bonus(&reopened, "新词", t + 5), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_query_mode_sets_recent_scope() {
        let dir = temp_dir("recent_scope_engine");
        let cfg = cfg_cn();
        // 无拼音词典 / mixed_pinyin=false 均视为纯五笔作用域。
        let u = RuntimeUser::open_in(Some(dir.clone()), 3);
        let mut e = Engine::new(cfg.clone(), pp_core::WubiIndex::embedded(), None, u)
            .with_state(State::new(&cfg).with_chinese(true));
        assert_eq!(type_at(&mut e, "yi ", 100), "就");
        assert_eq!(e.user().recent.get("\u{1}就"), Some(&(100, 1)));
        assert_eq!(e.user().recent.get("就"), None);
        e.user_mut().shutdown("test", 101);
        // 混输作用域独立：yu 选「说」只写入混输原文键。
        let u2 = RuntimeUser::open_in(Some(dir.clone()), 4);
        let mut e2 = Engine::new(
            cfg.clone(),
            pp_core::WubiIndex::embedded(),
            Some(&YuLookup),
            u2,
        )
        .with_state(State::new(&cfg).with_chinese(true));
        assert_eq!(type_at(&mut e2, "yu ", 102), "说");
        assert_eq!(e2.user().recent.get("说"), Some(&(102, 1)));
        assert_eq!(e2.user().recent.get("\u{1}说"), None);
        e2.user_mut().shutdown("test", 103);
        // 混输含撇号长拼音仍属混输作用域：yi'an→议案 只写普通混输键，不写 \x02。
        let u3 = RuntimeUser::open_in(Some(dir.clone()), 5);
        let mut e3 = Engine::new(
            cfg.clone(),
            pp_core::WubiIndex::embedded(),
            Some(&YiAnLookup),
            u3,
        )
        .with_state(State::new(&cfg).with_chinese(true));
        assert_eq!(type_at(&mut e3, "yi'an ", 104), "议案");
        assert_eq!(e3.user().recent.get("议案"), Some(&(104, 1)));
        assert_eq!(e3.user().recent.get("\u{2}议案"), None);
        assert_eq!(e3.user().recent.get("\u{1}议案"), None);
        assert_eq!(
            e3.user()
                .recent
                .keys()
                .filter(|k| k.starts_with('\u{2}'))
                .count(),
            0
        );
        e3.user_mut().shutdown("test", 105);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_shape_sets_recent_scope_before_scoring() {
        let dir = temp_dir("recent_scope_shape");
        let u = RuntimeUser::open_in(Some(dir.clone()), 5);
        let cfg = cfg_cn();
        let idx = pp_core::WubiIndex::embedded();
        let lookup = YuLookup;
        let run = |input: &str, cfg: &Config| {
            let _ = pp_core::query_candidates(
                input,
                cfg,
                idx,
                &pp_core::NoBoost,
                Some(&lookup),
                Some(pp_core::UserLayer::new(&u, 100)),
            );
            u.recent_scope.get()
        };
        assert_eq!(run("yu", &cfg), RECENT_SCOPE_MIXED);
        assert_eq!(run("yu'", &cfg), RECENT_SCOPE_MIXED);
        assert_eq!(run("yuyuy", &cfg), RECENT_SCOPE_MIXED);
        assert_eq!(run("yi'an", &cfg), RECENT_SCOPE_MIXED);
        let mut wubi_cfg = cfg.clone();
        wubi_cfg.input.mixed_pinyin = false;
        assert_eq!(run("yu", &wubi_cfg), RECENT_SCOPE_WUBI);
        assert_eq!(run("yu'", &wubi_cfg), RECENT_SCOPE_WUBI);
        assert_eq!(run("yuyuy", &wubi_cfg), RECENT_SCOPE_WUBI);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_phrase_survives_weak_filter_but_recent_base_phrases_rank_first() {
        let dir = temp_dir("manual_weibo");
        let u = RuntimeUser::open_in(Some(dir.clone()), 51);
        let cfg = cfg_cn();
        let mut e = Engine::new(cfg.clone(), pp_core::WubiIndex::embedded(), None, u)
            .with_state(State::new(&cfg).with_chinese(true));
        // 先构建用户索引缓存（真实会话此前已输入过），并让同码系统词组获得近期调频加成。
        assert_eq!(type_at(&mut e, "wq ", 90), "你");
        e.user_mut().record_recent("躯干", 99);
        e.user_mut().record_recent("微雨", 98);
        e.user_mut()
            .save_phrase(
                "微博",
                "tmfg",
                "wei'bo",
                1,
                USER_FLAG_MANUAL | pp_dict::USER_FLAG_AUTO_CODED,
                100,
            )
            .unwrap();
        let mut last = None;
        for ch in "tmfg".chars() {
            last = Some(e.process_key(&KeyEvent::char(ch), 100));
        }
        let out = last.unwrap();
        // 动态调频优先：近期选中的「躯干」第一、「微雨」第二；MANUAL 弱词「微博」不得被过滤，保留第三。
        assert_eq!(out.candidates.items[0].text.as_ref(), "躯干");
        assert_eq!(out.candidates.items[1].text.as_ref(), "微雨");
        assert_eq!(out.candidates.items[2].text.as_ref(), "微博");
        assert_eq!(out.candidates.items[2].source.label(), "user");
        // 仍可用数字键选出第三候选「微博」（不会因弱词过滤消失）。
        assert_eq!(type_at(&mut e, "tmfg3", 101), "微博");
        assert_eq!(
            e.user()
                .store()
                .unwrap()
                .entry("微博", "tmfg")
                .unwrap()
                .pinyin_key,
            "wei'bo"
        );
        // 固定 flush 后重开仍 active 且可用于查询。
        e.user_mut().shutdown("test", 102);
        drop(e);
        let reopened = UserStore::open(&dir, 200).unwrap();
        assert!(reopened.entry("微博", "tmfg").is_some());
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
