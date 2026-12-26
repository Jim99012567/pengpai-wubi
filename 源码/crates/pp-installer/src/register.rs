//! COM / TSF 注册原语（T0.5：`x64`/`x86` 注册表视图、`AddLanguageProfile`/`RegisterProfile` 双 API、
//! 键盘列表安装/移除、幂等注册与完整清理）。
//!
//! 注册表视图一律用 `KEY_WOW64_64KEY` / `KEY_WOW64_32KEY` 显式指定，结果与调用进程位数无关：
//! - `RegView::Native64` → `HKLM\Software\Classes\CLSID\{CLSID}\InprocServer32`（x64 DLL）
//! - `RegView::Wow32`    → `WOW6432Node\Classes\CLSID\{CLSID}\InprocServer32`（x86 DLL）

use crate::ids::{CLSID_TEXT_SERVICE, GUID_PROFILE, LANGID_ZH_CN, TEXT_SERVICE_DESC};
use windows::core::{w, Error, Result, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, E_FAIL, S_OK, WIN32_ERROR,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS,
    KEY_ALL_ACCESS, KEY_READ, KEY_SET_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY, KEY_WRITE,
    REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, ITfCategoryMgr,
    ITfInputProcessorProfileMgr, ITfInputProcessorProfiles, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT, GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
    GUID_TFCAT_TIP_KEYBOARD,
};

/// `register_com_server_view` 依据被注册 DLL 的安装根目录记录的图标候选（`pengpai.ico` /
/// `PengPaiSettings.exe`）；随后 `profile_icon_file` 优先使用，避免从暂存目录执行安装器时
/// 把 IconFile 写成暂存路径。
static PROFILE_ICON_HINT: std::sync::Mutex<Option<std::path::PathBuf>> =
    std::sync::Mutex::new(None);

/// 注册表视图（进程位数无关）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegView {
    Native64,
    Wow32,
}

impl RegView {
    fn flag(self) -> REG_SAM_FLAGS {
        match self {
            Self::Native64 => KEY_WOW64_64KEY,
            Self::Wow32 => KEY_WOW64_32KEY,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Native64 => "x64",
            Self::Wow32 => "x86(WOW6432Node)",
        }
    }
}

/// profile 注册所用的 TSF API。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProfileApi {
    /// `ITfInputProcessorProfiles::AddLanguageProfile`（T0.4 起在用）。
    AddLanguageProfile,
    /// `ITfInputProcessorProfileMgr::RegisterProfile`（可带 `bEnabledByDefault`）。
    RegisterProfile,
}

fn categories() -> [GUID; 4] {
    [
        GUID_TFCAT_TIP_KEYBOARD,
        GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
        GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
        // T2.4：组合串显示属性 provider（ITfDisplayAttributeProvider + GUID_PROP_ATTRIBUTE）
        GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    ]
}

/// `GUID` → `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`（大写，注册表/TSF 字符串格式）。
pub fn guid_string(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

fn win_err(what: &str, code: WIN32_ERROR) -> Error {
    Error::new(E_FAIL, format!("{what} 失败（Win32 错误 {}）", code.0))
}

fn clsid_reg_path() -> String {
    format!(
        "Software\\Classes\\CLSID\\{}",
        guid_string(&CLSID_TEXT_SERVICE)
    )
}

fn profile_reg_path() -> String {
    format!(
        "Software\\Microsoft\\CTF\\TIP\\{}\\LanguageProfile\\0x{:08X}\\{}",
        guid_string(&CLSID_TEXT_SERVICE),
        LANGID_ZH_CN as u32,
        guid_string(&GUID_PROFILE)
    )
}

fn ctf_tip_path() -> String {
    format!(
        "Software\\Microsoft\\CTF\\TIP\\{}",
        guid_string(&CLSID_TEXT_SERVICE)
    )
}

/// `InstallLayoutOrTip` 的输入串：`0x0804:{CLSID}{PROFILE}`。
pub fn layout_or_tip_string() -> String {
    format!(
        "0x{:04X}:{}{}",
        LANGID_ZH_CN,
        guid_string(&CLSID_TEXT_SERVICE),
        guid_string(&GUID_PROFILE)
    )
}

/// HKCU 键盘列表值名（无 `0x` 前缀）：`0804:{CLSID}{PROFILE}`。
pub fn keyboard_list_value_name() -> String {
    format!(
        "{:04X}:{}{}",
        LANGID_ZH_CN,
        guid_string(&CLSID_TEXT_SERVICE),
        guid_string(&GUID_PROFILE)
    )
}

/// HKCU 下该语言（zh-Hans-CN）的键盘列表子键。
fn user_profile_subkey() -> &'static str {
    "Control Panel\\International\\User Profile\\zh-Hans-CN"
}

