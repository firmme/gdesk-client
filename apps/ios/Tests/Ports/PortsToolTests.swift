import SwiftUI
import UIKit
import XCTest
@testable import GDesk

final class PortsToolTests: XCTestCase {
    @MainActor func testDraftValidationAndCommonPresets() throws {
        let presets = try PortDraft.presets.map { try $0.validated() }
        XCTAssertTrue(presets.contains { $0.remotePort == 5900 && $0.localPort == 15900 })
        XCTAssertTrue([22, 3389, 80, 443].allSatisfy { p in presets.contains { $0.remotePort == p } })
        var d = PortDraft()
        for p in ["0", "-1", "65536", "", "80.0", "22\n2", "６０"] {
            d.remote = p; XCTAssertThrowsError(try d.validated(), p)
        }
        d.remote = "  65535  "; d.host = ""; d.local = ""
        XCTAssertEqual(try d.validated().localPort, 0)
        XCTAssertEqual(try d.validated().remoteHost, "127.0.0.1")
        d.local = "65535"; d.host = "[::1]"
        XCTAssertEqual(try d.validated().target, "[::1]:65535")
        for host in ["http://localhost", "user@host", "x/y", "host:80", "a..b", "::1\u{0}oops"] {
            d.host = host; XCTAssertThrowsError(try d.validated(), host)
        }
        d.host = "host.local"; d.local = "-1"; XCTAssertThrowsError(try d.validated())
        d.local = "65536"; XCTAssertThrowsError(try d.validated())
    }

    @MainActor func testPerPeerRulesPersistButListenersNeverAutoStart() throws {
        let suite = "GDesk.test.ports." + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let m = PortsToolModel(); m.configure(peerID: "test-host-A", defaults: defaults)
        let r = try m.save(PortDraft.presets[0])
        var edited = PortDraft(r); edited.name = "my SSH"
        XCTAssertEqual(try m.save(edited).id, r.id)
        let same = PortsToolModel(); same.configure(peerID: "test-host-A", defaults: defaults)
        XCTAssertEqual(same.rules.map(\.name), ["my SSH"]); XCTAssertFalse(same.needsSession)
        XCTAssertEqual(same.phase, .connecting)
        let other = PortsToolModel(); other.configure(peerID: "test-host-B", defaults: defaults)
        XCTAssertTrue(other.rules.isEmpty)
        try same.remove(r.id)
        let after = PortsToolModel(); after.configure(peerID: "test-host-A", defaults: defaults)
        XCTAssertTrue(after.rules.isEmpty)
    }

