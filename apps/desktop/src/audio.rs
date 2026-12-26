use super::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus::{Application, Channels, Decoder, Encoder};
use quinn::Connection;
use std::collections::VecDeque;
pub struct Audio {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Audio {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            // A system permission prompt or a stalled device must not block
            // a video hot-switch or the session close indefinitely.
            let until=Instant::now()+Duration::from_millis(250);
            while !thread.is_finished() && Instant::now()<until {std::thread::sleep(Duration::from_millis(5));}
            if thread.is_finished(){let _=thread.join();}
        }
    }
}
#[cfg(windows)]
mod endpoint;
#[cfg(target_os = "macos")]
mod tap;

#[derive(Default)]
pub struct HostAudio {
    stream: Option<Audio>,
    both: Option<bool>,
}
impl HostAudio {
    pub fn set(&mut self, conn: &Connection, enabled: bool, both: bool) {
        if enabled && self.both == Some(both) { return; }
        self.stream = None;
        self.both = None;
        if enabled {
            self.stream = Some(Audio::capture(conn.clone(), both));
            self.both = Some(both);
        }
    }
}
#[cfg(windows)]
pub fn restore_helper() -> bool { endpoint::restore_helper() }
#[cfg(windows)]
pub fn test_loopback()->Result<()> {endpoint::test_loopback()}
#[cfg(windows)]
pub fn test_crash_restore()->Result<()> {endpoint::test_crash_restore()}
#[cfg(windows)]
pub fn test_crash_child()->Result<()> {endpoint::test_crash_child()}
pub fn playback_modes_supported()->bool {
    #[cfg(windows)] {true}
    #[cfg(target_os="macos")] {tap::supported()}
}
impl Audio {
    pub fn start(conn: Connection, playback: bool) -> Self {
        Self::start_inner(conn, playback, true)
    }
    pub fn capture(conn: Connection, both: bool) -> Self {
        Self::start_inner(conn, false, both)
    }
    fn start_inner(conn: Connection, playback: bool, both: bool) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let runtime = tokio::runtime::Handle::current();
        let thread = std::thread::spawn(move || {
            let _guard = runtime.enter();
            #[cfg(target_os = "macos")]
            if !playback {
                tap::run(conn, both, rx);
                return;
            }
            loop {
                if conn.close_reason().is_some() {
                    return;
                }
                let (failed, errors) = std::sync::mpsc::channel();
                let stream = open(conn.clone(), playback, failed);
                if let Ok((stream, pump)) = stream {
                    if stream.play().is_err() { if let Some(t)=pump {t.abort();} return; }
                    // Never change host output before a loopback stream is running.
                    #[cfg(windows)]
                    let _mute = if !playback && !both {
                        match endpoint::Mute::new() {
                            Ok(guard) => Some(guard),
                            Err(error) => { eprintln!("GDesk: unable to mute local audio: {error:#}"); return; }
                        }
                    } else { None };
                    while errors.try_recv().is_err() && conn.close_reason().is_none() {
                        if rx.recv_timeout(Duration::from_millis(100))
                            != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        {
                            if let Some(t) = pump {
                                t.abort();
                            }
                            return;
                        }
                    }
                    if let Some(t) = pump {
                        t.abort();
                    }
                }
                if rx.recv_timeout(Duration::from_secs(2))
                    != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    return;
                }
            }
        });
        Self { stop: Some(tx), thread: Some(thread) }
    }
}
fn convert_from_48k_stereo(src: &[f32], dst_rate: u32, dst_ch: usize, out: &mut Vec<f32>) {
    out.clear();
    let src_frames = src.len() / 2;
    if src_frames == 0 || dst_ch == 0 || dst_rate == 0 {
        return;
    }
    if dst_rate == 48_000 && dst_ch == 2 {
        out.extend_from_slice(&src[..src_frames * 2]);
        return;
    }
    let dst_frames = ((src_frames as u64 * dst_rate as u64 + 24_000) / 48_000).max(1) as usize;
    out.reserve(dst_frames * dst_ch);
    let ratio = 48_000.0 / dst_rate as f64;
    for i in 0..dst_frames {
        let pos = i as f64 * ratio;
        let idx = (pos as usize).min(src_frames - 1);
        let next = (idx + 1).min(src_frames - 1);
        let frac = (pos - idx as f64) as f32;
        let l = src[idx * 2] * (1.0 - frac) + src[next * 2] * frac;
        let r = src[idx * 2 + 1] * (1.0 - frac) + src[next * 2 + 1] * frac;
        if dst_ch == 1 {
            out.push(0.5 * (l + r));
        } else {
            out.push(l);
            out.push(r);
            for _ in 2..dst_ch {
                out.push(0.0);
            }
        }
    }
}

