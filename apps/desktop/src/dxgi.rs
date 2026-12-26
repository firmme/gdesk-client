//! DXGI delivers the latest desktop surface. Cursor-only notifications have
//! no present time and must not trigger a video update.
//! On desktop transitions (UAC, Lock/Logon `Winlogon`, mode changes), the worker
//! re-attaches to the active input desktop and re-creates duplication in place
//! so the video stream stays uninterrupted.
use super::*;
use std::ptr::null_mut;
use tokio::sync::watch;
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{Direct3D, Direct3D::D3D_DRIVER_TYPE_UNKNOWN, Direct3D11::*, Dxgi::*},
    },
    core::Interface,
};

struct GpuPipeline {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    packed: ID3D11Texture2D,
    stage: ID3D11Texture2D,
    source: Option<(u32, u32, ID3D11Texture2D)>,
    w: usize,
    h: usize,
}

impl GpuPipeline {
    unsafe fn new(
        adapter: &IDXGIAdapter1,
        w: usize,
        h: usize,
        color: tools::ColorMode,
    ) -> Result<Self> {
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                adapter,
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
            let [red, green, blue] = color.levels();
            let gray = u8::from(color == tools::ColorMode::Gray);
            let shader = format!(
                "#define WIDTH {w}\n#define HEIGHT {h}\n#define RED_LEVELS {red}\n#define GREEN_LEVELS {green}\n#define BLUE_LEVELS {blue}\n#define GRAY {gray}\n{}",
                include_str!("capture.hlsl")
            );
            let mut blob = None;
            let mut errors = None;
            if let Err(e) = Direct3D::Fxc::D3DCompile(
                shader.as_ptr().cast(),
                shader.len(),
                None,
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_0"),
                0,
                0,
                &mut blob,
                Some(&mut errors),
            ) {
                if let Some(log) = errors {
                    let bytes = std::slice::from_raw_parts(
                        log.GetBufferPointer().cast::<u8>(),
                        log.GetBufferSize(),
                    );
                    anyhow::bail!("Shader: {}", String::from_utf8_lossy(bytes));
                }
                return Err(e.into());
            }
            let blob = blob.unwrap();
            let mut compute = None;
            device.CreateComputeShader(
                std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()),
                None,
                Some(&mut compute),
            )?;
            context.CSSetShader(compute.as_ref(), None);
            let mut sampler = None;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    MaxAnisotropy: 1,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            context.CSSetSamplers(0, Some(&[sampler]));
            let packed_desc = D3D11_TEXTURE2D_DESC {
                Width: (w / 4) as _,
                Height: (h * 3 / 2) as _,
                MipLevels: 1,
                ArraySize: 1,
                Format: Common::DXGI_FORMAT_R32_UINT,
                SampleDesc: Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as _,
                ..Default::default()
            };
            let mut packed = None;
            device.CreateTexture2D(&packed_desc, None, Some(&mut packed))?;
            let packed = packed.unwrap();
            let mut uav = None;
            device.CreateUnorderedAccessView(&packed, None, Some(&mut uav))?;
            context.CSSetUnorderedAccessViews(0, 1, Some(&uav), None);
            let mut stage = None;
            device.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as _,
                    ..packed_desc
                },
                None,
                Some(&mut stage),
            )?;
            Ok(Self {
                device,
                context,
                packed,
                stage: stage.unwrap(),
                source: None,
                w,
                h,
            })
        }
    }

    unsafe fn ensure_source(&mut self, src_w: u32, src_h: u32) -> Result<()> {
        let needs_new = self
            .source
            .as_ref()
            .is_none_or(|(w, h, _)| *w != src_w || *h != src_h);
        if needs_new {
            unsafe {
                let source_desc = D3D11_TEXTURE2D_DESC {
                    Width: src_w,
                    Height: src_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: Common::DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as _,
                    ..Default::default()
                };
                let mut source = None;
                self.device
                    .CreateTexture2D(&source_desc, None, Some(&mut source))?;
                let source = source.unwrap();
                let mut view = None;
                self.device
                    .CreateShaderResourceView(&source, None, Some(&mut view))?;
                self.context.CSSetShaderResources(0, Some(&[view]));
                self.source = Some((src_w, src_h, source));
            }
        }
        Ok(())
    }

    unsafe fn dispatch_and_read(&self, next: &mut [u8]) -> Result<()> {
        unsafe {
            self.context.Dispatch(
                (self.w as u32).div_ceil(32),
                (self.h as u32).div_ceil(16),
                1,
            );
            self.context.CopyResource(&self.stage, &self.packed);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // Map waits for GPU completion. Keep that wait separate from
            // copying the already mapped rows into the encoder input.
            let wait = Instant::now();
            self.context
                .Map(&self.stage, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let mapped_at = Instant::now();
            for (i, row) in next.chunks_exact_mut(self.w).enumerate() {
                let src = mapped.pData.cast::<u8>().add(i * mapped.RowPitch as usize);
                std::ptr::copy_nonoverlapping(src, row.as_mut_ptr(), self.w);
            }
            self.context.Unmap(&self.stage, 0);
            let copied_at = Instant::now();
            crate::trace("map-us", mapped_at.duration_since(wait).as_micros() as u64);
            crate::trace("readback-us", copied_at.duration_since(mapped_at).as_micros() as u64);
            Ok(())
        }
    }
}

