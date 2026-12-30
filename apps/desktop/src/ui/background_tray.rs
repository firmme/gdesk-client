//! Windows per-user background mode. It keeps the original GUI process and
//! authenticated connection; no service, additional login or elevated helper.
use eframe::egui;
use std::{cell::Cell, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        Shell::{
            DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
            RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
        },
        WindowsAndMessaging::*,
    },
};

const CALLBACK: u32 = WM_APP + 0x421;
const MENU_DONE: u32 = WM_APP + 0x422;
const SUBCLASS: usize = 0x474454;
const TRAY_ICON: u32 = 1;
// Dedicated timer for a non-modal remote title drag. Never queues historical
// coordinates; every tick reads the current physical cursor position.
const DRAG_TIMER: usize = 0x474455;
#[derive(Clone, Copy)]
struct DragAnchor {
    offset_x: i32,
    offset_y: i32,
}

impl DragAnchor {
    fn new(cursor: POINT, rect: windows_sys::Win32::Foundation::RECT) -> Self {
        Self {
            offset_x: cursor.x - rect.left,
            offset_y: cursor.y - rect.top,
        }
    }

    fn origin(self, cursor: POINT) -> (i32, i32) {
        (cursor.x - self.offset_x, cursor.y - self.offset_y)
    }
}
const OPEN: usize = 1;
const EXIT: usize = 2;
use super::background_common;

struct TrayState {
    model: crate::Shared,
    icon: Cell<bool>,
    close_to_tray: Cell<bool>,
    quitting: Cell<bool>,
    menu_busy: Cell<bool>,
    ending_session: Cell<bool>,
    taskbar_created: u32,
    remote_press: Cell<Option<DragAnchor>>,
    native_caption: Cell<Option<[i32; 4]>>,
    dragging: Cell<bool>,
}

pub(super) struct Background {
    hwnd: HWND,
    tray: Rc<TrayState>,
    enabled: bool,
    autostart: bool,
    subclassed: bool,
}

fn local_caption_allowed(remote_tag: bool, active_controller_or_busy: bool, remote_drag: bool, remote_press: bool) -> bool {
    !remote_tag && !active_controller_or_busy && !remote_drag && !remote_press
}

fn keep_running(enabled: bool, quitting: bool, is_regular_client: bool) -> bool {
    enabled && !quitting && is_regular_client
}

impl Background {
    pub(super) fn new(cc: &eframe::CreationContext<'_>, model: crate::Shared) -> Self {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|handle| match handle.as_raw() {
                RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
                _ => None,
            })
            .unwrap_or(std::ptr::null_mut());
        let enabled = background_common::enabled();
        let autostart = crate::autostart::enabled();
        let taskbar_created =
            unsafe { RegisterWindowMessageW(windows_sys::core::w!("TaskbarCreated")) };
        let mut this = Self {
            hwnd,
            tray: Rc::new(TrayState {
                model,
                icon: Cell::new(false),
                close_to_tray: Cell::new(enabled),
                quitting: Cell::new(false),
                menu_busy: Cell::new(false),
                ending_session: Cell::new(false),
                taskbar_created,
                remote_press: Cell::new(None),
                native_caption: Cell::new(None),
                dragging: Cell::new(false),
            }),
            enabled,
            autostart,
            subclassed: false,
        };
        // The drag hook is needed independently of the background/tray setting.
        this.ensure_subclass();
        this.keep_on_close(); // make the menu discoverable while the main window is open
        this
    }

    // Offline visual test draws the real settings controls without installing a
    // tray icon, hooking the user's window or modifying persisted preferences.
    #[cfg(test)]
    pub(super) fn visual_fixture(cc:&eframe::CreationContext<'_>,model:crate::Shared)->Self{
        use raw_window_handle::{HasWindowHandle,RawWindowHandle};
        let hwnd=cc.window_handle().ok().and_then(|handle| match handle.as_raw(){RawWindowHandle::Win32(handle)=>Some(handle.hwnd.get() as HWND),_=>None}).unwrap_or(std::ptr::null_mut());
        Self{hwnd,tray:Rc::new(TrayState{model,icon:Cell::new(false),close_to_tray:Cell::new(true),quitting:Cell::new(false),menu_busy:Cell::new(false),ending_session:Cell::new(false),taskbar_created:0,remote_press:Cell::new(None),native_caption:Cell::new(None),dragging:Cell::new(false)}),enabled:true,autostart:false,subclassed:false}
    }

    pub(super) fn settings(&mut self, ui: &mut egui::Ui) -> anyhow::Result<()> {
        if self.hwnd.is_null() || !regular_client() {
            return Ok(());
        }
        let mut enabled = self.enabled;
        let changed = ui
            .checkbox(&mut enabled, "关闭主窗口时收入托盘")
            .changed();

        if changed {
            background_common::save(enabled)?;
            self.enabled = enabled;
            self.tray.close_to_tray.set(enabled);
            if enabled {
                self.keep_on_close();
            } else {
                remove_icon(self.hwnd, &self.tray);
            }
        }
        background_common::autostart_settings(ui, &mut self.autostart)?;
        Ok(())
    }

    fn ensure_subclass(&mut self) -> bool {
        if self.hwnd.is_null() || !regular_client() {
            return false;
        }
        if !self.subclassed {
            let context = Rc::as_ptr(&self.tray) as usize;
            self.subclassed =
                unsafe { SetWindowSubclass(self.hwnd, Some(tray_callback), SUBCLASS, context) }
                    != 0;
        }
        self.subclassed
    }

    fn ensure_tray(&mut self) -> bool {
        self.ensure_subclass() && add_icon(self.hwnd, &self.tray)
    }

    /// Only local presses on the actual blank title strip get a native caption.
    /// Keep the existing authenticated remote input path and all title controls.
    pub(super) fn set_native_caption(&self, rect: Option<egui::Rect>, scale: f32) {
        self.tray.native_caption.set(rect.filter(|r| self.subclassed && r.is_positive()).map(|r| [
            (r.left() * scale).ceil() as i32, (r.top() * scale).ceil() as i32,
            (r.right() * scale).floor() as i32, (r.bottom() * scale).floor() as i32,
        ]));
    }

    /// The native move loop can replay old absolute mouse positions for
    /// seconds. Keep ordinary local drags native (Snap, system gestures).
    /// Only an authenticated input event carrying the existing remote tag
    /// takes this non-modal path, and only from the actual blank titlebar.
    pub(super) fn begin_remote_drag(&self) -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        if !self.subclassed
            || self.tray.remote_press.get().is_none()
            || unsafe {
                GetForegroundWindow() != self.hwnd
                    || IsZoomed(self.hwnd) != 0
                    || GetAsyncKeyState(VK_LBUTTON as i32) >= 0
            }
        {
            return false;
        }
        if unsafe { SetTimer(self.hwnd, DRAG_TIMER, 10, None) } == 0 {
            return false;
        }
        self.tray.dragging.set(true);
        update_remote_drag(self.hwnd, &self.tray);
        true
    }

    // Route custom titlebar buttons through the same HWND paths as taskbar actions.
    pub(super) fn window_action(&self, close: bool) -> bool {
        if self.hwnd.is_null() { return false; }
        let (message, param) = if close { (WM_CLOSE, 0) } else { (WM_SYSCOMMAND, SC_MINIMIZE as usize) };
        unsafe { PostMessageW(self.hwnd, message, param, 0) != 0 }
    }

    pub(super) fn start_hidden(&mut self) -> bool {
        if !self.ensure_tray() {
            return false;
        }
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
        true
    }

    pub(super) fn menu_open(&self) -> bool { self.tray.menu_busy.get() }

    pub(super) fn begin_sleep(&self) {
        // The next root-close event must exit eframe, not hide it again.
        self.tray.quitting.set(true);
    }

    pub(super) fn hidden_in_tray(&self) -> bool {
        self.tray.icon.get() && !self.hwnd.is_null() && unsafe { IsWindowVisible(self.hwnd) == 0 }
    }

    /// A close is only intercepted when a usable native tray icon exists.
    pub(super) fn keep_on_close(&mut self) -> bool {
        if self.hwnd.is_null()
            || self.tray.ending_session.get()
            || !keep_running(self.enabled, self.tray.quitting.get(), regular_client())
        {
            return false;
        }
        self.ensure_tray()
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if self.subclassed {
            stop_remote_drag(self.hwnd, &self.tray);
            remove_icon(self.hwnd, &self.tray);
            unsafe { RemoveWindowSubclass(self.hwnd, Some(tray_callback), SUBCLASS) };
        }
    }
}

