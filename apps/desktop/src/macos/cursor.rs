use super::*;

unsafe extern "C" { fn gd_cursor_poll() -> i32; fn gd_cursor_latest() -> i32; }
fn decode_shape(value: i32) -> Option<CursorShape> {
    use CursorShape::*;
    Some(match value {
        0 => Default, 1 => Hidden, 2 => PointingHand, 3 => Text,
        4 => Wait, 5 => Crosshair, 6 => Progress, 7 => Help, 8 => NotAllowed,
        9 => Move, 10 => ResizeVertical, 11 => ResizeHorizontal,
        12 => ResizeNwSe, 13 => ResizeNeSw, _ => return None,
    })
}

/// Per active capture/input session; send only a changed known shape.
pub(in crate::video) struct Sampler { next: Instant, last: Option<CursorShape> }
impl Sampler {
    pub(in crate::video) fn new() -> Self { Self { next: Instant::now(), last: None } }
    pub(in crate::video) fn poll(&mut self) -> Option<CursorShape> {
        let now = Instant::now();
        if now >= self.next {
            self.next = now + Duration::from_millis(33);
            unsafe { gd_cursor_poll(); }
        }
        // Reading the latest result is just an atomic load. Deliver a newly
        // sampled shape on the next input tick, without waiting 33ms again.
        let value = unsafe { gd_cursor_latest() };
        let shape = if value == -1 && self.last.is_some() { CursorShape::Default } else { decode_shape(value)? };
        if self.last == Some(shape) { return None; }
        self.last = Some(shape);
        Some(shape)
    }
}

async fn available() -> bool {
    // A new app may not yet have processed its first main-queue probe. Bound
    // this wait; if AppKit returns nil, retain ScreenCaptureKit's cursor.
    for _ in 0..6 {
        let sample = unsafe { gd_cursor_poll() };
        if sample >= 0 { return true; }
        if sample == -1 { return false; }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Explicit raw always wins; old absolute-coordinate clients retain the
/// original SCK behaviour. New clients opt into local shape rendering.
fn native_required(mode: Settings, supported: bool) -> bool {
    mode.target_cursor || (mode.cursor_updates && !mode.relative_input
        && (!mode.independent_cursor || !supported))
}

pub(super) async fn desktop_mode(mut mode: Settings) -> Settings {
    let supported = if mode.independent_cursor && mode.cursor_updates && !mode.target_cursor && !mode.relative_input { available().await } else { false };
    mode.target_cursor = native_required(mode, supported);
    mode
}
pub(super) async fn app_mode(mut mode: Settings) -> Settings {
    if mode.independent_cursor && mode.cursor_updates && !mode.target_cursor && !available().await {
        mode.target_cursor=true;
    }
    mode
}

#[test]
fn named_cursor_shape_mapping_and_legacy_fallback() {
    assert_eq!(decode_shape(2),Some(CursorShape::PointingHand));
    assert_eq!(decode_shape(3),Some(CursorShape::Text));
    assert_eq!(decode_shape(12),Some(CursorShape::ResizeNwSe));
    assert_eq!(decode_shape(-1),None);
    let mode=Settings { relative_input:false, independent_cursor:true, ..Default::default() };
    assert!(!native_required(mode,true));
    assert!(native_required(mode,false));
    assert!(native_required(Settings {independent_cursor:false,..mode},true));
    let mut legacy=serde_json::to_value(mode).unwrap();legacy.as_object_mut().unwrap().remove("independent_cursor");
    assert!(!serde_json::from_value::<Settings>(legacy).unwrap().independent_cursor);
    assert!(native_required(Settings {target_cursor:true,..mode},true));
    assert!(!native_required(Settings {relative_input:true,..mode},false));
}
