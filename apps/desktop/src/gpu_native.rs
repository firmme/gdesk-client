//! Native hardware-only Windows candidate. The DXGI source, VPP and encoder
//! own a single D3D11 device. Raw images never cross the CPU boundary.
//! Automatic selection is Intel-only; other vendors require explicit opt-in.
//! The existing capture pipeline is the automatic compatibility fallback.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use std::{mem::ManuallyDrop, thread};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use windows::{
    Win32::{
        Foundation::{BOOL, HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{self, Common::*},
        },
        Media::MediaFoundation::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    },
    core::{GUID, Interface, VARIANT},
};

pub(super) struct Packet {
    pub captured: Instant,
    pub bytes: Vec<u8>,
    credit: OwnedSemaphorePermit,
    sequence_header: Vec<u8>,
}
struct Mf;
impl Mf {
    unsafe fn start() -> Result<Self> {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            CoUninitialize();
            return Err(e.into());
        }
        Ok(Self)
    }
}
impl Drop for Mf {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}
struct Acquired<'a>(&'a Dxgi::IDXGIOutputDuplication);
impl Drop for Acquired<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}
struct Activations {
    ptr: *mut Option<IMFActivate>,
    len: usize,
}
impl Drop for Activations {
    fn drop(&mut self) {
        unsafe {
            if !self.ptr.is_null() {
                for i in 0..self.len {
                    drop(self.ptr.add(i).read());
                }
                CoTaskMemFree(Some(self.ptr.cast()));
            }
        }
    }
}
struct Slot {
    surface: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    pending: Option<(i64, Instant, OwnedSemaphorePermit)>,
}
struct Encoder {
    // Drop transform before COM and device manager. MFT may retain GPU surfaces.
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    _manager: IMFDXGIDeviceManager,
    output: MFT_OUTPUT_STREAM_INFO,
    need: usize,
    rate_probe: Option<super::native_rate::RateProbe>,
    trim_intel_padding: bool,
    first_output: bool,
    frame_size: u64,
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}
unsafe fn media(
    subtype: GUID,
    w: u32,
    h: u32,
    fps: u32,
    rate: Option<u32>,
) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    if let Some(rate) = rate {
        t.SetUINT32(&MF_MT_AVG_BITRATE, rate.saturating_mul(1_000_000))?;
    }
    Ok(t)
}
unsafe fn encoder(
    dev: &ID3D11Device,
    adapter: &Dxgi::IDXGIAdapter1,
    w: u32,
    h: u32,
    fps: u32,
    rate: u32,
) -> Result<Encoder> {
    let mut token = 0;
    let mut manager = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.ok_or_else(|| anyhow::anyhow!("D3D11 device manager missing"))?;
    manager.ResetDevice(dev, token)?;
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut p = null_mut();
    let mut n = 0;
    // A hybrid GPU system can expose encoders unrelated to the capture device.
    // Select only hardware transforms registered for this exact adapter.
    let mut desc = Dxgi::DXGI_ADAPTER_DESC1::default();
    adapter.GetDesc1(&mut desc)?;
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 1)?;
    let attrs = attrs.ok_or_else(|| anyhow::anyhow!("MFT enumeration attributes missing"))?;
    let mut luid = [0u8; 8];
    luid[..4].copy_from_slice(&desc.AdapterLuid.LowPart.to_le_bytes());
    luid[4..].copy_from_slice(&desc.AdapterLuid.HighPart.to_le_bytes());
    attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid)?;
    MFTEnum2(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        Some(&input),
        Some(&output),
        &attrs,
        &mut p,
        &mut n,
    )?;
    crate::trace("native-adapter-vendor", desc.VendorId as u64);
    crate::trace("native-hardware-transforms", n as u64);
    let list = Activations {
        ptr: p,
        len: n as usize,
    };
    for i in 0..list.len {
        let Some(act) = (&mut *list.ptr.add(i)).take() else {
            continue;
        };
        let trial = || -> Result<Encoder> {
            let t: IMFTransform = act.ActivateObject()?;
            let a = t.GetAttributes()?;
            anyhow::ensure!(
                a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0
                    && a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0,
                "MFT lacks hardware D3D11 async support"
            );
            a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            if let Ok(codec) = t.cast::<ICodecAPI>() {
                let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let _ =
                    codec.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            }
            t.SetOutputType(0, &media(MFVideoFormat_H264, w, h, fps, Some(rate))?, 0)?;
            t.SetInputType(0, &media(MFVideoFormat_NV12, w, h, fps, None)?, 0)?;
            let events = t.cast::<IMFMediaEventGenerator>()?;
            let info = t.GetOutputStreamInfo(0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Encoder {
                transform: t,
                events,
                _manager: manager.clone(),
                output: info,
                need: 0,
                rate_probe: super::native_rate::RateProbe::new(desc.VendorId, fps, rate),
                trim_intel_padding: desc.VendorId == 0x8086
                    && std::env::var("GDESK_NATIVE_TRIM_PADDING").as_deref() != Ok("0"),
                first_output: true,
                frame_size: ((w as u64) << 32) | h as u64,
            })
        };
        if let Ok(enc) = trial() {
            return Ok(enc);
        }
        let _ = act.ShutdownObject();
    }
    anyhow::bail!("no compatible asynchronous D3D11 hardware H264 MFT")
}
use std::ptr::null_mut;

