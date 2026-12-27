//! Experimental Windows GPU-only video path. Kept on the native-test entry
//! point until the real-window A/B and desktop-transition/privacy gates pass.
use super::*;
use std::{
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;

#[path = "../../../crates/mobile-controller/src/nut.rs"]
mod nut;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Qsv,
    Nvenc,
    Amf,
}
impl Backend {
    fn filter(self, w: usize, h: usize) -> String {
        match self {
            Self::Qsv => format!(
                "hwmap=derive_device=qsv:mode=read+direct,vpp_qsv=w={w}:h={h}:format=nv12:async_depth=0:out_range=tv:out_color_matrix=bt709:scale_mode=ve"
            ),
            Self::Nvenc | Self::Amf => format!("scale_d3d11=width={w}:height={h}:format=nv12"),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Qsv => "h264_qsv",
            Self::Nvenc => "h264_nvenc",
            Self::Amf => "h264_amf",
        }
    }
    fn encoder_options(self) -> &'static [&'static str] {
        match self {
            Self::Qsv => &["-async_depth", "1", "-look_ahead", "0"],
            Self::Nvenc => &[
                "-rc-lookahead",
                "0",
                "-preset",
                "p2",
                "-tune",
                "ull",
                "-zerolatency",
                "1",
                "-delay",
                "0",
            ],
            Self::Amf => &["-usage", "ultralowlatency", "-async_depth", "1"],
        }
    }
}

fn command(backend: Backend, mode: Settings, index: u32) -> Result<Command> {
    anyhow::ensure!(
        !mode.hevc && !mode.app_media,
        "prototype only supports H264 desktop"
    );
    let (w, h, fps, rate) = profile(mode);
    let duplicated = if std::env::var_os("GDESK_GPU_DUPLICATES").is_some() {
        1
    } else {
        0
    };
    let mut cmd = ffmpeg()?;
    // Ddagrab emits actual D3D11 textures. The direct map is mandatory: fail
    // rather than silently use a system-memory conversion. VPP and encoding
    // remain on the hardware device. Duplicate frames are intentional ONLY
    // in the opt-in duplicate trial to expose start/tail behaviour; idle power is a gate.
    cmd.args([
        "-filter_buffered_frames",
        "2",
        "-f",
        "lavfi",
        "-i",
        &format!("ddagrab=output_idx={index}:framerate={fps}:draw_mouse=0:dup_frames={duplicated}"),
        "-vf",
        &backend.filter(w, h),
        "-fps_mode",
        "passthrough",
        "-c:v",
        backend.name(),
    ]);
    cmd.args(backend.encoder_options());
    cmd.args([
        "-bf",
        "0",
        "-g",
        &(fps * 30).to_string(),
        "-colorspace",
        "bt709",
        "-color_range",
        "tv",
        "-b:v",
        &encoder_target_bitrate(backend.name(), rate),
        "-maxrate",
        &format!("{rate}M"),
        "-bufsize",
        &format!("{}k", encoder_bufsize_kbps(backend.name(), rate, true)),
        "-an",
        "-thread_queue_size",
        "1",
        "-flush_packets",
        "1",
        "-f",
        "nut",
        "pipe:1",
    ]);
    Ok(cmd)
}

