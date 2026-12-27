# Android IME false-visible recovery (2026-12-27)

## Real incident

On the existing iQOO → MacBook single-app session, Android reported `mInputShown=true`, `mImeWindowVis=3` and `ImeTracker.onShown`, but WeChat Keyboard's IME source was `[0,2799][1260,2800]` (one physical pixel). Closing and reopening in GDesk reproduced it. Temporarily selecting the already installed Sogou IME produced a normal 1058px source; restoring WeChat and reopening produced a normal 1062px source without disconnecting the remote session. This confirms an IME false-visible condition, not a proven cause inside the third-party IME.

## Candidate

- Verify after each explicit phone keyboard open, including reported-visible cases. One-pixel occlusion or a rejected show can trigger at most one delayed local hide/reopen. Recreate the direct input editor, establish a fresh connection and use an explicit IMM show in addition to the standard insets request.
- Normal docked/zero-edge floating keyboards and active composition avoid recovery. On API 35+, real IME bounding rectangles protect floating keyboards even when edge occlusion is only one pixel. Never infer failure from zero inset alone.
- User closure cancels queued work. A second failure provides a system IME picker entry (desktop-controller keyboard menu); no automatic IME selection, global settings modification, or remote disconnection.
- The actual third-party fault may require an IME switch; public application APIs cannot guarantee restarting the IME service. The candidate does not claim to have reproduced and recovered that spontaneous fault automatically on device.

## Verification

GUI7: Java source compiled against Android API 35; `ImeOpenRecoveryTest`, `ImeCommitTest`, `GestureMotionTest` passed with assertions enabled. Signed Android release-format APK built, original certificate checked by build script. The device's existing session remained open and was not overwritten during candidate preparation. Real-device candidate regression pending installation.


## Real-device follow-up: first recovery candidate vs. input-anchor candidate

The recovery-only APK (1c4ed874…; installed 22:02:51) reproduced the original fault immediately on a real TextEdit single-app session. The newly generated editor ID changed from 1 to 2, confirming the automatic retry executed, but the IME source still measured one pixel. The new system-input-method menu entry appeared and opened the Android picker. Switching to Sogou and back while Sogou was actually displayed restored WeChat to 1062px. Another related bug was identified: the system still reported a served connection to a DirectInput editor without the actual view focus; typing did not reach TextEdit until re-selecting the phone IME. Thus retrying alone is insufficient.

The second candidate removes the 1×1 alpha-zero proxy and supplies a normal 160×48dp editor (525×158 physical pixels on the test device), transparent drawing only, behind the video/pointer stack without reserving layout space. The editor is explicitly detached on close, and transient window focus loss during the picker is not mistaken for deliberate dismissal. Recovery remains bounded.

Second candidate (SHA256 e39bf521f572ef22a484ac9d40f4a42f0c2e9aa6a3af47d955db0def2309c344; installed 22:10:21), actual iQOO → MacBook Air with WeChat Keyboard:

- Ordinary desktop first open plus 5 close/reopen cycles: 6/6. Second GDesk cold process restart: first open 1/1.
- Real TextEdit single-app first open plus 5 close/reopen cycles: 6/6. System IME switch to Sogou and restore WeChat, then reopen: 1/1.
- All 14 successful opens: actual IME source `[0,1738][1260,2800]` (1062px), a focused 525×158 `DirectInput`, no one-pixel recurrence or fresh retry editor required. Explicit close reported hidden. No viewport changes were caused by adding editor geometry.
- Actual keyboard taps and Chinese candidate selection in the real TextEdit document wrote `ok` and `你好`; desktop-mode taps also wrote `他`. Verified through the dedicated test document, not a mock text field. Touching the remote editor with IME open retained local editor focus.
- Both candidate builds passed Android 35 Java compilation, IME recovery/Unicode/viewport regression tests and original APK signing verification. The final candidate remains installed, original WeChat IME restored, remote test session disconnected. No formal release.

The A/B observation supports the old tiny transparent editor and stale focus state as major app-side compatibility risks. It does not establish a universal third-party IME root cause, and rare recurrence/floating keyboard variants still need longer field observation.
