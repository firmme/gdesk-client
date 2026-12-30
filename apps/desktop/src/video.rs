use super::*;
use quinn::Connection;
use std::{
    collections::{HashSet, VecDeque},
    process::Stdio,
};
use tokio::sync::watch;
#[cfg(windows)]
#[path = "gpu_native.rs"]
mod gpu_native;
#[cfg(any(windows, test))]
#[path = "native_mux.rs"]
mod native_mux;
#[cfg(any(windows, test))]
#[path = "native_rate.rs"]
mod native_rate;
#[cfg(all(test, windows))]
#[path = "gpu_direct.rs"]
mod gpu_direct;
#[cfg(all(test, windows))]
#[path = "drag_test.rs"]
mod drag_test;
#[cfg(target_os = "macos")]
#[path = "macos/video.rs"]
mod mac;
#[path = "video_app.rs"]
pub(crate) mod app;
#[path = "focus_follow.rs"]
mod focus_follow;
use app::app_desktop_state;
pub(crate) use app::{AppDesktopUnavailable, scan_app_catalog};
use protocol::app_window::DesktopState;
#[cfg(target_os = "macos")]
pub(crate) use mac::{capture_busy, test_screen, test_sound};
#[cfg(target_os = "macos")]
pub(crate) use mac::recover_layouts;
#[cfg(target_os = "macos")]
use mac::{capture, displays, frame_pipe};
pub type Captured = (Instant, Arc<Vec<u8>>);
#[derive(Default)]
pub struct Status {
    pub started: Option<Instant>,
    pub path: crate::net::PathBadge,
    pub mode: Settings,
    pub actual: Settings,
    pub paused: bool,
    pub pause_reason: Option<CaptureIssue>,
    pub color: ColorMode,
    pub fps: f64,
    pub mbps: f64,
    pub rtt: Duration,
    pub delay_ms: Option<u64>,
    pub blocked: bool,
    pub software: bool,
    pub cursor: CursorShape,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PrivacyScreenReply {
    pub allowed: bool,
    pub active: bool,
    #[serde(default)]
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Reply {
    AndroidAccess(protocol::AndroidAccess),
    Clipboard(String),
    Delay(u64),
    Blocked(bool),
    Paused(bool),
    CaptureIssue(CaptureIssue),
    Cursor(CursorShape),
    SasDispatched(bool),
    PrivacyScreen(PrivacyScreenReply),
    LockOnDisconnect(bool),
    DesktopState(DesktopState),
    AppParked(bool),
    AppKeyboard(u64),
    InputFocusSupported(bool),
    InputFocus(focus_follow::Reply),
    AppEnded(bool),
    AppChanged(protocol::app_window::Ready, u64),
    SwitchRejected,
    DisplayOptions(DisplayOptions),
}

/// Read back native display modes on demand; never guess choices from the video tier.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct DisplayOptions {
    pub index: u32,
    pub current: Option<[u32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial: Option<[u32; 3]>,
    pub modes: Vec<[u32; 3]>,
    #[serde(default)]
    pub message: Option<String>,
}
impl DisplayOptions {
    fn unavailable(index:u32, message:&str) -> Self {
        Self { index, current:None, initial:None, modes:vec![], message:Some(message.into()) }
    }
}
fn display_options(index:u32) -> DisplayOptions {
    if app_desktop_state() != DesktopState::Ready {
        return DisplayOptions::unavailable(index,"请先解锁被控端");
    }
    if !displays().is_ok_and(|list| list.iter().any(|d| d.index==index)) {
        return DisplayOptions::unavailable(index,"显示器已断开");
    }
    display_mode::options(index)
}

#[test]
fn display_mode_wire_roundtrip_keeps_display_id_and_explicit_restore() {
    let action:Action=serde_json::from_value(serde_json::json!({"SetDisplayMode":{"index":44,"target":[1920,1080,125]}})).unwrap();
    assert!(matches!(action,Action::SetDisplayMode{index:44,target:Some([1920,1080,125])}));
    let restore:Action=serde_json::from_value(serde_json::json!({"SetDisplayMode":{"index":44,"target":null}})).unwrap();
    assert!(matches!(restore,Action::SetDisplayMode{index:44,target:None}));
    let info=DisplayOptions{index:44,current:Some([1920,1080,125]),initial:None,modes:vec![[1920,1080,100],[1920,1080,125]],message:None};
    let wire=serde_json::to_value(Reply::DisplayOptions(info)).unwrap();
    assert_eq!(wire["DisplayOptions"]["current"],serde_json::json!([1920,1080,125]));
}
#[test]
#[ignore="requires interactive native desktop; briefly changes display and restores"]
fn display_modes_native_roundtrip() {
    let screen=displays().unwrap()[0];
    let before=display_mode::options(screen.index);
    let initial=before.current.expect("native current mode");
    assert!(before.modes.contains(&initial),"current mode should be offered: {before:?}");
    let choice=before.modes.iter().copied().filter(|m|*m!=initial && m[0]>=1024 && m[1]>=768)
        .min_by_key(|m|m[0].abs_diff(initial[0])+m[1].abs_diff(initial[1])+m[2].abs_diff(initial[2])*8)
        .expect("at least one alternate native mode");
    let mut session=display_mode::Session::default();
    session.update(screen.index,Some(choice));
    std::thread::sleep(Duration::from_millis(500));
    let after=display_mode::options(screen.index);
    drop(session);
    std::thread::sleep(Duration::from_millis(500));
    let restored=display_mode::options(screen.index);
    eprintln!("native screen={} before={initial:?}, wanted={choice:?}, actual={:?}, restored={:?}",screen.index,after.current,restored.current);
    assert_eq!(after.current,Some(choice));
    assert_eq!(restored.current,Some(initial));
}

#[cfg(target_os="macos")]
#[test]
#[ignore="requires real desktop; changes native physical display modes and restores"]
fn native_multiple_display_mode_changes_restore_first_mode() {
    let screen=displays().unwrap()[0];
    let before=display_mode::options(screen.index);
    let original=before.current.expect("native current mode");
    let mut choices:Vec<_>=before.modes.iter().copied()
        .filter(|m|*m!=original && m[2]==original[2] && m[0]>=1024 && m[1]>=768).collect();
    choices.sort_by_key(|m|m[0].abs_diff(original[0])+m[1].abs_diff(original[1]));
    choices.dedup();
    assert!(choices.len()>=2,"need two real modes");
    let mut session=display_mode::Session::default();
    for target in choices.into_iter().take(2) {
        session.update(screen.index,Some(target));
        std::thread::sleep(Duration::from_millis(400));
        let actual=display_mode::options(screen.index).current;
        eprintln!("native mode original={original:?} requested={target:?} actual={actual:?}");
        assert_eq!(actual,Some(target));
        assert_eq!(session.initial(screen.index),Some(original));
    }
    session.update(screen.index,None);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(display_mode::options(screen.index).current,Some(original));
    eprintln!("explicit restore and original mode verified {original:?}");
    drop(session);
    assert_eq!(display_mode::options(screen.index).current,Some(original));
    // Simulate the original in-memory guard disappearing while the process's
    // display setting remains applied. A new session must use the on-disk
    // recovery record for the same physical display, then clear that record.
    let target=before.modes.iter().copied().find(|m|*m!=original && m[2]==original[2] && m[0]>=1024 && m[1]>=768).unwrap();
    let mut lost=display_mode::Session::default();
    lost.update(screen.index,Some(target));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(display_mode::options(screen.index).current,Some(target));
    std::mem::forget(lost);
    let mut next=display_mode::Session::default();
    assert_eq!(next.initial(screen.index),Some(original));
    next.update(screen.index,None);
    assert_eq!(display_mode::options(screen.index).current,Some(original));
    assert!(next.initial(screen.index).is_none());
    eprintln!("persistent recovery from lost session guard verified {original:?}");

}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CaptureIssue {
    DesktopAccess,
    DesktopChanged,
    Video,
}

// Older hosts ignore the capability, and older viewers only receive Paused.
#[derive(serde::Serialize, serde::Deserialize)]
struct VideoHello {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    headless_native: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    android_access: Option<protocol::AndroidAccess>,
    #[serde(flatten)]
    mode: Settings,
    #[serde(default)]
    capture_issues: bool,
    #[serde(default)]
    enhanced: bool,
    #[serde(default)]
    clipboard_bulk: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    clipboard_copy_gesture: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    clipboard_changes: bool,
    #[serde(default)]
    privacy_screen: bool,
    #[serde(default)]
    lock_on_disconnect_ack: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    desktop_state: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    desktop_status: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    app_handoff: bool,
    #[serde(default)]
    sas_feedback: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    input_focus_hints: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum Screens {
    Legacy(Vec<(u32, String)>),
    Enhanced {
        screens: Vec<(u32, String)>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        headless_native: bool,
        mac: bool,
        #[serde(default)]
        clip_files: bool,
        #[serde(default)]
        clipboard_bulk: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clipboard_copy_gesture: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clipboard_changes: bool,
        #[serde(default)]
        privacy_screen_supported: bool,
        #[serde(default)]
        privacy_screen_allowed: bool,
        #[serde(default)]
        lock_on_disconnect_supported: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        app_handoff: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        desktop_text_input: bool,
        #[serde(default)]
        hot_switch: bool,
        #[serde(default)]
        display_options: bool,
        #[serde(default)]
        audio_playback: bool,
    },
}

// Only transmit named shapes, never process-local handles. Unknown custom
// shapes fall back to an arrow; video cursor mode preserves their pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CursorShape {
    #[default]
    Default,
    Hidden,
    PointingHand,
    Text,
    Wait,
    Crosshair,
    Progress,
    Help,
    NotAllowed,
    Move,
    ResizeVertical,
    ResizeHorizontal,
    ResizeNwSe,
    ResizeNeSw,
}
impl CursorShape {
    pub fn icon(self) -> eframe::egui::CursorIcon {
        use eframe::egui::CursorIcon;
        match self {
            Self::Default => CursorIcon::Default,
            Self::Hidden => CursorIcon::None,
            Self::PointingHand => CursorIcon::PointingHand,
            Self::Text => CursorIcon::Text,
            Self::Wait => CursorIcon::Wait,
            Self::Crosshair => CursorIcon::Crosshair,
            Self::Progress => CursorIcon::Progress,
            Self::Help => CursorIcon::Help,
            Self::NotAllowed => CursorIcon::NotAllowed,
            Self::Move => CursorIcon::Move,
            Self::ResizeVertical => CursorIcon::ResizeVertical,
            Self::ResizeHorizontal => CursorIcon::ResizeHorizontal,
            Self::ResizeNwSe => CursorIcon::ResizeNwSe,
            Self::ResizeNeSw => CursorIcon::ResizeNeSw,
        }
    }
    #[cfg(windows)]
    fn current(previous: &mut Option<usize>, scrolling: &mut bool) -> Option<Self> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let mut info = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetCursorInfo(&mut info) } == 0 {
            return None;
        }
        let handle = if info.flags == CURSOR_SHOWING {
            info.hCursor as usize
        } else {
            0
        };
        if previous.replace(handle) == Some(handle) {
            return None;
        }
        if handle == 0 {
            return Some(Self::Hidden);
        }
        for (id, shape) in [
            (IDC_ARROW, Self::Default),
            (IDC_HAND, Self::PointingHand),
            (IDC_IBEAM, Self::Text),
            (IDC_WAIT, Self::Wait),
            (IDC_CROSS, Self::Crosshair),
            (IDC_APPSTARTING, Self::Progress),
            (IDC_HELP, Self::Help),
            (IDC_NO, Self::NotAllowed),
            (IDC_SIZEALL, Self::Move),
            (IDC_SIZENS, Self::ResizeVertical),
            (IDC_SIZEWE, Self::ResizeHorizontal),
            (IDC_SIZENWSE, Self::ResizeNwSe),
            (IDC_SIZENESW, Self::ResizeNeSw),
        ] {
            if unsafe { LoadCursorW(std::ptr::null_mut(), id) } as usize == handle {
                *scrolling = false;
                return Some(shape);
            }
        }
        Some(if *scrolling {
            Self::Move
        } else {
            Self::Default
        })
    }
}
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tools::{Action, ColorMode, PanelRef, Position, read, write};
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
#[cfg(windows)]
#[derive(Default)]
struct Input {
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
}
#[cfg(test)]
#[cfg(windows)]
thread_local! {static RECORDED:std::cell::RefCell<Option<Vec<INPUT>>>=const {std::cell::RefCell::new(None)};}
#[cfg(windows)]
fn inject(input: INPUT) -> bool {
    #[cfg(test)]
    if RECORDED.with_borrow_mut(|log| {
        log.as_mut().is_some_and(|v| {
            v.push(input);
            true
        })
    }) {
        return true;
    }
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) == 1 }
}
#[cfg(windows)]
fn unicode_events(text: &str) -> Vec<INPUT> {
    let mut events = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        for flag in [0, KEYEVENTF_KEYUP] {
            events.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE | flag,
                        dwExtraInfo: crate::privacy_screen::REMOTE_INPUT_TAG,
                        ..Default::default()
                    },
                },
            });
        }
    }
    events
}

#[cfg(windows)]
pub(crate) fn send_unicode_text(text: &str, still_focused: impl FnOnce() -> bool) -> bool {
    if !protocol::app_window::valid_app_text(text) { return false; }
    let events = unicode_events(text);
    // Check immediately before submitting one ordered batch. Never replay
    // a partial write via WM_CHAR or the clipboard.
    still_focused() && unsafe {
        SendInput(events.len() as u32, events.as_ptr(), size_of::<INPUT>() as i32) == events.len() as u32
    }
}

#[cfg(all(test, windows))]
#[test]
fn committed_unicode_input_is_paired_tagged_and_focus_gated() {
    let text = "A输入🙂";
    let events = unicode_events(text);
    assert_eq!(events.len(), 10);
    for (pair, unit) in events.chunks_exact(2).zip(text.encode_utf16()) {
        for (event, flag) in pair.iter().zip([0, KEYEVENTF_KEYUP]) {
            assert_eq!(event.r#type, INPUT_KEYBOARD);
            let key = unsafe { event.Anonymous.ki };
            assert_eq!(key.wScan, unit);
            assert_eq!(key.dwFlags, KEYEVENTF_UNICODE | flag);
            assert_eq!(key.dwExtraInfo, crate::privacy_screen::REMOTE_INPUT_TAG);
        }
    }
    assert!(!send_unicode_text(text, || false));
    assert!(!send_unicode_text("bad\n", || panic!("invalid text")));
}

#[cfg(windows)]
fn mouse(at: Option<(i32, i32)>, flags: u32, data: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // Submit movement and button transition atomically in virtual desktop coordinates.
    let (x, y, flags) = if let Some((x, y)) = at {
        let scale = |v: i32, origin, size| unsafe {
            (((v - GetSystemMetrics(origin)) as i64 * 65536 + 32768)
                / GetSystemMetrics(size).max(1) as i64)
                .clamp(0, 65535) as i32
        };
        (
            scale(x, SM_XVIRTUALSCREEN, SM_CXVIRTUALSCREEN),
            scale(y, SM_YVIRTUALSCREEN, SM_CYVIRTUALSCREEN),
            flags | MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        )
    } else {
        (0, 0, flags)
    };
    mouse_input(x, y, flags, data)
}
#[cfg(windows)]
fn move_absolute(at: Option<(i32, i32)>) -> bool {
    mouse(at, 0, 0)
}

#[cfg(all(test, windows))]
#[test]
fn absolute_pointer_moves_can_coalesce_without_losing_button_transitions() {
    RECORDED.set(Some(Vec::new()));
    let screen = Display { index: 0, x: 0, y: 0, w: 1920, h: 1080 };
    let p = Position { seq: 1, x: 32000, y: 32000, relative: false };
    assert!(p.place(screen));
    assert!(move_absolute(Some((300, 200))));
    let mut input = Input::default();
    assert!(input.apply(Action::Button(0, true, p), Some((300, 200))));
    assert!(input.apply(Action::Button(0, false, p), Some((301, 201))));
    let mut track = PointerTrack::default();
    track.reset(1, true);
    assert_eq!(track.apply(Position { seq: 2, x: 5, y: 2, relative: true }, screen), Some(true));
    let events = RECORDED.take().unwrap();
    assert_eq!(events.len(), 5);
    let flags: Vec<_> = events.iter().map(|e| unsafe { e.Anonymous.mi.dwFlags }).collect();
    for flag in &flags[..4] {
        assert_eq!(flag & MOUSEEVENTF_MOVE_NOCOALESCE, 0);
        assert_ne!(flag & MOUSEEVENTF_MOVE, 0);
        assert_ne!(flag & MOUSEEVENTF_ABSOLUTE, 0);
    }
    assert_ne!(flags[2] & MOUSEEVENTF_LEFTDOWN, 0);
    assert_ne!(flags[3] & MOUSEEVENTF_LEFTUP, 0);
    assert_ne!(flags[4] & MOUSEEVENTF_MOVE_NOCOALESCE, 0);
    assert_eq!(flags[4] & MOUSEEVENTF_ABSOLUTE, 0);
}

#[cfg(windows)]
fn mouse_input(x: i32, y: i32, flags: u32, data: u32) -> bool {
    inject(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                dwFlags: flags,
                mouseData: data,
                dwExtraInfo: crate::privacy_screen::REMOTE_INPUT_TAG,
                ..Default::default()
            },
        },
    })
}
#[cfg(windows)]
fn is_remote_lock_shortcut(keys: &HashSet<u16>, key: u16, down: bool) -> bool {
    down && key == 0x4c && !keys.contains(&key)
        && (keys.contains(&VK_LWIN) || keys.contains(&VK_RWIN))
        && keys.iter().all(|key| matches!(*key, VK_LWIN | VK_RWIN))
}

#[cfg(all(test, windows))]
#[test]
fn remote_lock_shortcut_only_marks_explicit_remote_win_l() {
    let left = HashSet::from([VK_LWIN]);
    let right = HashSet::from([VK_RWIN]);
    assert!(is_remote_lock_shortcut(&left, 0x4c, true));
    assert!(is_remote_lock_shortcut(&right, 0x4c, true));
    assert!(!is_remote_lock_shortcut(&left, 0x4c, false));
    assert!(!is_remote_lock_shortcut(&left, 0x41, true));
    assert!(!is_remote_lock_shortcut(&HashSet::new(), 0x4c, true));
    assert!(!is_remote_lock_shortcut(&HashSet::from([VK_LWIN, 0x4c]), 0x4c, true));
    assert!(!is_remote_lock_shortcut(&HashSet::from([VK_LWIN, VK_SHIFT]), 0x4c, true));
}
#[cfg(windows)]
impl Input {
    fn apply(&mut self, a: Action, at: Option<(i32, i32)>) -> bool {
        match a {
            Action::Button(b, down, _) if b < 5 => {
                let flags = [
                    [MOUSEEVENTF_LEFTUP, MOUSEEVENTF_LEFTDOWN],
                    [MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_RIGHTDOWN],
                    [MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MIDDLEDOWN],
                    [MOUSEEVENTF_XUP, MOUSEEVENTF_XDOWN],
                    [MOUSEEVENTF_XUP, MOUSEEVENTF_XDOWN],
                ];
                let accepted = mouse(
                    at,
                    flags[b as usize][down as usize],
                    b.saturating_sub(2) as u32,
                );
                if accepted {
                    if down {
                        self.buttons.insert(b);
                    } else {
                        self.buttons.remove(&b);
                    }
                }
                return accepted;
            }
            Action::Key(k, down) if (1..256).contains(&k) => {
                let sc = unsafe { MapVirtualKeyW(k.into(), MAPVK_VK_TO_VSC_EX) };
                let flags = KEYEVENTF_SCANCODE
                    | if down { 0 } else { KEYEVENTF_KEYUP }
                    | if sc > 255 { KEYEVENTF_EXTENDEDKEY } else { 0 };
                // Recognize the explicit remote Win+L shortcut in the existing
                // remote input stream, without monitoring any local input.
                let remote_lock = is_remote_lock_shortcut(&self.keys, k, down);
                #[cfg(test)]
                let remote_lock = remote_lock && RECORDED.with_borrow(|log| log.is_none());
                let marker = remote_lock.then(|| crate::remote_lock::Attempt::begin("remote_shortcut")).flatten();
                let accepted = inject(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wScan: (sc & 255) as u16,
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                });
                if !accepted {
                    if let Some(marker) = marker { marker.cancel(); }
                }
                if accepted {
                    if down {
                        self.keys.insert(k);
                    } else {
                        self.keys.remove(&k);
                    }
                }
                return accepted;
            }
            Action::AppText(text) if protocol::app_window::valid_app_text(&text) => {
                return send_unicode_text(&text, || true);
            }
            Action::Release => {
                for k in self.keys.clone() {
                    self.apply(Action::Key(k, false), None);
                }
                for b in self.buttons.clone() {
                    self.apply(Action::Button(b, false, Position::default()), None);
                }
                return self.keys.is_empty() && self.buttons.is_empty();
            }
            _ => {}
        }
        true
    }
}
#[cfg(windows)]
impl Drop for Input {
    fn drop(&mut self) {
        self.apply(Action::Release, None);
    }
}
fn is_lan_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        // Loopback is used by the local UDP/WS relay bridge, never direct LAN.
        std::net::IpAddr::V4(v4) => v4.is_private(),
        std::net::IpAddr::V6(v6) => {
            !v6.is_loopback() && ((v6.segments()[0] & 0xfe00) == 0xfc00 || v6.is_unicast_link_local())
        }
    }
}

// Restart only after sustained congestion or stable recovery. Each restart sends an IDR.
fn recovered_rate(rate: u32, max: u32, baseline: Duration) -> (u32, u32) {
    // Low-RTT paths (including Wi-Fi LAN up to ~20 ms) recover in larger steps
    // after 3 seconds without congestion instead of lingering blurry for 20+ seconds.
    if baseline <= Duration::from_millis(20) {
        (15, (rate + (rate / 2).max(2)).min(max))
    } else {
        (50, (rate + (rate / 4).max(1)).min(max))
    }
}

struct RateControl {
    rate: u32,
    max: u32,
    lan: bool,
    baseline: Duration,
    bad: u32,
    good: u32,
    saw_loss: bool,
    media_floor: Option<u64>,
}

impl RateControl {
    fn new(rate: u32, max: u32, initial_rtt: Duration, lan: bool) -> Self {
        Self {
            rate,
            max,
            lan,
            baseline: initial_rtt,
            bad: 0,
            good: 0,
            saw_loss: false,
            media_floor: None,
        }
    }

    #[cfg(test)]
    fn observe(&mut self, sent: u64, lost: u64, rtt: Duration) -> Option<u32> {
        self.observe_media(sent, lost, rtt, None)
    }

    fn observe_media(&mut self, sent: u64, lost: u64, rtt: Duration, media_ms: Option<u64>) -> Option<u32> {
        if sent > 0 && rtt > Duration::ZERO {
            self.baseline = self.baseline.min(rtt);
        }
        // Only treat RTT inflation as congestion when packets are actively flying.
        // On a quiet desktop QUIC's smoothed RTT stays stale until the next burst/keepalive.
        let active_traffic = sent >= 8;
        let loss_congestion = sent >= 10 && lost * 100 > sent * 4;
        let severe_loss = sent >= 10 && lost * 100 > sent * 10;
        let rtt_margin = if self.lan {
            Duration::from_millis(85)
        } else {
            Duration::from_millis(30)
        };
        let rtt_congestion = active_traffic && rtt > self.baseline + rtt_margin;
        // The capture-to-decode ACK includes the actual end-to-end media path,
        // even when QUIC itself terminates at a localhost relay bridge. Ignore
        // stale samples from idle desktops; sustained media queue inflation is
        // congestion even if the transport reports little packet loss.
        let media_congestion = media_ms.is_some_and(|ms| {
            let floor = self.media_floor.map_or(ms, |old| old.min(ms));
            self.media_floor = Some(floor);
            let absolute = (self.baseline.as_millis() as u64 / 2 + 100).max(100);
            ms > absolute && (ms > floor.saturating_add(40) || ms > absolute.saturating_add(80))
        });

        if loss_congestion || rtt_congestion || media_congestion {
            self.bad += if severe_loss { 2 } else { 1 };
            self.good = 0;
            self.saw_loss |= loss_congestion || media_congestion;
        } else {
            self.bad = 0;
            self.good += 1;
            if self.good >= 10 {
                self.saw_loss = false;
            }
        }

        let bad_limit = if self.lan && !media_congestion { 8 } else { 5 };
        if self.bad >= bad_limit && self.rate > 1 {
            let target = if !self.saw_loss && self.lan {
                // Transient LAN Wi-Fi jitter without packet loss steps down gently
                // and keeps a legible floor instead of collapsing to 1 Mbps mush.
                let floor = (self.max / 3).max(4).min(self.max);
                (self.rate * 3 / 4).max(floor)
            } else {
                media_backoff_rate(self.rate)
            };
            if target < self.rate {
                return Some(target);
            }
            self.bad = 0;
        }

        let (threshold, target) = recovered_rate(self.rate, self.max, self.baseline);
        // A low QUIC RTT through a relay is not a healthy LAN. Recover slowly
        // on non-LAN paths to avoid repeated IDR/decoder restarts.
        let threshold = if self.lan { threshold } else { threshold.max(50) };
        if self.good >= threshold && self.rate < self.max {
            return Some(target);
        }
        None
    }
}

#[test]
fn low_latency_rate_recovery_is_bounded() {
    assert_eq!(recovered_rate(1, 30, Duration::ZERO), (15, 3));
    assert_eq!(recovered_rate(20, 30, Duration::from_millis(4)), (15, 30));
    assert_eq!(recovered_rate(10, 20, Duration::from_millis(16)), (15, 15));
    assert_eq!(recovered_rate(29, 30, Duration::ZERO), (15, 30));
    assert_eq!(recovered_rate(20, 30, Duration::from_millis(50)), (50, 25));
    assert_eq!(recovered_rate(1, 30, Duration::from_millis(50)), (50, 2));
}

#[test]
fn rate_control_ignores_idle_stale_rtt_and_brief_lan_jitter_but_reacts_to_real_loss() {
    // Stale high RTT with no traffic must never slash bitrate on an idle desktop.
    let mut idle = RateControl::new(10, 10, Duration::from_millis(3), true);
    for _ in 0..20 {
        assert_eq!(idle.observe(0, 0, Duration::from_millis(120)), None);
        assert_eq!(idle.observe(2, 0, Duration::from_millis(120)), None);
    }

    // Brief Mac Wi-Fi scan jitter (~70 ms, 0% loss) on LAN must not trigger a rate drop.
    let mut wifi = RateControl::new(10, 10, Duration::from_millis(3), true);
    for _ in 0..10 {
        assert_eq!(wifi.observe(40, 0, Duration::from_millis(75)), None);
    }

    // Sustained real packet loss on LAN must still adapt downward smoothly.
    let mut lossy = RateControl::new(10, 10, Duration::from_millis(3), true);
    let mut dropped = None;
    for _ in 0..8 {
        dropped = lossy.observe(50, 8, Duration::from_millis(25));
        if dropped.is_some() {
            break;
        }
    }
    assert_eq!(dropped, Some(6));

    // And recovers promptly on healthy LAN once congestion clears.
    let mut recover = RateControl::new(6, 10, Duration::from_millis(5), true);
    let mut raised = None;
    for _ in 0..15 {
        raised = recover.observe(30, 0, Duration::from_millis(6));
    }
    assert_eq!(raised, Some(9));
}

