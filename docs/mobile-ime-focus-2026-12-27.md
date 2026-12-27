# Mobile IME focus-follow

Enabled automatically for supported, interactive, same-account Windows/macOS desktop and scoped-app sessions on Android and iOS. The host advertises an opt-in capability after its normal handshake; older hosts and clients retain their existing behavior.

- While the system IME is requested, the mobile controller asks for the editable foreground focus geometry approximately every 650 ms. The request is scoped to the active video generation and (for a scoped application) its epoch. Password fields/locked desktops are excluded where identifiable. Only normalized geometry is sent, never the field text, selection contents, or an accessibility tree.
- Windows uses Win32 caret geometry and UI Automation editable-control bounds; macOS uses AX selected-range bounds with element geometry fallback. Bounds are converted from host coordinates to the active capture rectangle.
- The host probes asynchronously, at most one in flight, with a 120 ms reply budget. Keyboard/mouse actions do not await the provider. Queries are droppable when the mobile command queue is backlogged.
- A visible focus keeps the previous picture position. Hidden focus is revealed with the smallest local pan; neither the zoom nor the host resolution changes. Brief provider misses preserve the last useful position; unsupported/unavailable focus falls back to the ordinary keyboard avoidance. Closing the system keyboard returns to the prior camera.

## Verification
2026-12-27, MacBook Air and GUI7, no production installation replaced:
- Real TextEdit foreground editable geometry: pass, native query test 0.06 s.
- Real GUI7 Notepad foreground editable geometry: pass, native query test 0.04 s.
- Rust focus normalization and cancellation-safe async probe regression: 2/2 pass on Windows and macOS.
- Android Java compilation, GestureMotion viewport assertions, Android Rust target check: pass.
- iOS 33 host interaction checks, domain tests, arm64 iOS Release build: pass.
- Full signed mobile-to-host device acceptance still pending: Android and iPhone/iPad against both host systems, normal and single-app sessions; test Chrome address field, TextEdit/Notepad, an input near the bottom, a visible input, zoomed horizontal overflow, keyboard dismissal, application switching, and an app without accessible focus. This is not a claim of end-to-end device acceptance.