fn convert_to_48k_stereo(src: &[f32], src_rate: u32, src_ch: usize, out: &mut Vec<f32>) {
    out.clear();
    if src_ch == 0 || src_rate == 0 {
        return;
    }
    let src_frames = src.len() / src_ch;
    if src_frames == 0 {
        return;
    }
    if src_rate == 48_000 && src_ch == 2 {
        out.extend_from_slice(&src[..src_frames * 2]);
        return;
    }
    let dst_frames =
        ((src_frames as u64 * 48_000 + src_rate as u64 / 2) / src_rate as u64).max(1) as usize;
    out.reserve(dst_frames * 2);
    let ratio = src_rate as f64 / 48_000.0;
    for i in 0..dst_frames {
        let pos = i as f64 * ratio;
        let idx = (pos as usize).min(src_frames - 1);
        let next = (idx + 1).min(src_frames - 1);
        let frac = (pos - idx as f64) as f32;
        let sample = |frame: usize, ch: usize| src[frame * src_ch + ch];
        let l = sample(idx, 0) * (1.0 - frac) + sample(next, 0) * frac;
        let r = if src_ch >= 2 {
            sample(idx, 1) * (1.0 - frac) + sample(next, 1) * frac
        } else {
            l
        };
        out.push(l);
        out.push(r);
    }
}

const MAX_CAPTURE_QUEUE_AGE: Duration = Duration::from_millis(40);
fn capture_chunk_is_fresh(captured: Instant, now: Instant) -> bool {
    now.saturating_duration_since(captured) <= MAX_CAPTURE_QUEUE_AGE
}

#[test]
fn delayed_audio_chunks_are_not_replayed() {
    let captured = Instant::now();
    assert!(capture_chunk_is_fresh(captured, captured + Duration::from_millis(30)));
    assert!(!capture_chunk_is_fresh(captured, captured + Duration::from_millis(100)));
}

