use super::*;
use core_graphics::display::CGDisplay;

#[path = "input.rs"]
mod input;

pub(super) fn frame_pipe() -> std::io::Result<(std::fs::File, std::fs::File)> {
    use std::os::fd::OwnedFd;
    let (reader, writer) = std::io::pipe()?;
    Ok((OwnedFd::from(reader).into(), OwnedFd::from(writer).into()))
}

pub(super) fn displays() -> Result<Vec<Display>> {
    let ids = CGDisplay::active_displays().map_err(|e| anyhow::anyhow!("读取显示器失败 {e:?}"))?;
    anyhow::ensure!(!ids.is_empty(), "没有活动显示器");
    Ok(ids
        .into_iter()
        .map(|index| {
            let rect = CGDisplay::new(index).bounds();
            Display {
                index,
                x: rect.origin.x as _,
                y: rect.origin.y as _,
                w: rect.size.width as _,
                h: rect.size.height as _,
            }
        })
        .collect())
}

pub(super) fn input_name() -> Result<u32> {
    anyhow::ensure!(crate::service::screen_access(), "需要屏幕录制权限");
    Ok(CGDisplay::main().id)
}

// SCStream retains this context while its serial output queue is active.
struct Output {
    probe: Option<watch::Sender<bool>>,
    size: (usize, usize),
    color: ColorMode,
    frames: watch::Sender<Captured>,
    failed: watch::Sender<bool>,
    audio: Option<Arc<Mutex<crate::audio::Sender>>>,
}
unsafe extern "C" {
    fn uh_start(
        context: *mut std::ffi::c_void,
        id: u32,
        w: usize,
        h: usize,
        fps: i32,
        cursor: bool,
        audio: bool,
    ) -> *mut std::ffi::c_void;
    fn uh_stop(handle: *mut std::ffi::c_void);
}
struct Stream(*mut std::ffi::c_void);
// The handle is opaque and stop is synchronized by UHOutput.
unsafe impl Send for Stream {}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { uh_stop(self.0) }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn uh_release(ctx: *mut Output) {
    unsafe { drop(Box::from_raw(ctx)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn uh_failure(ctx: *const Output) {
    unsafe { &*ctx }.failed.send_replace(true);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn uh_audio(ctx: *const Output, l: *const f32, r: *const f32, n: usize) {
    let output = unsafe { &*ctx };
    if let Some(probe) = &output.probe {
        let audible = |ptr, count| {
            unsafe { std::slice::from_raw_parts(ptr, count) }
                .iter()
                .any(|x: &f32| x.abs() > 0.001)
        };
        if audible(l, if r.is_null() { 2 * n } else { n }) || (!r.is_null() && audible(r, n)) {
            probe.send_replace(true);
        }
        return;
    }
    let Some(sender) = &output.audio else {
        return;
    };
    let Ok(mut sender) = sender.lock() else {
        return;
    };
    if r.is_null() {
        sender.push(unsafe { std::slice::from_raw_parts(l, n * 2) });
    } else {
        let (l, r) = unsafe {
            (
                std::slice::from_raw_parts(l, n),
                std::slice::from_raw_parts(r, n),
            )
        };
        for (&a, &b) in l.iter().zip(r) {
            sender.push(&[a, b]);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn uh_frame(
    ctx: *const Output,
    y: *const u8,
    ys: usize,
    uv: *const u8,
    uvs: usize,
) {
    let out = unsafe { &*ctx };
    let (w, h) = out.size;
    if out.probe.is_some() || y.is_null() || uv.is_null() || ys < w || uvs < w {
        return;
    }
    let mut frame = Vec::with_capacity(w * h * 3 / 2);
    for (base, stride, rows) in [(y, ys, h), (uv, uvs, h / 2)] {
        for row in 0..rows {
            frame.extend_from_slice(unsafe {
                std::slice::from_raw_parts(base.add(row * stride), w)
            });
        }
    }
    match out.color {
        ColorMode::Gray => frame[w * h..].fill(128),
        ColorMode::True => {}
        color => {
            let mask = if color == ColorMode::Indexed {
                0xe0
            } else {
                0xf8
            };
            for byte in &mut frame {
                *byte &= mask;
            }
        }
    }
    if *out.frames.borrow().1 != frame {
        out.frames.send_replace((Instant::now(), Arc::new(frame)));
    }
}

pub(super) async fn capture(
    c: &Connection,
    mode: Settings,
    screen: Display,
    color: ColorMode,
    rate: u32,
    delay: &watch::Sender<u64>,
    audio: Option<Arc<Mutex<crate::audio::Sender>>>,
) -> Result<()> {
    let (w, h, fps, _) = profile(mode);
    let (frames, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
    let (failed, mut errors) = watch::channel(false);
    let sound = audio.is_some();
    let ctx = Box::new(Output {
        probe: None,
        size: (w, h),
        color,
        frames,
        failed,
        audio,
    });
    let _stream = Stream(unsafe {
        uh_start(
            Box::into_raw(ctx).cast(),
            screen.index,
            w,
            h,
            fps as _,
            mode.target_cursor,
            sound,
        )
    });
    let encoder = if mode.hevc { "libx265" } else { "libx264" };
    tokio::select! {
        _=errors.changed()=>anyhow::bail!("屏幕采集中断"),
        result=async{
            timeout(Duration::from_secs(6),rx.changed()).await??;
            let encoders = if encoder == "libx264" {
                vec!["libx264".into()]
            } else {
                vec![encoder.into(), "libx264".into()]
            };
            encode(c,mode,rate,&encoders,rx,delay).await
        }=>result
    }
}

pub fn test_sound() -> &'static str {
    let (probe, heard) = watch::channel(false);
    let (failed, errors) = watch::channel(false);
    let ctx = Box::new(Output {
        probe: Some(probe),
        failed,
        audio: None,
        frames: watch::channel((Instant::now(), Arc::new(vec![]))).0,
        size: (64, 64),
        color: ColorMode::True,
    });
    let _stream = Stream(unsafe {
        uh_start(
            Box::into_raw(ctx).cast(),
            CGDisplay::main().id,
            64,
            64,
            1,
            false,
            true,
        )
    });
    std::thread::sleep(Duration::from_secs(5));
    if *heard.borrow() {
        "已检测到系统播放声音"
    } else if *errors.borrow() {
        "采集失败，请检查录屏与系统音频权限"
    } else {
        "未检测到声音，请确认正在播放并检查系统音频权限"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_strides_and_duplicate_frames() {
        let (frames, mut rx) = watch::channel((Instant::now(), Arc::new(vec![])));
        let (failed, _) = watch::channel(false);
        let mut output = Output {
            probe: None,
            size: (4, 2),
            color: ColorMode::True,
            frames,
            failed,
            audio: None,
        };
        let y = [16, 17, 18, 19, 0, 0, 20, 21, 22, 23, 0, 0];
        let uv = [110, 150, 120, 140, 0, 0];
        let submit = |ctx: &Output| unsafe { uh_frame(ctx, y.as_ptr(), 6, uv.as_ptr(), 6) };
        submit(&output);
        assert_eq!(
            rx.borrow_and_update().1.as_slice(),
            &[16, 17, 18, 19, 20, 21, 22, 23, 110, 150, 120, 140]
        );
        submit(&output);
        assert!(!rx.has_changed().unwrap());
        output.color = ColorMode::Gray;
        submit(&output);
        assert_eq!(&rx.borrow().1[8..], &[128; 4]);
    }

    #[tokio::test]
    async fn planar_audio_to_opus() -> Result<()> {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let (frames, _) = watch::channel((Instant::now(), Arc::new(vec![])));
        let (failed, _) = watch::channel(false);
        let output = Output {
            probe: None,
            size: (4, 2),
            color: ColorMode::True,
            frames,
            failed,
            audio: Some(Arc::new(Mutex::new(crate::audio::Sender::new(host)?))),
        };
        let l = [0.2; 480];
        let r = [0.0; 480];
        unsafe { uh_audio(&output, l.as_ptr(), r.as_ptr(), 480) };
        let packet = timeout(Duration::from_secs(2), client.read_datagram()).await??;
        assert_eq!(&packet[..4], &[0; 4]);
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
        let mut samples = [0.; 960];
        assert_eq!(
            decoder.decode_float(&packet[4..], &mut samples, false)?,
            480
        );
        assert!(samples.iter().step_by(2).any(|s| s.abs() > 0.01));
        Ok(())
    }
}
