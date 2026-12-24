//! Semantic surfaces of the device manager; do not use these for remote imagery.
use Color32 as C;
use eframe::egui::{self, Color32};

#[derive(Copy, Clone, Debug)]
pub(super) enum Surface {
    Toolbar,
    Rail,
    Canvas,
    SettingsCanvas,
    Card,
    Hairline,
    Emblem,
    Tile,
    Hover,
    Selected,
    PositiveTint,
}
impl Surface {
    pub(super) fn get(self, _ctx: &egui::Context) -> C {
        #[cfg(target_os = "macos")]
        {
            let flags = super::super::mac_glass::flags(_ctx);
            self.mac(flags & 2 != 0, flags & 1 != 0, flags & 4 != 0)
        }
        #[cfg(not(target_os = "macos"))]
        {
            match self {
                Self::Toolbar | Self::Canvas | Self::Card | Self::Tile => C::WHITE,
                Self::Rail => C::from_rgb(243, 244, 246),
                Self::SettingsCanvas => C::from_rgb(246, 248, 252),
                Self::Hairline => C::from_rgb(222, 231, 242),
                Self::Emblem => C::from_rgb(231, 242, 255),
                Self::Hover => C::from_rgb(233, 239, 247),
                Self::Selected => C::from_rgb(219, 235, 255),
                Self::PositiveTint => C::from_rgb(228, 245, 236),
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn mac(self, dark: bool, material: bool, contrast: bool) -> C {
        let rgb = C::from_rgb;
        let col = |l, d| if dark { d } else { l };
        let shell = |light: [u8; 3], shade: [u8; 3], alpha| {
            let [r, g, b] = if dark { shade } else { light };
            C::from_rgba_unmultiplied(r, g, b, if material && !contrast { alpha } else { 255 })
        };
        match self {
            Self::Toolbar => shell([245, 248, 252], [32, 39, 50], 198),
            Self::Rail => shell([227, 236, 246], [30, 39, 52], 202),
            Self::Canvas | Self::SettingsCanvas => col(rgb(246, 248, 251), rgb(27, 32, 40)),
            Self::Card => col(C::WHITE, rgb(38, 45, 56)),
            Self::Hairline => {
                if contrast {
                    col(rgb(80, 93, 114), rgb(185, 199, 216))
                } else {
                    col(rgb(194, 206, 220), rgb(78, 90, 108))
                }
            }
            Self::Emblem => col(rgb(226, 239, 253), rgb(50, 70, 94)),
            Self::Tile => shell([254, 255, 255], [54, 65, 80], 190),
            Self::Hover => col(rgb(227, 238, 249), rgb(57, 72, 90)),
            Self::Selected => col(rgb(204, 226, 251), rgb(49, 78, 109)),
            Self::PositiveTint => col(rgb(225, 243, 233), rgb(41, 71, 57)),
        }
    }
}

pub(super) fn ink(ui: &egui::Ui) -> C {
    if cfg!(target_os = "macos") {
        ui.visuals().text_color()
    } else {
        super::INK
    }
}
pub(super) fn accent(ui: &egui::Ui) -> C {
    if cfg!(target_os = "macos") {
        ui.visuals().hyperlink_color
    } else {
        super::BLUE
    }
}
pub(super) fn positive(ui: &egui::Ui) -> C {
    if cfg!(target_os = "macos") && ui.visuals().dark_mode {
        C::from_rgb(131, 221, 176)
    } else {
        super::GREEN
    }
}
pub(super) fn negative(ui: &egui::Ui) -> C {
    if cfg!(target_os = "macos") && ui.visuals().dark_mode {
        C::from_rgb(255, 162, 164)
    } else {
        C::DARK_RED
    }
}
pub(super) fn muted(ui: &egui::Ui) -> C {
    if cfg!(target_os = "macos") {
        ui.visuals().weak_text_color()
    } else {
        C::GRAY
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    fn luminance(c: C) -> f32 {
        let linear = |value: u8| {
            let s = f32::from(value) / 255.;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
    }
    #[test]
    fn reduced_transparency_and_increase_contrast_have_solid_surfaces() {
        for surface in [Surface::Toolbar, Surface::Rail, Surface::Tile] {
            for dark in [false, true] {
                assert_eq!(surface.mac(dark, false, false).a(), 255);
                assert_eq!(surface.mac(dark, true, true).a(), 255);
                assert!(surface.mac(dark, true, false).a() < 255);
            }
        }
        for dark in [false, true] {
            for surface in [Surface::Canvas, Surface::SettingsCanvas, Surface::Card] {
                assert_eq!(surface.mac(dark, true, false).a(), 255);
            }
        }
    }
    #[test]
    fn regular_and_secondary_text_are_legible_in_both_appearances() {
        for dark in [false, true] {
            for text in if dark {
                [C::from_rgb(241, 244, 251), C::from_rgb(180, 193, 212)]
            } else {
                [C::from_rgb(28, 35, 48), C::from_rgb(78, 90, 107)]
            } {
                for surface in [
                    Surface::Canvas,
                    Surface::SettingsCanvas,
                    Surface::Card,
                    Surface::Rail,
                    Surface::Tile,
                    Surface::Selected,
                ] {
                    let bg = luminance(surface.mac(dark, false, false));
                    let fg = luminance(text);
                    assert!(
                        (bg.max(fg) + 0.05) / (bg.min(fg) + 0.05) >= 4.5,
                        "{surface:?}, dark={dark}, text={text:?}"
                    );
                }
            }
        }
    }
}
