# GDesk for iPhone and iPad

A single native iOS 17+ controller app. It uses the GDesk coordinator, existing authenticated outbound QUIC protocol and a 32-byte per-install Keychain identity. iOS does not register as an inbound remote host. A fresh install only connects after **连接账号服务**; authorizing through GitHub or Microsoft opens Safari, then requires the server's 8-digit confirmation code. No browser token is extracted and no system permission is bypassed.

## Build

Use a compatible full Xcode (16+ for synchronized groups, 26+ for native glass) with the iOS platform installed. Open `apps/ios/GDesk.xcodeproj`, scheme **GDesk**. Build the Rust bridge before Xcode: a device needs `aarch64-apple-ios`, Apple Silicon Simulator needs `aarch64-apple-ios-sim`, and Intel Simulator needs `x86_64-apple-ios`. Rust and Xcode output architectures must match. Build only the desired slice, e.g. from the repository root:

```sh
export IPHONEOS_DEPLOYMENT_TARGET=17.0
rustup target add aarch64-apple-ios-sim
cargo build --locked -p gdesk-ios-bridge --target aarch64-apple-ios-sim
xcodebuild -project apps/ios/GDesk.xcodeproj -scheme GDesk -configuration Debug \
  -destination 'generic/platform=iOS Simulator' ARCHS=arm64 CODE_SIGNING_ALLOWED=NO build
```

For iPhone and iPad devices choose your development team and a connected device in Xcode. The source does not contain distribution keys or a signing team. For a custom Cargo target directory pass `GDESK_RUST_LIB_DIR=/absolute/directory/containing/libgdesk_ios_bridge.a`. Release requires an optimized bridge (`cargo build --release`), not a debug library. No signing, App Store submission, or public release is performed by these build steps.

The app supports iPhone/iPad layouts and iPad window resizing. Per-device and default profiles include independently selected transfer resolution, display matching, colour mode, and per-device overrides/reset. Saved application shortcuts use the authenticated account and opaque device application ID (not executable paths). Remote tool sessions use the normal authenticated connection: Files (v2 paging and transfer with Files picker/export, resumable BLAKE3 verification, cancel), Terminal (native PTY v2 screen, tabs, input/IME/key modifiers), and Ports (loopback TCP v2 presets and user-confirmed start/stop). Only one remote session runs per coordinator handle. Within GDesk an active port rule keeps its tunnel when its tool panel is hidden; iOS app backgrounding explicitly disconnects, because a suspended ordinary iOS process cannot promise persistent listening sockets. Account features use the existing authenticated account protocol for connection records, Feishu notification settings, individual device removal, and account deletion with external provider reauthentication and confirmation. Each mutable account operation checks account identity and current connection state. The controller uses advertised per-device capabilities when listing tools; upload speed testing uses the existing authenticated benchmark and requires an explicit user action. About can explicitly check public GitHub release metadata but cannot install Android APKs or silently update from GitHub; use the appropriate Apple signing/distribution path for iOS. Remote app mode follows the full physical scene canvas, not the system keyboard. Display access/input depend on the peer's authorization/advertised features. Session close immediately detaches touch and stops the transport. Returning to the foreground creates a clean coordinator connection, not an unattended continuation of an interrupted remote control session.

## Controlling a consenting Android phone/tablet

On an online `android-host` device choose **仅查看屏幕** or **请求远程控制**. The same choice is available when connecting by assistance number to an unknown platform. The Android user approves each connection and authorizes system screen sharing. Only a confirmed host grant enables touch, drag, long-press, committed iOS IME text, and Android navigation (Back / Home / Recents). Use the eye/hand menu in the floating toolbar to request control or return to view-only. Neither mode grants access to desktop files, clipboard, port mapping, lock-screen or application windows. An outgoing control request and a ready video frame alone do not grant input; after rotation geometry must match the new displayed video frame. The Android host independently validates each action.

## Verification

`sh apps/ios/Tests/Domain/test.sh` runs pure Swift checks for grouping, scope and presentation state, authentication URL checks, Retina viewport rotation, window IDs and per-key preferences. See `apps/ios/Validation/` for the integration matrix. Simulator is not a substitute for actual iPhone/iPad keyboard input, Wi-Fi routing, VideoToolbox/audio and bidirectional host testing.

### Retina canvas and rotation

The implicit/default quality is Retina adaptive at 30 FPS: the actual scene canvas determines short-edge transfer budget and bounded bitrate; an ordinary desktop cover layout gets moderate extra detail for cropping (no forced 4K). Previously explicit quality and resolution selections are preserved. The full desktop viewport only requests monitor changes when the explicit display-match option is enabled. The single-app host negotiates layout based on the actual physical canvas and does not accept a live Mode change; its quality and resolution controls save preferences for the next connection, without falsely resetting the active stream.

The local camera defaults to Complete Display (aspect fit), with aspect-preserving cover available in the session toolbar menu. The same source/camera rectangle maps direct touch and GPU rendering. Video is rendered directly from the decoded pixel buffer onto the scene-scale Metal drawable; local pan/zoom does not magnify a low-resolution intermediate layer. Trackpad-pointer motion reveals clipped targets; direct touch remains absolute and gesture/manual pan is retained. A docked software keyboard reserves its measured bottom area and refits or pans the local camera above it; floating keyboards preserve the projection. Keyboard occlusion feeds only the local visible rectangle; the full scene geometry in physical pixels, not safe-area or keyboard avoidance layout, determines the remote viewport. The safe-area insets keep local chrome and computer-keyboard controls clear of the cutout and home indicator; unused video area has a single black background in either appearance. The explicit rotate button uses supported UIKit scene geometry requests; system denials on iPad windowing/orientation lock report an explanation, not a fabricated direction change.

The floating remote toolbar starts expanded, folds after five seconds of toolbar inactivity, and stays expanded during keyboard, sheet and orientation operations. The folded edge handle can be dragged to either horizontal safe-area edge and reopened in place. This local chrome never changes the requested host viewport.
