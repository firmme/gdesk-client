//! An asynchronous hardware MFT returns complete access units. Packetize each
//! one immediately, including an isolated final update, without an H264 parser
//! that may need to read into the next picture to discover a boundary.
use crate::host_nut::Mux;
use anyhow::{Result, ensure};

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
