# Matched macOS physical vs virtual capture ABBA (2026-12-27)

## Goal and conditions

MacBook Air M4 (10 CPU cores, 8 GPU cores, 16 GB), not a comparison with the different 10-GPU-core Mac mini. Same real machine and actual Chrome window (Apple Mac webpage, isolated temporary profile), same logical size 1710×1112, physical backing pixel size 3420×2224 at 60 Hz/2×, verified via an independent CoreGraphics process. The temporary GDesk display stayed connected during **both** physical and virtual trials to keep topology constant; the exact same window was moved and its frame checked. Same capture path (ordinary full-desktop ScreenCaptureKit, not scoped-app capture), same 3420×2224 encoded frame, H.265 VideoToolbox encode/decode, 30 FPS, 10 Mbps configured, same real OS scroll event cadence and 127.0.0.1 QUIC transport. No GUI screen recording. Decoded-frame samples, actual changed luma signatures, capture-to-decode ACK, frame-interval metrics; not compositor presentation or input-to-photon measurements.

First block was rejected: an existing official GDesk session was also capturing the physical screen. User disconnected it. Fresh ABBA below has zero other installed GDesk ffmpeg streams in every resource sample, two 30 s rounds for each display. Ignore the prior contended data.

| Trial | Decoded frames | Visibly different sampled frames | ACK median / p95 | Inter-decoded gap p95 / max | Actual bitrate median |
|---|---:|---:|---:|---:|---:|
| A1 physical | 933 | 928 | 75 / 104 ms | 54.3 / 1173.3 ms | 1.31 Mbps |
| B1 virtual | 940 | 891 | 76 / 110 ms | 57.0 / 104.5 ms | 1.35 Mbps |
| B2 virtual | 940 | 935 | 76 / 111 ms | 56.7 / 101.1 ms | 1.29 Mbps |
| A2 physical | 946 | 898 | 76 / 111 ms | 56.5 / 104.2 ms | 1.28 Mbps |

Totals: physical 1879 decoded / 1826 sampled changed frames in 60 seconds; virtual 1880 decoded / 1826 changed frames. Effective changed ~30.4 fps each (luma signatures on actual decoded video, not just blank frames; tail-drain/updates can exceed the nominal peak). Per-round ACK medians 75–76 vs 76 ms; per-round p95 104–111 vs 110–111 ms. Do not infer a reliable virtual-screen advantage from the one physical first-run longest-gap outlier.

Resource accounting: remove three leading and two trailing one-second samples from each trial. 51 samples per condition. GDesk test CPU includes same-host capture and decoded frame management, FFmpeg includes encoder + decoder; per-core accounting (100% = one logical core).

| Metric (median / p95) | Physical | Virtual |
|---|---:|---:|
| GDesk test + FFmpeg CPU | 44.8 / 51.4% | 46.2 / 51.2% |
| GDesk test CPU | 31.5 / 37.7% | 32.4 / 38.0% |
| FFmpeg CPU | 12.7 / 14.9% | 13.5 / 15.5% |
| WindowServer CPU | 19.2 / 24.1% | 16.0 / 18.5% |
| GPU instantaneous utilization | 11 / 20% | 8 / 10% |

Conclusion: on this workload no material extra capture/encode cost or sustained throughput loss from the virtual display. Pipeline CPU median +1.4 percentage points, ~3.1%; tail nearly equal. GPU variance is not proof that VDD is universally faster: active built-in compositor and cold browser effects differ. A persistent primary-only virtual output on headless Mac mini is not literally reproduced by this dual-output A/B; previous Mac mini real tests verified primary mode/remote transmission independently. No physical unplug or long-run sleep/wake test here.

Actual test passed, virtual display removed, original physical display active, isolated Chrome exited, no extra video stream left running. No production changes or release.

## Reproduction

```sh
clang -framework CoreGraphics -framework CoreFoundation apps/desktop/tests/macos-qa/mode-probe.c -o /tmp/gdesk-macbook-mode
clang -framework ApplicationServices apps/desktop/tests/macos-qa/scroll.c -o /tmp/gdesk-ab-scroll
# In terminal 1, start with an empty log and run the actual ignored native test:
GDESK_AB_MODE_PROBE=/tmp/gdesk-macbook-mode GDESK_AB_SCROLL_HELPER=/tmp/gdesk-ab-scroll GDESK_AB_ROUND_SECONDS=30 cargo test --locked -p gdesk-desktop --bin gdesk-desktop real_matched_physical_virtual_capture_ab -- --ignored --nocapture > /tmp/gdesk-matched-ab.log 2>&1
# In terminal 2 (start before trials):
python3 apps/desktop/tests/macos-qa/sample.py /tmp/gdesk-matched-ab.log /tmp/gdesk-matched-ab-resources.jsonl 170
```

Authorized accessibility/screen capture, Chrome + FFmpeg, real physical Retina display, no concurrent remote video. The test creates and destroys only its own temporary monitor and browser profile. This is a diagnostic test, not default automated CI.