type CaptureRect = (i32, i32, i32, i32);

pub fn enumerate_attached_outputs() -> Result<Vec<(u32, DXGI_OUTPUT_DESC)>> {
    let mut out = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut global_index = 0u32;
        for adapter_idx in 0..16u32 {
            let Ok(adapter) = factory.EnumAdapters1(adapter_idx) else {
                break;
            };
            for output_idx in 0..32u32 {
                let Ok(output) = adapter.EnumOutputs(output_idx) else {
                    break;
                };
                let mut desc = DXGI_OUTPUT_DESC::default();
                if output.GetDesc(&mut desc).is_ok() && desc.AttachedToDesktop.as_bool() {
                    out.push((global_index, desc));
                }
                global_index += 1;
            }
        }
    }
    Ok(out)
}

pub fn enumerate_output(target_index: u32) -> Result<(IDXGIAdapter1, IDXGIOutput1, DXGI_OUTPUT_DESC)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut global_index = 0u32;
        for adapter_idx in 0..16u32 {
            let Ok(adapter) = factory.EnumAdapters1(adapter_idx) else {
                break;
            };
            for output_idx in 0..32u32 {
                let Ok(output) = adapter.EnumOutputs(output_idx) else {
                    break;
                };
                if global_index == target_index {
                    let output1: IDXGIOutput1 = output.cast()?;
                    let mut desc = DXGI_OUTPUT_DESC::default();
                    output1.GetDesc(&mut desc)?;
                    return Ok((adapter, output1, desc));
                }
                global_index += 1;
            }
        }
    }
    anyhow::bail!("找不到指定的显示器输出 #{target_index}")
}

unsafe fn open_duplication(
    index: u32,
    device: &ID3D11Device,
) -> Result<(IDXGIOutputDuplication, DXGI_OUTDUPL_DESC, CaptureRect)> {
    unsafe {
        let (_adapter, output, out_desc) = enumerate_output(index)?;
        let r = out_desc.DesktopCoordinates;
        let rect = (r.left, r.top, r.right - r.left, r.bottom - r.top);
        let desktop = output.DuplicateOutput(device)?;
        let mut desc = DXGI_OUTDUPL_DESC::default();
        desktop.GetDesc(&mut desc);
        anyhow::ensure!(
            desc.ModeDesc.Format == Common::DXGI_FORMAT_B8G8R8A8_UNORM
                && desc.Rotation == Common::DXGI_MODE_ROTATION_IDENTITY
        );
        Ok((desktop, desc, rect))
    }
}

