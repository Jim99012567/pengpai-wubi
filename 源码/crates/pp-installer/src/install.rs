//! T4.1 安装/卸载核心（`pengpai-installer.exe install|uninstall`）。
//!
//! - 文件布局（与开发文档 §2.4 一致）：目标目录下
//!   `x64\PengPaiTSF.dll`、`x86\PengPaiTSF.dll`、`PengPaiSettings.exe`、`PengPaiTray.exe`、
//!   `ppwb-convert.exe`、`pengpai-installer.exe`、`dict\base_wubi86.ppwb`、`dict\base_pinyin.pppy`、
//!   `licenses\*`、可选 `README.md`/`CHANGELOG.md`、标记 `PengPaiWubi.installed`。
//! - 覆盖安装：目标文件被占用时改名 `<name>.old` 后放新文件（旧进程继续运行，下次安装清理 `.old`）。
//! - 注册：x64/x86 COM（`InprocServer32`）、profile/category（`AddLanguageProfile`+`ITfCategoryMgr`）、
//!   键盘列表 `InstallLayoutOrTip`（失败仅告警提示手动添加）；卸载反向清理。
//! - 开始菜单：`%APPDATA%\Microsoft\Windows\Start Menu\Programs\鹏派五笔\` 三个 `.lnk`
//!   （设置/词库管理/卸载；测试可用 `--start-menu-dir` 或 `PP_START_MENU_DIR` 隔离）。
//!   另在用户「启动」文件夹创建 `鹏派五笔托盘.lnk`（指向 `PengPaiTray.exe`；自定义开始菜单目录时
//!   落在其同级 `Startup\`，`PP_STARTUP_DIR` 可显式隔离），卸载/关闭快捷方式时移除并停止托盘进程。
//! - 卸载：默认保留 `%APPDATA%\PengPaiWubi` 用户数据，`--purge-user` 才删除（Inno 卸载页交互询问）。

use crate::register::{self, ProfileApi, RegView};
use std::fs;
use std::path::{Path, PathBuf};
use windows::core::{Interface, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

/// 安装标记文件名（卸载安全校验）。
pub const MARKER_FILE: &str = "PengPaiWubi.installed";
/// 版本（与 workspace 一致）。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Inno Setup 卸载信息键名（Setup `AppId` 对应）。
const INNO_UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{8E1B4F2A-7C3D-4A9E-B6F1-2D5C8E3A9B70}_is1";

/// 读取已记录的原安装目录（Inno `InstallLocation` / `Inno Setup: App Path`），
/// 用于升级时默认沿用原目录（含自定义盘符安装），避免回落 `%ProgramFiles%`。
pub fn remembered_install_dir() -> Option<PathBuf> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_SZ, REG_VALUE_TYPE,
    };
    unsafe fn read_val(
        root: HKEY,
        view: windows::Win32::System::Registry::REG_SAM_FLAGS,
        value: &str,
    ) -> Option<String> {
        let key_name = HSTRING::from(INNO_UNINSTALL_KEY);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, &key_name, Some(0), KEY_READ | view, &mut hkey)
            != windows::Win32::Foundation::ERROR_SUCCESS
        {
            return None;
        }
        let name = HSTRING::from(value);
        let mut ty = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        let mut out = None;
        if RegQueryValueExW(hkey, &name, None, Some(&mut ty), None, Some(&mut len))
            == windows::Win32::Foundation::ERROR_SUCCESS
            && ty == REG_SZ
            && len >= 2
        {
            let mut buf = vec![0u16; (len as usize).div_ceil(2)];
            if RegQueryValueExW(
                hkey,
                &name,
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut len),
            ) == windows::Win32::Foundation::ERROR_SUCCESS
            {
                let n = (len as usize) / 2;
                let s = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
                let s = s.trim_matches('\0').trim().to_string();
                if !s.is_empty() {
                    out = Some(s);
                }
            }
        }
        let _ = RegCloseKey(hkey);
        out
    }
    for (root, view) in [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, KEY_WOW64_64KEY),
    ] {
        for value in ["InstallLocation", "Inno Setup: App Path"] {
            if let Some(s) = unsafe { read_val(root, view, value) } {
                let p = PathBuf::from(s);
                if !p.as_os_str().is_empty() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// 目标目录（缺省：已安装记录的原目录 → `%ProgramFiles%\PengPaiWubi`）。
pub fn default_dest_dir() -> PathBuf {
    if let Some(p) = remembered_install_dir() {
        // InstallLocation / App Path 已是完整安装目录（如 `%ProgramFiles%\PengPaiWubi\`）。
        return p;
    }
    match std::env::var_os("ProgramFiles") {
        Some(p) if !p.is_empty() => PathBuf::from(p).join("PengPaiWubi"),
        _ => PathBuf::from(r"C:\Program Files\PengPaiWubi"),
    }
}

/// 真实默认开始菜单文件夹（不受 `PP_START_MENU_DIR` 影响，用于判断是否自定义目录）。
fn real_start_menu_dir() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(p) if !p.is_empty() => PathBuf::from(p)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("鹏派五笔"),
        _ => PathBuf::from("start-menu").join("鹏派五笔"),
    }
}

/// 开始菜单文件夹（缺省 `%APPDATA%\Microsoft\Windows\Start Menu\Programs\鹏派五笔`）。
pub fn default_start_menu_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("PP_START_MENU_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    real_start_menu_dir()
}

/// 用户「启动」文件夹（`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup`）。
pub fn default_startup_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("PP_STARTUP_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    match std::env::var_os("APPDATA") {
        Some(p) if !p.is_empty() => PathBuf::from(p)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup"),
        _ => PathBuf::from("startup"),
    }
}

