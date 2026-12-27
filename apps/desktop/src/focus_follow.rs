// Only normalized focus geometry crosses the authenticated control stream.
// Never retrieve text, selected contents, or an accessibility tree.
use super::Display;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Reply {
    pub id: u64,
    pub epoch: u64,
    pub rect: Option<[u16; 4]>,
}

// Poll in the session's select loop: accessibility must never stall input.
#[derive(Default)]
pub(super) struct Probe {
    pending: Option<std::pin::Pin<Box<dyn std::future::Future<Output=Reply>+Send>>>,
}
impl Probe {
    pub fn start(&mut self,id:u64,epoch:u64,task:impl std::future::Future<Output=Option<[u16;4]>>+Send+'static) {
        if self.pending.is_none() {
            self.pending=Some(Box::pin(async move {
                let start=std::time::Instant::now();
                let rect=task.await;
                if std::env::var_os("GDESK_FOCUS_TRACE").is_some(){eprintln!("focus probe epoch={epoch} rect={rect:?} ms={}",start.elapsed().as_millis());}
                Reply{id,epoch,rect}
            }));
        }
    }
    pub async fn next(&mut self)->Reply {
        let reply=match self.pending.as_mut(){Some(task)=>task.await,None=>std::future::pending().await};
        self.pending=None;
        reply
    }
}

pub(super) fn normalize(field:[f64;4], capture:[f64;4])->Option<[u16;4]> {
    let [x,y,w,h]=field;
    let [cx,cy,cw,ch]=capture;
    if !field.into_iter().chain(capture).all(f64::is_finite) || w<=0. || h<=0. || cw<=0. || ch<=0. { return None; }
    let l=x.max(cx); let t=y.max(cy);
    let r=(x+w).min(cx+cw); let b=(y+h).min(cy+ch);
    if r<=l || b<=t { return None; }
    let unit=|v:f64|(v.clamp(0.,1.)*65535.).round() as u16;
    let rect=[unit((l-cx)/cw),unit((t-cy)/ch),unit((r-cx)/cw),unit((b-cy)/ch)];
    (rect[2]>rect[0] && rect[3]>rect[1]).then_some(rect)
}

// Accessibility providers are third-party UI processes. Keep at most one
// probe in flight and bound its effect on the remote control loop.
pub(super) async fn bounded(f:impl FnOnce()->Option<[u16;4]>+Send+'static)->Option<[u16;4]> {
    static BUSY:AtomicBool=AtomicBool::new(false);
    if BUSY.swap(true,Ordering::AcqRel){return None}
    struct Guard;
    impl Drop for Guard {fn drop(&mut self){BUSY.store(false,Ordering::Release)}}
    let job=tokio::task::spawn_blocking(move||{let _guard=Guard;f()});
    tokio::time::timeout(std::time::Duration::from_millis(120),job).await.ok()?.ok()?
}

pub(super) async fn desktop(screen:Display)->Option<[u16;4]> {
    bounded(move||{
        #[cfg(windows)]
        { let field=crate::app_window_windows::input_focus_rect()?;
          normalize(field,[screen.x as f64,screen.y as f64,screen.w as f64,screen.h as f64]) }
        #[cfg(target_os="macos")]
        { mac(0,0,0,screen.index) }
        #[cfg(not(any(windows,target_os="macos")))]
        { let _=screen;None }
    }).await
}

#[cfg(target_os="macos")]
pub(super) fn mac(pid:i32,started:u64,window:u32,display:u32)->Option<[u16;4]> {
    unsafe extern "C" {fn gd_input_focus_rect(pid:i32,started:u64,window:u32,display:u32,rect:*mut f64)->bool;}
    let mut rect=[0.;8];
    let t=std::time::Instant::now();
    let ok=unsafe{gd_input_focus_rect(pid,started,window,display,rect.as_mut_ptr())};
    if std::env::var_os("GDESK_FOCUS_TRACE").is_some(){eprintln!("focus AX scoped={} ok={ok} ms={} geometry={rect:?}",pid!=0,t.elapsed().as_millis());}
    if !ok{return None}
    normalize(rect[..4].try_into().ok()?,rect[4..].try_into().ok()?)
}

#[cfg(test)]
mod tests{
 use super::*;
 // Interactive smoke test: focus a real editable field in an actual app
 // (e.g. Notepad, TextEdit, Chrome). Run explicitly within its user desktop.
 #[test]
 #[ignore="requires foreground editable control and platform accessibility permission"]
 fn real_foreground_input_geometry(){
  #[cfg(windows)]
  let r=crate::app_window_windows::input_focus_rect();
  #[cfg(target_os="macos")]
  let r={
   unsafe extern "C" {fn CGMainDisplayID()->u32;}
   mac(0,0,0,unsafe{CGMainDisplayID()}).map(|a|a.map(f64::from))
  };
  #[cfg(not(any(windows,target_os="macos")))]
  let r:Option<[f64;4]>=None;
  assert!(r.is_some(),"no editable foreground focus geometry returned");
  eprintln!("foreground editable geometry: {:?}",r.unwrap());
 }
 #[tokio::test] async fn probe_does_not_block_control_and_keeps_request(){
  let mut p=Probe::default();
  p.start(7,3,async {tokio::time::sleep(std::time::Duration::from_millis(30)).await;Some([1,2,3,4])});
  tokio::select! {
   _=p.next()=>panic!("probe completed before input"),
   _=tokio::time::sleep(std::time::Duration::from_millis(1))=>{}
  }
  let value=p.next().await;
  assert_eq!((value.id,value.epoch,value.rect),(7,3,Some([1,2,3,4])));
 }
 #[test] fn focus_geometry_clips_and_rejects_off_capture(){
  assert_eq!(normalize([110.,220.,20.,40.],[100.,200.,100.,100.]),Some([6554,13107,19661,39321]));
  assert_eq!(normalize([0.,0.,10.,10.],[100.,200.,100.,100.]),None);
  assert_eq!(normalize([-10.,5.,20.,10.],[0.,0.,100.,100.]),Some([0,3277,6554,9830]));
  assert_eq!(normalize([f64::NAN,0.,1.,1.],[0.,0.,1.,1.]),None);
 }
}
