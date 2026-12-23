//! Shared desktop UI design tokens and reusable alert/button helpers.
use eframe::egui::{self, Color32, RichText, Stroke};

pub const PRIMARY: Color32 = Color32::from_rgb(14, 100, 201);
pub const SUCCESS: Color32 = Color32::from_rgb(13, 126, 87);
pub const WARNING: Color32 = Color32::from_rgb(160, 86, 0);
pub const DANGER: Color32 = Color32::from_rgb(185, 38, 48);

pub const DANGER_BG: Color32 = Color32::from_rgb(255, 236, 236);
pub const DANGER_BORDER: Color32 = Color32::from_rgb(209, 67, 67);
pub const DANGER_TEXT: Color32 = Color32::from_rgb(160, 28, 28);

pub const WARN_BG: Color32 = Color32::from_rgb(255, 244, 229);
pub const WARN_BORDER: Color32 = Color32::from_rgb(214, 145, 44);
pub const WARN_TEXT: Color32 = Color32::from_rgb(143, 86, 0);

pub const SURFACE_SUBTLE: Color32 = Color32::from_rgb(246, 249, 253);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(218, 226, 237);

pub fn stroke(width: f32, color: Color32) -> Stroke {
    Stroke::new(width, color)
}

pub fn error_banner(ui: &mut egui::Ui, message: &str) {
    egui::Frame::new()
        .fill(DANGER_BG)
        .stroke(stroke(1.0, DANGER_BORDER))
        .corner_radius(6.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.colored_label(DANGER_TEXT, message);
        });
}

pub fn warn_banner(ui: &mut egui::Ui, message: &str) {
    egui::Frame::new()
        .fill(WARN_BG)
        .stroke(stroke(1.0, WARN_BORDER))
        .corner_radius(6.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.colored_label(WARN_TEXT, message);
        });
}

pub fn primary_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(PRIMARY)
}

pub fn danger_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(DANGER)
}
