use super::*;
use protocol::app_window::AppWindow;

unsafe extern "C" {
    fn uh_app_process_start(pid: i32) -> u64;
    fn uh_app_input_point(
        id: u32,
        pid: i32,
        started: u64,
        width: u32,
        height: u32,
        has_point: bool,
        keyboard: bool,
        x: u16,
        y: u16,
        point: *mut f64,
    ) -> bool;
    fn uh_app_input_scroll(pid: i32, started: u64, x: f64, y: f64, dx: i32, dy: i32, tag: i64);
}

fn app_key(vk: u16) -> Option<u16> {
    match vk {
        8 | 9 | 13 | 16 | 27 | 32..=40 | 46 | 48..=57 | 65..=90 | 186..=192 | 219..=222 => {
            keycode(vk)
        }
        _ => None,
    }
}

// Separate from desktop Input. Nothing in this session uses the system-wide event stream.
pub(in crate::video) struct WindowInput {
    id: u32,
    pid: i32,
    started: u64,
    size: [u32; 2],
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
    pointer: [f64; 2],
    last_click: Option<(Instant, u8, [f64; 2], i64)>,
    last_seq: u64,
}

impl WindowInput {
    pub(in crate::video) fn new(target: &AppWindow) -> Self {
        let pid = i32::try_from(target.pid).unwrap_or(0);
        Self {
            id: u32::try_from(target.id).unwrap_or(0),
            pid,
            started: unsafe { uh_app_process_start(pid) },
            size: [target.width, target.height],
            keys: HashSet::new(),
            buttons: HashSet::new(),
            pointer: [0.; 2],
            last_click: None,
            last_seq: 0,
        }
    }

    fn resolve(&self, at: Option<Position>, keyboard: bool) -> Option<[f64; 2]> {
        let mut point = [0.; 2];
        let p = at.unwrap_or_default();
        if p.relative || self.id == 0 {
            return None;
        }
        unsafe {
            uh_app_input_point(
                self.id,
                self.pid,
                self.started,
                self.size[0],
                self.size[1],
                at.is_some(),
                keyboard,
                p.x,
                p.y,
                point.as_mut_ptr(),
            )
        }
        .then_some(point)
    }

    pub(in crate::video) fn foreground(&self) -> bool {
        self.resolve(None, false).is_some()
    }

    pub(in crate::video) fn held(&self) -> bool {
        !self.keys.is_empty() || !self.buttons.is_empty()
    }

    fn post(&self, event: CGEvent) {
        if self.started == 0 || unsafe { uh_app_process_start(self.pid) } != self.started {
            return;
        }
        event.set_flags(if self.keys.contains(&16) {
            Flags::CGEventFlagShift
        } else {
            Flags::empty()
        });
        event.set_integer_value_field(
            EventField::EVENT_SOURCE_USER_DATA,
            crate::privacy_screen::REMOTE_INPUT_TAG as i64,
        );
        event.post_to_pid(self.pid);
    }

