//! Small NUT v3 writer for a single, low-delay H.264 stream.
//!
//! Android supplies an Annex B access unit per MediaCodec output buffer and
//! the SPS/PPS as out-of-band codec-specific data. This container is the same
//! one consumed by the desktop decoder and mobile `nut::Demux`. No transcoding
//! or dependency on a bundled FFmpeg executable is needed on the host.
//! Start a fresh stream on a format change; do not append new dimensions to
//! an existing generation.

use anyhow::{Result, ensure};

const MAIN: u64 = 0x4E4D_7A56_1F5F_04AD;
const STREAM: u64 = 0x4E53_1140_5BF2_F9DB;
const SYNC: u64 = 0x4E4B_E4AD_EECA_4569;

const MAX_DISTANCE: u64 = 32_767;
const MAX_FRAME: usize = 4 * 1024 * 1024;
const MAX_CSD: usize = 64 * 1024;
const KEY: u64 = 1;
const EXPLICIT_PTS_SIZE_CRC: u64 = 8 | 32 | 64;
const INVALID: u64 = 8192;

fn var(out: &mut Vec<u8>, value: u64) {
    let mut shift = (63 - (value | 1).leading_zeros()) / 7 * 7;
    while shift != 0 {
        out.push(0x80 | ((value >> shift) as u8 & 0x7f));
        shift -= 7;
    }
    out.push(value as u8 & 0x7f);
}

fn fields(out: &mut Vec<u8>, values: &[u64]) {
    for &v in values {
        var(out, v);
    }
}

// NUT uses the forward (non-reflected) CRC-32, initial state 0, no final xor.
// Only small headers are checksummed, never the encoded video payload.
fn crc(bytes: &[u8]) -> [u8; 4] {
    let mut s = 0u32;
    for b in bytes {
        s ^= (*b as u32) << 24;
        for _ in 0..8 {
            s = (s << 1) ^ (0x04c1_1db7 & 0u32.wrapping_sub(s >> 31));
        }
    }
    s.to_be_bytes()
}

fn packet(out: &mut Vec<u8>, code: u64, body: &[u8]) {
    let start = out.len();
    out.extend_from_slice(&code.to_be_bytes());
    let forward = body.len() + 4;
    var(out, forward as u64);
    if forward > 4096 {
        out.extend_from_slice(&crc(&out[start..]));
    }
    out.extend_from_slice(body);
    out.extend_from_slice(&crc(body));
}

// Return the first header byte following an Annex B prefix, accepting the
// optional leading zero bytes allowed before the first start code.
fn first_header(bytes: &[u8]) -> Option<usize> {
    let one = bytes.iter().position(|&byte| byte != 0)?;
    (one >= 2 && bytes[one] == 1 && one + 1 < bytes.len()).then_some(one + 1)
}

fn has_nal(bytes: &[u8], accept: impl Fn(u8) -> bool) -> bool {
    let Some(mut h) = first_header(bytes) else {
        return false;
    };
    loop {
        let header = bytes[h];
        if header & 0x80 != 0 || h + 1 >= bytes.len() {
            return false;
        }
        if accept(header & 31) {
            return true;
        }
        // Input is bounded. For ordinary video, the first VCL header already
        // passes and we need not scan/copy the large picture just to classify it.
        let Some(rel) = bytes[h + 1..].windows(3).position(|p| p == [0, 0, 1]) else {
            return false;
        };
        h += rel + 4;
        if h >= bytes.len() {
            return false;
        }
    }
}

pub(super) struct Mux {
    pts: u64,
    offset: u64,
    last_sync: u64,
    last_key_sync: u64,
}

