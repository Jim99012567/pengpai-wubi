//! 注册/反注册/查看状态 CLI（`pengpai-installer.exe`）。
//!
//! 用法（T0.5）：
//!   pengpai-installer register --dll <x64 PengPaiTSF.dll> [--dll-x86 <x86 PengPaiTSF.dll>]
//!                              [--via add|mgr] [--no-list]
//!   pengpai-installer register-machine --dll <x64> [--dll-x86 <x86>] [--via add|mgr]
//!   pengpai-installer register-user
//!   pengpai-installer unregister-machine | unregister-user
//!   pengpai-installer unregister
//!   pengpai-installer selftest
//!   pengpai-installer status
//!
//! `--via add` = `ITfInputProcessorProfiles::AddLanguageProfile`（默认）；`--via mgr` =
//! `ITfInputProcessorProfileMgr::RegisterProfile`。`--no-list` 跳过 `InstallLayoutOrTip`（用于验证
//! 某 API 是否自带键盘列表项）。

use pp_installer::install::{self, InstallOptions, UninstallOptions, VERSION};
use pp_installer::register::{self, ProfileApi, RegView};

fn usage() -> i32 {
    eprintln!("用法:");
    eprintln!(
        "  pengpai-installer install [--source <staging>] [--dest <dir>] [--start-menu-dir <dir>] [--no-register] [--no-shortcuts] [--quiet]"
    );
    eprintln!(
        "  pengpai-installer uninstall [--dest <dir>] [--start-menu-dir <dir>] [--no-unregister] [--no-shortcuts] [--purge-user] [--quiet]"
    );
    eprintln!(
        "  pengpai-installer register --dll <x64 PengPaiTSF.dll> [--dll-x86 <x86 PengPaiTSF.dll>] [--via add|mgr] [--no-list]"
    );
    eprintln!("  pengpai-installer register-machine --dll <x64> [--dll-x86 <x86>] [--via add|mgr]");
    eprintln!("  pengpai-installer register-user");
    eprintln!("  pengpai-installer unregister");
    eprintln!("  pengpai-installer unregister-machine");
    eprintln!("  pengpai-installer unregister-user");
    eprintln!("  pengpai-installer selftest");
    eprintln!("  pengpai-installer status");
    eprintln!("  pengpai-installer version");
    2
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("install") => cmd_install(&args[2..]),
        Some("uninstall") => cmd_uninstall(&args[2..]),
        Some("register") => cmd_register(&args[2..], true),
        Some("register-machine") => cmd_register(&args[2..], false),
        Some("register-user") => cmd_register_user(&args[2..]),
        Some("unregister") => cmd_unregister(true, true),
        Some("unregister-machine") => cmd_unregister(true, false),
        Some("unregister-user") => cmd_unregister(false, true),
        Some("version") => {
            println!("pengpai-installer {VERSION}");
            0
        }
        Some("selftest") => match register::com_selftest() {
            Ok(s) => {
                println!("[ok] {s}");
                0
            }
            Err(e) => {
                eprintln!("[fail] COM 自测: {e}");
                1
            }
        },
        Some("status") => {
            for (k, v) in register::status_report() {
                println!("{k}: {v}");
            }
            0
        }
        _ => usage(),
    }
}

fn arg_value(rest: &[String], i: &mut usize, name: &str) -> Result<String, String> {
    match rest.get(*i + 1) {
        Some(v) => {
            *i += 1;
            Ok(v.clone())
        }
        None => Err(format!("{name} 缺少参数")),
    }
}

fn cmd_install(rest: &[String]) -> i32 {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let mut source: Option<String> = None;
    let mut dest: Option<String> = None;
    let mut start_menu: Option<String> = None;
    let mut register = true;
    let mut shortcuts = true;
    let mut quiet = false;
    let mut i = 0usize;
    while i < rest.len() {
        let a = rest[i].as_str();
        match a {
            "--source" => match arg_value(rest, &mut i, a) {
                Ok(v) => source = Some(v),
                Err(e) => {
                    eprintln!("错误: {e}");
                    return 2;
                }
            },
            "--dest" => match arg_value(rest, &mut i, a) {
                Ok(v) => dest = Some(v),
                Err(e) => {
                    eprintln!("错误: {e}");
                    return 2;
                }
            },
            "--start-menu-dir" => match arg_value(rest, &mut i, a) {
                Ok(v) => start_menu = Some(v),
                Err(e) => {
                    eprintln!("错误: {e}");
                    return 2;
                }
            },
            "--no-register" => register = false,
            "--no-shortcuts" => shortcuts = false,
            "--quiet" | "-q" => quiet = true,
            "/S" => quiet = true,
            other => {
                eprintln!("错误: 未知参数: {other}");
                return 2;
            }
        }
        i += 1;
    }
    let source = source
        .map(std::path::PathBuf::from)
        .or(exe_dir)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let opts = InstallOptions {
        source,
        dest: dest
            .map(std::path::PathBuf::from)
            .unwrap_or_else(install::default_dest_dir),
        start_menu_dir: start_menu
            .map(std::path::PathBuf::from)
            .unwrap_or_else(install::default_start_menu_dir),
        register,
        shortcuts,
        quiet,
    };
    match install::install(&opts) {
        Ok(report) => {
            print!("{}", install::format_install(&report, &opts));
            0
        }
        Err(e) => {
            eprintln!("[fail] install: {e}");
            1
        }
    }
}

