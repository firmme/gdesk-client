# Mac mini headless primary: real HiDPI and performance (2026-12-27)

## Actual defect and root cause

Mac mini (Apple M4, 10 GPU cores), GDesk 0.6.20, no physical display. Config already selected High (3840×2160, 200%), but CoreGraphics and System Profiler both reported logical 1920×1080, physical 1920×1080, 1×. The real Android controller likewise decoded 1920×1080. Enumerated modes contained 2560×1440 backing / 1280×720 points (2×), but even explicitly selecting it with `CGDisplaySetDisplayMode` returned success and immediately reverted. WindowServer logs showed `setting mode 12 -> 5`, followed by `Detected match in persistent store`, then `setting mode 5 -> 12` roughly 0.35 seconds later. High similarly temporarily exposed actual 4K before restoring the old mode.

The corrected mode transaction uses `CGConfigureDisplayWithDisplayMode` and `CGCompleteDisplayConfiguration(..., kCGConfigurePermanently)` only after verifying that the sole active, main, unmapped output is the GDesk-owned headless virtual display (stable vendor/product/serial and no physical display). No permanent transaction against physical screens or transient app-display arrangements. It waits for repeated precise physical/logical readback, submits at most once per mode attempt, defers when app/physical displays exist, retains existing rollback/backoff on failure.

## Live validation

- Manual guarded transaction on the owned display successfully held 2560×1440 backing, 1280×720 points, 2×. Restored the user's original High config; old helper briefly showed 4K but reverted to 2K.
- Same-signature standalone candidate helper (actual GDesk code; official main process not replaced) was temporarily launched with the original helper stopped and an independent resume watchdog. It immediately established 3840×2160 backing / 1920×1080 points / 2×, 60 Hz and verified three successive readbacks. The official GDesk process subsequently regained its normal signed helper, with the persistent 4K mode still correct. At the end of all tests, the official 0.6.20 GUI process and official helper were running, High remained configured, display was online and main, and System Profiler plus CoreGraphics independently confirmed 4K 2×. No reboot, no replacement of the installed official app. Only test remote connection was disconnected; Android automatic transmission option restored. Physical monitor plug/unplug is not verified here because no physical screen is available.

## Real workload A/B/C

Same Mac mini, actual Chrome (isolated temporary profile) on the Apple Mac webpage, same scroll event cadence (20 pixel-scroll events/sec, alternating 2-second directions), ~50 s each, same Android physical controller and P2P connection, same high-quality setting (30 FPS/6 Mbps preset). Four sparse controller HUD samples while content was genuinely scrolling; 46 host samples per group after removing first/last 3. B has smaller logical viewport and different actual rendered page content; C explicitly selects 4K transport. This is an operational comparison, not a pixel-identical codec benchmark or input-to-photon latency test. CPU is per-core process accounting (%CPU 100 = one logical core), GPU is AGXAccelerator Device Utilization instantaneous median/p95.

| Measure | A:1080p 1× | B:1440p 2× | C:4K 2× |
|---|---:|---:|---:|
| Physical source / logical size | 1920×1080 / 1920×1080 | 2560×1440 / 1280×720 | 3840×2160 / 1920×1080 |
| Actual received video | 1920×1080 | 2240×1260 auto | 3840×2160 explicit |
| GDesk CPU median/p95 | 11.9/13.1% | 14.35/15.8% | 12.8/15.0% |
| FFmpeg CPU median/p95 | 52.6/60.4% | 64.5/73.9% | 100.85/122.2% |
| WindowServer CPU median/p95 | 23.4/37.2% | 31.2/39.6% | 30.55/40.4% |
| GPU median/p95 | 6/14% | 14.5/18% | 13/16% |
| Controller observed FPS | 19–24 | 21–25 | 20–24 |
| HUD frame feedback delay | 30–47 ms | 36–43 ms | 40–55 ms |
| Actual bitrate samples | 1.0–1.7 Mbps | 2.7–3.4 Mbps | 3.5–3.7 Mbps |

4K FFmpeg cost approximately 1.01 core median versus 0.53 at 1080p, no saturation evident in this workload; controller FPS remained similar, frame feedback modestly higher. No claim for high-motion video, weak WAN, or simultaneous apps. Auto mobile transport is separately capped by device/profile (2240×1260 on this phone for HiDPI source); explicit 4K really decoded 3840×2160. Keep automatic for phone and choose 4K when needed, especially tablet/desktop on good network. The installed host remains 4K and original user quality settings were restored.

## Code verification

Three headless mode/transport unit tests passed; existing 4K loopback test remains opt-in; release-profile build passed. Actual 4K native output, official helper recreation and real remote stream directly verified as above. Source committed locally, not formally published. No claim of physical-device hotplug acceptance.
