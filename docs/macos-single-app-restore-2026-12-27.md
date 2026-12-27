# macOS single-app switching: two failures observed on real Android sessions

## Root causes
1. Every target switch restores the previous window before the existing virtual display can be reused. The old path treated any AX position/size difference above one point as a failed rollback, repeatedly released the virtual display and eventually rejected the whole switch. The original window may have already returned safely to its real display.
2. macOS can temporarily stop returning AXWindows for an actual live WindowServer window after attaching/resizing/reusing a display. Exact window layout is then unable to begin. Real Chrome initial entry and Chrome-to-TextEdit transitions both reproduced this condition. The first diagnostic confirmed state.changed=false and absent AX placement, rather than a network connection failure.

## Changes
- Try to restore original placement and minimized state first. Separately verify the actual WindowServer ID/owner/process lifetime and a visible usable rectangle on the original (or surviving main) physical display. Accept system-constrained geometry only when the previous window has no meaningful overlap with the owned virtual screen. Continue reusing the session screen; release it only when physical return cannot be verified.
- Activate only the explicitly selected process/window. Prefer exact verified focused/main AX window ID, with unique geometry fallback only for missing or stale AX IDs. Keep a bounded cache of previously verified window handles keyed by window ID, process and process start; check live CG identity and AX ID/geometry before reuse. Never substitute an unrelated window.
- Snapshot before activation/topology change. Retry one safe explicit selection after successful restore when AX is temporarily unavailable, without forcing a new network connection. Ordinary steady-state focus polling still never activates other apps.
- Optional GDESK_LAYOUT_TRACE records geometry/lookup diagnostics only when explicitly enabled.

## Real checks on MacBook
- Actual Android-to-MacBook baseline: repeated rollback delayed/released and window move rejected. First recovery-only candidate: safe rollback confirmed in the host log; Chrome initial move failed once, then succeeded, and Chrome-to-TextEdit still failed. This identified the separate AX availability problem.
- Final native layout integration on the **actual** Chrome about:blank and TextEdit long document. Two successive 6-window runs (12 placements and 12 restores) all passed, each run retained the same virtual display. First warm switch on each round took 3.31 and 6.67 seconds when AX was unavailable; other five per round took 0.26–0.33 s. These timings measure native layout preparation, not complete network-to-screen presentation. Cold app acquisition is still sometimes slow.
- Checked the actual physical/virtual safety geometry with a regression test, and Mac Release compilation passed. Final Android end-to-end repeat is separate from the native cycle; do not claim it passed before collecting its evidence.
