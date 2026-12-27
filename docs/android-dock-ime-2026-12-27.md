# Android → macOS Dock and docked IME

## Reproduction

Android iQOO V2352A on official 0.6.20 and MacBook Air on installed 0.6.19. Mouse mode, real TextEdit document, physical local Dock. With Dock always visible, IME commits worked before and during hover. After toggling macOS Dock auto-hide using the existing GDesk shortcut, moving the remote cursor to the bottom until Dock revealed, opening the phone IME and selecting 你好, the IME cleared its composition but the real document did not change. Another commit after moving away also did not change the document. Restore original Dock auto-hide preference after acceptance.

The portrait 1260×2800 Android screenshot also showed desktop content moving much farther upward than the actual IME overlap (roughly 190 px vs 44 px as measured on a 450×1000 screenshot), creating a large blank gap. The old implementation centered video in the reduced local stage.

## Candidate

- Desktop committed Unicode goes directly to the current active ordinary frontmost macOS application rather than a generic HID event when available. No cached PID; locked desktop check stays in place; physical keys and other UI retain HID. Real Dock and Chrome/TextEdit acceptance still required.
- Android docked IME preserves full canvas scale and minimally moves content up only when overlapped. Oversized content remains pannable and cursor follow can reveal clipped regions; temporary keyboard pans do not replace the original canvas position. Floating IME remains unoccluded. For OEM missing typed bottom insets, cross-check visible window frame only with a phone editor open and a substantial bottom gap.
- GestureMotion Java assertions for portrait overlap, no overlap, tall landscape, and floating/no IME passed on GUI7. Android original signature build passed. Mac native suite 239 passed, 25 ignored; same-signature Mac candidate built. Both candidate apps installed; Mac launch requires user confirmation to access existing device Keychain item. **Not yet end-to-end accepted**.
