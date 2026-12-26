//! Native hardware-only Windows candidate. The DXGI source, VPP and encoder
//! own a single D3D11 device. Raw images never cross the CPU boundary. Until
//! lifecycle/quality/cross-device acceptance, the desktop path is opt-in only.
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
        enc.transform
            .SetOutputType(0, &enc.transform.GetOutputAvailableType(0, 0)?, 0)?;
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
    let bytes = out.ok_or_else(|| anyhow::anyhow!("invalid compressed output"))?;
    anyhow::ensure!(
        bytes.starts_with(&[0, 0, 1]) || bytes.starts_with(&[0, 0, 0, 1]),
        "MFT output is not Annex B"
    );
    crate::trace(
        "native-capture-encoded-us",
        captured.elapsed().as_micros() as u64,
    );
    // Don't drop encoded P frames. A full queue retires the stream, allowing a
    // caller to restart with a fresh IDR or fall back to the existing path.
    tx.try_send(Packet {
        captured,
        bytes,
        credit,
    })
    .map_err(|_| anyhow::anyhow!("native compressed packet queue unavailable"))?;
    Ok(())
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
                _bitfield: (1 << 2) | (2 << 4),
            },
        );
        let mut enc = encoder(&dev, &adapter, w, h, fps, rate)?;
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
            if enc.need > 0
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
                            let tex = resource
                                .ok_or_else(|| anyhow::anyhow!("capture surface missing"))?
                                .cast::<ID3D11Texture2D>()?;
                            ctx.CopyResource(&bgra, &tex);
                            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                                Enable: BOOL(1),
                                pInputSurface: ManuallyDrop::new(Some(input.clone())),
                                ..Default::default()
                            };
                            let result = vc.VideoProcessorBlt(
                                &vp,
                                &slot.view,
                                0,
                                std::slice::from_ref(&stream),
                            );
                            drop(ManuallyDrop::take(&mut stream.pInputSurface));
                            result?;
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
                            due = if captured.saturating_duration_since(due) > interval {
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

#[path = "../../../crates/mobile-controller/src/nut.rs"]
mod nut;
use std::{
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, ReadBuf};
struct Recording<R> {
    input: R,
    bytes: Vec<u8>,
}
impl<R: AsyncRead + Unpin> AsyncRead for Recording<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let n = buf.filled().len();
        let result = Pin::new(&mut self.input).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = result {
            self.bytes.extend_from_slice(&buf.filled()[n..]);
            if self.bytes.len() > 8 * 1024 * 1024 {
                return Poll::Ready(Err(std::io::Error::other("native NUT packet limit")));
            }
        }
        result
    }
}
fn prefix(data: &[u8], pos: usize) -> usize {
    let s = &data[pos..];
    if s.starts_with(&[0, 0, 0, 1]) {
        4
    } else if s.starts_with(&[0, 0, 1]) {
        3
    } else {
        0
    }
}
// Emit exactly one AUD per access-unit boundary. The delimiter following a
// complete MFT sample allows the compressed remux parser to deliver that
// image without waiting for the next desktop update. Other NALs are unchanged.
fn annexb_delimited(data: &[u8], first: bool) -> Result<Vec<u8>> {
    const AUD: &[u8] = &[0, 0, 0, 1, 9, 0xf0];
    let mut out = Vec::with_capacity(data.len() + 12);
    if first {
        out.extend_from_slice(AUD)
    }
    let mut pos = 0;
    while pos < data.len() {
        let n = prefix(data, pos);
        anyhow::ensure!(n > 0 && pos + n < data.len(), "invalid Annex B AU");
        let mut end = pos + n + 1;
        while end < data.len() && prefix(data, end) == 0 {
            end += 1;
        }
        if data[pos + n] & 31 != 9 {
            out.extend_from_slice(&data[pos..end]);
        }
        pos = end;
    }
    out.extend_from_slice(AUD);
    Ok(out)
}
#[test]
fn annexb_access_units_keep_payload_and_avoid_duplicate_delimiter() {
    let data = [0, 0, 0, 1, 9, 0x10, 0, 0, 1, 7, 1, 0, 0, 1, 5, 2];
    let a = annexb_delimited(&data, true).unwrap();
    assert_eq!(
        a,
        [
            0, 0, 0, 1, 9, 0xf0, 0, 0, 1, 7, 1, 0, 0, 1, 5, 2, 0, 0, 0, 1, 9, 0xf0
        ]
    );
    assert_eq!(annexb_delimited(&data, false).unwrap(), &a[6..]);
    assert!(annexb_delimited(&[9, 1], true).is_err());
}
struct CancelWorker(Arc<std::sync::atomic::AtomicBool>);
impl Drop for CancelWorker {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}
// Opt-in candidate. MFT owns compressed output and the two raw GPU surfaces.
// FFmpeg is used solely for NUT packetization of already compressed H264.
// Each emitted access unit must map to one capture timestamp and one decode
// ACK. A stale stream is reset as a unit; no dependent P-frame is skipped.
pub(super) async fn stream(
    c: &Connection,
    mode: Settings,
    screen: Display,
    delay: &watch::Sender<u64>,
) -> Result<bool> {
    // One bounded credit follows each frame from raw capture through decode ACK.
    // When downstream is busy, skip acquiring raw frames, never encoded reference frames.
    let credits = Arc::new(Semaphore::new(4));
    let (tx, mut rx) = mpsc::channel(2);
    let cancel = CancelWorker(Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let stop = cancel.0.clone();
    let (done, worker) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("gdesk-native-encoder".into())
        .spawn(move || {
            let _ = done.send(run(screen, mode, tx, stop, credits));
        })?;
    let (w, h, fps, _) = profile(mode);
    let mut mux = ffmpeg()?
        .stdin(Stdio::piped())
        .args([
            "-f",
            "h264",
            "-framerate",
            &fps.to_string(),
            "-probesize",
            "32",
            "-analyzeduration",
            "1",
            "-i",
            "pipe:0",
            "-c:v",
            "copy",
            "-an",
            "-flush_packets",
            "1",
            "-f",
            "nut",
            "pipe:1",
        ])
        .spawn()?;
    let mut input = mux.stdin.take().unwrap();
    let mut encoded = Recording {
        input: mux.stdout.take().unwrap(),
        bytes: Vec::new(),
    };
    let marks = Mutex::new(VecDeque::<(Instant, OwnedSemaphorePermit)>::new());
    let pump = async {
        let mut first = true;
        while let Some(frame) = rx.recv().await {
            anyhow::ensure!(
                frame.captured.elapsed() < Duration::from_millis(450),
                "native frame stale before mux"
            );
            {
                let mut pending = marks.lock().unwrap();
                anyhow::ensure!(pending.len() < 4, "native compressed credit invariant");
                pending.push_back((frame.captured, frame.credit));
            }
            let bytes = annexb_delimited(&frame.bytes, first)?;
            first = false;
            timeout(Duration::from_millis(450), input.write_all(&bytes)).await??;
        }
        anyhow::bail!("native encoder returned EOF")
    };
    let (packet_tx, mut packet_rx) = mpsc::channel::<(Instant, Vec<u8>, OwnedSemaphorePermit)>(1);
    let parse = async {
        let mut demux = nut::Demux::default();
        loop {
            demux.frame(&mut encoded).await?;
            anyhow::ensure!(
                demux.width == w && demux.height == h,
                "native NUT dimensions changed"
            );
            let (stamp, credit) = marks
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("native mux emitted unexpected access unit"))?;
            packet_tx
                .send((stamp, std::mem::take(&mut encoded.bytes), credit))
                .await?;
        }
        #[allow(unreachable_code)]
        Ok::<bool, anyhow::Error>(false)
    };
    let (s, mut ack) = c.open_bi().await?;
    let mut s = ResetOnDrop(s);
    s.0.set_priority(-2)?;
    write(&mut s.0, &mode).await?;
    let send = async {
        let mut outstanding = VecDeque::<(Instant, OwnedSemaphorePermit)>::new();
        let mut primed = false;
        loop {
            let budget = if primed {
                Duration::from_millis(450)
            } else {
                Duration::from_secs(2)
            };
            let remaining = outstanding
                .front()
                .map(|(t, _)| budget.saturating_sub(t.elapsed()))
                .unwrap_or(budget);
            tokio::select! {
                biased;
                result=ack.read_u8(),if !outstanding.is_empty()=>{result?;let (stamp, credit)=outstanding.pop_front().unwrap();drop(credit);let elapsed=stamp.elapsed();delay.send_replace(elapsed.saturating_sub(c.rtt()/2).as_millis() as u64);crate::trace("native-capture-ack-us",elapsed.as_micros() as u64);primed=true;}
                _=tokio::time::sleep(remaining),if !outstanding.is_empty()||!primed=>anyhow::bail!("native media deadline"),
                packet=packet_rx.recv(),if outstanding.len()<2=>{
                    let(stamp,bytes,credit)=packet.ok_or_else(||anyhow::anyhow!("native mux ended"))?;
                    anyhow::ensure!(stamp.elapsed()<budget,"native encoded frame stale");
                    timeout(budget.saturating_sub(stamp.elapsed()),s.0.write_all(&bytes)).await??;
                    outstanding.push_back((stamp,credit));
                }
            }
        }
    };
    let watchdog = async {
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            anyhow::ensure!(
                !marks
                    .lock()
                    .unwrap()
                    .front()
                    .is_some_and(|(stamp, _)| stamp.elapsed() > Duration::from_millis(450)),
                "native compressed mux deadline"
            );
        }
        #[allow(unreachable_code)]
        Ok::<bool, anyhow::Error>(false)
    };
    tokio::select! {r=pump=>r,r=parse=>r,r=send=>r,r=worker=>r?,r=watchdog=>r}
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
