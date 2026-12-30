# Windows desktop UI memory regression

## Observed on GUI7 (2026-12-31)

GDesk 0.6.31 used about 2 GiB of private resident memory and about 1 GiB of GPU
shared memory with the device-list window open and no logged active session.
Closing to the native tray, without terminating the process, brought private
resident memory to 31 MiB, working set to 81 MiB, and shared GPU memory to zero.
After reopening the main window its private commitment grew back to about
1.7–2 GiB, with no additional session in the controller log. The host-service
processes were small. GPU shared memory and process memory can overlap and
should not be summed.

## Mechanisms and repair

* DX12's default wgpu Performance hint reserves 256 MiB device and 64 MiB
  host blocks even for a few MiB of live UI allocations. Use MemoryUsage for
  Windows; keep the existing hardware rendering and DXGI non-waiting policy.
* The native painter submitted every repaint without a bound on outstanding
  GPU work. Under pressure the allocation report showed hundreds of live
  internal staging allocations, and private commitment remained high even
  after they retired. Set a shared maximum of three submissions. Poll the
  device without blocking; if full, skip the obsolete paint and retry with
  the newest primitives. The video renderer already keeps only the latest
  decoded pending frame.
* Acquire the surface before queue writes or video upload callbacks: failed
  acquire must not strand staging uploads with no submission. Preserve managed
  texture deltas and requested screenshots across skipped paints; discard
  superseded uploads and frees of dead textures.
* Keep the existing native tray hibernation; do not trim process working sets
  or forcibly restart a live session.

The local patch is pinned to the same egui-wgpu 0.33.3 source; no library version
change. License and upstream source reference are in vendor/egui-wgpu.

## Native Windows regression

The isolated native fixture drives GDesk's production device list, deferred
remote-desktop windows with deterministic 1920×1080 NV12 frames, and file
manager windows. These are real GDesk windows and renderer callbacks, not
a measured remote network or capture/decoder benchmark. Launch each mode in
its own process, with an isolated UDPHOLE_HOME, on the same GPU.

Environment: GUI7, Intel integrated DX12 GPU, actual Windows compositor. Use
`GDESK_MEMORY_QA_MODE=baseline`, `compact`, or `bounded` and optionally
`GDESK_MEMORY_QA_DUAL=1`, then
`cargo test --locked -p gdesk-desktop --bin gdesk-desktop windows_ui_memory_soak -- --ignored --nocapture --test-threads=1`
(one native test invocation per mode). The fixture stokes repaint pressure and
samples the WGPU allocator and Windows private commitment every two seconds.

| UI/file-window stress | Peak private commit (MiB) | Final private commit (MiB) | Peak GPU reserved (MiB) | Peak allocations |
| --- | ---: | ---: | ---: | ---: |
| Before change | 538.8 | 538.5 | 320 | 16 |
| Compact hint only | 655.6 | 552.9 | 120 | 1192 |
| Compact + bounded submissions | 174.8 | 174.7 | 12 | 18 |

| Dual 1080p + file windows | Peak private commit (MiB) | Final private commit (MiB) | Peak staging buffers | GPU reserved at idle (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Performance hint + unbounded submissions | 959.9 | 751.1 | 714 | 320 |
| Compact + bounded submissions | 202.7 | 174.6 | 8 | 12 |

At 56.3 s the two active viewers had 211/210 draw callbacks in the unbounded
run and 212/214 in the bounded run. After one viewer closed, the remaining
viewer's draw count continued to increase. File windows then opened and
closed independently. This establishes the resource bound in the real local
renderer; real-account multi-device soak and other GPU vendors are separate
acceptance steps. The original 2 GiB live-account incident was not directly
replayed with the candidate at the time of these fixture measurements.