unsafe fn output(
    enc: &mut Encoder,
    slots: &mut [Slot; 2],
    tx: &mpsc::Sender<Packet>,
) -> Result<()> {
    let mut buffer = MFT_OUTPUT_DATA_BUFFER::default();
    if enc.output.dwFlags
        & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)
        == 0
    {
        let sample = MFCreateSample()?;
        let data = MFCreateMemoryBuffer(enc.output.cbSize)?;
        sample.AddBuffer(&data)?;
        buffer.pSample = ManuallyDrop::new(Some(sample));
    }
    let res = enc
        .transform
        .ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut 0u32);
    let sample = ManuallyDrop::take(&mut buffer.pSample);
    drop(ManuallyDrop::take(&mut buffer.pEvents));
    if res
        .as_ref()
        .is_err_and(|e| e.code() == MF_E_TRANSFORM_STREAM_CHANGE)
    {
        let next = enc.transform.GetOutputAvailableType(0, 0)?;
        anyhow::ensure!(
            next.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_H264
                && next.GetUINT64(&MF_MT_FRAME_SIZE)? == enc.frame_size,
            "MFT changed native video format"
        );
        enc.transform.SetOutputType(0, &next, 0)?;
        enc.output = enc.transform.GetOutputStreamInfo(0)?;
        return Ok(());
    }
    res?;
    let sample = sample.ok_or_else(|| anyhow::anyhow!("MFT output sample missing"))?;
    if sample.GetTotalLength()? == 0 {
        return Ok(());
    }
    let pts = sample.GetSampleTime()?;
    let slot = slots
        .iter_mut()
        .find(|s| s.pending.as_ref().is_some_and(|(t, _, _)| *t == pts))
        .ok_or_else(|| anyhow::anyhow!("MFT output PTS not matched to GPU surface"))?;
    let (_, captured, credit) = slot.pending.take().unwrap();
    let b = sample.ConvertToContiguousBuffer()?;
    let mut data = null_mut();
    let mut bytes = 0;
    b.Lock(&mut data, None, Some(&mut bytes))?;
    // Compressed encoded output only; raw D3D11 textures are never mapped.
    let out = if !data.is_null() && bytes > 0 && bytes <= 4_194_304 {
        Some(std::slice::from_raw_parts(data, bytes as usize).to_vec())
    } else {
        None
    };
    b.Unlock()?;
    let mut bytes = out.ok_or_else(|| anyhow::anyhow!("invalid compressed output"))?;
    anyhow::ensure!(
        bytes.starts_with(&[0, 0, 1]) || bytes.starts_with(&[0, 0, 0, 1]),
        "MFT output is not Annex B"
    );
    crate::trace(
        "native-capture-encoded-us",
        captured.elapsed().as_micros() as u64,
    );
    // One in-place correction at most. Unsupported dynamic settings must
    // never abort a working encoder, force an IDR, or stall on a retry loop.
    if let Some(probe) = enc.rate_probe.as_mut()
        && let Some(bps) = probe.observe(Duration::from_nanos(pts as u64 * 100), bytes.len())
    {
        enc.rate_probe = None;
        let applied = enc
            .transform
            .cast::<ICodecAPI>()
            .and_then(|api| api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bps)));
        crate::trace(
            "native-amd-mean-bps",
            if applied.is_ok() { bps as u64 } else { 0 },
        );
    }
    crate::trace("native-encoded-bytes", bytes.len() as u64);
    if enc.trim_intel_padding {
        let kept = super::native_mux::without_excess_trailing_zeros(&bytes).len();
        crate::trace("native-padding-bytes", (bytes.len() - kept) as u64);
        bytes.truncate(kept);
    }
    // Don't drop encoded P frames. A full queue retires the stream, allowing a
    // caller to restart with a fresh IDR or fall back to the existing path.
    // Some hardware transforms expose SPS/PPS only on the output type.
    // Query after the first output (including any initial format change).
    let mut sequence_header = Vec::new();
    if enc.first_output {
        enc.first_output = false;
        let media = enc.transform.GetOutputCurrentType(0)?;
        anyhow::ensure!(
            media.GetUINT64(&MF_MT_FRAME_SIZE)? == enc.frame_size,
            "MFT output dimensions changed"
        );
        if let Ok(len @ 1..=65536) = media.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
            sequence_header.resize(len as usize, 0);
            if media
                .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut sequence_header, None)
                .is_err()
            {
                sequence_header.clear();
            }
        }
    }
    tx.try_send(Packet {
        sequence_header,
        captured,
        bytes,
        credit,
    })
    .map_err(|_| anyhow::anyhow!("native compressed packet queue unavailable"))?;
    Ok(())
}

