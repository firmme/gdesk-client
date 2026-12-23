//! Inventory only approved local shell roots. Never run a shortcut or controller text.
use super::{Window, default_desktop, list_visible};
use anyhow::{Result, anyhow, ensure};
use protocol::app_window::{CatalogApp, MAX_ICON_BYTES, valid_catalog_id};
#[cfg(test)]
use protocol::app_window::MAX_APPS;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf, Prefix},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
            GetDIBits, GetObjectW,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
            CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
        },
        UI::Shell::{
            AO_NONE, ApplicationActivationManager, BHID_EnumItems, FOLDERID_CommonPrograms,
            FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
            IApplicationActivationManager, IEnumShellItems, IShellItem, IShellItemImageFactory,
            IShellLinkW, KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHGetKnownFolderPath,
            SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, SIIGBF_ICONONLY, ShellLink,
        },
    },
    core::{GUID, Interface, PCWSTR, PWSTR},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Storage::{FileSystem::GetDriveTypeW, Packaging::Appx::GetApplicationUserModelId},
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::GetForegroundWindow,
};

struct ShellApartment;
impl ShellApartment {
    fn init() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for ShellApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Clone, Debug)]
enum Launch {
    Executable(PathBuf),
    Packaged(String),
}

impl Launch {
    fn key(&self) -> String {
        match self {
            Self::Executable(path) => format!("exe:{}", path.to_string_lossy().to_lowercase()),
            Self::Packaged(aumid) => format!("aumid:{}", aumid.to_lowercase()),
        }
    }

    fn spawn(&self) -> Result<()> {
        match self {
            Self::Executable(exe) => {
                // CreateProcess does not offer elevation or interpret a shell verb.
                std::process::Command::new(exe)
                    .current_dir(
                        exe.parent()
                            .ok_or_else(|| anyhow!("Invalid program path"))?,
                    )
                    .spawn()
                    .map_err(|_| {
                        anyhow!("无法启动选中的应用；请检查应用是否已安装或要求管理员权限。")
                    })?;
            }
            Self::Packaged(aumid) => {
                let aumid = crate::desktop::wide(aumid);
                unsafe {
                    let manager: IApplicationActivationManager =
                        CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
                    manager.ActivateApplication(PCWSTR(aumid.as_ptr()), PCWSTR::null(), AO_NONE)?;
                }
            }
        }
        Ok(())
    }

    fn owns(&self, pid: u32) -> bool {
        let Some(process) = Process::open(pid) else {
            return false;
        };
        match self {
            Self::Executable(path) => process.image().is_some_and(|image| {
                image
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
                    || image
                        .canonicalize()
                        .is_ok_and(|image| image.as_os_str() == path.as_os_str())
            }),
            Self::Packaged(aumid) => process
                .aumid()
                .is_some_and(|v| v.eq_ignore_ascii_case(aumid)),
        }
    }
}

struct Process(HANDLE);
impl Process {
    fn open(id: u32) -> Option<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
        (!handle.is_null()).then(|| Self(handle))
    }

    fn image(&self) -> Option<PathBuf> {
        let mut buf = [0; 32768];
        let mut len = buf.len() as u32;
        (unsafe { QueryFullProcessImageNameW(self.0, 0, buf.as_mut_ptr(), &mut len) } != 0)
            .then(|| PathBuf::from(OsString::from_wide(&buf[..len as usize])))
    }

    fn aumid(&self) -> Option<String> {
        let mut buf = [0u16; 513];
        let mut len = buf.len() as u32;
        let ok = unsafe { GetApplicationUserModelId(self.0, &mut len, buf.as_mut_ptr()) } == 0;
        (ok && len > 1 && len <= buf.len() as u32)
            .then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct Entry {
    name: String,
    target: Launch,
    shell_item: Option<IShellItem>,
}
impl Entry {
    fn id(&self) -> String {
        blake3::hash(self.target.key().as_bytes())
            .to_hex()
            .to_string()
    }
}

fn dedup(entries: impl IntoIterator<Item = Entry>) -> Vec<Entry> {
    // Input is in Start menu, Desktop, then AppsFolder preference order.
    // Equal display names are not equal program identities.
    let mut by_identity = BTreeMap::new();
    for entry in entries {
        by_identity.entry(entry.target.key()).or_insert(entry);
    }
    let mut entries: Vec<_> = by_identity.into_values().collect();
    entries.sort_by_cached_key(|e| (e.name.to_lowercase(), e.target.key()));
    entries
}

fn os_text(wide: &[u16]) -> OsString {
    OsString::from_wide(&wide[..wide.iter().position(|c| *c == 0).unwrap_or(wide.len())])
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn drive(path: &Path) -> Option<u8> {
    match path.components().next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
            _ => None,
        },
        _ => None,
    }
}

