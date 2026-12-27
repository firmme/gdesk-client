//! Local viewer aspect constraint. The remote display and encoder remain untouched.
use eframe::egui::{self, Vec2};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0x47444100);
const MIN: Vec2 = Vec2::new(360., 240.);

#[derive(Default)]
pub(super) struct AspectLock {
    enabled: bool,
    initial: bool,
    token: usize,
    native: Option<usize>,
    ratio: f32,
    observed: Option<Vec2>,
    last_request: Option<(Vec2, Instant)>,
}
impl AspectLock {
    pub fn enabled(&self) -> bool { self.enabled }
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled { return; }
        self.enabled = enabled;
        self.initial = enabled;
        self.observed = None;
        self.last_request = None;
        if !enabled { self.clear_native(); }
    }
    fn clear_native(&mut self) {
        if let Some(window) = self.native.take() { native::clear(window, self.token); }
    }
    pub fn sync(&mut self, ctx: &egui::Context, content: Vec2) {
        if !self.enabled { return; }
        let (normal, focused, title, monitor, inner)=ctx.input(|i|{
            let v=i.viewport();
            (v.fullscreen!=Some(true)&&v.maximized!=Some(true)&&v.minimized!=Some(true),
             v.focused.unwrap_or(i.focused),v.title.clone(),v.monitor_size,v.inner_rect.map(|r|r.size()))
        });
        if !normal {
            self.clear_native();
            self.initial=true;
            self.observed=None;
            self.last_request=None;
            return;
        }
        let current=inner.unwrap_or(ctx.viewport_rect().size());
        if !valid(content) || !valid(current) { return; }
        let ratio=content.x/content.y;
        if !ratio.is_finite() || ratio<=0. { return; }
        let limit=monitor.filter(|m|valid(*m)).map(|m|m*Vec2::new(0.98,0.94)).unwrap_or(Vec2::splat(8192.));
        let Some((min_width,max_width))=width_bounds(ratio, MIN, limit) else {
            // A pathological portrait/ultrawide stream may not fit the available
            // work area at the minimum window size. Keep the normal fit instead.
            self.clear_native();return;
        };
        let changed=(ratio-self.ratio).abs()>0.002;
        if changed { self.initial=true;self.ratio=ratio;self.last_request=None; }
        if self.token==0 {self.token=NEXT.fetch_add(1,Ordering::Relaxed);}
        if let Some(window)=self.native {
            if changed && !native::update(window,self.token,ratio) { self.clear_native(); }
        }
        if self.native.is_none() && focused && let Some(title)=title.as_deref() {
            self.native=native::attach(title,self.token,ratio,current,ctx.pixels_per_point());
        }
        if self.initial {
            // Shrink the *existing* window to the displayed content, not to
            // encoder dimensions or some hard-coded 1080p size.
            let width=content.x.clamp(min_width,max_width);
            let target=Vec2::new(width,width/ratio);
            self.initial=false;
            self.resize(ctx,current,target);
        } else if self.native.is_none() {
            // Fallback for window systems that deny native locking. Only
            // correct an observed size change; never issue repeated resize
            // commands for an unchanged native rectangle.
            if self.observed.is_none_or(|old|(old-current).length()>1.0) {
                if let Some(target)=constrain(current,self.observed.unwrap_or(current),ratio,MIN,limit) {
                    self.resize(ctx,current,target);
                }
            }
        }
        self.observed=Some(current);
    }
    fn resize(&mut self,ctx:&egui::Context,current:Vec2,target:Vec2){
        if (current-target).length()<1.5 {return;}
        let now=Instant::now();
        if self.last_request.is_some_and(|(old,t)|(old-target).length()<1.5 && now.duration_since(t)<Duration::from_millis(200)){return;}
        self.last_request=Some((target,now));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
    }
}
impl Drop for AspectLock { fn drop(&mut self){self.clear_native();} }

