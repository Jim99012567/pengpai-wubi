//! T2.10 自测（`--test t30`，store + direct）：用户词库持久化接入与跨进程/崩溃恢复。
//!
//! 场景（父进程 = 宿主 A；`PP_USER_DIR` 指向测试专用空目录，`PP_CONFIG_PATH` 为隔离配置
//! `mixed_pinyin=true` + `auto_phrase=true`，`PP_PPY_PATH` 指向真实 pppy）：
//! - A 经 TSF 真实引擎选中拼音候选「你好」两次（学习写入 +1 → weight 2，flags=12/`ni'hao`/`wqvb`）；
//! - A 自动造词「中国」（`中`+`国` → `khlg`，flags=0xA）；切焦点重置连续串；
//! - A 自动造词「你中」（`你`+`中` → `wqkh`），输入 `wqkh` 用户四码自动上屏（权重 1→2）；
//! - 再输入 11 次 `nihao ` 使总写操作恰达 20 条 → 引擎在按键回调外派发短命工作线程落盘：
//!   快照 `user.ppwb` 出现、压缩日志 `user.ppjb` 无坏尾、快照 revision 与库一致、条目权重正确；
//! - 独立子进程 B（`--test t30-helper`，真实 TSF 直连宿主）学习自动造词「好中」（`vbkh`）并删除
//!   「你中」（墓碑）后 flush；A 下次按键前合并磁盘变更：
//!   输入 `vbkh ` 上屏「好中」（B 新增词已合并，用户词优先于同码基础词组「好贵」；因有同码词组
//!   不再四码唯一自动上屏，改空格选择），`wqkh` 不再上屏「你中」（B 墓碑已合并、未复活）；
//! - 再次启动全新子进程 C（重启保留）：`vbkh ` 上屏「好中」，`wqkh` 不复活；
//! - 保存中杀进程：`--test t30-writer` 子进程预置 120 词并循环 `flush`（每轮打印 `writer.flushing`
//!   后落盘）；父进程读到该行立即强杀，验证 `user.ppwb` 校验通过、`user.ppjb` 解析无坏尾、
//!   基线词/墓碑保留、可继续 `flush`（原子替换保证旧或新的完整版本，不损坏主词库）；
//! - A 调用 `Deactivate` → 用户词库同步收尾 flush（快照 revision 追平日志、无待写）；
//! - 全流程覆盖：学习调频、自动造词、工作线程落盘、跨进程合并添加/墓碑、强杀恢复、重启保留。
//!
//! 子进程由 `std::process::Command` 启动（`CREATE_NO_WINDOW`）；辅助模式：
//! - `--test t30-helper`：按 `PP_T30_HELPER_KEYS` 键入（期望 `PP_T30_HELPER_EXPECT`），
//!   可选 `PP_T30_HELPER_DELETE=文本:五笔码` 调 `UserStore::delete_entry` + `flush`；
//! - `--test t30-writer`：`run_writer()`（独立于 TSF，早期退出）。