fn fixed_absolute(path: &Path) -> bool {
    let Some(letter) = drive(path).filter(|_| path.is_absolute()) else {
        return false;
    };
    let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    unsafe { GetDriveTypeW(root.as_ptr()) == 3 } // DRIVE_FIXED; never traverse UNC / mapped drives.
}

fn exclude(name: &str) -> bool {
    let name = name.to_lowercase();
    name.starts_with("unins")
        || ["uninstall", "卸载", "setup", "installer", "安装程序"]
            .iter()
            .any(|fragment| name.contains(fragment))
}

fn safe_executable(path: &Path) -> Option<PathBuf> {
    const COMMAND_HOSTS: &[&str] = &[
        "cmd",
        "powershell",
        "powershell_ise",
        "pwsh",
        "wscript",
        "cscript",
        "mshta",
        "rundll32",
        "regsvr32",
        "msiexec",
        "wmic",
        "conhost",
        "wt",
        "python",
        "pythonw",
        "py",
        "node",
        "bash",
        "sh",
        "wsl",
        "schtasks",
        "runas",
        "explorer",
        "taskmgr",
        "regedit",
        "control",
    ];
    if !fixed_absolute(path) || !path.extension()?.eq_ignore_ascii_case("exe") {
        return None;
    }
    let path = path.canonicalize().ok()?;
    let basename = path.file_stem()?.to_string_lossy().to_lowercase();
    if !fixed_absolute(&path)
        || !path.is_file()
        || !path.extension()?.eq_ignore_ascii_case("exe")
        || exclude(&basename)
        || COMMAND_HOSTS.contains(&basename.as_str())
        || path
            .to_string_lossy()
            .to_lowercase()
            .contains(r"\windowsapps\")
    {
        return None;
    }
    Some(path)
}

fn name(value: &str) -> Option<String> {
    let s: String = value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    (!s.trim().is_empty() && !exclude(&s)).then_some(s)
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let result = PathBuf::from(OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        fixed_absolute(&result).then_some(result)
    }
}

fn safe_shortcut_arguments(target: &Path, arguments: &std::ffi::OsStr) -> bool {
    arguments.is_empty()
        || (target.file_name().is_some_and(|n| n.eq_ignore_ascii_case("chrome.exe"))
            && matches!(arguments.to_str(), Some("--source-shortcut-location=start-menu" | "--source-shortcut-location=desktop")))
}

// Known shortcut metadata is discarded; remote launch still passes no arguments.
fn from_link(path: &Path, display: String) -> Option<Entry> {
    let mut image_path = [0u16; 32768];
    let mut arguments = [0u16; 32768];
    let lnk = wide_path(path);
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(PCWSTR(lnk.as_ptr()), STGM_READ).ok()?;
        // GetPath alone does not resolve (no network, modal dialog, or installer invocation).
        link.GetPath(&mut image_path, std::ptr::null_mut(), 0)
            .ok()?;
        link.GetArguments(&mut arguments).ok()?;
    }
    let target = safe_executable(&PathBuf::from(os_text(&image_path)))?;
    if !safe_shortcut_arguments(&target, &os_text(&arguments)) {
        return None;
    }
    Some(Entry {
        name: display,
        target: Launch::Executable(target),
        shell_item: None,
    })
}

