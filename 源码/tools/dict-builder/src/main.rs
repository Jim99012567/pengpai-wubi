//! 字表/词表构建与校验工具，生成 ppwb / pppy。
//!
//! 已落地子命令：
//!   dict-builder check-wubi86 [--data-dir <dir>]                       （T1.2）
//!       校验 `data/wubi86/{roots,chars,jian1,jian2,jian3}.tsv`（校验逻辑在 `pp_core::wubi86`）。
//!       缺省数据目录：当前目录下的 `data/wubi86`（存在时），否则 `<仓库>/data/wubi86`。
//!   dict-builder query-wubi <code> [--limit <n>] [--max <n>] [--z-off]  （T1.3）
//!       用内嵌字表跑一次五笔查询并打印候选（人工核对/脚本差分用）；`--limit` 显示条数（默认 16），
//!       `--max` 引擎截断上限（默认 100），`--z-off` 关闭 Z 万能键。
//!   dict-builder build-ppwb [--data-dir <dir>] -o <out.ppwb>             （T1.4）
//!       由 `data/wubi86/*.tsv` 构建 `ppwb` 词库（chars 全码 flags=0 + jian1–3 flags=JIAN），
//!       先写 `<out>.tmp` 再原子替换；打印条目数/字符串池/build_id/CRC32C/文件字节数。
//!   dict-builder verify-ppwb <file.ppwb>                                  （T1.4）
//!       打开（mmap）并全量校验 `ppwb`，打印 Header/分段/meta 摘要；失败退出码 1。
//!   dict-builder sim-wubi --keys <spec> [--set section.key=value ...] [--quiet]  （T1.5）
//!       用 `pp_core::state_machine::step` 回放键串（`\c` 左 Ctrl 单按、`\s`/`\S` Shift 单按、
//!       `\n` 回车、`\e` Esc、`\b` 退格、`\t` Tab、`\u`/`\d` PgUp/PgDn、`\o` Ctrl+.、`\f` 失焦、
//!       `\m` 切中英、`\p` 切标点、`\w` 切全角；其余可打印字符为字面键，空格 = 空格键），
//!       逐步打印状态/输出；`--quiet` 只打印 `# text=` / `# steps=` 汇总（脚本差分用）。
//!   dict-builder check-pinyin [--data-dir <dir>]                           （T1.6）
//!       校验 `data/pinyin/{syllables,pinyin_chars,pinyin_words}.tsv`（解析+校验在 `pp_core::pinyin`）
//!       + GB2312 汉字 6,763 覆盖检查（encoding_rs GBK 解码生成汉字集）+ 统计。
//!   dict-builder build-pppy [--data-dir <dir>] -o <out.pppy>             （T1.7）
//!       由 `data/pinyin/*.tsv` 构建 `pppy` 拼音词库（词表 → 全拼键 kind=1 + 简拼键 kind=2，
//!       单字表 → 单字音节键 kind=3），先写 `<out>.tmp` 再原子替换；打印统计。
//!   dict-builder verify-pppy <file.pppy>                                  （T1.7）
//!       打开（mmap）并全量校验 `pppy`，打印 Header/分段/meta 摘要；失败退出码 1。
//!   dict-builder query-pppy --dict <file.pppy> <full|initial|single> <key> [--prefix] [--limit <n>]  （T1.7）
//!       对已构建 `pppy` 做精确/前缀查询并打印候选（人工核对/脚本差分用；默认 limit=10）。
//!   dict-builder sim-mixed --keys <spec> [--set section.key=value ...] [--quiet] [--dict <file.pppy>]  （T1.8）
//!       混输状态机回放（`step_with_dicts` + 拼音词典）：`--dict` 指定 pppy（缺省用 `data/pinyin` 现场
//!       构建）；键串转义同 `sim-wubi`；输出同 `sim-wubi`（`# text=` / `# steps=`，供脚本差分）。
//!   dict-builder user-sim --dir <dir> --spec <file> [--quiet]                 （T1.9）
//!       用户词库剧本回放（`UserStore`）：UTF-8 文本每行一条命令（`#` 注释）——
//!       `now <t>` / `learn <text> <code|-> <pinyin|-> <flags> [now]` /
//!       `upsert <text> <code|-> <pinyin|-> <weight> <flags> [now]` /
//!       `delete <text> <code|-> [now]` / `flush [now]` / `refresh` / `dump`；
//!       flags/weight 支持十进制或 0x 十六进制；`dump` 打印 active/墓碑词条；多进程/崩溃场景由
//!       多次调用同一 `--dir` 或外部改写文件模拟。
//!   dict-builder engine-sim --dir <dir> --spec <file> [--dict <file.pppy>] [--quiet]  （T1.11）
//!       引擎（`Engine`）剧本回放：真实五笔字表 + 拼音词典（`--dict` 指定 pppy，缺省现场构建）+
//!       用户词库目录。剧本 UTF-8 每行一条：`now <t>` / `advance <n>` / `keys <键串>`（转义同
//!       `sim-wubi`，行尾空格有效）/ `chinese on|off` / `delete <text> <code|->` / `flush [t]` /
//!       `set section.key=value` / `dump`；`dump` 打印引擎状态、自上次 dump 起的效果与用户词库。
//!   dict-builder audit-visibility [--dict <pppy>] [--data-dir <dir>] [--pages <n>] [--page-size <n>]
//!       [--top <n>] [--word-top <n>] [--wubi-top <n>] [--word-keys <n>] [--wubi-codes <n>] [--auto-codes <n>]
//!       [--kind all|pinyin-single|pinyin-words|wubi-short|wubi-all|mixed|pinyin-initial|pinyin-prefix|auto-commit]...
//!       [--profile all|clean|synthetic-user|recent|config]... [--quick|--full] [--baseline <json>] [--json <report.json>]
//!       进程内全量候选可见性审计（M1）：复用产品 query_candidates/query_mixed/WubiIndex/PinyinLookup；
//!       输出确定性 JSON（按 kind/profile/input/text 稳定排序）+ 终端摘要；基线未登记发现或 stale → 退出码 1；
//!       仅开发工具，不进 DLL/安装包；不读取真实用户词库/recent（合成夹具）。
//!
//! 退出码：0 = 通过；1 = 校验/读文件/构建失败；2 = 用法错误。

mod audit;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pp_core::{
    step, step_with_dicts, vk, Config, Engine, EngineEffect, InputEvent, KeyEvent, ModifierKey,
    Modifiers, NoBoost, PinyinChars, PinyinLookup, PinyinWords, QueryOptions, State, SyllableTable,
    Wubi86Tables, WubiIndex,
};
use pp_dict::{
    PppyBuildStats, PppyBuilder, PppyBuilt, PppyDict, PpwbBuildStats, PpwbBuilder, PpwbBuilt,
    PpwbDict, UserStore, ENTRY_FLAG_CHAR, ENTRY_FLAG_JIAN, ENTRY_FLAG_WORD, KIND_FULL,
    KIND_INITIAL, KIND_SINGLE, PREFIX_MAX_KEYS,
};

#[derive(Debug, PartialEq, Eq)]
enum Cmd {
    CheckWubi86 {
        data_dir: PathBuf,
    },
    QueryWubi {
        code: String,
        limit: usize,
        max: usize,
        z_off: bool,
    },
    BuildPpwb {
        data_dir: PathBuf,
        out: PathBuf,
    },
    VerifyPpwb {
        path: PathBuf,
    },
    SimWubi {
        keys: String,
        sets: Vec<String>,
        quiet: bool,
    },
    SimMixed {
        keys: String,
        sets: Vec<String>,
        quiet: bool,
        dict: Option<PathBuf>,
    },
    UserSim {
        dir: PathBuf,
        spec: PathBuf,
        quiet: bool,
    },
    EngineSim {
        dir: PathBuf,
        spec: PathBuf,
        dict: Option<PathBuf>,
        quiet: bool,
    },
    CheckPinyin {
        data_dir: PathBuf,
    },
    BuildPppy {
        data_dir: PathBuf,
        out: PathBuf,
    },
    VerifyPppy {
        path: PathBuf,
    },
    QueryPppy {
        dict: PathBuf,
        kind: u16,
        prefix: bool,
        limit: usize,
        key: String,
    },
    AuditVisibility(audit::AuditOptions),
    Help,
}

fn usage() -> &'static str {
    "用法:\n  dict-builder check-wubi86 [--data-dir <dir>]\n  dict-builder query-wubi <code> [--limit <n>] [--max <n>] [--z-off]\n  dict-builder build-ppwb [--data-dir <dir>] -o <out.ppwb>\n  dict-builder verify-ppwb <file.ppwb>\n  dict-builder sim-wubi --keys <spec> [--set section.key=value ...] [--quiet]\n  dict-builder check-pinyin [--data-dir <dir>]\n  dict-builder build-pppy [--data-dir <dir>] -o <out.pppy>\n  dict-builder verify-pppy <file.pppy>\n  dict-builder query-pppy --dict <file.pppy> <full|initial|single> <key> [--prefix] [--limit <n>]\n  dict-builder sim-mixed --keys <spec> [--set section.key=value ...] [--quiet] [--dict <file.pppy>]\n  dict-builder user-sim --dir <dir> --spec <file> [--quiet]\n  dict-builder engine-sim --dir <dir> --spec <file> [--dict <file.pppy>] [--quiet]\n  dict-builder audit-visibility [--dict <pppy>] [--data-dir <dir>] [--quick|--full] [--kind <k>] [--profile <p>] [--baseline <json>] [--json <report.json>]\n"
}

fn parse_cli(args: &[String]) -> Result<Cmd, String> {
    let Some(first) = args.first() else {
        return Err("缺少子命令".to_string());
    };
    match first.as_str() {
        "-h" | "--help" | "help" => Ok(Cmd::Help),
        "check-wubi86" => {
            let default_dir = default_wubi86_dir();
            let mut data_dir: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--data-dir" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--data-dir 缺少参数".to_string());
                        };
                        data_dir = Some(PathBuf::from(v));
                        i += 2;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            Ok(Cmd::CheckWubi86 {
                data_dir: data_dir.unwrap_or(default_dir),
            })
        }
        "query-wubi" => {
            let mut code: Option<String> = None;
            let mut limit = 16usize;
            let mut max = pp_core::DEFAULT_MAX_CANDIDATES;
            let mut z_off = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--limit" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--limit 缺少参数".to_string());
                        };
                        limit = v
                            .parse::<usize>()
                            .map_err(|_| format!("--limit 不是非负整数: {v}"))?;
                        i += 2;
                    }
                    "--max" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--max 缺少参数".to_string());
                        };
                        max = v
                            .parse::<usize>()
                            .map_err(|_| format!("--max 不是非负整数: {v}"))?;
                        i += 2;
                    }
                    "--z-off" => {
                        z_off = true;
                        i += 1;
                    }
                    other if other.starts_with("--") => {
                        return Err(format!("未知参数: {other}"));
                    }
                    other => {
                        if code.is_some() {
                            return Err(format!("多余的参数: {other}"));
                        }
                        code = Some(other.to_string());
                        i += 1;
                    }
                }
            }
            let Some(code) = code else {
                return Err("query-wubi 缺少 <code>".to_string());
            };
            Ok(Cmd::QueryWubi {
                code,
                limit,
                max,
                z_off,
            })
        }
        "build-ppwb" => {
            let default_dir = default_wubi86_dir();
            let mut data_dir: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--data-dir" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--data-dir 缺少参数".to_string());
                        };
                        data_dir = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "-o" | "--out" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("-o/--out 缺少参数".to_string());
                        };
                        out = Some(PathBuf::from(v));
                        i += 2;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            let Some(out) = out else {
                return Err("build-ppwb 缺少 -o <out.ppwb>".to_string());
            };
            Ok(Cmd::BuildPpwb {
                data_dir: data_dir.unwrap_or(default_dir),
                out,
            })
        }
        "verify-ppwb" => {
            let mut path: Option<PathBuf> = None;
            for a in &args[1..] {
                if a.starts_with("--") {
                    return Err(format!("未知参数: {a}"));
                }
                if path.is_some() {
                    return Err(format!("多余的参数: {a}"));
                }
                path = Some(PathBuf::from(a));
            }
            let Some(path) = path else {
                return Err("verify-ppwb 缺少 <file.ppwb>".to_string());
            };
            Ok(Cmd::VerifyPpwb { path })
        }
        "sim-wubi" => {
            let mut keys: Option<String> = None;
            let mut sets: Vec<String> = Vec::new();
            let mut quiet = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--keys" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--keys 缺少参数".to_string());
                        };
                        keys = Some(v.clone());
                        i += 2;
                    }
                    "--set" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--set 缺少参数".to_string());
                        };
                        sets.push(v.clone());
                        i += 2;
                    }
                    "--quiet" | "-q" => {
                        quiet = true;
                        i += 1;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            let Some(keys) = keys else {
                return Err("sim-wubi 缺少 --keys <spec>".to_string());
            };
            Ok(Cmd::SimWubi { keys, sets, quiet })
        }
        "sim-mixed" => {
            let mut keys: Option<String> = None;
            let mut sets: Vec<String> = Vec::new();
            let mut quiet = false;
            let mut dict: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--keys" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--keys 缺少参数".to_string());
                        };
                        keys = Some(v.clone());
                        i += 2;
                    }
                    "--set" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--set 缺少参数".to_string());
                        };
                        sets.push(v.clone());
                        i += 2;
                    }
                    "--dict" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--dict 缺少参数".to_string());
                        };
                        dict = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--quiet" | "-q" => {
                        quiet = true;
                        i += 1;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            let Some(keys) = keys else {
                return Err("sim-mixed 缺少 --keys <spec>".to_string());
            };
            Ok(Cmd::SimMixed {
                keys,
                sets,
                quiet,
                dict,
            })
        }
        "user-sim" => {
            let mut dir: Option<PathBuf> = None;
            let mut spec: Option<PathBuf> = None;
            let mut quiet = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--dir" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--dir 缺少参数".to_string());
                        };
                        dir = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--spec" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--spec 缺少参数".to_string());
                        };
                        spec = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--quiet" | "-q" => {
                        quiet = true;
                        i += 1;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            let Some(dir) = dir else {
                return Err("user-sim 缺少 --dir <dir>".to_string());
            };
            let Some(spec) = spec else {
                return Err("user-sim 缺少 --spec <file>".to_string());
            };
            Ok(Cmd::UserSim { dir, spec, quiet })
        }
        "engine-sim" => {
            let mut dir: Option<PathBuf> = None;
            let mut spec: Option<PathBuf> = None;
            let mut dict: Option<PathBuf> = None;
            let mut quiet = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--dir" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--dir 缺少参数".to_string());
                        };
                        dir = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--spec" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--spec 缺少参数".to_string());
                        };
                        spec = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--dict" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--dict 缺少参数".to_string());
                        };
                        dict = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--quiet" | "-q" => {
                        quiet = true;
                        i += 1;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            let Some(dir) = dir else {
                return Err("engine-sim 缺少 --dir <dir>".to_string());
            };
            let Some(spec) = spec else {
                return Err("engine-sim 缺少 --spec <file>".to_string());
            };
            Ok(Cmd::EngineSim {
                dir,
                spec,
                dict,
                quiet,
            })
        }
        "check-pinyin" => {
            let default_dir = default_pinyin_dir();
            let mut data_dir: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--data-dir" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--data-dir 缺少参数".to_string());
                        };
                        data_dir = Some(PathBuf::from(v));
                        i += 2;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            Ok(Cmd::CheckPinyin {
                data_dir: data_dir.unwrap_or(default_dir),
            })
        }
        "build-pppy" => {
            let default_dir = default_pinyin_dir();
            let mut data_dir: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--data-dir" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--data-dir 缺少参数".to_string());
                        };
                        data_dir = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "-o" | "--out" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("-o/--out 缺少参数".to_string());
                        };
                        out = Some(PathBuf::from(v));
                        i += 2;
                    }
                    other => return Err(format!("未知参数: {other}")),
                }
            }
            let Some(out) = out else {
                return Err("build-pppy 缺少 -o <out.pppy>".to_string());
            };
            Ok(Cmd::BuildPppy {
                data_dir: data_dir.unwrap_or(default_dir),
                out,
            })
        }
        "verify-pppy" => {
            let mut path: Option<PathBuf> = None;
            for a in &args[1..] {
                if a.starts_with("--") {
                    return Err(format!("未知参数: {a}"));
                }
                if path.is_some() {
                    return Err(format!("多余的参数: {a}"));
                }
                path = Some(PathBuf::from(a));
            }
            let Some(path) = path else {
                return Err("verify-pppy 缺少 <file.pppy>".to_string());
            };
            Ok(Cmd::VerifyPppy { path })
        }
        "query-pppy" => {
            let mut dict: Option<PathBuf> = None;
            let mut prefix = false;
            let mut limit = 10usize;
            let mut positional: Vec<String> = Vec::new();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--dict" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--dict 缺少参数".to_string());
                        };
                        dict = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--prefix" => {
                        prefix = true;
                        i += 1;
                    }
                    "--limit" => {
                        let Some(v) = args.get(i + 1) else {
                            return Err("--limit 缺少参数".to_string());
                        };
                        limit = v
                            .parse::<usize>()
                            .map_err(|_| format!("--limit 不是非负整数: {v}"))?;
                        i += 2;
                    }
                    other if other.starts_with("--") => {
                        return Err(format!("未知参数: {other}"));
                    }
                    other => {
                        positional.push(other.to_string());
                        i += 1;
                    }
                }
            }
            let Some(dict) = dict else {
                return Err("query-pppy 缺少 --dict <file.pppy>".to_string());
            };
            if positional.len() != 2 {
                return Err("query-pppy 需要 <full|initial|single> <key>".to_string());
            }
            let kind = match positional[0].as_str() {
                "full" | "1" => KIND_FULL,
                "initial" | "2" => KIND_INITIAL,
                "single" | "3" => KIND_SINGLE,
                other => return Err(format!("kind 须为 full|initial|single，实为 {other:?}")),
            };
            Ok(Cmd::QueryPppy {
                dict,
                kind,
                prefix,
                limit,
                key: positional[1].clone(),
            })
        }
        "audit-visibility" => audit::parse_args(&args[1..]).map(Cmd::AuditVisibility),
        other => Err(format!("未知子命令: {other}")),
    }
}

