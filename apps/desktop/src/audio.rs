use super::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus::{Application, Channels, Decoder, Encoder};
use quinn::Connection;
use std::collections::VecDeque;
pub struct Audio {
    _stop: std::sync::mpsc::Sender<()>,
}
impl Audio {
    pub fn start(conn: Connection, playback: bool) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let runtime = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let _guard = runtime.enter();
            loop {
                if conn.close_reason().is_some() {
                    return;
                }
                let (failed, errors) = std::sync::mpsc::channel();
                let stream = open(conn.clone(), playback, failed);
                if let Ok((stream, pump)) = stream {
                    let _ = stream.play();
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
        Self { _stop: tx }
    }
}
fn open(
    c: Connection,
    play: bool,
    failed: std::sync::mpsc::Sender<()>,
) -> Result<(cpal::Stream, Option<tokio::task::JoinHandle<()>>)> {
    let dev = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("无音频设备"))?;
    let cfg = cpal::StreamConfig {
        channels: 2,
        sample_rate: cpal::SampleRate(48000),
        buffer_size: cpal::BufferSize::Default,
    };
    let onerr = move |_| {
        let _ = failed.send(());
    };
    if play {
        let queue = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(960 * 10)));
        let samples = queue.clone();
        let mut primed = false;
        let stream = dev.build_output_stream(
            &cfg,
            move |out: &mut [f32], _| {
                out.fill(0.);
                if let Ok(mut q) = samples.try_lock() {
                    if !primed && q.len() < 960 {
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
        let task = tokio::spawn(async move {
            let mut pcm = [0f32; 960];
            let mut previous = None;
            while let Ok(bytes) = c.read_datagram().await {
                if bytes.len() < 5 {
                    continue;
                }
                let seq = u32::from_be_bytes(bytes[..4].try_into().unwrap());
                if previous.is_some_and(|x| seq <= x) {
                    continue;
                }
                previous = Some(seq);
                if let Ok(n) = decoder.decode_float(&bytes[4..], &mut pcm, false) {
                    let mut q = queue.lock().unwrap();
                    // Discard stale whole stereo blocks before playback falls behind.
                    while q.len() > 960 * 3 {
                        q.drain(..960);
                    }
                    q.extend(&pcm[..n * 2]);
                }
            }
        });
        Ok((stream, Some(task)))
    } else {
        let mut sender = Sender::new(c)?;
        let stream = dev.build_input_stream(
            &cfg,
            move |samples: &[f32], _| sender.push(samples),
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

pub struct Sender {
    conn: Connection,
    enc: Encoder,
    block: [f32; 960],
    used: usize,
    seq: u32,
}
impl Sender {
    pub fn new(conn: Connection) -> Result<Self> {
        let mut enc = Encoder::new(48000, Channels::Stereo, Application::LowDelay)?;
        enc.set_bitrate(opus::Bitrate::Bits(96000))?;
        Ok(Self {
            conn,
            enc,
            block: [0.; 960],
            used: 0,
            seq: 0,
        })
    }
    pub fn push(&mut self, samples: &[f32]) {
        for &x in samples {
            self.block[self.used] = x;
            self.used += 1;
            if self.used == self.block.len() {
                self.used = 0;
                let mut packet = [0u8; 1100];
                packet[..4].copy_from_slice(&self.seq.to_be_bytes());
                self.seq = self.seq.wrapping_add(1);
                if let Ok(n) = self.enc.encode_float(&self.block, &mut packet[4..]) {
                    let _ = self.conn.send_datagram(packet[..4 + n].to_vec().into());
                }
            }
        }
    }
}