unsafe fn create_key_ex(root: HKEY, subkey: &str, access: REG_SAM_FLAGS) -> Result<HKEY> {
    let name = HSTRING::from(subkey);
    let mut hkey = HKEY::default();
    let e = unsafe {
        RegCreateKeyExW(
            root,
            &name,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            access,
            None,
            &mut hkey,
            None,
        )
    };
    if e != ERROR_SUCCESS {
        return Err(win_err(&format!("创建注册表键 {subkey}"), e));
    }
    Ok(hkey)
}

unsafe fn open_key_ex(root: HKEY, subkey: &str, access: REG_SAM_FLAGS) -> Result<HKEY> {
    let name = HSTRING::from(subkey);
    let mut hkey = HKEY::default();
    let e = unsafe { RegOpenKeyExW(root, &name, None, access, &mut hkey) };
    if e != ERROR_SUCCESS {
        return Err(win_err(&format!("打开注册表键 {subkey}"), e));
    }
    Ok(hkey)
}

unsafe fn set_sz(hkey: HKEY, name: PCWSTR, value: &str) -> Result<()> {
    let mut data: Vec<u16> = value.encode_utf16().collect();
    data.push(0);
    let bytes = unsafe { core::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    let e = unsafe { RegSetValueExW(hkey, name, None, REG_SZ, Some(bytes)) };
    if e != ERROR_SUCCESS {
        return Err(win_err("写注册表值", e));
    }
    Ok(())
}

/// 读取字符串值；`value = None` 表示默认值（`PCWSTR::null()`）。
fn read_sz_ex(
    root: HKEY,
    subkey: &str,
    value: Option<&str>,
    access: REG_SAM_FLAGS,
) -> Option<String> {
    unsafe {
        let Ok(hkey) = open_key_ex(root, subkey, access) else {
            return None;
        };
        let value_name = value.map(HSTRING::from);
        let pcw = value_name
            .as_ref()
            .map_or(PCWSTR::null(), |h| PCWSTR(h.as_ptr()));
        let mut ty = REG_VALUE_TYPE::default();
        let mut size: u32 = 0;
        let mut e = RegQueryValueExW(hkey, pcw, None, Some(&mut ty), None, Some(&mut size));
        if e != ERROR_SUCCESS || size == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        e = RegQueryValueExW(
            hkey,
            pcw,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if e != ERROR_SUCCESS {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    unsafe {
        match open_key_ex(root, subkey, KEY_READ) {
            Ok(k) => {
                let _ = RegCloseKey(k);
                true
            }
            Err(_) => false,
        }
    }
}

/// 写一个视图的 COM 注册：`Software\Classes\CLSID\{CLSID}`（`InprocServer32` 指向对应架构 DLL）。
pub fn register_com_server_view(view: RegView, dll_path: &str) -> Result<()> {
    // LoadLibrary 对正斜杠路径不保证成功：注册表里统一写反斜杠路径。
    let dll_path = dll_path.replace('/', "\\");
    // 记录安装目录图标（DLL 通常在 <root>\x64 或 <root>\x86）：供随后 TSF profile IconFile 使用。
    if let Some(root) = std::path::Path::new(&dll_path)
        .parent()
        .and_then(|p| p.parent())
    {
        for name in ["pengpai.ico", "PengPaiSettings.exe"] {
            let cand = root.join(name);
            if cand.is_file() {
                if let Ok(mut g) = PROFILE_ICON_HINT.lock() {
                    *g = Some(cand);
                }
                break;
            }
        }
    }
    let clsid_path = clsid_reg_path();
    let inproc_path = format!("{clsid_path}\\InprocServer32");
    unsafe {
        let key = create_key_ex(HKEY_LOCAL_MACHINE, &clsid_path, KEY_WRITE | view.flag())?;
        let r1 = set_sz(key, PCWSTR::null(), TEXT_SERVICE_DESC);
        let _ = RegCloseKey(key);
        r1?;

        let key = create_key_ex(HKEY_LOCAL_MACHINE, &inproc_path, KEY_WRITE | view.flag())?;
        let r = set_sz(key, PCWSTR::null(), &dll_path)
            .and_then(|()| set_sz(key, w!("ThreadingModel"), "Apartment"));
        let _ = RegCloseKey(key);
        r?;
    }
    Ok(())
}

/// 删除一个视图的 COM 注册键（整棵 `CLSID\{CLSID}` 子树；不存在视为成功）。
pub fn unregister_com_server_view(view: RegView) -> Result<()> {
    unsafe {
        // 用 KEY_WOW64_* 打开父键，再按相对子键名递归删除，进程位数无关。
        let parent = match open_key_ex(
            HKEY_LOCAL_MACHINE,
            "Software\\Classes\\CLSID",
            KEY_ALL_ACCESS | view.flag(),
        ) {
            Ok(k) => k,
            Err(e) if (e.code().0 as u32 & 0xFFFF) == ERROR_FILE_NOT_FOUND.0 => return Ok(()),
            Err(e) => return Err(e),
        };
        let name = HSTRING::from(guid_string(&CLSID_TEXT_SERVICE));
        let e = RegDeleteTreeW(parent, &name);
        let _ = RegCloseKey(parent);
        if e != ERROR_SUCCESS && e != ERROR_FILE_NOT_FOUND {
            return Err(win_err(&format!("删除 COM 注册键（{}）", view.label()), e));
        }
    }
    Ok(())
}

/// COM 初始化 RAII：仅当本函数实际完成初始化时才在离开作用域时反初始化。
struct ComGuard(bool);

impl ComGuard {
    fn new() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(Error::from(hr))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn register_categories() -> Result<()> {
    unsafe {
        let cat: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        for category in categories() {
            cat.RegisterCategory(&CLSID_TEXT_SERVICE, &category, &CLSID_TEXT_SERVICE)?;
        }
    }
    Ok(())
}

fn unregister_categories() {
    let cat: Option<ITfCategoryMgr> =
        unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER).ok() };
    if let Some(cat) = cat {
        for category in categories() {
            let _ = unsafe {
                cat.UnregisterCategory(&CLSID_TEXT_SERVICE, &category, &CLSID_TEXT_SERVICE)
            };
        }
    }
}

/// 语言配置图标文件：安装目录下的 `pengpai.ico`（优先）或 `PengPaiSettings.exe`（内嵌图标）；
/// 找不到时返回 `None`（注册空路径，与旧行为一致）。
fn profile_icon_file() -> Option<std::path::PathBuf> {
    if let Ok(g) = PROFILE_ICON_HINT.lock() {
        if let Some(p) = g.as_ref() {
            if p.is_file() {
                return Some(p.clone());
            }
        }
    }
    let dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))?;
    for name in ["pengpai.ico", "PengPaiSettings.exe"] {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 注册 TSF profile（按 `api` 选 `AddLanguageProfile` 或 `RegisterProfile`）并注册 4 个类别。
pub fn register_profile_via(api: ProfileApi) -> Result<()> {
    let _com = ComGuard::new()?;
    let icon_path = profile_icon_file();
    unsafe {
        // TSF 会按长度读描述并在其后做窄字符串处理：缓冲区末尾保留 NUL，长度按不含 NUL 传入。
        let mut desc: Vec<u16> = TEXT_SERVICE_DESC.encode_utf16().collect();
        desc.push(0);
        let desc_arg = &desc[..desc.len() - 1];
        // 图标路径（自定义盘符安装时由 pengpai-installer 同目录解析）；保留结尾 NUL，长度不含 NUL。
        // 没有可用图标时仍传 1 个 NUL，避免空切片产生悬垂指针被 TSF 解引用。
        let icon_buf: Vec<u16> = match &icon_path {
            Some(p) => {
                use std::os::windows::ffi::OsStrExt;
                let mut v: Vec<u16> = p.as_os_str().encode_wide().collect();
                v.push(0);
                v
            }
            None => vec![0u16],
        };
        let icon_arg = if icon_path.is_some() {
            &icon_buf[..icon_buf.len() - 1]
        } else {
            &icon_buf[..]
        };
        match api {
            ProfileApi::AddLanguageProfile => {
                let profiles: ITfInputProcessorProfiles =
                    CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
                profiles.AddLanguageProfile(
                    &CLSID_TEXT_SERVICE,
                    LANGID_ZH_CN,
                    &GUID_PROFILE,
                    desc_arg,
                    icon_arg,
                    0,
                )?;
            }
            ProfileApi::RegisterProfile => {
                let mgr: ITfInputProcessorProfileMgr =
                    CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
                mgr.RegisterProfile(
                    &CLSID_TEXT_SERVICE,
                    LANGID_ZH_CN,
                    &GUID_PROFILE,
                    desc_arg,
                    icon_arg,
                    0,
                    HKL(core::ptr::null_mut()),
                    0,
                    true,
                    0,
                )?;
            }
        }
    }
    register_categories()
}

/// 反注册 profile 与能力类别，并清掉 `CTF\TIP\{CLSID}` 树下 API 未清干净的残留（如 `Category\Item` 空壳）。
pub fn unregister_profile() -> Result<String> {
    let _com = ComGuard::new()?;
    unsafe {
        if let Ok(profiles) = CoCreateInstance::<_, ITfInputProcessorProfiles>(
            &CLSID_TF_InputProcessorProfiles,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            let _ =
                profiles.RemoveLanguageProfile(&CLSID_TEXT_SERVICE, LANGID_ZH_CN, &GUID_PROFILE);
        }
        if let Ok(mgr) = CoCreateInstance::<_, ITfInputProcessorProfileMgr>(
            &CLSID_TF_InputProcessorProfiles,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            let _ = mgr.UnregisterProfile(&CLSID_TEXT_SERVICE, LANGID_ZH_CN, &GUID_PROFILE, 0);
        }
    }
    unregister_categories();

    // API 反注册后仍可能残留本 CLSID 的空壳键：直接把 CTF\TIP\{CLSID} 整棵删掉（两个注册表视图都试）。
    let mut leftovers = Vec::new();
    for path in [
        ctf_tip_path(),
        format!(
            "Software\\WOW6432Node\\Microsoft\\CTF\\TIP\\{}",
            guid_string(&CLSID_TEXT_SERVICE)
        ),
    ] {
        let name = HSTRING::from(&path);
        let e = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &name) };
        if e != ERROR_SUCCESS && e != ERROR_FILE_NOT_FOUND {
            leftovers.push(format!("{path} → Win32 {}", e.0));
        }
    }
    if leftovers.is_empty() {
        Ok("RemoveLanguageProfile + ProfileMgr::UnregisterProfile + UnregisterCategory×4；CTF TIP 残留已清".into())
    } else {
        Err(Error::new(
            E_FAIL,
            format!(
                "profile/category 已移除，但 CTF 残留清理有失败：{}",
                leftovers.join("; ")
            ),
        ))
    }
}

fn call_install_layout_or_tip(psz: &str) -> Result<()> {
    let list = HSTRING::from(psz);
    unsafe {
        let module = LoadLibraryW(w!("input.dll"))?;
        let Some(proc) = GetProcAddress(module, windows::core::s!("InstallLayoutOrTip")) else {
            return Err(Error::new(E_FAIL, "input.dll 未导出 InstallLayoutOrTip"));
        };
        // HRESULT InstallLayoutOrTip(PCWSTR psz, DWORD dwFlags) —— Win8+ 导出。
        let f: unsafe extern "system" fn(PCWSTR, u32) -> windows::core::HRESULT =
            core::mem::transmute(proc);
        let hr = f(PCWSTR(list.as_ptr()), 0);
        hr.ok()?;
    }
    Ok(())
}

/// 调用系统 `input.dll!InstallLayoutOrTip` 把本输入法加入键盘列表（写入 HKCU 键盘列表值）。
pub fn install_layout_or_tip() -> Result<()> {
    call_install_layout_or_tip(&layout_or_tip_string())
}

fn hkcu_value_exists(subkey: &str, value_name: &str) -> bool {
    unsafe {
        let Ok(hkey) = open_key_ex(HKEY_CURRENT_USER, subkey, KEY_READ) else {
            return false;
        };
        let name = HSTRING::from(value_name);
        let mut ty = REG_VALUE_TYPE::default();
        let e = RegQueryValueExW(hkey, &name, None, Some(&mut ty), None, None);
        let _ = RegCloseKey(hkey);
        e == ERROR_SUCCESS
    }
}

fn delete_hkcu_value(subkey: &str, value_name: &str) -> Result<()> {
    unsafe {
        let hkey = open_key_ex(HKEY_CURRENT_USER, subkey, KEY_SET_VALUE)?;
        let name = HSTRING::from(value_name);
        let e = RegDeleteValueW(hkey, &name);
        let _ = RegCloseKey(hkey);
        if e != ERROR_SUCCESS && e != ERROR_FILE_NOT_FOUND {
            return Err(win_err(&format!("删除 HKCU 值 {value_name}"), e));
        }
    }
    Ok(())
}

/// 从键盘列表移除：先试 `InstallLayoutOrTip("-0x0804:{CLSID}{PROFILE}")`，再核对 HKCU 值；
/// 仍存在则直接删除该值（Win11 26300 实测负号语法返回 S_OK 但不删值，见 docs/tsf-notes.md §9）。
pub fn remove_layout_or_tip() -> Result<String> {
    let minus = format!("-{}", layout_or_tip_string());
    let api = call_install_layout_or_tip(&minus);
    let api_note = match &api {
        Ok(()) => "S_OK".to_string(),
        Err(e) => format!("失败: {e}"),
    };
    let value_name = keyboard_list_value_name();
    let key = user_profile_subkey();
    if !hkcu_value_exists(key, &value_name) {
        return Ok(format!(
            "键盘列表项不在（InstallLayoutOrTip(\"-\")={api_note}）"
        ));
    }
    delete_hkcu_value(key, &value_name)?;
    Ok(format!(
        "InstallLayoutOrTip(\"-\")={api_note} 但未删除 HKCU 值；已直接删除 {key}\\{value_name}"
    ))
}

/// M-06：提升卸载时当前进程 HKCU 可能是管理员账户而原标准用户的 Hive 挂在 HKU 下。
/// 先执行本用户键盘列表移除，再枚举 HKEY_USERS 下已加载用户（跳过 .DEFAULT/*_Classes），
/// 直接删除其同路径键盘列表值；不可访问/未加载的用户 Hive 跳过（不阻塞其它清理）。
fn loaded_user_hive_sids() -> Vec<String> {
    let mut sids: Vec<String> = Vec::new();
    unsafe {
        let mut index = 0u32;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let e = RegEnumKeyExW(
                HKEY_USERS,
                index,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if e == ERROR_NO_MORE_ITEMS {
                break;
            }
            if e != ERROR_SUCCESS {
                break;
            }
            let sid = String::from_utf16_lossy(&buf[..len as usize]);
            if sid != ".DEFAULT" && !sid.ends_with("_Classes") {
                sids.push(sid);
            }
            index += 1;
        }
    }
    sids
}

pub fn remove_layout_or_tip_all_loaded_users() -> Result<String> {
    let mut note = remove_layout_or_tip()?;
    let value_name = keyboard_list_value_name();
    let sub = user_profile_subkey();
    let sids = loaded_user_hive_sids();
    let mut cleaned = 0usize;
    let mut denied = 0usize;
    for sid in sids {
        let subkey = format!("{sid}\\{sub}");
        unsafe {
            match open_key_ex(HKEY_USERS, &subkey, KEY_SET_VALUE) {
                Ok(hkey) => {
                    let name = HSTRING::from(&value_name);
                    let e = RegDeleteValueW(hkey, &name);
                    let _ = RegCloseKey(hkey);
                    if e == ERROR_SUCCESS {
                        cleaned += 1;
                    } else if e != ERROR_FILE_NOT_FOUND {
                        denied += 1;
                    }
                }
                Err(_) => denied += 1,
            }
        }
    }
    if cleaned > 0 || denied > 0 {
        note.push_str(&format!(
            "；其它已加载用户键盘列表已清理={cleaned} 跳过/无键={denied}"
        ));
    }
    Ok(note)
}

/// 当前 HKCU 键盘列表项的值（`REG_DWORD`；不存在返回 None）。实测值：2=经 InstallLayoutOrTip 加入的 TIP，1=系统自带输入法。
pub fn keyboard_list_entry() -> Option<u32> {
    unsafe {
        let Ok(hkey) = open_key_ex(HKEY_CURRENT_USER, user_profile_subkey(), KEY_READ) else {
            return None;
        };
        let name = HSTRING::from(keyboard_list_value_name());
        let mut ty = REG_VALUE_TYPE::default();
        let mut data: u32 = 0;
        let mut size: u32 = 4;
        let e = RegQueryValueExW(
            hkey,
            &name,
            None,
            Some(&mut ty),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if e == ERROR_SUCCESS && ty == REG_DWORD && size == 4 {
            Some(data)
        } else {
            None
        }
    }
}

/// COM 自测：按 CLSID 创建文本服务实例并验证关键接口 QI；释放对象后调用 DLL 的
/// `DllCanUnloadNow`，验证对象计数归零（T2.1 selftest；x86 进程中运行时会加载 x86 DLL 验证 WOW6432Node 注册）。
pub fn com_selftest() -> Result<String> {
    use windows::core::{IUnknown, Interface};
    use windows::Win32::UI::TextServices::{ITfKeyEventSink, ITfTextInputProcessorEx};

    let _com = ComGuard::new()?;
    unsafe {
        let detail = {
            let tip: ITfTextInputProcessorEx = CoCreateInstance::<
                Option<&IUnknown>,
                ITfTextInputProcessorEx,
            >(
                &CLSID_TEXT_SERVICE, None, CLSCTX_INPROC_SERVER
            )
            .map_err(|e| Error::new(e.code(), format!("step1 CoCreateInstance(TIPEx): {e}")))?;
            let unk: IUnknown = tip.cast()?;
            let _key: ITfKeyEventSink = unk
                .cast()
                .map_err(|e| Error::new(e.code(), format!("step2 QI ITfKeyEventSink: {e}")))?;
            format!(
                "CoCreateInstance(ITfTextInputProcessorEx) 成功；QI ITfKeyEventSink 成功（CLSID {}；进程位数 {}）",
                guid_string(&CLSID_TEXT_SERVICE),
                if cfg!(target_pointer_width = "64") { "x64" } else { "x86" }
            )
        };
        // detail 块结束时已释放 key / unk / tip（COM 引用计数归零）。
        let module = GetModuleHandleW(w!("PengPaiTSF.dll"))
            .or_else(|_| GetModuleHandleW(w!("pp_tsf.dll")))
            .map_err(|e| {
                Error::new(
                    e.code(),
                    format!("step3 GetModuleHandleW(PengPaiTSF.dll): {e}"),
                )
            })?;
        let Some(proc) = GetProcAddress(module, windows::core::s!("DllCanUnloadNow")) else {
            return Err(Error::new(
                E_FAIL,
                "step3 GetProcAddress(DllCanUnloadNow) 失败",
            ));
        };
        let can_unload: unsafe extern "system" fn() -> windows::core::HRESULT =
            std::mem::transmute(proc);
        let hr = can_unload();
        if hr != S_OK {
            return Err(Error::new(
                hr,
                format!(
                    "step3 DllCanUnloadNow 返回 {hr:?}（应为 S_OK：对象/LockServer 计数未归零）"
                ),
            ));
        }
        Ok(format!("{detail}；释放后 DllCanUnloadNow=S_OK"))
    }
}

/// 读取当前注册状态摘要（供 CLI `status`；两个注册表视图都读，x64/x86 构建输出一致）。
pub fn status_report() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (view, label) in [(RegView::Native64, "x64"), (RegView::Wow32, "x86")] {
        let inproc = format!("{}\\InprocServer32", clsid_reg_path());
        out.push((
            format!("InprocServer32 ({label})"),
            read_sz_ex(HKEY_LOCAL_MACHINE, &inproc, None, KEY_READ | view.flag())
                .unwrap_or_else(|| "（未注册）".into()),
        ));
    }

    let inproc = format!("{}\\InprocServer32", clsid_reg_path());
    out.push((
        "ThreadingModel".into(),
        read_sz_ex(
            HKEY_LOCAL_MACHINE,
            &inproc,
            Some("ThreadingModel"),
            KEY_READ | KEY_WOW64_64KEY,
        )
        .unwrap_or_else(|| "（无）".into()),
    ));

    out.push((
        "LanguageProfile 描述".into(),
        read_sz_ex(
            HKEY_LOCAL_MACHINE,
            &profile_reg_path(),
            Some("Description"),
            KEY_READ | KEY_WOW64_64KEY,
        )
        .unwrap_or_else(|| "（未注册）".into()),
    ));

    let tip = guid_string(&CLSID_TEXT_SERVICE);
    let mut cats = 0;
    for c in categories() {
        // 实测 win11 26300 的实际布局：CTF\TIP\{CLSID}\Category\Category\{catGuid}\{CLSID}（另有 Item\{CLSID}\{catGuid} 镜像）
        let path = format!(
            "{}\\Category\\Category\\{}\\{tip}",
            ctf_tip_path(),
            guid_string(&c)
        );
        if reg_key_exists(HKEY_LOCAL_MACHINE, &path) {
            cats += 1;
        }
    }
    out.push((
        "Category 已注册".into(),
        format!(
            "{cats}/4（KEYBOARD / IMMERSIVESUPPORT / UIELEMENTENABLED / DISPLAYATTRIBUTEPROVIDER）"
        ),
    ));

    out.push((
        "HKCU 键盘列表项".into(),
        match keyboard_list_entry() {
            Some(v) => format!("{}={v}", keyboard_list_value_name()),
            None => "（不存在）".into(),
        },
    ));
    out.push(("InstallLayoutOrTip 入参".into(), layout_or_tip_string()));
    out
}

/// 是否已存在任何鹏派五笔注册项（COM / profile / 类别 / HKCU 键盘列表任一）。
/// 安装失败回滚时据此决定是否可安全反注册本次新建的注册项。
pub fn has_any_registration() -> bool {
    status_report().iter().any(|(k, v)| {
        (k.starts_with("InprocServer32") && v != "（未注册）")
            || (k.starts_with("LanguageProfile") && v != "（未注册）")
            || (k.starts_with("HKCU 键盘列表项") && v != "（不存在）")
            || (k == "Category 已注册" && !v.starts_with("0/4"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_user_hive_sids_excludes_default_and_classes() {
        // 只读枚举，不修改真实用户注册表；验证 M-06 清理目标的枚举过滤。
        let sids = loaded_user_hive_sids();
        assert!(!sids.is_empty(), "HKEY_USERS 应至少有一个已加载用户 Hive");
        assert!(sids
            .iter()
            .all(|s| s != ".DEFAULT" && !s.ends_with("_Classes")));
        assert!(sids.iter().any(|s| s.starts_with("S-1-5-")));
    }
}
