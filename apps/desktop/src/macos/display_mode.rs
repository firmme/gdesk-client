//! macOS exposes scaling and resolution together as modes. Only choose
//! a mode matching both backing pixels and logical desktop geometry.
unsafe extern "C" {
    fn gd_mode(
        display: u32,
        w: u32,
        h: u32,
        scale: u32,
        original: *mut i32,
        applied: *mut i32,
    ) -> bool;
}
#[derive(Default)]
pub(super) struct Session {
    requested: Option<(u32, [u32; 3])>,
    restore: Option<(u32, i32, i32)>,
}
impl Session {
    fn restore(&mut self) {
        if let Some((id, mut old, mut applied)) = self.restore.take() {
            unsafe {
                gd_mode(id, 0, 0, 0, &mut old, &mut applied);
            }
        }
    }
    pub(super) fn update(&mut self, id: u32, target: Option<[u32; 3]>) {
        let requested = target.map(|t| (id, t));
        if self.requested == requested {
            return;
        }
        self.restore();
        self.requested = requested;
        let Some([w, h, pct]) = target else { return };
        let (mut old, mut applied) = (0, 0);
        if w > 0 && unsafe { gd_mode(id, w, h, pct, &mut old, &mut applied) } {
            self.restore = Some((id, old, applied));
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.restore();
    }
}