#[test]
fn media_backlog_reduces_bitrate_even_on_relay_without_transport_loss() {
    let mut control = RateControl::new(8, 8, Duration::from_millis(1), false);
    assert_eq!(control.observe_media(40, 0, Duration::from_millis(1), Some(35)), None);
    for _ in 0..4 {
        assert_eq!(control.observe_media(40, 0, Duration::from_millis(1), Some(150)), None);
    }
    assert_eq!(control.observe_media(40, 0, Duration::from_millis(1), Some(150)), Some(5));
    let mut idle = RateControl::new(8, 8, Duration::from_millis(1), false);
    for _ in 0..20 { assert_eq!(idle.observe_media(0,0,Duration::from_millis(80),None),None); }
    let mut direct = RateControl::new(8,8,Duration::from_millis(14),false);
    for _ in 0..4 { assert_eq!(direct.observe_media(40,0,Duration::from_millis(60),None),None); }
    assert_eq!(direct.observe_media(40,0,Duration::from_millis(60),None),Some(5));
}

fn media_backoff_rate(rate: u32) -> u32 {
    (rate * 2 / 3).max(1)
}

// On a direct LAN a slow capture can dominate the decode ACK even when
// there are very few bytes on the wire. A rate change restarts FFmpeg and
// the decoder. Avoid a media-only restart when even the proposed lower
// ceiling is above the actual send rate. Loss and RTT remain independent.
fn media_rate_sample(lan: bool, rate: u32, bytes: u64, elapsed: Duration, ms: u64) -> Option<u64> {
    let next_mbps = media_backoff_rate(rate);
    if lan && u128::from(bytes) * 8 < elapsed.as_micros() * u128::from(next_mbps) {
        return None;
    }
    Some(ms)
}

#[test]
fn slow_capture_below_the_next_lan_ceiling_does_not_restart_video() {
    let period = Duration::from_millis(200);
    let rtt = Duration::from_millis(4);
    let mut control = RateControl::new(12, 12, rtt, true);
    for _ in 0..15 {
        let sample = media_rate_sample(true, 12, 25_000, period, 240);
        assert_eq!(control.observe_media(25, 0, rtt, sample), None);
    }
    assert_eq!(media_rate_sample(false, 12, 25_000, period, 240), Some(240));
    assert_eq!(media_rate_sample(true, 12, 200_000, period, 240), Some(240));
    assert_eq!(media_rate_sample(true, 12, 200_000, period * 2, 240), None);
    for _ in 0..7 {
        assert_eq!(control.observe_media(25, 2, rtt, None), None);
    }
    assert_eq!(control.observe_media(25, 2, rtt, None), Some(8));
}