use super::*;
use pp_core::auto_encode_wubi;
use pp_dict::{
    parse_journal, validate_ppwb, PpwbDict, UserStore, USER_FLAG_AUTO_CODED, USER_FLAG_AUTO_PHRASE,
    USER_FLAG_MANUAL, USER_FLAG_PINYIN_LEARN,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn user_dir() -> Result<PathBuf, String> {
    match std::env::var_os("PP_USER_DIR") {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Err("PP_USER_DIR 未设置".to_string()),
    }
}

fn open_store(dir: &Path) -> Result<UserStore, String> {
    UserStore::open(dir, unix_now()).map_err(|e| format!("UserStore::open: {e}"))
}

fn snapshot_meta(dir: &Path) -> Option<String> {
    PpwbDict::open(dir.join("user.ppwb"))
        .ok()
        .map(|d| d.meta().to_string())
}

fn meta_val(meta: &str, key: &str) -> Option<String> {
    for line in meta.lines() {
        if let Some(v) = line.strip_prefix(&format!("{key}=")) {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// 校验落盘文件完整：`user.ppwb` 通过 `validate_ppwb`、`user.ppjb` 通过 `parse_journal` 且无坏尾。
/// 返回 `(snapshot meta, journal valid record count)`。
fn check_store_files(dir: &Path) -> Result<(String, usize), String> {
    let snap = std::fs::read(dir.join("user.ppwb")).map_err(|e| format!("read user.ppwb: {e}"))?;
    let header = validate_ppwb(&snap).map_err(|e| format!("validate user.ppwb: {e}"))?;
    let ms = header.meta_off as usize;
    let me = ms.saturating_add(header.meta_bytes as usize);
    let meta = std::str::from_utf8(
        snap.get(ms..me)
            .ok_or_else(|| "snapshot meta range invalid".to_string())?,
    )
    .map_err(|e| format!("snapshot meta utf8: {e}"))?
    .to_string();
    let jb = std::fs::read(dir.join("user.ppjb")).map_err(|e| format!("read user.ppjb: {e}"))?;
    let parsed = parse_journal(&jb).map_err(|e| format!("parse user.ppjb: {e}"))?;
    if parsed.tail_bytes != 0 {
        return Err(format!("user.ppjb has {} tail bytes", parsed.tail_bytes));
    }
    Ok((meta, parsed.records.len()))
}

/// 子进程辅助：按 `PP_T30_HELPER_KEYS` 输入真实 TSF 直连宿主，可选删除某词并 flush。
pub(crate) fn run_helper(h: &T22Host<'_>) -> i32 {
    let T22Host {
        ctx1, store1, ks, ..
    } = *h;
    let keys = std::env::var("PP_T30_HELPER_KEYS").unwrap_or_default();
    let expect = std::env::var("PP_T30_HELPER_EXPECT").unwrap_or_default();
    let mut d = T23Drive::new(ks, ctx1);
    let eaten = d.type_spec(&keys);
    pump_for(160);
    let text = store_text(store1);
    let mut ok = text == expect;
    println!(
        "t30helper.text={:?} expect={:?} eaten={eaten} ok={}",
        text,
        expect,
        u8::from(ok)
    );
    if let Ok(del) = std::env::var("PP_T30_HELPER_DELETE") {
        if !del.is_empty() {
            let res: Result<(), String> = (|| {
                let (t, c) = del
                    .split_once(':')
                    .ok_or_else(|| format!("bad PP_T30_HELPER_DELETE={del:?}"))?;
                let dir = user_dir()?;
                let now = unix_now();
                let mut s = UserStore::open(&dir, now).map_err(|e| e.to_string())?;
                s.delete_entry(t, Some(c), now).map_err(|e| e.to_string())?;
                s.flush(now).map_err(|e| e.to_string())?;
                if !s.is_deleted(t, c) {
                    return Err("tombstone missing after flush".to_string());
                }
                Ok(())
            })();
            match res {
                Ok(()) => println!("t30helper.delete=1 key={del:?}"),
                Err(e) => {
                    println!("t30helper.delete=0 err={e}");
                    ok = false;
                }
            }
        }
    }
    println!(
        "t30helper.ok={} RESULT={}",
        u8::from(ok),
        if ok { "PASS" } else { "FAIL" }
    );
    if ok {
        0
    } else {
        1
    }
}

fn helper_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("current_exe: {e}"))
}

/// 启动真实 TSF 直连辅助进程（独立 OS 进程、共享同一 `PP_USER_DIR`）。
fn spawn_helper(keys: &str, expect: &str, delete: Option<(&str, &str)>) -> Result<(), String> {
    let exe = helper_exe()?;
    let mut cmd = Command::new(&exe);
    cmd.args([
        "--host",
        "store",
        "--inject",
        "direct",
        "--test",
        "t30-helper",
        "--timeout",
        "20000",
    ])
    .env("PP_T30_HELPER_KEYS", keys)
    .env("PP_T30_HELPER_EXPECT", expect)
    .env("PP_TSF_HOST_HIDDEN", "1")
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .creation_flags(CREATE_NO_WINDOW.0);
    if let Some((t, c)) = delete {
        cmd.env("PP_T30_HELPER_DELETE", format!("{t}:{c}"));
    }
    let out = cmd.output().map_err(|e| format!("spawn helper: {e}"))?;
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!(
            "helper rc={:?} keys={keys:?} stdout={} stderr={}",
            out.status.code(),
            so.trim().replace('\n', " | "),
            se.trim().replace('\n', " | ")
        ));
    }
    if !so.contains("t30helper.ok=1") {
        return Err(format!("helper missing ok: {}", so.trim()));
    }
    Ok(())
}