/// 解析 `sim-wubi` 键串（见文件头说明）。
fn parse_sim_events(spec: &str) -> Result<Vec<InputEvent>, String> {
    let mut out = Vec::new();
    let mut it = spec.chars();
    while let Some(c) = it.next() {
        match c {
            ' ' => out.push(InputEvent::Key(KeyEvent::key(vk::SPACE))),
            'a'..='z' | '0'..='9' => out.push(InputEvent::Key(KeyEvent::char(c))),
            '\\' => {
                let Some(e) = it.next() else {
                    return Err("键串以 \\ 结尾".to_string());
                };
                let ev = match e {
                    'n' => InputEvent::Key(KeyEvent::key(vk::RETURN)),
                    'e' => InputEvent::Key(KeyEvent::key(vk::ESCAPE)),
                    'b' => InputEvent::Key(KeyEvent::key(vk::BACK)),
                    't' => InputEvent::Key(KeyEvent::key(vk::TAB)),
                    'u' => InputEvent::Key(KeyEvent::key(vk::PRIOR)),
                    'd' => InputEvent::Key(KeyEvent::key(vk::NEXT)),
                    'c' => InputEvent::ModifierTap(ModifierKey::CtrlLeft),
                    'x' => InputEvent::ModifierTap(ModifierKey::CtrlRight),
                    's' => InputEvent::ModifierTap(ModifierKey::ShiftLeft),
                    'S' => InputEvent::ModifierTap(ModifierKey::ShiftRight),
                    'f' => InputEvent::FocusLost,
                    'o' => InputEvent::Key(KeyEvent::char('.').with_mods(Modifiers::CTRL)),
                    'p' => InputEvent::TogglePunct,
                    'm' => InputEvent::ToggleChinese,
                    'w' => InputEvent::ToggleFullWidth,
                    other => return Err(format!("不支持的转义: \\{other}")),
                };
                out.push(ev);
            }
            other if other.is_ascii_graphic() => {
                out.push(InputEvent::Key(KeyEvent::char(other)));
            }
            other => return Err(format!("不支持的键字符: {other:?}")),
        }
    }
    Ok(out)
}

fn fmt_sim_event(ev: &InputEvent) -> String {
    match ev {
        InputEvent::Key(k) => {
            let mut s = String::from("key(");
            if k.mods.ctrl {
                s.push_str("Ctrl+");
            }
            if k.mods.alt {
                s.push_str("Alt+");
            }
            if k.mods.shift {
                s.push_str("Shift+");
            }
            if let Some(ch) = k.ch {
                s.push_str(&format!("{ch}"));
            } else {
                let name = match k.vk {
                    vk::SPACE => "space",
                    vk::RETURN => "enter",
                    vk::ESCAPE => "esc",
                    vk::BACK => "back",
                    vk::TAB => "tab",
                    vk::PRIOR => "pgup",
                    vk::NEXT => "pgdn",
                    vk::LEFT => "left",
                    vk::RIGHT => "right",
                    _ => "vk?",
                };
                s.push_str(name);
            }
            s.push(')');
            s
        }
        InputEvent::ModifierTap(m) => format!(
            "tap({})",
            match m {
                ModifierKey::CtrlLeft => "ctrl_left",
                ModifierKey::CtrlRight => "ctrl_right",
                ModifierKey::ShiftLeft => "shift_left",
                ModifierKey::ShiftRight => "shift_right",
            }
        ),
        InputEvent::FocusLost => "focus_lost".to_string(),
        InputEvent::ToggleChinese => "toggle_chinese".to_string(),
        InputEvent::TogglePunct => "toggle_punct".to_string(),
        InputEvent::ToggleFullWidth => "toggle_full_width".to_string(),
        InputEvent::ToggleTraditional => "toggle_traditional".to_string(),
    }
}

/// 回放 `sim-wubi`：应用 `--set` 覆盖配置 → 逐步 `step()`（纯五笔）→ 打印每步与汇总。
fn format_sim_wubi(keys: &str, sets: &[String], quiet: bool) -> Result<String, String> {
    format_sim_replay("sim-wubi", keys, sets, quiet, None)
}

/// 回放 `sim-mixed`：构建/打开拼音词典 → 逐步 `step_with_dicts(..., Some(pinyin))`（混输）。
fn format_sim_mixed(
    keys: &str,
    sets: &[String],
    quiet: bool,
    dict: Option<&Path>,
) -> Result<String, String> {
    let dict = match dict {
        Some(path) => PppyDict::open(path).map_err(|e| format!("{}: {e}", path.display()))?,
        None => {
            let (_syll, chars, words) =
                load_pinyin_tables(&default_pinyin_dir()).map_err(|issues| issues.join("; "))?;
            let built =
                build_pinyin_pppy(&chars, &words).map_err(|e| format!("构建 pppy 失败: {e}"))?;
            PppyDict::from_vec(built.bytes).map_err(|e| format!("现场 pppy 校验失败: {e}"))?
        }
    };
    format_sim_replay("sim-mixed", keys, sets, quiet, Some(&dict))
}

// ---------------------------------------------------------------------------
// user-sim（T1.9）：用户词库剧本回放
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum UserOp {
    Now(u64),
    Learn {
        text: String,
        code: Option<String>,
        pinyin: Option<String>,
        flags: u16,
        now: Option<u64>,
    },
    Upsert {
        text: String,
        code: Option<String>,
        pinyin: Option<String>,
        weight: u32,
        flags: u16,
        now: Option<u64>,
    },
    Delete {
        text: String,
        code: Option<String>,
        now: Option<u64>,
    },
    Flush(Option<u64>),
    Refresh,
    Dump,
}

fn parse_opt_field(s: &str) -> Option<String> {
    if s == "-" {
        None
    } else {
        Some(s.to_string())
    }
}

fn parse_user_num<T: std::str::FromStr>(s: &str, what: &str) -> Result<T, String> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let v = u64::from_str_radix(hex, 16)
            .map_err(|_| format!("{what} 不是合法十六进制整数: {s}"))?;
        v.to_string()
            .parse::<T>()
            .map_err(|_| format!("{what} 超出范围: {s}"))
    } else {
        s.parse::<T>()
            .map_err(|_| format!("{what} 不是合法整数: {s}"))
    }
}

fn parse_now_opt(s: Option<&str>) -> Result<Option<u64>, String> {
    match s {
        Some(t) => Ok(Some(parse_user_num::<u64>(t, "now")?)),
        None => Ok(None),
    }
}

/// 解析 `user-sim` 剧本（UTF-8，容忍 BOM/CRLF；`#` 起为注释）。
fn parse_user_sim_spec(text: &str) -> Result<Vec<UserOp>, String> {
    let mut ops = Vec::new();
    for (lineno, raw) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let at = |msg: String| format!("第 {} 行: {msg}", lineno + 1);
        let op = match parts[0] {
            "now" => {
                if parts.len() != 2 {
                    return Err(at("now 需要 1 个参数".to_string()));
                }
                UserOp::Now(parse_user_num::<u64>(parts[1], "now").map_err(&at)?)
            }
            "learn" => {
                if !(5..=6).contains(&parts.len()) {
                    return Err(at(
                        "learn 需要 <text> <code|-> <pinyin|-> <flags> [now]".to_string()
                    ));
                }
                UserOp::Learn {
                    text: parts[1].to_string(),
                    code: parse_opt_field(parts[2]),
                    pinyin: parse_opt_field(parts[3]),
                    flags: parse_user_num::<u16>(parts[4], "flags").map_err(&at)?,
                    now: parse_now_opt(parts.get(5).copied()).map_err(&at)?,
                }
            }
            "upsert" => {
                if !(6..=7).contains(&parts.len()) {
                    return Err(at(
                        "upsert 需要 <text> <code|-> <pinyin|-> <weight> <flags> [now]".to_string(),
                    ));
                }
                UserOp::Upsert {
                    text: parts[1].to_string(),
                    code: parse_opt_field(parts[2]),
                    pinyin: parse_opt_field(parts[3]),
                    weight: parse_user_num::<u32>(parts[4], "weight").map_err(&at)?,
                    flags: parse_user_num::<u16>(parts[5], "flags").map_err(&at)?,
                    now: parse_now_opt(parts.get(6).copied()).map_err(&at)?,
                }
            }
            "delete" => {
                if !(3..=4).contains(&parts.len()) {
                    return Err(at("delete 需要 <text> <code|-> [now]".to_string()));
                }
                UserOp::Delete {
                    text: parts[1].to_string(),
                    code: parse_opt_field(parts[2]),
                    now: parse_now_opt(parts.get(3).copied()).map_err(&at)?,
                }
            }
            "flush" => {
                if parts.len() > 2 {
                    return Err(at("flush 至多 1 个参数 [now]".to_string()));
                }
                UserOp::Flush(parse_now_opt(parts.get(1).copied()).map_err(&at)?)
            }
            "refresh" => {
                if parts.len() != 1 {
                    return Err(at("refresh 不需要参数".to_string()));
                }
                UserOp::Refresh
            }
            "dump" => {
                if parts.len() != 1 {
                    return Err(at("dump 不需要参数".to_string()));
                }
                UserOp::Dump
            }
            other => return Err(at(format!("未知命令: {other}"))),
        };
        ops.push(op);
    }
    Ok(ops)
}

fn write_user_dump(store: &UserStore, out: &mut String) {
    let _ = writeln!(
        out,
        "state active={} tombstones={} revision={} pending={} last_flush={}",
        store.len(),
        store.tombstone_count(),
        store.revision(),
        store.pending_ops(),
        store.last_flush_at()
    );
    let dash = |s: &str| -> String {
        if s.is_empty() {
            "-".to_string()
        } else {
            s.to_string()
        }
    };
    for e in store.entries() {
        let seq = store.slot_seq(&e.text, &e.wubi_code).unwrap_or(0);
        let _ = writeln!(
            out,
            "entry\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            e.text,
            dash(&e.wubi_code),
            dash(&e.pinyin_key),
            e.weight,
            e.flags,
            e.updated_at,
            seq
        );
    }
    for e in store.tombstones() {
        let seq = store.slot_seq(&e.text, &e.wubi_code).unwrap_or(0);
        let _ = writeln!(
            out,
            "tombstone\t{}\t{}\t{}\t{}",
            e.text,
            dash(&e.wubi_code),
            e.updated_at,
            seq
        );
    }
}

/// 回放 `user-sim` 剧本：打开/创建用户目录 → 依次执行命令 → 输出 `>` 回显、`dump` 段与汇总行。
fn format_user_sim(dir: &Path, spec: &Path, quiet: bool) -> Result<String, String> {
    const DEFAULT_NOW: u64 = 1_800_000_000;
    let text = std::fs::read_to_string(spec)
        .map_err(|e| format!("读取剧本 {} 失败: {e}", spec.display()))?;
    let ops = parse_user_sim_spec(&text)?;
    let open_now = match ops.first() {
        Some(UserOp::Now(t)) => *t,
        _ => DEFAULT_NOW,
    };
    let mut store = UserStore::open(dir, open_now).map_err(|e| format!("打开用户词库失败: {e}"))?;
    let mut clock = open_now;
    let mut out = String::new();
    for op in &ops {
        match op {
            UserOp::Now(t) => {
                clock = *t;
                if !quiet {
                    let _ = writeln!(out, "> now {t}");
                }
            }
            UserOp::Learn {
                text,
                code,
                pinyin,
                flags,
                now,
            } => {
                let t = now.unwrap_or(clock);
                let e = store
                    .learn_selection(text, code.as_deref(), pinyin.as_deref(), *flags, t)
                    .map_err(|e| format!("learn {text} 失败: {e}"))?;
                if !quiet {
                    let seq = store
                        .slot_seq(text, code.as_deref().unwrap_or(""))
                        .unwrap_or(0);
                    let _ = writeln!(
                        out,
                        "> learn {text} code={} pinyin={} flags={} weight={} seq={}",
                        code.as_deref().unwrap_or("-"),
                        pinyin.as_deref().unwrap_or("-"),
                        e.flags,
                        e.weight,
                        seq
                    );
                }
            }
            UserOp::Upsert {
                text,
                code,
                pinyin,
                weight,
                flags,
                now,
            } => {
                let t = now.unwrap_or(clock);
                let e = store
                    .upsert_word(text, code.as_deref(), pinyin.as_deref(), *weight, *flags, t)
                    .map_err(|e| format!("upsert {text} 失败: {e}"))?;
                if !quiet {
                    let seq = store
                        .slot_seq(text, code.as_deref().unwrap_or(""))
                        .unwrap_or(0);
                    let _ = writeln!(
                        out,
                        "> upsert {text} code={} pinyin={} weight={} flags={} seq={}",
                        code.as_deref().unwrap_or("-"),
                        pinyin.as_deref().unwrap_or("-"),
                        e.weight,
                        e.flags,
                        seq
                    );
                }
            }
            UserOp::Delete { text, code, now } => {
                let t = now.unwrap_or(clock);
                let removed = store
                    .delete_entry(text, code.as_deref(), t)
                    .map_err(|e| format!("delete {text} 失败: {e}"))?;
                if !quiet {
                    let seq = store
                        .slot_seq(text, code.as_deref().unwrap_or(""))
                        .unwrap_or(0);
                    let _ = writeln!(
                        out,
                        "> delete {text} code={} removed_active={removed} seq={seq}",
                        code.as_deref().unwrap_or("-")
                    );
                }
            }
            UserOp::Flush(now) => {
                let t = now.unwrap_or(clock);
                store.flush(t).map_err(|e| format!("flush 失败: {e}"))?;
                if !quiet {
                    let _ = writeln!(
                        out,
                        "> flush now={t} revision={} pending={}",
                        store.revision(),
                        store.pending_ops()
                    );
                }
            }
            UserOp::Refresh => {
                let changed = store
                    .refresh_if_changed()
                    .map_err(|e| format!("refresh 失败: {e}"))?;
                if !quiet {
                    let _ = writeln!(
                        out,
                        "> refresh changed={changed} active={} revision={}",
                        store.len(),
                        store.revision()
                    );
                }
            }
            UserOp::Dump => write_user_dump(&store, &mut out),
        }
    }
    let _ = writeln!(
        out,
        "[ok] user-sim ops={} active={} tombstones={} revision={} pending={} last_flush={}",
        ops.len(),
        store.len(),
        store.tombstone_count(),
        store.revision(),
        store.pending_ops(),
        store.last_flush_at()
    );
    Ok(out)
}