// Preserve the existing on-wire NUT byte stream exactly, one encoded access
// unit at a time. This also validates our H264 mobile demux against the new
// source. Never drop compressed dependent frames: retire the whole generation
// if an ACK stalls. Queue at most one parsed access unit and two sent units;
// FFmpeg's internal queues and timestamps remain separate measurement gates.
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
        match Pin::new(&mut self.input).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                self.bytes.extend_from_slice(&buf.filled()[n..]);
                if self.bytes.len() > 8 * 1024 * 1024 {
                    return Poll::Ready(Err(std::io::Error::other("GPU stream packet limit")));
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}
async fn stream(c: &Connection, mode: Settings, backend: Backend, index: u32) -> Result<()> {
    let mut child = command(backend, mode, index)?.spawn()?;
    relay_packets(c, mode, child.stdout.take().unwrap()).await
}
async fn relay_packets(
    c: &Connection,
    mode: Settings,
    output: tokio::process::ChildStdout,
) -> Result<()> {
    let mut input = Recording {
        input: output,
        bytes: Vec::new(),
    };
    let (send, mut receive) = mpsc::channel::<(Instant, Vec<u8>)>(1);
    let producer = async {
        let mut demux = nut::Demux::default();
        loop {
            demux.frame(&mut input).await?;
            let bytes = std::mem::take(&mut input.bytes);
            send.send((Instant::now(), bytes)).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let (tx, mut ack) = c.open_bi().await?;
    let mut tx = ResetOnDrop(tx);
    tx.0.set_priority(-2)?;
    write(&mut tx.0, &mode).await?;
    let consumer = async {
        let mut outstanding = VecDeque::new();
        let mut primed = false;
        loop {
            let remaining = outstanding
                .front()
                .map(|t: &Instant| Duration::from_millis(450).saturating_sub(t.elapsed()))
                .unwrap_or(Duration::from_secs(6));
            tokio::select! {
                biased;
                result=ack.read_u8(),if !outstanding.is_empty()=>{result?;let t=outstanding.pop_front().unwrap();crate::trace("gpu-packet-ack-us",t.elapsed().as_micros() as u64);primed=true;}
                _=tokio::time::sleep(remaining),if !outstanding.is_empty() || !primed=>anyhow::bail!("GPU media ACK deadline"),
                packet=receive.recv(),if outstanding.len()<2=>{
                    let (ready,bytes)=packet.ok_or_else(||anyhow::anyhow!("GPU encoder ended"))?;
                    if primed && ready.elapsed()>Duration::from_millis(150){anyhow::bail!("GPU encoded queue too old")}
                    timeout(if primed{Duration::from_millis(450)}else{Duration::from_secs(6)},tx.0.write_all(&bytes)).await??;
                    outstanding.push_back(ready);
                    crate::trace("gpu-inflight",outstanding.len() as u64);
                }
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {r=producer=>r,r=consumer=>r}
}

// Native MFT proof of concept outputs only compressed Annex-B H.264. FFmpeg
// remuxes compressed bytes, never sees the original GPU texture or raw pixels.
async fn native_stream(
    c: &Connection,
    mode: Settings,
    pid: u32,
    index: u32,
    aud: bool,
) -> Result<()> {
    anyhow::ensure!(
        !mode.hevc && !mode.app_media,
        "native prototype only supports H264 desktop"
    );
    let (w, h, fps, rate) = profile(mode);
    let helper = std::env::var_os("GDESK_GPU_NATIVE_EXE")
        .ok_or_else(|| anyhow::anyhow!("native helper missing"))?;
    let mut capture = Command::new(helper);
    if aud {
        capture.env("GDESK_NATIVE_AUD", "1");
    } else {
        capture.env_remove("GDESK_NATIVE_AUD");
    }
    capture
        .creation_flags(0x08000000)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut native = capture
        .args([
            pid.to_string(),
            "120".into(),
            "--stream".into(),
            index.to_string(),
            w.to_string(),
            h.to_string(),
            fps.to_string(),
            rate.to_string(),
        ])
        .spawn()?;
    let mut raw = native.stdout.take().unwrap();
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
    let output = mux.stdout.take().unwrap();
    tokio::select! {r=tokio::io::copy(&mut raw,&mut input)=>{r?;anyhow::bail!("native capture ended")},r=relay_packets(c,mode,output)=>r}
}

async fn native_rust_stream(c: &Connection, mode: Settings, screen: Display) -> Result<()> {
    let (delay, _) = watch::channel(0);
    super::gpu_native::stream(c, mode, screen, &delay, &watch::channel(0).0)
        .await
        .map(|_| ())
}

#[test]
fn direct_gpu_filter_never_downloads_to_cpu() {
    let qsv = Backend::Qsv.filter(1920, 1080);
    assert!(qsv.contains("mode=read+direct") && qsv.contains("vpp_qsv"));
    for backend in [Backend::Qsv, Backend::Nvenc, Backend::Amf] {
        let graph = backend.filter(1920, 1080);
        assert!(!graph.contains("hwdownload") && !graph.contains("hwupload"));
    }
}

fn foreground_pid() -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
    };
    pid
}
fn wheel(screen: Display, delta: i32, pid: u32) -> Result<()> {
    anyhow::ensure!(foreground_pid() == pid, "Chrome lost focus; stop benchmark");
    anyhow::ensure!(
        mouse(
            Some((screen.x + screen.w / 2, screen.y + screen.h / 2)),
            MOUSEEVENTF_WHEEL,
            delta as u32
        ),
        "wheel injection failed"
    );
    Ok(())
}
fn probe(p: &PanelRef) -> Option<(u64, Instant, Vec<u8>)> {
    let panel = p.lock().unwrap();
    let f = panel.frame.as_ref()?;
    let [w, h] = f.size;
    let mut fingerprint = Vec::with_capacity(1024);
    for y in 0..32 {
        for x in 0..32 {
            fingerprint.push(f.data[(h / 4 + y * h / 64) * w + w / 4 + x * w / 64]);
        }
    }
    Some((panel.decoded, f.decoded_at, fingerprint))
}
fn changed(a: &[u8], b: &[u8]) -> bool {
    a.iter()
        .zip(b)
        .map(|(a, b)| a.abs_diff(*b) as u32)
        .sum::<u32>()
        >= 1024
}
fn percentile(v: &mut [u64], p: f64) -> u64 {
    v.sort_unstable();
    if v.is_empty() {
        0
    } else {
        v[((v.len() as f64 * p).ceil() as usize)
            .saturating_sub(1)
            .min(v.len() - 1)]
    }
}
async fn measure(
    panel: &PanelRef,
    screen: Display,
    pid: u32,
    label: &str,
    seconds: u64,
) -> Result<()> {
    timeout(Duration::from_secs(12), async {
        while probe(panel).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(750)).await;
    let mut pulse = Vec::new();
    for i in 0..12 {
        let (_, _, before) = probe(panel).unwrap();
        let start = Instant::now();
        wheel(screen, if i % 4 < 2 { 77 } else { -77 }, pid)?;
        while start.elapsed() < Duration::from_millis(450) {
            if let Some((_, at, after)) = probe(panel) {
                if at >= start && changed(&before, &after) {
                    pulse.push(at.duration_since(start).as_micros() as u64);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
        tokio::time::sleep(Duration::from_millis(500).saturating_sub(start.elapsed())).await;
    }
    let decoded_before = panel.lock().unwrap().decoded;
    let start = Instant::now();
    let mut next = start;
    let step = Duration::from_secs_f64(1. / 60.);
    let mut prior = probe(panel).unwrap();
    let mut fresh = 0;
    let mut times = Vec::new();
    let mut last = start;
    let mut issued = 0;
    while start.elapsed() < Duration::from_secs(seconds) {
        let now = Instant::now();
        if now >= next {
            wheel(
                screen,
                if (start.elapsed().as_millis() / 1500) % 2 == 0 {
                    22
                } else {
                    -22
                },
                pid,
            )?;
            issued += 1;
            next = if now - next > step {
                now + step
            } else {
                next + step
            };
        }
        if let Some(curr) = probe(panel) {
            if curr.0 != prior.0 && changed(&prior.2, &curr.2) {
                fresh += 1;
                times.push(curr.1.saturating_duration_since(last).as_micros() as u64);
                last = curr.1;
                prior = curr;
            }
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    times.push(Instant::now().saturating_duration_since(last).as_micros() as u64);
    let raw = panel.lock().unwrap().decoded.saturating_sub(decoded_before);
    println!(
        "GPU_AB {label} pulse={}/12 input_decode_p50_us={} input_decode_p95_us={} duration_s={seconds} issued={issued} changed_frames={fresh} frame_gap_p95_us={} longest_gap_us={} continuous_decoded={raw}",
        pulse.len(),
        percentile(&mut pulse, 0.5),
        percentile(&mut pulse, 0.95),
        percentile(&mut times, 0.95),
        times.iter().max().copied().unwrap_or(0)
    );
    Ok(())
}
async fn baseline(c: &Connection, mode: Settings, screen: Display) -> Result<()> {
    let (tx, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
    let (done, worker) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("gpu-ab-baseline".into())
        .spawn(move || {
            let _ = done.send(crate::dxgi::run(
                screen.index,
                (screen.x, screen.y, screen.w, screen.h),
                mode,
                ColorMode::True,
                tx,
            ));
        })?;
    timeout(Duration::from_secs(8), rx.changed()).await??;
    let (delay, _) = watch::channel(0);
    let encoders =
        vec![std::env::var("GDESK_GPU_AB_BASELINE").unwrap_or_else(|_| "h264_qsv".to_owned())];
    tokio::select! {res=encode(c,mode,mode.rate,&encoders,rx,&delay)=>res,r=worker=>{r??;anyhow::bail!("baseline capture ended")}}
}
#[tokio::test]
#[ignore = "requires a real foreground Chrome window; sends scroll input"]
async fn real_chrome_gpu_direct_ab() -> Result<()> {
    let pid: u32 = std::env::var("GDESK_TEST_CHROME_PID")?.parse()?;
    let seconds: u64 = std::env::var("GDESK_GPU_AB_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6);
    anyhow::ensure!(foreground_pid() == pid, "Chrome must stay foreground");
    let screen = displays()?
        .into_iter()
        .find(|d| d.index == 0)
        .ok_or_else(|| anyhow::anyhow!("output 0 unavailable"))?;
    let mode = Settings {
        size: 5,
        fps: 60,
        rate: 12,
        ..Default::default()
    }
    .for_screen(screen);
    let order = match std::env::var("GDESK_GPU_AB_ORDER").as_deref() {
        Ok("AB") => vec![false, true],
        Ok("BA") => vec![true, false],
        _ => vec![false, true, true, false],
    };
    for (i, zero) in order.into_iter().enumerate() {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        panel.lock().unwrap().video.software = true;
        let label = format!(
            "{}-{}",
            i + 1,
            if zero {
                if std::env::var_os("GDESK_GPU_IN_PROCESS").is_some() {
                    "Rust-Native-GPU"
                } else if std::env::var_os("GDESK_GPU_NATIVE_EXE").is_some() {
                    "Native-GPU"
                } else {
                    "FFmpeg-GPU"
                }
            } else {
                "CPU-readback"
            }
        );
        let sending = async {
            if zero {
                if std::env::var_os("GDESK_GPU_IN_PROCESS").is_some() {
                    native_rust_stream(&host, mode, screen).await
                } else if std::env::var_os("GDESK_GPU_NATIVE_EXE").is_some() {
                    native_stream(
                        &host,
                        mode,
                        pid,
                        screen.index,
                        std::env::var_os("GDESK_NATIVE_AUD").is_some(),
                    )
                    .await
                } else {
                    stream(&host, mode, Backend::Qsv, screen.index).await
                }
            } else {
                baseline(&host, mode, screen).await
            }
        };
        tokio::select! {r=sending=>{r?;anyhow::bail!("sender stopped")},r=render(&client,&panel)=>{r?;anyhow::bail!("renderer stopped")},r=measure(&panel,screen,pid,&label,seconds)=>r?}
        host.close(0u32.into(), b"test complete");
        client.close(0u32.into(), b"test complete");
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    Ok(())
}
