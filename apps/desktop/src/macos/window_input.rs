use super::*;
use protocol::app_window::AppWindow;

unsafe extern "C" {
    fn uh_app_process_start(pid: i32) -> u64;
    fn gd_virtual_input_screen(display: u32) -> bool;
    fn gd_virtual_key_target(display: u32) -> i32;
    fn gd_virtual_scroll(display: u32, x: f64, y: f64, dx: i32, dy: i32, tag: i64);
    fn gd_text_focused(pid: i32, started: u64) -> bool;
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
        click_mode: u8,
        target: *mut *const std::ffi::c_void,
    ) -> bool;
    fn uh_app_input_click_release(target: *const std::ffi::c_void);
    fn uh_app_input_click_activate(
        pid: i32,
        started: u64,
        pressed: *const std::ffi::c_void,
        released: *const std::ffi::c_void,
    ) -> bool;
    fn uh_app_input_text(pid: i32, started: u64, text: *const u16, len: usize, tag: i64);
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

struct ClickTarget(*const std::ffi::c_void);

// An owned immutable pair of a CF Accessibility reference and action name;
// released through CFRelease. The session uses it serially on one worker at a time.
unsafe impl Send for ClickTarget {}

impl Drop for ClickTarget {
    fn drop(&mut self) {
        unsafe { uh_app_input_click_release(self.0) };
    }
}

enum Press {
    Native,
    Accessibility {
        target: ClickTarget,
        origin: [f64; 2],
        moved: bool,
    },
}

fn hit_action(action: &Action, last_move: u64) -> Option<Position> {
    match action {
        Action::Move(p) if p.seq > last_move && !p.relative => Some(*p),
        // Buttons and scroll use a reliable ordered stream. A newer, lossy
        // movement packet must not cancel an already queued click.
        Action::Button(0..=2, _, p) | Action::Wheel(_, p) | Action::Scroll(_, _, p)
            if !p.relative =>
        {
            Some(*p)
        }
        _ => None,
    }
}

// System events are needed for native menu tracking and IME composition.
struct VirtualInput {
    display: u32,
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
    click: Option<(Instant, u8, CGPoint, i64)>,
    pointer: Option<CGPoint>,
    key_owner: Option<(i32, u64)>,
    last_move: u64,
}

fn virtual_point(pos: Position, screen: Display) -> Option<CGPoint> {
    if pos.relative || screen.w <= 0 || screen.h <= 0 {
        return None;
    }
    let (x, y) = pos.pixel(screen);
    Some(CGPoint::new(x.into(), y.into()))
}

impl VirtualInput {
    fn new(display: u32) -> Self {
        Self {
            display,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            click: None,
            pointer: None,
            key_owner: None,
            last_move: 0,
        }
    }

    // The CoreGraphics source stays on the calling thread, never across await.
    fn with_input(&mut self, apply: impl FnOnce(&mut Input)) {
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
            return;
        };
        let mut input = Input {
            source,
            keys: std::mem::take(&mut self.keys),
            buttons: std::mem::take(&mut self.buttons),
            pointer: PointerTrack::default(),
            click: self.click.take(),
        };
        apply(&mut input);
        self.keys = std::mem::take(&mut input.keys);
        self.buttons = std::mem::take(&mut input.buttons);
        self.click = input.click.take();
    }

    fn screen(&self) -> Option<Display> {
        if !unsafe { gd_virtual_input_screen(self.display) } {
            return None;
        }
        let b = core_graphics::display::CGDisplay::new(self.display).bounds();
        Some(Display {
            index: self.display,
            x: b.origin.x as _,
            y: b.origin.y as _,
            w: b.size.width as _,
            h: b.size.height as _,
        })
    }

    fn release_keys(&mut self) {
        let owner = self.key_owner.take();
        let keys = std::mem::take(&mut self.keys);
        if let Some((pid, started)) = owner
            && started != 0
            && unsafe { uh_app_process_start(pid) } == started
            && unsafe { CGPreflightPostEventAccess() }
            && let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private)
        {
            for vk in keys {
                if let Some(key) = app_key(vk)
                    && let Ok(event) = CGEvent::new_keyboard_event(source.clone(), key, false)
                {
                    event.set_integer_value_field(
                        EventField::EVENT_SOURCE_USER_DATA,
                        crate::privacy_screen::REMOTE_INPUT_TAG as i64,
                    );
                    event.post_to_pid(pid);
                }
            }
        }
    }

    fn release(&mut self) {
        self.release_keys();
        let buttons = std::mem::take(&mut self.buttons);
        if let (Some(p), Some(s)) = (self.pointer, self.screen())
            && p.x >= f64::from(s.x)
            && p.y >= f64::from(s.y)
            && p.x < f64::from(s.x + s.w)
            && p.y < f64::from(s.y + s.h)
        {
            self.with_input(|input| {
                for b in buttons {
                    let _ = input.mouse(p, b, Some(false));
                }
            });
        }
        self.click = None;
    }

    fn apply(&mut self, action: Action) {
        let Some(screen) = self.screen() else {
            self.release();
            return;
        };
        if let Action::Key(vk, down) = action {
            if app_key(vk).is_none() {
                return;
            }
            let pid = unsafe { gd_virtual_key_target(self.display) };
            let started = if pid > 0 {
                unsafe { uh_app_process_start(pid) }
            } else {
                0
            };
            let owner = (pid, started);
            if self.key_owner != Some(owner) {
                self.release_keys();
            }
            if started == 0 || (!down && !self.keys.contains(&vk)) {
                return;
            }
            self.key_owner = Some(owner);
            self.with_input(|input| {
                let _ = input.key(vk, down);
            });
            return;
        }
        let Some(position) = hit_action(&action, self.last_move) else {
            return;
        };
        let Some(at) = virtual_point(position, screen) else {
            return;
        };
        self.last_move = self.last_move.max(position.seq);
        self.pointer = Some(at);
        match action {
            Action::Move(_) => {
                let button = self.buttons.iter().copied().min().unwrap_or(255);
                self.with_input(|input| {
                    let _ = input.mouse(at, button, None);
                });
            }
            Action::Button(button, down, _) if self.buttons.contains(&button) != down => {
                self.with_input(|input| {
                    let _ = input.mouse(at, button, Some(down));
                });
            }
            Action::Wheel(dy, _) | Action::Scroll(_, dy, _) => {
                let dx = if let Action::Scroll(dx, _, _) = action {
                    dx
                } else {
                    0
                };
                unsafe {
                    gd_virtual_scroll(
                        self.display,
                        at.x,
                        at.y,
                        dx.clamp(-1200, 1200),
                        dy.clamp(-1200, 1200),
                        crate::privacy_screen::REMOTE_INPUT_TAG as i64,
                    )
                };
            }
            _ => {}
        }
    }
}

