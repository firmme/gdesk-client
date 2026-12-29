//! Route system shortcuts only while the remote desktop viewer owns the foreground.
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
#[serde(default)]
pub struct Preferences {
    pub policy: Policy,
    pub bindings: [u8; 3],
    pub toolbar: [u8; 3],
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            policy: Policy::Full,
            bindings: [8, 11, 12],
            toolbar: [1,2,3],
        }
    }
}
impl Preferences {
    pub fn load() -> Self {
        let mut loaded:Self=std::fs::read(crate::identity::home().join("shortcuts.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if loaded.toolbar.iter().any(|v|!(1..=7).contains(v)) || loaded.toolbar[0]==loaded.toolbar[1] || loaded.toolbar[0]==loaded.toolbar[2] || loaded.toolbar[1]==loaded.toolbar[2] {loaded.toolbar=[1,2,3];}
        loaded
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
    clipboard_ui: bool,
}
#[cfg(windows)]
#[derive(Default)]
struct Hook {
    handle: usize,
    route: Option<Route>,
    swallowed: Vec<u32>,
    win: WinGesture,
}
#[cfg(windows)]
#[derive(Default)]
struct WinGesture { held: [bool;2], used: bool }
#[cfg(windows)]
impl WinGesture {
    fn active(&self)->bool {self.held.iter().any(|v|*v)}
    fn index(key:u32)->Option<usize> {match key {91=>Some(0),92=>Some(1),_=>None}}
    fn press(&mut self,key:u32)->bool {
        let Some(i)=Self::index(key) else {return false;};
        if !self.active() { self.used=false; }
        self.held[i]=true; true
    }
    fn consume(&mut self){self.used=true;}
    // Neither the Windows key down nor up should reach the local shell.
    // A standalone Win tap is sent only on the last release.
    fn release(&mut self,key:u32)->Option<bool> {
        let i=Self::index(key)?;
        if !self.held[i] { return None; }
        self.held[i]=false;
        let standalone=!self.active()&&!self.used;
        if !self.active(){self.used=false;}
        Some(standalone)
    }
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
                hook.win = WinGesture::default();
            }
        });
    }
    pub fn enable(
        &self,
        p: &crate::tools::Panel,
        prefs: Preferences,
        full: bool,
        held: [bool; 3],
        clipboard_ui: bool,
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
                if hook.route.as_ref().is_some_and(|r| r.window != hwnd as usize || !r.release.ptr_eq(&Arc::downgrade(&self.release))) {
                    // Never allow a Win gesture begun in one remote session
                    // to act on a different session after switching windows.
                    hook.win.consume();
                }
                hook.route = Some(Route {
                    window: hwnd as usize,
                    release: Arc::downgrade(&self.release),
                    clipboard_keys: Arc::downgrade(&self.clipboard_keys),
                    sender: sender.downgrade(),
                    held,
                    forward: prefs.policy.remote(full),
                    clipboard_ui,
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
    // Ctrl+Alt+Del is secure attention; it is not a normal keyboard hook
    // shortcut. Ctrl+Alt+F12 deliberately remains the local emergency exit.
    if (ctrl && alt && matches!(key,46|123)) || matches!(key,16..=18|91|92|160..=165) {
        return None;
    }
    let system = win || (alt && matches!(key,9|27|32|115)) || (ctrl && key==27);
    if !system { return None; }
    let mut mods=Vec::with_capacity(4);
    if alt {mods.push(18);}
    if shift {mods.push(16);}
    if ctrl {mods.push(17);}
    if win {mods.push(91);}
    Some(mods)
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
                        if let Some(standalone)=hook.win.release(key) {
                            if standalone && let Some(r)=&hook.route && r.forward
                                && GetForegroundWindow() as usize==r.window
                                && r.release.upgrade().is_some_and(|v| !v.load(Ordering::Relaxed))
                                && let Some(tx)=r.sender.upgrade() {
                                let _=tx.send(Action::Key(91,true));
                                let _=tx.send(Action::Key(91,false));
                            }
                            return true;
                        }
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
                        if hook.win.press(key) {return true;}
                        let down = |vk| GetAsyncKeyState(vk) < 0;
                        let tracked_win=hook.win.active();
                        let win = tracked_win || down(91) || down(92);
                        let alt = down(18) || e.flags & LLKHF_ALTDOWN != 0;
                        if r.clipboard_ui && matches!(key, 67 | 86 | 88) && win && !alt && !down(16) && !down(17) {
                            if let Some(pending) = r.clipboard_keys.upgrade() {
                                if !hook.swallowed.contains(&key) {
                                    let mut pending = pending.lock().unwrap();
                                    if pending.len() >= 16 { return false; }
                                    pending.push_back(key as u16);
                                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(
                                        r.window as _, std::ptr::null(), 0);
                                    hook.swallowed.push(key);
                                }
                                hook.win.consume();
                                mask = !tracked_win;
                                return true;
                            }
                        }
                        let Some(mut mods) =
                            chord(key, alt, down(16), down(17), win)
                        else {
                            return false;
                        };
                        if win {hook.win.consume();}
                        mask = mods.contains(&91) && !tracked_win;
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
    assert_eq!(chord(76, false, false, false, true), Some(vec![91]));
    assert_eq!(chord(9, false, false, false, true), Some(vec![91])); // Win+Tab
    assert_eq!(chord(37, false, true, false, true), Some(vec![16,91]));
    assert_eq!(chord(27,false,true,true,false),Some(vec![16,17]));
    assert_eq!(chord(32,true,false,false,false),Some(vec![18]));
    assert_eq!(chord(46, true, false, true, false), None);
    assert_eq!(chord(123,true,false,true,false),None);
    assert_eq!(chord(16,false,true,false,true),None);
    assert_eq!(chord(65,false,false,false,false),None);
}
#[cfg(windows)]
#[test]
fn win_gesture_consumes_both_edges_and_only_taps_standalone_win() {
    let mut win=WinGesture::default();
    assert!(win.press(91));assert!(win.active());
    win.consume();assert_eq!(win.release(91),Some(false));
    assert!(!win.active());assert_eq!(win.release(91),None);
    assert!(win.press(92));assert_eq!(win.release(92),Some(true));
    assert!(win.press(91));assert!(win.press(92));
    assert_eq!(win.release(91),Some(false));assert_eq!(win.release(92),Some(true));
    assert!(win.press(91));win.consume();assert_eq!(win.release(91),Some(false));
    assert!(!win.press(65));
}
