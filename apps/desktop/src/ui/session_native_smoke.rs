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

const COUNT: usize = 12;
#[derive(Default, Clone)]
struct Mark {
    epoch: usize,
    frames: usize,
    pos: Option<[i32; 2]>,
    dpi: f32,
    full: bool,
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
            session_chrome::builder(egui::ViewportBuilder::default())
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
                view.frame_owns_pointer =
                    session_chrome::header(ctx, &label, view.remote_dragging());
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::BLACK))
                    .show(ctx, |ui| {
                        view.desktop_contents(ui, &gpu, p, &label, |_, _, _, _| {});
                    });
                let key = egui::Id::new(("qa-stop", ctx.viewport_id()));
                let r = ctx.data(|d| d.get_temp::<egui::Rect>(key));
                let dpi = ctx.pixels_per_point();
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
                    dpi,
                    full,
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
        let (h, m) = loop {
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
            let top = if m.full {
                2
            } else {
                (session_chrome::HEIGHT * m.dpi) as i32 + 2
            };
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