    @MainActor func testCommandAckHideStopAndDisconnect() throws {
        var lines: [String] = [], hidden = false
        let session = DeskToolSession(name: "test", machine: "fixture", kind: .ports,
            send: { lines.append($0); return true }, hide: { hidden = true }, close: {})
        let m = session.ports, r = try m.save(PortDraft.presets[2])
        XCTAssertThrowsError(try m.start(r.id, send: session.send))
        session.receive(DeskToolEvent(name:"path",payload:"loopback"))
        session.receive(DeskToolEvent(name:"portReady",payload:#"{"version":2,"policy_summary":"test only"}"#))
        try m.start(r.id, send: session.send)
        let action = try XCTUnwrap(try JSONSerialization.jsonObject(with: Data(lines[0].utf8)) as? [String:Any])
        XCTAssertEqual(action["rule_id"] as? String, r.id)
        XCTAssertEqual(action["op"] as? String, "start")
        XCTAssertEqual(action["remote_port"] as? Int, 5900)
        XCTAssertEqual(action["local_port"] as? Int, 15900)
        XCTAssertEqual(action["remote_host"] as? String, "127.0.0.1")
        XCTAssertNil(action["listen_scope"])
        XCTAssertEqual(m.activeCount, 0); XCTAssertTrue(m.needsSession)
        XCTAssertThrowsError(try m.remove(r.id))
        let row: (String, Int) -> DeskToolEvent = { st, p in
            DeskToolEvent(name:"portState",payload:"[{\"id\":\"\(r.id)\",\"status\":\"\(st)\",\"effective_port\":\(p),\"bytes_tx\":82}]")
        }
        session.receive(row("authorizing", 0)); XCTAssertEqual(m.activeCount, 0)
        session.receive(row("running", 15900)); XCTAssertEqual(m.activeCount, 1)
        session.hide(); session.detach(); XCTAssertTrue(hidden)
        session.receive(row("running", 15901)); XCTAssertEqual(m.states[r.id]?.confirmedPort, 15901)
        XCTAssertThrowsError(try m.save(PortDraft(r)))
        try m.stop(r.id, send: session.send)
        XCTAssertEqual(m.pending[r.id], .stopping); XCTAssertTrue(m.needsSession)
        let stop = try XCTUnwrap(try JSONSerialization.jsonObject(with: Data(lines[1].utf8)) as? [String:String])
        XCTAssertEqual(stop, ["op":"stop","rule_id":r.id])
        session.receive(row("stopped", 0)); XCTAssertFalse(m.needsSession); XCTAssertEqual(m.activeCount, 0)
        try m.start(r.id, send: session.send); session.receive(row("running", 15900))
        session.disconnected("fixture ended"); XCTAssertEqual(m.phase,.disconnected)
        XCTAssertEqual(m.activeCount, 0); XCTAssertFalse(m.needsSession)
        session.receive(row("running",15900)); XCTAssertTrue(m.states.isEmpty)
        try m.remove(r.id); XCTAssertTrue(m.rules.isEmpty)
    }

    @MainActor func testDeniedOccupiedAndInvalidStateDoNotReportActive() throws {
        let m = PortsToolModel(); let r = try m.save(PortDraft.presets[0])
        m.receive(name:"portReady",payload:#"{"version":2}"#)
        XCTAssertThrowsError(try m.start(r.id, send: { _ in false }))
        XCTAssertFalse(m.needsSession)
        for kind in ["local_port_in_use", "policy_denied"] {
            try m.start(r.id, send: { _ in true })
            m.receive(name:"portState",payload:"[{\"id\":\"\(r.id)\",\"status\":\"error\",\"error_kind\":\"\(kind)\",\"error_msg\":\"详细原因\"}]")
            XCTAssertTrue(m.states[r.id]?.problem?.contains("详细原因") == true)
            XCTAssertEqual(m.activeCount,0); XCTAssertFalse(m.needsSession)
        }
        m.receive(name:"portState",payload:"broken"); XCTAssertNotNil(m.problem)
        m.receive(name:"portIncompatible",payload:"需要更新对端")
        m.disconnected(); XCTAssertEqual(m.problem, "需要更新对端")
        XCTAssertThrowsError(try m.start(r.id, send: { _ in true }))
    }

    @MainActor func testLateSnapshotsCannotResurrectDeletedPreset() throws {
        let m = PortsToolModel(), r = try m.save(PortDraft.presets[0])
        m.receive(name:"portReady",payload:#"{"version":2}"#)
        try m.remove(r.id)
        m.receive(name:"portState",payload:"[{\"id\":\"\(r.id)\",\"status\":\"stopped\"}]")
        XCTAssertTrue(m.states.isEmpty); XCTAssertFalse(m.needsSession)
    }

    /// Mounts the real tool screen around a synthetic, already-authorized session.
    /// It doesn't create a Rust handle, dial any host, or prompt for system permissions.
    @MainActor func testHostedRuleScreenTracksBoundPort() async throws {
        guard let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene })
                    .first(where: { $0.activationState == .foregroundActive }) else {
            throw XCTSkip("Requires the foreground XCTest host")
        }
        let session = DeskToolSession(name: "端口测试设备", machine: "loopback-ui", kind: .ports,
                                      send: { _ in true }, hide: {}, close: {})
        let rule = try session.ports.save(PortDraft.presets[2])
        session.receive(DeskToolEvent(name:"path", payload:"loopback fixture"))
        session.receive(DeskToolEvent(name:"portReady", payload:#"{"version":2,"policy_summary":"仅本机测试"}"#))
        let previous = scene.windows.first(where: { $0.isKeyWindow })
        let window = UIWindow(windowScene: scene)
        let host = UIHostingController(rootView: NavigationStack { PortsToolView(session: session) })
        window.rootViewController = host; window.makeKeyAndVisible()
        defer { window.isHidden = true; window.rootViewController = nil; previous?.makeKeyAndVisible() }
        func liveList(_ v: UIView) -> Bool {
            if let scroll = v as? UIScrollView, scroll.window != nil, !scroll.isHidden,
               scroll.bounds.width > 180, scroll.bounds.height > 200 { return true }
            return v.subviews.contains(where: liveList)
        }
        for _ in 0..<50 {
            window.layoutIfNeeded()
            if liveList(host.view) { break }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTAssertTrue(liveList(host.view),"The mapping list must have a visible viewport")
        try session.ports.start(rule.id,send:session.send)
        session.receive(DeskToolEvent(name:"portState",payload:"[{\"id\":\"\(rule.id)\",\"status\":\"running\",\"effective_port\":15900,\"bytes_rx\":2048}]"))
        XCTAssertEqual(session.ports.activeCount,1)
        try await Task.sleep(nanoseconds: 120_000_000)
        let image = UIGraphicsImageRenderer(bounds: window.bounds).image { context in window.layer.render(in: context.cgContext) }
        let shot = XCTAttachment(image: image)
        shot.name = "端口映射 · 运行状态（本地模拟数据）"; shot.lifetime = .keepAlways; add(shot)
    }
}