impl Mux {
    pub(super) fn new(w: u32, h: u32, fps: u32, csd: &[u8]) -> Result<(Self, Vec<u8>)> {
        ensure!(
            (1..=4096).contains(&w) && (1..=4096).contains(&h),
            "unsupported H.264 dimensions"
        );
        ensure!((1..=240).contains(&fps), "unsupported capture frame rate");
        ensure!(
            csd.len() <= MAX_CSD && has_nal(csd, |t| t == 7) && has_nal(csd, |t| t == 8),
            "expected bounded Annex B SPS and PPS"
        );
        let mut out = Vec::with_capacity(csd.len() + 128);
        out.extend_from_slice(b"nut/multimedia container\0");
        let mut main = Vec::new();
        fields(&mut main, &[3, 1, MAX_DISTANCE, 1, 1, fps.into()]);
        // code 0 invalid; 1=P, 2=key, both stream 0 with size divisor 1;
        // codes 3..255 invalid, skipping 0x4e (reserved startcode prefix).
        fields(
            &mut main,
            &[
                INVALID,
                0,
                EXPLICIT_PTS_SIZE_CRC,
                0,
                EXPLICIT_PTS_SIZE_CRC | KEY,
                0,
            ],
        );
        fields(&mut main, &[INVALID, 6, 0, 1, 0, 0, 0, 252]);
        var(&mut main, 0); // no elision prefixes
        packet(&mut out, MAIN, &main);

        let mut stream = Vec::with_capacity(csd.len() + 32);
        fields(&mut stream, &[0, 0, 4]); // stream id, video, fourcc length
        stream.extend_from_slice(b"H264");
        // time base 0; 8-bit low PTS; max PTS distance; no B-frame delay; flags.
        fields(&mut stream, &[0, 8, fps.into(), 0, 0, csd.len() as u64]);
        stream.extend_from_slice(csd);
        fields(&mut stream, &[w.into(), h.into(), 1, 1, 0]);
        packet(&mut out, STREAM, &stream);
        let writer = Self {
            pts: 0,
            offset: out.len() as u64,
            last_sync: 0,
            last_key_sync: 0,
        };
        Ok((writer, out))
    }