/// 本次安装的启动文件夹：显式 `PP_STARTUP_DIR` 优先；自定义开始菜单目录（测试隔离）时用其同级
/// `Startup\`，避免写真实启动项；否则写真实用户启动文件夹。
fn startup_dir_for(opts: &InstallOptions) -> PathBuf {
    if let Some(p) = std::env::var_os("PP_STARTUP_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let menu = abs_path(&opts.start_menu_dir);
    if menu != abs_path(&real_start_menu_dir()) {
        if let Some(parent) = menu.parent() {
            return parent.join("Startup");
        }
    }
    default_startup_dir()
}

/// 用户数据目录（`%APPDATA%\PengPaiWubi`；`PP_USER_DATA_DIR` 可隔离测试）。
fn default_user_data_dir() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(p) if !p.is_empty() => PathBuf::from(p).join("PengPaiWubi"),
        _ => PathBuf::from("PengPaiWubi"),
    }
}

/// 用户数据目录（未受隔离环境变量影响时的默认路径）。
pub fn user_data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("PP_USER_DATA_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    default_user_data_dir()
}

pub fn abs_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    }
}

/// 规范化用于安全边界比较的路径（存在则展开 junction/reparse point；否则词法规范化 `..`）。
fn canonical_for_compare(p: &Path) -> PathBuf {
    let abs = abs_path(p);
    fs::canonicalize(&abs)
        .or_else(|_| std::path::absolute(&abs))
        .unwrap_or(abs)
}

/// 拒绝可能直接删除用户主目录、系统目录、桌面/文档/下载等宽目录或其祖先。
fn is_dangerous_dir(p: &Path) -> bool {
    let c = canonical_for_compare(p);
    if c.parent().is_none() {
        return true;
    }
    let mut forbidden: Vec<PathBuf> = Vec::new();
    for key in [
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "SystemRoot",
        "WINDIR",
    ] {
        if let Some(v) = std::env::var_os(key) {
            if !v.is_empty() {
                forbidden.push(canonical_for_compare(Path::new(&v)));
            }
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        if !profile.is_empty() {
            let p = PathBuf::from(profile);
            for sub in [
                "Desktop",
                "Documents",
                "Downloads",
                "Pictures",
                "Videos",
                "Music",
                "OneDrive",
                "AppData",
            ] {
                forbidden.push(canonical_for_compare(&p.join(sub)));
            }
        }
    }
    forbidden.push(canonical_for_compare(&default_user_data_dir()));
    forbidden.push(canonical_for_compare(
        real_start_menu_dir().parent().unwrap_or(Path::new("")),
    ));
    forbidden.iter().any(|f| &c == f || f.starts_with(&c))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOptions {
    /// 暂存目录（`PengPaiWubi\`：x64/x86/PengPaiSettings.exe/ppwb-convert.exe/...）。
    pub source: PathBuf,
    pub dest: PathBuf,
    pub start_menu_dir: PathBuf,
    pub register: bool,
    pub shortcuts: bool,
    pub quiet: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallReport {
    pub files_copied: usize,
    pub old_replaced: usize,
    pub shortcuts: usize,
    pub registered: bool,
    pub layout_or_tip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallOptions {
    pub dest: PathBuf,
    pub start_menu_dir: PathBuf,
    pub unregister: bool,
    pub shortcuts: bool,
    pub purge_user: bool,
    pub quiet: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UninstallReport {
    pub registry_cleaned: bool,
    pub shortcuts_removed: bool,
    pub files_removed: bool,
    pub user_data_removed: bool,
}

/// 安装暂存目录必需文件（相对 staging → 相对目标，目标同相对路径；DLL 重命名为 `PengPaiTSF.dll`）。
const REQUIRED_FILES: &[(&str, &str)] = &[
    ("x64/PengPaiTSF.dll", "x64/PengPaiTSF.dll"),
    ("x86/PengPaiTSF.dll", "x86/PengPaiTSF.dll"),
    ("PengPaiSettings.exe", "PengPaiSettings.exe"),
    ("PengPaiTray.exe", "PengPaiTray.exe"),
    ("ppwb-convert.exe", "ppwb-convert.exe"),
    ("dict/base_wubi86.ppwb", "dict/base_wubi86.ppwb"),
    ("dict/base_pinyin.pppy", "dict/base_pinyin.pppy"),
    ("dict/base_phrases.pphr", "dict/base_phrases.pphr"),
    ("dict/pinyin_chars.pack", "dict/pinyin_chars.pack"),
    ("dict/base_s2t.tsv", "dict/base_s2t.tsv"),
    ("dict/defaults.ppjb", "dict/defaults.ppjb"),
    ("dict/defaults.ppwb", "dict/defaults.ppwb"),
    ("pengpai.ico", "pengpai.ico"),
];
const OPTIONAL_FILES: &[&str] = &["README.md", "CHANGELOG.md", "pengpai-installer.exe"];

/// 单文件覆盖复制（仅单测保留的历史实现）：目标被占用时改名 `.old` 再复制；安装流程改用 `InstallTx`。
#[cfg(test)]
fn copy_replace(src: &Path, dst: &Path) -> Result<bool, String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
    }
    // 源与目标必须是不同文件（规范化路径后比较），防止自拷贝把源改名破坏。
    if canonical_for_compare(src) == canonical_for_compare(dst) {
        return Err(format!("源与目标相同，拒绝覆盖: {}", src.display()));
    }
    // 先复制到同目录唯一临时文件并校验字节数，全部成功后再替换目标；失败不破坏旧目标。
    let name = dst.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let tmp = dst.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let src_len = fs::metadata(src)
        .map(|m| m.len())
        .map_err(|e| format!("读取源 {} 失败: {e}", src.display()))?;
    fs::copy(src, &tmp).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!(
            "复制 {} → {} 临时文件失败: {e}",
            src.display(),
            dst.display()
        )
    })?;
    if fs::metadata(&tmp).map(|m| m.len()).unwrap_or(u64::MAX) != src_len {
        let _ = fs::remove_file(&tmp);
        return Err(format!("复制 {} 字节数校验失败", dst.display()));
    }
    match fs::rename(&tmp, dst) {
        Ok(()) => Ok(false),
        Err(first) => {
            if !dst.exists() {
                let _ = fs::remove_file(&tmp);
                return Err(format!(
                    "替换 {} 失败: {first}（源 {} 可读且临时复制完整）",
                    dst.display(),
                    src.display()
                ));
            }
            let mut old_os = dst.as_os_str().to_os_string();
            old_os.push(".old");
            let old = PathBuf::from(old_os);
            if let Err(e) = fs::rename(dst, &old) {
                let _ = fs::remove_file(&tmp);
                return Err(format!(
                    "替换 {} 失败（改名 .old 失败: {e}；首次替换错误: {first}）",
                    dst.display()
                ));
            }
            if let Err(e) = fs::rename(&tmp, dst) {
                // 回滚旧目标；若回滚也失败，明确报告旧文件位置。
                let rolled = fs::rename(&old, dst).is_ok();
                let _ = fs::remove_file(&tmp);
                return Err(format!(
                    "替换 {} 失败: {e}；旧文件{}（{}）",
                    dst.display(),
                    if rolled { "已恢复" } else { "保留在" },
                    old.display()
                ));
            }
            let _ = fs::remove_file(&old);
            Ok(true)
        }
    }
}

/// 清理同目录残留 `.old`（旧进程仍占用时忽略，待下次）。
fn cleanup_old(dir: &Path) -> usize {
    let mut n = 0usize;
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file()
                && p.extension().is_some_and(|e| e == "old")
                && fs::remove_file(&p).is_ok()
            {
                n += 1;
            }
        }
    }
    n
}

