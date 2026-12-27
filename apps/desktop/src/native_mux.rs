//! An asynchronous hardware MFT returns complete access units. Packetize each
//! one immediately, including an isolated final update, without an H264 parser
//! that may need to read into the next picture to discover a boundary.
use crate::host_nut::Mux;
use anyhow::{Result, ensure};

/// In an Annex B access unit, a long, unescaped run of zero bytes after
/// the last NAL is trailing_zero_8bits (H.264 Annex B.1), not coded
/// pixels. Intel's CBR MFT sometimes pads each picture to its nominal size
/// this way. Keep up to two trailing zeros conservatively; never remove
/// any nonzero byte, start code, emulation-prevention byte or internal
/// NAL payload. A non-Annex-B or malformed sample stays unchanged.
pub(super) fn without_excess_trailing_zeros(au: &[u8]) -> &[u8] {
    if !au.ends_with(&[0, 0, 0]) {
        return au;
    }
    let prefix = if au.starts_with(&[0, 0, 0, 1]) { 4 }
        else if au.starts_with(&[0, 0, 1]) { 3 }
        else { return au };
    // Require a nonzero payload byte after the first NAL header.
    let Some(last) = au.iter().rposition(|&b| b != 0) else { return au };
    if last <= prefix {
        return au;
    }
    &au[..last + 3]
}

#[derive(Default)]
pub(super) struct NativeMux(Option<Mux>);

