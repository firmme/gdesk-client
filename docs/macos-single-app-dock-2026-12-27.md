# macOS scoped app Dock auto-hide (2026-12-27)

## Problem and implementation

On MacBook Air, `com.apple.dock autohide` was false. Moving the remote mouse to the bottom of an owned virtual screen relocates the fixed system Dock to that screen, obstructing window content even after moving the pointer away. This is a global macOS preference rather than a per-display setting.

A shared, reference-counted Dock lease is attached only to successfully created single-app virtual displays, not to ordinary remote desktops or unrelated virtual monitors. When originally disabled, write an existing session-layout rollback journal before toggling auto-hide with the native Option+Command+D input worker. The preference is confirmed via CFPreferences. Hot switches keep the same lease; the final owned virtual display release restores the prior preference. If already enabled, leave it intact. Locked desktop or failed restoration leaves the journal for the existing startup/unlock recovery scan. No Dock process restart, preference file replacement, persistent background polling, or frame-path work. Failed acquisition leaves single-app operation available.

A flag-only synthetic shortcut initially activated but did not reliably release modifier state; replaced with GDesk's established native six-event combination, which passed real restoration. All test changes restored.

## Actual acceptance on MacBook Air

- Real TextEdit A and B, real GDesk `AppLayout`, real `WindowInput::apply(Action::Move)` against a 630×1348 dedicated virtual display. Center → bottom edge (Dock appears) → center (Dock disappears); 3 actual screen captures. Bottom 15% mean absolute RGB difference: 18.53 when shown, 0.00 when moved away. Images show the normal Dock icons and complete unobstructed document after mouse exit (sample after 1.4s). No synthetic fixture window.
- 6 actual window placements/rollbacks, same virtual display; each original window geometry restored. First cold AX placement took 7.90 s, remaining five 236–254 ms; the previously observed intermittent AX cold-start issue remains and is not claimed fixed by this change.
- Multiple lease owners: first release leaves auto-hide active, last release restores false. Originally enabled preference retained on leave. Both tested using actual macOS system settings.
- Abrupt helper process exit (bypass Drop) followed by the same orphan recovery used by the running application: original false restored. If GDesk itself is killed and not running, recovery awaits the next launch/unlock scan; a normal transport interruption releases the lease directly.
- macOS serial regression 242 passed, 0 failed, 30 ignored (interactive or environment-specific); release-profile build passed. The MacBook returned to its original single display and original Dock auto-hide=false; only dedicated QA files were created.
- Candidate source/build only; actual native test used production window/input paths, not an installed product update or Android/iOS end-to-end stream. No release or active host replacement.
