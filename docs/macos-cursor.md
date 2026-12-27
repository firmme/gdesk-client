# macOS independent cursor (2026-12-27)

The smart pointer now uses the existing named `Reply::Cursor` control messages. On new controllers `independent_cursor: true` opts into separate local pointer drawing; `target_cursor: true` explicitly selects the original ScreenCaptureKit-composited pointer. Old absolute-coordinate clients retain the original behavior. On Mac, the documented but deprecated `NSCursor.currentSystemCursor` is probed on the AppKit main queue; if unavailable on an absolute-coordinate/new scoped stream, raw cursor capture is retained. Custom/unknown images use the arrow approximation; choose raw to preserve their exact pixels. The pointer's local movement is independent of the video frame; shape change still depends on host sampling and the network. No screen readback or extra video capture is introduced.

Host sampling is rate-limited to approximately 33 ms; control ticks read the already-sampled atomic value every 16 ms. Only shape changes are sent. One main-queue request can be pending at a time.

## Real-window probe, MacBook Air / macOS 27.2.1

| Application and region | Expected shape | Result |
|---|---|---|
| TextEdit title bar | Default | Pass |
| TextEdit document text | Text | Pass |
| Chrome local page, clickable link region | PointingHand | Pass |
| Chrome text region | Text | Pass |
| Chrome horizontal resize region | ResizeHorizontal | Pass |
| Chrome diagonal resize region | ResizeNwSe | Pass |

The production classifier correctly identified all six hover regions (five distinct shapes). Native synchronous hot-path samples on Chrome were 0.386–0.832 ms; initial construction of the known-shape table was about 7.05 ms. The final asynchronous probe alternated between a real TextEdit title bar and text body 12 times with 16 ms cache reads and at most one sample request every 33 ms: 12/12 correct, 33.4–49.1 ms elapsed from the local move to observation. This is **local shape observation**, not remote input-to-photon latency. No claim about end-to-end presentation is made. The actual iOS and Android native UI still requires device acceptance after installing a candidate.

Regression checks include macOS shape classifier and legacy/explicit-raw policy, Windows settings serialization, real QUIC control-stream delivery of shapes without video frames in desktop and single-app mode, iOS preference and device-target build, and Android Java compilation.