fn walk(root: &Path, depth: u8, budget: &mut usize, entries: &mut Vec<Entry>) {
    if *budget == 0 {
        return;
    }
    let Ok(children) = std::fs::read_dir(root) else {
        return;
    };
    let mut children: Vec<_> = children.flatten().take(*budget).collect();
    children.sort_unstable_by_key(|entry| entry.file_name());
    for child in children {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(kind) = child.file_type() else {
            continue;
        };
        let path = child.path();
        if kind.is_dir() && !kind.is_symlink() && depth > 0 {
            use std::os::windows::fs::MetadataExt;
            // Do not follow ReparsePoint (junctions or cloud placeholders) out of the approved roots.
            if child
                .metadata()
                .is_ok_and(|m| m.file_attributes() & 0x400 == 0)
            {
                walk(&path, depth - 1, budget, entries);
            }
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
        {
            if let Some(display) = path.file_stem().and_then(|s| name(&s.to_string_lossy())) {
                if let Some(entry) = from_link(&path, display) {
                    entries.push(entry);
                }
            }
        }
    }
}

fn shell_text(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe {
        let result = p.to_string().ok();
        CoTaskMemFree(Some(p.0.cast()));
        result
    }
}

fn packaged_id(text: &str) -> Option<&str> {
    let s = text.rsplit('\\').next()?;
    let (family, app) = s.split_once('!')?;
    let (package, publisher) = family.rsplit_once('_')?;
    (s.len() <= 256
        && !package.is_empty()
        && publisher.len() == 13
        && !app.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-!".contains(&b))
        && !app.contains('!'))
    .then_some(s)
}

fn packaged_apps(out: &mut Vec<Entry>) -> Result<()> {
    unsafe {
        let folder: IShellItem =
            SHCreateItemFromParsingName(windows::core::w!("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        for _ in 0..1024 {
            let mut item = [None];
            let mut count = 0;
            items.Next(&mut item, Some(&mut count))?;
            let Some(item) = item[0].take() else {
                break;
            };
            let Some(parse) = item
                .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
                .ok()
                .and_then(shell_text)
            else {
                continue;
            };
            let Some(aumid) = packaged_id(&parse) else {
                continue;
            };
            let Some(label) = item
                .GetDisplayName(SIGDN_NORMALDISPLAY)
                .ok()
                .and_then(shell_text)
                .and_then(|s| name(&s))
            else {
                continue;
            };
            out.push(Entry {
                name: label,
                target: Launch::Packaged(aumid.to_owned()),
                shell_item: Some(item),
            });
        }
    }
    Ok(())
}

fn entries() -> Vec<Entry> {
    let mut result = Vec::new();
    for (root, depth) in [
        (&FOLDERID_Programs, 4),
        (&FOLDERID_CommonPrograms, 4),
        (&FOLDERID_Desktop, 0),
        (&FOLDERID_PublicDesktop, 0),
    ] {
        if let Some(folder) = known_folder(root) {
            walk(&folder, depth, &mut 1536, &mut result);
        }
    }
    let _ = packaged_apps(&mut result);
    dedup(result)
}

pub(super) fn process_name(pid: u32) -> Option<String> {
    let path = Process::open(pid)?.image()?;
    Some(path.file_stem()?.to_string_lossy().into_owned())
}

pub(super) fn process_icon(pid: u32) -> Option<String> {
    let _com = ShellApartment::init().ok()?;
    let path = Process::open(pid)?.image()?;
    if !fixed_absolute(&path) { return None; }
    let path = wide_path(&path);
    let item = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(path.as_ptr()), None) }.ok()?;
    icon(&item)
}