enum Undo {
    Created(PathBuf),
    Replaced { dst: PathBuf, backup: PathBuf },
}

/// 安装事务：所有被替换的文件先移到安装目录内的唯一回滚目录；失败时逆序恢复。
/// 新文件直接记录、回滚时删除（若被占用则移入回滚目录）；备份成功与失败均保留可诊断路径。
struct InstallTx {
    backup_dir: PathBuf,
    seq: u32,
    undo: Vec<Undo>,
}

impl InstallTx {
    fn new(dest: &Path) -> Result<Self, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let backup_dir = dest.join(format!(".pp-install-backup-{}-{nanos}", std::process::id()));
        fs::create_dir(&backup_dir)
            .map_err(|e| format!("创建安装回滚目录 {} 失败: {e}", backup_dir.display()))?;
        Ok(Self {
            backup_dir,
            seq: 0,
            undo: Vec::new(),
        })
    }

    fn next_id(&mut self) -> u32 {
        self.seq += 1;
        self.seq
    }

    fn backup_existing(&mut self, path: &Path) -> Result<Option<PathBuf>, String> {
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => {
                let id = self.next_id();
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
                let backup = self.backup_dir.join(format!("{id}-{name}"));
                fs::rename(path, &backup)
                    .map_err(|e| format!("备份旧文件 {} 失败: {e}", path.display()))?;
                Ok(Some(backup))
            }
            Ok(_) => Err(format!(
                "目标路径不是普通文件，拒绝替换: {}",
                path.display()
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("检查目标 {} 失败: {e}", path.display())),
        }
    }

    fn record(&mut self, dst: &Path, old: Option<PathBuf>) {
        match old {
            Some(backup) => self.undo.push(Undo::Replaced {
                dst: dst.to_path_buf(),
                backup,
            }),
            None => self.undo.push(Undo::Created(dst.to_path_buf())),
        }
    }

    fn replace_temp(&mut self, tmp: &Path, dst: &Path) -> Result<bool, String> {
        let old = match self.backup_existing(dst) {
            Ok(old) => old,
            Err(e) => {
                let _ = fs::remove_file(tmp);
                return Err(e);
            }
        };
        let replaced = old.is_some();
        if let Err(e) = fs::rename(tmp, dst) {
            let _ = fs::remove_file(tmp);
            if let Some(b) = old {
                return match fs::rename(&b, dst) {
                    Ok(()) => Err(format!("替换 {} 失败: {e}", dst.display())),
                    Err(re) => {
                        let backup_display = b.display().to_string();
                        // 恢复失败：把该备份登记进事务，外层 rollback 会重试并在仍失败时保留备份目录。
                        self.record(dst, Some(b));
                        Err(format!(
                            "替换 {} 失败: {e}；旧文件恢复失败: {re}（备份 {} 已登记回滚）",
                            dst.display(),
                            backup_display
                        ))
                    }
                };
            }
            return Err(format!("替换 {} 失败: {e}", dst.display()));
        }
        self.record(dst, old);
        Ok(replaced)
    }

    fn copy_replace(&mut self, src: &Path, dst: &Path) -> Result<bool, String> {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
        }
        if canonical_for_compare(src) == canonical_for_compare(dst) {
            return Err(format!("源与目标相同，拒绝覆盖: {}", src.display()));
        }
        let id = self.next_id();
        let name = dst.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        let tmp = dst.with_file_name(format!(".{name}.{id}.tmp"));
        let src_len = fs::metadata(src)
            .map(|m| m.len())
            .map_err(|e| format!("读取源 {} 失败: {e}", src.display()))?;
        fs::copy(src, &tmp).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!(
                "复制 {} → {} 临时文件失败: {e}",
                src.display(),
                dst.display()
            )
        })?;
        if fs::metadata(&tmp).map(|m| m.len()).unwrap_or(u64::MAX) != src_len {
            let _ = fs::remove_file(&tmp);
            return Err(format!("复制 {} 字节数校验失败", dst.display()));
        }
        self.replace_temp(&tmp, dst)
    }

    fn write_bytes(&mut self, dst: &Path, bytes: &[u8]) -> Result<(), String> {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
        }
        let id = self.next_id();
        let name = dst.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        let tmp = dst.with_file_name(format!(".{name}.{id}.tmp"));
        fs::write(&tmp, bytes).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("写临时文件 {} 失败: {e}", tmp.display())
        })?;
        self.replace_temp(&tmp, dst).map(|_| ())
    }

    /// 供 COM 直接写文件（.lnk）前备份旧文件并登记回滚；新文件由调用方随后创建。
    fn prepare_replace(&mut self, dst: &Path) -> Result<bool, String> {
        let old = self.backup_existing(dst)?;
        let replaced = old.is_some();
        self.record(dst, old);
        Ok(replaced)
    }

    fn copy_dir_contents(
        &mut self,
        src: &Path,
        dst: &Path,
        report: &mut InstallReport,
    ) -> Result<(), String> {
        fs::create_dir_all(dst).map_err(|e| format!("创建目录 {} 失败: {e}", dst.display()))?;
        let rd = fs::read_dir(src).map_err(|e| format!("读取目录 {} 失败: {e}", src.display()))?;
        for ent in rd {
            let ent = ent.map_err(|e| format!("遍历 {} 失败: {e}", src.display()))?;
            let p = ent.path();
            let to = dst.join(ent.file_name());
            if p.is_dir() {
                self.copy_dir_contents(&p, &to, report)?;
            } else if p.is_file() {
                let old = self.copy_replace(&p, &to)?;
                report.files_copied += 1;
                if old {
                    report.old_replaced += 1;
                }
            }
        }
        Ok(())
    }

    fn commit(self) {
        let _ = fs::remove_dir_all(&self.backup_dir);
    }

    fn rollback(mut self) -> String {
        let mut failures = Vec::new();
        let mut idx = 0usize;
        while let Some(undo) = self.undo.pop() {
            idx += 1;
            match undo {
                Undo::Created(dst) => {
                    if fs::symlink_metadata(&dst).is_ok() && fs::remove_file(&dst).is_err() {
                        let trash = self.backup_dir.join(format!("failed-new-{idx}"));
                        if let Err(e) = fs::rename(&dst, &trash) {
                            failures.push(format!("移除新文件 {} 失败: {e}", dst.display()));
                        }
                    }
                }
                Undo::Replaced { dst, backup } => {
                    if fs::symlink_metadata(&dst).is_ok() {
                        let trash = self.backup_dir.join(format!("failed-replace-{idx}"));
                        if let Err(e) = fs::rename(&dst, &trash) {
                            failures.push(format!("移开新文件 {} 失败: {e}", dst.display()));
                            continue;
                        }
                    }
                    if let Err(e) = fs::rename(&backup, &dst) {
                        failures.push(format!(
                            "恢复旧文件 {} 失败: {e}（备份 {}）",
                            dst.display(),
                            backup.display()
                        ));
                    }
                }
            }
        }
        if failures.is_empty() {
            let _ = fs::remove_dir_all(&self.backup_dir);
            String::new()
        } else {
            format!(
                "；安装回滚未完全成功：{}；备份目录保留在 {}",
                failures.join("；"),
                self.backup_dir.display()
            )
        }
    }
}