struct KillInfo {
    mid_save: bool,
    flushing_line: String,
    lines: Vec<String>,
}

/// 启动 writer 子进程，读到 `writer.flushing` 行立即强杀；报告是否确认杀在落盘过程中。
fn writer_kill_once() -> Result<KillInfo, String> {
    let exe = helper_exe()?;
    let mut child = Command::new(&exe)
        .args(["--test", "t30-writer"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|e| format!("spawn writer: {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "writer stdout missing".to_string())?;
    let mut reader = BufReader::new(stdout);
    let mut lines: Vec<String> = Vec::new();
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("writer read: {e}"))?;
        if n == 0 {
            let status = child.wait().map_err(|e| e.to_string())?;
            return Err(format!(
                "writer exited before flushing (status={status:?}) lines={}",
                lines.join(" | ")
            ));
        }
        if line.starts_with("writer.flushing") {
            let flushing = line.trim().to_string();
            let _ = child.kill();
            let _ = child.wait();
            let mut rest = String::new();
            let _ = reader.read_to_string(&mut rest);
            let mut all = lines;
            all.push(flushing.clone());
            for l in rest.lines() {
                all.push(l.to_string());
            }
            let done = all.iter().any(|l| l.starts_with("writer.done"));
            return Ok(KillInfo {
                mid_save: !done,
                flushing_line: flushing,
                lines: all,
            });
        }
        lines.push(line.trim().to_string());
    }
}

/// `--test t30-writer`（独立早期模式）：预置 120 词后循环 upsert 标记词 + `flush`（每轮打印
/// `writer.flushing` 后落盘），供父进程在保存过程中强杀。
pub(crate) fn run_writer() -> i32 {
    let dir = match user_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("writer: {e}");
            return 2;
        }
    };
    let now = unix_now();
    let mut store = match UserStore::open(&dir, now) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("writer open: {e}");
            return 2;
        }
    };
    for i in 0..120u32 {
        let mut n = i;
        let mut code = String::new();
        for _ in 0..4 {
            code.push((b'a' + (n % 26) as u8) as char);
            n /= 26;
        }
        let text = format!("写词{i:03}");
        if let Err(e) = store.upsert_word(&text, Some(&code), None, 1, USER_FLAG_MANUAL, now) {
            eprintln!("writer preload {i}: {e}");
            return 2;
        }
    }
    for i in 0..500u32 {
        if let Err(e) = store.upsert_word(
            "保存标记",
            Some("pppp"),
            None,
            20 + i,
            USER_FLAG_MANUAL,
            now + u64::from(i),
        ) {
            eprintln!("writer upsert {i}: {e}");
            return 2;
        }
        {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            let _ = writeln!(
                lock,
                "writer.flushing i={i} rev={} pending={}",
                store.revision(),
                store.pending_ops()
            );
            let _ = lock.flush();
        }
        let t0 = Instant::now();
        match store.flush(now + u64::from(i)) {
            Ok(()) => {
                let stdout = std::io::stdout();
                let mut lock = stdout.lock();
                let _ = writeln!(
                    lock,
                    "writer.done i={i} elapsed_ms={} rev={} active={}",
                    t0.elapsed().as_millis(),
                    store.revision(),
                    store.len()
                );
                let _ = lock.flush();
            }
            Err(e) => {
                eprintln!("writer flush {i}: {e}");
                return 1;
            }
        }
    }
    0
}

