//! Publish native file clipboard as a single replacement, not as another format
//! alongside an old bitmap, text, or Explorer OLE object.
use anyhow::{Result, ensure};
use std::{os::windows::ffi::OsStrExt, path::PathBuf, ptr::null_mut, time::Duration};
use windows_sys::{w, Win32::{
    Foundation::{GlobalFree, HGLOBAL, HWND},
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData},
        Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
    },
    UI::{Shell::DROPFILES, WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WS_CHILD}},
}};

const CF_HDROP: u32 = 15;

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0); }
    }
}
struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe { CloseClipboard(); }
    }
}
struct Memory(HGLOBAL);
impl Memory {
    fn new(bytes: &[u8]) -> Result<Self> {
        let handle = Self(unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) });
        ensure!(!handle.0.is_null(), "无法分配文件剪贴板内存");
        let p = unsafe { GlobalLock(handle.0) };
        ensure!(!p.is_null(), "无法锁定文件剪贴板内存");
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            GlobalUnlock(handle.0);
        }
        Ok(handle)
    }
    fn publish(&mut self, format: u32) -> Result<()> {
        ensure!(!unsafe { SetClipboardData(format, self.0) }.is_null(), "系统拒绝写入文件剪贴板");
        self.0 = null_mut(); // OS owns the HGLOBAL from here.
        Ok(())
    }
}
impl Drop for Memory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GlobalFree(self.0); }
        }
    }
}

fn wide_list(paths: &[PathBuf]) -> Result<Vec<u8>> {
    ensure!(!paths.is_empty(), "没有可复制的文件");
    let header = DROPFILES { pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: windows_sys::Win32::Foundation::POINT { x: 0, y: 0 }, fNC: 0, fWide: 1 };
    let mut bytes = unsafe { std::slice::from_raw_parts((&header as *const DROPFILES).cast::<u8>(), std::mem::size_of::<DROPFILES>()) }.to_vec();
    for path in paths {
        let abs = path.canonicalize()?;
        let wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
        let wide = wide.strip_prefix(&[92, 92, 63, 92]).unwrap_or(&wide);
        ensure!(wide.len() > 3 && wide[1] == 58 && wide[2] == 92
            && !wide.contains(&0), "无效的本机文件路径");
        for code in wide.iter().copied().chain(Some(0)) {
            bytes.extend_from_slice(&code.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    Ok(bytes)
}

pub(super) fn publish(paths: &[PathBuf], expected: Option<u32>, mark: impl FnOnce(u32)) -> Result<u32> {
    // All fallible allocations and path validation precede EmptyClipboard.
    let mut data = Memory::new(&wide_list(paths)?)?;
    let mut effect = Memory::new(&1u32.to_ne_bytes())?; // DROPEFFECT_COPY
    let format = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    ensure!(format != 0, "无法登记文件剪贴板格式");
    // EmptyClipboard with OpenClipboard(NULL) leaves no owner; use a
    // non-visible message-only window on this worker's desktop instead.
    let hwnd = Window(unsafe { CreateWindowExW(0, w!("STATIC"), w!(""), WS_CHILD, 0, 0, 0, 0,
        HWND_MESSAGE, null_mut(), null_mut(), std::ptr::null()) });
    ensure!(!hwnd.0.is_null(), "无法创建文件剪贴板窗口");
    let mut opened = false;
    for _ in 0..20 {
        if unsafe { OpenClipboard(hwnd.0) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    ensure!(opened, "其他应用正在占用剪贴板，请重试");
    let _open = Open;
    ensure!(expected.is_none_or(|seq| unsafe { GetClipboardSequenceNumber() } == seq),
        "本机剪贴板已改变，未覆盖");
    ensure!(unsafe { EmptyClipboard() } != 0, "系统拒绝清空旧剪贴板");
    // Publish the auxiliary format first; if it fails no stale staged file is exposed.
    effect.publish(format)?;
    data.publish(CF_HDROP)?;
    let seq = unsafe { GetClipboardSequenceNumber() };
    mark(seq);
    Ok(seq)
}

#[cfg(test)]
pub(super) fn assert_native_file_drop() -> Result<()> {
    use windows::core::{HRESULT, Interface};
    use windows::Win32::System::Com::{IDataObject, FORMATETC, DVASPECT_CONTENT, TYMED_HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{IsClipboardFormatAvailable, GetClipboardData};
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn OleInitialize(p: *mut std::ffi::c_void) -> HRESULT;
        fn OleUninitialize();
        fn OleGetClipboard(data: *mut *mut std::ffi::c_void) -> HRESULT;
    }
    struct Ole;
    impl Drop for Ole { fn drop(&mut self) { unsafe { OleUninitialize(); } } }
    unsafe {
        ensure!(IsClipboardFormatAvailable(CF_HDROP) != 0);
        ensure!(IsClipboardFormatAvailable(8) == 0 && IsClipboardFormatAvailable(2) == 0
            && IsClipboardFormatAvailable(17) == 0 && IsClipboardFormatAvailable(13) == 0,
            "旧图像/文本不应残留");
        let format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        ensure!(OpenClipboard(null_mut()) != 0);
        {
            let _open = Open;
            let handle = GetClipboardData(format);
            ensure!(!handle.is_null());
            let ptr = GlobalLock(handle);
            ensure!(!ptr.is_null());
            let effect = ptr.cast::<u32>().read_unaligned();
            GlobalUnlock(handle);
            ensure!(effect == 1);
        }
        OleInitialize(null_mut()).ok()?;
        let _ole = Ole;
        let mut ptr = null_mut();
        OleGetClipboard(&mut ptr).ok()?;
        ensure!(!ptr.is_null());
        let data = IDataObject::from_raw(ptr);
        let fmt = FORMATETC { cfFormat: CF_HDROP as u16, ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        data.QueryGetData(&fmt).ok()?;
        let dib = FORMATETC { cfFormat: 8, ..fmt };
        ensure!(data.QueryGetData(&dib).is_err(), "OLE 仍暴露旧 DIB");
    }
    Ok(())
}
