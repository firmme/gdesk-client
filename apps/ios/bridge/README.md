# GDesk mobile controller bridge

The iOS target is **controller only**. This archive calls the same Rust coordination,
key proof, QUIC hole-punch, UDP / WebSocket relay, file-transfer, assistance and
H.264/NUT state machines as the Android JNI library; no second transport was added.
The iOS UI never receives the host's device seed, certificates or login credentials.
Its own installation seed is exactly 32 random bytes persisted in its Keychain.

## Build and link

Run from the public client workspace, with the full Xcode toolchain active and its
iOS device/simulator SDKs installed. The ordinary device and Apple-Silicon simulator
are different targets, even though their CPU architecture is identical:

    rustup target add aarch64-apple-ios aarch64-apple-ios-sim
    cargo build --release --locked -p gdesk-ios-bridge --target aarch64-apple-ios
    cargo build --release --locked -p gdesk-ios-bridge --target aarch64-apple-ios-sim

Use the matching target's libgdesk_ios_bridge.a and the header under include/. Do
not lipo a device slice together with a simulator slice. Only a signed application
can be installed normally on a device; an SDK/host build is not a device test.
Use the platform linker information printed by cargo rustc ... -- --print=native-static-libs.

## C/Swift ownership

The v1 contract is in include/GDeskMobile.h. create returns a fresh handle without
I/O. Retain the Swift callback context, remember the handle, then start; the first
callback may precede start's return. Only a successfully started handle produces
closed. After the callback returns, both byte pointers are invalid. Copy to Data
before storing/dispatching. The callback must return quickly; use serial bounded
media and UI queues. Stop is idempotent for a valid handle, independent of input
backpressure. Destroy on a non-UI, non-callback queue; it joins the worker before
you release its context. Create a new handle after closing or reconnecting; never
deliver pending input, frames or acknowledgements from an old handle to a new one.
Each session/form owns its own C handle and clipboard jobs.

## Events and commands

Device names sent to the current server use its existing controller role:
iPhone|ctrl|machine or iPad|ctrl|machine. The machine identifier is a stable 32-hex
digest of the public identity. The exact presented name is bound to the existing
signed challenge. The display key is not an authorization credential. Seed loss
creates a new device, rather than silently inheriting a previous account.

Examples (commands are UTF-8, the JSON part is compact, case matters):

    login github
    pin 12345678
    open ["<64 hex id>","auto","Desktop",{"size":5,"fps":60,"rate":12,"hevc":false,"fit":{"width":1920,"height":1080,"follow_source":true}}]
    open ["<12 hex assistance id>","auto","Assist",{"size":2,"fps":30,"rate":3,"hevc":false}]
    list-windows 1
    {"Key":[65,true]}
    {"Key":[65,false]}
    "Release"
    ack 12

The existing coordinator directs a browser authorization flow. The shell should
allow only the configured HTTPS origin and /auth/start/ path, accept the user's
code and wait for the authoritative account event. Never assume opening a browser
completed authorization. Device and session capabilities must come from the actual
responses; an old host does not acquire hot switching by having a toolbar button.

* id, peers, account, auth, path, screens, picker, app-ready and status have the
  same text/JSON payloads as Android. error is followed by closed.
* video GEN W H SOURCE_W SOURCE_H [EPOCH DPI [VIEW_W VIEW_H VIEW_DPI]]: payload
  contains Annex-B H.264 parameter sets. frame is one Annex-B access unit. Both
  carry GEN in the C callback. Superseded generations cannot render or accept
  input. ACK each actual successfully decoded AU once; presentation is counted
  separately. Do not use receipt of a compressed packet as a display/latency metric.
* audio is one Opus packet (48 kHz stereo; current host uses 10 ms), with duplicate
  and stale datagram sequence numbers already filtered; it is not PCM or AAC.
* Checked desktop/assistance in this protocol negotiate bulk clipboard; the
  guarded lock-screen handoff and single-app phase do not advertise it. Expose
  only host-acknowledged functionality. A clipboard fetch/export should use
  the user's gesture and a private app-owned directory, not an arbitrary path.
  Existing CLP1 bulk sends over a lower-priority stream on the current QUIC link
  (direct or relay); there is no cloud file upload. 64 KiB chunks, 128 files max,
  2 GiB cumulative cap. gdesk_ios_clipboard kind 0 fetches; kind 1 sends UTF-8,
  2 sends a PNG and 32 sends a list of local staged file pairs. clip-cancel
  invalidates queued/in-flight transfer epochs, including negotiation. Only
  published, complete files may enter the pasteboard. Unfinished clipboard
  staging is removed on task unwind; retryable Jobs in the separate Files tool
  intentionally retain verified partials. Clear owned uncommitted staging on
  next start after forcible OS termination. Never replay the pending paste
  until clip-written (positive destination ACK).

## Repeatable, offline checks

    cargo test --locked -p gdesk-mobile-controller -p gdesk-ios-bridge -p protocol --lib

The iOS bridge tests run a local coordinator on an ephemeral loopback port,
verify an actual signed Hello/Peers/Account flow, submit a browser PIN command,
and exercise generation-bound callbacks and stop under a saturated queue. Other
shared tests use local QUIC endpoints and actual FFmpeg output. No test signs
into a real account, reads a user's clipboard, or connects to a public peer.
These checks do not replace real hardware display, keyboard, audio, NAT relay,
suspension, or reconnect tests.
