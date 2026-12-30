//! Manual Windows loopback benchmark. Read only our marker row on the
//! composited desktop, so repeated draws cannot inflate the sample count.
use super::*;
use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::GetClientRect,
};
use winit::platform::windows::EventLoopBuilderExtWindows;

const LAST: usize = 240;

fn image(seq: usize) -> Captured {
    let mut pixels = vec![128; 1920 * 1080 * 3 / 2];
    let x = 80 + seq.abs_diff(120) * 10;
    for (y, row) in pixels[..1920 * 1080].chunks_exact_mut(1920).enumerate() {
        row.fill(48);
        if (160..800).contains(&y) {
            row[x..x + 550].fill(if y < 212 { 100 } else { 210 });
        }
        if (900..1020).contains(&y) {
            // 8-bit sequence number followed by its complement.
            for (i, block) in row.chunks_exact_mut(120).enumerate() {
                block.fill(if (seq >> (i % 8) & 1 == 1) ^ (i >= 8) {
                    235
                } else {
                    16
                });
            }
        }
    }
    (Instant::now(), Arc::new(pixels))
}

#[derive(Default)]
struct Run {
    sent: Vec<Instant>,
    visible: Vec<(usize, Instant, usize)>,
    live: Option<PanelRef>,
    finished: bool,
}

fn observe(hwnd: isize, run: Arc<Mutex<Run>>) -> Result<()> {
    use windows::{
        Win32::{
            Foundation::HMODULE,
            Graphics::{Direct3D::D3D_DRIVER_TYPE_UNKNOWN, Direct3D11::*, Dxgi::*},
        },
        core::Interface,
    };
    // Copy only the marker scanline. A synchronous GDI screen read on this
    // setup can stall the compositor for an extra refresh.
    unsafe {
        let hwnd = hwnd as *mut _;
        let gpu = CreateDXGIFactory1::<IDXGIFactory1>()?.EnumAdapters1(0)?;
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            &gpu,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.unwrap();
        let context = context.unwrap();
        let mut origin = POINT::default();
        let mut area = RECT::default();
        anyhow::ensure!(
            ClientToScreen(hwnd, &mut origin) != 0 && GetClientRect(hwnd, &mut area) != 0
        );
        let (x, y, w) = (origin.x, origin.y + area.bottom * 8 / 9, area.right);
        let output = displays()?
            .into_iter()
            .find(|d| x >= d.x && x + w <= d.x + d.w && y >= d.y && y < d.y + d.h)
            .ok_or_else(|| anyhow::anyhow!("place the test window on one monitor"))?;
        let desktop: IDXGIOutput1 = gpu.EnumOutputs(output.index)?.cast()?;
        let duplication = desktop.DuplicateOutput(&device)?;
        let left = (x - output.x) as u32;
        let top = (y - output.y) as u32;
        let region = D3D11_BOX {
            left,
            right: left + w as u32,
            top,
            bottom: top + 1,
            front: 0,
            back: 1,
        };
        let mut line = None;
        device.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: w as u32,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as _,
                ..Default::default()
            },
            None,
            Some(&mut line),
        )?;
        let line = line.unwrap();
        let mut last = None;
        while !run.lock().unwrap().finished {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut surface = None;
            match duplication.AcquireNextFrame(50, &mut info, &mut surface) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                other => other?,
            }
            if info.LastPresentTime == 0 {
                duplication.ReleaseFrame()?;
                continue;
            }
            let now = Instant::now();
            let texture = surface.unwrap().cast::<ID3D11Texture2D>()?;
            context.CopySubresourceRegion(&line, 0, 0, 0, 0, &texture, 0, Some(&region));
            duplication.ReleaseFrame()?;
            let mut data = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&line, 0, D3D11_MAP_READ, 0, Some(&mut data))?;
            let mut code = 0usize;
            for i in 0..16 {
                let offset = (2 * i + 1) * w as usize / 32;
                if *data.pData.cast::<u8>().add(offset * 4) > 128 {
                    code |= 1 << i;
                }
            }
            context.Unmap(&line, 0);
            let id = code & 255;
            if (code >> 8) ^ id != 255 || last == Some(id) {
                continue;
            }
            let mut r = run.lock().unwrap();
            let sent = r.sent.partition_point(|&t| t <= now);
            if r.live.is_some() && id <= LAST && (!r.visible.is_empty() || id == 0) {
                r.visible.push((id, now, 0));
                last = Some(id);
            } else if id < sent {
                r.visible.push((id, now, sent - 1 - id));
                last = Some(id);
            }
        }
    }
    Ok(())
}

