//! Run in its own test invocation with GDESK_TEST_NATIVE_STOP=1. Creates an
//! unshown Windows desktop, never switches the user to it and never touches
//! a live session. Actual HWND/winit events drive the production viewer and
//! its actual cancellation oneshot; only the peer/frame are synthetic.
use super::*;
use anyhow::{Context as _, Result as AResult, ensure};
use eframe::egui;
use std::{
    ptr::null,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};
use windows_sys::Win32::{
    Foundation::*, System::StationsAndDesktops::*, UI::WindowsAndMessaging::*,
};
use winit::platform::windows::EventLoopBuilderExtWindows;

const COUNT: usize = 13;
const FRAMED_CASE: usize = 12;
#[derive(Default, Clone)]
struct Mark {
    epoch: usize,
    frames: usize,
    pos: Option<[i32; 2]>,
    min_pos: Option<[i32; 2]>,
    max_pos: Option<[i32; 2]>,
    dpi: f32,
    full: bool,
    maximized: bool,
    toolbar_visible: bool,
    focus: bool,
}
struct Sample {
    state: Shared,
    p: Panel,
    view: View,
    stop: tokio::sync::oneshot::Receiver<()>,
    id: String,
}
struct Fixture {
    // We exercise a real deferred child, as production GDesk does.
    child: Option<Arc<Mutex<Sample>>>,
    counter: Arc<AtomicUsize>,
    mark: Arc<Mutex<Mark>>,
    gpu: eframe::egui_wgpu::RenderState,
    deadline: Instant,
    res: Arc<Mutex<Option<String>>>,
}
fn title(i: usize) -> String {
    format!("GDesk QA overlay {} {i}", std::process::id())
}
impl eframe::App for Fixture {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let i = self.counter.load(Ordering::SeqCst);
        if self.res.lock().unwrap().is_some() || Instant::now() > self.deadline || i == COUNT {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let id = title(i);
        if self
            .child
            .as_ref()
            .is_none_or(|c| c.lock().unwrap().id != id)
        {
            let state: Shared = Default::default();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut p = Panel {
                kind: Some(Kind::Desktop),
                owner_desktop: true,
                ..Default::default()
            };
            p.video.started = Some(Instant::now());
            if i % 4 == 1 {
                p.switching = true;
            } // this branch skipped rendering the old Disconnect!
            if i % 4 == 2 {
                p.app_park_requested = true;
            }
            if i % 4 == 3 {
                p.app_window = true;
                p.app_window_title = Some(id.clone());
                p.app_window_interactive = true;
            }
            // Real WGPU video callback, not a painted image of a toolbar.
            p.frame = Some(crate::renderer::Frame {
                decoded_at: Instant::now(),
                size: [64, 64],
                source_size: None,
                data: vec![128; 64 * 64 * 3 / 2],
            });
            state
                .lock()
                .unwrap()
                .sessions
                .insert(id.clone(), id.clone());
            state.lock().unwrap().cancellations.insert(id.clone(), tx);
            self.child = Some(Arc::new(Mutex::new(Sample {
                state,
                p,
                view: View {
                    fitted_window: true,
                    framed_window: i == FRAMED_CASE,
                    ..Default::default()
                },
                stop: rx,
                id: id.clone(),
            })));
        }
        let c = self.child.clone().unwrap();
        let mark = self.mark.clone();
        let gpu = self.gpu.clone();
        let counter = self.counter.clone();
        let label = id.clone();
        let size = if i % 3 == 0 {
            [420., 360.]
        } else {
            [760., 480.]
        };
        let view_id = egui::ViewportId::from_hash_of(&id);
        ctx.show_viewport_deferred(
            view_id,
            session_chrome::viewer_builder(egui::ViewportBuilder::default(), i == FRAMED_CASE)
                .with_title(label.clone())
                .with_inner_size(size)
                .with_fullscreen(i % 4 == 2),
            move |ctx, _| {
                let mut v = c.lock().unwrap();
                let Sample {
                    view,
                    p,
                    state,
                    stop,
                    ..
                } = &mut *v;
                if counter.load(Ordering::SeqCst) != i {
                    return;
                }
                let zoom = [1., 1.25, 1.5][i % 3];
                if (ctx.zoom_factor() - zoom).abs() > 0.01 {
                    ctx.set_zoom_factor(zoom);
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    assert_eq!(i, FRAMED_CASE);
                    close_session_viewport(ctx, state, &label, &Mutex::new(View::default()));
                    assert!(stop.try_recv().is_ok(), "native titlebar close canceled only its session");
                    assert!(!state.lock().unwrap().sessions.contains_key(&label));
                    counter.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                view.frame_owns_pointer =
                    session_chrome::viewer_edges(ctx, i == FRAMED_CASE, view.remote_dragging());
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::BLACK))
                    .show(ctx, |ui| {
                        view.desktop_contents(ui, &gpu, p, &label, |_, _, _, _| {});
                    });
                let key = egui::Id::new(("qa-stop", ctx.viewport_id()));
                let r = ctx.data(|d| d.get_temp::<egui::Rect>(key));
                let dpi = ctx.pixels_per_point();
                let key = egui::Id::new(("qa-window-controls", ctx.viewport_id()));
                let controls = ctx.data(|d| d.get_temp::<Vec<(WindowControl, egui::Rect)>>(key)).unwrap_or_default();
                let control_pos = |c| controls.iter().find(|(id,_)| *id==c).map(|(_,r)| [
                    (r.center().x*dpi).round() as i32,(r.center().y*dpi).round() as i32
                ]);
                let (full, focus) =
                    ctx.input(|i| (i.viewport().fullscreen == Some(true), i.focused));
                let mut m = mark.lock().unwrap();
                let frames = if m.epoch == i { m.frames + 1 } else { 1 };
                *m = Mark {
                    epoch: i,
                    frames,
                    pos: r.map(|r| {
                        [
                            (r.center().x * dpi).round() as i32,
                            (r.center().y * dpi).round() as i32,
                        ]
                    }),
                    min_pos: control_pos(WindowControl::Minimize),
                    max_pos: control_pos(WindowControl::Maximize),

                    dpi,
                    full,
                    maximized: ctx.input(|i|i.viewport().maximized==Some(true)),
                    toolbar_visible: view.visible_toolbar_rect.is_some(),
                    focus,
                };
                drop(m);
                if view.disconnect {
                    // Focus is sampled at dispatch, not before the driver
                    // sends activate/refocus. Test both true and false.
                    if i%3==0 {assert!(focus,"focused fixture unexpectedly lost input focus");}
                    println!("child #{i} accepted stop: focused={focus}, fullscreen={full}, pixels/pt={dpi:.2}");
                    finish_viewer(ctx, state, &label);
                    assert!(
                        stop.try_recv().is_ok(),
                        "actual session cancel signal missing"
                    );
                    assert!(!state.lock().unwrap().sessions.contains_key(&label));
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                ctx.request_repaint_after(Duration::from_millis(16));
            },
        );
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}
fn message(h: HWND, id: u32, w: usize, l: isize) -> AResult<()> {
    ensure!(
        unsafe { PostMessageW(h, id, w, l) } != 0,
        "cannot post to the test child"
    );
    Ok(())
}
fn pack(p: [i32; 2]) -> isize {
    (((p[1] as u16 as u32) << 16) | p[0] as u16 as u32) as isize
}
fn wait_for(label: &str, mut condition: impl FnMut()->bool) -> AResult<()> {
    let since=Instant::now();
    while !condition() {
        ensure!(since.elapsed()<Duration::from_secs(4), "timed out waiting for {label}");
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
fn click(h:HWND,pos:[i32;2])->AResult<()> {
    message(h,WM_MOUSEMOVE,0,pack(pos))?;
    message(h,WM_LBUTTONDOWN,1,pack(pos))?;
    thread::sleep(Duration::from_millis(50));
    message(h,WM_MOUSEMOVE,0,pack([pos[0]-1,pos[1]]))?;
    message(h,WM_MOUSEMOVE,0,pack(pos))?;
    message(h,WM_LBUTTONUP,0,pack(pos))
}
fn wait_new_layout(mark:&Mutex<Mark>,h:HWND,i:usize,frames:usize,maximized:bool)->AResult<Mark>{
    // Resize and deminiaturize can shift the floating bar.
    thread::sleep(Duration::from_millis(250));
    message(h,WM_MOUSEMOVE,0,pack([100,8]))?;
    wait_for("relayout after window command",|| {
        let m=mark.lock().unwrap();
        m.epoch==i && m.frames>frames+3 && m.pos.is_some() && m.min_pos.is_some()
            && m.maximized==maximized && m.toolbar_visible
    })?;
    Ok(mark.lock().unwrap().clone())
}
fn assert_full_client(h: HWND) -> AResult<()> {
    use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut client = RECT::default();
    let mut origin = POINT::default();
    ensure!(unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info) != 0
        && GetClientRect(h, &mut client) != 0 && ClientToScreen(h, &mut origin) != 0 });
    let monitor = info.rcMonitor;
    ensure!((origin.x, origin.y, client.right, client.bottom) ==
        (monitor.left, monitor.top, monitor.right - monitor.left, monitor.bottom - monitor.top),
        "fullscreen client must cover the whole monitor, including taskbar: {}x{} at {},{}",client.right, client.bottom, origin.x, origin.y);
    println!("fullscreen client covers monitor: {}x{}",client.right,client.bottom);
    Ok(())
}
fn drive(desk: usize, counter: Arc<AtomicUsize>, mark: Arc<Mutex<Mark>>) -> AResult<()> {
    unsafe {
        ensure!(
            SetThreadDesktop(desk as HDESK) != 0,
            "driver desktop: {}",
            std::io::Error::last_os_error()
        );
    }
    for i in 0..COUNT {
        let started = Instant::now();
        let (h, mut m) = loop {
            ensure!(
                started.elapsed() < Duration::from_secs(12),
                "child {i} did not paint its toolbar"
            );
            let m = mark.lock().unwrap().clone();
            let name = crate::desktop::wide(&title(i));
            let mut h = unsafe { FindWindowW(null(), name.as_ptr()) };
            // App-window mode intentionally changes the native window title.
            if h.is_null() && i % 4 == 3 {
                h = unsafe {
                    FindWindowW(
                        null(),
                        crate::desktop::wide(&format!("{} · GDesk 远程应用", title(i))).as_ptr(),
                    )
                };
            }
            let mut pid = 0;
            if !h.is_null() {
                unsafe {
                    GetWindowThreadProcessId(h, &mut pid);
                }
            }
            if pid == std::process::id() && m.epoch == i && m.frames >= 4 && m.pos.is_some() {
                break (h, m);
            }
            thread::sleep(Duration::from_millis(20));
        };
        if i % 4 == 2 {
            ensure!(m.full, "did not enter native fullscreen for {i}");
            assert_full_client(h)?;
        }
        // Winit retains Win32 caption style bits for Aero Snap, but removes
        // the actual non-client area. Measure geometry instead of style bits.
        let mut outer=RECT::default();
        let mut origin=POINT::default();
        ensure!(unsafe {GetWindowRect(h,&mut outer)!=0 && windows_sys::Win32::Graphics::Gdi::ClientToScreen(h,&mut origin)!=0});
        let top_border=origin.y-outer.top;
        if i == FRAMED_CASE {
            ensure!(top_border>15, "framed mode lacked native caption: {top_border}px");
            ensure!(m.min_pos.is_none() && m.max_pos.is_none(), "duplicate caption controls");
            message(h, WM_CLOSE, 0, 0)?;
            wait_for("native framed close", || counter.load(Ordering::SeqCst) > i)?;
            println!("native framed titlebar close terminated just its own session");
            continue;
        }
        ensure!(top_border<=5, "borderless window has native caption: {top_border}px");
        if i==1 || i==4 {
            click(h, m.max_pos.context("no maximize button")?)?;
            wait_for("maximize",|| unsafe{IsZoomed(h)!=0})?;
            m=wait_new_layout(&mark,h,i,m.frames,true)?;
            println!("maximized toolbar moved to {:?}",m.max_pos);
            if i==4 {
                message(h, WM_SETFOCUS, 0, 0)?;
                message(h, WM_KEYDOWN, 0x7a, 0x570001)?;
                thread::sleep(Duration::from_millis(60));
                message(h, WM_KEYUP, 0x7a, 0xc0570001u32 as isize)?;
                wait_for("maximized to fullscreen", || mark.lock().unwrap().full)?;
                assert_full_client(h)?;
                m=wait_new_layout(&mark,h,i,m.frames,true)?;
                message(h, WM_KEYDOWN, 0x7a, 0x570001)?;
                thread::sleep(Duration::from_millis(60));
                message(h, WM_KEYUP, 0x7a, 0xc0570001u32 as isize)?;
                wait_for("fullscreen to maximized", || !mark.lock().unwrap().full && unsafe{IsZoomed(h)!=0})?;
                m=wait_new_layout(&mark,h,i,m.frames,true)?;
                println!("fullscreen exited directly to maximized");
            }
            click(h, m.max_pos.context("no restore button")?)?;
            wait_for("restore",|| unsafe{IsZoomed(h)==0})?;
            m=wait_new_layout(&mark,h,i,m.frames,false)?;
            click(h,m.min_pos.context("no minimize button")?)?;
            wait_for("minimize",||unsafe{IsIconic(h)!=0})?;
            ensure!(counter.load(Ordering::SeqCst)==i,"minimize disconnected session");
            unsafe {ShowWindow(h,SW_RESTORE);}
            m=wait_new_layout(&mark,h,i,m.frames,false)?;
            println!("borderless toolbar maximize, restore, minimize and restore preserved session");
        } else if i==2 {
            click(h,m.min_pos.context("no fullscreen minimize button")?)?;
            wait_for("fullscreen minimize",||unsafe{IsIconic(h)!=0})?;
            ensure!(counter.load(Ordering::SeqCst)==i,"fullscreen minimize disconnected session");
            unsafe {ShowWindow(h,SW_RESTORE);}
            m=wait_new_layout(&mark,h,i,m.frames,false)?;
            ensure!(!m.full,"minimize restore incorrectly remained in fullscreen");
            println!("fullscreen exit+minimize and restore preserved session");
        }
        let pos = m.pos.context("missing stop rect")?;
        if i % 3 == 0 {
            // Blur/refocus the test HWND, then reveal after the normal linger elapsed.
            message(h, WM_NCACTIVATE, 0, 0)?;
            message(h, WM_KILLFOCUS, 0, 0)?;
            message(h, WM_NCACTIVATE, 1, 0)?;
            message(h, WM_SETFOCUS, 0, 0)?;
            message(h, WM_MOUSEMOVE, 0, pack([pos[0], pos[1] + 90]))?;
            thread::sleep(Duration::from_millis(2720));
            let top = (8. * m.dpi) as i32;
            message(h, WM_MOUSEMOVE, 0, pack([pos[0], top]))?;
            thread::sleep(Duration::from_millis(70));
        }
        message(h, WM_MOUSEMOVE, 0, pack(pos))?;
        message(h, WM_LBUTTONDOWN, 1, pack(pos))?;
        if i % 2 == 0 {
            thread::sleep(Duration::from_millis(48));
        }
        // An unshown desktop has no system cursor. Explicitly refresh this
        // test HWND's client pointer position before the native release.
        message(h, WM_MOUSEMOVE, 0, pack([pos[0] - 1, pos[1]]))?;
        message(h, WM_MOUSEMOVE, 0, pack(pos))?;
        message(h, WM_LBUTTONUP, 0, pack(pos))?;
        let after = Instant::now();
        while counter.load(Ordering::SeqCst) == i {
            ensure!(
                after.elapsed() < Duration::from_secs(3),
                "no cancellation after native click on child {i}: {pos:?}, full={}, focus={}, zoom={}",
                m.full,
                m.focus,
                m.dpi
            );
            thread::sleep(Duration::from_millis(10));
        }
        println!(
            "native click {}/{COUNT}: session cancellation signalled within {}ms",
            i + 1,
            after.elapsed().as_millis()
        );
    }
    Ok(())
}
#[test]
#[ignore = "opt-in: real winit/WGPU viewer windows on private Windows desktop"]
fn private_windows_repeated_disconnect() -> AResult<()> {
    ensure!(
        std::env::var_os("GDESK_TEST_NATIVE_STOP").is_some(),
        "set GDESK_TEST_NATIVE_STOP for explicit opt-in"
    );
    let name = crate::desktop::wide(&format!("GDesk-QA-Stop-{}", std::process::id()));
    let desk = unsafe { CreateDesktopW(name.as_ptr(), null(), null(), 0, 0x01ff, null()) };
    ensure!(
        !desk.is_null() && unsafe { SetThreadDesktop(desk) } != 0,
        "private desktop: {}",
        std::io::Error::last_os_error()
    );
    // Never call SwitchDesktop. No global cursor, clipboard, credentials or network.
    let num = Arc::new(AtomicUsize::new(0));
    let mark = Arc::new(Mutex::new(Mark::default()));
    let res = Arc::new(Mutex::new(None));
    let result = res.clone();
    let n = num.clone();
    let m = mark.clone();
    let d = desk as usize;
    let driver = thread::spawn(move || {
        if let Err(e) = drive(d, n, m) {
            eprintln!("native stop fixture: {e:#}");
            *result.lock().unwrap() = Some(format!("{e:#}"));
        }
        let owner = unsafe {
            FindWindowW(
                null(),
                crate::desktop::wide("GDesk QA isolated fixture").as_ptr(),
            )
        };
        let mut pid = 0;
        if !owner.is_null() {
            unsafe {
                GetWindowThreadProcessId(owner, &mut pid);
            }
        }
        if pid == std::process::id() {
            let _ = message(owner, WM_CLOSE, 0, 0);
        }
    });
    let n = num.clone();
    let r = res.clone();
    let options = eframe::NativeOptions {
        vsync: false,
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            present_mode: wgpu::PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: Some(1),
            ..Default::default()
        },
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([250., 130.])
            .with_title("GDesk QA isolated fixture"),
        event_loop_builder: Some(Box::new(|b| {
            b.with_any_thread(true);
        })),
        ..Default::default()
    };
    eframe::run_native(
        "GDesk QA Stop",
        options,
        Box::new(move |cc| {
            Ok(Box::new(Fixture {
                child: None,
                counter: n,
                mark,
                gpu: cc.wgpu_render_state.clone().unwrap(),
                deadline: Instant::now() + Duration::from_secs(95),
                res: r,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    driver
        .join()
        .map_err(|_| anyhow::anyhow!("driver panicked"))?;
    if let Some(message) = res.lock().unwrap().take() {
        anyhow::bail!("{message}");
    }
    ensure!(
        num.load(Ordering::SeqCst) == COUNT,
        "not all GUI clicks terminated their sessions"
    );
    unsafe {
        CloseDesktop(desk);
    }
    Ok(())
}

// Opt-in native WGPU snapshots of the actual shipping menu widgets. An
// isolated desktop and offline panel avoid reading a user's screen or clipboard.
// Use these to inspect visuals, not as a substitute for a live remote session.
#[test]
#[ignore="opt-in native menu visual regression on isolated desktop"]
fn native_session_menu_visuals()->AResult<()>{
    let out=std::path::PathBuf::from(std::env::var_os("GDESK_MENU_SNAPSHOTS").context("GDESK_MENU_SNAPSHOTS required")?);
    std::fs::create_dir_all(&out)?;
    let name=crate::desktop::wide(&format!("GDesk-QA-Menus-{}",std::process::id()));
    let desk=unsafe{CreateDesktopW(name.as_ptr(),null(),null(),0,0x01ff,null())};
    ensure!(!desk.is_null() && unsafe{SetThreadDesktop(desk)}!=0,"create isolated visual desktop");
    struct Visuals{view:View,p:Panel,which:usize,frames:u32,out:std::path::PathBuf,finished:Arc<AtomicUsize>}
    const PAGES:[(SessionPanel,&str);13]=[
        (SessionPanel::More,"more"),(SessionPanel::Quality,"quality"),(SessionPanel::Input,"input"),
        (SessionPanel::Clipboard,"clipboard"),(SessionPanel::Monitors,"displays"),
        (SessionPanel::Layout,"layout"),(SessionPanel::Audio,"audio"),(SessionPanel::Protection,"protection"),(SessionPanel::Diagnostics,"diagnostics"),
        (SessionPanel::More,"more-reopened"),(SessionPanel::More,"more-small"),
        (SessionPanel::Clipboard,"clipboard-small"),(SessionPanel::More,"more-small-reopened")
    ];
    impl eframe::App for Visuals{
        fn update(&mut self,ctx:&egui::Context,_:&mut eframe::Frame){
            if self.which>=PAGES.len() || self.frames>200{ctx.send_viewport_cmd(egui::ViewportCommand::Close);return;}
            self.frames+=1;
            if let Some(image)=ctx.input(|i|i.events.iter().find_map(|e|match e{egui::Event::Screenshot{image,..}=>Some(image.clone()),_=>None})){
                let [w,h]=image.size;
                let pixels:Vec<u8>=image.pixels.iter().flat_map(|c|c.to_array()).collect();
                let image=::image::RgbaImage::from_raw(w as u32,h as u32,pixels).unwrap();
                let modal:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-session-modal"))).unwrap();
                let ppp=ctx.pixels_per_point();
                let x=(modal.left()*ppp-3.).floor().clamp(0.,w.saturating_sub(1) as f32) as u32;
                let y=(modal.top()*ppp-3.).floor().clamp(0.,h.saturating_sub(1) as f32) as u32;
                let right=(modal.right()*ppp+3.).ceil().clamp((x+1) as f32,w as f32) as u32;
                let bottom=(modal.bottom()*ppp+3.).ceil().clamp((y+1) as f32,h as f32) as u32;
                ::image::imageops::crop_imm(&image,x,y,right-x,bottom-y).to_image().save(self.out.join(format!("{}.png",PAGES[self.which].1))).unwrap();
                if PAGES[self.which].0==SessionPanel::More{
                    let body:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-session-body"))).unwrap();
                    for id in [4u8,5,6,7,8,9]{
                        let tile:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new(("qa-more-tool",id)))).unwrap();
                        assert!(body.expand(1.).contains_rect(tile),"native tile {id} clipped after reopening {:?}: {tile:?} vs {body:?}",PAGES[self.which]);
                    }
                }
                self.which+=1;self.frames=0;self.finished.store(self.which,Ordering::SeqCst);
                if self.which==PAGES.len(){ctx.send_viewport_cmd(egui::ViewportCommand::Close);return;}
                if self.which==10{ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(485.,241.)));}
            }
            self.view.settings_panel=Some(PAGES[self.which].0);
            let bounds=ctx.content_rect();
            self.view.settings_anchor=Some(egui::Rect::from_min_size(egui::pos2(bounds.width()*0.58,5.),egui::vec2(32.,30.)));
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(63,72,82))).show(ctx,|ui|{
                self.view.session_settings_panel(ui,&mut self.p);
            });
            if self.frames==6{ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));}
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
    let finished=Arc::new(AtomicUsize::new(0));let done=finished.clone();
    let options=eframe::NativeOptions{
        viewport:egui::ViewportBuilder::default().with_inner_size([620.,740.]).with_title("GDesk native menu QA"),
        event_loop_builder:Some(Box::new(|b|{b.with_any_thread(true);})),..Default::default()
    };
    eframe::run_native("GDesk native menu QA",options,Box::new(move |cc|{
        let mut fonts=egui::FontDefinitions::default();
        if let Ok(data)=std::fs::read(r"C:\Windows\Fonts\msyh.ttc"){
            fonts.font_data.insert("test-cjk".into(),egui::FontData::from_owned(data).into());
            for names in fonts.families.values_mut(){names.push("test-cjk".into());}
            cc.egui_ctx.set_fonts(fonts);
        }
        let mut p=Panel{kind:Some(Kind::Desktop),owner_desktop:true,windows_host:true,enhanced:true,clip_files:true,display_options_supported:true,..Default::default()};
        p.profile.match_remote_display=false;p.privacy_screen_supported=true;p.privacy_screen_allowed=true;p.audio_playback=true;p.clipboard=clipboard::TEXT;p.clip_copy.offers=true;p.screens=vec![(0,"屏幕 1（主屏）· 3840×2160".into())];
        p.video.actual=p.video.actual.preset(8);p.video.actual.screen_index=Some(0);
        let view=View{visible_tools:vec![1,2,3],settings_anchor:Some(egui::Rect::from_min_size(egui::pos2(310.,10.),egui::vec2(36.,28.))),..Default::default()};
        Ok(Box::new(Visuals{view,p,which:0,frames:0,out,finished:done}))
    })).map_err(|e|anyhow::anyhow!("{e}"))?;
    ensure!(finished.load(Ordering::SeqCst)==PAGES.len(),"not all menu visuals captured");
    unsafe{CloseDesktop(desk);}
    Ok(())
}