// Legacy single-window mode keeps its original PID/window checks.
pub(in crate::video) struct WindowInput {
    id: u32,
    pid: i32,
    started: u64,
    size: [u32; 2],
    display: u32,
    virtual_input: Option<VirtualInput>,
    keys: HashSet<u16>,
    buttons: [Option<Press>; 3],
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
            display: 0,
            virtual_input: None,
            keys: HashSet::new(),
            buttons: [None, None, None],
            pointer: [0.; 2],
            last_click: None,
            last_seq: 0,
        }
    }

    pub(in crate::video) fn set_display(&mut self, display: u32) {
        self.display = display;
        self.virtual_input = (display != 0).then(|| VirtualInput::new(display));
    }

    pub(in crate::video) fn focus_bounds(&self)->impl std::future::Future<Output=Option<[u16;4]>>+Send+'static {
        let (pid,started,id,display)=(self.pid,self.started,self.id,self.display);
        async move {
            super::super::focus_follow::bounded(move||super::super::focus_follow::mac(pid,started,id,display)).await
        }
    }

    pub(in crate::video) fn text_focused(&self) -> bool {
        if self.display != 0 {
            return unsafe {
                gd_virtual_key_target(self.display) == self.pid
                    && gd_text_focused(self.pid, self.started)
            };
        }
        self.resolve(None, true, 0).is_some() && unsafe { gd_text_focused(self.pid, self.started) }
    }

    fn resolve(
        &self,
        at: Option<Position>,
        keyboard: bool,
        click_mode: u8,
    ) -> Option<([f64; 2], Option<ClickTarget>)> {
        let mut target = std::ptr::null();
        let mut point = [0.; 2];
        let p = at.unwrap_or_default();
        if p.relative || self.id == 0 {
            return None;
        }
        let matched = unsafe {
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
                click_mode,
                &mut target,
            )
        };
        let click = (!target.is_null()).then(|| ClickTarget(target));
        matched.then_some((point, click))
    }

    pub(in crate::video) fn foreground(&self) -> bool {
        if self.display != 0 {
            return self
                .virtual_input
                .as_ref()
                .and_then(VirtualInput::screen)
                .is_some();
        }
        self.resolve(None, false, 0).is_some()
    }

    pub(in crate::video) fn held(&self) -> bool {
        !self.keys.is_empty()
            || self.buttons.iter().any(Option::is_some)
            || self
                .virtual_input
                .as_ref()
                .is_some_and(|v| !v.keys.is_empty() || !v.buttons.is_empty())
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
        if let Some(virtual_input) = &mut self.virtual_input {
            virtual_input.release();
        }
        let keys = std::mem::take(&mut self.keys);
        let buttons = std::mem::take(&mut self.buttons);
        self.last_click = None;
        if (keys.is_empty() && buttons.iter().all(Option::is_none))
            || !unsafe { CGPreflightPostEventAccess() }
        {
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
            for (b, press) in buttons.into_iter().enumerate() {
                if matches!(press, Some(Press::Native)) {
                    self.mouse(self.pointer, b as u8, Some(false), source.clone());
                }
            }
        }
    }

    pub(in crate::video) fn apply(&mut self, action: Action) {
        if self.display != 0 {
            match action {
                Action::Release => self.release(),
                Action::AppText(text)
                    if protocol::app_window::valid_app_text(&text) && self.text_focused() =>
                {
                    self.release();
                    let text: Vec<_> = text.encode_utf16().collect();
                    unsafe {
                        uh_app_input_text(
                            self.pid,
                            self.started,
                            text.as_ptr(),
                            text.len(),
                            crate::privacy_screen::REMOTE_INPUT_TAG as i64,
                        )
                    };
                }
                _ => {
                    if let Some(input) = &mut self.virtual_input {
                        input.apply(action);
                    }
                }
            }
            return;
        }
        let pos = match &action {
            Action::Release => {
                self.release();
                return;
            }
            Action::Key(k, _) if app_key(*k).is_some() => None,
            Action::AppText(text) if protocol::app_window::valid_app_text(text) => None,
            _ => match hit_action(&action, self.last_seq) {
                Some(p) => Some(p),
                None => return,
            },
        };
        let click_mode = match action {
            Action::Button(b @ 0..=1, true, _) => b + 1,
            Action::Button(b @ 0..=1, false, _)
                if matches!(
                    self.buttons[b as usize],
                    Some(Press::Accessibility { moved: false, .. })
                ) =>
            {
                b + 1
            }
            _ => 0,
        };
        let Some((at, click)) = self.resolve(
            pos,
            matches!(action, Action::Key(..) | Action::AppText(_)),
            click_mode,
        ) else {
            self.release();
            return;
        };
        if let Action::AppText(text) = action {
            self.release();
            let text: Vec<_> = text.encode_utf16().collect();
            if self.resolve(None, true, 0).is_some() {
                unsafe {
                    uh_app_input_text(
                        self.pid,
                        self.started,
                        text.as_ptr(),
                        text.len(),
                        crate::privacy_screen::REMOTE_INPUT_TAG as i64,
                    )
                };
            }
            return;
        }
        if let Some(pos) = pos {
            self.pointer = at;
            self.last_seq = self.last_seq.max(pos.seq);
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
                    if down && !self.keys.insert(vk) {
                        e.set_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT, 1);
                    }
                    self.post(e);
                }
            }
            Action::Move(_) => {
                let mut native = None;
                let mut accessibility = false;
                for (b, press) in self.buttons.iter_mut().enumerate() {
                    match press {
                        Some(Press::Native) => {
                            native.get_or_insert(b as u8);
                        }
                        Some(Press::Accessibility { origin, moved, .. }) => {
                            *moved |=
                                (origin[0] - at[0]).abs() > 5. || (origin[1] - at[1]).abs() > 5.;
                            accessibility = true;
                        }
                        None => {}
                    }
                }
                if let Some(b) = native.or((!accessibility).then_some(255)) {
                    self.mouse(at, b, None, source);
                }
            }
            Action::Button(b, down, _) => {
                let idx = b as usize;
                if down {
                    if self.buttons[idx].is_some() {
                        return;
                    }
                    if let Some(target) = click {
                        self.buttons[idx] = Some(Press::Accessibility {
                            target,
                            origin: at,
                            moved: false,
                        });
                        return;
                    }
                    self.buttons[idx] = Some(Press::Native);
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
                    self.mouse(at, b, Some(true), source);
                } else {
                    match self.buttons[idx].take() {
                        Some(Press::Native) => self.mouse(at, b, Some(false), source),
                        Some(Press::Accessibility {
                            target,
                            origin,
                            moved: false,
                        }) if (origin[0] - at[0]).abs() <= 5.
                            && (origin[1] - at[1]).abs() <= 5. =>
                        {
                            if let Some(released) = click {
                                unsafe {
                                    uh_app_input_click_activate(
                                        self.pid,
                                        self.started,
                                        target.0,
                                        released.0,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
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

#[test]
fn single_window_newer_move_does_not_discard_reliable_click() {
    let point = Position {
        seq: 4,
        ..Default::default()
    };
    assert!(hit_action(&Action::Move(point), 5).is_none());
    assert_eq!(
        hit_action(&Action::Button(0, true, point), 5).unwrap().seq,
        4
    );
    assert_eq!(
        hit_action(&Action::Button(0, false, point), 5).unwrap().seq,
        4
    );
    assert!(
        hit_action(
            &Action::Button(
                0,
                true,
                Position {
                    relative: true,
                    ..point
                }
            ),
            5
        )
        .is_none()
    );
}

#[test]
fn virtual_input_maps_whole_screen_with_offset_and_rejects_relative_input() {
    let screen = Display {
        index: 7,
        x: -480,
        y: 120,
        w: 480,
        h: 896,
    };
    let top_left = virtual_point(Position::default(), screen).unwrap();
    assert_eq!((top_left.x, top_left.y), (-480., 120.));
    let p = Position {
        x: u16::MAX,
        y: u16::MAX,
        ..Position::default()
    };
    let bottom_right = virtual_point(p, screen).unwrap();
    assert_eq!((bottom_right.x, bottom_right.y), (-1., 1015.));
    assert!(
        virtual_point(
            Position {
                relative: true,
                ..p
            },
            screen
        )
        .is_none()
    );
}