/// 创建 `.lnk` 快捷方式（COM `IShellLinkW` + `IPersistFile::Save`）。
fn create_shortcut(
    lnk: &Path,
    target: &Path,
    args: &str,
    description: &str,
    workdir: &Path,
) -> Result<(), String> {
    if let Some(parent) = lnk.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建快捷方式目录 {} 失败: {e}", parent.display()))?;
    }
    let target = abs_path(target);
    let workdir = abs_path(workdir);
    let lnk = abs_path(lnk);
    let co_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let res = (|| -> Result<(), String> {
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("CoCreateInstance(ShellLink) 失败: {e}"))?;
        let wt = wide(&target.to_string_lossy());
        unsafe { link.SetPath(PCWSTR(wt.as_ptr())) }
            .map_err(|e| format!("IShellLink::SetPath 失败: {e}"))?;
        let wd = wide(&workdir.to_string_lossy());
        let _ = unsafe { link.SetWorkingDirectory(PCWSTR(wd.as_ptr())) };
        if !args.is_empty() {
            let wa = wide(args);
            unsafe { link.SetArguments(PCWSTR(wa.as_ptr())) }
                .map_err(|e| format!("IShellLink::SetArguments 失败: {e}"))?;
        }
        let wdesc = wide(description);
        let _ = unsafe { link.SetDescription(PCWSTR(wdesc.as_ptr())) };
        let pf: IPersistFile = link
            .cast()
            .map_err(|e| format!("QI IPersistFile 失败: {e}"))?;
        let wl = wide(&lnk.to_string_lossy());
        unsafe { pf.Save(PCWSTR(wl.as_ptr()), true) }
            .map_err(|e| format!("IPersistFile::Save({}) 失败: {e}", lnk.display()))?;
        Ok(())
    })();
    if co_ok {
        unsafe { CoUninitialize() };
    }
    res
}