fn cmd_uninstall(rest: &[String]) -> i32 {
    // 自卸载重启动子进程：稍等父进程退出释放映像锁，再删除安装目录。
    if std::env::var_os("PP_UNINSTALL_RELAUNCHED").is_some() {
        std::thread::sleep(std::time::Duration::from_millis(600));
    }
    let mut dest: Option<String> = None;
    let mut start_menu: Option<String> = None;
    let mut unregister = true;
    let mut shortcuts = true;
    let mut purge_user = false;
    let mut quiet = false;
    let mut i = 0usize;
    while i < rest.len() {
        let a = rest[i].as_str();
        match a {
            "--dest" => match arg_value(rest, &mut i, a) {
                Ok(v) => dest = Some(v),
                Err(e) => {
                    eprintln!("错误: {e}");
                    return 2;
                }
            },
            "--start-menu-dir" => match arg_value(rest, &mut i, a) {
                Ok(v) => start_menu = Some(v),
                Err(e) => {
                    eprintln!("错误: {e}");
                    return 2;
                }
            },
            "--no-unregister" => unregister = false,
            "--no-shortcuts" => shortcuts = false,
            "--purge-user" => purge_user = true,
            "--keep-user" => purge_user = false,
            "--quiet" | "-q" | "/S" => quiet = true,
            other => {
                eprintln!("错误: 未知参数: {other}");
                return 2;
            }
        }
        i += 1;
    }
    let dest_path = dest
        .clone()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(install::default_dest_dir);
    // 自卸载保护：若当前 exe 位于待删除安装目录（如开始菜单自包含卸载快捷方式），复制到临时目录
    // 重新启动子进程再退出，释放本 exe 映像锁；子进程继承参数与环境（PP_UNINSTALL_RELAUNCHED 防递归）。
    if std::env::var_os("PP_UNINSTALL_RELAUNCHED").is_none() {
        if let Ok(exe) = std::env::current_exe() {
            let exe_abs = install::abs_path(&exe);
            let dest_abs = install::abs_path(&dest_path);
            if exe_abs.starts_with(&dest_abs) {
                let tmp = std::env::temp_dir().join(format!(
                    "PengPaiWubi-uninstaller-{}.exe",
                    std::process::id()
                ));
                match std::fs::copy(&exe_abs, &tmp) {
                    Ok(_) => {
                        let mut args: Vec<String> = vec!["uninstall".to_string()];
                        args.extend(rest.iter().cloned());
                        args.retain(|a| a != "--quiet");
                        let spawned = std::process::Command::new(&tmp)
                            .args(&args)
                            .env("PP_UNINSTALL_RELAUNCHED", "1")
                            .spawn();
                        match spawned {
                            Ok(_) => return 0,
                            Err(e) => eprintln!("[warn] 复制临时卸载器并启动失败: {e}"),
                        }
                    }
                    Err(e) => eprintln!("[warn] 复制临时卸载器失败: {e}"),
                }
            }
        }
    }
    let opts = UninstallOptions {
        dest: dest_path,
        start_menu_dir: start_menu
            .map(std::path::PathBuf::from)
            .unwrap_or_else(install::default_start_menu_dir),
        unregister,
        shortcuts,
        purge_user,
        quiet,
    };
    match install::uninstall(&opts) {
        Ok(report) => {
            print!("{}", install::format_uninstall(&report, &opts));
            0
        }
        Err(e) => {
            eprintln!("[fail] uninstall: {e}");
            1
        }
    }
}