    pub(super) fn frame(&mut self, key: bool, annex_b: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            annex_b.len() <= MAX_FRAME
                && has_nal(annex_b, |t| if key { t == 5 } else { (1..=5).contains(&t) }),
            "invalid or oversized Annex B H.264 access unit"
        );
        ensure!(self.pts != 0 || key, "new video generation requires IDR");
        let mut out = Vec::with_capacity(annex_b.len() + 64);
        if key || self.offset - self.last_sync + annex_b.len() as u64 + 32 >= MAX_DISTANCE {
            let mut sync = Vec::with_capacity(16);
            // One stream/time base, so timestamp_tt = nominal frame number.
            let back = if self.pts == 0 {
                0
            } else {
                (self.offset - self.last_key_sync) / 16
            };
            fields(&mut sync, &[self.pts, back]);
            packet(&mut out, SYNC, &sync);
            self.last_sync = self.offset;
            if key {
                self.last_key_sync = self.offset;
            }
        }
        let start = out.len();
        out.push(if key { 2 } else { 1 });
        var(&mut out, self.pts & 255);
        var(&mut out, annex_b.len() as u64);
        out.extend_from_slice(&crc(&out[start..]));
        out.extend_from_slice(annex_b);
        self.pts += 1;
        self.offset += out.len() as u64;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_before_advancing_state() {
        let csd: &[u8] = &[0, 0, 0, 1, 0x67, 0x11, 0, 0, 1, 0x68, 0x80];
        for (w, h, fps) in [(0, 20, 25), (10, 4097, 25), (10, 20, 0), (10, 20, 241)] {
            assert!(Mux::new(w, h, fps, csd).is_err());
        }
        for bad in [vec![], csd[..6].to_vec(), vec![1; MAX_CSD + 1]] {
            assert!(Mux::new(320, 240, 30, &bad).is_err());
        }
        let (mut m, _) = Mux::new(320, 240, 30, csd).unwrap();
        let idr = [0, 0, 0, 1, 0x65, 0x80];
        let non = [0, 0, 1, 0x41, 0x80];
        for (key, au) in [
            (false, non.as_slice()),
            (true, non.as_slice()),
            (true, csd),
            (true, &[][..]),
            (true, &[0, 0, 0, 2, 0x65, 0x80][..]),
            (true, &[0, 0, 1, 0x65][..]),
        ] {
            assert!(m.frame(key, au).is_err());
            assert_eq!(m.pts, 0);
        }
        assert!(m.frame(true, &vec![0; MAX_FRAME + 1]).is_err());
        m.frame(true, &idr).unwrap();
        m.frame(false, &non).unwrap();
        assert_eq!(m.pts, 2);
        // ff_crc04C11DB7 layout: appending emitted CRC yields remainder 0.
        let mut packet_data = vec![0x96, 1, 0x82, 9];
        packet_data.extend_from_slice(&crc(&packet_data));
        assert_eq!(crc(&packet_data), [0; 4]);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    mod interoperability {
        use super::*;
        use crate::nut::Demux;
        use std::io::Write;
        use std::process::{Command, Stdio};

        fn pipe(bin: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
            let mut child = Command::new(bin)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let out = std::thread::scope(|s| {
                let writer = s.spawn(move || stdin.write_all(input));
                let out = child.wait_with_output().unwrap();
                assert!(
                    out.status.success(),
                    "{bin}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                writer.join().unwrap().unwrap();
                out
            });
            assert!(
                out.stderr.is_empty(),
                "{bin}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        }

        async fn check_generation(w: u32, h: u32, fps: u32, n: usize, large: bool) {
            let mut filter = format!("testsrc2=size={w}x{h}:rate={fps}");
            if large {
                filter.push_str(",noise=alls=65:allf=t+u");
            }
            let reference = pipe(
                "ffmpeg",
                &[
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    &filter,
                    "-an",
                    "-frames:v",
                    &n.to_string(),
                    "-pix_fmt",
                    "yuv420p",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-threads",
                    "1",
                    "-g",
                    "17",
                    "-crf",
                    if large { "1" } else { "22" },
                    "-bf",
                    "0",
                    "-f",
                    "nut",
                    "pipe:1",
                ],
                &[],
            );
            let mut rd = reference.as_slice();
            let mut d = Demux::default();
            let mut first = d.frame(&mut rd).await.unwrap();
            let mut csd = d.config.clone();
            if large {
                // Exercise the independent startcode/header CRC required by NUT
                // when a stream-header packet is >4KiB, using an AVC filler NAL.
                csd.extend_from_slice(&[0, 0, 1, 12]);
                csd.resize(csd.len() + 4800, 255);
                csd.push(0x80);
            }
            let (mut m, mut stream) = Mux::new(w, h, fps, &csd).unwrap();
            let mut aus = Vec::new();
            for i in 0..n {
                let au = if i == 0 {
                    std::mem::take(&mut first)
                } else {
                    d.frame(&mut rd).await.unwrap()
                };
                let key = has_nal(&au, |t| t == 5);
                let chunk = m.frame(key, &au).unwrap();
                if i == 0 {
                    assert!(key);
                }
                stream.extend_from_slice(&chunk);
                aus.push(au);
            }
            let max = aus.iter().map(Vec::len).max().unwrap();
            if large {
                assert!(max > 2 * MAX_DISTANCE as usize);
            }

            let mut our_reader = Demux::default();
            let mut input = stream.as_slice();
            for original in &aus {
                assert_eq!(our_reader.frame(&mut input).await.unwrap(), *original);
            }
            assert!(input.is_empty());
            assert_eq!(our_reader.config, csd);
            assert_eq!(
                (our_reader.width, our_reader.height),
                (w as usize, h as usize)
            );
            let info = pipe(
                "ffprobe",
                &[
                    "-v",
                    "error",
                    "-f",
                    "nut",
                    "-select_streams",
                    "v:0",
                    "-count_frames",
                    "-show_entries",
                    "stream=codec_name,width,height,nb_read_frames,time_base:packet=pts,flags",
                    "-show_packets",
                    "-of",
                    "json",
                    "pipe:0",
                ],
                &stream,
            );
            let info: serde_json::Value = serde_json::from_slice(&info).unwrap();
            let desc = &info["streams"][0];
            assert_eq!(desc["codec_name"], "h264");
            assert_eq!(desc["width"], w);
            assert_eq!(desc["height"], h);
            assert_eq!(desc["time_base"], format!("1/{fps}"));
            assert_eq!(desc["nb_read_frames"], n.to_string());
            let packets = info["packets"].as_array().unwrap();
            assert_eq!(packets.len(), n);
            for (i, packet) in packets.iter().enumerate() {
                assert_eq!(packet["pts"], i as u64);
                assert_eq!(
                    packet["flags"].as_str().unwrap().contains('K'),
                    has_nal(&aus[i], |t| t == 5)
                );
            }
            let raw_args = [
                "-v",
                "error",
                "-threads",
                "1",
                "-f",
                "nut",
                "-i",
                "pipe:0",
                "-an",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "pipe:1",
            ];
            let actual = pipe("ffmpeg", &raw_args, &stream);
            let original = pipe("ffmpeg", &raw_args, &reference);
            assert_eq!(actual.len(), n * w as usize * h as usize * 3);
            assert!(
                actual == original,
                "decoded RGB differs from original codec output"
            );
            assert!(
                actual
                    .chunks_exact(3)
                    .any(|p| p[0].saturating_sub(p[2]) > 60)
            );
            assert!(
                actual
                    .chunks_exact(3)
                    .any(|p| p[2].saturating_sub(p[0]) > 60)
            );
            println!(
                "{w}x{h}@{fps}: {n} decoded frames, RGB bytes={} byte-identical, max AU={} bytes",
                actual.len(),
                max
            );
        }

        #[tokio::test]
        async fn portrait_landscape_wrap_and_large_frames() {
            // Rotation creates an independent NUT stream, including new CSD/dimensions/PTS.
            check_generation(96, 64, 30, 260, false).await; // includes low-PTS wrap
            check_generation(64, 96, 60, 15, false).await;
            check_generation(640, 360, 30, 3, true).await;
        }
    }
}
