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