pub(crate) fn run_t30(h: &T22Host<'_>) -> i32 {
    let T22Host {
        tm,
        tid: _,
        top,
        dm1,
        ctx1,
        store1,
        tip,
        ks,
    } = *h;
    let mut pass = 0usize;
    let mut fail = 0usize;
    macro_rules! check {
        ($name:expr, $cond:expr, $($arg:tt)*) => {{
            let ok = $cond;
            if ok { pass += 1; } else { fail += 1; }
            println!("t30.{}={} {}", $name, if ok { "ok" } else { "FAIL" }, format_args!($($arg)*));
        }};
    }
    let dir = match user_dir() {
        Ok(d) => d,
        Err(e) => {
            println!("ERROR: --test t30 {e}");
            return 2;
        }
    };
    let pppy = match std::env::var_os("PP_PPY_PATH") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => {
            println!("ERROR: --test t30 需要 PP_PPY_PATH（pppy 词典路径）");
            return 2;
        }
    };
    if !pppy.is_file() {
        println!("ERROR: PP_PPY_PATH 不是文件: {}", pppy.display());
        return 2;
    }
    let cfg_path = std::env::var_os("PP_CONFIG_PATH").map(PathBuf::from);
    let cfg_ok = cfg_path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| {
            let c = pp_core::Config::from_text(&t);
            c.input.mixed_pinyin && c.input.auto_phrase
        })
        .unwrap_or(false);
    println!(
        "t30.info user_dir={:?} pppy={:?} cfg={:?}",
        dir.display().to_string(),
        pppy.display().to_string(),
        cfg_path.as_ref().map(|p| p.display().to_string())
    );
    check!(
        "config_isolated_mixed_auto_phrase",
        cfg_ok,
        "cfg={:?}",
        cfg_path
    );

    // 初始目录应为空（e2e/独立脚本保证 fresh PP_USER_DIR）
    let init = open_store(&dir);
    check!(
        "initial_store_empty",
        matches!(&init, Ok(s) if s.is_empty() && s.tombstone_count() == 0 && s.revision() == 0),
        "init={:?}",
        init.as_ref()
            .map(|s| (s.len(), s.tombstone_count(), s.revision()))
    );
    drop(init);

    let fg_before = unsafe { GetForegroundWindow() };
    let fg_ok = ensure_foreground(top, top);
    pump_for(150);
    unsafe { tm.SetFocus(None) }.ok();
    pump_for(140);
    unsafe { tm.SetFocus(dm1) }.ok();
    pump_for(170);
    check!("host_foreground", fg_ok, "ensure_foreground={fg_ok}");
    store1.borrow_mut().text_ext = Some(RECT {
        left: 400,
        top: 300,
        right: 418,
        bottom: 318,
    });
    let mut d = T23Drive::new(ks, ctx1);
    let mut expected = String::new();
    let text = || store_text(store1);

    // ---- A) 拼音候选选中学习：nihao 两次 → 你好 weight 2（flags=12/ni'hao/wqvb） ----
    d.type_spec("nihao ");
    pump_for(120);
    expected.push_str("你好");
    check!(
        "a_pinyin_first_commit",
        text() == expected,
        "text={:?} expect={expected:?}",
        text()
    );
    d.type_spec("nihao ");
    pump_for(120);
    expected.push_str("你好");
    let e_after_two = open_store(&dir)
        .ok()
        .and_then(|s| s.entry("你好", "wqvb").cloned());
    check!(
        "a_pinyin_learn_weight2",
        text() == expected
            && matches!(&e_after_two, Some(e) if e.weight == 2
                && e.pinyin_key == "ni'hao"
                && e.flags == USER_FLAG_PINYIN_LEARN | USER_FLAG_AUTO_CODED),
        "text={:?} entry={:?}",
        text(),
        e_after_two
    );

    // ---- B) 自动造词：中 + 国 → 中国（khlg，flags=0xA） ----
    d.type_spec("k ");
    pump_for(80);
    expected.push('中');
    d.type_spec("l ");
    pump_for(150);
    expected.push('国');
    let cn_code = auto_encode_wubi("中国").unwrap_or_default();
    let e_cn = if cn_code.is_empty() {
        None
    } else {
        open_store(&dir)
            .ok()
            .and_then(|s| s.entry("中国", &cn_code).cloned())
    };
    check!(
        "b_auto_phrase_china",
        text() == expected
            && cn_code == "khlg"
            && matches!(&e_cn, Some(e) if e.weight == 1
                && e.flags == USER_FLAG_AUTO_PHRASE | USER_FLAG_AUTO_CODED
                && e.pinyin_key == "zhong'guo"),
        "text={:?} code={cn_code:?} entry={:?}",
        text(),
        e_cn
    );

    // 取消一次组合（输入 a 再 Esc）：清空自动造词连续串，不提交、不改文本/不写词库
    d.type_spec("a");
    pump_for(70);
    d.type_spec("\\e");
    pump_for(110);
    check!(
        "b_cancel_reset_keeps_text",
        text() == expected,
        "text={:?}",
        text()
    );

    // ---- C) 用户造词「你中」→ 用户四码自动上屏（权重 1→2） ----
    d.type_spec("wq ");
    pump_for(80);
    expected.push('你');
    d.type_spec("k ");
    pump_for(150);
    expected.push('中');
    let yz_code = auto_encode_wubi("你中").unwrap_or_default();
    let e_yz1 = if yz_code.is_empty() {
        None
    } else {
        open_store(&dir)
            .ok()
            .and_then(|s| s.entry("你中", &yz_code).cloned())
    };
    check!(
        "c_auto_phrase_nizhong",
        text() == expected
            && yz_code == "wqkh"
            && matches!(&e_yz1, Some(e) if e.weight == 1
                && e.flags == USER_FLAG_AUTO_PHRASE | USER_FLAG_AUTO_CODED),
        "text={:?} code={yz_code:?} entry={:?}",
        text(),
        e_yz1
    );
    d.type_spec(&yz_code);
    pump_for(160);
    expected.push_str("你中");
    let e_yz2 = open_store(&dir)
        .ok()
        .and_then(|s| s.entry("你中", &yz_code).cloned());
    check!(
        "c_user_word_auto4_commits_and_learns",
        text() == expected && matches!(&e_yz2, Some(e) if e.weight == 2),
        "text={:?} entry={:?}",
        text(),
        e_yz2
    );

    // ---- D) 再 11 次 你好 使总写操作恰达 20 条 → 工作线程落盘 ----
    for _ in 0..11 {
        d.type_spec("nihao ");
        pump_for(45);
        expected.push_str("你好");
    }
    pump_for(120);
    let t0 = Instant::now();
    let mut snap_ready = false;
    let mut snap_meta_now = String::new();
    while t0.elapsed() < Duration::from_secs(6) {
        if let Some(meta) = snapshot_meta(&dir) {
            if meta_val(&meta, "user.revision").and_then(|v| v.parse::<u64>().ok()) == Some(20) {
                snap_ready = true;
                snap_meta_now = meta;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let store_now = open_store(&dir);
    let (rev_now, len_now, ni_weight, yz_weight) = store_now
        .as_ref()
        .map(|s| {
            (
                s.revision(),
                s.len(),
                s.entry("你好", "wqvb").map_or(0, |e| e.weight),
                s.entry("你中", "wqkh").map_or(0, |e| e.weight),
            )
        })
        .unwrap_or((0, 0, 0, 0));
    check!(
        "d_worker_thread_flush_snapshot",
        snap_ready && text() == expected && rev_now == 20 && len_now == 6,
        "snap_ready={snap_ready} text_eq={} rev={rev_now} len={len_now} snaps={}",
        text() == expected,
        snap_meta_now.len()
    );
    check!(
        "d_weights_after_flush",
        ni_weight == 13 && yz_weight == 2,
        "nihao_weight={ni_weight} nizhong_weight={yz_weight}"
    );
    let files_after_d = check_store_files(&dir);
    check!(
        "d_files_valid_and_compacted",
        matches!(&files_after_d, Ok((meta, records))
            if *records == 6
                && meta_val(meta, "user.revision").as_deref() == Some("20")
                && meta_val(meta, "user.active").as_deref() == Some("6")
                && meta_val(meta, "user.tombstones").as_deref() == Some("0")),
        "files={:?}",
        files_after_d.as_ref().map(|(m, n)| (
            n,
            meta_val(m, "user.revision"),
            meta_val(m, "user.active")
        ))
    );

    // ---- E) 另一宿主进程 B：学「好中」(vbkh) + 删「你中」(墓碑) + flush ----
    let child_b = spawn_helper("vbg k ", "好中", Some(("你中", &yz_code)));
    check!(
        "e_child_b_learn_and_delete",
        child_b.is_ok(),
        "result={:?}",
        child_b.as_ref().err()
    );
    let after_b = open_store(&dir).ok().map(|s| {
        (
            s.entry("好中", "vbkh").cloned(),
            s.is_deleted("你中", "wqkh"),
            s.entry("你中", "wqkh").cloned(),
            s.tombstone_count(),
            s.entry("中", "khk").map_or(0, |e| e.weight),
        )
    });
    check!(
        "e_disk_merged_after_child_b",
        matches!(&after_b, Some((Some(hz), true, None, 1, 3))
            if hz.weight == 1
                && hz.flags == USER_FLAG_AUTO_PHRASE | USER_FLAG_AUTO_CODED),
        "after_b={:?}",
        after_b.as_ref().map(|(e, d, a, t, w)| (
            e.as_ref().map(|x| (x.weight, x.flags)),
            d,
            a.is_some(),
            t,
            w
        ))
    );

    // ---- F) 父宿主 A 合并 B 的磁盘变更：vbkh 候选首位「好中」（用户词优先于同码基础词组「好贵」，空格上屏），wqkh 不再上屏「你中」 ----
    d.type_spec("vbkh ");
    pump_for(160);
    expected.push_str("好中");
    check!(
        "f_parent_merges_added_word",
        text() == expected,
        "text={:?} expect={expected:?}",
        text()
    );
    d.type_spec("wqkh");
    pump_for(160);
    let composing_wqkh = text() == format!("{expected}wqkh");
    check!(
        "f_parent_merges_tombstone_no_commit",
        composing_wqkh && !text()[expected.len()..].contains("你中"),
        "text={:?} expect_prefix={expected:?}",
        text()
    );
    d.type_spec("\\e");
    pump_for(120);
    check!("f_esc_cancels_raw", text() == expected, "text={:?}", text());

    // ---- G) 重启保留：全新子进程 C 输入 vbkh␠wqkh\e → 仅「好中」上屏 ----
    let child_c = spawn_helper("vbkh wqkh\\e", "好中", None);
    check!(
        "g_restart_child_retains_word_and_tombstone",
        child_c.is_ok(),
        "result={:?}",
        child_c.as_ref().err()
    );

    // ---- H) 保存中强杀 writer 子进程：主文件不损坏，基线词/墓碑保留，可继续 flush ----
    let mut kill_info: Option<KillInfo> = None;
    let mut kill_err = String::new();
    for attempt in 0..5 {
        match writer_kill_once() {
            Ok(info) => {
                println!(
                    "t30.info kill attempt={attempt} mid_save={} line={:?} lines={}",
                    u8::from(info.mid_save),
                    info.flushing_line,
                    info.lines.len()
                );
                let mid = info.mid_save;
                if kill_info.is_none() || mid {
                    kill_info = Some(info);
                }
                if mid {
                    break;
                }
            }
            Err(e) => kill_err = e,
        }
    }
    let mid_save = kill_info.as_ref().is_some_and(|i| i.mid_save);
    check!(
        "h_killed_during_save",
        mid_save,
        "mid_save={mid_save} err={kill_err:?} lines={:?}",
        kill_info.as_ref().map(|i| i.lines.clone())
    );
    let files_after_kill = check_store_files(&dir);
    let after_kill = open_store(&dir).ok().map(|s| {
        (
            s.entry("好中", "vbkh").cloned(),
            s.entry("你中", "wqkh").cloned(),
            s.is_deleted("你中", "wqkh"),
            s.tombstone_count(),
            s.entry("保存标记", "pppp").cloned(),
            s.entry("你好", "wqvb").cloned(),
        )
    });
    check!(
        "h_main_files_valid_after_kill",
        files_after_kill.is_ok()
            && matches!(
                &after_kill,
                Some((Some(_), None, true, 1, Some(_), Some(_)))
            ),
        "files={:?} store={:?}",
        files_after_kill
            .as_ref()
            .map(|(_, n)| n)
            .map_err(|e| e.as_str()),
        after_kill.as_ref().map(|(hz, yz, del, t, mark, ni)| (
            hz.is_some(),
            yz.is_some(),
            *del,
            *t,
            mark.is_some(),
            ni.is_some()
        ))
    );
    // 崩溃后下一次 flush 仍成功（覆盖残留 tmp、快照 revision 追平日志）
    let recovery = (|| -> Result<(u64, u64), String> {
        let now = unix_now();
        let mut s = UserStore::open(&dir, now).map_err(|e| e.to_string())?;
        s.flush(now).map_err(|e| e.to_string())?;
        let meta =
            snapshot_meta(&dir).ok_or_else(|| "no snapshot after recovery flush".to_string())?;
        let mrev = meta_val(&meta, "user.revision")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        Ok((s.revision(), mrev))
    })();
    check!(
        "h_recovery_flush_succeeds",
        matches!(&recovery, Ok((rev, mrev)) if rev == mrev && *rev > 0)
            && check_store_files(&dir).is_ok(),
        "recovery={recovery:?} files={:?}",
        check_store_files(&dir).err()
    );

    // ---- I) 父宿主 Deactivate → 同步收尾 flush（快照 revision 追平日志） ----
    let hr = unsafe { tip.Deactivate() };
    pump_for(200);
    let after_deact = (|| -> Result<(u64, u64, bool, bool), String> {
        let (meta, _) = check_store_files(&dir)?;
        let mrev = meta_val(&meta, "user.revision")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let s = open_store(&dir)?;
        Ok((
            mrev,
            s.revision(),
            s.entry("好中", "vbkh").is_some(),
            s.is_deleted("你中", "wqkh"),
        ))
    })();
    check!(
        "i_deactivate_flush_sync",
        hr.is_ok()
            && matches!(&after_deact, Ok((mrev, rev, true, true)) if mrev == rev && *rev > 0),
        "hr={hr:?} after={after_deact:?}"
    );

    // ---- 清理：恢复前台/profile 与临时配置 ----
    if !fg_before.0.is_null() {
        let _ = unsafe { SetForegroundWindow(fg_before) };
        pump_for(120);
    }
    let _ = t27::deactivate_our_profile();
    pump_for(200);
    let _ = activate_profile(None);
    pump_for(150);
    if let Some(p) = &cfg_path {
        let _ = std::fs::remove_file(p);
    }

    println!(
        "t30.summary pass={pass} fail={fail} downs={} eaten={} mismatches={}",
        d.downs, d.eaten, d.mismatches
    );
    println!("RESULT={}", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 {
        0
    } else {
        1
    }
}