/// Fallback GDI capture on the current thread desktop (e.g. Winlogon/RDP when
/// DXGI Desktop Duplication is transiently unavailable).
unsafe fn gdi_capture(
    pipeline: &mut GpuPipeline,
    rect: (i32, i32, i32, i32),
    bgra: &mut Vec<u8>,
    next: &mut [u8],
) -> Result<()> {
    use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};
    unsafe {
        let (x, y, w, h) = if rect.2 > 0 && rect.3 > 0 {
            rect
        } else {
            (
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            )
        };
        anyhow::ensure!(w > 0 && h > 0, "无效的屏幕尺寸");
        let screen_dc = GetDC(null_mut());
        anyhow::ensure!(!screen_dc.is_null(), "GetDC 失败");
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(null_mut(), screen_dc);
            anyhow::bail!("CreateCompatibleDC 失败");
        }
        let bmp = CreateCompatibleBitmap(screen_dc, w, h);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            anyhow::bail!("CreateCompatibleBitmap 失败");
        }
        let old = SelectObject(mem_dc, bmp);
        let blt_ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT) != 0;
        // GetDIBits requires the bitmap to be deselected from the DC.
        SelectObject(mem_dc, old);
        let mut ok = false;
        if blt_ok {
            bgra.resize((w as usize) * (h as usize) * 4, 0);
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            ok = GetDIBits(
                mem_dc,
                bmp,
                0,
                h as u32,
                bgra.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            ) == h;
        }
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);
        anyhow::ensure!(ok, "GDI 采集失败");

        pipeline.ensure_source(w as u32, h as u32)?;
        let source = &pipeline.source.as_ref().unwrap().2;
        pipeline.context.UpdateSubresource(
            source,
            0,
            None,
            bgra.as_ptr().cast(),
            (w as u32) * 4,
            0,
        );
        pipeline.dispatch_and_read(next)
    }
}

const INITIAL_SEED_DELAY: Duration = Duration::from_millis(16);
const REOPEN_SEED_DELAY: Duration = Duration::from_millis(120);

/// Tracks whether a freshly opened DXGI duplication session has captured a real
/// frame yet, and when a static desktop should be seeded via GDI.
///
/// Newly created `IDXGIOutputDuplication` instances frequently yield an initial
/// pointer-only notification (`LastPresentTime == 0`) whose texture is still
/// zero-initialized black. Never publish `LastPresentTime == 0` frames.
struct DuplicationWait {
    awaiting_frame: bool,
    waiting_since: Option<Instant>,
    seed_after: Duration,
}

impl DuplicationWait {
    fn new(same_seeded_desktop: bool) -> Self {
        Self {
            awaiting_frame: true,
            waiting_since: None,
            seed_after: if same_seeded_desktop {
                REOPEN_SEED_DELAY
            } else {
                INITIAL_SEED_DELAY
            },
        }
    }

    fn has_desktop_image(last_present_time: i64) -> bool {
        last_present_time != 0
    }

    fn observe_empty(&mut self, started: Instant, now: Instant) -> bool {
        if !self.awaiting_frame {
            return false;
        }
        let since = *self.waiting_since.get_or_insert(started);
        now.saturating_duration_since(since) >= self.seed_after
    }

    fn defer_seed(&mut self, now: Instant) {
        self.waiting_since = Some(now);
    }

    fn mark_captured(&mut self) {
        self.awaiting_frame = false;
        self.waiting_since = None;
    }
}