pub(super) fn regular_client() -> bool {
    !crate::service::is_host() && !crate::admin::elevated() && !crate::desktop::is_system()
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: CALLBACK,
        ..Default::default()
    };
    for (to, from) in data.szTip.iter_mut().zip("GDesk".encode_utf16()) {
        *to = from;
    }
    unsafe {
        // Borrow the branded small window/PE icon, not a generic shell icon.
        data.hIcon = SendMessageW(hwnd, WM_GETICON, ICON_SMALL2 as usize, 0) as _;
        if data.hIcon.is_null() {
            data.hIcon = GetClassLongPtrW(hwnd, GCLP_HICON) as _;
        }
        if data.hIcon.is_null() {
            let module =
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
            data.hIcon = LoadIconW(module, 1usize as *const u16);
        }
        if data.hIcon.is_null() {
            data.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        }
    }
    data
}

fn add_icon(hwnd: HWND, state: &TrayState) -> bool {
    if !state.icon.get() {
        let data = icon_data(hwnd);
        state
            .icon
            .set(!data.hIcon.is_null() && unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0);
    }
    state.icon.get()
}

fn remove_icon(hwnd: HWND, state: &TrayState) {
    if state.icon.replace(false) {
        unsafe { Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd)) };
    }
}

fn restore(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        } else if IsWindowVisible(hwnd) == 0 {
            ShowWindowAsync(hwnd, SW_SHOW);
        }
        if SetForegroundWindow(hwnd) == 0 {
            FlashWindow(hwnd, 1);
        }
    }
}

// A Win32 popup uses a nested modal message loop. Running it inside the
// eframe/winit root window's subclass can re-enter rendering while a viewport
// lock is held, and can leave all session windows unresponsive. Isolate the
// modal loop in a short-lived native thread with its own owner HWND.
fn menu(hwnd: HWND, state: &TrayState) {
    if state.menu_busy.replace(true) {
        return;
    }
    if !launch_menu(hwnd, &state.model, None) {
        state.menu_busy.set(false);
    }
}

#[derive(Default)]
struct MenuControl {
    cancelled: std::sync::atomic::AtomicBool,
    owner: std::sync::atomic::AtomicUsize,
}

impl MenuControl {
    fn cancel(&self) {
        use std::sync::atomic::Ordering;
        self.cancelled.store(true, Ordering::Release);
        let owner = self.owner.load(Ordering::Acquire) as HWND;
        if !owner.is_null() { unsafe { PostMessageW(owner, WM_CANCELMODE, 0, 0) }; }
    }
}