impl NativeMux {
    pub(super) fn packet(
        &mut self,
        (w, h, fps, _): (usize, usize, u32, u32),
        au: &[u8],
        sequence_header: &[u8],
    ) -> Result<Vec<u8>> {
        let mut config = Vec::new();
        let mut rest = au;
        let key = loop {
            // Annex B permits both 3- and 4-byte prefixes and leading zeroes.
            let one = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
            ensure!(
                one >= 2 && one + 2 < rest.len() && rest[one] == 1,
                "missing Annex B picture"
            );
            let nal = &rest[one + 1..];
            ensure!(nal[0] & 0x80 == 0, "invalid NAL header");
            let kind = nal[0] & 31;
            // Don't scan the slice payload on the common P-frame path.
            if (1..=5).contains(&kind) {
                break kind == 5;
            }
            let next = nal
                .windows(3)
                .position(|x| x == [0, 0, 1])
                .ok_or_else(|| anyhow::anyhow!("MFT sample has no picture"))?;
            if self.0.is_none() && matches!(kind, 7 | 8) {
                let end = if next > 0 && nal[next - 1] == 0 {
                    next - 1
                } else {
                    next
                };
                ensure!(
                    end >= 2 && config.len() + 4 + end <= 65536,
                    "invalid MFT parameter set"
                );
                config.extend_from_slice(&[0, 0, 0, 1]);
                config.extend_from_slice(&nal[..end]);
            }
            rest = &nal[next..];
        };
        if let Some(mux) = &mut self.0 {
            return mux.frame(key, au);
        }
        // Prefer in-band parameters from this very IDR. The shared mux
        // validates both SPS and PPS, including the out-of-band fallback.
        let config = if config.is_empty() {
            sequence_header
        } else {
            &config
        };
        let (mut mux, mut header) = Mux::new(w as u32, h as u32, fps, config)?;
        header.extend_from_slice(&mux.frame(key, au)?);
        self.0 = Some(mux);
        Ok(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_padding_is_removed_without_touching_payload() {
        let picture = [0,0,0,1,0x65,0x42,0,0,3,0,0,3,0x80];
        let mut padded = picture.to_vec();
        padded.resize(picture.len() + 20_000, 0);
        let trimmed = without_excess_trailing_zeros(&padded);
        assert_eq!(&trimmed[..picture.len()], &picture);
        assert_eq!(&trimmed[picture.len()..], &[0,0]);
        assert_eq!(without_excess_trailing_zeros(trimmed), trimmed);
        let mut other = vec![0,0,1,0x61,0x53,0,0,0,1,0x06,0x80,0,0,0,0,0];
        let expected = other[..13].to_vec();
        assert_eq!(without_excess_trailing_zeros(&other), expected);
        other.resize(32,0);
        assert_eq!(without_excess_trailing_zeros(&other), expected);
        for invalid in [&[0,0,1,0x65,0,0,0,0][..],&[1,2,3,0,0,0,0][..],&[0;8][..],&[0,0,1,0x61,0x80,0,0][..]] {
            assert_eq!(without_excess_trailing_zeros(invalid), invalid);
        }
    }

    #[test]
    #[ignore = "requires FFmpeg with libx264 and H264 decoding"]
    fn annex_b_trim_preserves_decoded_frame_md5() {
        use std::{io::Write, process::{Command, Stdio}};
        let ffmpeg = std::env::var_os("GDESK_TEST_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
        // Codec correctness fixture only, not a performance benchmark.
        let encoded = Command::new(&ffmpeg).args([
            "-v","error","-f","lavfi","-i","testsrc2=size=320x180:rate=30",
            "-frames:v","8","-c:v","libx264","-preset","ultrafast","-tune","zerolatency",
            "-x264-params","aud=1:keyint=8","-f","h264","pipe:1",
        ]).output().unwrap();
        assert!(encoded.status.success(), "{}", String::from_utf8_lossy(&encoded.stderr));
        let raw = encoded.stdout;
        let mut starts = vec![0];
        for i in 0..raw.len().saturating_sub(3) {
            if raw[i..i+3] == [0,0,1] && raw[i+3] & 31 == 9 {
                let start = if i > 0 && raw[i-1] == 0 { i-1 } else { i };
                if start > 0 { starts.push(start); }
            }
        }
        starts.push(raw.len());
        assert!(starts.len() >= 8);
        let mut padded = Vec::new();
        let mut trimmed = Vec::new();
        for range in starts.windows(2) {
            let mut au = raw[range[0]..range[1]].to_vec();
            au.resize(au.len()+20_000, 0);
            padded.extend_from_slice(&au);
            trimmed.extend_from_slice(without_excess_trailing_zeros(&au));
        }
        assert!(padded.len() > trimmed.len() + 100_000);
        let decode = |data: &[u8]| {
            let mut child = Command::new(&ffmpeg).args([
                "-v","error","-f","h264","-i","pipe:0","-an","-f","framemd5","pipe:1",
            ]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(data).unwrap();
            let result = child.wait_with_output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
            result.stdout
        };
        assert_eq!(decode(&raw), decode(&padded));
        assert_eq!(decode(&raw), decode(&trimmed));
    }

    #[tokio::test]
    async fn isolated_idr_and_final_p_are_immediately_readable() {
        let profile = (1920, 1080, 60, 12);
        let first = [
            0, 0, 1, 9, 240, 0, 0, 0, 1, 103, 42, 0, 0, 1, 104, 23, 0, 0, 0, 1, 101, 1,
        ];
        let last = [0, 0, 1, 65, 4];
        let mut mux = NativeMux::default();
        assert!(mux.packet(profile, &last, &[]).is_err());
        assert!(mux.packet(profile, &first[..14], &[]).is_err());
        let mut demux = crate::nut::Demux::default();
        for au in [first.as_slice(), last.as_slice()] {
            let bytes = mux.packet(profile, au, &[]).unwrap();
            let mut input = bytes.as_slice();
            assert_eq!(demux.frame(&mut input).await.unwrap(), au);
            assert!(input.is_empty());
        }
        assert_eq!((demux.width, demux.height), (1920, 1080));
        assert_eq!(demux.config, [0, 0, 0, 1, 103, 42, 0, 0, 0, 1, 104, 23]);
        let mut separate = NativeMux::default();
        let idr = &first[16..];
        assert!(separate.packet(profile, idr, &[1, 2]).is_err());
        let buf = separate.packet(profile, idr, &demux.config).unwrap();
        let mut mobile = crate::nut::Demux::default();
        assert_eq!(mobile.frame(&mut buf.as_slice()).await.unwrap(), idr);
        assert_eq!(mobile.config, demux.config);
        for bad in [&[][..], &[0, 0, 1], &[0, 0, 1, 0x81, 4], &[0, 0, 1, 9, 1]] {
            assert!(mux.packet(profile, bad, &[]).is_err());
        }
    }
}