// ---------------------------------------------------------------------------
// engine-sim（T1.11）：Engine 剧本回放
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum EngineCmd {
    Now(u64),
    Advance(u64),
    Keys(String),
    Chinese(bool),
    Delete { text: String, code: Option<String> },
    Flush(Option<u64>),
    Set(String, String),
    Dump,
}

/// 解析 `engine-sim` 剧本（UTF-8，容忍 BOM/CRLF；整行 `#` 注释；`keys` 行保留行尾空格）。
fn parse_engine_sim_spec(text: &str) -> Result<Vec<EngineCmd>, String> {
    let mut cmds = Vec::new();
    for (lineno, raw) in text.trim_start_matches('\u{feff}').split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let ltrim = line.trim_start();
        if ltrim.is_empty() || ltrim.starts_with('#') {
            continue;
        }
        let at = |msg: String| format!("第 {} 行: {msg}", lineno + 1);
        let (cmd, rest) = match ltrim.find(|c: char| c.is_ascii_whitespace()) {
            Some(idx) => (&ltrim[..idx], &ltrim[idx + 1..]),
            None => (ltrim, ""),
        };
        let cmd = match cmd {
            "now" => {
                let t = rest.trim();
                EngineCmd::Now(
                    t.parse::<u64>()
                        .map_err(|_| at(format!("now 参数非法: {t:?}")))?,
                )
            }
            "advance" => {
                let t = rest.trim();
                EngineCmd::Advance(
                    t.parse::<u64>()
                        .map_err(|_| at(format!("advance 参数非法: {t:?}")))?,
                )
            }
            "keys" => EngineCmd::Keys(rest.to_string()),
            "chinese" => match rest.trim() {
                "on" => EngineCmd::Chinese(true),
                "off" => EngineCmd::Chinese(false),
                other => return Err(at(format!("chinese 需要 on|off: {other:?}"))),
            },
            "delete" => {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() != 2 {
                    return Err(at("delete 需要 <text> <code|->".to_string()));
                }
                EngineCmd::Delete {
                    text: parts[0].to_string(),
                    code: parse_opt_field(parts[1]),
                }
            }
            "flush" => {
                let t = rest.trim();
                if t.is_empty() {
                    EngineCmd::Flush(None)
                } else {
                    EngineCmd::Flush(Some(
                        t.parse::<u64>()
                            .map_err(|_| at(format!("flush 参数非法: {t:?}")))?,
                    ))
                }
            }
            "set" => {
                let t = rest.trim();
                let Some((k, v)) = t.split_once('=') else {
                    return Err(at("set 需要 section.key=value".to_string()));
                };
                if k.trim().is_empty() || v.trim().is_empty() {
                    return Err(at("set 需要 section.key=value".to_string()));
                }
                EngineCmd::Set(k.trim().to_string(), v.trim().to_string())
            }
            "dump" => {
                if !rest.trim().is_empty() {
                    return Err(at("dump 不需要参数".to_string()));
                }
                EngineCmd::Dump
            }
            other => return Err(at(format!("未知命令: {other}"))),
        };
        cmds.push(cmd);
    }
    Ok(cmds)
}

/// 效果行（制表符分隔，供 dump 与脚本解析）。
fn fmt_engine_effect_tsv(ef: &EngineEffect) -> String {
    match ef {
        EngineEffect::Learned(r) => format!(
            "learned\t{}\t{}\t{}\t{}\t{}",
            r.text,
            r.wubi_code.as_deref().unwrap_or("-"),
            r.pinyin_key.as_deref().unwrap_or("-"),
            r.from_pinyin as u8,
            r.now
        ),
        EngineEffect::AutoPhrase { request, written } => {
            let py = if request.pinyin_key.is_empty() {
                "-"
            } else {
                request.pinyin_key.as_str()
            };
            format!(
                "auto_phrase\t{}\t{}\t{}\t{}\t{}\t{}",
                request.text, request.wubi_code, py, request.weight, request.now, *written as u8
            )
        }
    }
}

/// 回放 `engine-sim` 剧本：真实五笔索引 + 拼音词典（可选）+ 用户词库目录 + `Engine`。
fn format_engine_sim(
    dir: &Path,
    spec: &Path,
    dict: Option<&Path>,
    quiet: bool,
) -> Result<String, String> {
    const DEFAULT_NOW: u64 = 1_800_000_000;
    let text = std::fs::read_to_string(spec)
        .map_err(|e| format!("读取剧本 {} 失败: {e}", spec.display()))?;
    let cmds = parse_engine_sim_spec(&text)?;
    let open_now = cmds
        .iter()
        .find_map(|c| match c {
            EngineCmd::Now(t) => Some(*t),
            _ => None,
        })
        .unwrap_or(DEFAULT_NOW);
    let store = UserStore::open(dir, open_now).map_err(|e| format!("打开用户词库失败: {e}"))?;
    let pinyin_dict: Option<PppyDict> = match dict {
        Some(path) => Some(PppyDict::open(path).map_err(|e| format!("{}: {e}", path.display()))?),
        None => {
            let (_syll, chars, words) =
                load_pinyin_tables(&default_pinyin_dir()).map_err(|issues| issues.join("; "))?;
            let built =
                build_pinyin_pppy(&chars, &words).map_err(|e| format!("构建 pppy 失败: {e}"))?;
            Some(PppyDict::from_vec(built.bytes).map_err(|e| format!("现场 pppy 校验失败: {e}"))?)
        }
    };
    let pinyin_ref: Option<&dyn PinyinLookup> =
        pinyin_dict.as_ref().map(|d| d as &dyn PinyinLookup);
    let mut cfg = Config::default();
    let mut engine = Engine::new(cfg.clone(), WubiIndex::embedded(), pinyin_ref, store);
    let mut clock = open_now;
    let mut out = String::new();
    let mut all_text = String::new();
    let mut event_count = 0usize;
    let mut commit_count = 0usize;
    let mut beep_count = 0usize;
    let mut effects_log: Vec<EngineEffect> = Vec::new();
    for cmd in &cmds {
        match cmd {
            EngineCmd::Now(t) => {
                clock = *t;
                if !quiet {
                    let _ = writeln!(out, "> now {t}");
                }
            }
            EngineCmd::Advance(n) => {
                clock = clock.saturating_add(*n);
                if !quiet {
                    let _ = writeln!(out, "> advance {n} now={clock}");
                }
            }
            EngineCmd::Keys(keys) => {
                let events = parse_sim_events(keys)?;
                for ev in events {
                    let o = engine.process_event(&ev, clock);
                    event_count += 1;
                    if let Some(cm) = &o.commit {
                        all_text.push_str(&cm.text);
                        commit_count += 1;
                    }
                    if o.beep {
                        beep_count += 1;
                    }
                    if let Some(err) = engine.take_error() {
                        return Err(format!("词库写入失败: {err}"));
                    }
                    let new_effects = engine.take_effects();
                    effects_log.extend(new_effects.iter().cloned());
                    if !quiet {
                        let commit = match &o.commit {
                            Some(cm) => {
                                format!("{:?}(raw={:?},back={})", cm.text, cm.raw, cm.caret_back)
                            }
                            None => "-".to_string(),
                        };
                        let comp = match &o.composition {
                            Some(c) => format!("{:?}", c.text),
                            None => "-".to_string(),
                        };
                        let cands: Vec<String> = o
                            .candidates
                            .items
                            .iter()
                            .map(|c| format!("{}:{}", c.text, c.source.label()))
                            .collect();
                        let st = engine.state();
                        let _ = writeln!(
                            out,
                            "{event_count:>3} t={clock} {:<16} consumed={} beep={} commit={} comp={} cands=[{}] page={} total={} buf={:?} cn={} ap={:?}",
                            fmt_sim_event(&ev),
                            o.consumed as u8,
                            o.beep as u8,
                            commit,
                            comp,
                            cands.join(" "),
                            o.candidates.page,
                            o.candidates.total,
                            st.buffer,
                            st.chinese as u8,
                            engine.auto_phrase_tracker().current()
                        );
                        for ef in &new_effects {
                            let _ = writeln!(out, "    effect {}", fmt_engine_effect_tsv(ef));
                        }
                    }
                }
            }
            EngineCmd::Chinese(on) => {
                engine.state_mut().chinese = *on;
                if !quiet {
                    let _ = writeln!(out, "> chinese {}", if *on { "on" } else { "off" });
                }
            }
            EngineCmd::Delete { text, code } => {
                let removed = engine
                    .user_mut()
                    .delete_entry(text, code.as_deref(), clock)
                    .map_err(|e| format!("delete {text} 失败: {e}"))?;
                if !quiet {
                    let _ = writeln!(
                        out,
                        "> delete {text} code={} removed_active={removed}",
                        code.as_deref().unwrap_or("-")
                    );
                }
            }
            EngineCmd::Flush(t) => {
                let t = t.unwrap_or(clock);
                engine
                    .user_mut()
                    .flush(t)
                    .map_err(|e| format!("flush 失败: {e}"))?;
                if !quiet {
                    let _ = writeln!(
                        out,
                        "> flush now={t} revision={} pending={}",
                        engine.user().revision(),
                        engine.user().pending_ops()
                    );
                }
            }
            EngineCmd::Set(k, v) => {
                cfg.set_str(k, v)
                    .map_err(|e| format!("set {k}={v} 失败: {e}"))?;
                engine.set_config(cfg.clone());
                if !quiet {
                    let _ = writeln!(out, "> set {k}={v}");
                }
            }
            EngineCmd::Dump => {
                let st = engine.state();
                let _ = writeln!(
                    out,
                    "engine buf={:?} page={} cn={} cp={} fw={} tr={} ld={} ap={:?}",
                    st.buffer,
                    st.page,
                    st.chinese as u8,
                    st.chinese_punct as u8,
                    st.full_width as u8,
                    st.traditional as u8,
                    st.last_digit as u8,
                    engine.auto_phrase_tracker().current()
                );
                for ef in effects_log.drain(..) {
                    let _ = writeln!(out, "effect\t{}", fmt_engine_effect_tsv(&ef));
                }
                write_user_dump(engine.user(), &mut out);
            }
        }
    }
    let _ = writeln!(out, "# text={all_text}");
    let _ = writeln!(
        out,
        "# events={event_count} commits={commit_count} beeps={beep_count}"
    );
    let _ = writeln!(
        out,
        "[ok] engine-sim cmds={} keys={event_count} commits={commit_count} active={} tombstones={} revision={} pending={} last_flush={}",
        cmds.len(),
        engine.user().len(),
        engine.user().tombstone_count(),
        engine.user().revision(),
        engine.user().pending_ops(),
        engine.user().last_flush_at()
    );
    Ok(out)
}

/// 通用回放：`pinyin=None` 走 `step()` 纯五笔；`Some` 走 `step_with_dicts` 混输。
fn format_sim_replay(
    label: &str,
    keys: &str,
    sets: &[String],
    quiet: bool,
    pinyin: Option<&dyn PinyinLookup>,
) -> Result<String, String> {
    let mut cfg = Config::default();
    for s in sets {
        let Some((k, v)) = s.split_once('=') else {
            return Err(format!("--set 需要 key=value: {s}"));
        };
        cfg.set_str(k.trim(), v.trim())
            .map_err(|e| format!("--set {} 失败: {e}", k.trim()))?;
    }
    let events = parse_sim_events(keys)?;
    let mut st = State::new(&cfg);
    let mut out = String::new();
    let mut text = String::new();
    let mut commits = 0usize;
    if !quiet {
        let _ = writeln!(
            out,
            "# {label} keys={keys:?} start_cn={} sets={sets:?}",
            st.chinese as u8
        );
    }
    for (i, ev) in events.iter().enumerate() {
        let (nst, o) = if pinyin.is_some() {
            step_with_dicts(&st, ev, &cfg, WubiIndex::embedded(), &NoBoost, pinyin)
        } else {
            step(&st, ev, &cfg)
        };
        if let Some(cm) = &o.commit {
            text.push_str(&cm.text);
            commits += 1;
        }
        if !quiet {
            let commit = match &o.commit {
                Some(cm) => format!("{:?}(raw={:?},back={})", cm.text, cm.raw, cm.caret_back),
                None => "-".to_string(),
            };
            let comp = match &o.composition {
                Some(c) => format!("{:?}", c.text),
                None => "-".to_string(),
            };
            let cands: Vec<&str> = o.candidates.items.iter().map(|c| c.text.as_ref()).collect();
            let _ = writeln!(
                out,
                "{i:>2} {:<16} consumed={} beep={} commit={} comp={} cands=[{}] page={} size={} total={} prev={} next={} | buf={:?} page={} cn={} cp={} fw={} ld={}",
                fmt_sim_event(ev),
                o.consumed as u8,
                o.beep as u8,
                commit,
                comp,
                cands.join(" "),
                o.candidates.page,
                o.candidates.page_size,
                o.candidates.total,
                o.candidates.has_prev as u8,
                o.candidates.has_next as u8,
                nst.buffer,
                nst.page,
                nst.chinese as u8,
                nst.chinese_punct as u8,
                nst.full_width as u8,
                nst.last_digit as u8,
            );
        }
        st = nst;
    }
    let _ = writeln!(out, "# text={text}");
    let _ = writeln!(out, "# steps={} commits={commits}", events.len());
    Ok(out)
}

/// 跑一次五笔查询并格式化为多行文本（`#` 头两行 + 每候选一行，制表符分隔）。
fn format_query_wubi(code: &str, limit: usize, max: usize, z_off: bool) -> String {
    let opts = QueryOptions {
        z_wildcard: !z_off,
        max_candidates: max,
    };
    let r = WubiIndex::embedded().query(code, opts);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# code={} available={} shown={} truncated={} z_wildcards={} z_overflow={} invalid_input={} no_match={}",
        code,
        r.available,
        r.candidates.len(),
        r.truncated,
        r.z_wildcards,
        r.z_overflow,
        r.invalid_input,
        r.is_no_match(),
    );
    let _ = writeln!(out, "# idx\tsource\ttext\tcode\tweight");
    for (i, c) in r.candidates.iter().take(limit).enumerate() {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            i + 1,
            c.source.label(),
            c.text,
            c.wubi_code.as_deref().unwrap_or(""),
            c.weight
        );
    }
    out
}

fn default_wubi86_dir() -> PathBuf {
    let cwd = PathBuf::from("data/wubi86");
    if cwd.is_dir() {
        cwd
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/wubi86")
    }
}

fn default_pinyin_dir() -> PathBuf {
    let cwd = PathBuf::from("data/pinyin");
    if cwd.is_dir() {
        cwd
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/pinyin")
    }
}

/// 读取并校验一套 `data/pinyin` 三表（解析/校验逻辑在 `pp_core::pinyin`）。
fn load_pinyin_tables(
    dir: &Path,
) -> Result<(SyllableTable, PinyinChars, PinyinWords), Vec<String>> {
    let syll_txt = read_tsv(dir, pp_core::SYLLABLES_FILE)?;
    let chars_txt = read_tsv(dir, pp_core::PINYIN_CHARS_FILE)?;
    let words_txt = read_tsv(dir, pp_core::PINYIN_WORDS_FILE)?;
    let mut issues: Vec<String> = Vec::new();
    let syll = match SyllableTable::parse(&read_strip_bom(syll_txt)) {
        Ok(t) => t,
        Err(e) => {
            issues.extend(e);
            SyllableTable::default()
        }
    };
    let chars = match PinyinChars::parse(&read_strip_bom(chars_txt)) {
        Ok(t) => t,
        Err(e) => {
            issues.extend(e);
            PinyinChars::default()
        }
    };
    let words = match PinyinWords::parse(&read_strip_bom(words_txt)) {
        Ok(t) => t,
        Err(e) => {
            issues.extend(e);
            PinyinWords::default()
        }
    };
    if let Err(e) = syll.validate() {
        issues.extend(e);
    }
    if let Err(e) = chars.validate(&syll) {
        issues.extend(e);
    }
    if let Err(e) = words.validate(&syll) {
        issues.extend(e);
    }
    if issues.is_empty() {
        Ok((syll, chars, words))
    } else {
        Err(issues)
    }
}