#[test]
#[ignore="opt-in native account settings screenshot on isolated desktop"]
fn native_account_settings_visual()->AResult<()>{
    let out=std::path::PathBuf::from(std::env::var_os("GDESK_MENU_SNAPSHOTS").context("GDESK_MENU_SNAPSHOTS required")?);
    std::fs::create_dir_all(&out)?;
    let name=crate::desktop::wide(&format!("GDesk-QA-Settings-{}",std::process::id()));
    let desk=unsafe{CreateDesktopW(name.as_ptr(),null(),null(),0,0x01ff,null())};
    ensure!(!desk.is_null() && unsafe{SetThreadDesktop(desk)}!=0,"create isolated visual desktop");
    struct Visual {out:std::path::PathBuf, frames:u32, done:Arc<AtomicUsize>}
    impl eframe::App for Visual{
        fn update(&mut self,ctx:&egui::Context,_:&mut eframe::Frame){
            self.frames+=1;
            if let Some(image)=ctx.input(|i|i.events.iter().find_map(|e|match e{egui::Event::Screenshot{image,..}=>Some(image.clone()),_=>None})){
                let [w,h]=image.size;
                let pixels:Vec<u8>=image.pixels.iter().flat_map(|c|c.to_array()).collect();
                ::image::RgbaImage::from_raw(w as u32,h as u32,pixels).unwrap().save(self.out.join("account-settings.png")).unwrap();
                self.done.store(1,Ordering::SeqCst);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);return;
            }
            if self.frames>120 {ctx.send_viewport_cmd(egui::ViewportCommand::Close);return;}
            egui::SidePanel::left("reserved-main-device-list").exact_width(278.).resizable(false).show(ctx,|ui|{ui.heading("设备");});
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(243,246,251)).inner_margin(22.)).show(ctx,|ui|home::qa_account_settings_page(ui));
            if self.frames==8{ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));}
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
    let done=Arc::new(AtomicUsize::new(0));let complete=done.clone();
    let options=eframe::NativeOptions{viewport:egui::ViewportBuilder::default().with_inner_size([1018.,698.]).with_title("GDesk account settings QA"),
        event_loop_builder:Some(Box::new(|b|{b.with_any_thread(true);})),..Default::default()};
    eframe::run_native("GDesk account settings QA",options,Box::new(move |cc|{
        let mut fonts=egui::FontDefinitions::default();
        if let Ok(data)=std::fs::read(r"C:\Windows\Fonts\msyh.ttc"){
            fonts.font_data.insert("test-cjk".into(),egui::FontData::from_owned(data).into());
            for names in fonts.families.values_mut(){names.push("test-cjk".into());}
            cc.egui_ctx.set_fonts(fonts);
        }
        cc.egui_ctx.set_visuals(egui::Visuals::light());
        cc.egui_ctx.style_mut(|s|{
            s.text_styles.insert(egui::TextStyle::Body,egui::FontId::proportional(14.));
            s.text_styles.insert(egui::TextStyle::Button,egui::FontId::proportional(14.));
            s.spacing.item_spacing=egui::vec2(10.,10.);s.spacing.button_padding=egui::vec2(12.,7.);
        });
        Ok(Box::new(Visual{out,frames:0,done:complete}))
    })).map_err(|e|anyhow::anyhow!(e.to_string()))?;
    ensure!(done.load(Ordering::SeqCst)==1,"no screenshot captured");
    unsafe{CloseDesktop(desk);}
    Ok(())
}
#[test]
#[ignore="opt-in full settings UI audit using the shipping App::settings components"]
fn native_all_settings_pages_visual()->AResult<()>{
    let out=std::path::PathBuf::from(std::env::var_os("GDESK_MENU_SNAPSHOTS").context("GDESK_MENU_SNAPSHOTS required")?);
    std::fs::create_dir_all(&out)?;
    let name=crate::desktop::wide(&format!("GDesk-QA-AllSettings-{}",std::process::id()));
    let desk=unsafe{CreateDesktopW(name.as_ptr(),null(),null(),0,0x01ff,null())};
    ensure!(!desk.is_null() && unsafe{SetThreadDesktop(desk)}!=0,"create isolated visual desktop");
    const NAMES:[&str;9]=["account","appearance","notifications","host","picture","input","privacy","logs","updates"];
    struct Visual{app:App,_runtime:tokio::runtime::Runtime,_rx:mpsc::Receiver<Msg>,out:std::path::PathBuf,step:usize,frames:u32,done:Arc<AtomicUsize>,errors:Arc<Mutex<Vec<String>>>}
    impl eframe::App for Visual{
        fn update(&mut self,ctx:&egui::Context,_:&mut eframe::Frame){
            if self.step>=36 || self.frames>200{ctx.send_viewport_cmd(egui::ViewportCommand::Close);return;}
            self.frames+=1;
            if let Some(image)=ctx.input(|i|i.events.iter().find_map(|e|match e{egui::Event::Screenshot{image,..}=>Some(image.clone()),_=>None})){
                let [w,h]=image.size;
                let pixels:Vec<u8>=image.pixels.iter().flat_map(|c|c.to_array()).collect();
                let (rect,size,offset):(egui::Rect,egui::Vec2,egui::Vec2)=ctx.data(|d|d.get_temp(egui::Id::new("qa-settings-geometry"))).unwrap();
                let index=(self.step/2)%9;
                let bottom=self.step%2==1;
                let width=if self.step<18{"normal"}else{"narrow"};
                let label=format!("settings-{width}-{}-{}",NAMES[index],if bottom{"bottom"}else{"top"});
                eprintln!("{label}: body {rect:?}, content {size:?}, scroll {offset:?}");
                ::image::RgbaImage::from_raw(w as u32,h as u32,pixels).unwrap().save(self.out.join(format!("{label}.png"))).unwrap();
                if size.x>rect.width()+3.{self.errors.lock().unwrap().push(format!("{label} horizontal overflow: {size:?} vs {rect:?}"));}
                if bottom && size.y>rect.height()+5. && offset.y<=0.{self.errors.lock().unwrap().push(format!("{label} cannot reach bottom"));}
                self.step+=1;self.frames=0;self.done.store(self.step,Ordering::SeqCst);
                if self.step==36{ctx.send_viewport_cmd(egui::ViewportCommand::Close);return;}
                if self.step==18{ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(720.,580.)));}
            }
            let index=(self.step/2)%9;
            egui::SidePanel::left("reserved-main-device-list").exact_width(278.).resizable(false).show(ctx,|ui|{ui.heading("设备");});
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(243,246,251)).inner_margin(22.)).show(ctx,|ui|self.app.qa_settings_category(ui,index,self.step%2==1));
            if self.frames==8{ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));}
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
    let done=Arc::new(AtomicUsize::new(0));let complete=done.clone();let errors=Arc::new(Mutex::new(Vec::new()));let recorded=errors.clone();
    let options=eframe::NativeOptions{viewport:egui::ViewportBuilder::default().with_inner_size([1018.,698.]).with_title("GDesk all settings QA"),
        event_loop_builder:Some(Box::new(|b|{b.with_any_thread(true);})),..Default::default()};
    eframe::run_native("GDesk all settings QA",options,Box::new(move |cc|{
        let mut fonts=egui::FontDefinitions::default();
        if let Ok(data)=std::fs::read(r"C:\Windows\Fonts\msyh.ttc"){
            fonts.font_data.insert("test-cjk".into(),egui::FontData::from_owned(data).into());
            for names in fonts.families.values_mut(){names.push("test-cjk".into());}
            cc.egui_ctx.set_fonts(fonts);
        }
        cc.egui_ctx.set_visuals(egui::Visuals::light());
        cc.egui_ctx.style_mut(|s|{s.text_styles.insert(egui::TextStyle::Body,egui::FontId::proportional(14.));s.text_styles.insert(egui::TextStyle::Button,egui::FontId::proportional(14.));s.spacing.item_spacing=egui::vec2(10.,10.);s.spacing.button_padding=egui::vec2(12.,7.);});
        let mut m=Model{online:true,account_ready:true,user:Some(1),providers:vec!["github".into(),"microsoft".into()],..Default::default()};
        m.audit.supported=true;m.audit.feishu_toggle_supported=true;m.audit.feishu_prefs=Some(protocol::FeishuPrefs{has_webhook:false,enabled:false});
        m.audit.records=Some(vec![protocol::ConnectionRecord{caller:"iPhone".into(),target:"GUI7".into(),kind:Kind::Desktop,started:1798531200,opened:Some(1798531201),ended:Some(1798531260)}]);
        m.preferences.defaults.mode=Some(video::Settings::default());m.preferences.defaults.match_remote_display=true;
        let state=Arc::new(Mutex::new(m));
        let (tx,rx)=mpsc::channel(64);
        let rt=tokio::runtime::Builder::new_current_thread().build()?;
        let connection=rt.spawn(std::future::pending::<()>()).abort_handle();
        let app=App{tray_cycle:None,tray_idle_since:None,app_icon:cc.egui_ctx.load_texture("qa-icon",egui::ColorImage::filled([1,1],Color32::WHITE),egui::TextureOptions::LINEAR),
            background:background_tray::Background::visual_fixture(cc,state.clone()),unattended_error:None,machine:None,home:home::Home::default(),
            service_state:(Instant::now(),String::new()),connection,notice:None,install_source:None,service_transfer:false,service_pairing_started:None,ffmpeg_setup:Default::default(),
            gpu:cc.wgpu_render_state.clone().ok_or_else(||anyhow::anyhow!("missing GPU"))?,preview:None,state,tx,id:"qa".into(),views:HashMap::new()};
        Ok(Box::new(Visual{app,_runtime:rt,_rx:rx,out,step:0,frames:0,done:complete,errors:recorded}))
    })).map_err(|e|anyhow::anyhow!(e.to_string()))?;
    ensure!(done.load(Ordering::SeqCst)==36,"not all settings captured");let issues=errors.lock().unwrap().clone();ensure!(issues.is_empty(),"{:?}",issues);
    unsafe{CloseDesktop(desk);}
    Ok(())
}