/// Returns `Ok(true)` when the output's desktop rectangle changed (resolution
/// or monitor layout change) so the caller can refresh `Display` coordinates
/// and restart the stream with the updated `source_size`.
pub fn run(
    index: u32,
    expected_rect: (i32, i32, i32, i32),
    mode: video::Settings,
    color: tools::ColorMode,
    tx: watch::Sender<crate::video::Captured>,
) -> Result<bool> {
    // The device, context and duplication interface stay on this worker.
    unsafe {
        let mut desk_name = String::new();
        let _ = crate::desktop::sync_thread_desktop(&mut desk_name);

        let (w, h, fps, _) = video::profile(mode);
        let size = w * h * 3 / 2;
        let mut next = vec![0u8; size];
        let mut gdi_buf = Vec::new();
        let mut due = Instant::now();
        let interval = Duration::from_secs_f64(1. / fps as f64);

        let adapter = enumerate_output(index)
            .map(|(a, _, _)| a)
            .or_else(|_| CreateDXGIFactory1::<IDXGIFactory1>()?.EnumAdapters1(0).map_err(anyhow::Error::from))?;
        let mut pipeline = GpuPipeline::new(&adapter, w, h, color)?;
        let mut last_rect = expected_rect;
        let mut dxgi_failures = 0u32;
        let mut attach_failures = 0;
        let mut seeded_desktop: Option<String> = None;
        let mut gdi_motion_until = Instant::now();
        let publish = |captured, next: &mut Vec<u8>| {
            if *tx.borrow().1.as_ref() != *next {
                let old = tx
                    .send_replace((captured, Arc::new(std::mem::take(next))))
                    .1;
                *next = Arc::try_unwrap(old).unwrap_or_default();
                next.resize(size, 0);
                true
            } else {
                false
            }
        };

        while !tx.is_closed() {
            if let Err(error) = crate::desktop::sync_thread_desktop(&mut desk_name) {
                attach_failures += 1;
                if attach_failures >= 10 {
                    return Err(error.into());
                }
                std::thread::sleep(Duration::from_millis(30));
                continue;
            }
            attach_failures = 0;

            match open_duplication(index, &pipeline.device) {
                Ok((desktop, desc, rect)) => {
                    if expected_rect.2 > 0 && expected_rect.3 > 0 && rect != expected_rect {
                        return Ok(true);
                    }
                    dxgi_failures = 0;
                    last_rect = rect;
                    pipeline.ensure_source(desc.ModeDesc.Width, desc.ModeDesc.Height)?;
                    let mut wait_state =
                        DuplicationWait::new(seeded_desktop.as_deref() == Some(desk_name.as_str()));
                    let mut last_desk_check = Instant::now();
                    while !tx.is_closed() {
                        // Start waiting for the next present a little early. A late
                        // wake-up at 60 Hz can otherwise miss a whole refresh.
                        if let Some(wait) =
                            due.checked_duration_since(Instant::now() + Duration::from_millis(2))
                        {
                            std::thread::sleep(wait);
                        }
                        if last_desk_check.elapsed() >= Duration::from_millis(50) {
                            last_desk_check = Instant::now();
                            if !matches!(
                                crate::desktop::sync_thread_desktop(&mut desk_name),
                                Ok(false)
                            ) {
                                break;
                            }
                        }
                        let acquire_started = Instant::now();
                        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                        let mut surface = None;
                        let wait_ms = if wait_state.awaiting_frame { 16 } else { 40 };
                        let acquired =
                            match desktop.AcquireNextFrame(wait_ms, &mut info, &mut surface) {
                                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => false,
                                Err(_) => {
                                    // Desktop switch (UAC/Winlogon), mode change, or access lost.
                                    // Re-attach and re-duplicate without interrupting the stream.
                                    break;
                                }
                                Ok(()) => true,
                            };
                        if !acquired || !DuplicationWait::has_desktop_image(info.LastPresentTime) {
                            if acquired && desktop.ReleaseFrame().is_err() {
                                break;
                            }
                            // A newly duplicated static desktop or lock screen may time out
                            // or emit only pointer notifications (`LastPresentTime == 0`).
                            // Wait briefly for a real DXGI present, then seed via GDI
                            // without ever publishing DXGI's uninitialized black texture.
                            if wait_state.observe_empty(acquire_started, Instant::now()) {
                                if !matches!(
                                    crate::desktop::sync_thread_desktop(&mut desk_name),
                                    Ok(false)
                                ) {
                                    break;
                                }
                                let captured = Instant::now();
                                if gdi_capture(&mut pipeline, last_rect, &mut gdi_buf, &mut next)
                                    .is_ok()
                                {
                                    wait_state.mark_captured();
                                    seeded_desktop = Some(desk_name.clone());
                                    publish(captured, &mut next);
                                } else {
                                    wait_state.defer_seed(Instant::now());
                                }
                            }
                            continue;
                        }
                        wait_state.mark_captured();
                        seeded_desktop = Some(desk_name.clone());
                        let captured = Instant::now();
                        // Anchor the limiter to the previous deadline so scheduler overshoot does
                        // not turn 60 Hz capture into a series of 17–20 ms waits. Never catch up a backlog.
                        due = if captured.duration_since(due) > interval {
                            captured + interval
                        } else {
                            due + interval
                        };
                        let Ok(texture) = surface.unwrap().cast::<ID3D11Texture2D>() else {
                            let _ = desktop.ReleaseFrame();
                            break;
                        };
                        let source = &pipeline.source.as_ref().unwrap().2;
                        pipeline.context.CopyResource(source, &texture);
                        if desktop.ReleaseFrame().is_err() {
                            break;
                        }
                        if pipeline.dispatch_and_read(&mut next).is_err() {
                            break;
                        }
                        crate::trace("capture-us", captured.elapsed().as_micros() as u64);
                        publish(captured, &mut next);
                    }
                }
                Err(_) => {
                    dxgi_failures = dxgi_failures.saturating_add(1);
                    // Recreate the D3D11 device occasionally in case the adapter reset across
                    // a session or secure-desktop switch.
                    if dxgi_failures.is_multiple_of(8)
                        && let Ok((adapter, _, _)) = enumerate_output(index)
                        && let Ok(fresh) = GpuPipeline::new(&adapter, w, h, color)
                    {
                        pipeline = fresh;
                    }
                    // Fallback to GDI on the current input desktop (e.g. Winlogon/RDP) while
                    // periodically retrying DXGI duplication.
                    {
                        let retry_ms = if dxgi_failures < 3 { 40 } else { 500 };
                        let gdi_deadline = Instant::now() + Duration::from_millis(retry_ms);
                        while !tx.is_closed() && Instant::now() < gdi_deadline {
                            if !matches!(
                                crate::desktop::sync_thread_desktop(&mut desk_name),
                                Ok(false)
                            ) {
                                break;
                            }
                            let captured = Instant::now();
                            if gdi_capture(&mut pipeline, last_rect, &mut gdi_buf, &mut next)
                                .is_ok()
                            {
                                seeded_desktop = Some(desk_name.clone());
                                if publish(captured, &mut next) {
                                    gdi_motion_until = captured + Duration::from_millis(150);
                                }
                            }
                            let cap = if captured < gdi_motion_until { 60 } else { 30 };
                            let gdi_interval = Duration::from_secs_f64(1. / fps.min(cap) as f64);
                            let elapsed = captured.elapsed();
                            if let Some(wait) = gdi_interval.checked_sub(elapsed) {
                                std::thread::sleep(wait);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
#[test]
fn duplication_skips_zero_present_time_and_seeds_static_desktop() {
    assert!(!DuplicationWait::has_desktop_image(0));
    assert!(DuplicationWait::has_desktop_image(1));

    let t0 = Instant::now();
    let mut initial = DuplicationWait::new(false);
    // Pointer-only first acquisition at t=0 must not trigger immediate GDI seed.
    assert!(!initial.observe_empty(t0, t0));
    assert!(!initial.observe_empty(t0, t0 + Duration::from_millis(15)));
    assert!(initial.observe_empty(t0, t0 + Duration::from_millis(16)));
    // Once past the initial wait on a static desktop, GDI seeding activates.
    assert!(initial.observe_empty(
        t0 + Duration::from_millis(60),
        t0 + Duration::from_millis(60)
    ));
    // Failed GDI capture throttles retries instead of spinning on every cursor move.
    initial.defer_seed(t0 + Duration::from_millis(60));
    assert!(!initial.observe_empty(
        t0 + Duration::from_millis(70),
        t0 + Duration::from_millis(70)
    ));
    assert!(initial.observe_empty(
        t0 + Duration::from_millis(120),
        t0 + Duration::from_millis(120)
    ));
    initial.mark_captured();
    assert!(!initial.observe_empty(
        t0 + Duration::from_millis(500),
        t0 + Duration::from_millis(500)
    ));

    // Re-opening duplication on the same seeded desktop waits longer for DXGI.
    let mut reopen = DuplicationWait::new(true);
    assert!(!reopen.observe_empty(t0, t0 + Duration::from_millis(80)));
    assert!(reopen.observe_empty(
        t0 + Duration::from_millis(80),
        t0 + Duration::from_millis(120)
    ));
}

#[cfg(test)]
#[test]
#[ignore = "requires an interactive desktop with DXGI duplication"]
fn gpu_color_capture() -> Result<()> {
    use tools::ColorMode::*;
    for color in [True, Gray, High, Indexed] {
        let (tx, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
        let worker =
            std::thread::spawn(move || run(0, (0, 0, 0, 0), video::Settings::relay(), color, tx));
        let start = Instant::now();
        while !worker.is_finished()
            && !rx.has_changed().unwrap_or(false)
            && start.elapsed() < Duration::from_secs(4)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let frame = rx.borrow_and_update().1.clone();
        drop(rx);
        worker.join().unwrap()?;
        assert_eq!(frame.len(), 1280 * 720 * 3 / 2);
        if color == Gray {
            assert!(frame[1280 * 720..].iter().all(|&v| v == 128));
        }
        assert!(frame[..1280 * 720].iter().all(|&v| (16..=235).contains(&v)));
        eprintln!("{color:?} valid");
    }
    Ok(())
}
