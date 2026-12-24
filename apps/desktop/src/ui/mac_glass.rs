//! Main viewport chrome only. Remote pixels must never be styled or blurred.
use super::egui::{self, Color32, CornerRadius, Stroke};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::{c_uint, c_void},
    sync::Arc,
};

unsafe extern "C" {
    fn gd_install_main_material(view: *mut c_void);
    fn gd_main_material_flags() -> c_uint;
    fn gd_main_titlebar_clearance(left: *mut f32, right: *mut f32);
}
pub(super) fn install(cc: &eframe::CreationContext<'_>) {
    if let Ok(h) = cc.window_handle()
        && let RawWindowHandle::AppKit(h) = h.as_raw()
    {
        // The borrowed main-window view is live on AppKit's thread during creation.
        unsafe {
            gd_install_main_material(h.ns_view.as_ptr());
        }
    }
}

pub(super) fn flags(ctx: &egui::Context) -> u32 {
    // Atomic snapshot, no AppKit polling in a paint loop.
    let bits = unsafe { gd_main_material_flags() };
    if bits & 8 == 0 && ctx.system_theme() == Some(egui::Theme::Dark) {
        2
    } else {
        bits
    }
}
pub(super) struct HomeStyle(egui::Context, Arc<egui::Style>);
impl Drop for HomeStyle {
    fn drop(&mut self) {
        self.0.set_style(self.1.clone());
    }
}

/// Scope accessibility-aware styling to the local application. A remote screen,
/// terminal, or file window keeps its existing style and hit geometry.
pub(super) fn enter(ctx: &egui::Context) -> HomeStyle {
    let flags = flags(ctx);
    let dark = flags & 2 != 0;
    let contrast = flags & 4 != 0;
    let previous = ctx.style();
    let key = egui::Id::new(("mac-home-appearance", flags));
    let style = ctx
        .data_mut(|data| data.get_temp::<Arc<egui::Style>>(key))
        .unwrap_or_else(|| {
            let mut style = (*previous).clone();
            let mut v = if dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            };
            let col = |l, d| if dark { d } else { l };
            let rgb = Color32::from_rgb;
            let ink = col(rgb(28, 35, 48), rgb(241, 244, 251));
            let muted = col(rgb(78, 90, 107), rgb(180, 193, 212));
            let edge = if contrast {
                col(rgb(81, 95, 116), rgb(195, 206, 222))
            } else {
                col(rgb(183, 195, 211), rgb(91, 105, 124))
            };
            v.widgets.noninteractive.fg_stroke.color = ink;
            v.widgets.noninteractive.bg_stroke = Stroke::new(1., edge);
            v.weak_text_color = Some(muted);
            v.hyperlink_color = col(rgb(0, 83, 164), rgb(143, 198, 255));
            for (w, fill) in [
                (
                    &mut v.widgets.inactive,
                    col(rgb(236, 240, 246), rgb(52, 63, 78)),
                ),
                (
                    &mut v.widgets.hovered,
                    col(rgb(216, 231, 249), rgb(65, 86, 109)),
                ),
                (
                    &mut v.widgets.active,
                    col(rgb(196, 220, 247), rgb(67, 97, 130)),
                ),
            ] {
                w.weak_bg_fill = fill;
                w.bg_fill = fill;
                w.bg_stroke = Stroke::new(1., edge);
                w.fg_stroke.color = ink;
                w.corner_radius = CornerRadius::same(11);
                w.expansion = 0.;
            }
            v.selection.bg_fill = col(rgb(203, 225, 251), rgb(50, 76, 111));
            v.selection.stroke = Stroke::new(1., ink);
            v.window_fill = col(rgb(248, 250, 253), rgb(38, 44, 55));
            v.panel_fill = col(rgb(245, 247, 251), rgb(29, 35, 44));
            v.window_corner_radius = CornerRadius::same(14);
            v.popup_shadow.blur = 10;
            style.visuals = v;
            style.spacing.item_spacing = egui::vec2(10., 10.);
            style.spacing.button_padding = egui::vec2(12., 7.);
            for category in [egui::TextStyle::Body, egui::TextStyle::Button] {
                style
                    .text_styles
                    .insert(category, egui::FontId::proportional(14.));
            }
            let style = Arc::new(style);
            ctx.data_mut(|data| data.insert_temp(key, style.clone()));
            style
        });
    ctx.set_style(style);
    HomeStyle(ctx.clone(), previous)
}

