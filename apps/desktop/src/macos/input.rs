use super::*;
use core_graphics::{
    event::{
        CGEvent, CGEventFlags as Flags, CGEventTapLocation, CGEventType as Event,
        CGMouseButton as Button, EventField, ScrollEventUnit,
    },
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::CGPoint,
};
use std::sync::atomic::{AtomicU64, Ordering};

unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn gd_desktop_input_text(text: *const u16, len: usize, tag: i64) -> bool;
}

// The existing wire format uses Windows virtual keys. macOS key codes
// identify physical positions on an ANSI keyboard.
fn keycode(vk: u16) -> Option<u16> {
    Some(match vk {
        65..=90 => [
            0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7,
            16, 6,
        ][(vk - 65) as usize],
        48..=57 => [29, 18, 19, 20, 21, 23, 22, 26, 28, 25][(vk - 48) as usize],
        112..=131 => [
            122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80,
            90,
        ][(vk - 112) as usize],
        8 => 51,
        9 => 48,
        13 => 36,
        16 => 56,
        17 => 59,
        18 => 58,
        27 => 53,
        32 => 49,
        33 => 116,
        34 => 121,
        35 => 119,
        36 => 115,
        37 => 123,
        38 => 126,
        39 => 124,
        40 => 125,
        46 => 117,
        91 => 55,
        107 => 69, // numeric keypad plus
        186 => 41,
        187 => 24,
        188 => 43,
        189 => 27,
        190 => 47,
        191 => 44,
        192 => 50,
        219 => 33,
        220 => 42,
        221 => 30,
        222 => 39,
        _ => return None,
    })
}