struct Window {
    panel: PanelRef,
    surface: crate::renderer::Surface,
    run: Arc<Mutex<Run>>,
}
impl eframe::App for Window {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.run.lock().unwrap().finished {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if let Some(p) = self.run.lock().unwrap().live.clone() {
            self.panel = p;
        }
        let mut p = self.panel.lock().unwrap();
        p.repaint = Some((ctx.clone(), ctx.viewport_id()));
        if p.spare.is_none() {
            p.spare = self.surface.take_spare();
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                self.surface
                    .paint(ui, frame.wgpu_render_state().unwrap(), p.frame.take());
            });
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

async fn live(run: Arc<Mutex<Run>>, peer: String) -> Result<()> {
    let _lock = instance::acquire(true)?.unwrap();
    let name = identity::display_identity(&std::env::var("COMPUTERNAME")?, URL);
    let key = Arc::new(identity::load(URL)?);
    let state = Shared::default();
    let (tx, mut rx) = mpsc::channel(64);
    let viewer = async {
        let id = loop {
            let dev = state
                .lock()
                .unwrap()
                .peers
                .iter()
                .find(|d| d.online && !d.controller_only() && d.name.eq_ignore_ascii_case(&peer))
                .map(|d| d.id.clone());
            if let Some(d) = dev {
                break d;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        tx.send(Msg::Open {
            request_id: None,
            peer: id,
            kind: Kind::Desktop,
        })
        .await?;
        let (sid, p) = loop {
            let desktop = state
                .lock()
                .unwrap()
                .panels
                .iter()
                .next()
                .map(|(id, p)| (id.clone(), p.clone()));
            if let Some(pair) = desktop {
                break pair;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        p.lock().unwrap().view_only = true;
        run.lock().unwrap().live = Some(p.clone());
        let _ = timeout(Duration::from_secs(20), async {
            while run
                .lock()
                .unwrap()
                .visible
                .last()
                .is_none_or(|v| v.0 != LAST)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        tx.send(Msg::Stop(sid)).await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let p = p.lock().unwrap();
        eprintln!("{} decoded={}", p.info, p.decoded);
        Ok(())
    };
    tokio::select! {
        res=crate::run(&name,key,&state,&mut rx,true)=>{res?;anyhow::bail!("revoked")},
        res=viewer=>res,
    }
}

async fn exercise(panel: PanelRef, run: Arc<Mutex<Run>>) -> Result<()> {
    if let Ok(peer) = std::env::var("UH_DRAG_PEER") {
        return live(run, peer).await;
    }
    let (_a, _b, client, host) = crate::tests::pair().await?;
    let first = image(0);
    run.lock().unwrap().sent.push(first.0);
    let (tx, rx) = watch::channel(first);
    let (delay, _) = watch::channel(0);
    let mode = Settings::default();
    let encoders = std::env::var("UH_ENCODER")
        .map(|enc| vec![enc])
        .unwrap_or_else(|_| windows_encoders(&hardware_adapter_vendors(), false));
    panel.lock().unwrap().video.software = std::env::var_os("UH_TEST_CPU_DECODE").is_some();
    let stimulus = async {
        while run.lock().unwrap().visible.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut clock = tokio::time::interval(Duration::from_secs_f64(1. / 60.));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        for i in 1..=LAST {
            clock.tick().await;
            let frame = image(i);
            run.lock().unwrap().sent.push(frame.0);
            tx.send_replace(frame);
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        Ok(())
    };
    tokio::select! {
        res=encode(&host,mode,mode.rate,&encoders,rx,&delay)=>res,
        res=render(&client,&panel)=>res,
        res=stimulus=>res,
    }
}

#[test]
#[ignore = "requires unlocked 60 Hz Windows desktop and FFmpeg, shows a moving test pattern"]
fn drag_to_visible_pixels() -> Result<()> {
    let run = Arc::new(Mutex::new(Run::default()));
    let panel = PanelRef::default();
    let rt = tokio::runtime::Runtime::new()?;
    let model = run.clone();
    let p = panel.clone();
    let task = rt.spawn(async move {
        let result = timeout(Duration::from_secs(28), exercise(p, model.clone())).await;
        model.lock().unwrap().finished = true;
        result?
    });
    let options = eframe::NativeOptions {
        event_loop_builder: Some(Box::new(|b| {
            b.with_any_thread(true);
        })),
        vsync: false,
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            present_mode: wgpu::PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: Some(1),
            ..Default::default()
        },
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([640., 360.])
            .with_position([60., 100.])
            .with_active(false)
            .with_always_on_top()
            .with_decorations(false)
            .with_resizable(false),
        ..Default::default()
    };
    let model = run.clone();
    eframe::run_native(
        "GDesk motion test",
        options,
        Box::new(move |cc| {
            let RawWindowHandle::Win32(h) = cc.window_handle()?.as_raw() else {
                unreachable!()
            };
            let hwnd = h.hwnd.get();
            let sample = model.clone();
            std::thread::spawn(move || {
                if let Err(e) = observe(hwnd, sample) {
                    eprintln!("observer: {e}")
                }
            });
            Ok(Box::new(Window {
                panel,
                run: model,
                surface: Default::default(),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    rt.block_on(task)??;
    let r = run.lock().unwrap();
    if r.live.is_some() {
        let now = Instant::now();
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_micros();
        for (id, t, _) in &r.visible {
            eprintln!("seen,{id},{}", epoch - now.duration_since(*t).as_micros());
        }
        anyhow::ensure!(
            r.visible.last().is_some_and(|v| v.0 == LAST),
            "last frame missing"
        );
        return Ok(());
    }
    let release = r.sent[LAST];
    let mut gaps = vec![];
    let mut ages = vec![];
    let mut backlog = vec![];
    for pair in r.visible.windows(2) {
        let (id, t, behind) = pair[1];
        assert!(id > pair[0].0, "display went backwards");
        if pair[0].0 > 0 && t < release {
            gaps.push(t.duration_since(pair[0].1).as_micros());
            ages.push(t.duration_since(r.sent[id]).as_micros());
            backlog.push(behind);
        }
    }
    assert!(!gaps.is_empty());
    gaps.sort_unstable();
    ages.sort_unstable();
    backlog.sort_unstable();
    let n = gaps.len();
    let &(last, settled, _) = r.visible.last().unwrap();
    assert_eq!(last, LAST, "final position missing");
    let stale = r
        .visible
        .iter()
        .filter(|&&(id, t, _)| t >= release && id < LAST)
        .count();
    eprintln!(
        "visible intervals n={n} p50/p95/max={}/{}/{}us age p95={}us backlog p95/max={}/{} frames, old positions after release={stale}, settled={}us",
        gaps[n / 2],
        gaps[n * 95 / 100],
        gaps[n - 1],
        ages[n * 95 / 100],
        backlog[n * 95 / 100],
        backlog[n - 1],
        settled.duration_since(release).as_micros()
    );
    Ok(())
}