pub(super) fn output_vendor(index: u32) -> Result<u32> {
    let (adapter, _, _) = crate::dxgi::enumerate_output(index)?;
    let mut desc = Dxgi::DXGI_ADAPTER_DESC1::default();
    unsafe { adapter.GetDesc1(&mut desc)?; }
    Ok(desc.VendorId)
}

pub(super) fn run(
    screen: Display,
    mode: Settings,
    tx: mpsc::Sender<Packet>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    credits: Arc<Semaphore>,
) -> Result<bool> {
    anyhow::ensure!(
        !mode.hevc && !mode.app_media && !mode.target_cursor,
        "native candidate requires full desktop H264 without baked cursor"
    );
    let (w, h, fps, rate) = profile(mode);
    let (w, h) = (w as u32, h as u32);
    unsafe {
        let mut desk = String::new();
        crate::desktop::sync_thread_desktop(&mut desk)?;
        let _mf = Mf::start()?;
        let (adapter, display_output, desc) = crate::dxgi::enumerate_output(screen.index)?;
        // Recheck the adapter selected by the actual capture worker, not the
        // list of installed GPUs. A display can move between GPUs on hotplug.
        if mode.native_gpu_policy == Some(super::NativeGpuPolicy::AutoIntel) {
            let mut ad = Dxgi::DXGI_ADAPTER_DESC1::default();
            adapter.GetDesc1(&mut ad)?;
            anyhow::ensure!(ad.VendorId == 0x8086, "automatic native encoding requires Intel display output");
        }
        let r = desc.DesktopCoordinates;
        if (r.left, r.top, r.right - r.left, r.bottom - r.top)
            != (screen.x, screen.y, screen.w, screen.h)
        {
            return Ok(true);
        }
        let mut dev = None;
        let mut context = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut context),
        )?;
        let dev = dev.unwrap();
        let ctx = context.unwrap();
        if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
            mt.SetMultithreadProtected(true);
        }
        let dda = display_output.DuplicateOutput(&dev)?;
        let mut d = Dxgi::DXGI_OUTDUPL_DESC::default();
        dda.GetDesc(&mut d);
        let (sw, sh) = (d.ModeDesc.Width, d.ModeDesc.Height);
        anyhow::ensure!(
            d.ModeDesc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
            "unsupported DXGI format"
        );
        let vd = dev.cast::<ID3D11VideoDevice>()?;
        let vc = ctx.cast::<ID3D11VideoContext>()?;
        let hz = DXGI_RATIONAL {
            Numerator: fps,
            Denominator: 1,
        };
        let en = vd.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: hz,
            InputWidth: sw,
            InputHeight: sh,
            OutputFrameRate: hz,
            OutputWidth: w,
            OutputHeight: h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        })?;
        let support = en.CheckVideoProcessorFormat(DXGI_FORMAT_NV12)?;
        anyhow::ensure!(
            support & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 != 0,
            "GPU NV12 VPP output unavailable"
        );
        let vp = vd.CreateVideoProcessor(&en, 0)?;
        let tex = |width, height, format, bind| -> Result<ID3D11Texture2D> {
            let mut t = None;
            dev.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    ..Default::default()
                },
                None,
                Some(&mut t),
            )?;
            Ok(t.unwrap())
        };
        let bgra = tex(sw, sh, DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
        let mut input = None;
        vd.CreateVideoProcessorInputView(
            &bgra,
            &en,
            &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut input),
        )?;
        let input = input.unwrap();
        // A full 4K BGRA copy moves 32 MiB per update. Try a borrowed view
        // only on the tested Intel 4K path. Never retain the duplication
        // resource after ReleaseFrame. The encoder still owns its NV12 slot.
        let mut gpu_desc = Dxgi::DXGI_ADAPTER_DESC1::default();
        adapter.GetDesc1(&mut gpu_desc)?;
        let mut direct = gpu_desc.VendorId == 0x8086 && sw >= 3840 && sh >= 2160;
        let mut traced = false;
        let slot = || -> Result<Slot> {
            let surface = tex(w, h, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET.0 as u32)?;
            let mut view = None;
            vd.CreateVideoProcessorOutputView(
                &surface,
                &en,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut view),
            )?;
            Ok(Slot {
                surface,
                view: view.unwrap(),
                pending: None,
            })
        };
        let mut slots = [slot()?, slot()?];
        let sr = RECT {
            left: 0,
            top: 0,
            right: sw as i32,
            bottom: sh as i32,
        };
        let dr = RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        vc.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&sr));
        vc.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&dr));
        vc.VideoProcessorSetOutputTargetRect(&vp, true, Some(&dr));
        // YCbCr_Matrix=BT.709, nominal limited output range. No raw readback.
        vc.VideoProcessorSetStreamColorSpace(
            &vp,
            0,
            &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 },
        );
        vc.VideoProcessorSetOutputColorSpace(
            &vp,
            &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | ((D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235.0 as u32) << 4),
            },
        );
        let mut enc = encoder(&dev, &adapter, w, h, fps, rate)?;
        // Poll async MFT events at millisecond resolution, also when the
        // production host runs without a foreground GUI or audio callback.
        struct Timer(bool);
        impl Drop for Timer {
            fn drop(&mut self) {
                if self.0 {
                    unsafe {
                        windows::Win32::Media::timeEndPeriod(1);
                    }
                }
            }
        }
        let _timer = Timer(windows::Win32::Media::timeBeginPeriod(1) == 0);
        let start = Instant::now();
        let mut due = start;
        let mut checked = start;
        let interval = Duration::from_secs_f64(1. / fps as f64);
        let stopped = || stop.load(std::sync::atomic::Ordering::Acquire) || tx.is_closed();
        while !stopped() {
            if checked.elapsed() >= Duration::from_millis(80) {
                checked = Instant::now();
                if crate::desktop::sync_thread_desktop(&mut desk)? {
                    return Ok(true);
                }
            }
            loop {
                let event = match enc.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(e) => e,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(e) => return Err(e.into()),
                };
                event.GetStatus()?.ok()?;
                let ty = event.GetType()?;
                if ty == METransformNeedInput.0 as u32 {
                    enc.need = enc.need.saturating_add(1);
                } else if ty == METransformHaveOutput.0 as u32 {
                    output(&mut enc, &mut slots, &tx)?;
                }
            }
            anyhow::ensure!(
                !slots.iter().any(|s| s
                    .pending
                    .as_ref()
                    .is_some_and(|(_, t, _)| t.elapsed() > Duration::from_millis(450))),
                "native hardware encoder stalled"
            );
            // If a previous submission is already late, avoid queuing
            // another full-resolution copy behind it. DXGI coalesces changes
            // while we continue draining MFT events and checking the desktop.
            let gpu_late = slots.iter().any(|s| {
                s.pending
                    .as_ref()
                    .is_some_and(|(_, captured, _)| captured.elapsed() >= interval)
            });
            if enc.need > 0
                && !gpu_late
                && Instant::now() >= due
                && let Some(slot) = slots.iter_mut().find(|s| s.pending.is_none())
                && let Ok(credit) = credits.clone().try_acquire_owned()
            {
                let mut info = Dxgi::DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource = None;
                match dda.AcquireNextFrame(0, &mut info, &mut resource) {
                    Ok(()) => {
                        let _held = Acquired(&dda);
                        if info.LastPresentTime != 0 {
                            let captured = Instant::now();
                            crate::trace("native-accumulated", info.AccumulatedFrames as u64);
                            let tex = resource
                                .ok_or_else(|| anyhow::anyhow!("capture surface missing"))?
                                .cast::<ID3D11Texture2D>()?;
                            let blit = |view: ID3D11VideoProcessorInputView| {
                                let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                                    Enable: BOOL(1),
                                    pInputSurface: ManuallyDrop::new(Some(view)),
                                    ..Default::default()
                                };
                                let result = vc.VideoProcessorBlt(
                                    &vp,
                                    &slot.view,
                                    0,
                                    std::slice::from_ref(&stream),
                                );
                                drop(ManuallyDrop::take(&mut stream.pInputSurface));
                                result
                            };
                            if direct {
                                let mut borrowed = None;
                                direct = vd
                                    .CreateVideoProcessorInputView(
                                        &tex,
                                        &en,
                                        &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                                            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                                            ..Default::default()
                                        },
                                        Some(&mut borrowed),
                                    )
                                    .is_ok()
                                    && borrowed.is_some_and(|view| blit(view).is_ok());
                                if !traced || !direct {
                                    crate::trace("native-direct-input", direct as u64);
                                    traced = true;
                                }
                            }
                            if !direct {
                                ctx.CopyResource(&bgra, &tex);
                                blit(input.clone())?;
                            }
                            let sample = MFCreateSample()?;
                            let b = MFCreateDXGISurfaceBuffer(
                                &ID3D11Texture2D::IID,
                                &slot.surface,
                                0,
                                false,
                            )?;
                            sample.AddBuffer(&b)?;
                            let pts = (captured.duration_since(start).as_nanos() / 100) as i64;
                            sample.SetSampleTime(pts)?;
                            sample.SetSampleDuration(10_000_000 / fps as i64)?;
                            enc.transform.ProcessInput(0, &sample, 0)?;
                            slot.pending = Some((pts, captured, credit));
                            enc.need -= 1;
                            due = if captured.saturating_duration_since(due) >= interval {
                                captured + interval
                            } else {
                                due + interval
                            };
                            crate::trace("native-submit-us", captured.elapsed().as_micros() as u64);
                        }
                    }
                    Err(e) if e.code() == Dxgi::DXGI_ERROR_WAIT_TIMEOUT => {}
                    Err(e) if e.code() == Dxgi::DXGI_ERROR_ACCESS_LOST => return Ok(true),
                    Err(e) => return Err(e.into()),
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(false)
    }
}