/// GB2312 汉字集（一级 0xB0A1–0xD7F9 + 二级 0xD8A1–0xF7FE，共 6,763 字；GBK 解码两字节码位）。
fn gb2312_hanzi() -> Vec<char> {
    let mut out = Vec::new();
    for b1 in 0xB0u8..=0xF7 {
        for b2 in 0xA1u8..=0xFE {
            let bytes = [b1, b2];
            let (cow, _, had_err) = encoding_rs::GBK.decode(&bytes);
            if had_err {
                continue;
            }
            let mut it = cow.chars();
            if let (Some(c), None) = (it.next(), it.next()) {
                if ('\u{4E00}'..='\u{9FFF}').contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// `check-pinyin`：校验三表 + GB2312 覆盖 + 统计输出。
fn format_check_pinyin(dir: &Path) -> Result<String, Vec<String>> {
    let (syll, chars, words) = load_pinyin_tables(dir)?;
    let ss = syll.validate()?;
    let cs = chars.validate(&syll)?;
    let ws = words.validate(&syll)?;
    let aliases: Vec<String> = syll.aliases().map(|(a, b)| format!("{a}→{b}")).collect();
    let hanzi = gb2312_hanzi();
    let missing: Vec<char> = hanzi
        .iter()
        .copied()
        .filter(|&ch| chars.primary(ch).is_none())
        .collect();
    if !missing.is_empty() {
        let s: String = missing.iter().collect();
        return Err(vec![format!(
            "GB2312 缺失 {} 字（应 0）: {s}",
            missing.len()
        )]);
    }
    let mut out = String::new();
    let _ = writeln!(out, "check-pinyin: {}", dir.display());
    let _ = writeln!(
        out,
        "[ok] syllables={}（别名 {}：{}）",
        ss.syllables,
        ss.aliases,
        aliases.join(" ")
    );
    let _ = writeln!(
        out,
        "[ok] chars={}（行 {}，多音字 {}，最大读音 {}，权重0行 {}，最大权重 {}）",
        cs.chars, cs.rows, cs.polyphone_chars, cs.max_readings, cs.zero_weight_rows, cs.max_weight
    );
    let _ = writeln!(
        out,
        "[ok] words={}（去重词 {}，多音词 {}；2字 {}/3字 {}/4字 {}；最大词长 {}；最多音节 {}；权重 {}..{}）",
        ws.rows, ws.unique_words, ws.multi_reading_words, ws.len2, ws.len3, ws.len4,
        ws.max_word_len, ws.max_syllables, ws.min_weight, ws.max_weight
    );
    let _ = writeln!(
        out,
        "[ok] GB2312 汉字覆盖 {}/{}",
        hanzi.len() - missing.len(),
        hanzi.len()
    );
    let _ = writeln!(out, "[ok] 校验通过");
    Ok(out)
}

fn read_tsv(dir: &Path, name: &str) -> Result<String, Vec<String>> {
    let p = dir.join(name);
    std::fs::read_to_string(&p).map_err(|e| vec![format!("读取 {} 失败: {e}", p.display())])
}

fn read_strip_bom(s: String) -> String {
    match s.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => s,
    }
}

/// 读取并校验一套 `data/wubi86` 字表，返回解析后的表。
fn load_wubi86_tables(dir: &Path) -> Result<Wubi86Tables, Vec<String>> {
    let roots = read_tsv(dir, pp_core::ROOTS_FILE)?;
    let chars = read_tsv(dir, pp_core::CHARS_FILE)?;
    let jian1 = read_tsv(dir, pp_core::JIAN1_FILE)?;
    let jian2 = read_tsv(dir, pp_core::JIAN2_FILE)?;
    let jian3 = read_tsv(dir, pp_core::JIAN3_FILE)?;
    let tables = Wubi86Tables::parse(
        &read_strip_bom(roots),
        &read_strip_bom(chars),
        &read_strip_bom(jian1),
        &read_strip_bom(jian2),
        &read_strip_bom(jian3),
    )?;
    tables.validate()?;
    Ok(tables)
}

/// 读取并校验一套 `data/wubi86` 字表（返回统计）。
fn check_wubi86(dir: &Path) -> Result<pp_core::Wubi86Stats, Vec<String>> {
    let tables = load_wubi86_tables(dir)?;
    tables.validate()
}

/// 由 `data/wubi86` 五表构建内置 `ppwb`（chars 全码 flags=0；jian1–3 flags=JIAN）。
fn build_wubi86_ppwb(tables: &Wubi86Tables) -> Result<PpwbBuilt, pp_dict::BuildError> {
    let mut b = PpwbBuilder::new();
    b.set_meta(
        "source",
        "rime/rime-wubi wubi86.dict.yaml rev 3c3ae84 (v0.7)",
    )?;
    b.set_meta("source_license", "LGPL-3.0-only")?;
    b.set_meta(
        "built_by",
        concat!("dict-builder ", env!("CARGO_PKG_VERSION")),
    )?;
    b.set_meta(
        "notes",
        "wubi86 single chars (chars.tsv, flags=0) + jian1-3 (flags=JIAN); see data/LICENSES/rime-wubi.md",
    )?;
    let mut buf = [0u8; 4];
    for e in &tables.chars {
        let text: &str = e.ch.encode_utf8(&mut buf);
        b.add(&e.code, text, e.weight, 0)?;
    }
    for list in [&tables.jian1, &tables.jian2, &tables.jian3] {
        for e in list {
            let text: &str = e.ch.encode_utf8(&mut buf);
            b.add(&e.code, text, e.weight, ENTRY_FLAG_JIAN)?;
        }
    }
    b.build()
}

/// 由 `data/pinyin` 三表构建内置 `pppy`（词表 → 全拼键 kind=1 + 简拼键 kind=2；单字 → 单字音节键 kind=3）。
fn build_pinyin_pppy(
    chars: &PinyinChars,
    words: &PinyinWords,
) -> Result<PppyBuilt, pp_dict::PppyBuildError> {
    let mut b = PppyBuilder::new();
    b.set_meta(
        "source",
        "rime/rime-pinyin-simp pinyin_simp.dict.yaml rev 615f873 (v0.1) + mozillazg/pinyin-data pinyin.txt rev 5294a27 (v0.16.2)",
    )?;
    b.set_meta("source_license", "Apache-2.0 AND MIT")?;
    b.set_meta(
        "built_by",
        concat!("dict-builder ", env!("CARGO_PKG_VERSION")),
    )?;
    b.set_meta(
        "notes",
        "words -> full key (kind=1) + initial key (kind=2), chars -> single syllable (kind=3); see data/LICENSES/pinyin-simp.md,pinyin-data.md",
    )?;
    for row in &words.rows {
        b.add(
            KIND_FULL,
            &row.full_key(),
            &row.word,
            row.weight,
            ENTRY_FLAG_WORD,
        )?;
        b.add(
            KIND_INITIAL,
            &row.initial_key(),
            &row.word,
            row.weight,
            ENTRY_FLAG_WORD,
        )?;
    }
    let mut buf = [0u8; 4];
    for row in &chars.rows {
        let text: &str = row.ch.encode_utf8(&mut buf);
        b.add(KIND_SINGLE, &row.pinyin, text, row.weight, ENTRY_FLAG_CHAR)?;
    }
    b.build()
}

/// 原子写文件：先写 `<out>.tmp` 再 rename 替换（同目录，跨卷不适用）。
fn write_file_atomic(out: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
        }
    }
    let mut tmp = out.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes).map_err(|e| format!("写 {} 失败: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换 {} 失败: {e}", out.display()));
    }
    Ok(())
}

fn format_build_ppwb_report(out: &Path, stats: &PpwbBuildStats) -> String {
    format!(
        "[ok] build-ppwb: entries={} (merged_dup={}) unique_strings={} strings_bytes={} meta_bytes={} flags=0x{:X} build_id=0x{:016X} crc32c=0x{:08X} file_bytes={} -> {}\n",
        stats.entry_count,
        stats.duplicates_merged,
        stats.unique_strings,
        stats.strings_bytes,
        stats.meta_bytes,
        stats.header_flags,
        stats.build_id,
        stats.payload_crc32c,
        stats.file_bytes,
        out.display()
    )
}

fn format_verify_ppwb(path: &Path, d: &PpwbDict) -> String {
    let h = d.header();
    let mut out = String::new();
    let _ = writeln!(out, "ppwb: {}", path.display());
    let _ = writeln!(
        out,
        "version: {}.{} kind={} flags=0x{:X}",
        h.major, h.minor, h.kind, h.flags
    );
    let _ = writeln!(
        out,
        "entry_count: {} slot_count: {} starts: {} entries (off=0x{:X})",
        h.entry_count, h.slot_count, h.starts_count, h.starts_off
    );
    let _ = writeln!(
        out,
        "topk: {}x{} (off=0x{:X}) entries_off=0x{:X} strings_off=0x{:X} strings_bytes={} meta_off=0x{:X} meta_bytes={}",
        h.topk_rows, h.topk_k, h.topk_off, h.entries_off, h.strings_off, h.strings_bytes, h.meta_off, h.meta_bytes
    );
    let _ = writeln!(
        out,
        "build_id: 0x{:016X} payload_crc32c: 0x{:08X}",
        h.build_id, h.payload_crc32c
    );
    let _ = writeln!(out, "meta:");
    for line in d.meta().lines() {
        let _ = writeln!(out, "  {line}");
    }
    let _ = writeln!(out, "[ok] 校验通过");
    out
}

fn format_build_pppy_report(out: &Path, stats: &PppyBuildStats) -> String {
    format!(
        "[ok] build-pppy: entries={} keys={} (merged_dup={}) unique_strings={} strings_bytes={} keypool_bytes={} meta_bytes={} build_id=0x{:016X} crc32c=0x{:08X} file_bytes={} -> {}\n",
        stats.entry_count,
        stats.key_count,
        stats.duplicates_merged,
        stats.unique_strings,
        stats.strings_bytes,
        stats.keypool_bytes,
        stats.meta_bytes,
        stats.build_id,
        stats.payload_crc32c,
        stats.file_bytes,
        out.display()
    )
}

fn format_verify_pppy(path: &Path, d: &PppyDict) -> String {
    let h = d.header();
    let mut out = String::new();
    let _ = writeln!(out, "pppy: {}", path.display());
    let _ = writeln!(out, "version: {}.{}", h.major, h.minor);
    let _ = writeln!(
        out,
        "entry_count: {} key_count: {}",
        h.entry_count, h.key_count
    );
    let _ = writeln!(
        out,
        "keys_off=0x{:X} entries_off=0x{:X} keypool_off=0x{:X} keypool_bytes={} strings_off=0x{:X} strings_bytes={} meta_off=0x{:X} meta_bytes={}",
        h.keys_off,
        h.entries_off,
        h.keypool_off,
        h.keypool_bytes,
        h.strings_off,
        h.strings_bytes,
        h.meta_off,
        h.meta_bytes
    );
    let _ = writeln!(
        out,
        "build_id: 0x{:016X} payload_crc32c: 0x{:08X}",
        h.build_id, h.payload_crc32c
    );
    let _ = writeln!(out, "meta:");
    for line in d.meta().lines() {
        let _ = writeln!(out, "  {line}");
    }
    let _ = writeln!(out, "[ok] 校验通过");
    out
}

fn kind_keyword(kind: u16) -> &'static str {
    match kind {
        KIND_FULL => "full",
        KIND_INITIAL => "initial",
        KIND_SINGLE => "single",
        _ => "?",
    }
}

/// `query-pppy`：打印一次精确或前缀查询的命中（制表符分隔：序号 文本 权重 flags key entry）。
fn format_query_pppy(
    d: &PppyDict,
    kind: u16,
    key: &str,
    prefix: bool,
    limit: usize,
) -> Result<String, String> {
    let (keys, hits) = if prefix {
        let keys = d.prefix_keys(key, kind, PREFIX_MAX_KEYS).len();
        (keys, d.prefix_hits(key, kind, limit))
    } else {
        let keys = usize::from(d.find_key(key, kind).is_some());
        (keys, d.exact_hits(key, kind, limit))
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# query-pppy kind={}({kind}) prefix={prefix} key={key:?} keys={keys} hits={}",
        kind_keyword(kind),
        hits.len()
    );
    for (i, h) in hits.iter().enumerate() {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}",
            i + 1,
            h.text,
            h.weight,
            h.flags,
            h.key,
            h.entry_index
        );
    }
    Ok(out)
}

