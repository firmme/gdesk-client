// Mac-host-only integration: the real Swift DeskTransport and actual Rust static library.
// This source is outside both application and UI test targets. No Keychain or live service.
import Foundation

enum DeskIdentity {
    // Ephemeral per-process test bytes. Never used to authenticate; start is intentionally never called.
    static func seed() throws -> Data { Data((0..<32).map { _ in UInt8.random(in: .min ... .max) }) }
}

@main struct TransportInterop {
    static func main() throws {
        precondition(gdesk_ios_abi_version() == 1)
        for kind in ["iPhone", "iPad"] {
            let transport = DeskTransport { _, _, _, _ in fatalError("create/stop without start must never callback") }
            let handle = try transport.prepare(device: kind)
            precondition(transport.valid(handle))
            precondition(!transport.valid(0))
            precondition(!transport.command(handle,"login github"), "an unstarted handle must not send")
            precondition(!transport.clipboard(handle, 1, Data("offline fixture".utf8)))
            do {
                _ = try transport.prepare(device: kind)
                fatalError("duplicate prepare unexpectedly succeeded")
            } catch { }
            let done = DispatchSemaphore(value: 0)
            transport.close(handle) { done.signal() }
            precondition(done.wait(timeout: .now()+5) == .success, "destroy must not leak a worker")
            precondition(!transport.valid(handle))
            precondition(gdesk_ios_start(handle) == -2, "released handle must not start")
        }
        print("PASS: real Swift → C → Rust, iPhone + iPad lifetimes; no network, user Keychain or iOS runtime")
    }
}
