//! Single video stream subset emitted by the desktop FFmpeg encoder.
use anyhow::{Result, ensure};
use tokio::io::{AsyncRead, AsyncReadExt};

async fn var(r: &mut (impl AsyncRead + Unpin)) -> Result<usize> {
    let mut value = 0;
    for _ in 0..5 {
        let b = r.read_u8().await?;
        value = (value << 7) | (b & 127) as usize;
        if b < 128 {
            return Ok(value);
        }
    }
    anyhow::bail!("invalid NUT integer")
}
#[derive(Default, Clone, Copy)]
struct Code {
    flags: usize,
    mul: usize,
    low: usize,
    prefix: usize,
}

#[derive(Default)]
pub struct Demux {
    codes: Vec<Code>,
    prefixes: Vec<Vec<u8>>,
    pub config: Vec<u8>,
    pub width: usize,
    pub height: usize,
}
impl Demux {
    async fn main(&mut self, mut r: &[u8]) -> Result<()> {
        ensure!(var(&mut r).await? == 3 && var(&mut r).await? == 1);
        var(&mut r).await?;
        ensure!(var(&mut r).await? == 1);
        var(&mut r).await?;
        var(&mut r).await?;
        let mut mul = 1;
        let mut prefix = 0;
        self.codes.clear();
        while self.codes.len() < 256 {
            let flags = var(&mut r).await?;
            let n = var(&mut r).await?;
            let mut fields = [0; 8];
            ensure!(n <= 8);
            for f in &mut fields[..n] {
                *f = var(&mut r).await?;
            }
            if n >= 2 {
                mul = fields[1];
            }
            if n >= 8 {
                prefix = fields[7];
            }
            ensure!(fields[2] == 0 && fields[4] == 0 && mul <= 65535);
            let count = if n >= 6 {
                fields[5]
            } else {
                mul.saturating_sub(fields[3])
            };
            ensure!((1..=256).contains(&count));
            for j in 0..count {
                if self.codes.len() == 78 {
                    self.codes.push(Code::default());
                }
                self.codes.push(Code {
                    flags,
                    mul,
                    low: fields[3] + j,
                    prefix,
                });
            }
        }
        ensure!(self.codes.len() == 256);
        self.prefixes = vec![vec![]];
        if r.len() > 4 {
            let n = var(&mut r).await?;
            ensure!(n < 128);
            for _ in 0..n {
                let len = var(&mut r).await?;
                ensure!(len <= 255 && len <= r.len());
                self.prefixes.push(r[..len].to_vec());
                r = &r[len..];
            }
        }
        Ok(())
    }
    async fn stream(&mut self, mut r: &[u8]) -> Result<()> {
        ensure!(var(&mut r).await? == 0 && var(&mut r).await? == 0 && var(&mut r).await? == 4);
        ensure!(r.starts_with(b"H264"));
        r = &r[4..];
        for _ in 0..5 {
            var(&mut r).await?;
        }
        let n = var(&mut r).await?;
        ensure!(n <= 65536 && n <= r.len());
        self.config = r[..n].to_vec();
        r = &r[n..];
        self.width = var(&mut r).await?;
        self.height = var(&mut r).await?;
        ensure!((1..=4096).contains(&self.width) && (1..=4096).contains(&self.height));
        Ok(())
    }
    pub async fn frame(&mut self, r: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
        if self.codes.is_empty() {
            let mut magic = [0; 25];
            r.read_exact(&mut magic).await?;
            ensure!(&magic == b"nut/multimedia container\0");
        }
        loop {
            let id = r.read_u8().await?;
            if id == b'N' {
                let mut tag = [0; 7];
                r.read_exact(&mut tag).await?;
                let len = var(r).await?;
                ensure!((4..=262144).contains(&len));
                if len > 4096 {
                    r.read_u32().await?;
                }
                let mut data = vec![0; len];
                r.read_exact(&mut data).await?;
                match tag[0] {
                    b'M' => self.main(&data).await?,
                    b'S' => self.stream(&data).await?,
                    _ => {}
                }
                continue;
            }
            let Some(&Code {
                mut flags,
                mul,
                low,
                mut prefix,
            }) = self.codes.get(id as usize)
            else {
                anyhow::bail!("missing NUT header")
            };
            if flags & 4096 != 0 {
                flags ^= var(r).await?;
            }
            ensure!(flags & (8192 | 256 | 128 | 2048 | 2) == 0 && self.width > 0);
            if flags & 16 != 0 {
                ensure!(var(r).await? == 0);
            }
            if flags & 8 != 0 {
                var(r).await?;
            }
            let mut size = low;
            if flags & 32 != 0 {
                size += mul * var(r).await?;
            }
            if flags & 1024 != 0 {
                prefix = var(r).await?;
            }
            if flags & 64 != 0 {
                r.read_u32().await?;
            }
            if size > 4096 {
                prefix = 0;
            }
            let Some(head) = self.prefixes.get(prefix) else {
                anyhow::bail!("invalid NUT prefix")
            };
            ensure!(size >= head.len() && size <= 4194304);
            let mut data = vec![0; size];
            data[..head.len()].copy_from_slice(head);
            r.read_exact(&mut data[head.len()..]).await?;
            return Ok(data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn decode_ffmpeg_stream() {
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=640x360:r=30",
                "-frames:v",
                "60",
                "-c:v",
                "libx264",
                "-tune",
                "zerolatency",
                "-g",
                "15",
                "-f",
                "nut",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let mut r = output.stdout.as_slice();
        let mut d = Demux::default();
        for _ in 0..60 {
            let frame = d.frame(&mut r).await.unwrap();
            assert!(frame.starts_with(&[0, 0, 1]) || frame.starts_with(&[0, 0, 0, 1]));
        }
        assert_eq!((d.width, d.height), (640, 360));
        assert!(!d.config.is_empty());
    }
}