fn create_start_menu_shortcuts(opts: &InstallOptions, tx: &mut InstallTx) -> Result<usize, String> {
    let dir = abs_path(&opts.start_menu_dir);
    let dest = abs_path(&opts.dest);
    let settings = dest.join("PengPaiSettings.exe");
    let uninstaller = dest.join("pengpai-installer.exe");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("创建开始菜单目录 {} 失败: {e}", dir.display()))?;
    let mut n = 0usize;
    // 每个 .lnk 在写入前先由事务备份旧文件；后续任一快捷方式失败可整体回滚。
    let p = dir.join("鹏派五笔 设置.lnk");
    tx.prepare_replace(&p)?;
    create_shortcut(&p, &settings, "", "鹏派五笔 设置", &dest)?;
    n += 1;
    let p = dir.join("鹏派五笔 词库管理.lnk");
    tx.prepare_replace(&p)?;
    create_shortcut(&p, &settings, "--page=dict", "鹏派五笔 词库管理", &dest)?;
    n += 1;
    let uninst_args = format!("uninstall --dest \"{}\"", dest.display());
    let p = dir.join("卸载 鹏派五笔.lnk");
    tx.prepare_replace(&p)?;
    create_shortcut(&p, &uninstaller, &uninst_args, "卸载 鹏派五笔", &dest)?;
    n += 1;
    // 用户启动文件夹：登录后自动启动托盘图标（不计入开始菜单 3 项计数）。
    let startup_dir = startup_dir_for(opts);
    let tray = dest.join("PengPaiTray.exe");
    let p = startup_dir.join("鹏派五笔托盘.lnk");
    tx.prepare_replace(&p)?;
    create_shortcut(&p, &tray, "", "鹏派五笔托盘图标", &dest)?;
    Ok(n)
}

fn startup_shortcut_path(opts: &InstallOptions) -> PathBuf {
    startup_dir_for(opts).join("鹏派五笔托盘.lnk")
}

fn remove_startup_shortcut(opts: &InstallOptions) -> Result<bool, String> {
    let p = startup_shortcut_path(opts);
    if p.is_file() {
        fs::remove_file(&p).map_err(|e| format!("删除启动快捷方式 {} 失败: {e}", p.display()))?;
        return Ok(true);
    }
    Ok(false)
}

/// 通知正在运行的托盘实例退出并等待其窗口销毁（避免卸载时 exe 占用）。
fn stop_tray() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};
    unsafe {
        for _ in 0..3 {
            let Ok(hwnd) = FindWindowW(w!("PengPaiTrayWnd"), PCWSTR::null()) else {
                return;
            };
            if hwnd.0.is_null() {
                return;
            }
            let _ = PostMessageW(
                Some(hwnd),
                WM_CLOSE,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
            let mut gone = false;
            for _ in 0..40 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                match FindWindowW(w!("PengPaiTrayWnd"), PCWSTR::null()) {
                    Ok(h) if !h.0.is_null() => {}
                    _ => {
                        gone = true;
                        break;
                    }
                }
            }
            if gone {
                return;
            }
        }
    }
}

