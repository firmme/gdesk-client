//! Only route the explicit system shortcuts while the viewer owns the foreground.
#[cfg(windows)]
use crate::tools::Action;
#[cfg(windows)]
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{
        Arc, Weak, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
#[cfg(windows)]
use tokio::sync::mpsc::WeakUnboundedSender;
#[cfg(windows)]
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

#[derive(Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Policy {
    Local,
    #[default]
    Full,
    Remote,
}
#[cfg(windows)]
impl Policy {
    fn remote(self, full: bool) -> bool {
        self == Self::Remote || (self == Self::Full && full)
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Preferences {
    pub policy: Policy,
    pub bindings: [u8; 3],
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            policy: Policy::Full,
            bindings: [8, 11, 12],
        }
    }
}
impl Preferences {
    pub fn load() -> Self {
        std::fs::read(crate::identity::home().join("shortcuts.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) {
        let _ = crate::preferences::save("shortcuts.json", self);
    }
    pub fn label(&self, index: usize) -> String {
        match self.bindings[index] {
            0 => String::new(),
            n => format!("    F{n}"),
        }
    }
}

#[cfg(windows)]
struct Route {
    window: usize,
    release: Weak<AtomicBool>,
    clipboard_keys: Weak<Mutex<VecDeque<u16>>>,
    sender: WeakUnboundedSender<Action>,
    held: [bool; 3],
    forward: bool,
}
#[cfg(windows)]
#[derive(Default)]
struct Hook {
    handle: usize,
    route: Option<Route>,
    swallowed: Vec<u32>,
}
#[cfg(windows)]
thread_local! {static HOOK:RefCell<Hook>=RefCell::default();}
#[cfg(windows)]
#[derive(Default)]
pub struct Routing {
    release: Arc<AtomicBool>,
    clipboard_keys: Arc<Mutex<VecDeque<u16>>>,
}
#[cfg(windows)]
impl Routing {
    pub fn take_release(&self) -> bool {
        self.release.swap(false, Ordering::Relaxed)
    }
    pub fn take_clipboard_keys(&self) -> Vec<u16> {
        self.clipboard_keys.lock().unwrap().drain(..).collect()
    }
    pub fn disable(&self) {
        self.clipboard_keys.lock().unwrap().clear();
        HOOK.with_borrow_mut(|hook| {
            if hook
                .route
                .as_ref()
                .is_some_and(|r| r.release.ptr_eq(&Arc::downgrade(&self.release)))
            {
                hook.route = None;
                if hook.handle != 0 {
                    unsafe { UnhookWindowsHookEx(hook.handle as _) };
                    hook.handle = 0;
                }
                hook.swallowed.clear();
            }
        });
    }
    pub fn enable(
        &self,
        p: &crate::tools::Panel,
        prefs: Preferences,
        full: bool,
        held: [bool; 3],
    ) -> bool {
        let Some(sender) = &p.controls else {
            return false;
        };
        unsafe {
            let hwnd = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != std::process::id() {
                self.disable();
                return false;
            }
            HOOK.with_borrow_mut(|hook| {
                if hook.handle == 0 {
                    hook.handle = SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(callback),
                        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(
                            std::ptr::null(),
                        ),
                        0,
                    ) as usize;
                }
                hook.route = Some(Route {
                    window: hwnd as usize,
                    release: Arc::downgrade(&self.release),
                    clipboard_keys: Arc::downgrade(&self.clipboard_keys),
                    sender: sender.downgrade(),
                    held,
                    forward: prefs.policy.remote(full),
                });
                hook.handle != 0
            })
        }
    }
}
#[cfg(windows)]
impl Drop for Routing {
    fn drop(&mut self) {
        self.disable()
    }
}

#[cfg(windows)]
fn chord(key: u32, alt: bool, shift: bool, ctrl: bool, win: bool) -> Option<Vec<u16>> {
    match (key, alt, shift, ctrl, win) {
        (9, true, true, false, false) => Some(vec![18, 16]),
        (9 | 115, true, false, false, false) => Some(vec![18]),
        (68 | 69 | 82, false, false, false, true) => Some(vec![91]),
        (27, false, false, true, false) => Some(vec![17]),
        _ => None,
    }
}
#[cfg(windows)]
unsafe extern "system" fn callback(code: i32, msg: usize, data: isize) -> isize {
    unsafe {
        if code == HC_ACTION as i32 {
            let e = &*(data as *const KBDLLHOOKSTRUCT);
            if e.flags & LLKHF_INJECTED == 0 {
                let key = e.vkCode;
                let mut mask = false;
                let handled = HOOK.with_borrow_mut(|hook| {
                    if e.flags & LLKHF_UP != 0 {
                        if let Some(i) = hook.swallowed.iter().position(|v| *v == key) {
                            hook.swallowed.swap_remove(i);
                            return true;
                        }
                        return false;
                    }
                    let Some(r) = &hook.route else { return false };
                    if GetForegroundWindow() as usize != r.window {
                        return false;
                    }
                    let Some(release) = r.release.upgrade() else {
                        return false;
                    };
                    let Some(tx) = r.sender.upgrade() else {
                        return false;
                    };
                    if key == 19 {
                        release.store(true, Ordering::Relaxed);
                        let _ = tx.send(Action::Release);
                    } else {
                        if !r.forward || release.load(Ordering::Relaxed) {
                            return false;
                        }
                        let down = |vk| GetAsyncKeyState(vk) < 0;
                        let win = down(91) || down(92);
                        if matches!(key, 67 | 86 | 88) && win && !down(18) && !down(16) && !down(17) {
                            if let Some(pending) = r.clipboard_keys.upgrade() {
                                if !hook.swallowed.contains(&key) {
                                    let mut pending = pending.lock().unwrap();
                                    if pending.len() >= 16 { return false; }
                                    pending.push_back(key as u16);
                                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(
                                        r.window as _, std::ptr::null(), 0);
                                    hook.swallowed.push(key);
                                }
                                mask = true;
                                return true;
                            }
                        }
                        let Some(mut mods) =
                            chord(key, down(18), down(16), down(17), win)
                        else {
                            return false;
                        };
                        mask = mods.contains(&91);
                        mods.retain(|k| *k == 91 || !r.held[(*k - 16) as usize]);
                        for k in &mods {
                            let _ = tx.send(Action::Key(*k, true));
                        }
                        let _ = tx.send(Action::Key(key as _, true));
                        let _ = tx.send(Action::Key(key as _, false));
                        for k in mods.into_iter().rev() {
                            let _ = tx.send(Action::Key(k, false));
                        }
                    }
                    if !hook.swallowed.contains(&key) {
                        hook.swallowed.push(key)
                    }
                    true
                });
                // Suppress the local Start menu after a consumed Win chord.
                if mask {
                    keybd_event(0xe8, 0, 0, 0);
                    keybd_event(0xe8, 0, KEYEVENTF_KEYUP, 0);
                }
                if handled {
                    return 1;
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, msg, data)
    }
}

#[cfg(windows)]
#[test]
fn shortcut_scope() {
    assert!(!Policy::default().remote(false));
    assert!(Policy::default().remote(true));
    assert!(!Policy::Local.remote(true));
    assert!(Policy::Remote.remote(false));
    assert_eq!(chord(9, true, true, false, false), Some(vec![18, 16]));
    assert_eq!(chord(76, false, false, false, true), None);
    assert_eq!(chord(46, true, false, true, false), None);
}