// A static mesh gives the device header a softly layered surface without
// animating, sampling the display, or blurring any application content.
pub(super) fn device_cover(p: &egui::Painter, r: egui::Rect, tint: u8) {
    use egui::{pos2, vec2};
    if r.width() < 4. || r.height() < 4. {
        return;
    }
    let radius = 17_f32.min(r.width() * 0.5).min(r.height() * 0.5);
    const COLUMNS: usize = 65;
    let waves = std::sync::OnceLock::get_or_init(&WAVES, || {
        std::array::from_fn(|i| {
            // Extra samples near the capsule corners, without adding more vertices.
            let angle = i as f32 / (COLUMNS - 1) as f32 * std::f32::consts::PI;
            let t = (1.0 - angle.cos()) * 0.5;
            (
                t,
                0.79 - 0.35 * t + 0.11 * (t * 5.4 + 0.3).sin(),
                0.86 - 0.25 * t + 0.10 * (t * 6.8 - 1.8).sin(),
            )
        })
    });
    static WAVES: std::sync::OnceLock<[(f32, f32, f32); COLUMNS]> = std::sync::OnceLock::new();
    let mut mesh = egui::Mesh::default();
    mesh.reserve_vertices(COLUMNS * 6);
    mesh.reserve_triangles((COLUMNS - 1) * 6);
    for (i, &(t, a, b)) in waves.iter().enumerate() {
        let d = (r.width() * t.min(1. - t)).min(radius);
        let cut = radius
            - (radius * radius - (radius - d) * (radius - d))
                .max(0.)
                .sqrt();
        let x = r.left() + r.width() * t;
        let shade = (42. * t) as u8;
        let base = Color32::from_rgb(25 + shade / 3, 48 + tint / 2 + shade, 80 + tint + shade / 2);
        let teal = Color32::from_rgb(45 + shade / 2, 97 + tint / 2 + shade, 135 + shade);
        let glow = Color32::from_rgb(67 + shade, 108 + tint / 2 + shade, 146 + shade);
        let bottom = Color32::from_rgb(28 + shade / 3, 51 + tint / 2 + shade, 86 + shade);
        let y1 = (r.height() * a.min(b)).clamp(cut, r.height() - cut);
        let y2 = (r.height() * a.max(b)).clamp(y1, r.height() - cut);
        for (y, c) in [
            (cut, base),
            (y1, base),
            (y1, glow),
            (y2, teal),
            (y2, teal),
            (r.height() - cut, bottom),
        ] {
            mesh.colored_vertex(pos2(x, r.top() + y), c);
        }
        if i != 0 {
            let ix = (6 * i) as u32;
            for k in [0, 2, 4] {
                let j = ix + k;
                mesh.add_triangle(j - 6, j - 5, j);
                mesh.add_triangle(j, j - 5, j + 1);
            }
        }
    }
    p.add(mesh);
    let plate = egui::Rect::from_min_size(r.min + vec2(14., 19.), vec2(147., 32.));
    p.rect(
        plate,
        16.,
        Color32::from_white_alpha(20),
        Stroke::new(1., Color32::from_white_alpha(57)),
        egui::StrokeKind::Inside,
    );
}

pub(super) fn titlebar_clearance(ctx: &egui::Context) -> [f32; 2] {
    let mut left = 0.;
    let mut right = 0.;
    unsafe {
        gd_main_titlebar_clearance(&mut left, &mut right);
    }
    // AppKit uses points. egui logical points include the optional UI zoom.
    let zoom = ctx.zoom_factor().max(0.1);
    [left / zoom, right / zoom]
}
