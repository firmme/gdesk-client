//! Client-owned remote/tool window chrome. Never forwards clicks to a peer.
//! The root window keeps its own close-to-tray policy; Close below targets only
//! the current child viewport (including the active-port "hide" policy).
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Rect, ResizeDirection as Dir, Sense, Stroke,
    ViewportBuilder, ViewportCommand as Cmd,
};

pub(super) const HEIGHT: f32 = 30.;
const EDGE: f32 = 5.;

pub(super) fn builder(builder: ViewportBuilder) -> ViewportBuilder {
    if cfg!(target_os = "macos") {
        // Keep native traffic lights, Spaces/fullscreen and native resize, but
        // draw content behind a transparent titlebar instead of a second title.
        builder
            .with_decorations(true)
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
            .with_movable_by_background(false)
    } else {
        builder.with_decorations(false).with_resizable(true)
    }
}

/// Borderless desktop viewers own their controls in the floating toolbar.
pub(super) fn viewer_builder(builder: ViewportBuilder, framed: bool) -> ViewportBuilder {
    if framed {
        return builder.with_decorations(true).with_resizable(true);
    }
    if cfg!(target_os = "macos") {
        // Retain AppKit's resizable, miniaturizable window style. Hide its
        // native title and buttons while the floating bar supplies them.
        builder
            .with_decorations(true)
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
            .with_titlebar_buttons_shown(false)
            .with_movable_by_background(false)
            .with_resizable(true)
    } else {
        builder.with_decorations(false).with_resizable(true)
    }
}

/// The video fills the client area; only the outer 5 points serve as a
/// Windows resize handle. Mac keeps native AppKit edge resizing.
pub(super) fn viewer_edges(ctx: &egui::Context, framed: bool, remote_drag: bool) -> bool {
    if !cfg!(windows) || framed || remote_drag {
        return false;
    }
    let (pos, pressed) = ctx.input(|i| {
        let v = i.viewport();
        if v.fullscreen == Some(true) || v.maximized == Some(true) {
            (None, false)
        } else {
            (i.pointer.hover_pos(), i.pointer.primary_pressed())
        }
    });
    let Some(dir) = pos.and_then(|pos| edge(ctx.viewport_rect(), pos)) else {
        return false;
    };
    ctx.set_cursor_icon(edge_cursor(dir));
    if pressed {
        ctx.send_viewport_cmd(Cmd::BeginResize(dir));
    }
    true
}

fn edge(rect: Rect, pos: egui::Pos2) -> Option<Dir> {
    if !rect.contains(pos) {
        return None;
    }
    let x = if pos.x < rect.left() + EDGE {
        -1
    } else if pos.x > rect.right() - EDGE {
        1
    } else {
        0
    };
    let y = if pos.y < rect.top() + EDGE {
        -1
    } else if pos.y > rect.bottom() - EDGE {
        1
    } else {
        0
    };
    match (x, y) {
        (-1, -1) => Some(Dir::NorthWest),
        (1, -1) => Some(Dir::NorthEast),
        (-1, 1) => Some(Dir::SouthWest),
        (1, 1) => Some(Dir::SouthEast),
        (-1, 0) => Some(Dir::West),
        (1, 0) => Some(Dir::East),
        (0, -1) => Some(Dir::North),
        (0, 1) => Some(Dir::South),
        _ => None,
    }
}

fn edge_cursor(dir: Dir) -> CursorIcon {
    match dir {
        Dir::East | Dir::West => CursorIcon::ResizeHorizontal,
        Dir::North | Dir::South => CursorIcon::ResizeVertical,
        Dir::NorthWest | Dir::SouthEast => CursorIcon::ResizeNwSe,
        _ => CursorIcon::ResizeNeSw,
    }
}