fn cmd_register(rest: &[String], with_user_list: bool) -> i32 {
    let mut dll_x64: Option<String> = None;
    let mut dll_x86: Option<String> = None;
    let mut api = ProfileApi::AddLanguageProfile;
    let mut no_list = false;
    let mut allow_missing = false;

    let mut i = 0;
    while i < rest.len() {
        let a = rest[i].clone();
        match a.as_str() {
            "--dll" => {
                i += 1;
                match rest.get(i) {
                    Some(v) => dll_x64 = Some(v.clone()),
                    None => {
                        eprintln!("--dll 缺少参数");
                        return 2;
                    }
                }
            }
            "--dll-x86" => {
                i += 1;
                match rest.get(i) {
                    Some(v) => dll_x86 = Some(v.clone()),
                    None => {
                        eprintln!("--dll-x86 缺少参数");
                        return 2;
                    }
                }
            }
            "--via" => {
                i += 1;
                api = match rest.get(i).map(String::as_str) {
                    Some("add") => ProfileApi::AddLanguageProfile,
                    Some("mgr") => ProfileApi::RegisterProfile,
                    _ => {
                        eprintln!("--via 仅支持 add|mgr");
                        return 2;
                    }
                };
            }
            "--no-list" => no_list = true,
            // Inno PrepareToInstall 阶段旧文件已改名让位、新文件尚未复制；注册写入最终路径，允许暂时不存在。
            "--allow-missing" => allow_missing = true,
            other => {
                eprintln!("未知参数: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(dll_x64) = dll_x64 else {
        eprintln!("缺少 --dll <x64 PengPaiTSF.dll>");
        return 2;
    };
    if !allow_missing {
        for p in std::iter::once(&dll_x64).chain(dll_x86.iter()) {
            if !std::path::Path::new(p).exists() {
                eprintln!("错误: DLL 不存在: {p}");
                return 1;
            }
        }
    }

    let mut failed = 0;
    match register::register_com_server_view(RegView::Native64, &dll_x64) {
        Ok(()) => println!("[ok]   COM 注册 (x64): CLSID -> {dll_x64}"),
        Err(e) => {
            eprintln!("[fail] COM 注册 (x64): {e}");
            failed += 1;
        }
    }
    if let Some(x86) = &dll_x86 {
        match register::register_com_server_view(RegView::Wow32, x86) {
            Ok(()) => println!("[ok]   COM 注册 (x86/WOW6432Node): CLSID -> {x86}"),
            Err(e) => {
                eprintln!("[fail] COM 注册 (x86/WOW6432Node): {e}");
                failed += 1;
            }
        }
    } else {
        println!("[skip] 未提供 --dll-x86：x86 进程的 COM 注册未写入");
    }

    let api_name = match api {
        ProfileApi::AddLanguageProfile => "AddLanguageProfile",
        ProfileApi::RegisterProfile => "RegisterProfile",
    };
    match register::register_profile_via(api) {
        Ok(()) => println!("[ok]   TSF profile/category 注册（{api_name} + ITfCategoryMgr×3）"),
        Err(e) => {
            eprintln!("[fail] TSF profile 注册: {e}");
            failed += 1;
        }
    }

    if !with_user_list {
        // 机器级注册（Inno 管理员上下文）：只写 HKLM COM/profile；HKCU 键盘列表由 register-user 在原用户上下文写入。
    } else if no_list {
        println!("[skip] --no-list：跳过 InstallLayoutOrTip");
    } else {
        match register::install_layout_or_tip() {
            Ok(()) => println!(
                "[ok]   InstallLayoutOrTip: {}",
                register::layout_or_tip_string()
            ),
            Err(e) => eprintln!("[warn] InstallLayoutOrTip 失败（可稍后重试/手工添加）: {e}"),
        }
    }

    if failed > 0 {
        1
    } else {
        0
    }
}

fn cmd_register_user(rest: &[String]) -> i32 {
    if !rest.is_empty() {
        eprintln!("register-user 不接受参数");
        return 2;
    }
    match register::install_layout_or_tip() {
        Ok(()) => {
            println!(
                "[ok]   InstallLayoutOrTip: {}",
                register::layout_or_tip_string()
            );
            0
        }
        Err(e) => {
            eprintln!("[fail] InstallLayoutOrTip: {e}");
            1
        }
    }
}

fn cmd_unregister(with_machine: bool, with_user: bool) -> i32 {
    let mut failed = 0;
    if with_machine {
        match register::unregister_profile() {
            Ok(note) => println!("[ok]   TSF profile/category: {note}"),
            Err(e) => {
                eprintln!("[fail] 移除 TSF profile: {e}");
                failed += 1;
            }
        }
    }
    if with_user {
        match register::remove_layout_or_tip_all_loaded_users() {
            Ok(note) => println!("[ok]   键盘列表: {note}"),
            Err(e) => {
                eprintln!("[fail] 移除键盘列表项: {e}");
                failed += 1;
            }
        }
    }
    if with_machine {
        for (view, label) in [
            (RegView::Native64, "x64"),
            (RegView::Wow32, "x86/WOW6432Node"),
        ] {
            match register::unregister_com_server_view(view) {
                Ok(()) => println!("[ok]   COM 注册 ({label}) 已删除"),
                Err(e) => {
                    eprintln!("[fail] 删除 COM 注册键 ({label}): {e}");
                    failed += 1;
                }
            }
        }
    }
    if failed > 0 {
        1
    } else {
        0
    }
}