fn icon(item: &IShellItem) -> Option<String> {
    use image::{ImageEncoder, codecs::png::PngEncoder};
    unsafe {
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let bitmap = factory
            .GetImage(SIZE { cx: 24, cy: 24 }, SIIGBF_ICONONLY)
            .ok()?;
        let mut desc: BITMAP = std::mem::zeroed();
        let ok = GetObjectW(
            bitmap,
            size_of::<BITMAP>() as i32,
            Some((&mut desc as *mut BITMAP).cast()),
        ) != 0;
        let dim = (desc.bmWidth, desc.bmHeight);
        let mut pixels = Vec::new();
        if ok && (1..=32).contains(&dim.0) && (1..=32).contains(&dim.1) {
            let dc = CreateCompatibleDC(None);
            if !dc.is_invalid() {
                let mut info = BITMAPINFO::default();
                info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
                info.bmiHeader.biWidth = dim.0;
                info.bmiHeader.biHeight = -dim.1;
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                info.bmiHeader.biCompression = BI_RGB.0;
                pixels.resize(dim.0 as usize * dim.1 as usize * 4, 0);
                let lines = GetDIBits(
                    dc,
                    bitmap,
                    0,
                    dim.1 as u32,
                    Some(pixels.as_mut_ptr().cast()),
                    &mut info,
                    DIB_RGB_COLORS,
                );
                let _ = DeleteDC(dc);
                if lines != dim.1 {
                    pixels.clear();
                }
            }
        }
        let _ = DeleteObject(bitmap);
        if pixels.is_empty() {
            return None;
        }
        let opaque = pixels.chunks_exact(4).all(|p| p[3] == 0);
        for p in pixels.chunks_exact_mut(4) {
            p.swap(0, 2);
            if opaque {
                p[3] = 255;
            }
        }
        let image = image::RgbaImage::from_raw(dim.0 as u32, dim.1 as u32, pixels)?;
        let mut png = Vec::new();
        for size in [24, 16] {
            let image =
                image::imageops::resize(&image, size, size, image::imageops::FilterType::Triangle);
            png.clear();
            PngEncoder::new(&mut png)
                .write_image(image.as_raw(), size, size, image::ExtendedColorType::Rgba8)
                .ok()?;
            if png.len() <= MAX_ICON_BYTES {
                return Some(hex::encode(&png));
            }
        }
        None
    }
}

pub fn scan_catalog(limit: usize) -> Result<Vec<CatalogApp>> {
    ensure!(default_desktop(), "应用目录需要正常的用户桌面。");
    let _com = ShellApartment::init()?;
    Ok(entries()
        .into_iter()
        .take(limit + 1)
        .map(|entry| {
            let icon_png = match &entry.shell_item {
                    Some(item) => icon(item),
                    None => {
                        let Launch::Executable(path) = &entry.target else {
                            unreachable!()
                        };
                        let path = wide_path(path);
                        let path = path.strip_prefix(&[92, 92, 63, 92]).unwrap_or(&path);
                        unsafe {
                            SHCreateItemFromParsingName::<_, _, IShellItem>(
                                PCWSTR(path.as_ptr()),
                                None,
                            )
                        }
                        .ok()
                        .as_ref()
                        .and_then(icon)
                    }
            };
            CatalogApp {
                id: entry.id(),
                name: entry.name,
                icon_png,
            }
        })
        .collect())
}

fn matching_windows(target: &Launch) -> Result<Vec<Window>> {
    let mut matched = BTreeMap::new();
    Ok(list_visible()?
        .into_iter()
        .filter(|w| *matched.entry(w.pid).or_insert_with(|| target.owns(w.pid)))
        .collect())
}

#[derive(Debug)]
pub struct AmbiguousAppWindows(pub Vec<Window>);

impl std::fmt::Display for AmbiguousAppWindows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("该应用有多个窗口，请使用窗口列表选择。")
    }
}
impl std::error::Error for AmbiguousAppWindows {}

fn choose(windows: Vec<Window>) -> Result<Option<Window>> {
    match windows.len() {
        0 => Ok(None),
        1 => Ok(windows.into_iter().next()),
        _ => {
            let foreground = unsafe { GetForegroundWindow() } as usize as u64;
            if let Some(index) = windows.iter().position(|w| w.id == foreground) {
                Ok(Some(windows[index].clone()))
            } else {
                Err(AmbiguousAppWindows(windows).into())
            }
        }
    }
}