fn launch_menu(hwnd: HWND, model: &crate::Shared,
    control: Option<std::sync::Arc<MenuControl>>) -> bool {
    let root = hwnd as usize;
    let status = crate::desktop::wide(&background_common::status(model));
    let mut at = POINT::default();
    unsafe { GetCursorPos(&mut at) };
    let (x, y) = (at.x, at.y);
    let spawned = std::thread::Builder::new()
        .name("gdesk-tray-menu".into())
        .spawn(move || {
            let choice = native_menu(status, x, y, control.as_deref());
            unsafe { PostMessageW(root as HWND, MENU_DONE, choice, 0) };
        });
    spawned.is_ok()
}

// The owner must have foreground activation for Windows to dismiss the menu
// when the user clicks elsewhere. If activation is refused, do not leave an
// orphan popup. The main application's thread is never blocked by this menu.
fn native_menu(status: Vec<u16>, x: i32, y: i32, control: Option<&MenuControl>) -> usize {
    use std::sync::atomic::Ordering;
    unsafe {
        if control.is_some_and(|c| c.cancelled.load(Ordering::Acquire)) { return 0; }
        let owner = CreateWindowExW(
            WS_EX_TOOLWINDOW, windows_sys::core::w!("STATIC"),
            windows_sys::core::w!("GDesk tray menu"), WS_POPUP,
            x, y, 1, 1, std::ptr::null_mut(), std::ptr::null_mut(),
            std::ptr::null_mut(), std::ptr::null_mut(),
        );
        if owner.is_null() { return 0; }
        if let Some(c) = control { c.owner.store(owner as usize, Ordering::Release); }
        let menu = CreatePopupMenu();
        if menu.is_null() {
            if let Some(c) = control { c.owner.store(0, Ordering::Release); }
            DestroyWindow(owner);
            return 0;
        }
        AppendMenuW(menu, MF_GRAYED, 0, status.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, OPEN, windows_sys::core::w!("打开 GDesk"));
        AppendMenuW(menu, MF_STRING, EXIT, windows_sys::core::w!("退出"));
        ShowWindow(owner, SW_SHOWNOACTIVATE);
        let activated = SetForegroundWindow(owner) != 0 || GetForegroundWindow() == owner;
        #[cfg(test)]
        eprintln!("tray owner activation={activated}, foreground={:?}, owner={:?}", GetForegroundWindow(), owner);
        let choice = if activated && !control.is_some_and(|c| c.cancelled.load(Ordering::Acquire)) {
            TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                x, y, 0, owner, std::ptr::null()) as usize
        } else { 0 };
        DestroyMenu(menu);
        PostMessageW(owner, WM_NULL, 0, 0);
        if let Some(c) = control { c.owner.store(0, Ordering::Release); }
        DestroyWindow(owner);
        choice
    }
}

// A hidden, native Win32 tray window owns no egui/WGPU instance. The
// existing authenticated Tokio runtime and service are not restarted.
const LIGHT_TIMER: usize = 0x474456;
const LIGHT_SUBCLASS: usize = 0x474457;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LightAction { Open, Background, Exit, Unavailable }

struct LightState {
    model: crate::Shared,
    action: Cell<Option<LightAction>>,
    menu_busy: Cell<bool>,
    menu_control: std::cell::RefCell<Option<std::sync::Arc<MenuControl>>>,
    icon: Cell<bool>,
    taskbar_created: u32,
}

fn light_add(hwnd: HWND, state: &LightState) -> bool {
    if !state.icon.get() {
        let data = icon_data(hwnd);
        state.icon.set(!data.hIcon.is_null() && unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0);
    }
    state.icon.get()
}

