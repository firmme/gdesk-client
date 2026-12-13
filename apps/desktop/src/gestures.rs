use crate::tools::{Action, Position};
use eframe::egui::{self, Pos2, TouchId, TouchPhase, Vec2};

#[derive(Default)]
pub struct Scroll {
    remainder: Vec2,
}
impl Scroll {
    pub fn convert(
        &mut self,
        unit: egui::MouseWheelUnit,
        delta: Vec2,
        enhanced: bool,
        mac: bool,
        pos: Position,
    ) -> Option<Action> {
        if unit != egui::MouseWheelUnit::Point {
            return (delta.y != 0.).then_some(Action::Wheel((delta.y.signum() * 120.) as i32, pos));
        }
        // 40 logical points per Windows detent. Windows HWHEEL is positive right.
        self.remainder += if mac {
            delta
        } else {
            egui::vec2(-delta.x, delta.y) * 3.
        };
        if !enhanced {
            self.remainder.x = 0.;
            let ticks = (self.remainder.y / 120.).trunc();
            self.remainder.y -= ticks * 120.;
            return (ticks != 0.).then_some(Action::Wheel((ticks * 120.) as _, pos));
        }
        let x = self.remainder.x.trunc();
        let y = self.remainder.y.trunc();
        self.remainder -= egui::vec2(x, y);
        (x != 0. || y != 0.).then_some(Action::Scroll(x as _, y as _, pos))
    }
}

pub struct Finger {
    id: TouchId,
    origin: Pos2,
    start: f64,
    dragging: bool,
}
impl Finger {
    pub fn start(id: TouchId, origin: Pos2, start: f64) -> Self {
        Self {
            id,
            origin,
            start,
            dragging: false,
        }
    }
    pub fn update(
        &mut self,
        id: TouchId,
        pos: Pos2,
        phase: TouchPhase,
        time: f64,
        mut emit: impl FnMut(Pos2, Option<(u8, bool)>),
    ) -> bool {
        if self.id != id {
            return false;
        }
        if phase != TouchPhase::Cancel && !self.dragging && self.origin.distance(pos) > 7. {
            self.dragging = true;
            emit(self.origin, Some((0, true)));
        }
        match phase {
            TouchPhase::Move if self.dragging => emit(pos, None),
            TouchPhase::End | TouchPhase::Cancel => {
                if self.dragging {
                    emit(pos, Some((0, false)));
                } else if phase == TouchPhase::End {
                    let button = u8::from(time - self.start >= 0.55);
                    emit(self.origin, Some((button, true)));
                    emit(self.origin, Some((button, false)));
                }
                return true;
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{MouseWheelUnit::*, pos2, vec2};
    #[test]
    fn fractional_scroll_and_legacy_wheel() {
        let mut scroll = Scroll::default();
        let p = Position::default();
        assert!(
            scroll
                .convert(Point, vec2(-0.5, 0.75), true, true, p)
                .is_none()
        );
        assert!(matches!(
            scroll.convert(Point, vec2(-0.5, 1.25), true, true, p),
            Some(Action::Scroll(-1, 2, _))
        ));
        assert!(matches!(
            scroll.convert(Point, vec2(2., -10.), true, false, p),
            Some(Action::Scroll(-6, -30, _))
        ));
        assert!(matches!(
            scroll.convert(Line, vec2(0., -4.), true, true, p),
            Some(Action::Wheel(-120, _))
        ));
        assert!(
            scroll
                .convert(Point, vec2(0., 20.), false, false, p)
                .is_none()
        );
        assert!(matches!(
            scroll.convert(Point, vec2(0., 20.), false, false, p),
            Some(Action::Wheel(120, _))
        ));
    }
    #[test]
    fn touch_tap_long_press_and_cancel_drag() {
        let id = TouchId(1);
        let origin = pos2(4., 4.);
        for (duration, button) in [(0.1, 0), (0.6, 1)] {
            let mut finger = Finger::start(id, origin, 0.);
            let mut events = vec![];
            assert!(finger.update(id, origin, TouchPhase::End, duration, |_, e| events.push(e)));
            assert_eq!(events, [Some((button, true)), Some((button, false))]);
        }
        let mut finger = Finger::start(id, origin, 0.);
        let mut events = vec![];
        let mut emit = |_, e| events.push(e);
        assert!(!finger.update(TouchId(2), origin, TouchPhase::End, 0.1, &mut emit));
        assert!(!finger.update(id, pos2(40., 4.), TouchPhase::Move, 0.2, &mut emit));
        assert!(finger.update(id, origin, TouchPhase::Cancel, 0.3, &mut emit));
        assert_eq!(events, [Some((0, true)), None, Some((0, false))]);
    }
    #[test]
    fn zoom_keeps_cursor_anchor_and_clamps() {
        let mut crop = crate::renderer::Crop::default();
        let anchor = vec2(0.25, 0.75);
        crop.pinch(anchor, 2.);
        assert_eq!(crop.map(anchor), anchor);
        assert_eq!(crop.map(Vec2::ZERO), anchor / 2.);
        crop.pinch(anchor, 0.1);
        assert_eq!(crop.map(anchor), anchor);
        assert_eq!(crop.scale(), 1.);
    }
}