fn open(
    c: Connection,
    play: bool,
    failed: std::sync::mpsc::Sender<()>,
) -> Result<(cpal::Stream, Option<tokio::task::JoinHandle<()>>)> {
    let dev = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("无音频设备"))?;
    let (channels, sample_rate) = dev
        .default_output_config()
        .map(|d| (d.channels().clamp(1, 8), d.sample_rate().0.clamp(8_000, 192_000)))
        .unwrap_or((2, 48_000));
    let cfg = cpal::StreamConfig {
        channels,
        sample_rate: cpal::SampleRate(sample_rate),
        buffer_size: cpal::BufferSize::Default,
    };
    let onerr = move |_| {
        let _ = failed.send(());
    };
    if play {
        let block_samples = ((sample_rate as usize / 100).max(1)) * channels as usize;
        let queue = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(
            block_samples * 10,
        )));
        let samples = queue.clone();
        let mut primed = false;
        let stream = dev.build_output_stream(
            &cfg,
            move |out: &mut [f32], _| {
                out.fill(0.);
                if let Ok(mut q) = samples.try_lock() {
                    if !primed && q.len() < block_samples {
                        return;
                    }
                    primed = true;
                    for s in out {
                        if let Some(x) = q.pop_front() {
                            *s = x
                        } else {
                            primed = false;
                            break;
                        }
                    }
                }
            },
            onerr,
            None,
        )?;
        let mut decoder = Decoder::new(48000, Channels::Stereo)?;
        let dst_ch = channels as usize;
        let task = tokio::spawn(async move {
            let mut pcm = [0f32; 960];
            let mut converted = Vec::with_capacity(block_samples * 2);
            let mut previous: Option<u32> = None;
            while let Ok(bytes) = c.read_datagram().await {
                if bytes.len() < 5 {
                    continue;
                }
                let seq = u32::from_be_bytes(bytes[..4].try_into().unwrap());
                if previous.is_some_and(|x| {
                    let diff = seq.wrapping_sub(x);
                    diff == 0 || diff >= 0x8000_0000
                }) {
                    continue;
                }
                previous = Some(seq);
                if let Ok(n) = decoder.decode_float(&bytes[4..], &mut pcm, false) {
                    convert_from_48k_stereo(&pcm[..n * 2], sample_rate, dst_ch, &mut converted);
                    let mut q = queue.lock().unwrap();
                    // Discard stale whole blocks before playback falls behind.
                    while q.len() > block_samples * 3 {
                        let drop_n = block_samples.min(q.len());
                        q.drain(..drop_n);
                    }
                    q.extend(&converted);
                }
            }
        });
        Ok((stream, Some(task)))
    } else {
        let mut sender = Sender::new(c)?;
        let (pcm_tx, pcm_rx) = std::sync::mpsc::sync_channel::<(Instant, Vec<f32>)>(4);
        let src_ch = channels as usize;
        let _ = std::thread::Builder::new()
            .name("gdesk-audio-enc".into())
            .spawn(move || {
                let mut converted = Vec::with_capacity(1920);
                while let Ok((captured, chunk)) = pcm_rx.recv() {
                    if !capture_chunk_is_fresh(captured, Instant::now()) {
                        // Do not combine a pre-stall partial block with fresh audio.
                        sender.used = 0;
                        continue;
                    }
                    convert_to_48k_stereo(&chunk, sample_rate, src_ch, &mut converted);
                    sender.push(&converted);
                }
            })?;
        let stream = dev.build_input_stream(
            &cfg,
            move |samples: &[f32], _| {
                let _ = pcm_tx.try_send((Instant::now(), samples.to_vec()));
            },
            onerr,
            None,
        )?;
        Ok((stream, None))
    }
}
#[test]
fn opus_roundtrip() {
    let mut enc = Encoder::new(48000, Channels::Stereo, Application::LowDelay).unwrap();
    let mut dec = Decoder::new(48000, Channels::Stereo).unwrap();
    let mut data = [0; 1100];
    let n = enc.encode_float(&[0.1; 960], &mut data).unwrap();
    assert_eq!(
        dec.decode_float(&data[..n], &mut [0.; 960], false).unwrap(),
        480
    );
}

#[test]
fn audio_channel_and_rate_conversion() {
    let mut out = Vec::new();
    let mono_44k = vec![0.5f32; 441];
    convert_to_48k_stereo(&mono_44k, 44_100, 1, &mut out);
    assert_eq!(out.len(), 960);
    assert!((out[0] - 0.5).abs() < 1e-4 && (out[1] - 0.5).abs() < 1e-4);

    let mut back = Vec::new();
    convert_from_48k_stereo(&out, 44_100, 1, &mut back);
    assert_eq!(back.len(), 441);
    assert!((back[0] - 0.5).abs() < 1e-4);
}

pub struct Sender {
    conn: Connection,
    enc: Encoder,
    block: [f32; 960],
    used: usize,
}
static AUDIO_SEQUENCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
impl Sender {
    pub fn new(conn: Connection) -> Result<Self> {
        let mut enc = Encoder::new(48000, Channels::Stereo, Application::LowDelay)?;
        enc.set_bitrate(opus::Bitrate::Bits(96000))?;
        Ok(Self {
            conn,
            enc,
            block: [0.; 960],
            used: 0,
        })
    }
    pub fn push(&mut self, samples: &[f32]) {
        for &x in samples {
            self.block[self.used] = x;
            self.used += 1;
            if self.used == self.block.len() {
                self.used = 0;
                let mut packet = [0u8; 1100];
                let seq=AUDIO_SEQUENCE.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                packet[..4].copy_from_slice(&seq.to_be_bytes());
                if let Ok(n) = self.enc.encode_float(&self.block, &mut packet[4..]) {
                    let _ = self.conn.send_datagram(packet[..4 + n].to_vec().into());
                }
            }
        }
    }
}