unsafe extern "system" fn light_callback(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, context: usize,
) -> LRESULT {
    let state = unsafe {
        let ptr = context as *const LightState;
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    match msg {
        crate::instance::LIGHT_WAKE => { state.action.set(Some(LightAction::Open)); return 0; }
        WM_CLOSE => { state.action.set(Some(LightAction::Exit)); return 0; }
        WM_QUERYENDSESSION => return 1,
        WM_ENDSESSION if wparam != 0 => { state.action.set(Some(LightAction::Exit)); return 0; }
        WM_TIMER if wparam == LIGHT_TIMER => return 0,
        MENU_DONE => {
            state.menu_control.borrow_mut().take();
            if state.menu_busy.replace(false) {
                match wparam {
                    OPEN => state.action.set(Some(LightAction::Open)),
                    EXIT => state.action.set(Some(LightAction::Exit)),
                    _ => {}
                }
            }
            return 0;
        }
        CALLBACK if wparam == TRAY_ICON as usize => {
            match lparam as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => state.action.set(Some(LightAction::Open)),
                WM_RBUTTONUP | WM_CONTEXTMENU if !state.menu_busy.replace(true) => {
                    let control = std::sync::Arc::new(MenuControl::default());
                    if launch_menu(hwnd, &state.model, Some(control.clone())) {
                        *state.menu_control.borrow_mut() = Some(control);
                    } else { state.menu_busy.set(false); }
                }
                _ => {}
            }
            return 0;
        }
        _ => {}
    }
    if msg != 0 && msg == state.taskbar_created {
        state.icon.set(false);
        if !light_add(hwnd, &state) { state.action.set(Some(LightAction::Open)); }
        return 0;
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

pub(super) fn idle_model(m: &crate::Model) -> bool {
    m.sessions.is_empty() && m.panels.is_empty() && m.cancellations.is_empty()
        && m.live_links.is_empty() && m.controller.is_none() && m.pending.is_empty()
        && m.outbound_sessions.is_empty() && m.restart_wait.is_empty()
        && m.pending_app_switch.is_none() && m.app_unlock_peer.is_none()
        && m.switch.is_none() && m.auth_url.is_none() && !m.awaiting_pin
        && !m.permit.waiting() && !m.updates.installing && !m.updates.restart
        && !m.updating_host
}

pub(super) fn wait_lightweight(model: &crate::Shared) -> LightAction {
    let state = Rc::new(LightState {
        model: model.clone(), action: Cell::new(None), menu_busy: Cell::new(false),
        menu_control: Default::default(), icon: Cell::new(false),
        taskbar_created: unsafe { RegisterWindowMessageW(windows_sys::core::w!("TaskbarCreated")) },
    });
    unsafe {
        let title = crate::desktop::wide(crate::instance::LIGHT_TITLE);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, windows_sys::core::w!("STATIC"),
            title.as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(),
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        if hwnd.is_null() { return LightAction::Unavailable; }
        let subclassed = SetWindowSubclass(hwnd, Some(light_callback), LIGHT_SUBCLASS,
            Rc::as_ptr(&state) as usize) != 0;
        let result = if subclassed && light_add(hwnd, &state)
            && SetTimer(hwnd, LIGHT_TIMER, 250, None) != 0
        {
            loop {
                if let Some(action) = state.action.get() { break action; }
                // Incoming permission prompts reopen normally. An already
                // authorized session only wakes the hidden GUI/notice.
                if let Ok(m) = model.try_lock() {
                    if m.updates.restart { break LightAction::Exit; }
                    if m.permit.waiting() || m.auth_url.is_some() || m.awaiting_pin {
                        break LightAction::Open;
                    }
                    if !idle_model(&m) { break LightAction::Background; }
                }
                let mut msg = MSG::default();
                let got = GetMessageW(&mut msg, hwnd, 0, 0);
                if got == 0 { break LightAction::Exit; }
                if got < 0 { break LightAction::Unavailable; }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        } else { LightAction::Unavailable };
        if let Some(menu) = state.menu_control.borrow_mut().take() { menu.cancel(); }
        KillTimer(hwnd, LIGHT_TIMER);
        if state.icon.replace(false) { Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd)); }
        if subclassed { RemoveWindowSubclass(hwnd, Some(light_callback), LIGHT_SUBCLASS); }
        DestroyWindow(hwnd);
        result
    }
}

fn stop_remote_drag(hwnd: HWND, state: &TrayState) {
    if state.dragging.replace(false) {
        unsafe { KillTimer(hwnd, DRAG_TIMER) };
    }
    state.remote_press.set(None);
}

fn update_remote_drag(hwnd: HWND, state: &TrayState) {
    if !state.dragging.get() {
        return;
    }
    let Some(anchor) = state.remote_press.get() else { return };
    unsafe {
        // A local intervention, system dialog, or session transition ends
        // the drag instead of moving a window no longer in the foreground.
        if GetForegroundWindow() != hwnd || IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
            stop_remote_drag(hwnd, state);
            return;
        }
        let mut cursor = POINT::default();
        let mut rect = windows_sys::Win32::Foundation::RECT::default();
        if GetCursorPos(&mut cursor) == 0 || GetWindowRect(hwnd, &mut rect) == 0 {
            stop_remote_drag(hwnd, state);
            return;
        }
        let (x, y) = anchor.origin(cursor);
        if (x, y) != (rect.left, rect.top) {
            SetWindowPos(
                hwnd, std::ptr::null_mut(), x, y, 0, 0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

unsafe extern "system" fn tray_callback(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    context: usize,
) -> LRESULT {
    // A native menu can run a nested message loop. Keep state alive even if
    // that loop destroys the window before the callback returns.
    let state = unsafe {
        let pointer = context as *const TrayState;
        Rc::increment_strong_count(pointer);
        Rc::from_raw(pointer)
    };
    match message {
        WM_NCHITTEST => {
            let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            if result == HTCLIENT as LRESULT
                && local_caption_allowed(
                    unsafe { GetMessageExtraInfo() as usize } == crate::privacy_screen::REMOTE_INPUT_TAG,
                    !state.model.try_lock().is_ok_and(|model| model.controller.is_none()),
                    state.dragging.get(),
                    state.remote_press.get().is_some(),
                )
                && let Some([x0, y0, x1, y1]) = state.native_caption.get()
            {
                let mut point = POINT {
                    x: (lparam as u16 as i16) as i32,
                    y: ((lparam >> 16) as u16 as i16) as i32,
                };
                if unsafe { ScreenToClient(hwnd, &mut point) } != 0
                    && point.x >= x0 && point.x < x1 && point.y >= y0 && point.y < y1
                {
                    return HTCAPTION as LRESULT;
                }
            }
            return result;
        }
        WM_SIZE | WM_DPICHANGED => state.native_caption.set(None),
        WM_LBUTTONDOWN => {
            stop_remote_drag(hwnd, &state);
            // Capture the press anchor before egui crosses its drag
            // threshold. This is only a hint: egui still decides whether
            // the pointer is on a draggable blank area or a control.
            if unsafe { GetMessageExtraInfo() as usize } == crate::privacy_screen::REMOTE_INPUT_TAG {
                let mut cursor = POINT::default();
                let mut rect = windows_sys::Win32::Foundation::RECT::default();
                if unsafe { GetCursorPos(&mut cursor) != 0 && GetWindowRect(hwnd, &mut rect) != 0 } {
                    state.remote_press.set(Some(DragAnchor::new(cursor, rect)));
                }
            }
        }
        WM_MOUSEMOVE if state.dragging.get() => update_remote_drag(hwnd, &state),
        WM_TIMER if wparam == DRAG_TIMER => {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
            update_remote_drag(hwnd, &state);
            if unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } >= 0 {
                stop_remote_drag(hwnd, &state);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            update_remote_drag(hwnd, &state);
            stop_remote_drag(hwnd, &state);
        }
        WM_CANCELMODE | WM_KILLFOCUS => stop_remote_drag(hwnd, &state),
        WM_QUERYENDSESSION => state.ending_session.set(true),
        WM_ENDSESSION if wparam == 0 => state.ending_session.set(false),
        WM_CLOSE
            if state.icon.get()
                && state.close_to_tray.get()
                && !state.quitting.get()
                && !state.ending_session.get()
                && state.model.try_lock().is_ok_and(|m| !m.updates.restart) =>
        {
            // Alt+F4 and the taskbar must work even if an active child occludes
            // the root. Only the specific root HWND has this subclass.
            unsafe {
                ShowWindow(hwnd, SW_HIDE);
            }
            return 0;
        }
        _ => {}
    }
    if message == MENU_DONE {
        if state.menu_busy.replace(false) {
            match wparam {
                OPEN => restore(hwnd),
                EXIT => {
                    state.quitting.set(true);
                    restore(hwnd);
                    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                }
                _ => {}
            }
        }
        return 0;
    }
    if message == CALLBACK && wparam == TRAY_ICON as usize {
        match lparam as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => restore(hwnd),
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd, &state),
            _ => {}
        }
        return 0;
    }
    if message == state.taskbar_created && message != 0 && state.icon.replace(false) {
        // Explorer can restart while the main window is hidden.
        if !add_icon(hwnd, &state) {
            restore(hwnd);
        }
    }
    if message == WM_NCDESTROY {
        stop_remote_drag(hwnd, &state);
        remove_icon(hwnd, &state);
        unsafe { RemoveWindowSubclass(hwnd, Some(tray_callback), SUBCLASS) };
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_caption_never_steals_remote_drag_or_busy_state() {
        assert!(local_caption_allowed(false, false, false, false));
        for (tag, controller, dragging, press) in [
            (true,false,false,false), (false,true,false,false),
            (false,false,true,false), (false,false,false,true), (true,true,true,true),
        ] {
            assert!(!local_caption_allowed(tag, controller, dragging, press));
        }
    }

    #[test]
    #[ignore = "requires a Windows Explorer notification area in the current interactive session"]
    fn windows_tray_icon_reopens_the_same_window() -> anyhow::Result<()> {
        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                windows_sys::core::w!("STATIC"),
                windows_sys::core::w!("GDesk tray self-test"),
                WS_POPUP,
                4,
                4,
                96,
                40,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        anyhow::ensure!(!hwnd.is_null(), "could not create a synthetic root window");
        let _window = TestWindow(hwnd);
        let mut background = Background {
            hwnd,
            tray: Rc::new(TrayState {
                icon: Cell::new(false),
                close_to_tray: Cell::new(true),
                quitting: Cell::new(false),
                menu_busy: Cell::new(false),
                ending_session: Cell::new(false),
                taskbar_created: 0,
                remote_press: Cell::new(None),
                native_caption: Cell::new(None),
                dragging: Cell::new(false),
                model: Default::default(),
            }),
            enabled: true,
            autostart: false,
            subclassed: false,
        };
        anyhow::ensure!(
            background.keep_on_close(),
            "Explorer tray unavailable or not an ordinary user process"
        );
        unsafe {
            SendMessageW(hwnd, CALLBACK, TRAY_ICON as usize, WM_LBUTTONUP as LPARAM);
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
            let mut msg = MSG::default();
            while IsWindowVisible(hwnd) == 0 && std::time::Instant::now() < deadline {
                while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            anyhow::ensure!(
                IsWindowVisible(hwnd) != 0,
                "tray click did not show the original HWND"
            );
        }
        background.tray.quitting.set(true);
        assert!(!background.keep_on_close());
        Ok(())
    }

    #[test]
    fn idle_tray_never_suspends_active_or_pending_session() {
        let mut m = crate::Model::default();
        assert!(idle_model(&m));
        m.sessions.insert("a".into(), "active".into());
        assert!(!idle_model(&m));
        m.sessions.clear();
        m.panels.insert("a".into(), std::sync::Arc::new(std::sync::Mutex::new(crate::tools::Panel::default())));
        assert!(!idle_model(&m));
        m.panels.clear();
        m.pending.insert("a".into(), std::time::Instant::now());
        assert!(!idle_model(&m));
        m.pending.clear();
        m.awaiting_pin = true;
        assert!(!idle_model(&m));
        m.awaiting_pin = false;
        m.updates.installing = true;
        assert!(!idle_model(&m));
    }

    #[test]
    #[ignore = "requires interactive Explorer, creates real GUI and native tray twice"]
    fn lightweight_tray_recreates_gui_without_stopping_connection() -> anyhow::Result<()> {
        use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};
        fn find(title: &str) -> HWND {
            unsafe extern "system" fn search(w: HWND, data: LPARAM) -> i32 {
                let (title, slot) = unsafe { &mut *(data as *mut (String, HWND)) };
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(w, &mut pid) };
                if pid != std::process::id() { return 1; }
                let mut txt = [0u16; 128];
                let n = unsafe { GetWindowTextW(w, txt.as_mut_ptr(), txt.len() as i32) };
                if n > 0 && String::from_utf16_lossy(&txt[..n as usize]) == *title {
                    *slot = w;
                    return 0;
                }
                1
            }
            let mut data = (title.to_owned(), std::ptr::null_mut());
            unsafe { EnumWindows(Some(search), (&raw mut data) as LPARAM); }
            data.1
        }
        fn wait(mut f: impl FnMut() -> bool, label: &str) -> anyhow::Result<()> {
            let started = Instant::now();
            while !f() {
                anyhow::ensure!(started.elapsed() < Duration::from_secs(20), "{label}");
                std::thread::sleep(Duration::from_millis(50));
            }
            eprintln!("lightweight tray QA passed: {label}");
            Ok(())
        }
        let model = crate::Shared::default();
        { let mut m = model.lock().unwrap(); m.revoked = true; m.online = true; }
        let rt = tokio::runtime::Runtime::new()?;
        let _entered = rt.enter();
        let pending = rt.spawn(std::future::pending::<()>());
        let abort = pending.abort_handle();
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let driver_model = model.clone();
        let driver_abort = abort.clone();
        let pilot = std::thread::spawn(move || -> anyhow::Result<()> {
            let result = (|| {
                for round in 0..2 {
                    wait(|| !find("GDesk").is_null(), "root window created")?;
                    let root = find("GDesk");
                    unsafe { PostMessageW(root, WM_CLOSE, 0, 0); }
                    wait(|| !find(crate::instance::LIGHT_TITLE).is_null() && find("GDesk").is_null(),
                        "heavy UI destroyed, native tray owns instance")?;
                    anyhow::ensure!(driver_model.lock().unwrap().online && !driver_abort.is_finished(),
                        "UI hibernation stopped underlying coordination");
                    if round == 0 {
                        // An independent launch/consent wake goes through the
                        // same original instance activation path.
                        crate::instance::wake_for_consent();
                    } else {
                        let tray = find(crate::instance::LIGHT_TITLE);
                        unsafe { PostMessageW(tray, CALLBACK, TRAY_ICON as usize, WM_LBUTTONUP as LPARAM); }
                    }
                    wait(|| !find("GDesk").is_null() && find(crate::instance::LIGHT_TITLE).is_null(),
                        "original process recreated GUI")?;
                }
                // A background session prevents destruction even when root is hidden.
                {
                    let mut m = driver_model.lock().unwrap();
                    m.sessions.insert("live".into(), "GDesk live fixture".into());
                    m.panels.insert("live".into(), Arc::new(Mutex::new(crate::tools::Panel {
                        kind: Some(protocol::Kind::Files), ..Default::default()
                    })));
                }
                wait(|| !find("GDesk live fixture").is_null(), "live child opened")?;
                let root = find("GDesk");
                unsafe { PostMessageW(root, WM_CLOSE, 0, 0); }
                std::thread::sleep(Duration::from_secs(7));
                anyhow::ensure!(find("GDesk") == root && find(crate::instance::LIGHT_TITLE).is_null()
                    && !find("GDesk live fixture").is_null(), "active child incorrectly hibernated");
                unsafe { PostMessageW(find("GDesk live fixture"), WM_CLOSE, 0, 0); }
                wait(|| !find(crate::instance::LIGHT_TITLE).is_null() && find("GDesk").is_null(),
                    "native tray entered after last child closed")?;
                anyhow::ensure!(!driver_abort.is_finished(), "connection stopped before real quit");
                Ok(())
            })();
            // Always request quit on the test-owned root/native tray.
            let tray = find(crate::instance::LIGHT_TITLE);
            if !tray.is_null() {
                unsafe { PostMessageW(tray, WM_CLOSE, 0, 0); }
            } else {
                driver_model.lock().unwrap().updates.restart = true;
                let root = find("GDesk");
                if !root.is_null() { unsafe { ShowWindowAsync(root, SW_SHOW); PostMessageW(root, WM_CLOSE, 0, 0); } }
            }
            result
        });
        crate::ui::show(model, tx, "light-fixture".into(), abort)?;
        pilot.join().expect("lightweight tray pilot panicked")?;
        Ok(())
    }

    #[test]
    #[ignore = "requires interactive Windows desktop; isolated GDesk root and fixture child"]
    fn root_tray_and_child_close_are_independent() -> anyhow::Result<()> {
        use crate::{Shared, tools::Panel};
        use std::{
            sync::{Arc, Mutex},
            time::{Duration, Instant},
        };
        fn wait(mut ready: impl FnMut() -> bool, label: &str) -> anyhow::Result<()> {
            eprintln!("tray QA waiting: {label}");
            let start = Instant::now();
            while !ready() {
                if start.elapsed() > Duration::from_secs(10) {
                    eprintln!("tray QA timeout: {label}");
                    anyhow::bail!("{label}");
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            eprintln!("tray QA passed: {label}");
            Ok(())
        }
        fn check_idle(ctx: &egui::Context, label: &str) -> anyhow::Result<()> {
            use windows_sys::Win32::{
                Foundation::FILETIME,
                System::Threading::{GetCurrentProcess, GetProcessTimes},
            };
            fn cpu_ticks() -> anyhow::Result<u64> {
                let mut times = [FILETIME::default(); 4];
                let [created, exited, kernel, user] = &mut times;
                anyhow::ensure!(unsafe {
                    GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user)
                } != 0);
                let ticks = |t: &FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
                Ok(ticks(kernel) + ticks(user))
            }
            // Allow the visibility transition and pending paints to settle.
            std::thread::sleep(Duration::from_millis(800));
            let frames = || ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT);
            let first = frames();
            let start = Instant::now();
            let initial = cpu_ticks()?;
            std::thread::sleep(Duration::from_millis(1500));
            let cores = (cpu_ticks()? - initial) as f64 / 10_000_000.0 / start.elapsed().as_secs_f64();
            let count = frames() - first;
            eprintln!("tray QA {label}: {:.2}% of one core, {count} root frames", cores * 100.);
            anyhow::ensure!(count < 30, "{label}: unexpected continuous repaint");
            anyhow::ensure!(cores < 0.35, "{label}: UI loop did not go idle");
            Ok(())
        }
        fn find(title: &str) -> HWND {
            // Find only this test process; other production windows are never operated.
            unsafe extern "system" fn search(w: HWND, data: LPARAM) -> i32 {
                let (title, slot) = unsafe { &mut *(data as *mut (String, HWND)) };
                let mut pid = 0;
                unsafe {
                    GetWindowThreadProcessId(w, &mut pid);
                }
                if pid != std::process::id() {
                    return 1;
                }
                let mut txt = [0u16; 128];
                let mut len: usize = 0;
                unsafe {
                    SendMessageTimeoutW(
                        w,
                        WM_GETTEXT,
                        txt.len(),
                        txt.as_mut_ptr() as isize,
                        SMTO_ABORTIFHUNG,
                        200,
                        &mut len,
                    );
                }
                if len < txt.len()
                    && len > 0
                    && String::from_utf16_lossy(&txt[..len as usize]) == *title
                {
                    *slot = w;
                    return 0;
                }
                1
            }
            let mut args = (title.to_owned(), std::ptr::null_mut());
            unsafe {
                EnumWindows(Some(search), (&raw mut args) as LPARAM);
            }
            args.1
        }
        // No real identity, account, network, remote input, or filesystem session.
        let state = Shared::default();
        let sid = "tray-fixture";
        let title = "GDesk tray test - local fixture";
        {
            let mut m = state.lock().unwrap();
            m.revoked = true; // no update/service/FFmpeg offers
            m.sessions.insert(sid.into(), title.into());
            m.panels.insert(
                sid.into(),
                Arc::new(Mutex::new(Panel {
                    kind: Some(protocol::Kind::Files),
                    ..Default::default()
                })),
            );
        }
        let rt = tokio::runtime::Runtime::new()?;
        let _rt = rt.enter();
        let pending = rt.spawn(std::future::pending::<()>());
        let abort = pending.abort_handle();
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let model = state.clone();
        let pilot = std::thread::spawn(move || -> anyhow::Result<()> {
            wait(
                || !find("GDesk").is_null() && !find(title).is_null(),
                "windows did not open",
            )?;
            let root = find("GDesk");
            let child = find(title);
            // If this test fails, the controller requests process shutdown after reporting.
            let result = (|| -> anyhow::Result<()> {
                wait(|| unsafe { IsWindowVisible(child) != 0 }, "child not ready")?;
                anyhow::ensure!(unsafe { IsWindowVisible(root) == 0 }, "startup did not stay hidden");
                unsafe { PostMessageW(root, CALLBACK, TRAY_ICON as usize, WM_LBUTTONUP as LPARAM); }
                wait(|| unsafe { IsWindowVisible(root) != 0 }, "restore after hidden startup")?;
                unsafe { PostMessageW(root, WM_SYSCOMMAND, SC_MINIMIZE as usize, 0); }
                wait(|| unsafe { IsIconic(root) != 0 && IsWindowVisible(root) != 0 },
                    "minimize must keep a taskbar window")?;
                unsafe { PostMessageW(root, CALLBACK, TRAY_ICON as usize, WM_LBUTTONUP as LPARAM); }
                wait(|| unsafe { IsIconic(root) == 0 }, "restore from minimized")?;
                // Native close event, the same event as Alt+F4 or the titlebar close button.
                unsafe {
                    PostMessageW(root, WM_CLOSE, 0, 0);
                }
                wait(
                    || unsafe { IsWindowVisible(root) == 0 },
                    "root did not hide",
                )?;
                let panel = model.lock().unwrap().panels[sid].clone();
                let ctx = panel.lock().unwrap().repaint.as_ref()
                    .ok_or_else(|| anyhow::anyhow!("child never painted"))?.0.clone();
                check_idle(&ctx, "hidden with child")?;
                anyhow::ensure!(
                    unsafe { IsWindowVisible(child) != 0 }
                        && find(title) == child
                        && model.lock().unwrap().sessions.contains_key(sid),
                    "child lost on root close"
                );
                unsafe {
                    PostMessageW(root, CALLBACK, TRAY_ICON as usize, WM_LBUTTONUP as LPARAM);
                }
                wait(
                    || unsafe { IsWindowVisible(root) != 0 },
                    "tray did not restore root",
                )?;
                anyhow::ensure!(find("GDesk") == root, "creator window was replaced");
                // A real native popup must not suspend root/child rendering. This
                // also catches a nested popup accidentally owned by the UI thread.
                for _ in 0..2 {
                    // A posted fixture message is not a user gesture. Activate the
                    // test-owned visible window with a single native click if needed.
                    unsafe {
                        SetForegroundWindow(root);
                        if GetForegroundWindow() != root {
                            let mut rect = windows_sys::Win32::Foundation::RECT::default();
                            let mut cursor = POINT::default();
                            GetCursorPos(&mut cursor);
                            GetWindowRect(root, &mut rect);
                            let point = POINT { x: rect.left + 20, y: rect.top + 15 };
                            SetWindowPos(root, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                            let hit = WindowFromPoint(point) == root;
                            if hit {
                                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{mouse_event, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP};
                                SetCursorPos(point.x, point.y);
                                mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
                                mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                                std::thread::sleep(Duration::from_millis(120));
                                SetCursorPos(cursor.x, cursor.y);
                            }
                            SetWindowPos(root, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                            anyhow::ensure!(hit && GetForegroundWindow() == root, "fixture foreground denied");
                        }
                        PostMessageW(root, CALLBACK, TRAY_ICON as usize, WM_RBUTTONUP as LPARAM);
                    }
                    wait(|| !find("GDesk tray menu").is_null(), "native tray menu owner")?;
                    let owner = find("GDesk tray menu");
                    let root_thread = unsafe { GetWindowThreadProcessId(root, std::ptr::null_mut()) };
                    let menu_thread = unsafe { GetWindowThreadProcessId(owner, std::ptr::null_mut()) };
                    anyhow::ensure!(root_thread != menu_thread, "modal menu runs on UI thread");
                    let frame = ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT);
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                    wait(|| ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT) > frame,
                        "root repaint while native menu is open")?;
                    anyhow::ensure!(find("GDesk tray menu") == owner, "menu vanished before repaint");
                    unsafe { PostMessageW(owner, WM_CANCELMODE, 0, 0); }
                    wait(|| find("GDesk tray menu").is_null(), "cancel native tray menu")?;
                    std::thread::sleep(Duration::from_millis(100));
                }
                unsafe {
                    PostMessageW(child, WM_CLOSE, 0, 0);
                }
                wait(
                    || !model.lock().unwrap().sessions.contains_key(sid),
                    "child close did not clear session",
                )?;
                anyhow::ensure!(unsafe { IsWindowVisible(root) != 0 }, "child closed root");

                // Two full remote-viewer viewports using the real hardware
                // painter. Feed 1080p NV12 frames (not empty tool windows).
                let dual = [("qa-dual-a", "GDesk QA Desktop A"), ("qa-dual-b", "GDesk QA Desktop B")];
                let frame = || crate::renderer::Frame {
                    decoded_at: Instant::now(), size: [1920, 1080],
                    source_size: Some([1920, 1080]), data: vec![128; 1920 * 1080 * 3 / 2],
                };
                {
                    let mut m = model.lock().unwrap();
                    for (sid, name) in dual {
                        m.sessions.insert(sid.into(), name.into());
                        m.panels.insert(sid.into(), Arc::new(Mutex::new(Panel {
                            kind: Some(protocol::Kind::Desktop),
                            requested_kind: Some(protocol::Kind::Desktop),
                            frame: Some(frame()), view_only: true, ..Default::default()
                        })));
                    }
                }
                ctx.request_repaint_of(egui::ViewportId::ROOT);
                wait(|| dual.iter().all(|(_, name)| !find(name).is_null()), "two desktop windows opened")?;
                let surviving = model.lock().unwrap().panels[dual[1].0].clone();
                let closing = model.lock().unwrap().panels[dual[0].0].clone();
                let repaint = |p: &Arc<Mutex<Panel>>| {
                    let mut p = p.lock().unwrap();
                    p.frame = Some(frame());
                    if let Some((ctx, id)) = &p.repaint { ctx.request_repaint_of(*id); }
                };
                for _ in 0..10 {
                    repaint(&closing); repaint(&surviving);
                    std::thread::sleep(Duration::from_millis(30));
                }
                let survivor_id = egui::ViewportId::from_hash_of(&dual[1].0.to_owned());
                let before = ctx.cumulative_frame_nr_for(survivor_id);
                let before_root = ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT);
                unsafe { PostMessageW(find(dual[0].1), WM_CLOSE, 0, 0); }
                wait(|| find(dual[0].1).is_null(), "closed desktop native window removed")?;
                repaint(&surviving);
                ctx.request_repaint_of(egui::ViewportId::ROOT);
                wait(|| ctx.cumulative_frame_nr_for(survivor_id) > before
                    && ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT) > before_root,
                    "remaining desktop and root repaint after first close")?;
                anyhow::ensure!(model.lock().unwrap().sessions.contains_key(dual[1].0),
                    "remaining desktop session lost");
                unsafe { PostMessageW(find(dual[1].1), WM_CLOSE, 0, 0); }
                wait(|| find(dual[1].1).is_null(), "remaining desktop window removed")?;

                unsafe {
                    PostMessageW(root, WM_CLOSE, 0, 0);
                }
                wait(
                    || unsafe { IsWindowVisible(root) == 0 },
                    "second close did not hide",
                )?;
                check_idle(&ctx, "hidden without child")?;
                let frame = ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT);
                ctx.request_repaint_of(egui::ViewportId::ROOT);
                wait(
                    || ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT) > frame,
                    "background repaint not delivered",
                )?;
                check_idle(&ctx, "background wake while hidden")?;
                anyhow::ensure!(unsafe { IsWindowVisible(root) == 0 }, "repaint reopened root");
                // A network worker can attach a controller without any UI event.
                model.lock().unwrap().controller = Some(("fixture".into(), "local test".into()));
                wait(|| {
                    let notice = find("远程访问");
                    !notice.is_null() && unsafe { IsWindowVisible(notice) != 0 }
                }, "missing incoming control notice")?;
                anyhow::ensure!(unsafe { IsWindowVisible(root) == 0 }, "notice reopened root");
                model.lock().unwrap().controller = None;
                wait(|| find("远程访问").is_null(), "stale control notice")?;
                crate::instance::wake_for_consent();
                wait(
                    || unsafe { IsWindowVisible(root) != 0 },
                    "consent couldn't wake root",
                )?;
                Ok(())
            })();
            if let Err(ref e) = result {
                eprintln!("tray QA failed before shutdown: {e}");
            }
            // Exercise the real updater's bypass of close-to-tray, even after multiple hides.
            model.lock().unwrap().updates.restart = true;
            unsafe {
                ShowWindowAsync(root, SW_SHOW);
                PostMessageW(root, WM_CLOSE, 0, 0);
            }
            result
        });
        crate::ui::show_window(state, tx, "tray-fixture".into(), abort, true)?;
        pilot.join().expect("lifecycle driver panicked")?;
        Ok(())
    }

    #[test]
    fn opted_out_elevated_or_explicit_quit_never_hides_the_window() {
        assert!(keep_running(true, false, true));
        assert!(!keep_running(false, false, true));
        assert!(!keep_running(true, true, true));
        assert!(!keep_running(true, false, false));
    }
}