struct CancelWorker(Arc<std::sync::atomic::AtomicBool>);
impl Drop for CancelWorker {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}
// One credit per ACK slot, including GPU work. Never pre-encode a third
// dependent frame while both slots are waiting on the network or decoder.
// DXGI can coalesce those updates until a slot is actually available.
const NATIVE_WINDOW: usize = 2;
pub(super) async fn stream(
    c: &Connection,
    mode: Settings,
    screen: Display,
    delay: &watch::Sender<u64>,
    downstream: &watch::Sender<u64>,
) -> Result<bool> {
    let profile = profile(mode);
    let credits = Arc::new(Semaphore::new(NATIVE_WINDOW));
    let (tx, mut rx) = mpsc::channel(NATIVE_WINDOW);
    let cancel = CancelWorker(Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let stop = cancel.0.clone();
    let (done, worker) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("gdesk-native-encoder".into())
        .spawn(move || {
            let _ = done.send(run(screen, mode, tx, stop, credits));
        })?;
    let (s, mut ack) = c.open_bi().await?;
    let mut s = ResetOnDrop(s);
    s.0.set_priority(-2)?;
    write(&mut s.0, &mode).await?;
    let send = async {
        let mut mux = super::native_mux::NativeMux::default();
        let mut outstanding = VecDeque::<(Instant, Instant, OwnedSemaphorePermit)>::new();
        let mut primed = false;
        let startup = Instant::now();
        loop {
            let budget = if primed {
                Duration::from_millis(450)
            } else {
                Duration::from_secs(2)
            };
            let remaining =
                budget.saturating_sub(outstanding.front().map_or(startup, |p| p.0).elapsed());
            tokio::select! {
                biased;
                result = ack.read_u8(), if !outstanding.is_empty() => {
                    result?;
                    let (captured, sent, credit) = outstanding.pop_front().unwrap();
                    drop(credit);
                    let elapsed = captured.elapsed();
                    let transport = sent.elapsed();
                    let reverse = c.rtt()/2;
                    delay.send_replace(elapsed.saturating_sub(reverse).as_millis() as u64);
                    downstream.send_replace(transport.saturating_sub(reverse).as_millis() as u64);
                    crate::trace("native-capture-ack-us",elapsed.as_micros() as u64);
                    crate::trace("native-send-ack-us",transport.as_micros() as u64);
                    primed = true;
                }
                _ = tokio::time::sleep(remaining), if !outstanding.is_empty() || !primed =>
                    anyhow::bail!("native media deadline"),
                packet = rx.recv(), if outstanding.len() < NATIVE_WINDOW => {
                    let Some(frame) = packet else { return Ok::<(),anyhow::Error>(()) };
                    let bytes = mux.packet(profile, &frame.bytes, &frame.sequence_header)?;
                    let sent = Instant::now();
                    let age = sent.duration_since(frame.captured);
                    crate::trace("native-capture-send-us",age.as_micros() as u64);
                    anyhow::ensure!(age < budget,"native encoded frame stale");
                    let available = if primed && outstanding.is_empty() {budget-age} else {remaining.min(budget-age)};
                    timeout(available,s.0.write_all(&bytes)).await??;
                    crate::trace("native-wire-bytes", bytes.len() as u64);
                    crate::trace("native-write-us",sent.elapsed().as_micros() as u64);
                    outstanding.push_back((frame.captured, sent, frame.credit));
                }
            }
        }
    };
    // A closed packet channel can race the worker's completion notification.
    // Preserve its desktop-change result or device error in either order.
    tokio::pin!(worker);
    tokio::select! { r=&mut worker=>r?, r=send=>{r?; worker.await?} }
}

#[cfg(test)]
#[test]
#[ignore = "requires actual Windows hardware; probes each physical adapter without desktop pixels"]
fn native_gpu_adapter_capabilities() -> Result<()> {
    unsafe {
        let _mf = Mf::start()?;
        let factory: Dxgi::IDXGIFactory1 = Dxgi::CreateDXGIFactory1()?;
        for index in 0..16 {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            let mut desc = Dxgi::DXGI_ADAPTER_DESC1::default();
            adapter.GetDesc1(&mut desc)?;
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            let mut outputs = vec![];
            for n in 0..32 {
                let Ok(o) = adapter.EnumOutputs(n) else { break };
                let mut od = Dxgi::DXGI_OUTPUT_DESC::default();
                o.GetDesc(&mut od)?;
                if od.AttachedToDesktop.as_bool() {
                    outputs.push((
                        od.DesktopCoordinates.right - od.DesktopCoordinates.left,
                        od.DesktopCoordinates.bottom - od.DesktopCoordinates.top,
                    ));
                }
            }
            let mut dev = None;
            let res = D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
            .map_err(anyhow::Error::from)
            .and_then(|_| encoder(&dev.unwrap(), &adapter, 1920, 1080, 60, 12));
            println!(
                "GPU_ADAPTER index={index} vendor={:04x} name={name} screens={outputs:?} h264_init={}",
                desc.VendorId,
                match res {
                    Ok(_) => "PASS".into(),
                    Err(e) => format!("FAIL {e:#}"),
                }
            );
        }
        Ok(())
    }
}