/// Returns true while the local frame owns the pointer. A genuine remote
/// drag crossing the frame keeps ownership until its button goes up.
pub(super) fn header(ctx: &egui::Context, title: &str, remote_drag: bool) -> bool {
    let (full, maximized, pos, pressed) = ctx.input(|i| {
        (
            i.viewport().fullscreen == Some(true),
            i.viewport().maximized == Some(true),
            i.pointer.hover_pos(),
            i.pointer.primary_pressed(),
        )
    });
    if full {
        return false;
    }
    let frame = ctx.viewport_rect();
    let direction = if cfg!(windows) && !maximized && !remote_drag {
        pos.and_then(|p| edge(frame, p))
    } else {
        None
    };
    let visuals = ctx.style().visuals.clone();
    let fill = if visuals.dark_mode {
        Color32::from_rgb(36, 40, 48)
    } else {
        Color32::from_rgb(241, 244, 249)
    };
    let ink = visuals.text_color();
    let row = egui::TopBottomPanel::top("local-session-caption")
        .exact_height(HEIGHT)
        .frame(egui::Frame::NONE.fill(fill))
        .show(ctx, |ui| {
            let r = ui.max_rect();
            let left = if cfg!(target_os = "macos") { 82. } else { 9. };
            let right = if cfg!(target_os = "macos") {
                10.
            } else {
                3. * 36. + EDGE
            };
            let drag = Rect::from_min_max(
                r.min + egui::vec2(left, 3.),
                r.right_bottom() - egui::vec2(right, 0.),
            );
            if drag.is_positive() {
                let resp = ui.interact(drag, ui.id().with("drag"), Sense::click_and_drag());
                // Clip long titles; never let the title cover the window buttons.
                ui.painter().with_clip_rect(drag).text(
                    drag.left_center(),
                    Align2::LEFT_CENTER,
                    title,
                    FontId::proportional(13.),
                    ink,
                );
                if resp.double_clicked() {
                    ctx.send_viewport_cmd(Cmd::Maximized(!maximized));
                } else if resp.drag_started() && direction.is_none() {
                    ctx.send_viewport_cmd(Cmd::StartDrag);
                }
            }
            if !cfg!(target_os = "macos") {
                for (index, label) in ["关闭窗口", "最大化 / 还原", "最小化"].iter().enumerate()
                {
                    let end = r.right() - EDGE - index as f32 * 36.;
                    let rect = Rect::from_min_max(
                        egui::pos2(end - 36., r.top() + 3.),
                        egui::pos2(end, r.bottom()),
                    );
                    let b = ui.interact(rect, ui.id().with(("caption", index)), Sense::click());
                    b.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, *label)
                    });
                    let fg = if b.hovered() && index == 0 {
                        Color32::WHITE
                    } else {
                        ink
                    };
                    if b.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            3.,
                            if index == 0 {
                                super::theme::DANGER
                            } else {
                                visuals.widgets.hovered.bg_fill
                            },
                        );
                    }
                    let s = Stroke::new(1.25_f32, fg);
                    let icon = Rect::from_center_size(rect.center(), egui::vec2(10., 10.));
                    match index {
                        0 => {
                            ui.painter()
                                .line_segment([icon.left_top(), icon.right_bottom()], s);
                            ui.painter()
                                .line_segment([icon.left_bottom(), icon.right_top()], s);
                        }
                        1 => {
                            ui.painter()
                                .rect_stroke(icon, 0., s, egui::StrokeKind::Inside);
                        }
                        _ => {
                            ui.painter()
                                .line_segment([icon.left_center(), icon.right_center()], s);
                        }
                    }
                    if b.on_hover_text(*label).clicked() {
                        ctx.send_viewport_cmd(match index {
                            0 => Cmd::Close,
                            1 => Cmd::Maximized(!maximized),
                            _ => Cmd::Minimized(true),
                        });
                    }
                }
            }
        });
    if let Some(dir) = direction {
        ctx.set_cursor_icon(edge_cursor(dir));
        if pressed {
            ctx.send_viewport_cmd(Cmd::BeginResize(dir));
        }
    }
    !remote_drag && (direction.is_some() || pos.is_some_and(|p| row.response.rect.contains(p)))
}

#[test]
fn resizes_only_five_point_window_edges_and_corners() {
    let r = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 600.));
    assert_eq!(edge(r, egui::pos2(2., 1.)), Some(Dir::NorthWest));
    assert_eq!(edge(r, egui::pos2(799., 598.)), Some(Dir::SouthEast));
    assert_eq!(edge(r, egui::pos2(790., 300.)), None);
    assert_eq!(edge(r, egui::pos2(-1., 100.)), None);
}