fn valid(s:Vec2)->bool {s.x.is_finite()&&s.y.is_finite()&&s.x>0.&&s.y>0.}
fn width_bounds(ratio:f32,min:Vec2,max:Vec2)->Option<(f32,f32)>{
    let lo=min.x.max(min.y*ratio);
    let hi=max.x.min(max.y*ratio);
    (ratio.is_finite()&&ratio>0.&&lo<=hi).then_some((lo,hi))
}
fn constrain(current:Vec2,previous:Vec2,ratio:f32,min:Vec2,max:Vec2)->Option<Vec2>{
    let (lo,hi)=width_bounds(ratio,min,max)?;
    if !valid(current)||!valid(previous){return None;}
    let delta=(current-previous).abs()/previous;
    let width=if delta.y>delta.x{current.y*ratio}else{current.x};
    let width=width.clamp(lo,hi);
    Some(Vec2::new(width,width/ratio))
}

#[cfg(windows)]
mod native {
    use super::*;
    use windows_sys::Win32::{
        Foundation::{HWND,LPARAM,LRESULT,RECT,WPARAM},
        System::Threading::GetCurrentProcessId,
        UI::{HiDpi::GetDpiForWindow,Shell::{DefSubclassProc,GetWindowSubclass,RemoveWindowSubclass,SetWindowSubclass},
            WindowsAndMessaging::*},
    };
    fn encoded(ratio:f32)->usize{(ratio*1_000_000.).round().max(1.) as usize}
    pub fn attach(title:&str,token:usize,ratio:f32,points:Vec2,ppp:f32)->Option<usize>{
        unsafe{
            let hwnd=GetForegroundWindow();
            if hwnd.is_null(){return None;}
            let mut pid=0;
            if GetWindowThreadProcessId(hwnd,&mut pid)==0 || pid!=GetCurrentProcessId(){return None;}
            let mut text=[0u16;1024];let n=GetWindowTextW(hwnd,text.as_mut_ptr(),text.len() as i32);
            if n<=0 || String::from_utf16_lossy(&text[..n as usize])!=title{return None;}
            let mut rect:RECT=std::mem::zeroed();
            if GetClientRect(hwnd,&mut rect)==0 || (rect.right as f32-points.x*ppp).abs()>8.
                || (rect.bottom as f32-points.y*ppp).abs()>8.{return None;}
            (SetWindowSubclass(hwnd,Some(sizing),token,encoded(ratio))!=0).then_some(hwnd as usize)
        }
    }
    pub fn update(window:usize,token:usize,ratio:f32)->bool{
        unsafe{
            let hwnd=window as HWND;
            let mut old=0;
            GetWindowSubclass(hwnd,Some(sizing),token,&mut old)!=0 &&
                SetWindowSubclass(hwnd,Some(sizing),token,encoded(ratio))!=0
        }
    }
    pub fn clear(window:usize,token:usize){unsafe{RemoveWindowSubclass(window as HWND,Some(sizing),token);}}
    #[test]
    fn native_sizing_constrains_real_hwnd_and_removes_cleanly(){
        unsafe{
            use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
            let hwnd=CreateWindowExW(0,windows_sys::core::w!("STATIC"),windows_sys::core::w!("GDesk aspect test"),
                WS_OVERLAPPEDWINDOW,0,0,900,600,std::ptr::null_mut(),std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),std::ptr::null());
            assert!(!hwnd.is_null());
            let token=NEXT.fetch_add(1,Ordering::Relaxed);
            assert_ne!(SetWindowSubclass(hwnd,Some(sizing),token,encoded(16./9.)),0);
            let mut old:RECT=std::mem::zeroed();let mut client=old;
            assert_ne!(GetWindowRect(hwnd,&mut old),0);assert_ne!(GetClientRect(hwnd,&mut client),0);
            let dx=(old.right-old.left)-(client.right-client.left);
            let dy=(old.bottom-old.top)-(client.bottom-client.top);
            for edge in [WMSZ_RIGHT,WMSZ_BOTTOM,WMSZ_TOPLEFT]{
                let mut r=old;r.right+=160;r.bottom+=80;
                assert_eq!(SendMessageW(hwnd,WM_SIZING,edge as usize,&mut r as *mut RECT as isize),1);
                let w=(r.right-r.left-dx) as f32;let h=(r.bottom-r.top-dy) as f32;
                assert!((w/h-16./9.).abs()<0.01);
                if edge==WMSZ_TOPLEFT{assert_eq!(r.right,old.right+160);assert_eq!(r.bottom,old.bottom+80);}
            }
            clear(hwnd as usize,token);
            assert!(!update(hwnd as usize,token,1.));
            DestroyWindow(hwnd);
        }
    }
    unsafe extern "system" fn sizing(hwnd:HWND,msg:u32,edge:WPARAM,param:LPARAM,token:usize,data:usize)->LRESULT{
        if msg==WM_NCDESTROY{
            unsafe{RemoveWindowSubclass(hwnd,Some(sizing),token);}
        } else if msg==WM_SIZING && param!=0 && data!=0 {
            let rect=unsafe{&mut *(param as *mut RECT)};
            let mut old:RECT=unsafe{std::mem::zeroed()};let mut client=old;
            if unsafe{GetWindowRect(hwnd,&mut old)!=0 && GetClientRect(hwnd,&mut client)!=0}{
                let chrome=Vec2::new(((old.right-old.left)-(client.right-client.left)).max(0) as f32,
                    ((old.bottom-old.top)-(client.bottom-client.top)).max(0) as f32);
                let proposed=Vec2::new((rect.right-rect.left) as f32,(rect.bottom-rect.top) as f32)-chrome;
                let previous=Vec2::new((client.right-client.left) as f32,(client.bottom-client.top) as f32);
                let scale=(unsafe{GetDpiForWindow(hwnd)} as f32/96.).max(1.);
                let ratio=data as f32/1_000_000.;
                let min=MIN*scale;
                let width=match edge as u32{
                    WMSZ_LEFT|WMSZ_RIGHT=>proposed.x,
                    WMSZ_TOP|WMSZ_BOTTOM=>proposed.y*ratio,
                    _=>constrain(proposed,previous,ratio,min,Vec2::splat(32768.)).map(|s|s.x).unwrap_or(proposed.x),
                }.max(min.x.max(min.y*ratio));
                let w=(width+chrome.x).round() as i32;let h=(width/ratio+chrome.y).round() as i32;
                if matches!(edge as u32,WMSZ_LEFT|WMSZ_TOPLEFT|WMSZ_BOTTOMLEFT){rect.left=rect.right-w;}else{rect.right=rect.left+w;}
                if matches!(edge as u32,WMSZ_TOP|WMSZ_TOPLEFT|WMSZ_TOPRIGHT){rect.top=rect.bottom-h;}else{rect.bottom=rect.top+h;}
                return 1;
            }
        }
        unsafe{DefSubclassProc(hwnd,msg,edge,param)}
    }
}
#[cfg(target_os="macos")]
mod native{
    use super::*;
    unsafe extern "C"{
        fn gd_set_viewer_aspect(token:usize,title:*const std::ffi::c_char,width:f64,height:f64,aspect:f64)->bool;
        fn gd_clear_viewer_aspect(token:usize);
    }
    pub fn attach(title:&str,token:usize,ratio:f32,points:Vec2,_ppp:f32)->Option<usize>{
        let title=std::ffi::CString::new(title).ok()?;
        unsafe{gd_set_viewer_aspect(token,title.as_ptr(),points.x as f64,points.y as f64,ratio as f64)}.then_some(token)
    }
    pub fn update(_window:usize,token:usize,ratio:f32)->bool{
        unsafe{gd_set_viewer_aspect(token,std::ptr::null(),0.,0.,ratio as f64)}
    }
    pub fn clear(_window:usize,token:usize){unsafe{gd_clear_viewer_aspect(token)}}
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn aspect_lock_follows_horizontal_and_vertical_resize(){
        let old=Vec2::new(800.,450.);
        let max=Vec2::new(1900.,1000.);
        assert_eq!(constrain(Vec2::new(960.,450.),old,16./9.,MIN,max),Some(Vec2::new(960.,540.)));
        assert_eq!(constrain(Vec2::new(800.,540.),old,16./9.,MIN,max),Some(Vec2::new(960.,540.)));
        let portrait=constrain(Vec2::new(200.,900.),Vec2::new(400.,800.),0.5,MIN,max).unwrap();
        assert_eq!(portrait.x/portrait.y,0.5);
        assert!(portrait.x>=MIN.x&&portrait.y<=max.y);
        assert!(width_bounds(20.,MIN,max).is_none());
    }
}