/// 执行安装：校验 staging → 事务内复制文件/快捷方式/写 marker → 最后注册 → 成功提交；
/// 任一步失败回滚文件/快捷方式/marker（全新安装且注册失败时尽力清理本次注册）。
pub fn install(opts: &InstallOptions) -> Result<InstallReport, String> {
    let source = abs_path(&opts.source);
    let dest = abs_path(&opts.dest);
    if !source.is_dir() {
        return Err(format!("暂存目录不存在: {}", source.display()));
    }
    let source_c = canonical_for_compare(&source);
    let dest_c = canonical_for_compare(&dest);
    if dest_c == source_c {
        return Err("目标目录不能与暂存目录相同".to_string());
    }
    if dest_c.starts_with(&source_c) || source_c.starts_with(&dest_c) {
        return Err("目标目录与暂存目录不能互相包含".to_string());
    }
    if is_dangerous_dir(&dest) {
        return Err(format!("拒绝安装到高风险目录: {}", dest.display()));
    }
    if dest.parent().is_none() || dest.as_os_str().is_empty() {
        return Err(format!("非法目标目录: {}", dest.display()));
    }
    for (rel, _) in REQUIRED_FILES {
        let p = source.join(rel);
        if !p.is_file() {
            return Err(format!("暂存目录缺少文件: {}", p.display()));
        }
        if fs::metadata(&p).map(|m| m.len()).unwrap_or(0) == 0 {
            return Err(format!("暂存文件为空: {}", p.display()));
        }
    }
    let licenses = source.join("licenses");
    if !licenses.is_dir() {
        return Err(format!("暂存目录缺少 licenses/: {}", licenses.display()));
    }
    let had_registration = opts.register && register::has_any_registration();
    fs::create_dir_all(&dest).map_err(|e| format!("创建安装目录 {} 失败: {e}", dest.display()))?;
    let mut tx = InstallTx::new(&dest)?;
    let result = (|| -> Result<InstallReport, String> {
        let mut report = InstallReport::default();
        for (rel, dst_rel) in REQUIRED_FILES {
            let old = tx.copy_replace(&source.join(rel), &dest.join(dst_rel))?;
            report.files_copied += 1;
            if old {
                report.old_replaced += 1;
            }
        }
        for rel in OPTIONAL_FILES {
            let src = source.join(rel);
            if src.is_file() {
                let old = tx.copy_replace(&src, &dest.join(rel))?;
                report.files_copied += 1;
                if old {
                    report.old_replaced += 1;
                }
            }
        }
        // 若暂存未含安装器自身，使用当前 exe（便于直接从构建产物目录安装）。
        if !dest.join("pengpai-installer.exe").is_file() {
            if let Ok(exe) = std::env::current_exe() {
                if exe.is_file() {
                    let old = tx.copy_replace(&exe, &dest.join("pengpai-installer.exe"))?;
                    report.files_copied += 1;
                    if old {
                        report.old_replaced += 1;
                    }
                }
            }
        }
        tx.copy_dir_contents(&licenses, &dest.join("licenses"), &mut report)?;
        if opts.shortcuts {
            report.shortcuts = create_start_menu_shortcuts(opts, &mut tx)?;
        }
        let marker = format!(
            "product=PengPaiWubi\nversion={VERSION}\narch=x64+x86\nfiles={}\n",
            report.files_copied
        );
        tx.write_bytes(&dest.join(MARKER_FILE), marker.as_bytes())
            .map_err(|e| format!("写安装标记失败: {e}"))?;

        if opts.register {
            let dll64 = dest.join("x64").join("PengPaiTSF.dll");
            let dll86 = dest.join("x86").join("PengPaiTSF.dll");
            let reg_res: Result<Option<String>, String> = (|| {
                register::register_com_server_view(RegView::Native64, &dll64.to_string_lossy())
                    .map_err(|e| format!("COM 注册 (x64) 失败: {e}"))?;
                register::register_com_server_view(RegView::Wow32, &dll86.to_string_lossy())
                    .map_err(|e| format!("COM 注册 (x86) 失败: {e}"))?;
                register::register_profile_via(ProfileApi::AddLanguageProfile)
                    .map_err(|e| format!("TSF profile/category 注册失败: {e}"))?;
                Ok(Some(match register::install_layout_or_tip() {
                    Ok(()) => "ok".to_string(),
                    Err(e) => format!("warn: {e}"),
                }))
            })();
            match reg_res {
                Ok(layout) => {
                    report.registered = true;
                    report.layout_or_tip = layout;
                }
                Err(e) => {
                    // 已有注册（升级或同机其他安装）不擅自反注册；只有此前完全未注册的全新安装才清理本次注册。
                    if !had_registration {
                        let mut cleanup = Vec::new();
                        if let Err(ce) = register::remove_layout_or_tip() {
                            cleanup.push(format!("键盘列表: {ce}"));
                        }
                        if let Err(ce) = register::unregister_profile() {
                            cleanup.push(format!("TSF profile: {ce}"));
                        }
                        if let Err(ce) = register::unregister_com_server_view(RegView::Native64) {
                            cleanup.push(format!("COM x64: {ce}"));
                        }
                        if let Err(ce) = register::unregister_com_server_view(RegView::Wow32) {
                            cleanup.push(format!("COM x86: {ce}"));
                        }
                        if !cleanup.is_empty() {
                            return Err(format!("{e}；注册回滚未完全成功: {}", cleanup.join("；")));
                        }
                    }
                    return Err(e);
                }
            }
        }
        Ok(report)
    })();
    match result {
        Ok(report) => {
            tx.commit();
            let _ = cleanup_old(&dest);
            let _ = cleanup_old(&dest.join("x64"));
            let _ = cleanup_old(&dest.join("x86"));
            Ok(report)
        }
        Err(e) => {
            let rollback = tx.rollback();
            Err(format!("安装失败，已回滚: {e}{rollback}"))
        }
    }
}

fn remove_start_menu_dir(dir: &Path) -> Result<bool, String> {
    let d = abs_path(dir);
    if !d.exists() {
        return Ok(false);
    }
    // 只删除安装器自己创建的 3 个快捷方式；绝不递归删除用户传入目录。
    let mut removed = false;
    for name in [
        "鹏派五笔 设置.lnk",
        "鹏派五笔 词库管理.lnk",
        "卸载 鹏派五笔.lnk",
    ] {
        let p = d.join(name);
        if p.is_file() {
            fs::remove_file(&p).map_err(|e| format!("删除快捷方式 {} 失败: {e}", p.display()))?;
            removed = true;
        }
    }
    // 仅当目录就是默认开始菜单产品目录且已经为空时，才删除空目录；自定义目录保留。
    if d == abs_path(&real_start_menu_dir()) {
        let empty = fs::read_dir(&d)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if empty && fs::remove_dir(&d).is_ok() {
            removed = true;
        }
    }
    Ok(removed)
}

fn looks_like_install_dir(dest: &Path) -> bool {
    let Ok(marker) = fs::read_to_string(dest.join(MARKER_FILE)) else {
        return false;
    };
    let product_ok = marker.lines().any(|l| l.trim() == "product=PengPaiWubi");
    product_ok
        && dest.join("x64").join("PengPaiTSF.dll").is_file()
        && dest.join("x86").join("PengPaiTSF.dll").is_file()
}

