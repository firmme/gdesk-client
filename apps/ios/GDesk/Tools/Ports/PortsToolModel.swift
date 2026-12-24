import Combine
import Darwin
import Foundation

struct PortRule: Codable, Equatable, Identifiable {
    let id: String
    var name: String
    var localPort: Int                     // 0 = let the OS choose.
    var remoteHost: String
    var remotePort: Int

    var target: String { remoteHost.contains(":") ? "[\(remoteHost)]:\(remotePort)" : "\(remoteHost):\(remotePort)" }
    var localDescription: String { "127.0.0.1:" + (localPort == 0 ? "自动" : String(localPort)) }
}

enum PortFormError: String, LocalizedError {
    case badLocal = "本机端口须为 1–65535；留空或 0 可自动分配。"
    case badRemote = "目标端口须为 1–65535。"
    case badHost = "请填写主机名或 IP 地址，不要包含协议、端口或路径。"
    case badName = "名称最多 100 个字符，不能包含换行或控制字符。"
    case busy = "请先停止这条映射。"
    case missing = "找不到这条预设。"
    case limit = "每台设备最多保存 128 条映射预设。"
    case command = "命令未发送，请检查连接后再试。"
    case notReady = "端口映射会话尚未就绪。"
    var errorDescription: String? { rawValue }
}

struct PortDraft {
    var id: String?
    var name = ""
    var local = ""
    var host = "127.0.0.1"
    var remote = ""

    init() {}
    init(_ rule: PortRule) {
        id = rule.id; name = rule.name; local = rule.localPort == 0 ? "" : String(rule.localPort)
        host = rule.remoteHost; remote = String(rule.remotePort)
    }
    init(name: String, local: Int, remote: Int) {
        self.name = name; self.local = String(local); self.remote = String(remote)
    }
    static let presets = [
        PortDraft(name: "SSH", local: 2222, remote: 22),
        PortDraft(name: "远程桌面 (RDP)", local: 13389, remote: 3389),
        PortDraft(name: "macOS 屏幕共享 (VNC)", local: 15900, remote: 5900),
        PortDraft(name: "HTTP", local: 8080, remote: 80),
        PortDraft(name: "HTTPS", local: 8443, remote: 443),
        PortDraft(name: "开发服务 (3000)", local: 13000, remote: 3000),
        PortDraft(name: "开发服务 (8080)", local: 18080, remote: 8080)
    ]
    func validated() throws -> PortRule {
        func trimmed(_ s: String) -> String { s.trimmingCharacters(in: .whitespacesAndNewlines) }
        func port(_ s: String) -> Int? {
            let text = trimmed(s)
            guard !text.isEmpty, text.utf8.allSatisfy({ (48...57).contains($0) }),
                  let n = UInt16(text) else { return nil }
            return Int(n)
        }
        guard let localPort = trimmed(local).isEmpty ? 0 : port(local) else { throw PortFormError.badLocal }
        guard let remotePort = port(remote), remotePort > 0 else { throw PortFormError.badRemote }
        var h = trimmed(host)
        if h.isEmpty { h = "127.0.0.1" }
        if h.hasPrefix("[") && h.hasSuffix("]") && h.contains(":") { h = String(h.dropFirst().dropLast()) }
        if h.contains(":") {
            var ip = in6_addr()
            guard h.utf8.count <= 45, !h.utf8.contains(0), inet_pton(AF_INET6, h, &ip) == 1 else { throw PortFormError.badHost }
        } else {
            let allowed = Set("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-_".utf8)
            let labels = (h.hasSuffix(".") ? String(h.dropLast()) : h).split(separator: ".", omittingEmptySubsequences: false)
            guard !h.isEmpty, h.utf8.count <= 253, !labels.isEmpty,
                  labels.allSatisfy({ !$0.isEmpty && $0.utf8.count <= 63 && !$0.hasPrefix("-") && !$0.hasSuffix("-") && $0.utf8.allSatisfy(allowed.contains) }) else {
                throw PortFormError.badHost
            }
        }
        let title = trimmed(name)
        guard title.count <= 100, title.rangeOfCharacter(from: .controlCharacters) == nil else { throw PortFormError.badName }
        return PortRule(id: id ?? UUID().uuidString, name: title.isEmpty ? "TCP \(h):\(remotePort)" : title,
                        localPort: localPort, remoteHost: h, remotePort: remotePort)
    }
}

