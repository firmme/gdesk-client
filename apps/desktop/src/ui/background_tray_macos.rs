use super::background_common;
use crate::Shared;
use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::c_void;

struct Context {
    model: Shared,
    egui: egui::Context,
}

unsafe extern "C" {
    fn gdesk_menu_new(
        ns_view: *mut c_void,
        context: *const c_void,
        status: extern "C" fn(*const c_void, *mut u8, usize),
        quit: extern "C" fn(*const c_void),
    ) -> *mut c_void;
    fn gdesk_menu_enable(menu: *mut c_void, enable: bool) -> bool;
    fn gdesk_menu_prepare_hide(menu: *mut c_void) -> bool;
    fn gdesk_menu_drop(menu: *mut c_void);
}

// Native menu actions are invoked on the AppKit main thread. The Cocoa item is detached
// before the Rust context is dropped. No screen recording or accessibility permission is used.
extern "C" fn status(context: *const c_void, buf: *mut u8, len: usize) {
    if len == 0 || buf.is_null() {
        return;
    }
    let ctx = unsafe { &*context.cast::<Context>() };
    let text = background_common::status(&ctx.model);
    let count = text.len().min(len - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf, count);
        *buf.add(count) = 0;
    }
}

extern "C" fn quit(context: *const c_void) {
    let ctx = &unsafe { &*context.cast::<Context>() }.egui;
    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

pub(super) struct Background {
    menu: *mut c_void,
    _context: Box<Context>,
    enabled: bool,
    autostart: bool,
}

impl Background {
    pub(super) fn new(cc: &eframe::CreationContext<'_>, model: Shared) -> Self {
        let context = Box::new(Context {
            model,
            egui: cc.egui_ctx.clone(),
        });
        let menu = cc
            .window_handle()
            .ok()
            .and_then(|h| match h.as_raw() {
                RawWindowHandle::AppKit(h) => Some(unsafe {
                    gdesk_menu_new(
                        h.ns_view.as_ptr(),
                        (&*context as *const Context).cast(),
                        status,
                        quit,
                    )
                }),
                _ => None,
            })
            .unwrap_or(std::ptr::null_mut());
        let enabled = background_common::enabled();
        let autostart = crate::autostart::enabled();
        if enabled && !menu.is_null() {
            unsafe {
                gdesk_menu_enable(menu, true);
            }
        }
        Self {
            menu,
            _context: context,
            enabled,
            autostart,
        }
    }

    pub(super) fn start_hidden(&mut self) -> bool {
        !self.menu.is_null() && unsafe { gdesk_menu_prepare_hide(self.menu) }
    }

    pub(super) fn keep_on_close(&mut self) -> bool {
        self.enabled && !self.menu.is_null() && unsafe { gdesk_menu_prepare_hide(self.menu) }
    }

    pub(super) fn settings(&mut self, ui: &mut egui::Ui) -> anyhow::Result<()> {
        let mut enabled = self.enabled;
        if ui
            .checkbox(&mut enabled, "关闭主窗口后保留在菜单栏")
            .changed()
        {
            background_common::save(enabled)?;
            self.enabled = enabled;
            if !self.menu.is_null() {
                unsafe {
                    gdesk_menu_enable(self.menu, enabled);
                }
            }
        }
        ui.weak("点击菜单栏中的 GDesk 可以重新打开主窗口或退出客户端。");
        background_common::autostart_settings(ui, &mut self.autostart)?;
        Ok(())
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if !self.menu.is_null() {
            unsafe {
                gdesk_menu_drop(self.menu);
            }
        }
    }
}