async fn adapt(c: &Connection, rate: u32, max: u32, delay:&watch::Sender<u64>) -> u32 {
    let mut previous = c.stats();
    let mut media = delay.subscribe();
    let started = Instant::now();
    let mut last = started;
    let mut control = RateControl::new(rate, max, c.rtt(), is_lan_ip(c.remote_address().ip()));
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let now = c.stats();
        let tick = Instant::now();
        let elapsed = tick.duration_since(last);
        last = tick;
        let sent = now.path.sent_packets.saturating_sub(previous.path.sent_packets);
        let lost = now.path.lost_packets.saturating_sub(previous.path.lost_packets);
        let bytes = now.udp_tx.bytes.saturating_sub(previous.udp_tx.bytes);
        previous = now;
        let sample = if media.has_changed().unwrap_or(false) {
            let ms = *media.borrow_and_update();
            // Encoder startup and first IDR can be unusually expensive.
            if tick.duration_since(started) < Duration::from_secs(1) {
                None
            } else {
                media_rate_sample(cfg!(windows) && control.lan, rate, bytes, elapsed, ms)
            }
        } else { None };
        if let Some(next) = control.observe_media(sent, lost, c.rtt(), sample) {
            crate::trace("rate-change-mbps", next as u64);
            return next;
        }
    }
}
fn ffmpeg() -> Result<Command> {
    let path = crate::service::find_ffmpeg()?;
    let mut cmd = Command::new(&path);
    #[cfg(windows)]
    if crate::service::is_service_mode() {
        cmd.current_dir(path.parent().unwrap()).env_remove("PATH");
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .args(["-nostdin", "-v", "error", "-filter_threads", "1"]);
    Ok(cmd)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Display {
    index: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
impl Position {
    fn pixel(self, screen: Display) -> (i32, i32) {
        let pos = |v: u16, len: i32| ((v as i64 * (len - 1) as i64 + 32767) / 65535) as i32;
        (
            screen.x + pos(self.x, screen.w),
            screen.y + pos(self.y, screen.h),
        )
    }
    #[cfg(windows)]
    fn place(self, screen: Display) -> bool {
        // Generate native hover/move events, but let Windows coalesce obsolete
        // absolute positions while a slow application handles live resize.
        // Button transitions still carry their own exact coordinates.
        move_absolute(Some(self.pixel(screen)))
    }
    fn packet(self) -> [u8; 13] {
        let mut buf = [0; 13];
        buf[12] = u8::from(self.relative);
        buf[..8].copy_from_slice(&self.seq.to_be_bytes());
        buf[8..10].copy_from_slice(&self.x.to_be_bytes());
        buf[10..12].copy_from_slice(&self.y.to_be_bytes());
        buf
    }
    fn parse(buf: &[u8]) -> Option<Self> {
        if !matches!(buf.len(), 12 | 13) {
            return None;
        }
        Some(Self {
            relative: match buf.get(12).copied().unwrap_or(0) {
                0 => false,
                1 => true,
                _ => return None,
            },
            seq: u64::from_be_bytes(buf[..8].try_into().ok()?),
            x: u16::from_be_bytes([buf[8], buf[9]]),
            y: u16::from_be_bytes([buf[10], buf[11]]),
        })
    }
}
// Relative packets contain cumulative raw counts modulo 2^16. A newer
// packet repairs dropped moves; a late datagram or reliable tail is a no-op.
#[derive(Default)]
struct PointerTrack {
    last: Position,
}
impl PointerTrack {
    fn reset(&mut self, seq: u64, relative: bool) {
        if seq > self.last.seq {
            self.last = Position {
                seq,
                relative,
                ..Default::default()
            };
        }
    }
    fn advance(&mut self, pos: Position) -> Option<(i32, i32)> {
        if pos.relative != self.last.relative || pos.seq <= self.last.seq {
            return None;
        }
        let old = std::mem::replace(&mut self.last, pos);
        Some((
            pos.x.wrapping_sub(old.x) as i16 as i32,
            pos.y.wrapping_sub(old.y) as i16 as i32,
        ))
    }
    #[cfg(windows)]
    fn apply(&mut self, pos: Position, screen: Display) -> Option<bool> {
        let (x, y) = self.advance(pos)?;
        if !pos.relative {
            return Some(pos.place(screen));
        }
        if x == 0 && y == 0 {
            return None;
        }
        Some(mouse_input(
            x,
            y,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE,
            0,
        ))
    }
}

enum InputCmd {
    PointerMode {
        seq: u64,
        relative: bool,
    },
    Move {
        pos: Position,
        screen: Display,
    },
    Button {
        action: Action,
        pos: Position,
        screen: Display,
    },
    Wheel {
        horizontal: bool,
        #[cfg_attr(windows, allow(dead_code))]
        pixels: bool,
        delta: i32,
        pos: Position,
        screen: Display,
    },
    Action(Action),
    CtrlAltDel(tokio::sync::oneshot::Sender<bool>),
    PollCursor,
}

// Native injection can block behind the OS. Consume only already queued
// absolute moves on the same screen. Never wait for another sample, merge
// relative deltas, or reorder input across a release or a mode change.
fn input_commands(
    rx: std::sync::mpsc::Receiver<(u64, InputCmd)>,
) -> impl Iterator<Item = (u64, InputCmd)> {
    let mut queued = None;
    std::iter::from_fn(move || {
        let (generation, mut cmd) = queued.take().or_else(|| rx.recv().ok())?;
        if let InputCmd::Move { pos, screen } = &mut cmd
            && !pos.relative
        {
            while let Ok((epoch, next)) = rx.try_recv() {
                if epoch == generation
                    && let InputCmd::Move { pos: newer, screen: target } = &next
                    && target == screen && !newer.relative
                {
                    if newer.seq > pos.seq {
                        *pos = *newer;
                    }
                } else {
                    queued = Some((epoch, next));
                    break;
                }
            }
        }
        Some((generation, cmd))
    })
}

#[test]
fn drag_backlog_keeps_newest_position_and_transition_boundaries() {
    let (tx, rx) = std::sync::mpsc::channel();
    let sample = |seq, relative, index| InputCmd::Move {
        pos: Position { seq, relative, ..Position::default() },
        screen: Display { index, x: 0, y: 0, w: 100, h: 100 },
    };
    for seq in [1, 4, 3, 2] {
        tx.send((0, sample(seq, false, 0))).unwrap();
    }
    tx.send((0, InputCmd::Action(Action::Release))).unwrap();
    tx.send((1, sample(5, false, 0))).unwrap();
    tx.send((1, sample(6, false, 1))).unwrap();
    tx.send((2, sample(7, false, 1))).unwrap();
    tx.send((2, sample(8, true, 1))).unwrap();
    tx.send((2, sample(9, true, 1))).unwrap();
    drop(tx);
    let ids: Vec<_> = input_commands(rx).map(|(_, cmd)| match cmd {
        InputCmd::Move { pos, .. } => pos.seq,
        InputCmd::Action(Action::Release) => 0,
        _ => unreachable!(),
    }).collect();
    assert_eq!(ids, [4, 0, 5, 6, 7, 8, 9]);
}

/// Dedicated OS thread for input injection and cursor inspection.
/// Keeps no GUI windows so `SetThreadDesktop` can follow UAC and Winlogon transitions.
struct InputWorker {
    tx: Option<std::sync::mpsc::Sender<(u64, InputCmd)>>,
    epoch: Arc<std::sync::atomic::AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl InputWorker {
    #[cfg(windows)]
    fn spawn() -> (Self, watch::Receiver<bool>, watch::Receiver<CursorShape>) {
        let (tx, rx) = std::sync::mpsc::channel::<(u64, InputCmd)>();
        let epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let active = epoch.clone();
        let (blocked_tx, blocked_rx) = watch::channel(false);
        let (cursor_tx, cursor_rx) = watch::channel(CursorShape::Default);
        let handle = std::thread::spawn(move || {
            let mut input = Input::default();
            let mut pointer = PointerTrack::default();
            let mut cursor_handle = None;
            let mut scrolling = false;
            let mut desk_name = String::new();
            let _ = crate::desktop::sync_thread_desktop(&mut desk_name);
            let mut last_sync = Instant::now();

            let sync_if_due = |desk: &mut String, last: &mut Instant| {
                if last.elapsed() >= Duration::from_millis(80) {
                    let _ = crate::desktop::sync_thread_desktop(desk);
                    *last = Instant::now();
                }
            };
            let report_blocked = |accepted: bool| {
                let is_blocked = !accepted;
                blocked_tx.send_if_modified(|b| {
                    if *b != is_blocked {
                        *b = is_blocked;
                        true
                    } else {
                        false
                    }
                });
            };

            for (generation, cmd) in input_commands(rx) {
                if generation != active.load(std::sync::atomic::Ordering::Acquire)
                    && !matches!(cmd, InputCmd::PointerMode { .. })
                {
                    continue;
                }
                match cmd {
                    InputCmd::PointerMode { seq, relative } => pointer.reset(seq, relative),
                    InputCmd::Move { pos, screen } => {
                        sync_if_due(&mut desk_name, &mut last_sync);
                        if let Some(mut accepted) = pointer.apply(pos, screen) {
                            if !accepted
                                && crate::desktop::sync_thread_desktop(&mut desk_name)
                                    .unwrap_or(false)
                            {
                                last_sync = Instant::now();
                                if !pos.relative {
                                    accepted = pos.place(screen);
                                }
                            }
                            report_blocked(accepted);
                        }
                    }
                    InputCmd::Button {
                        action,
                        pos,
                        screen,
                    } => {
                        if pos.relative != pointer.last.relative {
                            continue;
                        }
                        sync_if_due(&mut desk_name, &mut last_sync);
                        // A click carries the cumulative position too. Never warp a
                        // captured game pointer back to desktop coordinates.
                        let at = if pos.relative {
                            pointer.apply(pos, screen);
                            None
                        } else {
                            pointer.advance(pos);
                            Some(pos.pixel(screen))
                        };
                        if matches!(action, Action::Button(2, true, _)) {
                            scrolling = true;
                        } else if matches!(action, Action::Button(_, true, _)) {
                            scrolling = false;
                        }
                        let mut accepted = input.apply(action.clone(), at);
                        if !accepted
                            && crate::desktop::sync_thread_desktop(&mut desk_name).unwrap_or(false)
                        {
                            last_sync = Instant::now();
                            accepted = input.apply(action, at);
                        }
                        report_blocked(accepted);
                        if !pos.relative && pointer.last.seq > pos.seq {
                            pointer.last.place(screen);
                        }
                    }
                    InputCmd::Wheel {
                        delta,
                        horizontal,
                        pos,
                        screen,
                        ..
                    } => {
                        let flag = if horizontal {
                            MOUSEEVENTF_HWHEEL
                        } else {
                            MOUSEEVENTF_WHEEL
                        };
                        if pos.relative != pointer.last.relative {
                            continue;
                        }
                        sync_if_due(&mut desk_name, &mut last_sync);
                        let at = if pos.relative {
                            pointer.apply(pos, screen);
                            None
                        } else {
                            pointer.advance(pos);
                            Some(pos.pixel(screen))
                        };
                        let mut accepted = mouse(at, flag, delta as _);
                        if !accepted
                            && crate::desktop::sync_thread_desktop(&mut desk_name).unwrap_or(false)
                        {
                            last_sync = Instant::now();
                            accepted = mouse(at, flag, delta as _);
                        }
                        report_blocked(accepted);
                        if !pos.relative && pointer.last.seq > pos.seq {
                            pointer.last.place(screen);
                        }
                    }
                    InputCmd::Action(action) => {
                        if matches!(action, Action::Release) {
                            scrolling = false;
                            cursor_handle = None;
                        }
                        sync_if_due(&mut desk_name, &mut last_sync);
                        let mut accepted = input.apply(action.clone(), None);
                        if !accepted
                            && crate::desktop::sync_thread_desktop(&mut desk_name).unwrap_or(false)
                        {
                            last_sync = Instant::now();
                            accepted = input.apply(action, None);
                        }
                        report_blocked(accepted);
                    }
                    InputCmd::CtrlAltDel(result) => {
                        let _ = result.send(crate::desktop::send_sas());
                    }
                    InputCmd::PollCursor => {
                        sync_if_due(&mut desk_name, &mut last_sync);
                        if let Some(shape) =
                            CursorShape::current(&mut cursor_handle, &mut scrolling)
                        {
                            cursor_tx.send_replace(shape);
                        }
                    }
                }
            }
        });
        (
            Self {
                epoch,
                tx: Some(tx),
                handle: Some(handle),
            },
            blocked_rx,
            cursor_rx,
        )
    }

    fn send(&self, cmd: InputCmd) {
        if let Some(tx) = &self.tx {
            if matches!(cmd, InputCmd::Action(Action::Release)) {
                self.epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            let _ = tx.send((self.epoch.load(std::sync::atomic::Ordering::Acquire), cmd));
        }
    }
}

impl Drop for InputWorker {
    fn drop(&mut self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
#[cfg(windows)]
#[path = "display_mode.rs"]
pub(crate) mod display_mode;
#[cfg(target_os = "macos")]
#[path = "macos/display_mode.rs"]
pub(crate) mod display_mode;

const WINDOWS_DPI_STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// Given a concrete Windows resolution `[w, h]` and the controller's target
/// `[req_w, req_h, req_pct]`, pick the standard Windows DPI step that best
/// preserves the controller's logical workspace size.
#[allow(dead_code)]
pub(crate) fn ideal_windows_dpi_for_resolution(
    [w, h]: [u32; 2],
    [req_w, req_h, req_pct]: [u32; 3],
) -> u32 {
    let pct = req_pct.clamp(100, 500);
    if w == req_w && h == req_h {
        return WINDOWS_DPI_STEPS
            .iter()
            .copied()
            .min_by_key(|&step| (step.abs_diff(pct), step))
            .unwrap_or(100);
    }
    let req_lw = (req_w as f64 * 100.0) / pct as f64;
    let req_lh = (req_h as f64 * 100.0) / pct as f64;
    WINDOWS_DPI_STEPS
        .iter()
        .copied()
        .filter(|&step| {
            let lw = (w * 100) / step;
            let lh = (h * 100) / step;
            step == 100 || (lw >= 640 && lh >= 480) || (req_lw < 640.0 || req_lh < 480.0)
        })
        .min_by_key(|&step| {
            let lw = (w as f64 * 100.0) / step as f64;
            let lh = (h as f64 * 100.0) / step as f64;
            let err =
                (lw - req_lw).abs() / req_lw.max(1.0) + (lh - req_lh).abs() / req_lh.max(1.0);
            ((err * 1_000_000.0).round() as u64, step.abs_diff(pct))
        })
        .unwrap_or(100)
}

/// Choose the best supported Windows `(resolution, dpi_percent)` pair for the
/// controller's `[req_w, req_h, req_pct]`. Prefers exact physical resolution,
/// otherwise matches aspect ratio first, then logical workspace size, then
/// physical pixel closeness so cross-OS HiDPI devices never end up with giant
/// or cramped scaling on an mismatched resolution.
#[allow(dead_code)]
pub(crate) fn choose_windows_display_mode(
    modes: &[[u32; 2]],
    current: [u32; 2],
    [req_w, req_h, req_pct]: [u32; 3],
) -> ([u32; 2], u32) {
    let pct = req_pct.clamp(100, 500);
    if modes.contains(&[req_w, req_h]) {
        return (
            [req_w, req_h],
            ideal_windows_dpi_for_resolution([req_w, req_h], [req_w, req_h, pct]),
        );
    }
    let req_lw = (req_w as f64 * 100.0) / pct as f64;
    let req_lh = (req_h as f64 * 100.0) / pct as f64;
    let req_aspect = req_lw / req_lh.max(1.0);

    let candidates = if modes.is_empty() {
        std::slice::from_ref(&current)
    } else {
        modes
    };
    let mut best = (current, ideal_windows_dpi_for_resolution(current, [req_w, req_h, pct]));
    let mut best_score = u64::MAX;

    for &[w, h] in candidates {
        if w < 320 || h < 240 {
            continue;
        }
        let aspect = w as f64 / h as f64;
        let aspect_err = (aspect - req_aspect).abs() / req_aspect.max(0.01);
        let step = ideal_windows_dpi_for_resolution([w, h], [req_w, req_h, pct]);
        let lw = (w as f64 * 100.0) / step as f64;
        let lh = (h as f64 * 100.0) / step as f64;
        let logical_err =
            (lw - req_lw).abs() / req_lw.max(1.0) + (lh - req_lh).abs() / req_lh.max(1.0);
        let phys_err = ((w as f64 - req_w as f64).abs() / req_w as f64
            + (h as f64 - req_h as f64).abs() / req_h as f64)
            * 0.08;
        let total = aspect_err * 3.0 + logical_err * 1.6 + phys_err;
        let score = (total * 1_000_000.0).round() as u64;
        if score < best_score {
            best_score = score;
            best = ([w, h], step);
        }
    }
    best
}
#[cfg(windows)]
fn displays() -> Result<Vec<Display>> {
    let out: Vec<Display> = crate::dxgi::enumerate_attached_outputs()?
        .into_iter()
        .map(|(index, d)| {
            let r = d.DesktopCoordinates;
            Display {
                index,
                x: r.left,
                y: r.top,
                w: r.right - r.left,
                h: r.bottom - r.top,
            }
        })
        .collect();
    anyhow::ensure!(!out.is_empty(), "没有活动显示器");
    Ok(out)
}
fn desktop_output(outputs: &[Display], previous: Display, follow_primary: bool) -> Display {
    let primary = || outputs.iter().find(|d| d.x == 0 && d.y == 0);
    let selected = outputs.iter().find(|d| d.index == previous.index);
    (if follow_primary { primary().or(selected) } else { selected.or_else(primary) })
        .or_else(||outputs.first()).copied().unwrap_or(previous)
}

// Display enumeration can lag the power request, especially on macOS.
async fn waking_displays(
    mut enumerate: impl FnMut() -> Result<Vec<Display>>,
) -> Result<Vec<Display>> {
    for _ in 0..20 {
        if let Ok(outputs) = enumerate()
            && !outputs.is_empty()
        {
            return Ok(outputs);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let outputs = enumerate()?;
    anyhow::ensure!(!outputs.is_empty(), "没有活动显示器");
    Ok(outputs)
}

fn defer_display_match(owner:bool, target:Option<[u32;3]>, state:DesktopState)->bool {
    owner && target.is_some() && state != DesktopState::Ready
}

#[test]
fn resolution_matching_defers_locked_desktop_but_resumes_ready_once() {
    let target=Some([1920,1080,100]);
    assert!(defer_display_match(true,target,DesktopState::Locked));
    assert!(defer_display_match(true,target,DesktopState::Unknown));
    assert!(!defer_display_match(true,target,DesktopState::Ready));
    assert!(!defer_display_match(true,None,DesktopState::Locked));
    assert!(!defer_display_match(false,target,DesktopState::Locked));
}

#[test]
fn deferred_privacy_ack_is_distinct_and_old_replies_remain_readable() {
    let pending=PrivacyScreenReply{allowed:true,active:false,pending:true,error:None};
    let serialized=serde_json::to_value(&pending).unwrap();
    assert_eq!(serialized["pending"],true);
    assert_eq!(serialized["active"],false);
    let legacy:PrivacyScreenReply=serde_json::from_value(serde_json::json!({"allowed":true,"active":true})).unwrap();
    assert!(legacy.active && !legacy.pending);
}

fn display_settled(previous: Display, current: Display, expected: Option<[u32; 2]>) -> bool {
    match expected {
        Some([0, 0]) => current.w != previous.w || current.h != previous.h,
        Some([w, h]) => current.w == w as i32 && current.h == h as i32,
        None => true,
    }
}

async fn settle_display(
    index: u32,
    previous: Display,
    expected: Option<[u32; 2]>,
) -> Option<Display> {
    let wait = if expected.is_some() { 1200 } else { 500 };
    let deadline = Instant::now() + Duration::from_millis(wait);
    loop {
        let found = displays()
            .ok()
            .and_then(|list| list.into_iter().find(|d| d.index == index));
        if let Some(output) = found
            && (display_settled(previous, output, expected) || Instant::now() >= deadline)
        {
            return Some(output);
        }
        if Instant::now() >= deadline {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn needs_restart(same_desktop: bool, follows_desktop: bool, failed_checks: u8) -> bool {
    if failed_checks > 0 {
        // Tolerate a transient OpenInputDesktop failure during a switch.
        failed_checks >= 2
    } else {
        !same_desktop && !follows_desktop
    }
}

/// Decides when capture failures should show the full-screen "capture paused"
/// notice vs silently retrying (e.g. while a display wakes, settles a mode
/// switch, or cold-starts GPU/FFmpeg on initial connection).
#[derive(Default)]
struct PausePolicy {
    delivered_frame: bool,
    consecutive_failures: u8,
    failing_since: Option<Instant>,
}

impl PausePolicy {
    const STARTUP_GRACE: Duration = Duration::from_millis(4500);
    const RECOVERY_GRACE: Duration = Duration::from_millis(1200);

    fn awaiting_delivery(&self) -> bool {
        !self.delivered_frame || self.consecutive_failures > 0
    }

    fn mark_delivered(&mut self) {
        self.delivered_frame = true;
        self.consecutive_failures = 0;
        self.failing_since = None;
    }

    fn record_failure(&mut self, issue: CaptureIssue, now: Instant) -> (bool, Duration) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let since = *self.failing_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        let backoff = if issue == CaptureIssue::DesktopChanged {
            Duration::ZERO
        } else if cfg!(target_os = "macos") && issue == CaptureIssue::DesktopAccess {
            match self.consecutive_failures {
                1 => Duration::from_millis(500),
                2 => Duration::from_secs(2),
                _ => Duration::from_secs(5),
            }
        } else if self.consecutive_failures == 1 {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(300)
        };
        let should_pause = match issue {
            // Permission errors should surface quickly after confirming they are not a 1-tick wake glitch.
            CaptureIssue::DesktopAccess => self.consecutive_failures >= 2,
            CaptureIssue::DesktopChanged | CaptureIssue::Video => {
                if !self.delivered_frame {
                    // During initial connection startup, stay on "等待首帧…" while retrying
                    // transient wake / mode-switch / cold encoder or decoder fallback hiccups.
                    self.consecutive_failures >= 2 && elapsed >= Self::STARTUP_GRACE
                } else {
                    // Mid-session: tolerate one quick silent retry before flashing an interruption.
                    self.consecutive_failures >= 2 || elapsed >= Self::RECOVERY_GRACE
                }
            }
        };
        (should_pause, backoff)
    }
}

pub const SIZES: &[(usize, usize, &str)] = &[
    (640, 360, "360p"),
    (960, 540, "540p"),
    (1280, 720, "720p"),
    (1360, 768, "768p"),
    (1600, 900, "900p"),
    (1920, 1080, "1080p"),
    (2048, 1152, "1152p"),
    (2304, 1296, "1296p"),
    (2560, 1440, "2K"),
    (2880, 1620, "1620p"),
    (3200, 1800, "1800p"),
    (3840, 2160, "4K"),
    (5120, 2880, "5K"),
];
pub const FPS: &[u32] = &[
    10, 15, 24, 25, 30, 45, 50, 60, 75, 90, 100, 120, 144, 165, 240,
];
pub const TARGET_SIZES: &[u8] = &[3, 5, 8, 11];

/// Optional on the wire. Legacy viewers send no bound and retain the indexed size.
/// Legacy hosts ignore this field and use the supplied indexed fallback.
#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fit {
    pub width: u16,
    pub height: u16,
    #[serde(default)]
    pub follow_source: bool,
}

impl Fit {
    const MAX_PIXELS: u32 = 3840 * 2160;
    const MAX_AXIS: u32 = 4096;

    fn valid(self) -> bool {
        self.width >= 4
            && self.height >= 2
            && u32::from(self.width) <= Self::MAX_AXIS
            && u32::from(self.height) <= Self::MAX_AXIS
            && u32::from(self.width) * u32::from(self.height) <= Self::MAX_PIXELS
    }

    // NV12 needs even dimensions; some hardware encoders also require width
    // divisible by four. Round down instead of exceeding the requested bound.
    fn fit(source: [u32; 2], bound: [u32; 2]) -> [u16; 2] {
        let [sw, sh] = source.map(|size| size.max(1) as f64);
        let [bw, bh] = bound.map(|size| size.clamp(4, Self::MAX_AXIS) as f64);
        let scale = 1.0_f64
            .min(bw / sw)
            .min(bh / sh)
            .min((f64::from(Self::MAX_PIXELS) / (sw * sh)).sqrt());
        [
            ((sw * scale).floor() as u16 / 4 * 4).max(4),
            ((sh * scale).floor() as u16 / 2 * 2).max(2),
        ]
    }

    pub fn viewport(physical: [u32; 2]) -> Self {
        let [width, height] = Self::fit(physical, physical);
        Self {
            width,
            height,
            follow_source: false,
        }
    }

    fn for_source(self, width: u32, height: u32) -> Self {
        let mut bound = [u32::from(self.width), u32::from(self.height)];
        // Use the tier's short edge, with a separate encoder limit on the long edge.
        if self.follow_source {
            bound = [Self::MAX_AXIS, bound[0].min(bound[1])];
            if height > width {
                bound.swap(0, 1);
            }
        }
        let [width, height] = Self::fit([width, height], bound);
        Self {
            width,
            height,
            follow_source: false,
        }
    }
}

/// New controllers explicitly negotiate a policy. Older controllers retain
/// the original opt-in behavior, and older hosts ignore the new field.
#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeGpuPolicy {
    AutoIntel,
    Compatible,
    Experimental,
}
impl NativeGpuPolicy {
    pub const ALL: [Self; 3] = [Self::AutoIntel, Self::Compatible, Self::Experimental];
    pub fn label(self) -> &'static str {
        match self {
            Self::AutoIntel => "自动（Intel）",
            Self::Compatible => "兼容",
            Self::Experimental => "实验",
        }
    }
    pub fn permits(self, vendor: Option<u32>, adapters: &[u32]) -> bool {
        match self {
            // A hybrid host may currently use NVENC/AMF even when DXGI
            // captures an Intel-connected output. Keep that default until
            // the hybrid hardware itself passes the same A/B acceptance.
            Self::AutoIntel => vendor == Some(0x8086)
                && adapters.contains(&0x8086)
                && !adapters.iter().any(|id| matches!(id, 0x1002 | 0x10de)),
            Self::Compatible => false,
            Self::Experimental => true,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    /// Physical width, height and system scale percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<[u32; 3]>,
    pub size: u8,
    pub fps: u32,
    pub rate: u32,
    pub hevc: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<Fit>,
    /// Logical source dimensions, used only in a host video-stream header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_size: Option<[u32; 2]>,
    /// Actual physical output captured by this ordinary desktop stream; absent on legacy/app streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_dpi: Option<u32>,
    /// Controller area used to lay out this capture generation, in pixels and dpi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_viewport: Option<[u32; 3]>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app_media: bool,
    #[serde(default)]
    pub target_cursor: bool,
    /// Explicit client opt-in to native Windows GPU encoding. Unknown old peers ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_gpu: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_gpu_policy: Option<NativeGpuPolicy>,
    #[serde(default)]
    pub cursor_updates: bool,
    /// New controllers can draw Mac cursor shapes outside decoded video.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub independent_cursor: bool,
    #[serde(default)]
    pub relative_input: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            size: 5,
            fps: 60,
            rate: 10,
            hevc: false,
            fit: None,
            source_size: None,
            screen_index: None,
            app_epoch: None,
            app_dpi: None,
            app_viewport: None,
            app_media: false,
            monitor: None,
            target_cursor: false,
            native_gpu: false,
            native_gpu_policy: None,
            cursor_updates: true,
            independent_cursor: true,
            relative_input: true,
        }
    }
}
impl Settings {
    pub fn gpu_policy(self) -> NativeGpuPolicy {
        self.native_gpu_policy.unwrap_or(if self.native_gpu {
            NativeGpuPolicy::Experimental
        } else {
            NativeGpuPolicy::Compatible
        })
    }
    pub fn controller_gpu_policy(self) -> NativeGpuPolicy {
        self.native_gpu_policy.unwrap_or(if self.native_gpu {
            NativeGpuPolicy::Experimental
        } else {
            NativeGpuPolicy::AutoIntel
        })
    }
    pub fn with_gpu_policy(mut self, policy: NativeGpuPolicy) -> Self {
        self.native_gpu_policy = Some(policy);
        // Only deliberate opt-in can activate a legacy 0.6.17 host.
        self.native_gpu = policy == NativeGpuPolicy::Experimental;
        self
    }
    pub fn relay() -> Self {
        Self {
            size: 2,
            fps: 30,
            rate: 3,
            hevc: false,
            fit: None,
            source_size: None,
            screen_index: None,
            app_epoch: None,
            app_dpi: None,
            app_viewport: None,
            app_media: false,
            monitor: None,
            target_cursor: false,
            native_gpu: false,
            native_gpu_policy: None,
            cursor_updates: true,
            independent_cursor: true,
            relative_input: true,
        }
    }
    pub fn preset(self, size: u8) -> Self {
        let (width, height, _) = SIZES[size as usize];
        Self {
            size,
            monitor: None,
            fit: Some(Fit {
                width: width as u16,
                height: height as u16,
                follow_source: true,
            }),
            ..self
        }
    }

    pub fn with_monitor(self, monitor: Option<[u32; 3]>) -> Self {
        Self { monitor, ..self }
    }

    #[cfg(test)]
    pub fn monitor(self, [w, h, scale]: [u32; 3]) -> Self {
        Self {
            monitor: Some([w, h, scale]),
            ..self.viewport([w, h])
        }
    }
    pub fn viewport(self, physical: [u32; 2]) -> Self {
        let fit = Fit::viewport(physical);
        // Older hosts understand size only. Use the largest safe preset within
        // the viewport sorted into landscape coordinates.
        let [long, short] = [fit.width.max(fit.height), fit.width.min(fit.height)];
        let size = SIZES
            .iter()
            .rposition(|&(w, h, _)| w <= usize::from(long) && h <= usize::from(short))
            .unwrap_or(0) as u8;
        Self {
            size,
            fit: Some(fit),
            monitor: None,
            ..self
        }
    }

    // Only negotiated for LAN desktops without an explicit resolution.
    // Fit caps encoding at 4K even on a real 5K desktop. RateControl can
    // subsequently lower bitrate without reconfiguring the display.
    fn native_transport(self) -> Self {
        self.preset(11).with_monitor(self.monitor)
    }

    fn for_screen(self, screen: Display) -> Self {
        let logical = [screen.w.max(1) as u32, screen.h.max(1) as u32];
        #[cfg(windows)]
        let backing = None;
        #[cfg(target_os = "macos")]
        let backing = if self.fit.is_some() && screen.index != 0 {
            core_graphics::display::CGDisplay::new(screen.index)
                .display_mode()
                .map(|mode| [mode.pixel_width() as u32, mode.pixel_height() as u32])
        } else {
            None
        };
        Self {screen_index:Some(screen.index),..self.with_screen_geometry(logical, backing)}
    }

    fn with_screen_geometry(self, logical: [u32; 2], backing: Option<[u32; 2]>) -> Self {
        // HiDPI affects the video budget, not the coordinate space used by input.
        let mut pixels = backing.filter(|size| size[0] > 0 && size[1] > 0).unwrap_or(logical);
        if (logical[0] < logical[1]) != (pixels[0] < pixels[1]) {
            pixels.swap(0, 1);
        }
        Self {
            source_size: Some(logical),
            fit: self.fit.map(|fit| fit.for_source(pixels[0], pixels[1])),
            ..self
        }
    }

    fn desktop_request(self) -> Result<Self> {
        Ok(Self {
            app_media: false,
            screen_index: None,
            app_epoch: None,
            app_dpi: None,
            app_viewport: None,
            ..self.checked()?
        })
    }

    pub(crate) fn checked(self) -> Result<Self> {
        anyhow::ensure!(
            (self.size as usize) < SIZES.len()
                && self.fit.is_none_or(Fit::valid)
                && FPS.contains(&self.fps)
                && (1..=150).contains(&self.rate),
            "无效的视频参数"
        );
        Ok(self)
    }
}
pub fn profile(mode: Settings) -> (usize, usize, u32, u32) {
    let (w, h) = mode.fit.map_or_else(
        || {
            let (w, h, _) = SIZES[mode.size as usize];
            (w, h)
        },
        |fit| (usize::from(fit.width), usize::from(fit.height)),
    );
    (w, h, mode.fps, mode.rate)
}
// Give native capture a head start. An early failure starts GDI immediately.
// Keep the other source alive until one has produced a complete frame.
#[cfg(windows)]
async fn capture_start<T>(
    native: impl std::future::Future<Output = Result<()>>,
    fallback: impl std::future::Future<Output = Result<T>>,
) -> Result<Option<T>> {
    tokio::pin!(native);
    tokio::select! {
        biased;
        result = &mut native => return match result {
            Ok(()) => Ok(None),
            Err(_) => fallback.await.map(Some),
        },
        _ = tokio::time::sleep(Duration::from_millis(160)) => {}
    }
    tokio::pin!(fallback);
    tokio::select! {
        biased;
        result = &mut native => match result {
            Ok(()) => Ok(None),
            Err(_) => fallback.await.map(Some),
        },
        result = &mut fallback => match result {
            Ok(frame) => Ok(Some(frame)),
            Err(e) => match timeout(Duration::from_millis(2500), native).await {
                Ok(Ok(())) => Ok(None),
                _ => Err(e),
            }
        }
    }
}

#[cfg(windows)]
fn native_gpu_eligible(opt_in:bool,owner:bool,privacy_or_deferred:bool,ready:bool,lan:bool,mode:Settings,color:ColorMode)->bool{
    opt_in && owner && !privacy_or_deferred && ready && lan && !mode.hevc && !mode.target_cursor && !mode.app_media && color==ColorMode::True
}
#[cfg(all(windows,test))]
#[test]
fn native_gpu_is_opt_in_and_preserves_privacy_and_compatibility(){
    let m=Settings::default();
    assert!(native_gpu_eligible(true,true,false,true,true,m,ColorMode::True));
    assert!(!native_gpu_eligible(false,true,false,true,true,m,ColorMode::True));
    assert!(!native_gpu_eligible(true,true,true,true,true,m,ColorMode::True));
    assert!(!native_gpu_eligible(true,true,false,false,true,m,ColorMode::True));
    assert!(!native_gpu_eligible(true,true,false,true,false,m,ColorMode::True));
    assert!(!native_gpu_eligible(true,false,false,true,true,m,ColorMode::True));
    assert!(!native_gpu_eligible(true,true,false,true,true,Settings{hevc:true,..m},ColorMode::True));
    assert!(!native_gpu_eligible(true,true,false,true,true,m,ColorMode::Gray));
}
#[cfg(windows)]
async fn capture(
    c: &Connection,
    mode: Settings,
    screen: Display,
    color: ColorMode,
    delay: &watch::Sender<u64>,
    follows_desktop: &std::sync::atomic::AtomicBool,
    frame_tap: &watch::Sender<Option<crate::privacy_screen::FrameOcclusionStats>>,
    allow_native: bool,
) -> Result<bool> {
    let (w, h, fps, max) = profile(mode);
    let mut initial_rate=max;
    let force_native = mode.native_gpu_policy != Some(NativeGpuPolicy::Compatible)
        && std::env::var("GDESK_NATIVE_GPU").as_deref() == Ok("1");
    let policy = if force_native { NativeGpuPolicy::Experimental } else { mode.gpu_policy() };
    let (vendor, adapters) = if allow_native && policy == NativeGpuPolicy::AutoIntel {
        (gpu_native::output_vendor(screen.index).ok(), hardware_adapter_vendors())
    } else {
        (None, Vec::new())
    };
    if allow_native && policy.permits(vendor, &adapters) {
        crate::trace("native-gpu-start",1);
        // Native GPU encoding only runs on an authorized ordinary
        // desktop. Any encoder, packetization, transport or GPU failure
        // retires the generation and falls back to the established pipeline.
        // No privacy state is inferred from the encoded stream.
        // Keep capture-to-decode latency for the UI. Rate adaptation sees
        // only transport/decoder pressure, never time spent in GPU processing.
        let (downstream, _) = watch::channel(0);
        let result=tokio::select! {
            res=gpu_native::stream(c, mode.with_gpu_policy(policy), screen, delay, &downstream)=>Some(res),
            next=adapt(c,max,max,&downstream)=>{initial_rate=next;None},
        };
        match result {
            Some(Ok(true))=>return Ok(true),
            Some(Ok(false)) if c.close_reason().is_some()=>return Ok(false),
            _=>crate::trace("native-gpu-fallback",1),
        }
    }
    // Keep DXGI duplication (or the fallback grabber) alive across bitrate
    // changes. The new encoder seeds its IDR from the latest complete frame.
    let stream = |encoders: Vec<String>, rx: watch::Receiver<Captured>| async move {
        let mut rate = initial_rate;
        loop {
            tokio::select! {
                res=encode(c,mode,rate,&encoders,rx.clone(),delay)=>return res,
                next=adapt(c,rate,max,delay)=>rate=next,
            }
        }
    };
    let encoders = if let Ok(explicit) = std::env::var("UH_ENCODER") {
        let primary = if mode.hevc {
            explicit.replace("h264_", "hevc_")
        } else {
            explicit
        };
        let mut list = vec![primary.clone()];
        if primary != "libx264" {
            list.push("libx264".into());
        }
        list
    } else {
        desktop_encoders(
            &hardware_adapter_vendors(),
            mode,
            matches!(c.remote_address().ip(), std::net::IpAddr::V4(ip) if ip.is_private()),
            std::thread::available_parallelism().map_or(1, usize::from),
        )
    };
    let index = screen.index;
    let screen_rect = (screen.x, screen.y, screen.w, screen.h);
    // The native DXGI shader only samples the desktop texture, without the hardware cursor.
    let draw_mouse = if mode.target_cursor { "1" } else { "0" };
    let size = w * h * 3 / 2;
    let [r, g, b] = color.levels();
    let filter = match color {
        ColorMode::True => {
            format!("scale={w}:{h}:flags=fast_bilinear:out_color_matrix=bt709,format=nv12")
        }
        ColorMode::Gray => format!(
            "scale={w}:{h}:flags=fast_bilinear:out_color_matrix=bt709,format=yuv420p,hue=s=0,format=nv12"
        ),
        _ => format!(
            "scale={w}:{h}:flags=fast_bilinear,format=rgb24,lutrgb=r=round(val*{r}/255)*255/{r}:g=round(val*{g}/255)*255/{g}:b=round(val*{b}/255)*255/{b},scale=out_color_matrix=bt709,format=nv12"
        ),
    };
    let gdi = || async {
        anyhow::ensure!(index == 0 || (screen.w > 0 && screen.h > 0), "缺少屏幕范围");
        let mut gdi = ffmpeg()?;
        gdi.args([
            "-f",
            "gdigrab",
            "-draw_mouse",
            draw_mouse,
            "-framerate",
            &fps.min(60).to_string(),
        ]);
        if screen.w > 0 && screen.h > 0 {
            gdi.args([
                "-offset_x",
                &screen.x.to_string(),
                "-offset_y",
                &screen.y.to_string(),
                "-video_size",
                &format!("{}x{}", screen.w, screen.h),
            ]);
        }
        gdi.args(["-i", "desktop", "-vf", &filter]);
        first_frame(gdi, size).await
    };
    let source = if !mode.target_cursor {
        follows_desktop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (tx, mut rx) = tokio::sync::watch::channel((Instant::now(), Arc::new(Vec::new())));
        // SetThreadDesktop changes thread-local OS state. Never return a thread
        // attached to Winlogon to Tokio's general-purpose blocking pool.
        let (done, mut worker) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("gdesk-capture".into())
            .spawn(move || {
                let _ = done.send(crate::dxgi::run(index, screen_rect, mode, color, tx));
            })?;
        // A driver may block inside DuplicateOutput, before the worker's own
        // static-desktop seed can run. Race a different API, not a second DXGI session.
        let native = async {
            rx.changed().await?;
            anyhow::ensure!(rx.borrow().1.len() == size, "采集帧尺寸错误");
            Ok::<_, anyhow::Error>(())
        };
        let started = capture_start(native, gdi()).await;
        if !matches!(started, Ok(None)) && matches!(worker.try_recv(), Ok(Ok(true))) {
            return Ok(true);
        }
        match started {
            Ok(None) => {
                let mut tap_rx = rx.clone();
                // Privacy verification only consumes sampled statistics, not
                // another reference to the full raw frame.
                frame_tap.send_replace(crate::privacy_screen::analyze_nv12_frame(
                    &tap_rx.borrow_and_update().1, w, h,
                ));
                let tap = async {
                    while tap_rx.changed().await.is_ok() {
                        frame_tap.send_replace(crate::privacy_screen::analyze_nv12_frame(
                            &tap_rx.borrow_and_update().1, w, h,
                        ));
                    }
                    std::future::pending::<()>().await;
                };
                tokio::select! {
                    _ = tap => unreachable!(),
                    done = worker => {
                        if matches!(done, Ok(Ok(true))) {
                            return Ok(true);
                        }
                    },
                    result = stream(encoders.clone(), rx) => return result.map(|()| false),
                }
                None
            }
            Ok(source) => source,
            Err(_) => None,
        }
    } else {
        None
    };
    follows_desktop.store(false, std::sync::atomic::Ordering::Relaxed);
    let (_source, mut raw, first) = match source {
        Some(source) => source,
        None => {
            let mut grab = ffmpeg()?;
            grab.args([
                "-filter_threads",
                "4",
                "-f",
                "lavfi",
                "-i",
                &format!("ddagrab=output_idx={index}:framerate={fps}:draw_mouse={draw_mouse}:dup_frames=0"),
                "-vf",
                &format!("hwdownload,format=bgra,{filter}"),
            ]);
            match timeout(Duration::from_millis(450), first_frame(grab, size)).await {
                Ok(Ok(pair)) => pair,
                _ => gdi().await?,
            }
        }
    };

    // Keep the last image for exact duplicate detection, including GDI polling.
    let first = Arc::new(first);
    frame_tap.send_replace(crate::privacy_screen::analyze_nv12_frame(&first, w, h));
    let (latest, rx) = tokio::sync::watch::channel((Instant::now(), first));
    let grab_frames = async {
        let mut next = vec![0; size];
        loop {
            match read_frame(raw, next).await {
                Ok(pair) => (raw, next) = pair,
                Err(e) => break Err(e),
            }
            if *latest.borrow().1.as_ref() != next {
                let frame = Arc::new(next);
                frame_tap.send_replace(crate::privacy_screen::analyze_nv12_frame(&frame, w, h));
                let old = latest.send_replace((Instant::now(), frame)).1;
                next = Arc::try_unwrap(old).unwrap_or_else(|_| vec![0; size]);
            }
        }
    };
    tokio::select! {
        res = grab_frames => res.map(|()| false),
        res = stream(encoders, rx) => res.map(|()| false),
    }
}

// A larger kernel pipe avoids thousands of cross-process handoffs per frame.
// Keep its capacity below one frame at 720p and above. The ACK window still bounds
// the number of submitted frames independently of OS pipe capacity.
#[cfg(windows)]
fn frame_pipe() -> std::io::Result<(std::fs::File, std::fs::File)> {
    use std::{os::windows::io::FromRawHandle, ptr};
    let (mut r, mut w) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: CreatePipe returns two distinct owned handles on success. Each File
    // closes exactly one handle, including on early cancellation of an encoder.
    unsafe {
        if windows_sys::Win32::System::Pipes::CreatePipe(&mut r, &mut w, ptr::null(), 512 * 1024)
            == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok((
            std::fs::File::from_raw_handle(r),
            std::fs::File::from_raw_handle(w),
        ))
    }
}
// A single NV12 frame spans many Windows pipe reads. Schedule the complete
// read as one blocking job so small chunks never bounce through the runtime.
async fn read_frame(
    mut pipe: std::fs::File,
    mut bytes: Vec<u8>,
) -> Result<(std::fs::File, Vec<u8>)> {
    tokio::task::spawn_blocking(move || {
        std::io::Read::read_exact(&mut pipe, &mut bytes)?;
        Ok((pipe, bytes))
    })
    .await?
}

#[cfg(windows)]
async fn first_frame(
    mut cmd: Command,
    size: usize,
) -> Result<(tokio::process::Child, std::fs::File, Vec<u8>)> {
    let (pipe, out) = frame_pipe()?;
    let child = cmd
        .stdout(out)
        .args([
            "-fps_mode",
            "passthrough",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .spawn()?;
    drop(cmd);
    let (pipe, bytes) =
        timeout(Duration::from_millis(1200), read_frame(pipe, vec![0; size])).await??;
    Ok((child, pipe, bytes))
}

fn encoder_target_bitrate(encoder: &str, max_mbps: u32) -> String {
    if encoder.ends_with("_nvenc") || encoder == "libx264" || encoder == "libx265" {
        "0".into()
    } else if cfg!(windows) && (encoder.ends_with("_qsv") || encoder.ends_with("_amf")) {
        // A target equal to maxrate selects CBR on QSV. Keep a distinct,
        // lower VBR target so small text/window motion does not chase the
        // full ceiling. The cap is still available for complex frames.
        format!("{}k", max_mbps * 600)
    } else {
        format!("{max_mbps}M")
    }
}

/// Size the encoder VBV buffer generously enough that scene switches and rapid
/// HiDPI scrolling do not starve VBV and collapse QP into multi-second blur,
/// while still bounding long-term bitrate to the user/ABR cap.
fn encoder_bufsize_kbps(encoder: &str, max_mbps: u32, lan: bool) -> u32 {
    if encoder == "libx264" || encoder == "libx265" {
        max_mbps * if lan { 1500 } else { 1000 }
    } else {
        max_mbps * if lan { 1000 } else { 500 }
    }
}

#[test]
fn windows_hardware_bitrate_target_is_below_the_ceiling() {
    let expected = if cfg!(windows) { "6000k" } else { "10M" };
    assert_eq!(encoder_target_bitrate("h264_qsv", 10), expected);
    assert_eq!(encoder_target_bitrate("hevc_amf", 10), expected);
    assert_eq!(encoder_target_bitrate("h264_nvenc", 10), "0");
    assert_eq!(encoder_target_bitrate("libx264", 10), "0");
    assert_eq!(encoder_target_bitrate("libx265", 10), "0");
    assert_eq!(encoder_bufsize_kbps("libx264", 10, true), 15000);
    assert_eq!(encoder_bufsize_kbps("libx264", 10, false), 10000);
    assert_eq!(encoder_bufsize_kbps("h264_nvenc", 10, true), 10000);
    assert_eq!(encoder_bufsize_kbps("h264_nvenc", 10, false), 5000);
}

// On hybrid-GPU Windows systems (e.g. Intel iGPU as adapter 0 + NVIDIA/AMD dGPU),
// prefer dedicated hardware encoders (NVENC > AMF > QSV) and fall back through
// remaining hardware encoders to libx264.
fn windows_encoders(vendors: &[u32], hevc: bool) -> Vec<String> {
    let prefix = if hevc { "hevc" } else { "h264" };
    let mut out = Vec::new();
    for &(vendor_id, suffix) in &[(0x10de, "nvenc"), (0x1002, "amf"), (0x8086, "qsv")] {
        if vendors.contains(&vendor_id) {
            out.push(format!("{prefix}_{suffix}"));
        }
    }
    out.push("libx264".into());
    out
}

// At modest resolutions a CPU with spare parallelism can return an isolated
// drag update without waiting for AMF's next input. Keep hardware available
// for fallback, higher pixel rates and HEVC.
fn desktop_encoders(vendors: &[u32], mode: Settings, lan: bool, threads: usize) -> Vec<String> {
    let mut list = windows_encoders(vendors, mode.hevc);
    let (w, h, fps, _) = profile(mode);
    if lan
        && threads >= 8
        && w * h <= 1920 * 1080
        && fps <= 60
        && list.first().is_some_and(|enc| enc == "h264_amf")
    {
        list.rotate_right(1);
    }
    list
}

#[cfg(windows)]
fn hardware_adapter_vendors() -> Vec<u32> {
    use windows::Win32::Graphics::Dxgi::*;
    let mut vendors = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return vendors;
    };
    for index in 0..16 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let mut desc = DXGI_ADAPTER_DESC1::default();
        if unsafe { adapter.GetDesc1(&mut desc) }.is_err() {
            continue;
        }
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 || desc.VendorId == 0x1414 {
            continue;
        }
        if !vendors.contains(&desc.VendorId) {
            vendors.push(desc.VendorId);
        }
    }
    vendors
}

struct ResetOnDrop(quinn::SendStream);
impl Drop for ResetOnDrop {
    fn drop(&mut self) {
        let _ = self.0.reset(0u32.into());
    }
}

async fn encode(
    c: &Connection,
    mode: Settings,
    rate: u32,
    encoders: &[String],
    rx: watch::Receiver<Captured>,
    delay: &watch::Sender<u64>,
) -> Result<()> {
    encode_observed(c, mode, rate, encoders, rx, delay, None).await
}
async fn encode_observed(
    c: &Connection,
    mode: Settings,
    rate: u32,
    encoders: &[String],
    mut rx: watch::Receiver<Captured>,
    delay: &watch::Sender<u64>,
    decoded_epoch: Option<&std::sync::atomic::AtomicU64>,
) -> Result<()> {
    let (w, h, fps, _) = profile(mode);
    let lan = is_lan_ip(c.remote_address().ip());
    let mut choices = encoders.iter();
    let mut retry = None;
    loop {
        let retrying = retry.is_some();
        let Some(encoder) = retry.take().or_else(|| choices.next()) else {
            break;
        };
        let enc = encoder.as_str();
        if cfg!(test) && std::env::var("GDESK_DISPLAY_WAKE_TRACE").as_deref()==Ok("1"){eprintln!("WAKE_ENCODER {enc}");}
        let hevc = enc.starts_with("hevc_") || enc == "libx265";
        let bufsize_kbps = encoder_bufsize_kbps(enc, rate, lan);
        let mut cmd = ffmpeg()?;
        let (input, mut writer) = frame_pipe()?;
        // Capture already produces BT.709 limited-range NV12. Declare it on
        // the rawvideo input so FFmpeg does not auto-insert a CPU swscale
        // NV12 -> RGB -> NV12 color-matrix conversion before encoding.
        cmd.stdin(input).args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "nv12",
            "-s",
            &format!("{w}x{h}"),
            "-r",
            &fps.to_string(),
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-i",
            "pipe:0",
            "-fps_mode",
            "passthrough",
            "-c:v",
            &enc,
        ]);
        if enc == "hevc_videotoolbox" {
            // Failure must select the explicit low-latency software fallback.
            cmd.args(["-realtime", "1", "-allow_sw", "0"]);
        }
        if enc == "libx265" {
            let max_kbps = rate * 1000;
            cmd.args([
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-crf",
                "22",
                "-x265-params",
                &format!("log-level=error:frame-threads=1:vbv-maxrate={max_kbps}:vbv-bufsize={bufsize_kbps}"),
            ]);
        }
        if enc.ends_with("_amf") {
            cmd.args(["-usage", "ultralowlatency", "-async_depth", "1"]);
        }
        if enc.ends_with("_qsv") {
            cmd.args(["-async_depth", "1", "-look_ahead", "0"]);
        }
        if enc == "libx264" {
            // superfast enables CABAC + 8x8dct at nearly the same encode time as ultrafast,
            // preventing sharp Retina/desktop text from collapsing under motion.
            cmd.args([
                "-preset",
                "superfast",
                "-tune",
                "zerolatency",
                "-crf",
                "21",
                "-sc_threshold",
                "0",
            ]);
        }
        if enc.ends_with("_nvenc") {
            cmd.args([
                "-rc",
                "vbr",
                "-cq",
                "21",
                "-rc-lookahead",
                "0",
                "-preset",
                "p2",
                "-tune",
                "ull",
                "-zerolatency",
                "1",
                "-delay",
                "0",
            ]);
        }
        // A bitrate selection is a ceiling. Avoid spending the full target on a
        // tiny changed area. Reliable streams restart with an IDR on reconfiguration.
        let average = encoder_target_bitrate(&enc, rate);
        cmd.args([
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-g",
            &(fps * 30).to_string(),
            "-bf",
            "0",
        ]);
        if enc != "libx265" {
            cmd.args([
                "-b:v",
                &average,
                "-maxrate",
                &format!("{rate}M"),
                "-bufsize",
                &format!("{bufsize_kbps}k"),
            ]);
        }
        cmd.args([
            "-flush_packets",
            "1",
            "-f",
            "nut",
            "pipe:1",
        ]);
        let encoder_started=Instant::now();
        let mut child = cmd.spawn()?;
        drop(cmd);
        crate::trace("encoder-start-mbps", rate as u64);
        let mut output = child.stdout.take().unwrap();
        let (stream, mut ack) = c.open_bi().await?;
        let mut stream = ResetOnDrop(stream);
        stream.0.set_priority(-2)?;
        write(&mut stream.0, &Settings { hevc, rate, ..mode }).await?;
        // Bound the entire pipeline, including QUIC retransmits and decoder buffering.
        // Never discard arbitrary compressed bytes from a reference chain.
        let rx = &mut rx;
        // A driver can accept raw input and produce no output. Bound both
        // the initial pipe write and decode ACK with the same deadline.
        let first_budget = if cfg!(windows) && enc != "libx264" && enc != "libx265" {
            // Cold GPU / FFmpeg initialization plus client decoder cold start can take >1.5 s.
            let init_ms = if enc.ends_with("_qsv") { 4000 } else { 3000 };
            Duration::from_millis(init_ms) + (c.rtt() * 4).min(Duration::from_secs(3))
        } else {
            Duration::from_secs(6)
        };
        // A live control channel says nothing about FFmpeg or decode progress.
        // Bound a stalled pipe as well as a full ACK window, even after startup.
        let mut stalled = false;
        let timed_out = &mut stalled;
        let feed = async move {
            if rx.borrow().1.is_empty() {
                timeout(Duration::from_secs(6),async{
                    while rx.borrow().1.is_empty(){rx.changed().await?;}
                    Ok::<(),anyhow::Error>(())
                }).await??;
            }
            let startup = tokio::time::Instant::now() + first_budget;
            // AMF and FFmpeg VideoToolbox can withhold the last packet until the
            // next input. A single repeat drains an isolated image, including
            // the IDR and the final position of a drag. No periodic idle feed.
            let needs_drain = enc.ends_with("_amf") || enc == "hevc_videotoolbox";
            let mut pending = VecDeque::<(Option<Instant>, tokio::time::Instant)>::new();
            let mut drain = None;
            let mut drain_at = tokio::time::Instant::now();
            let mut first = true;
            let mut primed = false;
            let mut deadline = startup;
            let interval = Duration::from_secs_f64(1.0 / fps as f64);
            let mut window = FrameWindow::default();
            loop {
                let repeat = if first {
                    false
                } else {
                    let room = pending.len() < window.limit(c.rtt(), interval) + usize::from(needs_drain || !primed);
                    tokio::select! {
                        biased;
                        result=ack.read_u8(),if !pending.is_empty()=>{
                            result?;
                            let (stamp, _) = pending.pop_front().unwrap();
                            // Do not extend an older outstanding frame's budget
                            // merely because another frame (or tail drain) was
                            // acknowledged. A static desktop with no pending
                            // actual image remains idle indefinitely.
                            deadline = oldest_media_deadline(&pending, lan, c.rtt());
                            let Some(stamp) = stamp else { continue };
                            let elapsed=stamp.elapsed();
                            crate::trace("capture-to-ack-us", elapsed.as_micros() as u64);
                            if primed {window.observe(elapsed,interval);}
                            if !primed && let (Some(out), Some(epoch)) = (decoded_epoch, mode.app_epoch) {
                                out.store(epoch, std::sync::atomic::Ordering::Release);
                            }
                            if !primed {
                                crate::trace("first-decode-ack-ms",tokio::time::Instant::now().saturating_duration_since(startup-first_budget).as_millis() as u64);
                            }
                            primed=true;
                            if pending.is_empty() || !needs_drain { drain = None; }
                            // The reverse path of the decode ACK is approximated by half the RTT.
                            delay.send_replace(elapsed.saturating_sub(c.rtt()/2).as_millis() as u64);
                            continue;
                        }
                        _=tokio::time::sleep_until(deadline),if !primed || pending.iter().any(|(stamp, _)| stamp.is_some())=>{
                            *timed_out = primed;
                            anyhow::bail!("视频解码确认超时");
                        },
                        changed=rx.changed(),if primed && room=>{changed?; false},
                        _=tokio::time::sleep_until(drain_at),if room && drain.is_some()=>true,
                    }
                };
                first = false;
                let (stamp, frame) = if repeat {
                    (None, drain.take().unwrap())
                } else {
                    let (stamp, frame) = rx.borrow_and_update().clone();
                    if needs_drain || (!primed && enc!="libx264" && enc!="libx265") {
                        drain = Some(frame.clone());
                        drain_at = tokio::time::Instant::now()
                            + if primed {interval+Duration::from_millis(4)}
                              else if needs_drain {Duration::ZERO}
                              else {Duration::from_millis(90)};
                    }
                    (Some(stamp), frame)
                };
                let submitted = tokio::time::Instant::now();
                if let Some(stamp) = stamp {
                    crate::trace("capture-to-submit-us", stamp.elapsed().as_micros() as u64);
                }
                if primed && !pending.iter().any(|(stamp, _)| stamp.is_some()) {
                    // A new burst after idle gets a full budget. Additional
                    // captures must never extend an outstanding frame's wait.
                    deadline = submitted + media_progress_budget(lan, c.rtt());
                }
                let write_frame = tokio::task::spawn_blocking(move || {
                    let result = std::io::Write::write_all(&mut writer, &frame);
                    (writer, result)
                });
                let (pipe, result) = match tokio::time::timeout_at(deadline, write_frame).await {
                    Ok(result) => result?,
                    Err(_) => {
                        *timed_out = primed;
                        anyhow::bail!("视频编码输入超时");
                    }
                };
                if let Err(e) = result {
                    break Err::<(), anyhow::Error>(e.into());
                }
                writer = pipe;
                crate::trace("pipe-write-us", submitted.elapsed().as_micros() as u64);
                pending.push_back((stamp, submitted));
                crate::trace("inflight", pending.len() as u64);
                if let Some((_, oldest)) = pending.iter().find(|(stamp, _)| stamp.is_some()) {
                    crate::trace("oldest-frame-ms", oldest.elapsed().as_millis() as u64);
                }
            }
        };
        let forward=async {
            if cfg!(test) && std::env::var("GDESK_DISPLAY_WAKE_TRACE").as_deref()==Ok("1"){
                let mut first=vec![0u8;65536];
                let n=output.read(&mut first).await?;
                eprintln!("WAKE_ENCODE_BYTES ms={} n={}",encoder_started.elapsed().as_millis(),n);
                if n==0{return Ok(0u64);}
                stream.0.write_all(&first[..n]).await?;
            }
            tokio::io::copy(&mut output,&mut stream.0).await
        };
        tokio::select! {
            res = feed => { if c.close_reason().is_some() {return res;} },
            res = forward => {
                if c.close_reason().is_some() {
                    res?;
                }
            }
        }
        if stalled {
            crate::trace("media-stall", u64::from(retrying));
            // Reset only this stream. The replacement sends an IDR from
            // the latest capture, keeping transport, capture and input live.
            if !retrying {
                retry = Some(encoder);
            }
        }
    }
    anyhow::bail!("采集或编码失败")
}

fn media_progress_budget(lan: bool, rtt: Duration) -> Duration {
    // Healthy LAN sessions should never replay seconds-old compressed video.
    // Allow several RTTs for retransmission; preserve longer WAN recovery.
    if lan {
        (rtt * 8).clamp(Duration::from_millis(450), Duration::from_secs(2))
    } else {
        (rtt * 8).clamp(Duration::from_secs(2), Duration::from_secs(10))
    }
}

fn oldest_media_deadline(
    pending: &VecDeque<(Option<Instant>, tokio::time::Instant)>,
    lan: bool, rtt: Duration,
) -> tokio::time::Instant {
    let submitted = pending.iter().find(|(stamp, _)| stamp.is_some())
        .map(|(_, submitted)| *submitted)
        .unwrap_or_else(tokio::time::Instant::now);
    submitted + media_progress_budget(lan, rtt)
}

#[test]
fn stale_video_deadline_does_not_slide_with_ack_progress() {
    let now = tokio::time::Instant::now();
    let stamp = Instant::now();
    let rtt = Duration::from_millis(4);
    let mut pending = VecDeque::from([
        (None, now - Duration::from_millis(100)),
        (Some(stamp), now - Duration::from_millis(400)),
        (Some(stamp), now),
    ]);
    let expires = oldest_media_deadline(&pending, true, rtt);
    assert_eq!(expires, now + Duration::from_millis(50));
    pending.pop_front();
    assert_eq!(oldest_media_deadline(&pending, true, rtt), expires);
    pending.pop_front();
    assert_eq!(oldest_media_deadline(&pending, true, rtt), now + Duration::from_millis(450));
    assert_eq!(media_progress_budget(false, rtt), Duration::from_secs(2));
}
// A short network RTT can hide two frame periods spent encoding and
// decoding. Allow one more frame only after repeated late ACKs. Back off
// when the pipeline is overloaded so latency cannot keep growing.
#[derive(Default)]
struct FrameWindow {
    late: u8,
    overloaded: u8,
}
impl FrameWindow {
    fn observe(&mut self, elapsed: Duration, interval: Duration) {
        self.overloaded = if elapsed >= interval * 3 {
            (self.overloaded + 1).min(5)
        } else {
            self.overloaded.saturating_sub(1)
        };
        if elapsed >= interval * 3 {
            self.late = 0;
        } else if elapsed >= interval * 2 {
            self.late = (self.late + 1).min(6);
        } else {
            self.late = self.late.saturating_sub(1);
        }
    }
    fn limit(&self, rtt: Duration, interval: Duration) -> usize {
        if rtt < interval && self.overloaded >= 3 {
            // On LAN, stop feeding old frames while the codec is behind.
            // The watch channel will supply the newest capture after the ACK.
            1
        } else if rtt > interval || (!cfg!(windows) && self.late >= 4) {
            3
        } else {
            2
        }
    }
}

#[test]
fn frame_window_uses_decode_acks_and_bounds_backlog() {
    let mut window = FrameWindow::default();
    let frame = Duration::from_millis(16);
    for _ in 0..4 {
        assert_eq!(window.limit(Duration::ZERO, frame), 2);
        window.observe(frame * 2, frame);
    }
    assert_eq!(
        window.limit(Duration::ZERO, frame),
        if cfg!(windows) { 2 } else { 3 }
    );
    window.observe(frame * 4, frame);
    assert_eq!(window.limit(Duration::ZERO, frame), 2);
    assert_eq!(window.limit(frame * 2, frame), 3);
    for _ in 0..4 {
        window.observe(frame * 4, frame);
    }
    assert_eq!(window.limit(Duration::ZERO, frame), 1);
    assert_eq!(window.limit(frame * 2, frame), 3);
    for _ in 0..3 {
        window.observe(frame, frame);
    }
    assert_eq!(window.limit(Duration::ZERO, frame), 2);
}

// Only count time after compressed data arrived. Quiet desktops and gaps
// between network bursts should not be interpreted as slow decoder output.
#[derive(Default)]
struct DecodeHealth {
    warmed: bool,
    slow: u8,
}
impl DecodeHealth {
    fn observe(&mut self, since_packet: Duration, fps: u32) -> bool {
        if !self.warmed {
            self.warmed = true;
            return false;
        }
        let budget = Duration::from_millis((1500 / fps as u64).max(25));
        if since_packet > budget {
            self.slow = self.slow.saturating_add(2);
        } else {
            self.slow = self.slow.saturating_sub(1);
        }
        self.slow >= 8
    }
}

// Older hosts report actual display dimensions in the screen name, but
// their encoded video can still be a fixed (stretched) preset. Unparseable
// labels intentionally fall back to the declared encoded size.
fn source_geometry(
    mode: Settings,
    screens: &[(u32, String)],
    selected: Option<u32>,
) -> Option<[u32; 2]> {
    mode.source_size.and_then(valid_display_size).or_else(|| {
        let (_, title) = match selected {
            Some(id) => screens.iter().find(|(index, _)| *index == id)?,
            None => screens.first()?,
        };
        display_size_hint(title)
    })
}

#[test]
fn source_geometry_repairs_legacy_aspect_without_guessing() {
    let screens = vec![
        (0, "屏幕 1 · 2560×1600".to_owned()),
        (2, "屏幕 2 · 1080×1920".to_owned()),
    ];
    let mode = Settings::default(); // encoded 1920 by 1080, potentially stretched
    assert_eq!(source_geometry(mode, &screens, None), Some([2560, 1600]));
    assert_eq!(source_geometry(mode, &screens, Some(2)), Some([1080, 1920]));
    assert_eq!(source_geometry(mode, &screens, Some(99)), None);
    assert_eq!(source_geometry(mode, &[(0, "Display".into())], None), None);
    assert_eq!(
        source_geometry(
            Settings {
                source_size: Some([3440, 1440]),
                ..mode
            },
            &screens,
            None
        ),
        Some([3440, 1440])
    );
}

// ResetOnDrop retires obsolete media streams, including during login.
// The length prefix uses Tokio IO, the payload uses Quinn's read_exact.
fn retired_media_stream(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<quinn::ReadExactError>(),
        Some(quinn::ReadExactError::ReadError(quinn::ReadError::Reset(code))) if *code == 0u32.into())
        || error.downcast_ref::<std::io::Error>().and_then(|e| e.get_ref())
            .and_then(|e| e.downcast_ref::<quinn::ReadError>())
            .is_some_and(|e| matches!(e, quinn::ReadError::Reset(code) if *code == 0u32.into()))
}

// egui 0.33 schedules a second pass for zero-delay requests. A nonzero
// delay below predicted_dt still wakes the event loop immediately, once.
// Video has no frame-delayed layout response. Keep UI invalidations separate.
fn request_video_repaint(ctx: &eframe::egui::Context, id: eframe::egui::ViewportId) {
    ctx.request_repaint_after_for(Duration::from_nanos(1), id);
}

#[test]
fn decoded_video_wakes_once_without_an_extra_pass() {
    use eframe::egui::{Context, ViewportId};
    let ctx = Context::default();
    let id = ViewportId::ROOT;
    let pass = || ctx.run(Default::default(), |_| {}).viewport_output[&id].repaint_delay;
    for _ in 0..4 {
        pass();
    }
    let wakes = Arc::new(Mutex::new(Vec::new()));
    let out = wakes.clone();
    ctx.set_request_repaint_callback(move |info| {
        out.lock().unwrap().push((info.viewport_id, info.delay));
    });
    request_video_repaint(&ctx, id);
    request_video_repaint(&ctx, id);
    assert_eq!(*wakes.lock().unwrap(), [(id, Duration::ZERO)]);
    assert_eq!(pass(), Duration::MAX);
    ctx.request_repaint_of(id);
    assert_eq!(pass(), Duration::ZERO);
}

async fn render(c: &Connection, p: &PanelRef) -> Result<()> {
    let mut incoming = c.accept_bi().await?;
    loop {
        let (mut ack, mut stream) = incoming;
        let scoped_only = p.lock().unwrap().app_window;
        let mode = read::<Settings>(&mut stream).await;
        let mode = match mode {
            Ok(mode) if scoped_only == mode.app_media => mode.checked()?,
            Ok(_) => {
                incoming = c.accept_bi().await?;
                continue;
            }
            _ if scoped_only || mode.as_ref().is_err_and(retired_media_stream) => {
                let _ = stream.stop(0u32.into());
                let _ = ack.reset(0u32.into());
                incoming = c.accept_bi().await?;
                continue;
            }
            Err(e) => return Err(e),
        };
        let (w, h, fps, _) = profile(mode);
        if cfg!(test) && std::env::var("GDESK_DISPLAY_WAKE_TRACE").as_deref()==Ok("1"){eprintln!("WAKE_DECODER hevc={}",mode.hevc);}
        let (software, source_size) = {
            let mut panel = p.lock().unwrap();
            panel.video.delay_ms = None;
            (
                panel.video.software || (cfg!(windows) && mode.app_media && !mode.hevc && w*h <= 1920*1080),
                source_geometry(mode, &panel.screens, mode.screen_index.or(panel.selected_screen)),
            )
        };
        let decoder_started=Instant::now();
        let (mut stdout, out) = frame_pipe()?;
        let mut child = ffmpeg()?
            .stdout(out)
            .stdin(Stdio::piped())
            .args([
                "-fflags",
                "+noparse+nofillin",
                "-flags",
                "low_delay",
                "-probesize",
                "32",
                "-fpsprobesize",
                "0",
                "-analyzeduration",
                "1",
                "-threads",
                "1",
                "-hwaccel",
                if software {
                    "none"
                } else if cfg!(target_os = "macos") {
                    "videotoolbox"
                } else {
                    "d3d11va"
                },
                "-f",
                "nut",
                "-i",
                "pipe:0",
                "-fps_mode",
                "passthrough",
                "-threads",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "nv12",
                "pipe:1",
            ])
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();

        let last_packet = Mutex::new(Instant::now());
        let received = std::sync::atomic::AtomicU64::new(0);
        let received_total = std::sync::atomic::AtomicU64::new(0);
        let stream_ended = std::sync::atomic::AtomicBool::new(false);
        let stdin_broken = std::sync::atomic::AtomicBool::new(false);
        let pump = async {
            let mut buf = vec![0; 65536];
            loop {
                match stream.read(&mut buf).await {
                    Ok(Some(n)) => {
                        *last_packet.lock().unwrap() = Instant::now();
                        crate::trace("rx", n as u64);
                        received.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                        let previous=received_total.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                        if previous==0 && cfg!(test) && std::env::var("GDESK_DISPLAY_WAKE_TRACE").as_deref()==Ok("1") {
                            eprintln!("WAKE_RX_BYTES ms={} n={}",decoder_started.elapsed().as_millis(),n);
                        }
                        if stdin.write_all(&buf[..n]).await.is_err() {
                            stdin_broken.store(true, std::sync::atomic::Ordering::Release);
                            break;
                        }
                    }
                    Ok(None) | Err(_) => {
                        stream_ended.store(true, std::sync::atomic::Ordering::Release);
                        break;
                    }
                }
            }
        };
        let stats = async {
            let mut start = Instant::now();
            let mut last = p.lock().unwrap().decoded;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let elapsed = start.elapsed().as_secs_f64();
                start = Instant::now();
                let bytes = received.swap(0, std::sync::atomic::Ordering::Relaxed);
                let mut panel = p.lock().unwrap();

                panel.video.mbps = bytes as f64 * 8e-6 / elapsed;
                panel.video.path = crate::net::PathBadge::from_remote(c.remote_address());
                panel.video.rtt = c.rtt();
                panel.info = format!(
                    "{w} × {h}   {}   {:.1} FPS   {:.2} Mbps   RTT {} ms",
                    if mode.hevc { "HEVC" } else { "H.264" },
                    (panel.decoded - last) as f64 / elapsed,
                    bytes as f64 * 8e-6 / elapsed,
                    c.rtt().as_millis()
                );
                last = panel.decoded;
            }
        };
        let mut fallback = false;
        let decoded_this_stream = std::sync::atomic::AtomicU64::new(0);
        let frames = async {
            let mut health = DecodeHealth::default();
            let mut bytes = vec![0; w * h * 3 / 2];
            while let Ok(pair) = read_frame(stdout, bytes).await {
                (stdout, bytes) = pair;
                let decoded_at = Instant::now();
                let previous=decoded_this_stream.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if previous==0 && cfg!(test) && std::env::var("GDESK_DISPLAY_WAKE_TRACE").as_deref()==Ok("1"){
                    eprintln!("WAKE_RENDER_FRAME ms={}",decoder_started.elapsed().as_millis());
                }
                crate::trace("decode", 0);
                if !software
                    && health.observe(last_packet.lock().unwrap().elapsed(), fps)
                    && p.lock().unwrap().controls.is_some()
                {
                    fallback = true;
                    break;
                }
                // Acknowledge a complete decode before waiting for UI locks or a new buffer.
                if ack.write_u8(1).await.is_err() {
                    break;
                }
                let (old, repaint) = {
                    let mut panel = p.lock().unwrap();
                    if mode.app_epoch.unwrap_or(0) < panel.app_min_epoch { break; }
                    panel.video.actual = mode;
                    if !panel.awaiting_switch { panel.switching = false; }
                    // A freshly decoded frame on an active stream supersedes any earlier
                    // capture-paused notice without waiting for an out-of-order control reply.
                    if panel.video.paused && !panel.app_parked {
                        panel.video.paused = false;
                        panel.video.pause_reason = None;
                    }
                    panel.decoded += 1;
                    let old = panel.frame.replace(crate::renderer::Frame {
                        size: [w, h],
                        source_size,
                        data: bytes,
                        decoded_at,
                    });
                    if old.is_some() {
                        crate::trace("superseded", 1);
                    }
                    (old.or_else(|| panel.spare.take()), panel.repaint.clone())
                };
                if let Some((ctx, id)) = repaint {
                    request_video_repaint(&ctx, id);
                }
                bytes = old
                    .filter(|f| f.size == [w, h])
                    .map(|f| f.data)
                    .unwrap_or_else(|| vec![0; w * h * 3 / 2]);
            }
        };
        let mut trigger_cpu_fallback = false;
        let next_stream = tokio::select! {
            _ = stats => unreachable!(),
            next = c.accept_bi() => Some(next?),
            _ = pump => {
                // If local FFmpeg hardware decode died before producing any frame
                // while the remote stream was still open, switch to CPU decoding.
                if !software
                    && stdin_broken.load(std::sync::atomic::Ordering::Acquire)
                    && decoded_this_stream.load(std::sync::atomic::Ordering::Relaxed) == 0
                {
                    trigger_cpu_fallback = true;
                }
                None
            },
            _ = frames => {
                let hw_init_failed = decoded_this_stream.load(std::sync::atomic::Ordering::Relaxed) == 0
                    && received_total.load(std::sync::atomic::Ordering::Relaxed) > 0
                    && !stream_ended.load(std::sync::atomic::Ordering::Acquire);
                if !software && (fallback || hw_init_failed) {
                    trigger_cpu_fallback = true;
                }
                None
            },
        };
        if trigger_cpu_fallback {
            let refresh = p.lock().unwrap().controls.clone();
            if let Some(tx) = refresh {
                crate::trace("cpu", 1);
                p.lock().unwrap().video.software = true;
                let _ = tx.send(Action::Refresh);
            }
        }
        incoming = match next_stream {
            Some(next) => next,
            None => c.accept_bi().await?,
        };
    }
}
#[cfg(windows)]
use crate::desktop::input_name;
#[cfg(target_os = "macos")]
use mac::input_name;
fn can_park_for_app(
    desktop: DesktopState,
    privacy_required: bool,
    overlay_active: bool,
    overlay_healthy: bool,
    lock_required: bool,
    lock_enabled: bool,
) -> bool {
    desktop == DesktopState::Ready
        && overlay_healthy
        && (!privacy_required || overlay_active)
        && (!lock_required || lock_enabled)
}

struct ParkPrivacy {
    guard: Option<crate::privacy_screen::Guard>,
    lock: Arc<std::sync::atomic::AtomicBool>,
    state: Shared,
}

impl Drop for ParkPrivacy {
    fn drop(&mut self) {
        if !self.lock.load(std::sync::atomic::Ordering::Acquire) { return; }
        let Some(guard) = self.guard.take() else { return; };
        let state = self.state.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            let _ = crate::privacy_screen::lock_screen();
            // App shutdown may cancel verification; don't uncover the desktop first.
            std::mem::forget(guard);
            return;
        };
        runtime.spawn(async move {
            if app_desktop_state() != DesktopState::Locked {
                let result = crate::privacy_screen::lock_for_remote_exit().await;
                if result.is_err() || app_desktop_state() != DesktopState::Locked {
                    crate::note(&state, "未确认远端锁屏，暂不撤掉隐私屏".to_owned());
                }
                while app_desktop_state() != DesktopState::Locked {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            drop(guard);
        });
    }
}

pub async fn run(
    caller: bool,
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::UnboundedReceiver<Action>,
    state: &Shared,
    sid: &str,
) -> Result<()> {
    let owner = { let p = p.lock().unwrap(); p.owner_desktop && !p.android_host };
    tokio::select! {
        result = phases(caller, c, p, rx, state, sid) => result,
        result = app::picker(c, caller, p), if owner => result,
    }
}

async fn phases(
    caller: bool, c: &Connection, p: &PanelRef,
    rx: &mut mpsc::UnboundedReceiver<Action>, state: &Shared, sid: &str,
) -> Result<()> {
    let owner = p.lock().unwrap().owner_desktop;
    if caller {
        viewer_phases(c, p, rx, state, sid, owner).await
    } else {
        host_phases(c, p, state, owner).await
    }
}

fn android_viewer_action(android: bool, control: bool, action: &Action) -> bool {
    if !android {
        return !matches!(action, Action::AndroidAccess(_) | Action::AndroidNavigation(_) | Action::AndroidText(_));
    }
    match action {
        Action::AndroidAccess(_) | Action::Refresh | Action::Mode(_) => true,
        Action::Move(pos) | Action::Button(_,_,pos) | Action::Wheel(_,pos) | Action::Scroll(_,_,pos) => control && !pos.relative,
        Action::Key(..) | Action::Release | Action::AndroidText(_) | Action::AndroidNavigation(_) => control,
        _ => false,
    }
}

async fn viewer_phases(
    c: &Connection, p: &PanelRef, rx: &mut mpsc::UnboundedReceiver<Action>,
    state: &Shared, sid: &str, owner_desktop: bool,
) -> Result<()> {
    let mut sound = None;
    let can_share_clipboard = p.lock().unwrap().can_share_clipboard();
    loop {
        let app_window = p.lock().unwrap().app_window;
        if app_window {
            anyhow::ensure!(owner_desktop, "远程应用：仅支持同一账号的设备。");
            if let Err(error)=app::view(c,p,rx).await {
                let parked=p.lock().unwrap().app_parked;
                if parked && c.close_reason().is_none() && !error.is::<AppDesktopUnavailable>() {
                    let message=format!("已返回远程桌面：{}",error.to_string().chars().filter(|c|!c.is_control()).take(180).collect::<String>());
                    {
                        let mut panel=p.lock().unwrap();
                        panel.resume_desktop();
                        panel.switch_notice=Some((Instant::now(),message));
                    }
                    while rx.try_recv().is_ok(){}
                }else{return Err(error);}
            }
            let panel = p.lock().unwrap();
            if panel.app_window { return Ok(()); }
            anyhow::ensure!(panel.app_switch_intent.is_none() || !panel.view_only, "远程应用：仅观看模式不能远程解锁。");
        }
        let (mut tx, mut b) = c.open_bi().await?;
        tx.set_priority(10)?;
        let (mut mode, monitor, headless_native) = {
            let panel = p.lock().unwrap();
            let mode = panel.profile.mode.unwrap_or_else(|| {
                if c.remote_address().ip().is_loopback() {
                    Settings::relay()
                } else {
                    Settings::default()
                }
            });
            (mode, panel.monitor_target, panel.automatic_resolution && owner_desktop &&
                is_lan_ip(c.remote_address().ip()))
        };
        if mode.fit.is_none() && mode.size <= 11 {
            mode = mode.preset(mode.size);
        }
        mode = mode.with_monitor(monitor);
        let requested = p.lock().unwrap().android_grant.requested();
        write(
            &mut tx,
            &VideoHello {
                headless_native,
                android_access: Some(requested),
                mode,
                capture_issues: true,
                enhanced: true,
                clipboard_bulk: can_share_clipboard,
                clipboard_copy_gesture: can_share_clipboard,
                clipboard_changes: can_share_clipboard,
                privacy_screen: owner_desktop,
                lock_on_disconnect_ack: owner_desktop,
                desktop_state: owner_desktop,
                desktop_status: false,
                app_handoff: owner_desktop,
                sas_feedback: true,
                input_focus_hints: false,
            },
        )
        .await?;
        // The host can spend up to 60 seconds waiting for local consent.
        let raw: serde_json::Value = tokio::time::timeout(Duration::from_secs(70), read(&mut b))
            .await
            .map_err(|_| anyhow::anyhow!("等待对端确认桌面连接超时"))??;
        {
            let mut panel = p.lock().unwrap();
            let android = raw["android_host"] == true;
            anyhow::ensure!(!panel.android_host || android, "Android 设备没有协商本次屏幕共享");
            panel.android_host = android;
            if android {
                let actual = serde_json::from_value(raw["android_access"].clone()).unwrap_or_default();
                panel.android_grant.reply(actual);
                panel.view_only = !panel.android_grant.controls();
            }
            panel.display_options_supported = false;
            panel.display_options.clear();
            panel.display_requests.clear();
            // Prefer negotiated platform information over the coordinator's
            // legacy role hints. Unknown targets do not expose Windows-only settings.
            if android { panel.windows_host = false; }
            else if let Some(mac) = raw.get("mac").and_then(|v| v.as_bool()) { panel.windows_host = !mac; }
            panel.screens = match serde_json::from_value::<Screens>(raw)? {
                Screens::Legacy(names) => names,
                Screens::Enhanced {
                    screens,
                    headless_native: native,
                    mac,
                    clip_files,
                    clipboard_bulk,
                    clipboard_copy_gesture,
                    clipboard_changes,
                    privacy_screen_supported,
                    privacy_screen_allowed,
                    lock_on_disconnect_supported: _,
                    app_handoff,
                    desktop_text_input: _,
                    hot_switch,
                    display_options,
                    audio_playback,
                } => {
                    if native && headless_native { mode = mode.native_transport(); }
                    panel.audio_playback = !android && audio_playback;
                    panel.app_handoff = !android && owner_desktop && app_handoff;
                    panel.hot_switch = panel.app_handoff && hot_switch;
                    panel.clip_files = !android && clip_files;
                    panel.clip_bulk = !android && can_share_clipboard && clipboard_bulk;
                    panel.clip_copy.negotiated = panel.clip_bulk && clipboard_copy_gesture;
                    panel.clip_copy.offers = panel.clip_bulk && clipboard_changes;
                    panel.enhanced = true;
                    panel.mac_host = mac;
                    panel.display_options_supported = !android && owner_desktop && display_options;
                    panel.privacy_screen_supported = owner_desktop && privacy_screen_supported;
                    panel.privacy_screen_allowed = owner_desktop && privacy_screen_allowed;
                    screens
                }
            };
            panel.selected_screen = None; // the first frame confirms the actual output on new hosts
            if panel.app_switch_intent.is_none() { panel.apply_clipboard_preference(); }
            panel.video.started = Some(Instant::now());
            panel.video.path = crate::net::PathBadge::from_remote(c.remote_address());
            panel.video.mode = mode;
            panel.video.rtt = c.rtt();
        }
        let (motion, mut moves) = tokio::sync::watch::channel(Position::default());
        p.lock().unwrap().motion = Some(motion);
        let (parking, mut media_parked) = watch::channel(false);
        let controls = async {
            let mut tail = None;
            let mut pending = VecDeque::new();
            loop {
                // Repair a lost final hover without queuing every intermediate move.
                let a = tokio::select! {
                    a=async {match pending.pop_front(){Some(a)=>Some(a),None=>rx.recv().await}}=>{
                        let Some(a)=a else {break};
                        pending.push_front(a);
                        // Coalesce queued input up to the latest release during backpressure.
                        while let Ok(next)=rx.try_recv(){
                            if matches!(next,Action::Release){
                                pending.retain(|a|!matches!(a,Action::Button(..)|Action::Key(..)|Action::Move(_)|Action::Wheel(..)|Action::Scroll(..)|Action::Release));
                            }
                            pending.push_back(next);
                        }
                        pending.pop_front().unwrap()
                    },
                    Ok(())=moves.changed(), if !*parking.borrow()=>{
                        let pos=*moves.borrow_and_update();
                        let (android,granted)={let p=p.lock().unwrap();(p.android_host,p.android_grant.controls())};
                        if android {
                            if granted && !pos.relative { write(&mut tx,&Action::Move(pos)).await?; }
                            continue;
                        }
                        let packet=pos.packet();
                        let size=if pos.relative {13} else {12};
                        if c.send_datagram(packet[..size].to_vec().into()).is_err(){write(&mut tx,&Action::Move(pos)).await?;tail=None;continue;}
                        tail=Some(pos);
                        continue;
                    }
                    _=tokio::time::sleep(Duration::from_millis(12)),if tail.is_some()=>Action::Move(tail.take().unwrap()),
                };
                {
                    let panel = p.lock().unwrap();
                    if !android_viewer_action(panel.android_host, panel.android_grant.controls(), &a) { continue; }
                }
                if let Action::ListWindows(id) = a {
                    if owner_desktop { window_picker::request(c, id).await?; }
                    continue;
                }
                if matches!(a, Action::ParkForApp { .. }) {
                    if !p.lock().unwrap().app_handoff || parking.send_replace(true) {
                        continue;
                    }
                    p.lock().unwrap().app_park_denied = false;
                    tail = None;
                    sound = None;
                    write(&mut tx, &a).await?;
                    continue;
                }
                if *parking.borrow() {
                    tail = None;
                    continue;
                }
                if matches!(a, Action::Release | Action::PointerMode { .. }) {
                    tail = None;
                }
                if !owner_desktop
                    && matches!(a, Action::PrivacyScreen(_) | Action::LockOnDisconnect(_) | Action::DisplayOptions(_) | Action::SetDisplayMode { .. })
                {
                    continue;
                }
                if let Action::Sound(enable) | Action::SoundMode {enabled: enable, ..} = a {
                    if enable != sound.is_some() { sound = enable.then(|| crate::audio::Audio::start(c.clone(), true)); }
                }
                write(&mut tx, &a).await?;
            }
            Ok(())
        };
        let replies = async {
            loop {
                match read::<Reply>(&mut b).await? {
                    Reply::AndroidAccess(mode) => {
                        let mut p = p.lock().unwrap();
                        if p.android_host {
                            p.android_grant.reply(mode);
                            p.view_only = !p.android_grant.controls();
                            if let Some((ctx, id)) = &p.repaint { ctx.request_repaint_of(*id); }
                        }
                    }
                    Reply::SasDispatched(dispatched) => {
                        let message = if dispatched { "已调用 Windows 安全屏幕" }
                            else { "未能发送。请在被控电脑的「诊断」中允许服务发送 Ctrl+Alt+Del，或联系管理员检查登录策略。" };
                        p.lock().unwrap().switch_notice = Some((Instant::now(), message.into()));
                    }
                    Reply::Cursor(shape) => {
                        let mut panel = p.lock().unwrap();
                        panel.video.cursor = shape;
                        let repaint = panel.repaint.clone();
                        drop(panel);
                        if let Some((ctx, id)) = repaint {
                            ctx.request_repaint_of(id);
                        }
                    }
                    Reply::Delay(ms) => {
                        crate::trace("delay", ms);
                        p.lock().unwrap().video.delay_ms = Some(ms);
                    }
                    Reply::CaptureIssue(issue) => {
                        p.lock().unwrap().video.pause_reason = Some(issue)
                    }
                    Reply::Paused(value) => {
                        crate::trace("paused", value as u64);
                        let mut panel = p.lock().unwrap();
                        panel.video.paused = value;
                        panel.video.pause_reason = None;
                        panel.video.delay_ms = None;
                        panel.video.mbps = 0.;
                        panel.video.fps = 0.;
                        if value {
                            panel.frame = None;
                        }
                    }
                    Reply::Blocked(value) => {
                        crate::trace("blocked", value as u64);
                        p.lock().unwrap().video.blocked = value;
                    }
                    Reply::Clipboard(text) => {
                        if {
                            let panel = p.lock().unwrap();
                            !panel.android_host && !panel.view_only && !panel.app_parked
                        } {
                            let status = crate::clipboard::legacy_write(text);
                            p.lock().unwrap().clip_status = status;
                        }
                    }
                    Reply::PrivacyScreen(reply) if owner_desktop => {
                        let repaint = {
                            let mut panel = p.lock().unwrap();
                            panel.privacy_screen_supported = true;
                            panel.privacy_screen_allowed = reply.allowed;
                            panel.privacy_screen_active = reply.active;
                            panel.privacy_screen_pending = reply.pending;
                            panel.privacy_screen_error = reply.error;
                            panel.repaint.clone()
                        };
                        if let Some((ctx, id)) = repaint {
                            ctx.request_repaint_of(id);
                        }
                    }
                    Reply::DesktopState(state) if owner_desktop => {
                        let repaint = {
                            let mut panel = p.lock().unwrap();
                            panel.remote_desktop_state = Some(state);
                            panel.repaint.clone()
                        };
                        if let Some((ctx, id)) = repaint {
                            ctx.request_repaint_of(id);
                        }
                    }
                    Reply::LockOnDisconnect(enabled) if owner_desktop => {
                        let repaint = {
                            let mut panel = p.lock().unwrap();
                            panel.lock_on_disconnect_confirmed = Some(enabled);
                            panel.repaint.clone()
                        };
                        if let Some((ctx, id)) = repaint { ctx.request_repaint_of(id); }
                    }
                    Reply::AppParked(accepted) if owner_desktop && p.lock().unwrap().app_handoff
                        && *parking.borrow() =>
                    {
                        if accepted {
                            let writes = p.lock().unwrap().clipboard_writes.clone();
                            writes.close().await?;
                        }
                        let repaint = {
                            let mut panel = p.lock().unwrap();
                            panel.app_park_denied = !accepted;
                            if accepted {
                                panel.app_parked = true;
                                panel.video.paused = true;
                                panel.frame = None;
                                panel.motion = None;
                                panel.clipboard = 0;
                            } else {
                                panel.app_park_requested = false;
                                panel.switching = false;
                                parking.send_replace(false);
                            }
                            panel.repaint.clone()
                        };
                        if let Some((ctx, id)) = repaint { ctx.request_repaint_of(id); }
                        if accepted {
                            return Ok::<(), anyhow::Error>(());
                        }
                    }
                    Reply::DisplayOptions(options) => {
                        let repaint = {
                            let mut panel = p.lock().unwrap();
                            panel.record_display_options(options);
                            panel.repaint.clone()
                        };
                        if let Some((ctx,id)) = repaint { ctx.request_repaint_of(id); }
                    }
                    Reply::AppChanged(..) | Reply::SwitchRejected | Reply::PrivacyScreen(_) | Reply::LockOnDisconnect(_) | Reply::DesktopState(_) | Reply::AppParked(_) | Reply::AppKeyboard(_) | Reply::AppEnded(_) | Reply::InputFocusSupported(_) | Reply::InputFocus(_) => {}
                }
            }
        };
        let media = async {
            // The host resets its video stream *before* acknowledging the
            // handoff. A reset mid-header must not tear down the connection
            // and trigger lock-on-disconnect. Keep both futures for rejection.
            let video = render(c, p);
            let staged = state.lock().unwrap().clipboard_staged.clone();
            let can_receive_clips = p.lock().unwrap().can_share_clipboard();
            let clips = crate::clipboard::run(c, p, true, staged);
            tokio::pin!(video, clips);
            loop {
                if *media_parked.borrow_and_update() {
                    timeout(Duration::from_secs(15), media_parked.changed()).await
                        .map_err(|_| anyhow::anyhow!("远程应用：等待桌面切换确认超时。"))??;
                    continue;
                }
                tokio::select! {
                    biased;
                    changed = media_parked.changed() => changed?,
                    _ = &mut clips, if can_receive_clips => unreachable!(),
                    res = &mut video => return res,
                }
            }
        };
        tokio::select! { biased; res=replies=>res,res=controls=>res,res=media=>res }?;
        {
            let mut panel = p.lock().unwrap();
            if !panel.app_parked { return Ok(()); }
            let intent = panel.app_switch_intent.take().ok_or_else(|| anyhow::anyhow!("远程应用：切换请求已失效。"))?;
            panel.app_window = true;
            panel.app_intent = Some(intent);
            panel.app_park_requested = false;
            panel.video.paused = false;
            panel.video.pause_reason = None;
            panel.video.blocked = true;
            panel.app_presented_epoch = None;
            panel.frame = None;
        }
        while rx.try_recv().is_ok() {}
        let scan = {
            let panel = p.lock().unwrap();
            (panel.app_intent == Some(AppIntent::Scan)).then_some(panel.profile.mode.unwrap_or_default())
        };
        if let Some(mode) = scan {
            let catalog = app::scan_app_catalog(c, mode).await?;
            let mut model = state.lock().unwrap();
            if let Some(peer) = model.session_peers.get(sid).cloned() {
                model.app_catalogs.insert(peer, AppCatalogState::Ready {
                    apps: catalog.apps.into(), truncated: catalog.truncated,
                });
            }
            return Ok(());
        }
    }
}

async fn host_phases(
    c: &Connection, p: &PanelRef, state: &Shared, owner_desktop: bool,
) -> Result<()> {
    #[cfg(target_os="macos")]
    let woke_sleeping_display=owner_desktop && core_graphics::display::CGDisplay::main().is_asleep();
    #[cfg(target_os="macos")]
    let wake_codec=std::sync::atomic::AtomicBool::new(woke_sleeping_display);
    #[cfg(target_os="macos")]
    let early_display_power=if woke_sleeping_display{crate::power::Awake::request(true)}else{None};
    let mut sound = crate::audio::HostAudio::default();
    struct DisconnectLockGuard {
        state: Shared,
        requested: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Drop for DisconnectLockGuard {
        fn drop(&mut self) {
            let should_lock = self.requested.load(std::sync::atomic::Ordering::Relaxed);
            if should_lock
                && let Err(e) = crate::privacy_screen::lock_screen()
            {
                crate::note(&self.state, format!("断开后自动锁屏失败：{e}"));
            }
        }
    }
    let can_share_clipboard = p.lock().unwrap().can_share_clipboard();
    let lock_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Declared before `privacy_guard` so overlays are torn down before locking.
    let _disconnect_lock_guard = DisconnectLockGuard {
        state: state.clone(),
        requested: lock_requested.clone(),
    };
    let switched_privacy_lock = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut privacy = ParkPrivacy { guard: None, lock: switched_privacy_lock.clone(), state: state.clone() };
    let mut privacy_failed = false;
    let mut privacy_loss_rx: Option<watch::Receiver<Option<String>>> = None;
    let (privacy_exit, mut local_exit) = mpsc::channel::<()>(1);
    #[cfg(windows)]
    let (frame_tap_tx, frame_tap_rx) = watch::channel(None::<crate::privacy_screen::FrameOcclusionStats>);
    let mut returning = false;
    loop {
        let (mut tx, mut b) = if returning {
            timeout(Duration::from_secs(8), c.accept_bi()).await??
        } else { c.accept_bi().await? };
        let hello = read::<serde_json::Value>(&mut b).await?;
        let hello: VideoHello = if hello.get("single_app").is_some()
            || hello.get("size").and_then(serde_json::Value::as_str) == Some(protocol::app_window::MARKER)
        {
            use protocol::app_window::{Hello, UnlockChoice};
            let request: Hello<Settings> = serde_json::from_value(hello)?;
            anyhow::ensure!(owner_desktop && request.supported(), "远程应用仅支持同账号设备");
            request.settings.checked()?;
            // A foreground Windows client cannot control Winlogon. Keep its
            // existing service-endpoint flow. The Mac and updated service
            // can keep this authenticated session while the user unlocks.
            let wait = request.wait_for_unlock && (cfg!(target_os = "macos") || crate::service::is_host())
                && app::supports_same_connection() && app_desktop_state() == DesktopState::Locked;
            if !wait || app::wait_for_unlock(&mut tx, &mut b, app::handoff_desktop_state).await?
                != UnlockChoice::RemoteDesktop
            {
                let resume = request.hot_switch && request.focus_recovery;
                app::host(c, p, tx, b, request, owner_desktop, None).await?;
                if !resume || c.close_reason().is_some() { return Ok(()); }
                returning = true;
                continue;
            }
            tx.finish()?;
            (tx, b) = timeout(Duration::from_secs(8), c.accept_bi()).await??;
            let desktop: VideoHello = timeout(Duration::from_secs(8), read(&mut b)).await??;
            anyhow::ensure!(desktop.enhanced && desktop.desktop_state && desktop.app_handoff,
                "远程应用：解锁会话不支持返回应用");
            desktop
        } else {
            serde_json::from_value(hello)?
        };
        if returning {
            let mut panel = p.lock().unwrap();
            panel.resume_clipboard();
            if switched_privacy_lock.swap(false, std::sync::atomic::Ordering::AcqRel) {
                lock_requested.store(true, std::sync::atomic::Ordering::Release);
            }
        }
        let handoff = owner_desktop && hello.enhanced && hello.app_handoff
            && app::supports_same_connection();
        let mut mode = hello.mode.desktop_request()?;
        #[cfg(target_os="macos")]
        if !mode.hevc {wake_codec.store(false,std::sync::atomic::Ordering::Relaxed);}
        #[cfg(target_os="macos")]
        let display_power=if early_display_power.is_none(){crate::power::Awake::request(true)}else{None};
        #[cfg(windows)]
        let display_power = crate::power::Awake::request(true);
        #[cfg(target_os="macos")]
        let awake=display_power.is_some() || early_display_power.is_some();
        #[cfg(windows)]
        let awake=display_power.is_some();
        if !awake {
            eprintln!("无法请求显示器保持唤醒");
        }
        crate::headless::prepare(if owner_desktop { mode.monitor } else { None }).await;
        let mut color = ColorMode::default();
        #[cfg(windows)]
        let outputs = waking_displays(displays).await.unwrap_or_else(|_| {
            use windows_sys::Win32::UI::WindowsAndMessaging::*;
            unsafe {
                vec![Display {
                    index: 0,
                    x: 0,
                    y: 0,
                    w: GetSystemMetrics(SM_CXSCREEN),
                    h: GetSystemMetrics(SM_CYSCREEN),
                }]
            }
        });
        #[cfg(target_os = "macos")]
        let outputs = waking_displays(displays).await?;
        let mut managed = crate::headless::active();
        let headless_native = managed && owner_desktop && hello.headless_native;
        if headless_native { mode = mode.native_transport(); }
        let mut screen = desktop_output(&outputs, outputs[0], managed);
        let unique_primary=outputs.iter().filter(|d|d.x==0&&d.y==0).count()==1;
        let names: Vec<_> = outputs.iter().enumerate().map(|(i,d)|{
            let name=if managed && d.index==screen.index {"GDesk Virtual Display".to_owned()}else{format!("屏幕 {}",i+1)};
            let primary=if unique_primary {if d.x==0&&d.y==0 {"（主屏）"}else{"（副屏）"}}else{""};
            (d.index,format!("{name}{primary} · {}×{}",d.w,d.h))
        }).collect();
        if hello.enhanced {
            write(
                &mut tx,
                &Screens::Enhanced {
                    screens: names,
                    headless_native,
                    mac: cfg!(target_os = "macos"),
                    clip_files: true,
                    clipboard_bulk: can_share_clipboard && hello.clipboard_bulk,
                    clipboard_copy_gesture: can_share_clipboard && hello.clipboard_bulk && hello.clipboard_copy_gesture,
                    clipboard_changes: can_share_clipboard && hello.clipboard_bulk && hello.clipboard_changes,
                    privacy_screen_supported: owner_desktop,
                    privacy_screen_allowed: owner_desktop,
                    lock_on_disconnect_supported: owner_desktop && hello.lock_on_disconnect_ack,
                    app_handoff: handoff,
                    desktop_text_input: !hello.desktop_state,
                    hot_switch: handoff,
                    display_options: owner_desktop,
                    audio_playback: crate::audio::playback_modes_supported(),
                },
            )
            .await?;
            let mut panel = p.lock().unwrap();
            panel.enhanced = true;
            panel.clip_bulk = can_share_clipboard && hello.clipboard_bulk;
            panel.clip_copy.negotiated = panel.clip_bulk && hello.clipboard_copy_gesture;
            panel.clip_copy.offers = panel.clip_bulk && hello.clipboard_changes;
        } else {
            write(&mut tx, &names).await?;
        }
        let focus_hints = hello.input_focus_hints && owner_desktop && !hello.desktop_state;
        if focus_hints { write(&mut tx, &Reply::InputFocusSupported(true)).await?; }
        crate::audit::opened(p).await;
        let (worker, mut blocked_rx, mut cursor_rx) = InputWorker::spawn();
        let (delay, mut samples) = watch::channel(0u64);
        let mut tick = tokio::time::interval(Duration::from_millis(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut cursor_tick = tokio::time::interval(Duration::from_millis(16));
        cursor_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut paused = false;
        let mut reported = None;
        let mut pause_policy = PausePolicy::default();
        let mut last_desktop_state = None;
        let mut ready_sample = false;
        let mut desktop_state_tick = tokio::time::interval(Duration::from_millis(500));
        desktop_state_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        #[cfg(target_os = "macos")]
        let (audio_tx, audio_rx) = watch::channel(None);
        // Retain partial control packets across a capture restart, including a lock transition.
        use futures_util::StreamExt;
        let mut actions =
            std::pin::pin!(futures_util::stream::unfold(b, |mut stream| async move {
                Some((read::<Action>(&mut stream).await, stream))
            }));
        let staged = state.lock().unwrap().clipboard_staged.clone();
        let mut clips = Box::pin(crate::clipboard::run(c, p, false, staged));
        let mut retry = tokio::time::Instant::now();
        let mut display_match = display_mode::Session::default();
        // Manual settings belong to the selected output, never to another monitor.
        // The existing native session guard restores an output when switching away.
        let mut manual_modes = std::collections::BTreeMap::<u32,Option<[u32;3]>>::new();
        let mut mode_reply:Option<(u32,Option<[u32;3]>)> = None;
        #[cfg(windows)]
        frame_tap_tx.send_replace(None);
        // A capture restart cancels the commands future. Keep an in-flight
        // enable and its eventual acknowledgement across those restarts.
        let mut enabling = None;
        let mut privacy_deferred = false;
        #[cfg(windows)]
        let mut native_disabled_for_privacy=false;
        loop {
            // The mode APIs cannot reliably modify a locked user desktop.
            // Do not mark a matching request applied before that desktop exists.
            // A removed output can leave a stale DXGI ordinal or WindowServer
            // ID. Only full-desktop capture may follow the replacement primary.
            let was_managed = managed;
            managed = crate::headless::active();
            if let Ok(list) = displays() {
                let next = desktop_output(&list,screen,managed || was_managed);
                if next != screen || managed != was_managed {
                    worker.send(InputCmd::Action(Action::Release));
                    if managed != was_managed || screen.index != next.index { manual_modes.clear(); }
                    screen = next;
                }
            }
            let target = if managed { None }
                else {manual_modes.get(&screen.index).copied().unwrap_or(mode.monitor)};
            let match_deferred=defer_display_match(owner_desktop,target,app_desktop_state());
            let expected = if match_deferred { None } else {
                display_match.update(screen.index, target)
            };
            if let Some(output) = settle_display(screen.index, screen, expected).await {
                screen = output;
            }
            if let Some((index,requested))=mode_reply.take() {
                let mut options=display_options(index);
                options.initial=display_match.initial(index);
                if let Some(want)=requested {
                    if options.current!=Some(want) && options.message.is_none() {
                        options.message=Some("系统已选择可用模式，显示实际分辨率和缩放".into());
                    }
                }
                write(&mut tx,&Reply::DisplayOptions(options)).await?;
            }
            let mut issue = CaptureIssue::Video;
            #[cfg(windows)]
            let native_candidate = native_gpu_eligible(
                mode.gpu_policy() != NativeGpuPolicy::Compatible
                    || (mode.native_gpu_policy.is_none() && std::env::var("GDESK_NATIVE_GPU").as_deref()==Ok("1")),
                owner_desktop, native_disabled_for_privacy || privacy_deferred || privacy.guard.is_some() || enabling.is_some(),
                app_desktop_state()==DesktopState::Ready,is_lan_ip(c.remote_address().ip()),mode,color,
            );
            let capture = async {
                if retry > tokio::time::Instant::now() {
                    tokio::time::sleep_until(retry).await;
                }
                #[cfg(target_os = "macos")]
                let mut audio = audio_rx.clone();
                let desktop = match input_name() {
                    Ok(d) => d,
                    Err(_) => {
                        // Tolerate a single transient desktop-open glitch while waking or switching.
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        input_name().inspect_err(|_| issue = CaptureIssue::DesktopAccess)?
                    }
                };
                // Native duplication follows Winlogon in place. Only external
                // grabbers and ScreenCaptureKit are tied to the original source.
                let follows_desktop = std::sync::atomic::AtomicBool::new(false);
                let mode = mode.for_screen(screen);
                #[cfg(target_os="macos")]
                let wake_compat=wake_codec.load(std::sync::atomic::Ordering::Relaxed) && mode.hevc;
                #[cfg(target_os="macos")]
                let mode=if wake_compat {Settings{hevc:false,..mode}}else{mode};
                #[cfg(target_os="macos")]
                let mut wake_ack=delay.subscribe();
                let changed = async {
                    #[cfg(target_os="macos")]
                    let mut wake_delivered=false;
                    let mut failures = 0;
                    let mut geometry_tick = 0u8;
                    loop {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        let current = input_name();
                        #[cfg(target_os="macos")]
                        if wake_compat {
                            if wake_ack.has_changed().unwrap_or(false){wake_delivered=true;wake_ack.borrow_and_update();}
                            // After a real H.264 picture has arrived, return to
                            // the user's requested HEVC once the ordinary
                            // desktop is ready. A lock screen remains H.264
                            // until the user unlocks normally. No re-dial.
                            if wake_delivered && app_desktop_state()==DesktopState::Ready {
                                wake_codec.store(false,std::sync::atomic::Ordering::Relaxed);
                                break None;
                            }
                        }
                        failures = if current.is_err() { failures + 1 } else { 0 };
                        if needs_restart(
                            current.as_ref().ok() == Some(&desktop),
                            follows_desktop.load(std::sync::atomic::Ordering::Relaxed),
                            failures,
                        ) {
                            if cfg!(target_os = "macos") && failures == 0 {
                                // Main display topology changed (e.g. waking an external display);
                                // restart silently without flashing a capture-interrupted screen.
                                break None;
                            }
                            break Some(if failures > 0 {
                                CaptureIssue::DesktopAccess
                            } else {
                                CaptureIssue::DesktopChanged
                            });
                        }
                        geometry_tick = (geometry_tick + 1) % 5;
                        if geometry_tick == 0
                            && let Ok(current) = displays()
                            && (desktop_output(&current,screen,managed) != screen
                                || managed != crate::headless::active())
                        {
                            break None;
                        }
                    }
                };
                tokio::pin!(changed);
                #[cfg(windows)]
                let video = capture(c, mode, screen, color, &delay, &follows_desktop, &frame_tap_tx,native_candidate);
                #[cfg(target_os = "macos")]
                let video = async {
                    loop {
                        let sender = audio.borrow_and_update().clone();
                        tokio::select! {
                            result=capture(c,mode,screen,color,&delay,sender)=>return result.map(|()| false),
                            res=audio.changed()=>res?,
                        }
                    }
                };
                tokio::select! {
                    reason = &mut changed => match reason {
                        Some(reason) => {
                            issue = reason;
                            anyhow::bail!("桌面切换或采集权限不足")
                        }
                        None => Ok(true),
                    },
                    res = video => {
                        #[cfg(target_os = "macos")]
                        if res.as_ref().is_err_and(|e| e.is::<mac::CapturePermissionDenied>()) {
                            issue = CaptureIssue::DesktopAccess;
                        }
                        res
                    },
                }
            };
            let commands = async {
                let mut focus_probe=focus_follow::Probe::default();
                loop {
                    if let Some(operation) = &mut enabling {
                        let result: Result<crate::privacy_screen::Guard> = operation.await;
                        enabling = None;
                        let error = match result {
                            Ok(guard) => {
                                privacy_loss_rx = Some(guard.loss_receiver());
                                privacy.guard = Some(guard);
                                None
                            }
                            Err(e) => Some(e.to_string()),
                        };
                        privacy_failed = error.is_some();
                        if hello.privacy_screen {
                            write(&mut tx, &Reply::PrivacyScreen(PrivacyScreenReply {
                                allowed: true, active: !privacy_failed, pending: false, error,
                            })).await?;
                        }
                    }
                    let action = loop {
                        let pos = tokio::select! {
                            a=actions.next()=>break a.unwrap()?,
                            mut hint=focus_probe.next()=>{
                                if paused || app_desktop_state()!=DesktopState::Ready {hint.rect=None;}
                                write(&mut tx,&Reply::InputFocus(hint)).await?;
                                continue;
                            }
                            _=cursor_tick.tick(),if !paused && mode.cursor_updates=>{
                                worker.send(InputCmd::PollCursor);
                                continue;
                            }
                            Ok(())=cursor_rx.changed(),if !paused && mode.cursor_updates=>{
                                let shape=*cursor_rx.borrow_and_update();
                                write(&mut tx,&Reply::Cursor(shape)).await?;
                                continue;
                            }
                            Ok(())=blocked_rx.changed()=>{
                                let is_blocked=*blocked_rx.borrow_and_update();
                                write(&mut tx,&Reply::Blocked(is_blocked)).await?;
                                continue;
                            }
                            Ok(())=async {
                                match privacy_loss_rx.as_mut() {
                                    Some(rx) => rx.changed().await,
                                    None => std::future::pending().await,
                                }
                            }=>{
                                let reason = privacy_loss_rx
                                    .as_mut()
                                    .and_then(|rx| rx.borrow_and_update().clone());
                                if let Some(msg) = reason {
                                    privacy.guard = None;
                                    privacy_failed = true;
                                    privacy_loss_rx = None;
                                    if hello.privacy_screen {
                                        write(
                                            &mut tx,
                                            &Reply::PrivacyScreen(PrivacyScreenReply {
                                                allowed: true,
                                                active: false, pending: false,
                                                error: Some(msg),
                                            }),
                                        )
                                        .await?;
                                    }
                                }
                                continue;
                            }
                            // Resume only after the viewer acknowledges a freshly decoded frame.
                            ready=samples.changed(),if paused || pause_policy.awaiting_delivery()=>{
                                ready?;
                                let ms = *samples.borrow_and_update();
                                pause_policy.mark_delivered();
                                if paused {
                                    paused=false;
                                    reported=None;
                                    write(&mut tx,&Reply::Paused(false)).await?;
                                } else {
                                    write(&mut tx,&Reply::Delay(ms)).await?;
                                }
                                continue;
                            }
                            _=desktop_state_tick.tick(), if owner_desktop && (hello.desktop_state || hello.desktop_status || privacy_deferred || match_deferred) => {
                                // The login UI can disappear a tick before the user session,
                                // capture services and the app worker are usable again.
                                let current = if handoff { app::handoff_desktop_state() } else { app_desktop_state() };
                                let stable = ready_sample;
                                ready_sample = current == DesktopState::Ready;
                                if (hello.desktop_state || hello.desktop_status) && (!handoff || !ready_sample || stable)
                                    && last_desktop_state != Some(current)
                                {
                                    last_desktop_state = Some(current);
                                    write(&mut tx, &Reply::DesktopState(current)).await?;
                                }
                                if match_deferred && ready_sample && stable {
                                    // Exactly one capture restart per deferred request.
                                    // The next loop applies matching only on a ready desktop.
                                    break Action::Refresh;
                                }
                                if privacy_deferred && ready_sample && stable {
                                    break Action::PrivacyScreen(true);
                                }
                                continue;
                            }
                            _=tick.tick(),if !paused=>{
                                if samples.has_changed()? {
                                    let ms=*samples.borrow_and_update();
                                    write(&mut tx,&Reply::Delay(ms)).await?;
                                }
                                continue;
                            }
                            d=c.read_datagram()=>Position::parse(&d?),
                        };
                        if let Some(pos) = pos {
                            break Action::Move(pos);
                        }
                    };
                    if paused
                        && !matches!(
                            action,
                            Action::Release
                                | Action::PointerMode { .. }
                                | Action::Mode(_)
                                | Action::Color(_)
                                | Action::Sound(_) | Action::SoundMode { .. }
                                | Action::PrivacyScreen(_)
                                | Action::LockOnDisconnect(_)
                                | Action::ParkForApp { .. }
                                | Action::Screen(_)
                                | Action::DisplayOptions(_)
                                | Action::SetDisplayMode { .. }
                                | Action::CtrlAltDel
                                | Action::Refresh
                        )
                    {
                        continue;
                    }
                    match action {
                        Action::PointerMode { seq, relative } => {
                            worker.send(InputCmd::PointerMode { seq, relative });
                        }
                        Action::Move(pos) => {
                            worker.send(InputCmd::Move { pos, screen });
                        }
                        Action::Button(_, _, pos) => {
                            worker.send(InputCmd::Button {
                                action,
                                pos,
                                screen,
                            });
                        }
                        Action::Wheel(delta, pos) => {
                            worker.send(InputCmd::Wheel {
                                delta,
                                horizontal: false,
                                pixels: false,
                                pos,
                                screen,
                            });
                        }
                        Action::Scroll(x, y, pos) => {
                            for (horizontal, delta) in [(false, y), (true, x)] {
                                if delta != 0 {
                                    worker.send(InputCmd::Wheel {
                                        delta,
                                        horizontal,
                                        pixels: true,
                                        pos,
                                        screen,
                                    });
                                }
                            }
                        }
                        Action::CtrlAltDel => {
                            if owner_desktop || !crate::service::is_host() {
                                let (result, received) = tokio::sync::oneshot::channel();
                                worker.send(InputCmd::CtrlAltDel(result));
                                if hello.sas_feedback {
                                    let dispatched = matches!(tokio::time::timeout(
                                        Duration::from_secs(2), received
                                    ).await, Ok(Ok(true)));
                                    write(&mut tx, &Reply::SasDispatched(dispatched)).await?;
                                }
                            }
                        }
                        Action::Sound(enable) => {
                            #[cfg(windows)] sound.set(c,enable,true);
                            #[cfg(target_os="macos")] audio_tx.send_replace(if enable {Some(Arc::new(Mutex::new(crate::audio::Sender::new(c.clone())?)))}else{None});
                        },
                        Action::SoundMode { enabled, both } => {
                            #[cfg(target_os="macos")] audio_tx.send_replace(None);
                            sound.set(c,enabled,both)
                        },
                        Action::LockOnDisconnect(enable) => {
                            if owner_desktop {
                                lock_requested.store(enable, std::sync::atomic::Ordering::Relaxed);
                                if hello.lock_on_disconnect_ack {
                                    write(&mut tx, &Reply::LockOnDisconnect(enable)).await?;
                                }
                            }
                        }
                        Action::ParkForApp { privacy: require_privacy, lock_after } => {
                            if !handoff { continue; }
                            let overlay_active = privacy.guard.is_some();
                            let overlay_healthy = !overlay_active || privacy_loss_rx.as_ref().is_some_and(|rx| {
                                rx.has_changed().is_ok() && rx.borrow().is_none()
                            });
                            let eligible = can_park_for_app(
                                app::handoff_desktop_state(), require_privacy, overlay_active,
                                overlay_healthy && !privacy_failed && !privacy_deferred,
                                lock_after, lock_requested.load(std::sync::atomic::Ordering::Relaxed),
                            );
                            if eligible {
                                return Ok(None);
                            }
                            write(&mut tx, &Reply::AppParked(false)).await?;
                        }
                        Action::PrivacyScreen(enable) => {
                            #[cfg(windows)]
                            if enable && owner_desktop && native_candidate {
                                // The privacy verifier requires the real raw-frame sampler.
                                // Stop the candidate first; defer the request until the raw
                                // capture generation exists. Never mark protection enabled here.
                                native_disabled_for_privacy=true;
                                privacy_deferred=true;
                                if hello.privacy_screen && hello.desktop_status {
                                    write(&mut tx,&Reply::PrivacyScreen(PrivacyScreenReply{allowed:true,active:false,pending:true,error:None})).await?;
                                }
                                return Ok(Some((mode,screen,color)));
                            }
                            // Older viewers may request protection on the login
                            // screen. Keep input live until the session is ready.
                            privacy_deferred = enable && owner_desktop && privacy.guard.is_none()
                                && app_desktop_state() != DesktopState::Ready;
                            if privacy_deferred {
                                if hello.privacy_screen && hello.desktop_status {
                                    write(&mut tx, &Reply::PrivacyScreen(PrivacyScreenReply {
                                        allowed:true, active:false, pending:true, error:None,
                                    })).await?;
                                }
                                continue;
                            }
                            let reply = if !owner_desktop {
                                PrivacyScreenReply {
                                    allowed: false,
                                    active: false, pending: false,
                                    error: Some("隐私屏仅适用于同账号设备的远程桌面".into()),
                                }
                            } else if !enable {
                                privacy.guard = None;
                                privacy_failed = false;
                                privacy_loss_rx = None;
                                PrivacyScreenReply {
                                    allowed: true,
                                    active: false, pending: false,
                                    error: None,
                                }
                            } else if privacy.guard.is_some() {
                                PrivacyScreenReply {
                                    allowed: true,
                                    active: true, pending: false,
                                    error: None,
                                }
                            } else {
                                let exit = privacy_exit.clone();
                                let on_disconnect: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                                    let _ = exit.try_send(());
                                });
                                enabling = Some(Box::pin(crate::privacy_screen::enable(
                                    on_disconnect,
                                    #[cfg(windows)]
                                    Some(frame_tap_rx.clone()),
                                    #[cfg(target_os = "macos")]
                                    None,
                                )));
                                continue;
                            };
                            if hello.privacy_screen {
                                write(&mut tx, &Reply::PrivacyScreen(reply)).await?;
                            }
                        }
                        Action::Refresh => return Ok(Some((mode, screen, color))),
                        Action::Mode(m) => {
                            let next = m.desktop_request()?;
                            #[cfg(target_os="macos")]
                            if next.hevc!=mode.hevc {wake_codec.store(false,std::sync::atomic::Ordering::Relaxed);}
                            if owner_desktop && next.monitor != mode.monitor && next.monitor.is_some() {
                                crate::headless::prepare(next.monitor).await;
                            }
                            return Ok::<_, anyhow::Error>(Some((next, screen, color)));
                        }
                        Action::Color(new) => return Ok(Some((mode, screen, new))),
                        Action::DisplayOptions(index) => {
                            if owner_desktop {
                                let mut options=display_options(index);
                                options.initial=display_match.initial(index);
                                if managed {
                                    options.modes.clear();
                                    options.message=Some("无屏虚拟显示器由被控端设置管理".into());
                                }
                                write(&mut tx,&Reply::DisplayOptions(options)).await?;
                            }
                        }
                        Action::SetDisplayMode {index,target} => {
                            if !owner_desktop { continue; }
                            let mut options=display_options(index);
                            if managed {
                                options.message=Some("无屏虚拟显示器由被控端设置管理".into());
                                write(&mut tx,&Reply::DisplayOptions(options)).await?;
                                continue;
                            }
                            if options.current.is_none() || target.is_some_and(|t| !options.modes.contains(&t)) {
                                if options.message.is_none(){options.message=Some("该显示模式已不可用，请重新选择".into());}
                                write(&mut tx,&Reply::DisplayOptions(options)).await?;
                                continue;
                            }
                            if let Some(next)=displays().ok().and_then(|list|list.into_iter().find(|d|d.index==index)) {
                                worker.send(InputCmd::Action(Action::Release));
                                manual_modes.insert(index,target);
                                mode_reply=Some((index,target));
                                return Ok(Some((mode,next,color)));
                            }
                        }
                        Action::Screen(i) => {
                            let target = displays()
                                .ok()
                                .and_then(|list| list.into_iter().find(|d| d.index == i))
                                .or_else(|| outputs.iter().copied().find(|d| d.index == i));
                            if let Some(s) = target {
                                return Ok(Some((mode, s, color)));
                            }
                        }
                        Action::InputFocus(id, requested_epoch) => {
                            if focus_hints && id != 0 && requested_epoch == 0 {
                                if app_desktop_state() == DesktopState::Ready {
                                    focus_probe.start(id,0,focus_follow::desktop(screen));
                                } else {write(&mut tx,&Reply::InputFocus(focus_follow::Reply{id,epoch:0,rect:None})).await?;}
                            }
                        }
                        Action::AppText(text) => {
                            if !hello.desktop_state && protocol::app_window::valid_app_text(&text)
                                && app_desktop_state() == DesktopState::Ready
                            {
                                worker.send(InputCmd::Action(Action::AppText(text)));
                            }
                        }
                        Action::WatchClipboardCopy(ticket) => {
                            // On the ordered input stream immediately before the normal Ctrl/Cmd+C.
                            let mut panel = p.lock().unwrap();
                            if can_share_clipboard && panel.clip_copy.negotiated && ticket != 0 {
                                panel.clip_copy.watch(ticket, crate::clipboard::sequence());
                            }
                        }
                        Action::Clipboard(text) => {
                            if let Ok(mut cb) = arboard::Clipboard::new() {
                                let _ = cb.set_text(text);
                            }
                        }
                        Action::Copy => {
                            if let Ok(text) = crate::clipboard::legacy_read() {
                                write(&mut tx, &Reply::Clipboard(text)).await?;
                            }
                        }
                        a => {
                            worker.send(InputCmd::Action(a));
                        }
                    }
                }
            };
            tokio::select! {
                Some(())=local_exit.recv()=>{
                    worker.send(InputCmd::Action(Action::Release));
                    // Do not remove the visible privacy notice or process remote
                    // input while the local screen-lock request is in flight.
                    match crate::privacy_screen::lock_for_local_exit().await {
                        Ok(()) => {
                            lock_requested.store(false, std::sync::atomic::Ordering::Relaxed);
                            return Ok(());
                        }
                        Err(e) => {
                            crate::note(state, format!("本机结束远程时无法确认锁屏：{e}"));
                            if hello.privacy_screen {
                                write(&mut tx, &Reply::PrivacyScreen(PrivacyScreenReply {
                                    allowed: true,
                                    active: privacy.guard.is_some(), pending: false,
                                    error: Some("本机未能确认锁屏，隐私屏保持开启".into()),
                                })).await?;
                            }
                        }
                    }
                },
                _=&mut clips=>unreachable!(),
                res=capture=>{
                    if c.close_reason().is_some(){return res.map(|_| ());}
                    if matches!(res, Ok(true)) {
                        continue;
                    }
                    if let Err(e) = &res {
                        eprintln!("画面采集中断 {e:#}");
                    }
                    // Capture loss is local to video. Keep the control stream and QUIC alive.
                    let now = Instant::now();
                    let (should_pause, backoff) = pause_policy.record_failure(issue, now);
                    retry = tokio::time::Instant::now() + backoff;
                    samples.borrow_and_update();
                    if should_pause {
                        worker.send(InputCmd::Action(Action::Release));
                        if !paused {
                            paused = true;
                            write(&mut tx, &Reply::Paused(true)).await?;
                        }
                        if reported != Some(issue) {
                            reported = Some(issue);
                            if hello.capture_issues {
                                write(&mut tx, &Reply::CaptureIssue(issue)).await?;
                            }
                        }
                    }
                },
                res=commands=>{
                    match res? {
                        Some(next) => { (mode, screen, color) = next; retry = tokio::time::Instant::now(); },
                        None => break,
                    }
                },
            }
        }
        // The capture future from the loop is now dropped. No desktop input,
        // audio or clipboard may remain active when we publish the park state.
        drop(clips);
        let writes = p.lock().unwrap().clipboard_writes.clone();
        writes.close().await?;
        drop(worker);
        sound.set(c,false,false);
        #[cfg(target_os="macos")] audio_tx.send_replace(None);
        let restored = display_match.update(screen.index, None);
        drop(display_match);
        if restored.is_some() {
            settle_display(screen.index, screen, restored).await;
        }
        {
            let mut panel = p.lock().unwrap();
            panel.clipboard = 0;
        }
        anyhow::ensure!(
            app::handoff_desktop_state() == DesktopState::Ready
                && (privacy.guard.is_none() || privacy_loss_rx.as_ref().is_some_and(|rx| {
                    rx.has_changed().is_ok() && rx.borrow().is_none()
                })),
            "远端桌面状态已变化，取消切换远程应用"
        );
        if privacy.guard.is_some() {
            switched_privacy_lock.store(lock_requested.swap(false, std::sync::atomic::Ordering::AcqRel), std::sync::atomic::Ordering::Release);
        }
        write(&mut tx, &Reply::AppParked(true)).await?;
        tx.finish()?;
        crate::note(state, "远程应用切换：桌面已暂停，等待应用请求");
        let mut resume = false;
        let scoped = async {
            let (out, incoming, mut request) = timeout(Duration::from_secs(8), async {
                for _ in 0..8 {
                    let (out, mut incoming) = c.accept_bi().await?;
                    let hello = match read::<protocol::app_window::Hello<Settings>>(&mut incoming).await {
                        Ok(hello) => hello,
                        Err(_) => continue,
                    };
                    if hello.supported() {
                        return Ok::<_, anyhow::Error>((out, incoming, hello));
                    }
                }
                anyhow::bail!("远程应用：没有收到有效的单应用切换请求")
            }).await.map_err(|_| anyhow::anyhow!("远程应用：切换后 8 秒内没有收到应用请求。"))??;
            crate::note(state, "远程应用切换：已收到应用请求");
            anyhow::ensure!(app_desktop_state() == DesktopState::Ready, "远程应用：远端已锁屏，请重新连接后解锁。");
            // The first response is control traffic, even while old desktop
            // streams are being retired. Don't start more capture just for previews.
            out.set_priority(10)?;
            request.window_art = false;
            resume = request.hot_switch && request.focus_recovery;
            app::host(c, p, out, incoming, request, owner_desktop, Some(state)).await
        };
        tokio::select! {
            biased;
            reason = c.closed() => {
                crate::note(state, format!("远程应用切换：原桌面连接已结束（{reason}）"));
                return Ok(())
            },
            _ = local_exit.recv() => {
                if privacy.guard.is_some() {
                    switched_privacy_lock.store(true, std::sync::atomic::Ordering::Release);
                } else {
                    lock_requested.store(true, std::sync::atomic::Ordering::Release);
                }
                return Ok(())
            },
            _ = async {
                if let Some(rx) = &mut privacy_loss_rx {
                    let _ = rx.wait_for(|loss| loss.is_some()).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                crate::note(state, "切换远程应用后隐私屏失效，正在结束连接");
                c.close(1u32.into(), b"privacy-loss");
                anyhow::bail!("远程应用：隐私屏中断，连接已结束。")
            },
            _ = async {
                let mut tick = tokio::time::interval(Duration::from_millis(200));
                loop {
                    tick.tick().await;
                    if app_desktop_state() != DesktopState::Ready { break; }
                }
            } => {
                c.close(1u32.into(), b"desktop-unavailable");
                anyhow::bail!("远程应用：用户桌面不可用，会话已结束。")
            },
            result = scoped => result?,
        }
        if !resume || c.close_reason().is_some() { return Ok(()); }
        returning = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn android_viewer_waits_for_approval_and_stops_input_on_revocation() -> Result<()> {
        use protocol::{AndroidAccess::*,AndroidNavigation::Back};
        use serde_json::{Value,json};
        let (_a,_b,viewer,host)=crate::tests::pair().await?;
        let panel=PanelRef::default();
        panel.lock().unwrap().requested_kind=Some(Kind::Assist);
        let state=Shared::default();
        let (actions,mut events)=mpsc::unbounded_channel();
        let drive=async {
            let (mut tx,mut rx)=host.accept_bi().await?;
            let hello=read::<Value>(&mut rx).await?;
            assert_eq!(hello["android_access"],"view");
            write(&mut tx,&json!({"android_host":true,"android_access":"control","screens":[[0,"Android · 1080×2400"]],"mac":false})).await?;
            while !panel.lock().unwrap().enhanced {tokio::task::yield_now().await;}
            assert!(panel.lock().unwrap().view_only, "a phone cannot upgrade an unrequested view");
            actions.send(Action::AndroidText("not submitted".into()))?;
            actions.send(Action::Clipboard("private".into()))?;
            actions.send(Action::Refresh)?;
            assert_eq!(read::<Value>(&mut rx).await?, "Refresh");
            panel.lock().unwrap().android_grant.request(Control);
            actions.send(Action::AndroidAccess(Control))?;
            actions.send(Action::AndroidNavigation(Back))?;
            actions.send(Action::Refresh)?;
            assert_eq!(read::<Value>(&mut rx).await?,json!({"AndroidAccess":"control"}));
            assert_eq!(read::<Value>(&mut rx).await?,"Refresh");
            write(&mut tx,&json!({"AndroidAccess":"control"})).await?;
            while panel.lock().unwrap().view_only {tokio::task::yield_now().await;}
            actions.send(Action::AndroidText("测试".into()))?;
            assert_eq!(read::<Value>(&mut rx).await?,json!({"AndroidText":"测试"}));
            actions.send(Action::AndroidNavigation(Back))?;
            assert_eq!(read::<Value>(&mut rx).await?,json!({"AndroidNavigation":"back"}));
            write(&mut tx,&json!({"AndroidAccess":"view"})).await?;
            while !panel.lock().unwrap().view_only {tokio::task::yield_now().await;}
            actions.send(Action::AndroidText("blocked after revoke".into()))?;
            panel.lock().unwrap().android_grant.request(View);
            actions.send(Action::AndroidAccess(View))?;
            assert_eq!(read::<Value>(&mut rx).await?,json!({"AndroidAccess":"view"}));
            Ok::<(),anyhow::Error>(())
        };
        timeout(Duration::from_secs(5),async {
            tokio::select! {
                result=drive=>result,
                result=viewer_phases(&viewer,&panel,&mut events,&state,"android-test",false)=> {
                    result?; anyhow::bail!("unexpected end of active Android session")
                }
            }
        }).await??;
        Ok(())
    }

    #[tokio::test]
    async fn assistance_receiver_grants_clipboard_not_single_app() -> Result<()> {
        use protocol::app_window::Hello;
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let state = Shared::default();
        let panel = PanelRef::default();
        panel.lock().unwrap().requested_kind = Some(protocol::Kind::Assist);
        assert!(panel.lock().unwrap().can_share_clipboard());
        let request = async {
            let (mut tx, _rx) = viewer.open_bi().await?;
            write(&mut tx, &Hello::scan(Settings::default())).await?;
            tx.finish()?;
            Ok::<_, anyhow::Error>(())
        };
        let (_, result) = timeout(Duration::from_secs(3), async {
            tokio::join!(request, host_phases(&host, &panel, &state, false))
        }).await?;
        anyhow::ensure!(result.unwrap_err().to_string().contains("仅支持同账号"));
        Ok(())
    }

    // Real assistance dispatch and QUIC stream. Even a host advertising every
    // feature must not expose owner operations; ordinary controls still pass.
    #[tokio::test]
    async fn assistance_entry_negotiates_clipboard_and_routes_only_session_controls() -> Result<()> {
        use crate::tools::{self, Action};
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let (out, _hub) = mpsc::channel(4);
        let request = crate::net::Request {
            sid: "assist-test".into(), peer: "partner".into(), caller: true,
            kind: protocol::Kind::Assist, route: String::new(), lan_fast: false, lan_preferred: None, ticket: String::new(),
            key: Arc::new(ed25519_dalek::SigningKey::from_bytes(&[7; 32])), out,
        };
        let state = Shared::default();
        let receive = async {
            let (mut tx, mut rx) = host.accept_bi().await?;
            let hello: VideoHello = read(&mut rx).await?;
            anyhow::ensure!(hello.enhanced && hello.clipboard_bulk && hello.clipboard_copy_gesture && hello.clipboard_changes);
            anyhow::ensure!(!hello.privacy_screen && !hello.lock_on_disconnect_ack && !hello.app_handoff);
            write(&mut tx, &Screens::Enhanced {
                headless_native: false,
                screens: vec![(0, "test".into())], mac: true, clip_files: true,
                clipboard_bulk: true, clipboard_copy_gesture: true, clipboard_changes: true,
                privacy_screen_allowed: true, privacy_screen_supported: true,
                lock_on_disconnect_supported: true, app_handoff: true, hot_switch: true, desktop_text_input: true, display_options:false, audio_playback:false,
            }).await?;
            let p = {state.lock().unwrap().panels["assist-test"].clone()};
            while p.lock().unwrap().video.started.is_none() { tokio::time::sleep(Duration::from_millis(4)).await; }
            let controls = {
                let p = p.lock().unwrap();
                anyhow::ensure!(p.clip_bulk && p.clip_copy.offers && p.can_share_clipboard());
                anyhow::ensure!(!p.owner_desktop && !p.privacy_screen_supported && !p.hot_switch && !p.app_handoff);
                anyhow::ensure!(p.clipboard == 0 && !p.clip_lazy); // opt-in, no pre-session copy
                p.controls.clone().unwrap()
            };
            for a in [Action::PrivacyScreen(true), Action::LockOnDisconnect(true), Action::ListWindows(1),
                Action::ParkForApp { privacy:false, lock_after:false }, Action::Screen(1), Action::Refresh] {
                controls.send(a)?;
            }
            anyhow::ensure!(matches!(read::<Action>(&mut rx).await?, Action::Screen(1)));
            anyhow::ensure!(matches!(read::<Action>(&mut rx).await?, Action::Refresh));
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            result = timeout(Duration::from_secs(8), receive) => result??,
            result = tools::run(&request, &viewer, &state, false) =>
                anyhow::bail!("assistance entry closed unexpectedly: {result:?}"),
        };
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn stalled_capture_can_fall_back_without_losing_a_healthy_native_source() -> Result<()> {
        use std::future::{pending, ready};
        assert_eq!(
            capture_start(ready(Ok(())), pending::<Result<u8>>()).await?,
            None
        );
        assert_eq!(
            capture_start(ready(Err(anyhow::anyhow!("lost"))), ready(Ok(1))).await?,
            Some(1)
        );
        let fallback = capture_start(pending(), ready(Ok(2)));
        assert_eq!(timeout(Duration::from_secs(1), fallback).await??, Some(2));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let native = async {
            rx.await?;
            Ok(())
        };
        let failed = async {
            let _ = tx.send(());
            anyhow::bail!("GDI unavailable")
        };
        assert_eq!(capture_start::<u8>(native, failed).await?, None);
        Ok(())
    }

    #[test]
    fn desktop_settings_cannot_tag_queued_desktop_frames_as_scoped() -> Result<()> {
        let requested = Settings { app_media: true, app_epoch: Some(17), screen_index: Some(999), ..Default::default() };
        let desktop = requested.desktop_request()?;
        assert!(!desktop.app_media);
        assert_eq!(desktop.app_epoch, None);
        assert_eq!(desktop.screen_index,None);
        let screen=Display{index:42,x:0,y:0,w:1920,h:1080};let actual=desktop.for_screen(screen);
        assert_eq!(serde_json::to_value(actual)?["screen_index"],42);
        assert!(serde_json::to_value(desktop)?.get("screen_index").is_none());
        assert_eq!(serde_json::from_str::<Settings>(r#"{"size":5,"fps":30,"rate":6,"hevc":false}"#)?.screen_index,None);
        Ok(())
    }

    #[tokio::test]
    async fn capture_restart_can_retire_a_partial_video_header() -> Result<()> {
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        for prefix in [&[0, 0][..], &[0, 0, 0, 12, b'{'][..]] {
            let (mut send, _) = host.open_bi().await?;
            send.write_all(prefix).await?;
            let (_, mut recv) = viewer.accept_bi().await?;
            // Wait for the partial header to be consumed before resetting.
            let mut read = std::pin::pin!(read::<Settings>(&mut recv));
            assert!(timeout(Duration::from_millis(20), &mut read).await.is_err());
            send.reset(0u32.into())?;
            let err = timeout(Duration::from_secs(2), read).await?.unwrap_err();
            assert!(retired_media_stream(&err), "{err:#}");
        }
        assert!(!retired_media_stream(&anyhow::anyhow!("invalid settings")));
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "interactive Windows loopback with two synthetic windows, FFmpeg and idle MttVDD"]
    async fn native_hot_switch_round_trip() -> Result<()> {
        use crate::tools::Panel;
        use crate::app_window_windows::{tests::spawn_test_window, test_mobile_mode, refresh_root};
        use protocol::app_window::{Selection, Viewport};
        anyhow::ensure!(app_desktop_state() == DesktopState::Ready && test_mobile_mode().is_none());
        let (red, a) = spawn_test_window("switch-red")?;
        let (_blue, b) = spawn_test_window("switch-blue")?;
        let key = |w: &crate::app_window_windows::Window| Selection { id: w.id, pid: w.pid };
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        let server = PanelRef::default();
        server.lock().unwrap().owner_desktop = true;
        let shared = Shared::default();
        let (actions, mut input) = mpsc::unbounded_channel();
        let (_tx, mut unused) = mpsc::unbounded_channel();
        {
            let mut p = panel.lock().unwrap();
            p.controls = Some(actions.clone());
            p.owner_desktop = true;
            p.profile.mode = Some(Settings::default().preset(2));
            p.app_viewport = Some(Viewport {
                width: 1280, height: 720, width_px: Some(1280), height_px: Some(720), density_dpi: Some(160),
            });
        }
        let wait = |check: fn(&Panel) -> bool| {
            let panel = panel.clone();
            async move {
                timeout(Duration::from_secs(12), async {
                    loop {
                        if check(&panel.lock().unwrap()) { break; }
                        tokio::time::sleep(Duration::from_millis(3)).await;
                    }
                }).await.map_err(|_| {
                    let p = panel.lock().unwrap();
                    anyhow::anyhow!("timed out: app={} blocked={} epoch={:?} title={:?} frames={} paused={}",
                        p.app_window, p.video.blocked, p.video.actual.app_epoch, p.app_window_title, p.decoded, p.video.paused)
                })
            }
        };
        let desktop: fn(&Panel) -> bool = |p| !p.app_window && p.hot_switch && !p.switching
            && p.remote_desktop_state == Some(DesktopState::Ready) && p.frame.is_some() && !p.video.actual.app_media;
        let app: fn(&Panel) -> bool = |p| p.app_window && p.frame.is_some() && !p.video.blocked
            && p.video.actual.app_epoch >= Some(p.app_min_epoch.max(1)) && !p.switching;
        let enter = || {
            let mut p = panel.lock().unwrap();
            p.direct_window = Some(key(&a));
            p.app_switch_intent = Some(AppIntent::Picker);
            p.app_park_requested = true;
            actions.send(Action::ParkForApp { privacy: false, lock_after: false })
        };
        let driver = async {
            wait(desktop).await?;
            panel.lock().unwrap().picker_id = 1;
            actions.send(Action::ListWindows(1))?;
            wait(|p| p.picker.is_some()).await?;
            assert!(panel.lock().unwrap().picker.as_ref().unwrap().accepts(key(&a)));
            actions.send(Action::ListWindows(0))?;
            enter()?;
            wait(app).await?;
            let mut times = Vec::new();
            for n in 0..20 {
                let (next, old) = if n % 2 == 0 { (&b, &a) } else { (&a, &b) };
                let before = panel.lock().unwrap().app_min_epoch;
                let start = Instant::now();
                actions.send(Action::SwitchWindow(Some(key(next))))?;
                timeout(Duration::from_secs(10), async {
                    while panel.lock().unwrap().app_min_epoch == before {
                        tokio::time::sleep(Duration::from_millis(3)).await;
                    }
                }).await?;
                wait(app).await?;
                let ms = start.elapsed().as_millis();
                times.push(ms);
                let p = panel.lock().unwrap();
                let frame = p.frame.as_ref().unwrap();
                let [w,h] = frame.size;
                let y = frame.data[h/2*w+w/2];
                eprintln!("switch {}: {ms} ms, center Y={y}, epoch={:?}", n+1, p.video.actual.app_epoch);
                anyhow::ensure!(y > 20 && (y > 48) == (n%2 == 1), "wrong target or black frame");
                let visible = refresh_root(next).unwrap();
                assert_eq!(p.video.actual.source_size, Some([visible.width, visible.height]));
                assert!(visible.width.saturating_mul(9).abs_diff(visible.height * 16) <= 16);
                anyhow::ensure!(refresh_root(old).is_some_and(|w| w.same_target(old)), "old window was not restored");
            }
            times.sort_unstable();
            eprintln!("20 switches, command to unblocked decoded frame, P95={} ms", times[18]);
            actions.send(Action::SwitchWindow(None))?;
            wait(desktop).await?;
            assert_eq!(test_mobile_mode(), None);
            assert!(refresh_root(&a).is_some_and(|w| w.same_target(&a)));
            enter()?;
            wait(app).await?;
            drop(red);
            wait(desktop).await?;
            assert_eq!(test_mobile_mode(), None);
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res = run(true, &viewer, &panel, &mut input, &shared, "viewer") => {
                res?; anyhow::bail!("viewer exited");
            }
            res = run(false, &host, &server, &mut unused, &shared, "host") => {
                res?; anyhow::bail!("host exited");
            }
            res = driver => res,
        }
    }

    // Read only selection extent from the exact PID returned for the opt-in
    // scratch TextEdit window. Never inspect clipboard or user document text.
    #[cfg(target_os = "macos")]
    fn fixture_selection_length(pid: u32) -> Option<isize> {
        use std::ffi::{c_char, c_void};
        type Obj = *mut c_void;
        unsafe extern "C" {
            fn CFRelease(p: Obj);
            fn CFStringCreateWithCString(a: Obj, s: *const c_char, e: u32) -> Obj;
            fn CFGetTypeID(p: Obj) -> usize;
            fn AXUIElementCreateApplication(pid: i32) -> Obj;
            fn AXUIElementCopyAttributeValue(el: Obj, key: Obj, out: *mut Obj) -> i32;
            fn AXValueGetTypeID() -> usize;
            fn AXValueGetValue(value: Obj, kind: u32, result: *mut [isize; 2]) -> bool;
        }
        struct Owned(Obj);
        impl Drop for Owned { fn drop(&mut self) { if !self.0.is_null() { unsafe { CFRelease(self.0); } } } }
        let attr = |el: Obj, key: &std::ffi::CStr| {
            let key = Owned(unsafe { CFStringCreateWithCString(std::ptr::null_mut(),key.as_ptr(),0x08000100) });
            let mut out = std::ptr::null_mut();
            (!el.is_null() && !key.0.is_null() && unsafe { AXUIElementCopyAttributeValue(el,key.0,&mut out) } == 0 &&
                !out.is_null()).then_some(Owned(out))
        };
        let app = Owned(unsafe { AXUIElementCreateApplication(i32::try_from(pid).ok()?) });
        let focus = attr(app.0,c"AXFocusedUIElement")?;
        let value = attr(focus.0,c"AXSelectedTextRange")?;
        let mut range = [0isize; 2];
        (unsafe { CFGetTypeID(value.0) == AXValueGetTypeID() && AXValueGetValue(value.0,4,&mut range) }).then_some(range[1])
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "two named test-owned real macOS document windows; an unlocked interactive session"]
    async fn native_mac_picker_switches_real_documents() -> Result<()> {
        use protocol::app_window::Viewport;
        let names = std::env::var("GDESK_MAC_SWITCH_FIXTURES")?;
        let names: Vec<_> = names.split(',').collect();
        anyhow::ensure!(names.len()==2 && names[0]!=names[1]
            && names.iter().all(|s| s.starts_with("GDesk-QA-") && s.len()>10));
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let panel = PanelRef::default(); let server = PanelRef::default();
        let shared = Shared::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_unused_tx, mut unused_rx) = mpsc::unbounded_channel();
        server.lock().unwrap().owner_desktop = true;
        {
            let mut p = panel.lock().unwrap(); p.owner_desktop=true; p.controls=Some(tx.clone());
            p.profile.mode = Some(Settings::default().preset(2));
            p.app_viewport = Some(Viewport { width: 1280, height: 720,
                width_px: Some(1280), height_px: Some(720), density_dpi: Some(160) });
        }
        let wait_for = |name: Option<String>| { let panel = panel.clone(); async move {
            timeout(Duration::from_secs(15), async {
                loop {
                    let ok = { let p = panel.lock().unwrap();
                        !p.switching && p.frame.as_ref().is_some_and(|f| !f.data.is_empty()) &&
                        if let Some(name)=name.as_ref() {
                            p.app_window && !p.video.blocked && p.video.actual.app_epoch >= Some(p.app_min_epoch.max(1))
                                && p.app_window_title.as_ref().is_some_and(|t| t.contains(name))
                        } else {
                            !p.app_window && p.hot_switch && p.remote_desktop_state == Some(DesktopState::Ready) && !p.video.actual.app_media
                        }
                    };
                    if ok { break; }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.map_err(|_| {
                let p=panel.lock().unwrap();
                anyhow::anyhow!("target not ready: app={} frames={} epoch={:?} blocked={} notice={:?}",
                    p.app_window, p.decoded, p.video.actual.app_epoch,p.video.blocked,p.switch_notice)
            })
        }};
        let driver = async {
            wait_for(None).await?;
            let baseline = displays()?;
            eprintln!("display topology before: {baseline:?}");
            if std::env::var_os("GDESK_MAC_QA_NO_VIRTUAL").is_some() {
                crate::ui::click_fixture_window(&panel,names[0]).await?;
                timeout(Duration::from_secs(8),async {
                    loop {
                        if panel.lock().unwrap().switch_notice.as_ref().is_some_and(|(_,notice)|
                            notice.contains("已返回远程桌面") && notice.contains("无法创建专用虚拟屏")) {break;}
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }).await?;
                wait_for(None).await?;
                anyhow::ensure!(displays()?==baseline,"unavailable provider changed topology");
                let before=panel.lock().unwrap().decoded;
                tx.send(Action::Refresh)?;
                timeout(Duration::from_secs(8),async {
                    while panel.lock().unwrap().decoded<=before {tokio::time::sleep(Duration::from_millis(10)).await;}
                }).await?;
                eprintln!("missing display provider: visible error, same desktop restored and fresh frame decoded");
                return Ok(());
            }
            let mut samples=Vec::new();
            let mut click_samples=Vec::new();
            let count=std::env::var("GDESK_SWITCH_COUNT").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(6).clamp(2,50);
            for index in 0..count {
                let name=names[index%2];
                let t=Instant::now();
                let (pid, click)=crate::ui::click_fixture_window(&panel, name).await?;
                wait_for(Some(name.to_owned())).await?;
                let epoch = { let p=panel.lock().unwrap(); let f=p.frame.as_ref().unwrap();
                    let [w,h]=f.size; let luma=&f.data[..w*h];
                    anyhow::ensure!(luma.iter().step_by(64).any(|&n| n>64), "empty/black frame");
                    let epoch=p.video.actual.app_epoch.unwrap();
                    samples.push(t.elapsed().as_millis()); click_samples.push(click.elapsed().as_millis());
                    eprintln!("fixture-switch {}: {}ms (click {}ms), {}x{}, epoch={epoch}",index+1,samples.last().unwrap(),click_samples.last().unwrap(),w,h); epoch
                };
                {
                    let send = |action| tx.send(Action::AppScoped{epoch,action:Box::new(action)});
                    let pos = Position{seq:index as u64*8+1,x:24000,y:24000,relative:false};
                    send(Action::Button(0,true,pos))?; send(Action::Button(0,false,pos))?;
                    tokio::time::sleep(Duration::from_millis(65)).await; // allow a posted click to take focus
                    for (key,down) in [(37,true),(37,false),(16,true),(39,true),(39,false),(16,false)] { send(Action::Key(key,down))?; }
                    timeout(Duration::from_secs(3),async { loop {
                        if fixture_selection_length(pid).is_some_and(|len|len>0){break}
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }}).await.map_err(|_|anyhow::anyhow!("remote Shift+Right did not select text in fixture {} ({pid}), range={:?}",index%2,fixture_selection_length(pid)))?;
                    let pos=Position{seq:pos.seq+1,..pos};
                    send(Action::Button(0,true,pos))?; send(Action::Button(0,false,pos))?;
                    timeout(Duration::from_secs(3),async { loop {
                        if fixture_selection_length(pid)==Some(0){break}
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }}).await.map_err(|_|anyhow::anyhow!("remote click did not clear selection in fixture {}",index%2))?;
                }
            }
            eprintln!("display topology while: {:?}", displays()?);
            tx.send(Action::SwitchWindow(None))?;
            let result = wait_for(None).await;
            let final_displays = displays()?;
            eprintln!("display topology after: {final_displays:?}");
            result?;
            let shape = |d: &[Display]| { let mut x:Vec<_>=d.iter().map(|s|(s.x,s.y,s.w,s.h)).collect(); x.sort(); x };
            anyhow::ensure!(shape(&final_displays)==shape(&baseline),"display geometry not restored");
            let cold=click_samples.remove(0); samples.remove(0);
            samples.sort(); click_samples.sort();
            let p95=((count-1)*95).div_ceil(100)-1;
            eprintln!("cold click={}ms; warm click-to-controllable P95={}ms; warm complete picker path P95={}ms (N={})",cold,click_samples[p95],samples[p95],count-1);
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res=run(true,&viewer,&panel,&mut rx,&shared,"mac-viewer")=>{res?; anyhow::bail!("viewer exited")},
            res=run(false,&host,&server,&mut unused_rx,&shared,"mac-host")=>{res?; anyhow::bail!("host exited")},
            res=driver=>res,
        }
    }

    #[test]
    fn app_handoff_checks_unlock_and_both_protections() {
        assert!(can_park_for_app(DesktopState::Ready, true, true, true, true, true));
        assert!(can_park_for_app(DesktopState::Ready, false, false, true, false, false));
        for desktop in [DesktopState::Locked, DesktopState::Unknown] {
            assert!(!can_park_for_app(desktop, false, false, true, false, false));
        }
        assert!(!can_park_for_app(DesktopState::Ready, true, false, true, true, true));
        assert!(!can_park_for_app(DesktopState::Ready, true, true, false, true, true));
        assert!(!can_park_for_app(DesktopState::Ready, false, false, false, true, true));
        assert!(!can_park_for_app(DesktopState::Ready, true, true, true, true, false));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires an unlocked interactive desktop with screen capture access; loopback only"]
    async fn native_desktop_switches_on_same_quic_and_ends_without_locking() -> Result<()> {
        anyhow::ensure!(app_desktop_state() == DesktopState::Ready, "test desktop is not ready");
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        {
            let mut panel = panel.lock().unwrap();
            panel.owner_desktop = true;
        }
        let shared = Shared::default();
        let (_tx, mut rx) = mpsc::unbounded_channel();
        let driver = async {
            let (mut send, mut receive) = viewer.open_bi().await?;
            write(&mut send, &VideoHello {
                headless_native: false,
                android_access: None,
                mode: Settings::default(),
                capture_issues: false,
                enhanced: true,
                clipboard_bulk: false,
                clipboard_copy_gesture: false,
                clipboard_changes: false,
                privacy_screen: false,
                lock_on_disconnect_ack: false,
                desktop_state: true,
                desktop_status: false,
                app_handoff: true,
                sas_feedback: true,
                input_focus_hints: false,
            }).await?;
            assert!(matches!(read::<Screens>(&mut receive).await?, Screens::Enhanced { app_handoff: true, .. }));
            loop {
                if matches!(read::<Reply>(&mut receive).await?, Reply::DesktopState(DesktopState::Ready)) { break; }
            }
            write(&mut send, &Action::ParkForApp { privacy: false, lock_after: false }).await?;
            loop {
                if let Reply::AppParked(ok) = read::<Reply>(&mut receive).await? {
                    assert!(ok);
                    break;
                }
            }
            let (mut stale, _unused) = viewer.open_bi().await?;
            write(&mut stale, &serde_json::json!({"size":0,"enhanced":true})).await?;
            stale.finish()?;
            let (mut scoped, mut results) = viewer.open_bi().await?;
            let mut request = protocol::app_window::Hello::new(Settings::default());
            request.window_art = true;
            write(&mut scoped, &request).await?;
            let offer = read::<protocol::app_window::Offer>(&mut results).await?;
            assert_eq!(offer.single_app, protocol::app_window::VERSION);
            assert!(offer.art.is_empty(), "handoff must not wait for previews");
            viewer.close(0_u32.into(), b"test complete");
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(8), async {
            tokio::try_join!(run(false, &host, &panel, &mut rx, &shared, "native-park"), driver)
        }).await??;
        assert_eq!(app_desktop_state(), DesktopState::Ready);
        Ok(())
    }


    #[test]
    fn display_settle_waits_for_expected_resolution_change() {
        let old = Display {
            index: 0,
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let resized = Display {
            w: 1920,
            h: 1080,
            ..old
        };
        assert!(display_settled(old, old, None));
        assert!(!display_settled(old, old, Some([1920, 1080])));
        assert!(display_settled(old, resized, Some([1920, 1080])));
        assert!(!display_settled(old, old, Some([0, 0])));
        assert!(display_settled(old, resized, Some([0, 0])));
        assert_ne!(old, resized);
        assert_ne!(old, Display { x: -1920, ..old });
    }

    #[test]
    fn desktop_transition_keeps_native_stream_but_reports_access_loss() {
        assert!(!needs_restart(false, true, 0));
        assert!(needs_restart(false, false, 0));
        assert!(!needs_restart(true, false, 0));
        assert!(!needs_restart(false, true, 1));
        assert!(needs_restart(false, true, 2));
    }

    #[tokio::test]
    async fn display_appears_after_wake() {
        let mut attempts = 0;
        let screens = waking_displays(|| {
            attempts += 1;
            match attempts {
                1 => anyhow::bail!("waking"),
                2 => Ok(vec![]),
                _ => Ok(vec![Display {
                    index: 1,
                    x: 0,
                    y: 0,
                    w: 800,
                    h: 600,
                }]),
            }
        })
        .await
        .unwrap();
        assert_eq!(screens[0].index, 1);
        assert_eq!(attempts, 3);
    }

    #[cfg(windows)]
    #[test]
    fn disconnect_releases_drag_and_side_buttons() {
        RECORDED.set(Some(Vec::new()));
        {
            let mut input = Input::default();
            for button in [0, 3, 4] {
                input.apply(Action::Button(button, true, Position::default()), None);
            }
        }
        let events = RECORDED.take().unwrap();
        assert_eq!(events.len(), 6);
        let buttons: Vec<_> = events
            .iter()
            .map(|e| unsafe { (e.Anonymous.mi.dwFlags, e.Anonymous.mi.mouseData) })
            .collect();
        assert_eq!(
            buttons[1..3],
            [(MOUSEEVENTF_XDOWN, 1), (MOUSEEVENTF_XDOWN, 2)]
        );
        for up in [
            (MOUSEEVENTF_LEFTUP, 0),
            (MOUSEEVENTF_XUP, 1),
            (MOUSEEVENTF_XUP, 2),
        ] {
            assert!(buttons[3..].contains(&up));
        }
    }
    #[cfg(windows)]
    #[test]
    fn alt_focus_release_is_idempotent() {
        RECORDED.set(Some(Vec::new()));
        let mut input = Input::default();
        input.apply(Action::Key(18, true), None);
        input.apply(Action::Release, None);
        input.apply(Action::Release, None);
        drop(input);
        let events = RECORDED.take().unwrap();
        assert_eq!(events.len(), 2);
        unsafe {
            assert_eq!(events[0].Anonymous.ki.wScan, events[1].Anonymous.ki.wScan);
            assert_ne!(events[1].Anonymous.ki.dwFlags & KEYEVENTF_KEYUP, 0);
        }
    }
    #[cfg(target_os="macos")]
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    #[ignore="explicit MacBook display-sleep QA; real physical display and permitted ScreenCaptureKit"]
    async fn mac_real_display_wake_first_frame()->Result<()> {
        use core_graphics::display::CGDisplay;
        // Keep the computer reachable, not the display. Never unlock or enter
        // credentials. Sample decoded luminance only, no screenshots saved.
        let _system=crate::power::Awake::request(false);
        let display=CGDisplay::main();
        let rounds=std::env::var("GDESK_DISPLAY_WAKE_ROUNDS").ok().and_then(|s|s.parse::<usize>().ok()).unwrap_or(1).clamp(1,4);
        for n in 0..rounds {
            let sleeping=std::env::var("GDESK_DISPLAY_WAKE_CASE").as_deref()==Ok("sleep");
            if sleeping && !display.is_asleep(){
                anyhow::ensure!(tokio::process::Command::new("/usr/bin/pmset").arg("displaysleepnow").status().await?.success(),"display sleep command failed");
                timeout(Duration::from_secs(8),async{while !display.is_asleep(){tokio::time::sleep(Duration::from_millis(30)).await;}}).await?;
            }else if !sleeping && display.is_asleep(){
                let _wake=crate::power::Awake::request(true);
                timeout(Duration::from_secs(6),async{while display.is_asleep(){tokio::time::sleep(Duration::from_millis(30)).await;}}).await?;
            }
            let was_asleep=display.is_asleep();
            let (_a,_b,viewer,host)=crate::tests::pair().await?;
            let host_panel=PanelRef::default();host_panel.lock().unwrap().owner_desktop=true;
            let view_panel=PanelRef::default();let state=Shared::default();let (_tx,mut rx)=mpsc::unbounded_channel();
            let t=Instant::now();
            let start_state=app_desktop_state();
            let driver=async {
                let (mut send,mut recv)=viewer.open_bi().await?;
                let hevc=std::env::var("GDESK_DISPLAY_WAKE_CODEC").as_deref()!=Ok("h264");
                let mode=Settings{fps:30,hevc,..Settings::default()}.preset(5);
                write(&mut send,&VideoHello{
                    headless_native:false,android_access:None,mode,capture_issues:true,enhanced:true,
                    clipboard_bulk:false,clipboard_copy_gesture:false,clipboard_changes:false,privacy_screen:false,
                    lock_on_disconnect_ack:false,desktop_state:false,desktop_status:true,app_handoff:false,
                    sas_feedback:false,input_focus_hints:false
                }).await?;
                let _:Screens=read(&mut recv).await?;
                let screens_ms=t.elapsed().as_millis();
                let mut first=None;let mut awake=None;let mut bright=None;
                let limit=tokio::time::Instant::now()+Duration::from_secs(12);
                while tokio::time::Instant::now()<limit {
                    if awake.is_none()&&!display.is_asleep(){awake=Some(t.elapsed().as_millis());}
                    if let Some(frame)=view_panel.lock().unwrap().frame.as_ref(){
                        first.get_or_insert(t.elapsed().as_millis());
                        let [w,h]=frame.size;
                        let sample=frame.data[..w*h].iter().step_by(64);
                        if sample.clone().any(|&x|x>24){bright=Some(t.elapsed().as_millis());break;}
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                eprintln!("WAKE_QA trial={} initial_asleep={} initial_state={:?} screens_ms={} awake_ms={:?} first_ms={:?} nonblack_ms={:?}",
                    n+1,was_asleep,start_state,screens_ms,awake,first,bright);
                anyhow::ensure!(first.is_some(),"no actual decoded frame within 12 seconds");
                Ok::<_,anyhow::Error>(())
            };
            tokio::select!{
                result=run(false,&host,&host_panel,&mut rx,&state,"mac-display-wake-qa")=>{result?;anyhow::bail!("host ended before frame")},
                result=render(&viewer,&view_panel)=>{result?;anyhow::bail!("viewer ended before frame")},
                result=driver=>result?,
            }
            viewer.close(0u32.into(),b"qa finished");
            tokio::time::sleep(Duration::from_millis(650)).await;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires screen recording permission, an active HiDPI display and FFmpeg"]
    async fn mac_hidpi_capture_decodes_above_logical_resolution() -> Result<()> {
        let main = input_name()?;
        let screen = displays()?.into_iter().find(|d| d.index == main)
            .ok_or_else(|| anyhow::anyhow!("missing main display"))?;
        check_retina_stream(screen, &[5, 8]).await
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires a live 4K GDesk Virtual Display, screen recording access and FFmpeg"]
    async fn mac_headless_4k_loopback() -> Result<()> {
        use core_graphics::display::CGDisplay;
        let screen = displays()?.into_iter().find(|screen| {
            let d = CGDisplay::new(screen.index);
            d.vendor_number() == 0x4744 && d.model_number() == 2 && d.serial_number() == 0x47440001
        }).ok_or_else(||anyhow::anyhow!("missing GDesk Virtual Display"))?;
        assert_eq!((screen.w, screen.h), (1920, 1080));
        let backing = CGDisplay::new(screen.index).display_mode().unwrap();
        assert_eq!((backing.pixel_width(), backing.pixel_height()), (3840, 2160));
        assert_eq!(profile(Settings::default().native_transport().for_screen(screen)), (3840,2160,60,10));
        check_retina_stream(screen, &[11]).await
    }

    #[cfg(target_os = "macos")]
    async fn check_retina_stream(screen: Display, tiers: &[u8]) -> Result<()> {
        let logical = [screen.w as u32, screen.h as u32];
        for &tier in tiers {
            let (_a, _b, client, host) = crate::tests::pair().await?;
            let mode = Settings { fps: 30, ..Settings::default() }.preset(tier).for_screen(screen);
            let (w, h, _, _) = profile(mode);
            anyhow::ensure!(
                w.min(h) > screen.w.min(screen.h) as usize,
                "test display must have a HiDPI logical short edge smaller than the selected tier"
            );
            let panel = PanelRef::default();
            let (delay, _) = watch::channel(0);
            let decoded_frame = async {
                loop {
                    if let Some(frame) = panel.lock().unwrap().frame.as_ref() {
                        assert_eq!(frame.size, [w, h]);
                        assert_eq!(frame.source_size, Some(logical));
                        eprintln!("logical {logical:?}, tier {tier}: decoded {w}x{h}");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::select! {
                result = capture(&host,mode,screen,ColorMode::True,&delay,None) => {
                    result?;
                    anyhow::bail!("capture ended before a frame");
                },
                result = render(&client, &panel) => {
                    result?;
                    anyhow::bail!("decoder ended before a frame");
                },
                result = timeout(Duration::from_secs(12), decoded_frame) => result?,
            }
        }
        Ok(())
    }

    #[test]
    fn headless_transport_does_not_change_logical_geometry() {
        let mode = Settings::default().with_monitor(Some([3840,2160,200])).native_transport();
        for (logical, backing) in [([1920,1080],[3840,2160]), ([2560,1440],[5120,2880])] {
            let hi = mode.with_screen_geometry(logical, Some(backing));
            assert_eq!(profile(hi), (3840,2160,60,10));
            assert_eq!(hi.source_size, Some(logical));
            let low = Settings { rate:2, ..mode }.with_screen_geometry(logical, Some(backing));
            assert_eq!(low.source_size, hi.source_size);
            assert_eq!(low.monitor, Some([3840,2160,200]));
            assert_eq!(low.fit, hi.fit);
        }
    }

    #[test]
    fn hotplug_follows_primary_without_losing_a_selected_physical_screen() {
        let primary = Display { index: 7, x:0,y:0,w:1920,h:1080 };
        let other = Display { index: 1, x:-2560,y:0,w:2560,h:1440 };
        let outputs = [other,primary];
        assert!(desktop_output(&outputs,other,false)==other);
        assert!(desktop_output(&outputs,other,true)==primary);
        assert!(desktop_output(&outputs,Display {index:42,..other},false)==primary);
    }

    #[test]
    fn hidpi_resolution_uses_backing_pixels_but_preserves_logical_input() {
        let logical = [1470, 956];
        let backing = Some([2940, 1912]);
        let request = Settings::default().preset(5);
        let mode = request.with_screen_geometry(logical, backing);
        assert_eq!(profile(mode), (1660, 1080, 60, 10));
        assert_eq!(mode.source_size, Some(logical));
        assert_eq!(mode.monitor, None);
        assert_eq!(
            profile(Settings::default().preset(8).with_screen_geometry(logical, backing)),
            (2212, 1440, 60, 10)
        );
        assert_eq!(
            profile(request.with_screen_geometry([956, 1470], backing)),
            (1080, 1660, 60, 10)
        );
        for unavailable in [None, Some([0, 1912]), Some(logical)] {
            assert_eq!(
                profile(request.with_screen_geometry(logical, unavailable)),
                (1468, 956, 60, 10)
            );
        }
        let display = Display { index: 0, x: -1470, y: 25, w: 1470, h: 956 };
        for (x, y, point) in [
            (0, 0, (-1470, 25)),
            (65535, 0, (-1, 25)),
            (0, 65535, (-1470, 980)),
            (65535, 65535, (-1, 980)),
        ] {
            assert_eq!(Position { x, y, ..Default::default() }.pixel(display), point);
        }
    }

    #[test]
    fn resolution_fits_source_orientation_and_preserves_legacy_sizes() {
        let video = Settings::default();
        let ultrawide = Display {
            index: 0,
            x: 0,
            y: 0,
            w: 3440,
            h: 1440,
        };
        let portrait = Display {
            w: 1440,
            h: 2560,
            ..ultrawide
        };
        assert_eq!(profile(video.for_screen(ultrawide)), (1920, 1080, 60, 10));
        let (w, h, _, _) = profile(video.preset(5).for_screen(ultrawide));
        assert_eq!((w, h), (2580, 1080));
        assert_eq!(
            profile(video.preset(8).for_screen(portrait)),
            (1440, 2560, 60, 10)
        );
        let uhd = Display {
            w: 3840,
            h: 2160,
            ..ultrawide
        };
        let uhd_portrait = Display {
            w: 2160,
            h: 3840,
            ..ultrawide
        };
        assert_eq!(
            profile(video.preset(3).for_screen(uhd)),
            (1364, 768, 60, 10)
        );
        assert_eq!(
            profile(video.preset(3).for_screen(uhd_portrait)),
            (768, 1364, 60, 10)
        );
        assert_eq!(
            profile(video.preset(11).for_screen(uhd)),
            (3840, 2160, 60, 10)
        );
        assert_eq!(
            profile(video.preset(11).for_screen(uhd_portrait)),
            (2160, 3840, 60, 10)
        );
        let transmission = video.preset(5);
        let physical = transmission.with_monitor(Some([2560, 1600, 150]));
        assert_eq!(physical.with_monitor(None), transmission);
        assert_eq!(profile(physical), profile(transmission));
        let local = video.monitor([2560, 1600, 150]);
        assert_eq!(local.monitor, Some([2560, 1600, 150]));
        assert_eq!(local.preset(8).monitor, None);
        assert_eq!(
            profile(video.preset(5).for_screen(Display {
                w: 1280,
                h: 800,
                ..ultrawide
            })),
            (1280, 800, 60, 10)
        );
        let phone = video.viewport([1080, 2400]).for_screen(ultrawide);
        assert_eq!(profile(phone), (1080, 452, 60, 10));
        let fullscreen = video.viewport([2400, 1080]).for_screen(ultrawide);
        assert_eq!(profile(fullscreen), (2400, 1004, 60, 10));
        let old = r#"{"size":5,"fps":60,"rate":10,"hevc":false}"#;
        let legacy: Settings = serde_json::from_str(old).unwrap();
        assert!(legacy.fit.is_none());
        assert!(
            !serde_json::to_value(legacy)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("fit")
        );
        assert!(video.viewport([7680, 4320]).checked().is_ok());
        assert!(
            Settings {
                fit: Some(Fit {
                    width: 65535,
                    height: 65535,
                    follow_source: false
                }),
                ..video
            }
            .checked()
            .is_err()
        );
    }

    #[test]
    fn independent_settings() {
        for (i, &(w, h, _)) in SIZES.iter().enumerate() {
            assert_eq!((w % 4, h % 2), (0, 0));
            for &fps in FPS {
                for hevc in [false, true] {
                    let m = Settings {
                        size: i as u8,
                        fps,
                        rate: 47,
                        hevc,
                        fit: None,
                        source_size: None,
                        screen_index: None,
                        app_epoch: None,
                        app_dpi: None,
                        app_viewport: None,
                        app_media: false,
                        monitor: None,
                        target_cursor: hevc,
                        native_gpu: false,
                        native_gpu_policy: None,
                        cursor_updates: true,
                        independent_cursor: true,
                        relative_input: true,
                    };
                    let wire = serde_json::to_vec(&m).unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Settings>(&wire)
                            .unwrap()
                            .checked()
                            .unwrap(),
                        m
                    );
                    assert_eq!(profile(m), (w, h, fps, 47));
                }
            }
        }
        for bad in [
            Settings {
                size: 255,
                ..Default::default()
            },
            Settings {
                rate: 0,
                ..Default::default()
            },
            Settings {
                fps: 0,
                ..Default::default()
            },
        ] {
            assert!(bad.checked().is_err());
        }
    }

    #[test]
    fn decoder_switch_ignores_startup_and_isolated_spikes() {
        let mut health = DecodeHealth::default();
        for ms in [700, 5, 9, 80, 6, 4, 8, 14] {
            assert!(!health.observe(Duration::from_millis(ms), 60));
        }
        for _ in 0..3 {
            assert!(!health.observe(Duration::from_millis(80), 60));
        }
        assert!(health.observe(Duration::from_millis(80), 60));
    }

    #[test]
    fn relative_motion_recovers_loss_without_replaying_clicks() {
        let mut track = PointerTrack::default();
        let pos = |seq, x, y| Position {
            seq,
            x,
            y,
            relative: true,
        };
        assert_eq!(track.advance(pos(2, 120, 0)), None);
        track.reset(1, true);
        let packet = pos(3, 900, (-70i16) as u16).packet();
        assert_eq!(
            track.advance(Position::parse(&packet).unwrap()),
            Some((900, -70))
        );
        assert_eq!(track.advance(pos(2, 120, 0)), None);
        assert_eq!(track.advance(pos(3, 900, 0)), None);
        assert_eq!(track.advance(pos(4, 902, 0)), Some((2, 70)));
        track.reset(5, false);
        assert_eq!(track.advance(pos(6, 999, 2)), None);
        track.reset(7, true);
        assert_eq!(track.advance(pos(8, 65535, 1)), Some((-1, 1)));
        assert_eq!(track.advance(pos(9, 10, 0)), Some((11, -1)));
    }

    #[test]
    fn pointer_datagrams_and_reliable_clicks_preserve_coordinates() -> Result<()> {
        let point = Position {
            relative: false,
            seq: 0x100000001,
            x: 65535,
            y: 17,
        };
        let packet = point.packet();
        assert!(Position::parse(&packet[..11]).is_none());
        assert_eq!(Position::parse(&packet).unwrap().packet(), packet);
        for down in [true, false] {
            let bytes = serde_json::to_vec(&Action::Button(1, down, point))?;
            let Action::Button(1, pressed, pos) = serde_json::from_slice(&bytes)? else {
                panic!()
            };
            assert_eq!(pressed, down);
            assert_eq!(pos.packet(), packet);
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "opens a temporary Windows popup and moves the pointer without clicking"]
    fn native_menu_hover() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::{
            Foundation::{POINT, RECT},
            UI::WindowsAndMessaging::*,
        };
        unsafe {
            let mut saved = POINT::default();
            assert_ne!(GetCursorPos(&mut saved), 0);
            let window = CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!window.is_null());
            let menu = CreatePopupMenu();
            assert!(!menu.is_null());
            AppendMenuW(menu, MF_STRING, 1, windows_sys::core::w!("UDPHole hover 1"));
            AppendMenuW(menu, MF_STRING, 2, windows_sys::core::w!("UDPHole hover 2"));
            let handle = window as usize;
            let popup = menu as usize;
            let probe = std::thread::spawn(move || {
                let menu = popup as HMENU;
                let mut hits = 0;
                for item in [0, 1] {
                    let mut rect = RECT::default();
                    for _ in 0..50 {
                        if GetMenuItemRect(null_mut(), menu, item, &mut rect) != 0
                            && rect.right > rect.left
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    if rect.right <= rect.left {
                        break;
                    }
                    let screen = Display {
                        index: 0,
                        x: rect.left,
                        y: rect.top,
                        w: rect.right - rect.left,
                        h: rect.bottom - rect.top,
                    };
                    if !(Position {
                        relative: false,
                        seq: 1,
                        x: 32768,
                        y: 32768,
                    })
                    .place(screen)
                    {
                        break;
                    }
                    for _ in 0..50 {
                        std::thread::sleep(Duration::from_millis(5));
                        let state = GetMenuState(menu, item, MF_BYPOSITION);
                        if state != u32::MAX && state & MF_HILITE != 0 {
                            hits += 1;
                            break;
                        }
                    }
                }
                PostMessageW(handle as _, WM_CANCELMODE, 0, 0);
                hits
            });
            TrackPopupMenu(
                menu,
                TPM_NONOTIFY | TPM_RETURNCMD,
                120,
                120,
                0,
                window,
                null(),
            );
            let result = probe.join();
            DestroyMenu(menu);
            DestroyWindow(window);
            SetCursorPos(saved.x, saved.y);
            assert_eq!(result.unwrap(), 2);
        }
    }

    fn test_encoder() -> String {
        if cfg!(windows) {
            "h264_qsv".into()
        } else {
            "libx264".into()
        }
    }
    #[tokio::test]
    #[ignore = "requires FFmpeg and platform video codecs"]
    async fn continuous_desktop_motion() -> Result<()> {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let p = PanelRef::default();
        p.lock().unwrap().video.software = std::env::var_os("UH_TEST_CPU_DECODE").is_some();
        let mode = Settings {
            rate: 30,
            ..Default::default()
        };
        let (w, h, fps, rate) = profile(mode);
        let images: Vec<_> = (0..8)
            .map(|i| {
                let mut data = vec![128; w * h * 3 / 2];
                for (y, row) in data[..w * h].chunks_exact_mut(w).enumerate() {
                    for (x, pixel) in row.iter_mut().enumerate() {
                        *pixel = 16 + ((x / 8 + y / 8 + i * 3) % 16 * 13) as u8;
                    }
                }
                Arc::new(data)
            })
            .collect();
        let (tx, rx) = watch::channel((Instant::now(), images[0].clone()));
        let (delay, mut samples) = watch::channel(0);
        let check = async {
            samples.changed().await?;
            let mut tick = tokio::time::interval(Duration::from_secs_f64(1. / fps as f64));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let start = Instant::now();
            let mut timings = vec![];
            let mut i = 0;
            while start.elapsed() < Duration::from_secs(5) {
                tokio::select! {
                    _=tick.tick()=>{
                        i+=1;
                        tx.send_replace((Instant::now(),images[i%images.len()].clone()));
                    }
                    res=samples.changed()=>{res?;timings.push(*samples.borrow_and_update());}
                }
            }
            let decoded = p.lock().unwrap().decoded - 1;
            anyhow::ensure!(decoded > 0 && !timings.is_empty());
            timings.sort_unstable();
            eprintln!(
                "1080p motion: {i} submitted, {:.1} decoded fps, median {}ms p95 {}ms",
                decoded as f64 / start.elapsed().as_secs_f64(),
                timings[timings.len() / 2],
                timings[timings.len() * 95 / 100]
            );
            Ok::<_, anyhow::Error>(())
        };
        let encoders = [test_encoder(), "libx264".into()];
        tokio::select! {
            res=encode(&host,mode,rate,&encoders,rx,&delay)=>res?,
            res=render(&client,&p)=>res?,
            res=timeout(Duration::from_secs(20),check)=>res??,
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg with libx264"]
    async fn stalled_ack_restarts_only_media_and_idle_does_not() -> Result<()> {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let mode = Settings { size: 0, ..Settings::default() };
        let (w, h, _, rate) = profile(mode);
        let make = |value| (Instant::now(), Arc::new(vec![value; w * h * 3 / 2]));
        let (tx, rx) = watch::channel(make(128));
        let (delay, mut samples) = watch::channel(0);
        let codecs = ["libx264".to_owned()];
        let check = async {
            let (mut ack, mut media) = client.accept_bi().await?;
            let _ = read::<Settings>(&mut media).await?;
            let mut buf = [0; 65536];
            media.read_exact(&mut buf[..128]).await?;
            ack.write_u8(1).await?;
            samples.changed().await?;
            assert!(timeout(Duration::from_millis(2300), client.accept_bi()).await.is_err());
            tx.send_replace(make(80));
            // Keep reading media but withhold the second ACK.
            let drain = async { while let Ok(Some(_)) = media.read(&mut buf).await {} };
            let next = async {
                let (mut ack, mut media) = client.accept_bi().await?;
                let _ = read::<Settings>(&mut media).await?;
                media.read_exact(&mut [0; 128]).await?;
                ack.write_u8(1).await?;
                samples.changed().await?;
                Ok::<(), anyhow::Error>(())
            };
            let (_, result) = tokio::join!(drain, next);
            result
        };
        tokio::select! {
            result = encode(&host,mode,rate,&codecs,rx,&delay) => result?,
            result = timeout(Duration::from_secs(9),check) => result??,
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "FFmpeg loopback latency benchmark"]
    async fn interactive_latency() -> Result<()> {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let p = PanelRef::default();
        let mode = Settings::default();
        let (w, h, _, rate) = profile(mode);
        let make = |i: usize| {
            let mut pixels = vec![128; w * h * 3 / 2];
            for row in pixels[..w * h].chunks_exact_mut(w).skip(i % 600).take(48) {
                row[..256].fill(32);
            }
            (Instant::now(), Arc::new(pixels))
        };
        let (tx, rx) = watch::channel(make(0));
        let (delay, mut samples) = watch::channel(0);
        let check = async {
            samples.changed().await?;
            let mut timings = Vec::new();
            for i in 1..=80 {
                tokio::time::sleep(Duration::from_millis(8)).await;
                tx.send_replace(make(i));
                samples.changed().await?;
                timings.push(*samples.borrow_and_update());
            }
            timings.sort_unstable();
            eprintln!(
                "1080p loopback capture to decoded ACK: median {}ms p95 {}ms",
                timings[40], timings[75]
            );
            Ok::<_, anyhow::Error>(())
        };
        let encoders = [test_encoder(), "libx264".into()];
        tokio::select! {
            res=encode(&host,mode,rate,&encoders,rx,&delay)=>res?,
            res=render(&client,&p)=>res?,
            res=timeout(Duration::from_secs(45),check)=>res??,
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg and platform video codecs"]
    async fn isolated_frames_and_latest_image() -> Result<()> {
        isolated_frames(test_encoder(), false).await
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires FFmpeg with libx265"]
    async fn mac_hevc_loopback() -> Result<()> {
        isolated_frames("libx265".into(), true).await
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires FFmpeg and hardware HEVC encoding"]
    async fn mac_videotoolbox_loopback() -> Result<()> {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        let mode = Settings { hevc: true, ..Settings::default() };
        let (w, h, _, rate) = profile(mode);
        let frame = |value| {
            let mut bytes = vec![128; w * h * 3 / 2];
            bytes[..w * h].fill(value);
            (Instant::now(), Arc::new(bytes))
        };
        let (tx, rx) = watch::channel(frame(16));
        let (delay, mut samples) = watch::channel(0);
        let check = async {
            // A delayed duplicate can decode before the next real image.
            // Only the real image's ACK may advance the delay channel.
            for (index, value) in [16, 235, 32, 200, 80].into_iter().enumerate() {
                if index != 0 {
                    tx.send_replace(frame(value));
                }
                samples.changed().await?;
                tokio::time::sleep(Duration::from_millis(200)).await;
                let p = panel.lock().unwrap();
                assert!(p.video.actual.hevc);
                assert!(p.frame.as_ref().unwrap().data[w * h / 2].abs_diff(value) <= 4);
                assert!(p.decoded <= 2 * (index as u64 + 1));
                assert!(!samples.has_changed()?);
            }
            let count = panel.lock().unwrap().decoded;
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert_eq!(panel.lock().unwrap().decoded, count);
            Ok::<_, anyhow::Error>(())
        };
        let encoders = ["hevc_videotoolbox".to_owned()];
        tokio::select! {
            res = encode(&host, mode, rate, &encoders, rx, &delay) => res?,
            res = render(&client, &panel) => res?,
            res = timeout(Duration::from_secs(15), check) => res??,
        }
        Ok(())
    }
    async fn isolated_frames(encoder: String, hevc: bool) -> Result<()> {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let p = PanelRef::default();
        let mode = Settings {
            hevc,
            source_size: Some([2560, 1600]),
            ..Settings::relay()
        };
        let (w, h, _, rate) = profile(mode);
        let frame = |value| {
            let mut bytes = vec![128; w * h * 3 / 2];
            bytes[..w * h].fill(value);
            (Instant::now(), Arc::new(bytes))
        };
        let (tx, rx) = tokio::sync::watch::channel(frame(16));
        let (delay, samples) = watch::channel(0);
        let check = async {
            while p.lock().unwrap().decoded == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(1200)).await;
            assert_eq!(p.lock().unwrap().decoded, 1);
            assert!(*samples.borrow() > 0);
            // No await between updates. The encoder must see only the last version.
            for y in [32, 48, 80, 128, 160, 200, 235] {
                tx.send_replace(frame(y));
            }
            while p.lock().unwrap().decoded < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            let panel = p.lock().unwrap();
            assert_eq!(panel.decoded, 2);
            assert_eq!(panel.video.actual.hevc, hevc);
            let frame = panel.frame.as_ref().unwrap();
            assert_eq!(frame.size, [w, h]);
            assert_eq!(frame.source_size, Some([2560, 1600]));
            assert!(frame.data[w * h / 2] > 220);
        };
        let encoders = if encoder == "libx264" {
            vec!["libx264".into()]
        } else {
            vec![encoder, "libx264".into()]
        };
        tokio::select! {
            res=encode(&host,mode,rate,&encoders,rx,&delay)=>res?,
            res=render(&client,&p)=>res?,
            res=timeout(Duration::from_secs(15),check)=>res?,
        }
        Ok(())
    }

    #[test]
    fn low_latency_amd_choice_respects_codec_capacity_and_route() {
        let choice = |mode, lan, threads| desktop_encoders(&[0x1002], mode, lan, threads);
        let mode = Settings::default();
        assert_eq!(choice(mode, true, 8), ["libx264", "h264_amf"]);
        assert_eq!(choice(mode, false, 8)[0], "h264_amf");
        assert_eq!(choice(mode, true, 4)[0], "h264_amf");
        assert_eq!(
            choice(Settings { hevc: true, ..mode }, true, 8)[0],
            "hevc_amf"
        );
        assert_eq!(
            choice(Settings { fps: 120, ..mode }, true, 8)[0],
            "h264_amf"
        );
        assert_eq!(
            desktop_encoders(&[0x10de, 0x1002], mode, true, 16)[0],
            "h264_nvenc"
        );
    }

    #[test]
    fn pause_policy_absorbs_transient_startup_failures_but_reports_persistent_and_access_errors() {
        let t0 = Instant::now();
        let mut policy = PausePolicy::default();
        assert!(policy.awaiting_delivery());
        // Startup transient video failures retry silently within the grace window.
        assert_eq!(policy.record_failure(CaptureIssue::Video, t0).0, false);
        assert_eq!(
            policy.record_failure(CaptureIssue::Video, t0 + Duration::from_secs(2)).0,
            false
        );
        // Persistent failure past the startup grace window surfaces Paused.
        assert_eq!(
            policy.record_failure(CaptureIssue::Video, t0 + Duration::from_secs(5)).0,
            true
        );
        // Once a frame is delivered, failure state resets.
        policy.mark_delivered();
        assert!(!policy.awaiting_delivery());
        // Mid-session single glitch retries silently; 2nd consecutive failure surfaces Paused.
        let t1 = t0 + Duration::from_secs(10);
        assert_eq!(policy.record_failure(CaptureIssue::Video, t1).0, false);
        assert!(policy.awaiting_delivery());
        assert_eq!(
            policy.record_failure(CaptureIssue::Video, t1 + Duration::from_millis(300)).0,
            true
        );
        // DesktopAccess reports immediately on the 2nd check even during startup.
        let mut access = PausePolicy::default();
        assert_eq!(access.record_failure(CaptureIssue::DesktopAccess, t0).0, false);
        assert_eq!(
            access.record_failure(CaptureIssue::DesktopAccess, t0 + Duration::from_millis(200)).0,
            true
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_permission_retries_back_off_and_recover_after_delivery() {
        let now = Instant::now();
        let mut policy = PausePolicy::default();
        assert_eq!(policy.record_failure(CaptureIssue::DesktopAccess, now), (false, Duration::from_millis(500)));
        assert_eq!(policy.record_failure(CaptureIssue::DesktopAccess, now + Duration::from_millis(500)), (true, Duration::from_secs(2)));
        assert_eq!(policy.record_failure(CaptureIssue::DesktopAccess, now + Duration::from_secs(3)), (true, Duration::from_secs(5)));
        policy.mark_delivered();
        assert_eq!(policy.record_failure(CaptureIssue::DesktopAccess, now + Duration::from_secs(8)), (false, Duration::from_millis(500)));
    }

    #[test]
    fn windows_display_mode_chooser_matches_controller_resolution_and_dpi() {
        let modes_4k = [
            [3840, 2160],
            [2560, 1600],
            [2560, 1440],
            [1920, 1200],
            [1920, 1080],
        ];
        // Exact match on both resolution and DPI
        assert_eq!(
            choose_windows_display_mode(&modes_4k, [3840, 2160], [1920, 1080, 125]),
            ([1920, 1080], 125)
        );
        // Mac 4K scaled "looks like 2560x1440" (effective [3840, 2160, 150]) on Windows 4K host
        assert_eq!(
            choose_windows_display_mode(&modes_4k, [1920, 1080], [3840, 2160, 150]),
            ([3840, 2160], 150)
        );
        // Windows 4K @ 150% (logical 2560x1440) controlling a Windows 2K host -> 2560x1440 @ 100%!
        let modes_2k = [[2560, 1440], [1920, 1080]];
        assert_eq!(
            choose_windows_display_mode(&modes_2k, [2560, 1440], [3840, 2160, 150]),
            ([2560, 1440], 100)
        );
        // M4 MacBook Air [2560, 1664, 150] (16:10-ish, logical 1707x1109) on Windows with 16:10 support
        assert_eq!(
            choose_windows_display_mode(&modes_4k, [3840, 2160], [2560, 1664, 150]),
            ([2560, 1600], 150)
        );
        // MacBook Pro 14" [3024, 1964, 200] (logical 1512x982) on Windows 1080p-only monitor -> 1920x1080 @ 125% (NOT 200%!)
        let modes_1080p = [[1920, 1080], [1600, 900], [1280, 720]];
        assert_eq!(
            choose_windows_display_mode(&modes_1080p, [1920, 1080], [3024, 1964, 200]),
            ([1920, 1080], 125)
        );
    }

    #[test]
    fn windows_encoder_priority_prefers_discrete_gpu_over_igpu() {
        assert_eq!(
            windows_encoders(&[0x8086, 0x10de], false),
            vec!["h264_nvenc", "h264_qsv", "libx264"]
        );
        assert_eq!(
            windows_encoders(&[0x8086, 0x10de], true),
            vec!["hevc_nvenc", "hevc_qsv", "libx264"]
        );
        assert_eq!(
            windows_encoders(&[0x8086, 0x1002], false),
            vec!["h264_amf", "h264_qsv", "libx264"]
        );
        assert_eq!(
            windows_encoders(&[0x8086], false),
            vec!["h264_qsv", "libx264"]
        );
        assert_eq!(windows_encoders(&[], false), vec!["libx264"]);
    }
}

#[test]
fn native_gpu_wire_opt_in_is_backward_compatible(){
    let default=Settings::default();
    let v=serde_json::to_value(default).unwrap();
    assert!(v.get("native_gpu").is_none());
    assert!(!serde_json::from_value::<Settings>(v).unwrap().native_gpu);
    let requested=Settings{native_gpu:true,..default};
    assert!(serde_json::from_value::<Settings>(serde_json::to_value(requested).unwrap()).unwrap().native_gpu);
    assert_eq!(default.gpu_policy(), NativeGpuPolicy::Compatible);
    assert_eq!(default.controller_gpu_policy(), NativeGpuPolicy::AutoIntel);
    assert_eq!(requested.gpu_policy(), NativeGpuPolicy::Experimental);
    let auto = default.with_gpu_policy(NativeGpuPolicy::AutoIntel);
    let auto_wire = serde_json::to_value(auto).unwrap();
    assert!(auto_wire.get("native_gpu").is_none());
    assert_eq!(auto_wire["native_gpu_policy"], "auto_intel");
    assert_eq!(serde_json::from_value::<Settings>(auto_wire).unwrap().gpu_policy(), NativeGpuPolicy::AutoIntel);
    assert!(!auto.gpu_policy().permits(None, &[0x8086]));
    for vendor in [0x1002, 0x10de, 0x1414] {
        assert!(!auto.gpu_policy().permits(Some(vendor), &[vendor]));
    }
    assert!(auto.gpu_policy().permits(Some(0x8086), &[0x8086]));
    assert!(!auto.gpu_policy().permits(Some(0x8086), &[]));
    assert!(!auto.gpu_policy().permits(Some(0x8086), &[0x8086,0x10de]));
    assert!(!auto.gpu_policy().permits(Some(0x8086), &[0x8086,0x1002]));
    let off = requested.with_gpu_policy(NativeGpuPolicy::Compatible);
    assert!(!off.native_gpu && !off.gpu_policy().permits(Some(0x8086), &[0x8086]));
    assert!(requested.gpu_policy().permits(Some(0x1002), &[0x1002]));
}