struct PortTelemetry: Decodable, Equatable {
    let id: String
    let status: String
    var effectivePort: Int?
    var errorKind: String?
    var errorMsg: String?
    var connErrorKind: String?
    var connErrorMsg: String?
    var activeConns: UInt64?
    var totalConns: UInt64?
    var bytesTx: UInt64?
    var bytesRx: UInt64?

    var confirmedPort: Int? {
        guard status == "running", let p = effectivePort, (1...65535).contains(p) else { return nil }
        return p
    }
    var problem: String? {
        if status == "error" { return Self.explain(errorKind, errorMsg) }
        if connErrorKind != nil || connErrorMsg != nil { return "最近连接：" + Self.explain(connErrorKind, connErrorMsg) }
        return nil
    }
    private static func explain(_ kind: String?, _ detail: String?) -> String {
        let label: String
        switch kind {
        case "local_port_in_use": label = "本机端口已占用"
        case "remote_refused": label = "远端服务拒绝连接"
        case "remote_timeout": label = "连接超时"
        case "policy_denied": label = "被控端未授权"
        case "disconnected": label = "连接已断开"
        default: label = "转发失败"
        }
        let text = String((detail ?? "").prefix(320))
        return text.isEmpty ? label : "\(label)：\(text)"
    }
}

@MainActor
final class PortsToolModel: ObservableObject {
    enum Phase: Equatable { case connecting, ready, unavailable, disconnected }
    enum Pending { case starting, stopping }
    @Published private(set) var phase: Phase = .connecting
    @Published private(set) var policy = ""
    @Published private(set) var rules: [PortRule] = []
    @Published private(set) var states: [String: PortTelemetry] = [:]
    @Published private(set) var pending: [String: Pending] = [:]
    @Published private(set) var problem: String?
    private var store: UserDefaults?
    private var storageKey: String?
    private let decoder: JSONDecoder = {
        let d = JSONDecoder(); d.keyDecodingStrategy = .convertFromSnakeCase; return d
    }()
    // Bind once to the authenticated peer, not to its mutable display name. No live
    // listener, host-issued token or auto-start preference is saved to disk.
    func configure(peerID: String, defaults: UserDefaults = .standard) {
        guard !peerID.isEmpty, storageKey == nil else { return }
        let key = "GDesk.ports.v1." + peerID
        storageKey = key; store = defaults
        guard let bytes = defaults.data(forKey: key), bytes.count < 256 * 1024,
              let saved = try? JSONDecoder().decode([PortRule].self, from: bytes) else { return }
        var ids = Set<String>()
        rules = saved.prefix(128).filter { rule in
            guard !rule.id.isEmpty, rule.id.utf8.count <= 64,
                  (try? PortDraft(rule).validated()) == rule else { return false }
            return ids.insert(rule.id).inserted
        }
    }

    var activeCount: Int {
        guard phase == .ready else { return 0 }
        return states.values.filter { $0.confirmedPort != nil }.count
    }
    var needsSession: Bool {
        phase == .ready && (!pending.isEmpty || states.values.contains { $0.confirmedPort != nil || $0.status == "authorizing" })
    }
    func busy(_ id: String) -> Bool {
        pending[id] != nil || states[id]?.confirmedPort != nil || states[id]?.status == "authorizing"
    }