/// 执行卸载：反注册 → 开始菜单 → 程序目录 → 用户数据（可选）。
pub fn uninstall(opts: &UninstallOptions) -> Result<UninstallReport, String> {
    let dest = abs_path(&opts.dest);
    // 先校验所有将要删除/反注册的路径，再做任何清理，避免误传路径破坏注册表。
    if !dest.exists() {
        return Err(format!("安装目录不存在，拒绝卸载: {}", dest.display()));
    }
    if is_dangerous_dir(&dest) || !looks_like_install_dir(&dest) {
        return Err(format!(
            "{} 不像鹏派五笔安装目录（需完整 marker 与 x64/x86 DLL），拒绝卸载",
            dest.display()
        ));
    }
    if opts.shortcuts && is_dangerous_dir(&opts.start_menu_dir) {
        return Err(format!(
            "拒绝清理高风险开始菜单目录: {}",
            opts.start_menu_dir.display()
        ));
    }
    let user = abs_path(&user_data_dir());
    if opts.purge_user {
        let default_user = abs_path(&default_user_data_dir());
        if canonical_for_compare(&user) != canonical_for_compare(&default_user)
            || is_dangerous_dir(&user)
        {
            return Err(format!("拒绝清理非默认用户数据目录: {}", user.display()));
        }
    }
    let mut report = UninstallReport::default();
    stop_tray();
    if opts.unregister {
        register::unregister_profile().map_err(|e| format!("移除 TSF profile 失败: {e}"))?;
        match register::remove_layout_or_tip() {
            Ok(_) => {}
            Err(e) => return Err(format!("移除键盘列表项失败: {e}")),
        }
        register::unregister_com_server_view(RegView::Native64)
            .map_err(|e| format!("删除 COM 注册 (x64) 失败: {e}"))?;
        register::unregister_com_server_view(RegView::Wow32)
            .map_err(|e| format!("删除 COM 注册 (x86) 失败: {e}"))?;
        report.registry_cleaned = true;
    }
    if opts.shortcuts {
        let menu_removed = remove_start_menu_dir(&opts.start_menu_dir)?;
        // 卸载选项与安装选项共享 start_menu_dir，用于推导隔离的 Startup 目录。
        let layout_opts = InstallOptions {
            source: dest.clone(),
            dest: dest.clone(),
            start_menu_dir: opts.start_menu_dir.clone(),
            register: false,
            shortcuts: true,
            quiet: true,
        };
        let startup_removed = remove_startup_shortcut(&layout_opts)?;
        report.shortcuts_removed = menu_removed || startup_removed;
    }
    if dest.exists() {
        let mut last_err = None;
        for attempt in 0..10u32 {
            match fs::remove_dir_all(&dest) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 9 {
                        std::thread::sleep(std::time::Duration::from_millis(80));
                    }
                }
            }
        }
        if let Some(e) = last_err {
            return Err(format!("删除安装目录 {} 失败: {e}", dest.display()));
        }
        report.files_removed = true;
    }
    if opts.purge_user && user.exists() {
        fs::remove_dir_all(&user)
            .map_err(|e| format!("删除用户数据 {} 失败: {e}", user.display()))?;
        report.user_data_removed = true;
    }
    Ok(report)
}

/// 输出安装摘要（`quiet` 只输出 `[ok]` 行）。
pub fn format_install(report: &InstallReport, opts: &InstallOptions) -> String {
    let mut out = String::new();
    if !opts.quiet {
        out.push_str(&format!(
            "[info] install source={} dest={} start_menu={}\n",
            abs_path(&opts.source).display(),
            abs_path(&opts.dest).display(),
            abs_path(&opts.start_menu_dir).display()
        ));
    }
    out.push_str(&format!(
        "[ok] install files={} old_replaced={} shortcuts={} registered={} layout_or_tip={} dest={}\n",
        report.files_copied,
        report.old_replaced,
        report.shortcuts,
        u8::from(report.registered),
        report.layout_or_tip.as_deref().unwrap_or("skip"),
        abs_path(&opts.dest).display()
    ));
    out
}