fn report_errors(issues: &[String]) -> ExitCode {
    eprintln!("[fail] 发现 {} 个问题:", issues.len());
    for m in issues {
        eprintln!("  - {m}");
    }
    ExitCode::from(1)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match parse_cli(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("错误: {e}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    match cmd {
        Cmd::Help => {
            println!("{}", usage());
            ExitCode::SUCCESS
        }
        Cmd::CheckWubi86 { data_dir } => {
            println!("check-wubi86: {}", data_dir.display());
            match check_wubi86(&data_dir) {
                Ok(s) => {
                    println!(
                        "[ok] roots={} chars={}（全码4位 {} / 3位 {}） jian1={} jian2={} jian3={}",
                        s.roots, s.chars, s.chars_full4, s.chars_full3, s.jian1, s.jian2, s.jian3
                    );
                    println!(
                        "[ok] 重码组={} 最大重码={} 权重0={} 最大权重={} 非BMP={}",
                        s.char_collision_codes,
                        s.max_collision,
                        s.zero_weight_chars,
                        s.max_weight,
                        s.non_bmp_chars
                    );
                    println!("[ok] 校验通过");
                    ExitCode::SUCCESS
                }
                Err(issues) => report_errors(&issues),
            }
        }
        Cmd::QueryWubi {
            code,
            limit,
            max,
            z_off,
        } => {
            print!("{}", format_query_wubi(&code, limit, max, z_off));
            ExitCode::SUCCESS
        }
        Cmd::BuildPpwb { data_dir, out } => {
            let tables = match load_wubi86_tables(&data_dir) {
                Ok(t) => t,
                Err(issues) => return report_errors(&issues),
            };
            match build_wubi86_ppwb(&tables) {
                Ok(built) => {
                    if let Err(e) = write_file_atomic(&out, &built.bytes) {
                        eprintln!("[fail] {e}");
                        return ExitCode::from(1);
                    }
                    print!("{}", format_build_ppwb_report(&out, &built.stats));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[fail] 构建 ppwb 失败: {e}");
                    ExitCode::from(1)
                }
            }
        }
        Cmd::VerifyPpwb { path } => match PpwbDict::open(&path) {
            Ok(d) => {
                print!("{}", format_verify_ppwb(&path, &d));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("[fail] {}: {e}", path.display());
                ExitCode::from(1)
            }
        },
        Cmd::CheckPinyin { data_dir } => match format_check_pinyin(&data_dir) {
            Ok(s) => {
                print!("{s}");
                ExitCode::SUCCESS
            }
            Err(issues) => report_errors(&issues),
        },
        Cmd::BuildPppy { data_dir, out } => {
            let (_syll, chars, words) = match load_pinyin_tables(&data_dir) {
                Ok(t) => t,
                Err(issues) => return report_errors(&issues),
            };
            match build_pinyin_pppy(&chars, &words) {
                Ok(built) => {
                    if let Err(e) = write_file_atomic(&out, &built.bytes) {
                        eprintln!("[fail] {e}");
                        return ExitCode::from(1);
                    }
                    print!("{}", format_build_pppy_report(&out, &built.stats));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[fail] 构建 pppy 失败: {e}");
                    ExitCode::from(1)
                }
            }
        }
        Cmd::VerifyPppy { path } => match PppyDict::open(&path) {
            Ok(d) => {
                print!("{}", format_verify_pppy(&path, &d));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("[fail] {}: {e}", path.display());
                ExitCode::from(1)
            }
        },
        Cmd::QueryPppy {
            dict,
            kind,
            prefix,
            limit,
            key,
        } => match PppyDict::open(&dict) {
            Ok(d) => match format_query_pppy(&d, kind, &key, prefix, limit) {
                Ok(s) => {
                    print!("{s}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("错误: {e}");
                    ExitCode::from(2)
                }
            },
            Err(e) => {
                eprintln!("[fail] {}: {e}", dict.display());
                ExitCode::from(1)
            }
        },
        Cmd::SimWubi { keys, sets, quiet } => match format_sim_wubi(&keys, &sets, quiet) {
            Ok(s) => {
                print!("{s}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("错误: {e}");
                ExitCode::from(2)
            }
        },
        Cmd::SimMixed {
            keys,
            sets,
            quiet,
            dict,
        } => match format_sim_mixed(&keys, &sets, quiet, dict.as_deref()) {
            Ok(s) => {
                print!("{s}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("错误: {e}");
                ExitCode::from(1)
            }
        },
        Cmd::UserSim { dir, spec, quiet } => match format_user_sim(&dir, &spec, quiet) {
            Ok(s) => {
                print!("{s}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("错误: {e}");
                ExitCode::from(1)
            }
        },
        Cmd::EngineSim {
            dir,
            spec,
            dict,
            quiet,
        } => match format_engine_sim(&dir, &spec, dict.as_deref(), quiet) {
            Ok(s) => {
                print!("{s}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("错误: {e}");
                ExitCode::from(1)
            }
        },
        Cmd::AuditVisibility(opts) => match audit::run(&opts) {
            Ok(run) => {
                if let Some(json_path) = &opts.json {
                    if let Some(parent) = json_path.parent() {
                        if !parent.as_os_str().is_empty() {
                            if let Err(e) = std::fs::create_dir_all(parent) {
                                eprintln!("[fail] 创建报告目录失败: {e}");
                                return ExitCode::from(1);
                            }
                        }
                    }
                    if let Err(e) = std::fs::write(json_path, &run.json) {
                        eprintln!("[fail] 写入报告 {} 失败: {e}", json_path.display());
                        return ExitCode::from(1);
                    }
                    print!("{}", run.summary);
                    println!("  json={}", json_path.display());
                } else {
                    print!("{}", run.json);
                }
                if run.passed {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            Err(e) => {
                eprintln!("错误: {e}");
                ExitCode::from(1)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn repo_wubi86_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/wubi86")
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "pp_dict_builder_{}_{}_{}",
                std::process::id(),
                tag,
                n
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn copy_repo_tables(dst: &Path) {
        let src = repo_wubi86_dir();
        for f in [
            pp_core::ROOTS_FILE,
            pp_core::CHARS_FILE,
            pp_core::JIAN1_FILE,
            pp_core::JIAN2_FILE,
            pp_core::JIAN3_FILE,
        ] {
            std::fs::copy(src.join(f), dst.join(f)).unwrap();
        }
    }

    #[test]
    fn repo_data_passes_check() {
        let s = check_wubi86(&repo_wubi86_dir()).expect("仓库 data/wubi86 应通过校验");
        assert_eq!(s.roots, 25);
        assert_eq!(s.chars, 70391);
        assert_eq!(s.jian1, 25);
        assert_eq!(s.jian2, 616);
        assert_eq!(s.jian3, 3570);
        assert_eq!(s.char_collision_codes, 13625);
        assert_eq!(s.max_collision, 45);
    }

    #[test]
    fn corrupted_jian1_is_reported() {
        let d = TempDir::new("bad_jian1");
        copy_repo_tables(d.path());
        // 删掉一行一级简码（25 → 24）
        let p = d.path().join(pp_core::JIAN1_FILE);
        let text = std::fs::read_to_string(&p).unwrap();
        let mut lines: Vec<&str> = text.lines().collect();
        lines.pop();
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        let errs = check_wubi86(d.path()).unwrap_err();
        assert!(
            errs.iter().any(|m| m.contains("jian1.tsv: 应有 25 行")),
            "errs={errs:?}"
        );
    }

    #[test]
    fn corrupted_chars_code_is_reported() {
        let d = TempDir::new("bad_chars");
        copy_repo_tables(d.path());
        let p = d.path().join(pp_core::CHARS_FILE);
        let text = std::fs::read_to_string(&p).unwrap();
        // 把第一条数据（工 aaaa）的全码换成含 z 的非法码（列数不变）
        let bad = text.replacen("\taaaa\t", "\tzzza\t", 1);
        assert_ne!(bad, text);
        std::fs::write(&p, bad).unwrap();
        let errs = check_wubi86(d.path()).unwrap_err();
        assert!(errs.iter().any(|m| m.contains("全码非法")), "errs={errs:?}");
    }

    #[test]
    fn missing_file_is_reported() {
        let d = TempDir::new("missing");
        copy_repo_tables(d.path());
        std::fs::remove_file(d.path().join(pp_core::JIAN2_FILE)).unwrap();
        let errs = check_wubi86(d.path()).unwrap_err();
        assert!(
            errs.iter()
                .any(|m| m.contains("读取") && m.contains("jian2.tsv")),
            "errs={errs:?}"
        );
    }

    #[test]
    fn cli_parsing() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_cli(&v(&["--help"])), Ok(Cmd::Help));
        assert!(parse_cli(&v(&[])).is_err());
        assert!(parse_cli(&v(&["bogus"])).is_err());
        match parse_cli(&v(&["check-wubi86", "--data-dir", "X:/d"])).unwrap() {
            Cmd::CheckWubi86 { data_dir } => assert_eq!(data_dir, PathBuf::from("X:/d")),
            other => panic!("unexpected {other:?}"),
        }
        match parse_cli(&v(&["check-wubi86"])).unwrap() {
            Cmd::CheckWubi86 { data_dir } => assert!(data_dir.ends_with("data/wubi86")),
            other => panic!("unexpected {other:?}"),
        }
        assert!(parse_cli(&v(&["check-wubi86", "--data-dir"])).is_err());
        assert!(parse_cli(&v(&["check-wubi86", "--nope"])).is_err());
    }

    #[test]
    fn query_wubi_cli_parsing() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_cli(&v(&["query-wubi", "a"])),
            Ok(Cmd::QueryWubi {
                code: "a".to_string(),
                limit: 16,
                max: 100,
                z_off: false,
            })
        );
        assert_eq!(
            parse_cli(&v(&[
                "query-wubi",
                "wqzz",
                "--limit",
                "3",
                "--max",
                "5",
                "--z-off"
            ])),
            Ok(Cmd::QueryWubi {
                code: "wqzz".to_string(),
                limit: 3,
                max: 5,
                z_off: true,
            })
        );
        assert!(parse_cli(&v(&["query-wubi"])).is_err());
        assert!(parse_cli(&v(&["query-wubi", "a", "b"])).is_err());
        assert!(parse_cli(&v(&["query-wubi", "a", "--limit"])).is_err());
        assert!(parse_cli(&v(&["query-wubi", "a", "--limit", "x"])).is_err());
        assert!(parse_cli(&v(&["query-wubi", "a", "--max"])).is_err());
        assert!(parse_cli(&v(&["query-wubi", "a", "--bogus"])).is_err());
    }

    #[test]
    fn query_wubi_format() {
        let out = format_query_wubi("a", 3, 100, false);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 5, "2 行头 + 3 候选: {out}");
        assert!(lines[0].contains("code=a"), "{out}");
        assert!(lines[0].contains("available=4450"), "{out}");
        assert!(lines[0].contains("shown=100"), "{out}");
        assert!(lines[0].contains("truncated=true"), "{out}");
        assert!(lines[0].contains("invalid_input=false"), "{out}");
        assert_eq!(lines[1], "# idx\tsource\ttext\tcode\tweight");
        assert_eq!(lines[2], "1\twubi-j1\t工\taaaa\t99454797");
        assert_eq!(lines[3], "2\twubi-prefix\t区\taqi\t1730000000");
        assert_eq!(lines[4], "3\twubi-prefix\t或\takgd\t1250000000");

        // limit 大于候选数时只输出实际条数
        let out = format_query_wubi("wqiy", 10, 100, false);
        assert_eq!(out.lines().count(), 4);
        assert!(out.lines().next().unwrap().contains("available=2"));

        // 非法码
        let out = format_query_wubi("AB", 3, 100, false);
        assert!(out.lines().next().unwrap().contains("invalid_input=true"));
        assert_eq!(out.lines().count(), 2);

        // 关闭 Z 万能键：z 无候选
        let out = format_query_wubi("z", 3, 100, true);
        let head = out.lines().next().unwrap();
        assert!(
            head.contains("available=0") && head.contains("z_wildcards=1"),
            "{out}"
        );
        assert!(head.contains("no_match=true"), "{out}");
        // 开启 Z：z 有 70,391 个候选
        let out = format_query_wubi("z", 3, 100, false);
        let head = out.lines().next().unwrap();
        assert!(
            head.contains("available=70391") && head.contains("truncated=true"),
            "{out}"
        );
        assert_eq!(out.lines().count(), 5);

        // Z 溢流
        let out = format_query_wubi("zzzz", 3, 100, false);
        assert!(out.lines().next().unwrap().contains("z_overflow=true"));
    }

    #[test]
    fn ppwb_cli_parsing() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        match parse_cli(&v(&["build-ppwb", "-o", "X:/out.ppwb"])).unwrap() {
            Cmd::BuildPpwb { data_dir, out } => {
                assert!(data_dir.ends_with("data/wubi86"), "{data_dir:?}");
                assert_eq!(out, PathBuf::from("X:/out.ppwb"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            parse_cli(&v(&[
                "build-ppwb",
                "--data-dir",
                "X:/d",
                "--out",
                "Y:/o.ppwb"
            ])),
            Ok(Cmd::BuildPpwb {
                data_dir: PathBuf::from("X:/d"),
                out: PathBuf::from("Y:/o.ppwb"),
            })
        );
        assert!(parse_cli(&v(&["build-ppwb"])).is_err());
        assert!(parse_cli(&v(&["build-ppwb", "-o"])).is_err());
        assert!(parse_cli(&v(&["build-ppwb", "-o", "a", "--bogus"])).is_err());
        assert_eq!(
            parse_cli(&v(&["verify-ppwb", "X:/a.ppwb"])),
            Ok(Cmd::VerifyPpwb {
                path: PathBuf::from("X:/a.ppwb"),
            })
        );
        assert!(parse_cli(&v(&["verify-ppwb"])).is_err());
        assert!(parse_cli(&v(&["verify-ppwb", "a", "b"])).is_err());
        assert!(parse_cli(&v(&["verify-ppwb", "--x", "a"])).is_err());
    }

    #[test]
    fn build_ppwb_real_data_full_check() {
        use std::collections::HashMap;
        let tables = load_wubi86_tables(&repo_wubi86_dir()).unwrap();
        let built = build_wubi86_ppwb(&tables).unwrap();
        // 统计：70,391 chars + 25 + 616 + 3,570 jian = 74,602
        assert_eq!(built.stats.entry_count, 74_602);
        assert_eq!(built.stats.duplicates_merged, 0);
        assert_eq!(built.stats.unique_strings, 70_391);
        let expect_units: usize = tables.chars.iter().map(|e| e.ch.len_utf16()).sum();
        assert_eq!(built.stats.strings_bytes as usize, expect_units * 2);
        assert_eq!(built.stats.header_flags, 0);
        // 同输入同输出（字节级确定性）
        let built2 = build_wubi86_ppwb(&tables).unwrap();
        assert_eq!(built.bytes, built2.bytes);
        assert_eq!(built.stats, built2.stats);

        let view = pp_dict::PpwbView::parse(&built.bytes).unwrap();
        let h = *view.header();
        assert_eq!(h.entry_count, 74_602);
        assert_eq!(h.payload_crc32c, pp_dict::crc32c(&built.bytes[0x50..]));
        assert!(view
            .meta()
            .contains("source=rime/rime-wubi wubi86.dict.yaml rev 3c3ae84 (v0.7)\n"));
        assert!(view.meta().contains("source_license=LGPL-3.0-only\n"));
        assert!(view.meta().contains("entry_count=74602\n"));

        // 期望表：由 TSV 独立构造 code → [(char, weight, flags)]
        let mut expected: HashMap<&str, Vec<(char, u32, u16)>> = HashMap::new();
        for e in &tables.chars {
            expected
                .entry(&e.code)
                .or_default()
                .push((e.ch, e.weight, 0));
        }
        for list in [&tables.jian1, &tables.jian2, &tables.jian3] {
            for e in list {
                expected
                    .entry(&e.code)
                    .or_default()
                    .push((e.ch, e.weight, ENTRY_FLAG_JIAN));
            }
        }
        let utf16 = |c: char| c.to_string().encode_utf16().collect::<Vec<u16>>();
        for list in expected.values_mut() {
            list.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| utf16(a.0).cmp(&utf16(b.0)))
                    .then_with(|| a.0.cmp(&b.0))
            });
        }

        // 逐码回读比对（全量 74,602 条），并汇集供 TopK 独立校验
        struct Dec {
            code: String,
            units: Vec<u16>,
            weight: u32,
            idx: u32,
        }
        let mut all: Vec<Dec> = Vec::with_capacity(74_602);
        let mut checked = 0usize;
        for (code, list) in &expected {
            let r = view.exact_range(code).expect("code valid");
            assert_eq!(r.len(), list.len(), "code={code} 条目数不符");
            for (i, idx) in r.clone().enumerate() {
                let e = view.entry(idx).unwrap();
                let text = view.entry_text(idx).unwrap();
                let (ch, w, f) = list[i];
                assert_eq!(text, ch.to_string(), "code={code} idx={idx}");
                assert_eq!(
                    (e.weight, e.flags, e.extra),
                    (w, f, 0),
                    "code={code} ch={ch}"
                );
                let mut units: Vec<u16> = Vec::with_capacity(usize::from(e.str_len));
                units.extend(text.encode_utf16());
                assert_eq!(units.len(), usize::from(e.str_len));
                all.push(Dec {
                    code: code.to_string(),
                    units,
                    weight: e.weight,
                    idx,
                });
                checked += 1;
            }
        }
        assert_eq!(checked, 74_602);
        assert_eq!(all.len(), 74_602);
        // 每个槽位要么被上面覆盖、要么为空：全部 entries 已检查完毕
        let mut total = 0u32;
        for slot in 0..pp_dict::SLOT_COUNT {
            let r = view.slot_range(slot).unwrap();
            total += r.end - r.start;
        }
        assert_eq!(total, 74_602);

        // TopK 全部 18,278 行独立暴力校验（按 weight 降序 / 文本 UTF-16 升序 / entry 下标升序）
        let mut row_prefix = vec![String::new(); pp_dict::TOPK_ROWS as usize];
        for len in 1..=3usize {
            let mut buf = vec![b'a'; len];
            let total_n = 26usize.pow(len as u32);
            for i in 0..total_n {
                let mut x = i;
                for p in (0..len).rev() {
                    buf[p] = b'a' + (x % 26) as u8;
                    x /= 26;
                }
                let p = std::str::from_utf8(&buf).unwrap();
                let row = pp_dict::topk_row(p).unwrap() as usize;
                assert!(row_prefix[row].is_empty());
                row_prefix[row] = p.to_string();
            }
        }
        assert_eq!(row_prefix.len(), 18_278);
        let mut buckets: Vec<Vec<(u32, &[u16], u32)>> = vec![Vec::new(); 18_278];
        for e in &all {
            let b = e.code.as_bytes();
            let depth = b.len().min(3);
            for k in 1..=depth {
                let p = std::str::from_utf8(&b[..k]).unwrap();
                let row = pp_dict::topk_row(p).unwrap() as usize;
                buckets[row].push((e.weight, e.units.as_slice(), e.idx));
            }
        }
        for row in 0..18_278usize {
            let b = &mut buckets[row];
            b.sort_unstable_by(|x, y| {
                y.0.cmp(&x.0)
                    .then_with(|| x.1.cmp(y.1))
                    .then_with(|| x.2.cmp(&y.2))
            });
            let pref = &row_prefix[row];
            let got = view.topk_row_indices(pref).unwrap();
            for (k, &g) in got.iter().enumerate() {
                let want = if k < b.len() {
                    b[k].2
                } else {
                    pp_dict::EMPTY_INDEX
                };
                assert_eq!(g, want, "topk row {row} prefix {pref} k {k}");
            }
        }

        // 原子写 + mmap 打开 + verify 报告
        let d = TempDir::new("ppwb_out");
        let out = d.path().join("nested/wubi86.ppwb");
        write_file_atomic(&out, &built.bytes).unwrap();
        assert_eq!(
            std::fs::metadata(&out).unwrap().len(),
            built.bytes.len() as u64
        );
        // 已存在时覆盖成功（Windows rename 替换）
        write_file_atomic(&out, &built2.bytes).unwrap();
        let dict = PpwbDict::open(&out).unwrap();
        let rep = format_verify_ppwb(&out, &dict);
        assert!(rep.contains("entry_count: 74602"), "{rep}");
        assert!(rep.contains("source_license=LGPL-3.0-only"), "{rep}");
        assert!(rep.contains("[ok] 校验通过"), "{rep}");
        assert!(
            rep.contains(&format!("build_id: 0x{:016X}", built.stats.build_id)),
            "{rep}"
        );
        let brep = format_build_ppwb_report(&out, &built.stats);
        assert!(
            brep.starts_with("[ok] build-ppwb: entries=74602 (merged_dup=0)"),
            "{brep}"
        );
        assert!(brep.contains(&format!("crc32c=0x{:08X}", built.stats.payload_crc32c)));
    }

    #[test]
    fn sim_wubi_cli_parsing() {
        let v = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        match parse_cli(&v(&[
            "sim-wubi",
            "--keys",
            "\\cwq ",
            "--set",
            "input.enter_action=commit_raw",
            "--quiet",
        ])) {
            Ok(Cmd::SimWubi { keys, sets, quiet }) => {
                assert_eq!(keys, "\\cwq ");
                assert_eq!(sets, vec!["input.enter_action=commit_raw".to_string()]);
                assert!(quiet);
            }
            other => panic!("{other:?}"),
        }
        // 缺 --keys / 未知参数
        assert!(parse_cli(&v(&["sim-wubi"])).is_err());
        assert!(parse_cli(&v(&["sim-wubi", "--keys", "a", "--nope"])).is_err());
        assert!(parse_cli(&v(&["sim-wubi", "--keys"])).is_err());
    }

    #[test]
    fn sim_wubi_events_spec() {
        let evs = parse_sim_events("a ,\\c\\n\\e\\b\\t\\u\\d\\s\\S\\f\\o\\p\\m\\w").unwrap();
        assert_eq!(evs.len(), 17);
        assert!(matches!(&evs[0], InputEvent::Key(k) if k.ch == Some('a')));
        assert!(matches!(&evs[1], InputEvent::Key(k) if k.ch.is_none() && k.vk == vk::SPACE));
        assert!(matches!(&evs[2], InputEvent::Key(k) if k.ch == Some(',')));
        assert!(matches!(
            &evs[3],
            InputEvent::ModifierTap(ModifierKey::CtrlLeft)
        ));
        assert!(matches!(&evs[4], InputEvent::Key(k) if k.vk == vk::RETURN));
        assert!(matches!(&evs[5], InputEvent::Key(k) if k.vk == vk::ESCAPE));
        assert!(matches!(&evs[6], InputEvent::Key(k) if k.vk == vk::BACK));
        assert!(matches!(&evs[7], InputEvent::Key(k) if k.vk == vk::TAB));
        assert!(matches!(&evs[8], InputEvent::Key(k) if k.vk == vk::PRIOR));
        assert!(matches!(&evs[9], InputEvent::Key(k) if k.vk == vk::NEXT));
        assert!(matches!(
            &evs[10],
            InputEvent::ModifierTap(ModifierKey::ShiftLeft)
        ));
        assert!(matches!(
            &evs[11],
            InputEvent::ModifierTap(ModifierKey::ShiftRight)
        ));
        assert!(matches!(&evs[12], InputEvent::FocusLost));
        assert!(
            matches!(&evs[13], InputEvent::Key(k) if k.ch == Some('.') && k.mods.ctrl && !k.mods.shift)
        );
        assert!(matches!(&evs[14], InputEvent::TogglePunct));
        assert!(matches!(&evs[15], InputEvent::ToggleChinese));
        assert!(matches!(&evs[16], InputEvent::ToggleFullWidth));
        // 不支持的转义 / 尾部孤立反斜杠
        assert!(parse_sim_events("\\q").is_err());
        assert!(parse_sim_events("a\\").is_err());
    }

    #[test]
    fn sim_wubi_end_to_end() {
        // 默认英文态：字面键全部直通，无上屏
        let out = format_sim_wubi("wq ", &[], true).unwrap();
        assert!(out.starts_with("# text=\n"), "{out}");
        assert!(out.contains("# steps=3 commits=0"), "{out}");
        // 左 Ctrl 切中文 → wq → 逗号自动上屏首选 + 中文逗号
        let out = format_sim_wubi("\\cwq,", &[], true).unwrap();
        assert!(out.contains("# text=你，"), "{out}");
        assert!(out.contains("# steps=4 commits=1"), "{out}");
        // 默认回车取消：无上屏
        let out = format_sim_wubi("\\cwq\\n", &[], true).unwrap();
        assert!(out.contains("# text=\n"), "{out}");
        // --set 覆盖为 commit_raw：回车上屏原码
        let out = format_sim_wubi(
            "\\cwq\\n",
            &["input.enter_action=commit_raw".to_string()],
            true,
        )
        .unwrap();
        assert!(out.contains("# text=wq"), "{out}");
        // 唯一四码自动上屏
        let out = format_sim_wubi("\\cwqin", &[], true).unwrap();
        assert!(out.contains("# text=您"), "{out}");
        assert!(out.contains("# steps=5 commits=1"), "{out}");
        // 非 quiet 有逐步行
        let out = format_sim_wubi("\\cwq ", &[], false).unwrap();
        assert!(out.contains(" 0 tap(ctrl_left)"), "{out}");
        assert!(out.contains(" 3 key(space)"), "{out}");
        assert!(out.contains("commit=\"你\""), "{out}");
        // 非法 --set → Err
        assert!(format_sim_wubi("a", &["input.nope=1".to_string()], true).is_err());
        assert!(format_sim_wubi("a", &["no_equals".to_string()], true).is_err());
        assert!(format_sim_wubi("a", &["candidate.count=99".to_string()], true).is_err());
    }

    fn repo_pinyin_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/pinyin")
    }

    fn copy_repo_pinyin(dst: &Path) {
        let src = repo_pinyin_dir();
        for f in [
            pp_core::SYLLABLES_FILE,
            pp_core::PINYIN_CHARS_FILE,
            pp_core::PINYIN_WORDS_FILE,
        ] {
            std::fs::copy(src.join(f), dst.join(f)).unwrap();
        }
    }

    #[test]
    fn pinyin_cli_parsing() {
        let v = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        match parse_cli(&v(&["check-pinyin", "--data-dir", "X:/p"])) {
            Ok(Cmd::CheckPinyin { data_dir }) => assert_eq!(data_dir, PathBuf::from("X:/p")),
            other => panic!("{other:?}"),
        }
        match parse_cli(&v(&["check-pinyin"])) {
            Ok(Cmd::CheckPinyin { data_dir }) => assert!(data_dir.ends_with("data/pinyin")),
            other => panic!("{other:?}"),
        }
        assert!(parse_cli(&v(&["check-pinyin", "--nope"])).is_err());
        assert!(parse_cli(&v(&["check-pinyin", "--data-dir"])).is_err());
    }

    #[test]
    fn gb2312_hanzi_set_sanity() {
        let h = gb2312_hanzi();
        assert_eq!(h.len(), 6763);
        assert!(h.contains(&'中') && h.contains(&'一') && h.contains(&'虍') && h.contains(&'匚'));
        assert!(!h.contains(&'龘'));
        let uniq: std::collections::HashSet<char> = h.iter().copied().collect();
        assert_eq!(uniq.len(), 6763);
    }

    #[test]
    fn repo_pinyin_data_passes_check() {
        let out = format_check_pinyin(&repo_pinyin_dir()).unwrap();
        assert!(
            out.contains("[ok] syllables=427（别名 2：lve→lue nve→nue）"),
            "{out}"
        );
        assert!(
            out.contains("[ok] chars=16486（行 17064，多音字 537，最大读音 4，权重0行 1731，最大权重 4828294）"),
            "{out}"
        );
        assert!(
            out.contains(
                "[ok] words=48078（去重词 47953，多音词 125；2字 34072/3字 7379/4字 6627；最大词长 4；最多音节 4；权重 1..373855）"
            ),
            "{out}"
        );
        assert!(out.contains("[ok] GB2312 汉字覆盖 6763/6763"), "{out}");
        assert!(out.contains("[ok] 校验通过"), "{out}");
    }

    #[test]
    fn corrupted_pinyin_data_is_reported() {
        // 缺文件
        let d = TempDir::new("py_missing");
        copy_repo_pinyin(d.path());
        std::fs::remove_file(d.path().join(pp_core::PINYIN_WORDS_FILE)).unwrap();
        let e = format_check_pinyin(d.path()).unwrap_err();
        assert!(e.iter().any(|m| m.contains("pinyin_words.tsv")), "{e:?}");

        // 单字表乱序（交换前两行数据行）
        let d = TempDir::new("py_unsorted");
        copy_repo_pinyin(d.path());
        let p = d.path().join(pp_core::PINYIN_CHARS_FILE);
        let txt = std::fs::read_to_string(&p).unwrap();
        let mut lines: Vec<String> = txt.lines().map(|s| s.to_string()).collect();
        let data_idx: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.starts_with('#') && !l.trim().is_empty())
            .map(|(i, _)| i)
            .collect();
        lines.swap(data_idx[0], data_idx[1]);
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        let e = format_check_pinyin(d.path()).unwrap_err();
        assert!(
            e.iter().any(|m| m.contains("升序") || m.contains("码点")),
            "{e:?}"
        );

        // 音节表删掉 lue 规范行 → 单字/词表引用 lue 的条目报非规范音节
        let d = TempDir::new("py_nosyll");
        copy_repo_pinyin(d.path());
        let p = d.path().join(pp_core::SYLLABLES_FILE);
        let txt = std::fs::read_to_string(&p).unwrap();
        let filtered: Vec<&str> = txt.lines().filter(|l| *l != "lue\tlue").collect();
        std::fs::write(&p, filtered.join("\n") + "\n").unwrap();
        let e = format_check_pinyin(d.path()).unwrap_err();
        assert!(e.iter().any(|m| m.contains("规范音节")), "{e:?}");

        // 词表改坏一行（音节数 != 字数）
        let d = TempDir::new("py_badword");
        copy_repo_pinyin(d.path());
        let p = d.path().join(pp_core::PINYIN_WORDS_FILE);
        let txt = std::fs::read_to_string(&p).unwrap();
        let bad = txt.replacen("ni hao\t你好\t20728", "ni\t你好\t20728", 1);
        assert_ne!(txt, bad);
        std::fs::write(&p, bad).unwrap();
        let e = format_check_pinyin(d.path()).unwrap_err();
        assert!(e.iter().any(|m| m.contains("音节数")), "{e:?}");
    }

    // -----------------------------------------------------------------------
    // T1.7 pppy
    // -----------------------------------------------------------------------

    #[test]
    fn pppy_cli_parsing() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        match parse_cli(&v(&["build-pppy", "-o", "X:/out.pppy"])).unwrap() {
            Cmd::BuildPppy { data_dir, out } => {
                assert!(data_dir.ends_with("data/pinyin"), "{data_dir:?}");
                assert_eq!(out, PathBuf::from("X:/out.pppy"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            parse_cli(&v(&[
                "build-pppy",
                "--data-dir",
                "X:/p",
                "--out",
                "Y:/o.pppy"
            ])),
            Ok(Cmd::BuildPppy {
                data_dir: PathBuf::from("X:/p"),
                out: PathBuf::from("Y:/o.pppy"),
            })
        );
        assert!(parse_cli(&v(&["build-pppy"])).is_err());
        assert!(parse_cli(&v(&["build-pppy", "-o"])).is_err());
        assert!(parse_cli(&v(&["build-pppy", "-o", "a", "--bogus"])).is_err());
        assert_eq!(
            parse_cli(&v(&["verify-pppy", "X:/a.pppy"])),
            Ok(Cmd::VerifyPppy {
                path: PathBuf::from("X:/a.pppy"),
            })
        );
        assert!(parse_cli(&v(&["verify-pppy"])).is_err());
        assert!(parse_cli(&v(&["verify-pppy", "a", "b"])).is_err());

        assert_eq!(
            parse_cli(&v(&["query-pppy", "--dict", "X:/a.pppy", "full", "ni'hao"])),
            Ok(Cmd::QueryPppy {
                dict: PathBuf::from("X:/a.pppy"),
                kind: KIND_FULL,
                prefix: false,
                limit: 10,
                key: "ni'hao".to_string(),
            })
        );
        assert_eq!(
            parse_cli(&v(&[
                "query-pppy",
                "--prefix",
                "--limit",
                "5",
                "single",
                "n",
                "--dict",
                "d.pppy"
            ])),
            Ok(Cmd::QueryPppy {
                dict: PathBuf::from("d.pppy"),
                kind: KIND_SINGLE,
                prefix: true,
                limit: 5,
                key: "n".to_string(),
            })
        );
        for k in ["initial", "2"] {
            match parse_cli(&v(&["query-pppy", "--dict", "d", k, "nh"])).unwrap() {
                Cmd::QueryPppy { kind, .. } => assert_eq!(kind, KIND_INITIAL),
                other => panic!("{other:?}"),
            }
        }
        assert!(parse_cli(&v(&["query-pppy", "full", "a"])).is_err()); // 缺 --dict
        assert!(parse_cli(&v(&["query-pppy", "--dict", "d", "full"])).is_err()); // 缺 key
        assert!(parse_cli(&v(&["query-pppy", "--dict", "d", "nope", "a"])).is_err());
        assert!(parse_cli(&v(&["query-pppy", "--dict", "d", "full", "a", "b"])).is_err());
        assert!(parse_cli(&v(&[
            "query-pppy",
            "--dict",
            "d",
            "full",
            "a",
            "--limit",
            "x"
        ]))
        .is_err());
    }

    type KeyExpect = HashMap<(u16, String), Vec<(String, u32, u16)>>;

    fn hits_tuple(hits: &[pp_dict::PpyHit], top: usize) -> Vec<(String, u32, u16)> {
        hits.iter()
            .take(top)
            .map(|h| (h.text.clone(), h.weight, h.flags))
            .collect()
    }

    #[test]
    fn build_pppy_real_data_full_check() {
        let (_syll, chars, words) = load_pinyin_tables(&repo_pinyin_dir()).unwrap();
        let built = build_pinyin_pppy(&chars, &words).unwrap();
        // 统计：113,124 条 / 49,610 键记录 / 96 条重复（多音词简拼键合并）/ 64,439 个不同文本
        assert_eq!(built.stats.entry_count, 113_124);
        assert_eq!(built.stats.key_count, 49_610);
        assert_eq!(built.stats.duplicates_merged, 96);
        assert_eq!(built.stats.unique_strings, 64_439);
        assert_eq!(built.stats.strings_bytes, 266_034);
        assert_eq!(built.stats.keypool_bytes, 403_312);
        // 同输入同输出（字节级确定性）
        let built2 = build_pinyin_pppy(&chars, &words).unwrap();
        assert_eq!(built.bytes, built2.bytes);
        assert_eq!(built.stats, built2.stats);

        let view = pp_dict::PppyView::parse(&built.bytes).unwrap();
        let h = *view.header();
        assert_eq!(h.entry_count, 113_124);
        assert_eq!(h.key_count, 49_610);
        assert_eq!(h.keys_off, 0x40);
        assert_eq!(h.payload_crc32c, pp_dict::crc32c(&built.bytes[0x40..]));
        assert_eq!(h.build_id, built.stats.build_id);
        let meta = view.meta();
        assert!(
            meta.contains("source=rime/rime-pinyin-simp pinyin_simp.dict.yaml rev 615f873 (v0.1) + mozillazg/pinyin-data pinyin.txt rev 5294a27 (v0.16.2)\n"),
            "{meta}"
        );
        assert!(meta.contains("source_license=Apache-2.0 AND MIT\n"));
        assert!(meta.contains("entry_count=113124\n"));
        assert!(meta.contains("key_count=49610\n"));
        assert!(meta.contains("built_by=dict-builder "));

        // 期望表：由 TSV 独立构造 (kind, key) → [(text, weight, flags)]（同 (kind,key,text) 取高权重）
        let mut ent: HashMap<(u16, String, String), (u32, u16)> = HashMap::new();
        let mut put = |kind: u16, key: String, text: String, weight: u32, flags: u16| {
            ent.entry((kind, key, text))
                .and_modify(|old| {
                    if weight > old.0 {
                        *old = (weight, flags);
                    } else if weight == old.0 {
                        old.1 |= flags;
                    }
                })
                .or_insert((weight, flags));
        };
        for row in &words.rows {
            put(
                KIND_FULL,
                row.full_key(),
                row.word.to_string(),
                row.weight,
                ENTRY_FLAG_WORD,
            );
            put(
                KIND_INITIAL,
                row.initial_key(),
                row.word.to_string(),
                row.weight,
                ENTRY_FLAG_WORD,
            );
        }
        for row in &chars.rows {
            put(
                KIND_SINGLE,
                row.pinyin.to_string(),
                row.ch.to_string(),
                row.weight,
                ENTRY_FLAG_CHAR,
            );
        }
        assert_eq!(ent.len(), 113_124);
        let mut expected: KeyExpect = HashMap::new();
        for ((kind, key, text), (weight, flags)) in ent {
            expected
                .entry((kind, key))
                .or_default()
                .push((text, weight, flags));
        }
        assert_eq!(expected.len(), 49_610);
        for list in expected.values_mut() {
            list.sort_by(|a, b| {
                b.1.cmp(&a.1).then_with(|| {
                    a.0.encode_utf16()
                        .collect::<Vec<u16>>()
                        .cmp(&b.0.encode_utf16().collect::<Vec<u16>>())
                })
            });
        }

        // 全量逐键逐条回读比对（49,610 键 / 113,124 条）
        let mut checked_entries = 0usize;
        let mut visited_keys = 0usize;
        for ((kind, key), list) in &expected {
            let idx = view
                .find_key(key, *kind)
                .unwrap_or_else(|| panic!("缺键 kind={kind} key={key}"));
            let r = view.exact_range(key, *kind).unwrap();
            assert_eq!(r.len(), list.len(), "kind={kind} key={key} 条目数不符");
            let rec = view.key_record(idx).unwrap();
            assert_eq!(rec.entries_start, r.start);
            assert_eq!(view.key_str(idx), Some(&**key));
            for (i, entry_idx) in r.clone().enumerate() {
                let e = view.entry(entry_idx).unwrap();
                let text = view.entry_text(entry_idx).unwrap();
                let (want_text, want_w, want_f) = &list[i];
                assert_eq!(&text, want_text, "kind={kind} key={key} idx={entry_idx}");
                assert_eq!(
                    (e.weight, e.flags),
                    (*want_w, *want_f),
                    "kind={kind} key={key} text={text}"
                );
                checked_entries += 1;
            }
            visited_keys += 1;
        }
        assert_eq!(visited_keys, 49_610);
        assert_eq!(checked_entries, 113_124);
        let d = PppyDict::from_vec(built.bytes.clone()).unwrap();

        // ---- 真实查询黄金用例 ----
        // 全拼
        assert_eq!(
            texts_tuple(&d.exact_hits("ni'hao", KIND_FULL, 10)),
            vec![("你好".to_string(), 20728, ENTRY_FLAG_WORD)]
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("zhong'guo'ren'min", KIND_FULL, 10)),
            vec![("中国人民".to_string(), 1364, ENTRY_FLAG_WORD)]
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("xi'an", KIND_FULL, 10)),
            vec![
                ("西安".to_string(), 5095, ENTRY_FLAG_WORD),
                ("西岸".to_string(), 216, ENTRY_FLAG_WORD)
            ]
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("lue'dai", KIND_FULL, 10)),
            vec![("略带".to_string(), 426, ENTRY_FLAG_WORD)]
        );
        // 简拼
        let nh = d.exact_hits("nh", KIND_INITIAL, 30);
        assert_eq!(nh.len(), 30); // 键下 55 条，默认上限 30
        assert_eq!(
            hits_tuple(&nh, 6),
            vec![
                ("你好".to_string(), 20728, ENTRY_FLAG_WORD),
                ("女孩".to_string(), 11831, ENTRY_FLAG_WORD),
                ("您好".to_string(), 4623, ENTRY_FLAG_WORD),
                ("你会".to_string(), 4448, ENTRY_FLAG_WORD),
                ("男孩".to_string(), 4258, ENTRY_FLAG_WORD),
                ("你还".to_string(), 3685, ENTRY_FLAG_WORD),
            ]
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("zgrm", KIND_INITIAL, 10)),
            vec![("中国人民".to_string(), 1364, ENTRY_FLAG_WORD)]
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("srf", KIND_INITIAL, 10)),
            vec![
                ("输入法".to_string(), 2665, ENTRY_FLAG_WORD),
                ("杀人犯".to_string(), 163, ENTRY_FLAG_WORD)
            ]
        );
        let zg = d.exact_hits("zg", KIND_INITIAL, 30);
        assert_eq!(zg.len(), 30); // 键下 131 条
        assert_eq!(
            hits_tuple(&zg, 4),
            vec![
                ("这个".to_string(), 253424, ENTRY_FLAG_WORD),
                ("中国".to_string(), 106588, ENTRY_FLAG_WORD),
                ("整个".to_string(), 18299, ENTRY_FLAG_WORD),
                ("最高".to_string(), 9692, ENTRY_FLAG_WORD),
            ]
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("zgr", KIND_INITIAL, 10)),
            vec![
                ("中国人".to_string(), 9244, ENTRY_FLAG_WORD),
                ("这个人".to_string(), 2801, ENTRY_FLAG_WORD),
                ("张国荣".to_string(), 771, ENTRY_FLAG_WORD),
                ("整个人".to_string(), 593, ENTRY_FLAG_WORD),
            ]
        );
        // 同键不同 kind："an" 简拼 vs 单字
        assert_eq!(d.exact_hits("an", KIND_INITIAL, 30).len(), 9);
        assert_eq!(
            texts_tuple(&d.exact_hits("an", KIND_INITIAL, 3)),
            vec![
                ("按钮".to_string(), 4056, ENTRY_FLAG_WORD),
                ("爱你".to_string(), 3976, ENTRY_FLAG_WORD),
                ("安宁".to_string(), 647, ENTRY_FLAG_WORD),
            ]
        );
        assert_eq!(d.exact_hits("an", KIND_SINGLE, 100).len(), 40);
        assert_eq!(
            texts_tuple(&d.exact_hits("an", KIND_SINGLE, 4)),
            vec![
                ("按".to_string(), 25812, ENTRY_FLAG_CHAR),
                ("俺".to_string(), 16897, ENTRY_FLAG_CHAR),
                ("安".to_string(), 11597, ENTRY_FLAG_CHAR),
                ("案".to_string(), 4805, ENTRY_FLAG_CHAR),
            ]
        );
        // 单字音节
        assert_eq!(
            texts_tuple(&d.exact_hits("ni", KIND_SINGLE, 30))[0],
            ("你".to_string(), 973526, ENTRY_FLAG_CHAR)
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("lue", KIND_SINGLE, 3))[0],
            ("略".to_string(), 2038, ENTRY_FLAG_CHAR)
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("nue", KIND_SINGLE, 1))[0],
            ("虐".to_string(), 744, ENTRY_FLAG_CHAR)
        );
        assert_eq!(
            texts_tuple(&d.exact_hits("lv", KIND_SINGLE, 2)),
            vec![
                ("率".to_string(), 6211, ENTRY_FLAG_CHAR),
                ("绿".to_string(), 4675, ENTRY_FLAG_CHAR)
            ]
        );
        assert_eq!(d.exact_hits("yi", KIND_SINGLE, 100).len(), 100); // 键下 313 条，硬上限 100
        assert_eq!(
            texts_tuple(&d.exact_hits("yi", KIND_SINGLE, 4)),
            vec![
                ("一".to_string(), 134392, ENTRY_FLAG_CHAR),
                ("以".to_string(), 100400, ENTRY_FLAG_CHAR),
                ("已".to_string(), 43347, ENTRY_FLAG_CHAR),
                ("亿".to_string(), 8567, ENTRY_FLAG_CHAR),
            ]
        );
        // 全拼键不能误命中简拼/单字键
        assert!(d.exact_hits("nihao", KIND_FULL, 10).is_empty());
        assert!(d.exact_hits("an", KIND_FULL, 10).is_empty());
        // 全拼前缀（末音节前缀）：ni'ha
        let p = d.prefix_hits("ni'ha", KIND_FULL, 10);
        assert_eq!(d.prefix_keys("ni'ha", KIND_FULL, 256).len(), 5);
        assert_eq!(
            p.iter()
                .map(|h| (h.text.as_str(), h.key.as_str(), h.weight))
                .collect::<Vec<_>>(),
            vec![
                ("你好", "ni'hao", 20728),
                ("你还", "ni'hai", 3685),
                ("你好啊", "ni'hao'a", 307),
                ("你还会", "ni'hai'hui", 214),
                ("你好吗", "ni'hao'ma", 182),
            ]
        );
        let p = d.prefix_hits("ni'hao", KIND_FULL, 10);
        assert_eq!(
            p.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
            vec!["你好", "你好啊", "你好吗"]
        );
        // 多音词：曝光 bao'guang / pu'guang 分属两个全拼键，各自独立
        assert_eq!(
            texts_tuple(&d.exact_hits("pu'guang", KIND_FULL, 5)),
            vec![("曝光".to_string(), 127, ENTRY_FLAG_WORD)]
        );
        assert!(d
            .exact_hits("bao'guang", KIND_FULL, 10)
            .iter()
            .any(|h| h.text == "曝光"));
        // 简拼前缀
        let p = d.prefix_hits("zg", KIND_INITIAL, 8);
        assert_eq!(d.prefix_keys("zg", KIND_INITIAL, 256).len(), 108);
        assert_eq!(
            p.iter()
                .map(|h| (h.text.as_str(), h.key.as_str(), h.weight))
                .collect::<Vec<_>>(),
            vec![
                ("这个", "zg", 253424),
                ("中国", "zg", 106588),
                ("整个", "zg", 18299),
                ("最高", "zg", 9692),
                ("中国人", "zgr", 9244),
                ("找个", "zg", 6578),
                ("足够", "zg", 5976),
                ("照顾", "zg", 5714),
            ]
        );
        // 单字前缀（合并去重）：n
        let p = d.prefix_hits("n", KIND_SINGLE, 8);
        assert_eq!(d.prefix_keys("n", KIND_SINGLE, 256).len(), 26);
        assert_eq!(
            p.iter()
                .map(|h| (h.text.as_str(), h.key.as_str(), h.weight))
                .collect::<Vec<_>>(),
            vec![
                ("你", "ni", 973526),
                ("那", "na", 269381),
                ("呢", "ne", 239902),
                ("能", "neng", 161410),
                ("年", "nian", 105268),
                ("您", "nin", 44386),
                ("内", "nei", 40881),
                ("拿", "na", 38603),
            ]
        );
        // 全拼前缀键数截断：zho 实际 470 个键 → 只扫前 256 个
        assert_eq!(d.prefix_keys("zho", KIND_FULL, 10_000).len(), 256);
        let p = d.prefix_hits("zho", KIND_FULL, 8);
        assert_eq!(
            p.iter()
                .map(|h| (h.text.as_str(), h.weight))
                .collect::<Vec<_>>(),
            vec![
                ("中国", 106588),
                ("中的", 28517),
                ("重点", 13586),
                ("中国人", 9244),
                ("中间", 8805),
                ("重大", 7133),
                ("众多", 6627),
                ("中华", 5282),
            ]
        );
        // 总上限 100
        assert_eq!(d.prefix_hits("zhong'g", KIND_FULL, 100).len(), 93);
        assert_eq!(d.prefix_hits("ni", KIND_SINGLE, 100).len(), 100);

        // ---- 写盘（原子写）+ mmap 打开 + verify 报告 ----
        let dir = TempDir::new("pppy_real");
        let out = dir.path().join("pinyin.pppy");
        write_file_atomic(&out, &built.bytes).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), built.bytes);
        let d2 = PppyDict::open(&out).unwrap();
        assert_eq!(d2.header().entry_count, 113_124);
        assert_eq!(d2.exact_hits("ni'hao", KIND_FULL, 5)[0].text, "你好");
        let rep = format_verify_pppy(&out, &d2);
        assert!(
            rep.contains("entry_count: 113124 key_count: 49610"),
            "{rep}"
        );
        assert!(rep.contains("source_license=Apache-2.0 AND MIT"), "{rep}");
        assert!(rep.contains("[ok] 校验通过"), "{rep}");
        let brep = format_build_pppy_report(&out, &built.stats);
        assert!(
            brep.contains("entries=113124 keys=49610 (merged_dup=96)"),
            "{brep}"
        );
    }

    fn texts_tuple(hits: &[pp_dict::PpyHit]) -> Vec<(String, u32, u16)> {
        hits.iter()
            .map(|h| (h.text.clone(), h.weight, h.flags))
            .collect()
    }

    #[test]
    fn pppy_query_cli_output_and_errors() {
        // 小型自建词库验证 query-pppy 输出格式（不依赖真实数据构建时间）
        let mut b = PppyBuilder::new();
        b.set_meta("source", "cli-test").unwrap();
        b.add(KIND_FULL, "ni'hao", "你好", 20728, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_INITIAL, "nh", "你好", 20728, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_INITIAL, "nh", "女孩", 11831, ENTRY_FLAG_WORD)
            .unwrap();
        b.add(KIND_SINGLE, "ni", "你", 973526, ENTRY_FLAG_CHAR)
            .unwrap();
        b.add(KIND_SINGLE, "n", "嗯", 1, ENTRY_FLAG_CHAR).unwrap();
        let built = b.build().unwrap();
        let dir = TempDir::new("pppy_cli");
        let path = dir.path().join("t.pppy");
        write_file_atomic(&path, &built.bytes).unwrap();
        let d = PppyDict::open(&path).unwrap();
        let out = format_query_pppy(&d, KIND_FULL, "ni'hao", false, 10).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[0],
            "# query-pppy kind=full(1) prefix=false key=\"ni'hao\" keys=1 hits=1"
        );
        assert_eq!(lines[1], "1\t你好\t20728\t1\tni'hao\t4"); // 条目顺序：n(嗯)=0, nh(你好,女孩)=1,2, ni(你)=3, ni'hao(你好)=4
                                                              // 对前缀查询：keys/hits 与列格式
        let out = format_query_pppy(&d, KIND_INITIAL, "n", true, 10).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[0],
            "# query-pppy kind=initial(2) prefix=true key=\"n\" keys=1 hits=2"
        );
        assert_eq!(lines[1], "1\t你好\t20728\t1\tnh\t1");
        assert_eq!(lines[2], "2\t女孩\t11831\t1\tnh\t2");
        let out = format_query_pppy(&d, KIND_SINGLE, "n", false, 10).unwrap();
        assert_eq!(
            out.lines().next().unwrap(),
            "# query-pppy kind=single(3) prefix=false key=\"n\" keys=1 hits=1"
        );
        assert_eq!(out.lines().nth(1).unwrap(), "1\t嗯\t1\t2\tn\t0");
        let out = format_query_pppy(&d, KIND_SINGLE, "zz", false, 10).unwrap();
        assert_eq!(
            out.lines().next().unwrap(),
            "# query-pppy kind=single(3) prefix=false key=\"zz\" keys=0 hits=0"
        );
        assert_eq!(out.lines().count(), 1);
        let out = format_query_pppy(&d, KIND_SINGLE, "ni", false, 10).unwrap();
        assert_eq!(out.lines().count(), 2);
        assert!(out.contains("1\t你\t973526\t2\tni\t"), "{out}");
    }

    // -----------------------------------------------------------------------
    // T1.8 sim-mixed
    // -----------------------------------------------------------------------

    #[test]
    fn sim_mixed_cli_parsing() {
        let v = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        match parse_cli(&v(&[
            "sim-mixed",
            "--keys",
            "nihao ",
            "--dict",
            "X:/p.pppy",
        ])) {
            Ok(Cmd::SimMixed {
                keys,
                sets,
                quiet,
                dict,
            }) => {
                assert_eq!(keys, "nihao ");
                assert!(sets.is_empty());
                assert!(!quiet);
                assert_eq!(dict, Some(PathBuf::from("X:/p.pppy")));
            }
            other => panic!("{other:?}"),
        }
        match parse_cli(&v(&[
            "sim-mixed",
            "--keys",
            "nh ",
            "--set",
            "input.mixed_pinyin_initial=false",
            "--quiet",
        ])) {
            Ok(Cmd::SimMixed {
                sets, quiet, dict, ..
            }) => {
                assert_eq!(sets, vec!["input.mixed_pinyin_initial=false".to_string()]);
                assert!(quiet);
                assert_eq!(dict, None);
            }
            other => panic!("{other:?}"),
        }
        assert!(parse_cli(&v(&["sim-mixed"])).is_err());
        assert!(parse_cli(&v(&["sim-mixed", "--keys"])).is_err());
        assert!(parse_cli(&v(&["sim-mixed", "--keys", "a", "--dict"])).is_err());
        assert!(parse_cli(&v(&["sim-mixed", "--keys", "a", "--bogus"])).is_err());
    }

    #[test]
    fn sim_mixed_end_to_end() {
        // 真实数据构建一次 pppy 供多条回放复用
        let (_syll, chars, words) = load_pinyin_tables(&repo_pinyin_dir()).unwrap();
        let built = build_pinyin_pppy(&chars, &words).unwrap();
        let dict = PppyDict::from_vec(built.bytes).unwrap();
        let run =
            |keys: &str| format_sim_replay("sim-mixed", keys, &[], true, Some(&dict)).unwrap();

        // 黄金：nihao→你好；xi'an→西安；wq→五笔优先 你；nh→五笔优先 收（拼音通道首位见 pp-core 测试）
        let out = run("\\cnihao ");
        assert!(out.contains("# text=你好\n"), "{out}");
        assert!(out.contains("# steps=7 commits=1"), "{out}");
        let out = run("\\cxi'an ");
        assert!(out.contains("# text=西安\n"), "{out}");
        assert!(out.contains("# steps=7 commits=1"), "{out}");
        let out = run("\\cwq ");
        assert!(out.contains("# text=你\n"), "{out}");
        let out = run("\\cnh ");
        assert!(out.contains("# text=收\n"), "{out}");
        // 非 quiet 逐步输出含候选与按键行
        let out = format_sim_replay("sim-mixed", "\\cniha", &[], false, Some(&dict)).unwrap();
        assert!(out.contains("# sim-mixed keys=\"\\\\cniha\""), "{out}");
        assert!(out.contains("cands=["), "{out}");

        // 关闭混输 → 退化纯五笔：nihao 第 5 个字母被忽略蜂鸣，缓冲停 niha，无上屏
        let out = format_sim_replay(
            "sim-mixed",
            "\\cnihao ",
            &["input.mixed_pinyin=false".to_string()],
            true,
            Some(&dict),
        )
        .unwrap();
        // 第五码 o 被忽略 → 缓冲停 niha；空格原码上屏 niha（纯五笔行为）
        assert!(out.contains("# text=niha\n"), "{out}");
        assert!(out.contains("# steps=7 commits=1"), "{out}");

        // --dict 路径（写盘再按路径打开）与缺省 data/pinyin 现场构建路径都可用
        let dir = TempDir::new("pppy_mixed");
        let path = dir.path().join("pinyin.pppy");
        write_file_atomic(&path, &dict_bytes_for_test(&chars, &words)).unwrap();
        let out = format_sim_mixed("\\cnihao ", &[], true, Some(&path)).unwrap();
        assert!(out.contains("# text=你好\n"), "{out}");
        let out = format_sim_mixed("\\cxi'an ", &[], true, None).unwrap();
        assert!(out.contains("# text=西安\n"), "{out}");
        // 缺失 dict 文件报错
        assert!(
            format_sim_mixed("\\cnihao ", &[], true, Some(&path.with_extension("nope"))).is_err()
        );
    }

    fn dict_bytes_for_test(chars: &PinyinChars, words: &PinyinWords) -> Vec<u8> {
        build_pinyin_pppy(chars, words).unwrap().bytes
    }

    // -----------------------------------------------------------------------
    // T1.9 user-sim
    // -----------------------------------------------------------------------

    #[test]
    fn user_sim_cli_parsing() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let args = v(&["user-sim", "--dir", "D:/u", "--spec", "S:/s.txt", "--quiet"]);
        match parse_cli(&args).unwrap() {
            Cmd::UserSim { dir, spec, quiet } => {
                assert_eq!(dir, PathBuf::from("D:/u"));
                assert_eq!(spec, PathBuf::from("S:/s.txt"));
                assert!(quiet);
            }
            other => panic!("{other:?}"),
        }
        let args = v(&["user-sim", "--spec", "s", "--dir", "d"]);
        match parse_cli(&args).unwrap() {
            Cmd::UserSim { dir, spec, quiet } => {
                assert_eq!(dir, PathBuf::from("d"));
                assert_eq!(spec, PathBuf::from("s"));
                assert!(!quiet);
            }
            other => panic!("{other:?}"),
        }
        assert!(parse_cli(&v(&["user-sim"])).is_err());
        assert!(parse_cli(&v(&["user-sim", "--dir", "a"])).is_err());
        assert!(parse_cli(&v(&["user-sim", "--spec", "b"])).is_err());
        assert!(parse_cli(&v(&["user-sim", "--dir", "a", "--spec"])).is_err());
        assert!(parse_cli(&v(&["user-sim", "--dir", "a", "--spec", "b", "--bogus"])).is_err());
    }

    #[test]
    fn user_sim_spec_parsing() {
        let spec = "\u{feff}# 注释\r\nnow 1000\r\nlearn 你好 wqvb ni'hao 4 # 行尾注释\r\nlearn 词 - - 0x2 1001\r\nupsert 鹏派五笔 eigt peng'pai'wu'bi 5 0x21\r\ndelete 你好 wqvb\r\nflush\r\nrefresh\r\ndump\r\n";
        let ops = parse_user_sim_spec(spec).unwrap();
        assert_eq!(ops.len(), 8);
        assert_eq!(ops[0], UserOp::Now(1000));
        assert_eq!(
            ops[1],
            UserOp::Learn {
                text: "你好".into(),
                code: Some("wqvb".into()),
                pinyin: Some("ni'hao".into()),
                flags: 4,
                now: None
            }
        );
        assert_eq!(
            ops[2],
            UserOp::Learn {
                text: "词".into(),
                code: None,
                pinyin: None,
                flags: 2,
                now: Some(1001)
            }
        );
        assert_eq!(
            ops[3],
            UserOp::Upsert {
                text: "鹏派五笔".into(),
                code: Some("eigt".into()),
                pinyin: Some("peng'pai'wu'bi".into()),
                weight: 5,
                flags: 0x21,
                now: None
            }
        );
        assert_eq!(
            ops[4],
            UserOp::Delete {
                text: "你好".into(),
                code: Some("wqvb".into()),
                now: None
            }
        );
        assert_eq!(ops[5], UserOp::Flush(None));
        assert_eq!(ops[6], UserOp::Refresh);
        assert_eq!(ops[7], UserOp::Dump);

        for (bad, needle) in [
            ("bogus 1", "未知命令"),
            ("now", "now 需要"),
            ("now abc", "now 不是"),
            ("learn 词 wqvb", "learn 需要"),
            ("learn 词 wqvb ni 0xZZ", "flags"),
            ("upsert 词 wqvb ni 5", "upsert 需要"),
            ("delete 词", "delete 需要"),
            ("flush 1 2", "flush 至多"),
            ("refresh x", "refresh 不需要"),
            ("dump x", "dump 不需要"),
        ] {
            let e = parse_user_sim_spec(bad).unwrap_err();
            assert!(e.contains(needle), "bad={bad:?} err={e}");
            assert!(e.contains("第 1 行"), "{e}");
        }
    }

    #[test]
    fn user_sim_end_to_end() {
        let dir = TempDir::new("user_sim");
        let user_dir = dir.path().join("user");
        let spec = dir.path().join("a.spec");
        std::fs::write(
            &spec,
            "\u{feff}# 场景 A\r\nnow 1000\r\nlearn 你好 wqvb ni'hao 4\r\nlearn 你好 wqvb ni'hao 4 1003\r\nupsert 鹏派五笔 eigt peng'pai'wu'bi 5 0x21\r\ndump\r\ndelete 你好 wqvb 1004\r\nflush 1010\r\ndump\r\n",
        )
        .unwrap();
        let out = format_user_sim(&user_dir, &spec, false).unwrap();
        assert!(
            out.contains("> learn 你好 code=wqvb pinyin=ni'hao flags=4 weight=2 seq=2"),
            "{out}"
        );
        assert!(
            out.contains(
                "> upsert 鹏派五笔 code=eigt pinyin=peng'pai'wu'bi weight=5 flags=33 seq=3"
            ),
            "{out}"
        );
        assert!(
            out.contains("> delete 你好 code=wqvb removed_active=true seq=4"),
            "{out}"
        );
        assert!(
            out.contains("state active=2 tombstones=0 revision=3 pending=3 last_flush=1000"),
            "{out}"
        );
        assert!(
            out.contains("entry\t你好\twqvb\tni'hao\t2\t4\t1003\t2"),
            "{out}"
        );
        assert!(
            out.contains("entry\t鹏派五笔\teigt\tpeng'pai'wu'bi\t5\t33\t1000\t3"),
            "{out}"
        );
        assert!(
            out.contains("state active=1 tombstones=1 revision=4 pending=0 last_flush=1010"),
            "{out}"
        );
        assert!(out.contains("tombstone\t你好\twqvb\t1004\t4"), "{out}");
        assert!(
            out.contains(
                "[ok] user-sim ops=8 active=1 tombstones=1 revision=4 pending=0 last_flush=1010"
            ),
            "{out}"
        );

        // 落盘结果：ppwb 可独立校验；墓碑不在快照；用户词条映射正确
        let pw = PpwbDict::open(user_dir.join("user.ppwb")).unwrap();
        assert!(pw.exact_range("wqvb").unwrap().is_empty());
        let r = pw.exact_range("eigt").unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(pw.entry_text(r.start).unwrap(), "鹏派五笔");
        let ent = pw.entry(r.start).unwrap();
        assert_eq!(ent.weight, 5);
        assert_eq!(ent.flags, pp_dict::ENTRY_FLAG_PHRASE);
        assert_eq!(ent.extra, 1000);

        // 第二次调用（新进程）：重开读到状态；quiet 抑制 `>` 回显
        let spec2 = dir.path().join("b.spec");
        std::fs::write(&spec2, "now 1020\ndump\n").unwrap();
        let out2 = format_user_sim(&user_dir, &spec2, true).unwrap();
        assert!(!out2.contains("> "), "{out2}");
        assert!(
            out2.contains("state active=1 tombstones=1 revision=4 pending=0 last_flush=1020"),
            "{out2}"
        );
        assert!(
            out2.contains("entry\t鹏派五笔\teigt\tpeng'pai'wu'bi\t5\t33\t1000\t3"),
            "{out2}"
        );
        assert!(out2.contains("tombstone\t你好\twqvb\t1004\t4"), "{out2}");

        // 运行时错误（非法参数）返回 Err；缺剧本文件返回 Err
        let bad = dir.path().join("bad.spec");
        std::fs::write(&bad, "learn 词 WWW - 4\n").unwrap();
        let e = format_user_sim(&user_dir, &bad, true).unwrap_err();
        assert!(e.contains("learn 词 失败"), "{e}");
        assert!(format_user_sim(&user_dir, &dir.path().join("nope.spec"), true).is_err());
    }
    // T1.11 engine-sim
    #[test]
    fn engine_sim_cli_and_spec_parsing() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let args = v(&[
            "engine-sim",
            "--dir",
            "D:/u",
            "--spec",
            "S:/s.txt",
            "--dict",
            "D:/p.pppy",
            "--quiet",
        ]);
        match parse_cli(&args) {
            Ok(Cmd::EngineSim {
                dir,
                spec,
                dict,
                quiet,
            }) => {
                assert_eq!(dir, PathBuf::from("D:/u"));
                assert_eq!(spec, PathBuf::from("S:/s.txt"));
                assert_eq!(dict, Some(PathBuf::from("D:/p.pppy")));
                assert!(quiet);
            }
            other => panic!("{other:?}"),
        }
        for bad in [
            vec!["engine-sim"],
            vec!["engine-sim", "--dir", "d"],
            vec!["engine-sim", "--spec", "s"],
            vec!["engine-sim", "--dir", "d", "--spec"],
            vec!["engine-sim", "--dir", "d", "--spec", "s", "--bogus"],
        ] {
            assert!(parse_cli(&v(&bad)).is_err(), "{bad:?}");
        }

        let spec = "# comment\nnow 1000\nadvance 5\nkeys wq vb \nchinese on\ndelete 你好 wqvb\nflush\nflush 2000\nset input.auto_phrase=true\ndump\n";
        let cmds = parse_engine_sim_spec(spec).unwrap();
        assert_eq!(
            cmds,
            vec![
                EngineCmd::Now(1000),
                EngineCmd::Advance(5),
                EngineCmd::Keys("wq vb ".to_string()),
                EngineCmd::Chinese(true),
                EngineCmd::Delete {
                    text: "你好".to_string(),
                    code: Some("wqvb".to_string())
                },
                EngineCmd::Flush(None),
                EngineCmd::Flush(Some(2000)),
                EngineCmd::Set("input.auto_phrase".to_string(), "true".to_string()),
                EngineCmd::Dump,
            ]
        );
        // delete 的 `-` = 无码
        let cmds = parse_engine_sim_spec("delete 纯拼音 -\n").unwrap();
        assert_eq!(
            cmds,
            vec![EngineCmd::Delete {
                text: "纯拼音".to_string(),
                code: None
            }]
        );
        // 行尾空格在 keys 中保留；空 keys 允许
        let cmds = parse_engine_sim_spec("keys \nkeyz a\n").unwrap_err();
        assert!(cmds.contains("未知命令"), "{cmds}");
        for bad in [
            "now\n",
            "now abc\n",
            "advance -1\n",
            "chinese maybe\n",
            "delete onlyword\n",
            "flush xyz\n",
            "set novalue\n",
            "set =v\n",
            "dump extra\n",
        ] {
            assert!(parse_engine_sim_spec(bad).is_err(), "spec={bad:?}");
        }
        // 空 keys 行（仅分隔空格）合法
        assert_eq!(
            parse_engine_sim_spec("keys \n").unwrap(),
            vec![EngineCmd::Keys(String::new())]
        );
    }

    #[test]
    fn engine_sim_real_run_phrase_pinyin_and_dump() {
        let td = TempDir::new("engine_sim");
        let user_dir = td.path().join("u");
        let spec_path = td.path().join("a.spec");
        std::fs::write(
            &spec_path,
            "now 1000\nchinese on\nset input.auto_phrase=true\nkeys wq vb \ndump\nkeys nihao \ndump\n",
        )
        .unwrap();
        let out = format_engine_sim(&user_dir, &spec_path, None, true).unwrap();
        assert!(!out.contains("> "), "{out}");
        // 自动造词 你好（wqvb / ni'hao / weight 1 / flags 2|8=10）
        assert!(
            out.contains("effect\tauto_phrase\t你好\twqvb\tni'hao\t1\t1000\t1"),
            "{out}"
        );
        assert!(
            out.contains("entry\t你好\twqvb\tni'hao\t1\t10\t1000\t"),
            "{out}"
        );
        // 拼音选择学习：你好（from_pinyin=1）；再次学习同词导致权重变化? 这里 nihao 首次
        assert!(
            out.contains("effect\tlearned\t你好\twqvb\tni'hao\t1\t1000"),
            "{out}"
        );
        assert!(out.contains("# text=你好你好"), "{out}");
        assert!(out.contains("# events=12 commits=3 beeps=0"), "{out}");
        assert!(
            out.contains("[ok] engine-sim cmds=7 keys=12 commits=3"),
            "{out}"
        );
        // 第二次 dump 后效果列表已清空（自上次 dump 起）
        let dumps: Vec<&str> = out.split("# text=").collect();
        assert_eq!(dumps.len(), 2, "{out}");

        // 非 quiet 输出逐步行与效果行
        let out_v = format_engine_sim(&user_dir, &spec_path, None, false).unwrap();
        assert!(out_v.contains("> chinese on"), "{out_v}");
        assert!(out_v.contains("> set input.auto_phrase=true"), "{out_v}");
        assert!(out_v.contains("effect learned"), "{out_v}");
        assert!(out_v.contains("effect auto_phrase"), "{out_v}");

        // 坏剧本/缺文件报错
        let bad = td.path().join("bad.spec");
        std::fs::write(&bad, "now x\n").unwrap();
        assert!(format_engine_sim(&user_dir, &bad, None, true).is_err());
        assert!(format_engine_sim(&user_dir, &td.path().join("nope.spec"), None, true).is_err());
    }
}