    @discardableResult func save(_ draft: PortDraft) throws -> PortRule {
        let rule = try draft.validated()
        if let i = rules.firstIndex(where: { $0.id == rule.id }) {
            guard !busy(rule.id) else { throw PortFormError.busy }
            rules[i] = rule
            states.removeValue(forKey: rule.id)
        } else {
            guard draft.id == nil else { throw PortFormError.missing }
            guard rules.count < 128 else { throw PortFormError.limit }
            rules.append(rule)
        }
        persist()
        return rule
    }
    func remove(_ id: String) throws {
        guard !busy(id) else { throw PortFormError.busy }
        rules.removeAll { $0.id == id }
        states.removeValue(forKey: id); persist()
    }
    private func persist() {
        if let key = storageKey, let data = try? JSONEncoder().encode(rules) { store?.set(data, forKey: key) }
    }

    // Android and iOS pass the same JSON text directly to the negotiated Kind::Tcp
    // action stream. The Rust core always owns the 127.0.0.1 socket.
    func start(_ id: String, send: (String) -> Bool) throws {
        guard phase == .ready else { throw PortFormError.notReady }
        guard let r = rules.first(where: { $0.id == id }) else { throw PortFormError.missing }
        guard !busy(id) else { throw PortFormError.busy }
        try submit(["op":"start", "rule_id":id, "name":r.name, "local_port":r.localPort,
                    "remote_host":r.remoteHost, "remote_port":r.remotePort], id: id, action: .starting, send: send)
    }
    func stop(_ id: String, send: (String) -> Bool) throws {
        guard phase == .ready else { throw PortFormError.notReady }
        guard busy(id), pending[id] != .stopping else { return }
        try submit(["op":"stop", "rule_id":id], id: id, action: .stopping, send: send)
    }
    private func submit(_ fields: [String: Any], id: String, action: Pending, send: (String) -> Bool) throws {
        let data = try JSONSerialization.data(withJSONObject: fields)
        let old = pending[id]
        pending[id] = action
        guard send(String(decoding: data, as: UTF8.self)) else {
            pending[id] = old
            throw PortFormError.command
        }
    }

    // States are full snapshots. Rust keeps stopped IDs, so never resurrect a
    // deleted preset from a late telemetry tick. Green means a real bound port
    // and a host ACK, not just that a start command was enqueued.
    func receive(name: String, payload: String) {
        guard phase != .disconnected, phase != .unavailable else { return }
        switch name {
        case "portReady":
            struct Welcome: Decodable { let version: Int; let policySummary: String? }
            guard let w = try? decoder.decode(Welcome.self, from: Data(payload.utf8)), w.version == 2 else {
                phase = .unavailable; problem = "对端不支持端口映射 v2，请更新 GDesk。"; break
            }
            phase = .ready; policy = String((w.policySummary ?? "").prefix(400)); problem = nil
        case "portIncompatible":
            phase = .unavailable; problem = payload.isEmpty ? "对端不支持端口映射 v2。" : String(payload.prefix(400))
            pending = [:]; states = [:]
        case "portState":
            guard phase == .ready else { return }
            guard payload.utf8.count <= 512 * 1024,
                  let incoming = try? decoder.decode([PortTelemetry].self, from: Data(payload.utf8)) else {
                problem = "未能读取映射状态，请等待下一次刷新；如需立即停止，可断开会话。"
                return
            }
            let own = Set(rules.map(\.id))
            var next: [String: PortTelemetry] = [:], waiting = pending
            for row in incoming where own.contains(row.id) {
                next[row.id] = row
                if waiting[row.id] == .starting && ["authorizing", "running", "error"].contains(row.status) ||
                   waiting[row.id] == .stopping && ["stopped", "disconnected", "error"].contains(row.status) {
                    waiting.removeValue(forKey: row.id)
                }
            }
            if next != states { states = next }
            if waiting != pending { pending = waiting }
            if problem != nil { problem = nil }
        case "portDisconnected":
            disconnected(payload)
        default: break
        }
    }
    func disconnected(_ reason: String = "") {
        guard phase != .disconnected else { return }
        let previous = phase
        phase = .disconnected; states = [:]; pending = [:]
        if previous != .unavailable {
            problem = reason.isEmpty ? "会话已断开，本机端口已释放。" : String(reason.prefix(400))
        }
    }
}
