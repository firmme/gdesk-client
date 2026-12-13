//! A bounded 1.5 kHz timing probe. Only timestamps are written. No microphone access.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    io::Write,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
fn main() -> anyhow::Result<()> {
    let dev = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("No output device"))?;
    let cfg = dev.default_output_config()?.config();
    let hz = cfg.sample_rate.0 as usize;
    let channels = cfg.channels as usize;
    let step = std::f32::consts::TAU * 1500. / hz as f32;
    let args: Vec<_> = std::env::args().collect();
    let mut log = std::fs::File::create(&args[2])?;
    writeln!(log, "config,{hz},{channels}")?;
    let err = |e| eprintln!("{e}");
    let mut i = 0usize;
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };
    let s = if args[1] == "source" {
        dev.build_output_stream(
            &cfg,
            move |data: &mut [f32], _| {
                for frame in data.chunks_exact_mut(channels) {
                    if i == hz {
                        let _ = writeln!(log, "tone,{}", now());
                    }
                    let offset = i.saturating_sub(hz);
                    frame.fill(if i >= hz && offset < hz / 16 {
                        0.075 * (step * offset as f32).sin()
                    } else {
                        0.
                    });
                    i = (i + 1) % (hz * 2);
                }
            },
            err,
            None,
        )?
    } else {
        let (mut x, mut y, mut power, mut cooldown) = (0f32, 0f32, 0f32, 0usize);
        dev.build_input_stream(
            &cfg,
            move |data: &[f32], _| {
                for frame in data.chunks_exact(channels) {
                    let a = frame[0];
                    let (s, c) = (i as f32 * step).sin_cos();
                    x += s * a;
                    y += c * a;
                    power += a * a;
                    i += 1;
                    cooldown = cooldown.saturating_sub(1);
                    if i == hz / 100 {
                        let amp = (x * x + y * y).sqrt() * 2. / i as f32;
                        if cooldown == 0 && amp > 0.0001 && x * x + y * y > 0.30 * power * i as f32
                        {
                            let _ = writeln!(log, "heard,{},{}", now(), amp);
                            cooldown = hz / 2;
                        }
                        i = 0;
                        x = 0.;
                        y = 0.;
                        power = 0.;
                    }
                }
            },
            err,
            None,
        )?
    };
    s.play()?;
    std::thread::sleep(Duration::from_secs(args[3].parse::<u64>()?.min(180)));
    Ok(())
}
