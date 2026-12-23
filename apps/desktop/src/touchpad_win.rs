//! Native Windows precision touchpad input. Mouse wheel events aren't rewritten.
use eframe::egui::{self, Event};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    UI::Input::KeyboardAndMouse::GetFocus,
};

unsafe extern "C" {
    fn gdesk_paste_take(hwnd: HWND, allowed: bool, commands: *mut u8, capacity: u32) -> u32;
    #[cfg(test)]
    fn gdesk_paste_chord(key: u32, ctrl: bool, shift: bool, alt: bool, win: bool) -> bool;
    fn gdesk_touchpad_take(
        hwnd: HWND,
        area: *const RECT,
        allowed: bool,
        zoom: *mut f32,
        x: *mut f32,
        y: *mut f32,
    ) -> bool;
}

pub fn paste(allowed: bool) -> (u32,[u8;16]) {
    let hwnd = unsafe { GetFocus() };
    let mut commands = [0;16];
    if hwnd.is_null() { return (0,commands); }
    let state = unsafe { gdesk_paste_take(hwnd, allowed, commands.as_mut_ptr(), commands.len() as u32) };
    (state,commands)
}

pub fn events(ui: &egui::Ui, rect: egui::Rect, focus: bool, allowed: bool) -> [Option<Event>; 2] {
    if !focus {
        // WM_KILLFOCUS clears pending input for each native window.
        return [None, None];
    }
    let hwnd = unsafe { GetFocus() };
    if hwnd.is_null() {
        return [None, None];
    }
    let ppp = ui.pixels_per_point();
    let rect = rect.intersect(ui.clip_rect());
    let px = |v: f32| (v * ppp).round() as i32;
    let area = RECT {
        left: px(rect.left()),
        top: px(rect.top()),
        right: px(rect.right()),
        bottom: px(rect.bottom()),
    };
    let (mut zoom, mut x, mut y) = (1., 0., 0.);
    let ready = unsafe { gdesk_touchpad_take(hwnd, &area, allowed, &mut zoom, &mut x, &mut y) };
    if !ready {
        return [None, None];
    }
    translate(zoom, x, y, ppp)
}

fn translate(zoom: f32, x: f32, y: f32, ppp: f32) -> [Option<Event>; 2] {
    [
        (zoom.is_finite() && zoom > 0. && zoom != 1.).then_some(Event::Zoom(zoom)),
        (x.is_finite() && y.is_finite() && (x != 0. || y != 0.)).then_some(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(x, y) / ppp,
            modifiers: egui::Modifiers::NONE,
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_paste_intercepts_only_plain_clipboard_chords() {
        let chord = |key, ctrl, shift, alt, win| unsafe { gdesk_paste_chord(key, ctrl, shift, alt, win) };
        assert!(chord(86, true, false, false, false));
        assert!(chord(45, false, true, false, false));
        assert!(!chord(86, false, false, false, false));
        assert!(!chord(86, true, true, false, false));
        assert!(!chord(86, true, false, true, false));
        assert!(!chord(86, true, false, false, true));
        assert!(!chord(67, true, false, false, false));
        assert!(!chord(45, true, true, false, false));
    }

    #[test]
    fn native_scale_and_scroll_are_distinct_and_dpi_correct() {
        let [zoom, scroll] = translate(1.1, 0., 0., 1.25);
        assert!(matches!(zoom, Some(Event::Zoom(1.1))));
        assert!(scroll.is_none());

        let [zoom, scroll] = translate(1., -10., 20., 1.25);
        assert!(zoom.is_none());
        assert!(matches!(scroll, Some(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta, modifiers, ..
        }) if delta == egui::vec2(-8., 16.) && modifiers == egui::Modifiers::NONE));
        assert!(translate(f32::NAN, 0., 0., 1.).iter().all(Option::is_none));
    }
}