fn restore_unique_minimized(target: &Launch) -> Result<bool> {
    use windows_sys::{
        Win32::{
            Foundation::{HWND, LPARAM},
            Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            UI::WindowsAndMessaging::{
                EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW,
                GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
                SW_RESTORE, ShowWindowAsync, WS_EX_TOOLWINDOW,
            },
        },
        core::BOOL,
    };
    struct Windows<'a> {
        target: &'a Launch,
        matching: BTreeMap<u32, bool>,
        result: Vec<(HWND, u32, u32)>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, state: LPARAM) -> BOOL {
        let state = unsafe { &mut *(state as *mut Windows<'_>) };
        unsafe {
            if IsIconic(hwnd) != 0
                && IsWindowVisible(hwnd) != 0
                && GetWindow(hwnd, GW_OWNER).is_null()
                && GetWindowTextLengthW(hwnd) != 0
                && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
            {
                let mut cloaked = 0u32;
                if DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED as u32,
                    (&mut cloaked as *mut u32).cast(),
                    4,
                ) < 0
                    || cloaked != 0
                {
                    return 1;
                }
                let mut pid = 0;
                let thread = GetWindowThreadProcessId(hwnd, &mut pid);
                if thread != 0
                    && pid != 0
                    && *state
                        .matching
                        .entry(pid)
                        .or_insert_with(|| state.target.owns(pid))
                {
                    state.result.push((hwnd, pid, thread));
                }
            }
        }
        i32::from(state.result.len() < 2)
    }

    ensure!(default_desktop(), "远程启动需要正常的用户桌面。");
    let mut windows = Windows {
        target,
        matching: BTreeMap::new(),
        result: Vec::new(),
    };
    unsafe {
        let ok = EnumWindows(Some(visit), (&mut windows as *mut Windows<'_>) as LPARAM);
        ensure!(
            ok != 0 || windows.result.len() == 2,
            "无法读取被控端窗口列表。"
        );
        match windows.result.as_slice() {
            [] => Ok(false),
            &[(hwnd, pid, thread)] => {
                let mut current_pid = 0;
                ensure!(
                    default_desktop()
                        && GetWindowThreadProcessId(hwnd, &mut current_pid) == thread
                        && current_pid == pid
                        && target.owns(pid)
                        && IsIconic(hwnd) != 0,
                    "所选应用窗口状态已变化，请重试。"
                );
                ensure!(
                    ShowWindowAsync(hwnd, SW_RESTORE) != 0,
                    "无法恢复已最小化的应用窗口。"
                );
                Ok(true)
            }
            _ => Err(anyhow!(
                "此应用有多个已最小化的窗口，请先恢复要控制的窗口。"
            )),
        }
    }
}

fn non_elevated_host() -> bool {
    use windows_sys::Win32::{
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = std::mem::zeroed();
        let mut bytes = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated == 0
    }
}

pub fn open_app(id: &str) -> Result<Window> {
    ensure!(valid_catalog_id(id), "无效的应用标识。");
    ensure!(default_desktop(), "远程启动需要正常的用户桌面。");
    // Serialize launches so simultaneous requests do not start duplicate instances.
    static LAUNCH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _launch = LAUNCH
        .try_lock()
        .map_err(|_| anyhow!("另一个远程应用正在启动，请稍后重试。"))?;
    let _com = ShellApartment::init()?;
    let entry = entries()
        .into_iter()
        .find(|entry| entry.id() == id)
        .ok_or_else(|| anyhow!("找不到此应用，请重新扫描。"))?;
    if let Some(window) = choose(matching_windows(&entry.target)?)? {
        return Ok(window);
    }
    ensure!(default_desktop(), "远程启动需要正常的用户桌面。");
    if !restore_unique_minimized(&entry.target)? {
        ensure!(
            non_elevated_host(),
            "请以普通用户权限运行 GDesk 后再远程启动应用。"
        );
        entry
            .target
            .spawn()
            .map_err(|_| anyhow!("无法启动此应用，请检查安装状态和权限。"))?;
    }
    let start = Instant::now();
    let mut previous = None;
    while start.elapsed() < Duration::from_secs(10) {
        let selected = choose(matching_windows(&entry.target)?)?;
        match selected {
            Some(window)
                if previous.is_some_and(|(id, stable): (u64, Instant)| {
                    id == window.id && stable.elapsed() >= Duration::from_millis(450)
                }) =>
            {
                return Ok(window);
            }
            Some(window) if previous.is_none_or(|(id, _)| id != window.id) => {
                previous = Some((window.id, Instant::now()))
            }
            None => previous = None,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(125));
    }
    Err(anyhow!(
        "应用已启动，但没有找到可捕获窗口。请打开应用窗口后重试。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_start_dedup_preserves_distinct_installations_with_the_same_title() {
        let entry = |name: &str, path: &str| Entry {
            name: name.into(),
            target: Launch::Executable(path.into()),
            shell_item: None,
        };
        let apps = dedup([
            entry("Editor", r"C:\Apps\Editor.exe"),
            entry("Editor desktop alias", r"c:\apps\editor.exe"),
            entry("Editor", r"D:\Other\Editor.exe"),
        ]);
        assert_eq!(apps.len(), 2);
        assert!(apps.iter().all(|app| app.name == "Editor"));
        assert_ne!(apps[0].id(), apps[1].id());
    }

    #[test]
    fn chrome_shortcut_source_is_not_a_launch_argument() {
        let chrome = Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe");
        for arg in ["--source-shortcut-location=start-menu", "--source-shortcut-location=desktop"] {
            assert!(safe_shortcut_arguments(chrome, arg.as_ref()));
            assert!(!safe_shortcut_arguments(Path::new("another.exe"), arg.as_ref()));
        }
        assert!(!safe_shortcut_arguments(chrome, "--source-shortcut-location=desktop --incognito".as_ref()));
        assert!(!safe_shortcut_arguments(chrome, "https://example.invalid".as_ref()));
    }

    #[test]
    #[ignore = "local GUI7 Chrome shortcut smoke test"]
    fn local_chrome_is_in_scan() -> Result<()> {
        let apps = scan_catalog(protocol::app_window::MAX_SCAN_APPS)?;
        let count = apps.iter().filter(|app| app.name.eq_ignore_ascii_case("Google Chrome")).count();
        ensure!(count == 1, "expected one Chrome entry, found {count} in {} applications", apps.len());
        eprintln!("Chrome present once in {} applications", apps.len());
        Ok(())
    }

    #[test]
    fn validates_packaged_identity_and_excludes_installers() {
        assert_eq!(
            packaged_id(r"::{...}\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            Some("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App")
        );
        assert!(packaged_id(r"C:\Apps\evil.exe").is_none());
        assert!(packaged_id("Microsoft.App_8wekyb3d8bbwe!foo bar").is_none());
        assert!(exclude("Uninstall Example"));
        assert!(exclude("Example 卸载"));
    }

    #[test]
    fn real_shell_shortcuts_from_two_roots_are_deduped_and_arguments_rejected() -> Result<()> {
        let _com = ShellApartment::init()?;
        let temp = tempfile::tempdir()?;
        let start = temp.path().join("start");
        let desktop = temp.path().join("desktop");
        std::fs::create_dir(&start)?;
        std::fs::create_dir(&desktop)?;
        let exe = wide_path(&std::env::current_exe()?);
        let save = |path: &Path, args: Option<&str>| -> Result<()> {
            let name = wide_path(path);
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(PCWSTR(exe.as_ptr()))?;
                if let Some(args) = args {
                    let args = crate::desktop::wide(args);
                    link.SetArguments(PCWSTR(args.as_ptr()))?;
                }
                let file: IPersistFile = link.cast()?;
                file.Save(PCWSTR(name.as_ptr()), true)?;
            }
            Ok(())
        };
        save(&start.join("GDesk fixture.lnk"), None)?;
        save(&desktop.join("GDesk duplicate.lnk"), None)?;
        save(&desktop.join("With arguments.lnk"), Some("--arg"))?;
        std::fs::write(
            desktop.join("Website.url"),
            b"[InternetShortcut]\nURL=https://example.invalid/",
        )?;
        let mut result = Vec::new();
        walk(&start, 4, &mut 20, &mut result);
        walk(&desktop, 0, &mut 20, &mut result);
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|e| e.name != "With arguments"));
        let dedup = dedup(result);
        assert_eq!(dedup.len(), 1);
        assert_eq!(dedup[0].name, "GDesk fixture");
        Ok(())
    }

    #[test]
    #[ignore = "reads installed app names and icons on the interactive user desktop"]
    fn real_shell_catalog_and_unknown_id() -> Result<()> {
        let apps = scan_catalog(MAX_APPS)?;
        ensure!(
            !apps.is_empty(),
            "the shell did not list any installed apps"
        );
        ensure!(
            apps.iter().all(CatalogApp::validate),
            "unbounded app metadata"
        );
        ensure!(
            apps.iter().any(|app| app.icon_png.is_some()),
            "no application icons obtained"
        );
        ensure!(
            open_app(&"0".repeat(64)).is_err(),
            "a stale/unknown ID resolved unexpectedly"
        );
        eprintln!(
            "shell inventory: {} entries, {} with icons",
            apps.len(),
            apps.iter().filter(|a| a.icon_png.is_some()).count()
        );
        Ok(())
    }
}