/// 输出卸载摘要。
pub fn format_uninstall(report: &UninstallReport, opts: &UninstallOptions) -> String {
    let mut out = String::new();
    if !opts.quiet {
        out.push_str(&format!(
            "[info] uninstall dest={} start_menu={}\n",
            abs_path(&opts.dest).display(),
            abs_path(&opts.start_menu_dir).display()
        ));
    }
    out.push_str(&format!(
        "[ok] uninstall registry={} shortcuts={} files={} user_data={} dest={}\n",
        u8::from(report.registry_cleaned),
        u8::from(report.shortcuts_removed),
        u8::from(report.files_removed),
        if report.user_data_removed {
            "deleted"
        } else {
            "kept"
        },
        abs_path(&opts.dest).display()
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_paths_and_marker_safety() {
        let d = default_dest_dir();
        assert!(d.ends_with("PengPaiWubi"));
        let dir = std::env::temp_dir().join(format!("pp_inst_t41_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("unrelated.txt"), b"x").unwrap();
        assert!(!looks_like_install_dir(&dir));
        let p = dir.join(MARKER_FILE);
        fs::write(&p, b"product=PengPaiWubi\n").unwrap();
        // 仅 marker 不再视为安装目录；必须同时有 x64/x86 DLL。
        assert!(!looks_like_install_dir(&dir));
        fs::create_dir_all(dir.join("x64")).unwrap();
        fs::create_dir_all(dir.join("x86")).unwrap();
        fs::write(dir.join("x64").join("PengPaiTSF.dll"), b"dll").unwrap();
        fs::write(dir.join("x86").join("PengPaiTSF.dll"), b"dll").unwrap();
        assert!(looks_like_install_dir(&dir));
        fs::remove_file(dir.join("x86").join("PengPaiTSF.dll")).unwrap();
        assert!(!looks_like_install_dir(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_start_menu_only_removes_own_shortcuts_and_keeps_user_files() {
        let root = std::env::temp_dir().join(format!("pp_inst_menu_safe_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("important.txt"), b"keep").unwrap();
        fs::write(root.join("鹏派五笔 设置.lnk"), b"lnk").unwrap();
        fs::write(root.join("unrelated.lnk"), b"keep").unwrap();
        assert!(remove_start_menu_dir(&root).unwrap());
        assert!(root.join("important.txt").is_file());
        assert!(root.join("unrelated.lnk").is_file());
        assert!(!root.join("鹏派五笔 设置.lnk").exists());
        assert!(root.is_dir(), "自定义开始菜单目录不得整目录递归删除");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_replace_creates_parent_and_handles_existing() {
        let root = std::env::temp_dir().join(format!("pp_inst_copy_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src.bin");
        let dst = root.join("sub").join("dst.bin");
        fs::create_dir_all(&root).unwrap();
        fs::write(&src, b"v1").unwrap();
        assert!(!copy_replace(&src, &dst).unwrap());
        assert_eq!(fs::read(&dst).unwrap(), b"v1");
        fs::write(&src, b"v2-longer").unwrap();
        assert!(!copy_replace(&src, &dst).unwrap());
        assert_eq!(fs::read(&dst).unwrap(), b"v2-longer");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shortcut_com_saves_lnk() {
        let root = std::env::temp_dir().join(format!("pp_inst_lnk_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let target = root.join("App.exe");
        fs::write(&target, b"MZ").unwrap();
        let lnk = root.join("测试 快捷方式.lnk");
        create_shortcut(&lnk, &target, "--page=dict", "测试", &root).unwrap();
        let bytes = fs::read(&lnk).unwrap();
        assert!(bytes.len() > 100, "lnk 太小: {}", bytes.len());
        assert_eq!(bytes[0], 0x4C, "Shell Link Header 魔数");
        let _ = fs::remove_dir_all(&root);
    }

    fn make_test_staging(root: &Path) -> PathBuf {
        let staging = root.join("staging");
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(staging.join("licenses")).unwrap();
        for (rel, _) in REQUIRED_FILES {
            let p = staging.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, format!("NEW:{rel}")).unwrap();
        }
        fs::write(staging.join("README.md"), b"NEW README").unwrap();
        fs::write(staging.join("CHANGELOG.md"), b"NEW CHANGELOG").unwrap();
        fs::write(staging.join("pengpai-installer.exe"), b"NEW INSTALLER").unwrap();
        fs::write(staging.join("licenses").join("LICENSE.txt"), b"NEW LICENSE").unwrap();
        staging
    }

    fn tx_opts(staging: &Path, dest: &Path, menu: &Path, shortcuts: bool) -> InstallOptions {
        InstallOptions {
            source: staging.to_path_buf(),
            dest: dest.to_path_buf(),
            start_menu_dir: menu.to_path_buf(),
            register: false,
            shortcuts,
            quiet: true,
        }
    }

    #[test]
    fn install_fresh_failure_rolls_back_all_new_files() {
        let root = std::env::temp_dir().join(format!("pp_inst_tx_fresh_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let staging = make_test_staging(&root);
        let dest = root.join("dest");
        let menu = root.join("menu");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("licenses"), b"blocking-file").unwrap();
        let opts = tx_opts(&staging, &dest, &menu, false);
        let err = install(&opts).unwrap_err();
        assert!(err.contains("安装失败，已回滚"), "{err}");
        assert!(dest.join("licenses").is_file(), "原冲突文件不应被删除");
        assert!(!dest.join(MARKER_FILE).exists(), "失败安装不得留下 marker");
        for (_, dst_rel) in REQUIRED_FILES {
            assert!(!dest.join(dst_rel).exists(), "失败安装残留文件: {dst_rel}");
        }
        assert!(!dest.join("README.md").exists());
        let leftovers: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".pp-install-backup-")
            })
            .collect();
        assert!(leftovers.is_empty(), "回滚后不应残留备份目录");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn install_upgrade_failure_restores_old_files_and_marker() {
        let root = std::env::temp_dir().join(format!("pp_inst_tx_upgrade_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let staging = make_test_staging(&root);
        let dest = root.join("dest");
        let menu = root.join("menu");
        fs::create_dir_all(&dest).unwrap();
        let old_marker = "product=PengPaiWubi\nversion=0.0.0-old\narch=x64+x86\nfiles=12\n";
        fs::write(dest.join(MARKER_FILE), old_marker).unwrap();
        for (rel, dst_rel) in REQUIRED_FILES {
            let p = dest.join(dst_rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, format!("OLD:{rel}")).unwrap();
        }
        // 目标 licenses 为占位文件，使升级在写完前面所有文件后失败。
        fs::write(dest.join("licenses"), b"OLD-LICENSES-FILE").unwrap();
        let opts = tx_opts(&staging, &dest, &menu, false);
        let err = install(&opts).unwrap_err();
        assert!(err.contains("安装失败，已回滚"), "{err}");
        assert_eq!(
            fs::read_to_string(dest.join(MARKER_FILE)).unwrap(),
            old_marker
        );
        for (rel, dst_rel) in REQUIRED_FILES {
            assert_eq!(
                fs::read(dest.join(dst_rel)).unwrap(),
                format!("OLD:{rel}").into_bytes(),
                "旧文件未恢复: {dst_rel}"
            );
        }
        assert_eq!(
            fs::read(dest.join("licenses")).unwrap(),
            b"OLD-LICENSES-FILE"
        );
        assert!(
            !dest.join("README.md").exists(),
            "新建的 README 应随回滚移除"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn install_shortcut_failure_rolls_back_before_marker() {
        let root = std::env::temp_dir().join(format!("pp_inst_tx_shortcut_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let staging = make_test_staging(&root);
        let dest = root.join("dest");
        let menu = root.join("menu-is-file");
        fs::create_dir_all(&root).unwrap();
        fs::write(&menu, b"not-a-directory").unwrap();
        let opts = tx_opts(&staging, &dest, &menu, true);
        let err = install(&opts).unwrap_err();
        assert!(err.contains("开始菜单目录"), "{err}");
        assert!(
            !dest.join(MARKER_FILE).exists(),
            "快捷方式失败不得写 marker"
        );
        for (_, dst_rel) in REQUIRED_FILES {
            assert!(!dest.join(dst_rel).exists(), "快捷方式失败残留: {dst_rel}");
        }
        let _ = fs::remove_dir_all(&root);
    }
}