struct Input {
    source: CGEventSource,
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
    pointer: PointerTrack,
    click: Option<(Instant, u8, CGPoint, i64)>,
}
impl Input {
    fn post(&self, e: CGEvent) {
        let mut flags = Flags::empty();
        for (key, flag) in [
            (16, Flags::CGEventFlagShift),
            (17, Flags::CGEventFlagControl),
            (18, Flags::CGEventFlagAlternate),
            (91, Flags::CGEventFlagCommand),
        ] {
            if self.keys.contains(&key) {
                flags |= flag;
            }
        }
        e.set_flags(flags);
        e.set_integer_value_field(
            EventField::EVENT_SOURCE_USER_DATA,
            crate::privacy_screen::REMOTE_INPUT_TAG as i64,
        );
        e.post(CGEventTapLocation::HID);
    }
    fn key(&mut self, vk: u16, down: bool) -> Result<(), ()> {
        let event = CGEvent::new_keyboard_event(self.source.clone(), keycode(vk).ok_or(())?, down)?;
        if down {
            if !self.keys.insert(vk) {
                event.set_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT, 1);
            }
        } else {
            self.keys.remove(&vk);
        }
        self.post(event);
        Ok(())
    }
    fn location(&self) -> Result<CGPoint, ()> {
        Ok(CGEvent::new(self.source.clone())?.location())
    }
    fn mouse(&mut self, at: CGPoint, b: u8, down: Option<bool>) -> Result<(), ()> {
        let button = match b {
            0 => Button::Left,
            1 => Button::Right,
            _ => Button::Center,
        };
        let kind = match (b, down) {
            (0, Some(true)) => Event::LeftMouseDown,
            (0, Some(false)) => Event::LeftMouseUp,
            (1, Some(true)) => Event::RightMouseDown,
            (1, Some(false)) => Event::RightMouseUp,
            (_, Some(true)) => Event::OtherMouseDown,
            (_, Some(false)) => Event::OtherMouseUp,
            (0, None) => Event::LeftMouseDragged,
            (1, None) => Event::RightMouseDragged,
            (2..=4, None) => Event::OtherMouseDragged,
            _ => Event::MouseMoved,
        };
        let event = CGEvent::new_mouse_event(self.source.clone(), kind, at, button)?;
        if b < 5 {
            event.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, b.into());
        }
        if let Some(pressed) = down {
            if pressed {
                self.buttons.insert(b);
                let count = match self.click {
                    Some((t, old, p, n))
                        if old == b
                            && t.elapsed() < Duration::from_millis(450)
                            && (at.x - p.x).abs() < 4.
                            && (at.y - p.y).abs() < 4. =>
                    {
                        n + 1
                    }
                    _ => 1,
                };
                self.click = Some((Instant::now(), b, at, count));
            } else {
                self.buttons.remove(&b);
            }
            event.set_integer_value_field(
                EventField::MOUSE_EVENT_CLICK_STATE,
                self.click.map_or(1, |x| x.3),
            );
        }
        self.post(event);
        Ok(())
    }
    fn release(&mut self) {
        for vk in self.keys.clone() {
            let _ = self.key(vk, false);
        }
        if let Ok(at) = self.location() {
            for b in self.buttons.clone() {
                let _ = self.mouse(at, b, Some(false));
            }
        }
        self.click = None;
    }
    fn apply(&mut self, cmd: InputCmd) -> Result<(), ()> {
        match cmd {
            InputCmd::PointerMode { seq, relative } => self.pointer.reset(seq, relative),
            InputCmd::CtrlAltDel(result) => {
                // Compatibility with older controllers.
                self.release();
                let sent = [18, 91, 27].into_iter().try_for_each(|vk| self.key(vk, true));
                self.release();
                let _ = result.send(sent.is_ok());
                sent?;
            }
            InputCmd::Action(Action::Release) => self.release(),
            InputCmd::Action(Action::Key(vk, down)) => self.key(vk, down)?,
            InputCmd::Action(Action::AppText(text)) if protocol::app_window::valid_app_text(&text) => {
                let units: Vec<_> = text.encode_utf16().collect();
                if !unsafe {
                    gd_desktop_input_text(units.as_ptr(), units.len(), crate::privacy_screen::REMOTE_INPUT_TAG as i64)
                } {
                    return Err(());
                }
            }
            InputCmd::Move { pos, screen }
            | InputCmd::Button { pos, screen, .. }
            | InputCmd::Wheel { pos, screen, .. } => {
                let delta = self.pointer.advance(pos);
                let at = if pos.relative {
                    let mut at = self.location()?;
                    let (x, y) = delta.unwrap_or_default();
                    at.x += x as f64;
                    at.y += y as f64;
                    at
                } else {
                    let (x, y) = pos.pixel(screen);
                    CGPoint::new(x.into(), y.into())
                };
                if delta.is_some() {
                    let b = self.buttons.iter().copied().min().unwrap_or(255);
                    self.mouse(at, b, None)?;
                }
                match cmd {
                    InputCmd::Button {
                        action: Action::Button(b @ 0..=4, down, _),
                        ..
                    } => self.mouse(at, b, Some(down))?,
                    InputCmd::Wheel {
                        delta,
                        horizontal,
                        pixels,
                        ..
                    } => self.post(CGEvent::new_scroll_event(
                        self.source.clone(),
                        if pixels {
                            ScrollEventUnit::PIXEL
                        } else {
                            ScrollEventUnit::LINE
                        },
                        if horizontal { 2 } else { 1 },
                        if horizontal {
                            0
                        } else if pixels {
                            delta
                        } else {
                            delta / 120
                        },
                        if horizontal { delta } else { 0 },
                        0,
                    )?),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        self.release();
    }
}

impl InputWorker {
    pub(in crate::video) fn spawn() -> (Self, watch::Receiver<bool>, watch::Receiver<CursorShape>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let epoch = Arc::new(AtomicU64::new(0));
        let active = epoch.clone();
        let (blocked_tx, blocked) = watch::channel(false);
        let (cursor_tx, cursor) = watch::channel(CursorShape::Default);
        let handle = std::thread::spawn(move || {
            let mut cursor_sample = super::cursor::Sampler::new();
            let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
                blocked_tx.send_replace(true);
                return;
            };
            let mut input = Input {
                source,
                keys: HashSet::new(),
                buttons: HashSet::new(),
                pointer: PointerTrack::default(),
                click: None,
            };
            for (generation, cmd) in input_commands(rx) {
                if matches!(cmd, InputCmd::PollCursor) {
                    if let Some(shape) = cursor_sample.poll() {
                        cursor_tx.send_if_modified(|current| {
                            if *current == shape { false } else { *current = shape; true }
                        });
                    }
                    continue;
                }
                if generation != active.load(Ordering::Acquire)
                    && !matches!(cmd, InputCmd::PointerMode { .. })
                {
                    continue;
                }
                let denied = !unsafe { CGPreflightPostEventAccess() } || input.apply(cmd).is_err();
                blocked_tx.send_if_modified(|state| {
                    let changed = *state != denied;
                    *state = denied;
                    changed
                });
            }
        });
        (
            Self {
                tx: Some(tx),
                epoch,
                handle: Some(handle),
            },
            blocked,
            cursor,
        )
    }
}

#[test]
fn ansi_key_positions() {
    assert_eq!(keycode(b'A' as u16), Some(0));
    assert_eq!(keycode(b'Z' as u16), Some(6));
    assert_eq!(keycode(13), Some(36));
    assert_eq!(keycode(17), Some(59));
    assert_eq!(keycode(91), Some(55));
    assert_eq!(keycode(186), Some(41));
    assert_eq!(keycode(107), Some(69));
    assert_eq!(keycode(0xffff), None);
}

#[path = "window_input.rs"]
mod scoped;
pub(in crate::video) use scoped::WindowInput;
