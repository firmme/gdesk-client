use super::*;
use std::{ffi::c_void, sync::mpsc};
type Queue = mpsc::SyncSender<(Instant, Vec<f32>, u32)>;
unsafe extern "C" {
    fn gd_audio_tap_supported() -> bool;
    fn gd_audio_tap_start(ctx: *mut c_void, both: bool) -> *mut c_void;
    fn gd_audio_tap_stop(tap: *mut c_void);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn gd_audio_tap_pcm(ctx:*mut c_void, left:*const f32, right:*const f32, frames:usize, rate:f64) {
    if ctx.is_null() || left.is_null() || frames==0 || frames>32768 || !rate.is_finite() || !(8000.0..=192000.0).contains(&rate) {return;}
    let queue=unsafe{&*(ctx.cast::<Queue>())};
    let pcm=if right.is_null() {unsafe{std::slice::from_raw_parts(left,frames*2)}.to_vec()}else{
        let l=unsafe{std::slice::from_raw_parts(left,frames)};
        let r=unsafe{std::slice::from_raw_parts(right,frames)};
        l.iter().zip(r).flat_map(|(&a,&b)|[a,b]).collect()
    };
    let _=queue.try_send((Instant::now(),pcm,rate.round() as u32));
}
pub(super) fn supported()->bool {unsafe{gd_audio_tap_supported()}}
pub(super) fn run(conn:Connection,both:bool,stop:mpsc::Receiver<()>) {
    let Ok(mut sender)=Sender::new(conn.clone()) else{return};
    let (tx,rx)=mpsc::sync_channel::<(Instant, Vec<f32>, u32)>(4);
    let context=Box::new(tx);
    let tap=unsafe{gd_audio_tap_start((&*context as *const Queue).cast_mut().cast(),both)};
    if tap.is_null(){eprintln!("GDesk: system audio tap unavailable (macOS 14.2+ and system audio capture permission required)");return}
    struct Tap(*mut c_void);
    impl Drop for Tap{fn drop(&mut self){unsafe{gd_audio_tap_stop(self.0)}}}
    let _tap=Tap(tap);
    let mut converted=Vec::new();
    while conn.close_reason().is_none() && matches!(stop.try_recv(),Err(mpsc::TryRecvError::Empty)) {
        if let Ok((captured,pcm,rate))=rx.recv_timeout(Duration::from_millis(50)){
            if !capture_chunk_is_fresh(captured,Instant::now()){sender.used=0;continue}
            convert_to_48k_stereo(&pcm,rate,2,&mut converted);
            sender.push(&converted);
        }
    }
}