    fn mouse(&self, point: [f64; 2], b: u8, down: Option<bool>, source: CGEventSource) {
        let (button, kind) = match (b, down) {
            (0, Some(true)) => (Button::Left, Event::LeftMouseDown),
            (0, Some(false)) => (Button::Left, Event::LeftMouseUp),
            (1, Some(true)) => (Button::Right, Event::RightMouseDown),
            (1, Some(false)) => (Button::Right, Event::RightMouseUp),
            (2, Some(true)) => (Button::Center, Event::OtherMouseDown),
            (2, Some(false)) => (Button::Center, Event::OtherMouseUp),
            (0, None) => (Button::Left, Event::LeftMouseDragged),
            (1, None) => (Button::Right, Event::RightMouseDragged),
            (2, None) => (Button::Center, Event::OtherMouseDragged),
            _ => (Button::Left, Event::MouseMoved),
        };
        if let Ok(event) =
            CGEvent::new_mouse_event(source, kind, CGPoint::new(point[0], point[1]), button)
        {
            if b <= 2 {
                event.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, i64::from(b));
                event.set_integer_value_field(
                    EventField::MOUSE_EVENT_CLICK_STATE,
                    self.last_click.map_or(1, |x| x.3),
                );
            }
            self.post(event);
        }
    }

    pub(in crate::video) fn release(&mut self) {
        let keys = std::mem::take(&mut self.keys);
        let buttons = std::mem::take(&mut self.buttons);
        self.last_click = None;
        if (keys.is_empty() && buttons.is_empty()) || !unsafe { CGPreflightPostEventAccess() } {
            return;
        }
        // Only balance held inputs in the original process, never in the new foreground app.
        if let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) {
            for vk in keys {
                if let Some(k) = app_key(vk)
                    && let Ok(e) = CGEvent::new_keyboard_event(source.clone(), k, false)
                {
                    self.post(e);
                }
            }
            for b in buttons {
                self.mouse(self.pointer, b, Some(false), source.clone());
            }
        }
    }

    pub(in crate::video) fn apply(&mut self, action: Action) {
        let pos = match &action {
            Action::Release => {
                self.release();
                return;
            }
            Action::Key(k, _) if app_key(*k).is_some() => None,
            Action::Move(p) if p.seq > self.last_seq && !p.relative => Some(*p),
            Action::Button(0..=2, _, p) | Action::Wheel(_, p) | Action::Scroll(_, _, p)
                if p.seq >= self.last_seq && !p.relative =>
            {
                Some(*p)
            }
            // Late button-up must never leave a remote drag held.
            Action::Button(b, false, _) if self.buttons.contains(b) => {
                self.release();
                return;
            }
            _ => return,
        };
        let Some(at) = self.resolve(pos, matches!(action, Action::Key(..))) else {
            self.release();
            return;
        };
        if let Some(pos) = pos {
            self.pointer = at;
            self.last_seq = pos.seq;
        }
        if let Action::Wheel(dy, _) | Action::Scroll(_, dy, _) = action {
            let dx = match action {
                Action::Scroll(dx, _, _) => dx,
                _ => 0,
            };
            unsafe {
                uh_app_input_scroll(
                    self.pid,
                    self.started,
                    at[0],
                    at[1],
                    dx.clamp(-1200, 1200),
                    dy.clamp(-1200, 1200),
                    crate::privacy_screen::REMOTE_INPUT_TAG as i64,
                );
            }
            return;
        }
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) else {
            return;
        };
        match action {
            Action::Key(vk, down) => {
                if !down && !self.keys.remove(&vk) {
                    return;
                }
                if let Ok(e) = CGEvent::new_keyboard_event(source, app_key(vk).unwrap(), down) {
                    if down {
                        self.keys.insert(vk);
                    }
                    self.post(e);
                }
            }
            Action::Move(_) => self.mouse(
                at,
                self.buttons.iter().copied().min().unwrap_or(255),
                None,
                source,
            ),
            Action::Button(b, down, _) => {
                if down {
                    if !self.buttons.insert(b) {
                        return;
                    }
                    let count = match self.last_click {
                        Some((when, old, p, n))
                            if old == b
                                && when.elapsed() < Duration::from_millis(450)
                                && (p[0] - at[0]).abs() < 4.
                                && (p[1] - at[1]).abs() < 4. =>
                        {
                            (n + 1).min(3)
                        }
                        _ => 1,
                    };
                    self.last_click = Some((Instant::now(), b, at, count));
                } else if !self.buttons.remove(&b) {
                    return;
                }
                self.mouse(at, b, Some(down), source);
            }
            _ => {}
        }
    }
}

impl Drop for WindowInput {
    fn drop(&mut self) {
        self.release();
    }
}

#[test]
fn single_window_allows_basic_typing_not_system_shortcuts() {
    for key in [8, 9, 13, 16, 32, 37, 65, 90, 186, 222] {
        assert!(app_key(key).is_some());
    }
    for key in [0, 17, 18, 91, 92, 112, 164, 166, 255] {
        assert!(app_key(key).is_none());
    }
}

#[test]
#[ignore = "requires a logged-in macOS desktop and Accessibility permission"]
fn single_window_live_permissions() {
    assert!(
        crate::service::accessibility(),
        "macOS has not granted Accessibility to this test process"
    );
    assert!(
        unsafe { CGPreflightPostEventAccess() },
        "event posting permission is missing"
    );
    assert!(
        crate::service::screen_access(),
        "screen-recording permission is missing"
    );
}

#[test]
fn single_window_missing_target_rejects_all_input() {
    let mut input = WindowInput::new(&AppWindow {
        id: 0,
        pid: 0,
        title: String::new(),
        width: 640,
        height: 480,
    });
    assert!(!input.foreground());
    let p = Position::default();
    input.apply(Action::Move(p));
    input.apply(Action::Button(0, true, p));
    input.apply(Action::Key(65, true));
    assert!(!input.held());
}
