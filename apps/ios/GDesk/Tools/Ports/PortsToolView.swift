import SwiftUI
import UIKit

extension PortsToolModel {
    func receive(_ event: DeskToolEvent) {
        receive(name: event.name, payload: event.payload)
    }
}

@MainActor
struct PortsToolView: View {
    @ObservedObject var session: DeskToolSession
    @ObservedObject private var model: PortsToolModel
    @State private var editor: PortEditorRequest?
    @State private var deleting: PortRule?
    @State private var showDisconnect = false
    @State private var notice: String?
    @State private var web: PortWebPage?

    init(session: DeskToolSession) {
        self.session = session
        self._model = ObservedObject(wrappedValue: session.ports)
    }

    var body: some View {
        List {
            Section {
                LabeledContent("设备", value: session.name)
                HStack {
                    Label(statusText, systemImage: model.activeCount > 0 ? "circle.fill" : "circle")
                        .foregroundStyle(model.activeCount > 0 ? Color.green : Color.secondary)
                    Spacer()
                    if model.phase == .connecting { ProgressView() }
                }
                if !model.policy.isEmpty { Text(model.policy).font(.footnote).foregroundStyle(.secondary) }
                if let problem = model.problem { Label(problem, systemImage: "info.circle").font(.footnote) }
            } footer: {
                Text("只有本机能连接 127.0.0.1。收起此页可在 GDesk 前台继续使用映射；进入后台或断开后请重新连接。")
            }
            Section {
                Button { editor = PortEditorRequest(draft: PortDraft()) } label: {
                    Label("添加映射", systemImage: "plus")
                }.accessibilityIdentifier("ports.add")
                if model.rules.isEmpty {
                    Text("为这台设备添加一条映射，或从 SSH、远程桌面等预设开始。")
                        .font(.footnote).foregroundStyle(.secondary)
                }
            } header: { Text("此设备的映射") }
            ForEach(model.rules) { rule in
                Section {
                    ruleContent(rule)
                }
            }
            if model.needsSession {
                Section {
                    Button("断开并停止所有映射", role: .destructive) { showDisconnect = true }
                }
            }
        }
        .navigationTitle("端口映射")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button(model.needsSession ? "收起" : "完成") { session.hide() }
                    .accessibilityIdentifier("ports.hide")
            }
        }
        .sheet(item: $editor) { request in
            PortEditorView(draft: request.draft, canStart: model.phase == .ready) { draft, start in
                let saved = try model.save(draft)
                if start {
                    // The preset is saved even if the live session disappeared while editing;
                    // close the editor and explain that no rule was started.
                    do { try model.start(saved.id, send: session.send) }
                    catch { notice = "预设已保存，未能启动：\(error.localizedDescription)" }
                }
            }
        }
        .sheet(item: $web) { page in BrowserView(url: page.url) }
        .confirmationDialog("删除这条预设？", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }), titleVisibility: .visible, presenting: deleting) { rule in
            Button("删除「\(rule.name)」", role: .destructive) { attempt { try model.remove(rule.id) } }
            Button("取消", role: .cancel) { }
        }
        .confirmationDialog("断开后本机端口立即释放", isPresented: $showDisconnect, titleVisibility: .visible) {
            Button("断开并停止", role: .destructive) { session.close() }
            Button("取消", role: .cancel) { }
        }
        .alert("端口映射", isPresented: Binding(get: { notice != nil }, set: { if !$0 { notice = nil } })) {
            Button("好", role: .cancel) { notice = nil }
        } message: { Text(notice ?? "") }
        .accessibilityIdentifier("ports.screen")
    }

    private var statusText: String {
        switch model.phase {
        case .ready: return model.activeCount > 0 ? "\(model.activeCount) 条映射运行中" : "会话已就绪"
        case .connecting: return session.status.isEmpty ? "正在连接…" : session.status
        case .unavailable: return "对端暂不支持"
        case .disconnected: return "已断开"
        }
    }
    @ViewBuilder private func ruleContent(_ rule: PortRule) -> some View {
        let state = model.states[rule.id]
        let bound = state?.confirmedPort
        HStack(alignment: .firstTextBaseline) {
            Text(rule.name).font(.headline)
            Spacer()
            Text(label(for: rule.id)).font(.subheadline)
                .foregroundStyle(bound != nil ? Color.green : Color.secondary)
        }
        VStack(alignment: .leading, spacing: 5) {
            Label(bound.map { "127.0.0.1:\($0)" } ?? rule.localDescription, systemImage: "iphone")
            Label(rule.target, systemImage: "arrow.turn.down.right")
        }.font(.subheadline.monospacedDigit()).textSelection(.enabled)
        if let s = state, bound != nil {
            Text("连接 \(s.activeConns ?? 0)/\(s.totalConns ?? 0)  ·  ↑ \(bytes(s.bytesTx))  ↓ \(bytes(s.bytesRx))")
                .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
        }
        if let error = state?.problem {
            Label(error, systemImage: "exclamationmark.triangle").font(.footnote).foregroundStyle(.orange)
        }
        if model.busy(rule.id) {
            Button(role: .destructive) { attempt { try model.stop(rule.id, send: session.send) } } label: {
                Label("停止", systemImage: "stop.circle")
            }.disabled(model.pending[rule.id] == .stopping).accessibilityLabel("停止 " + rule.name)
            if let p = bound {
                Button {
                    UIPasteboard.general.setItems([["public.utf8-plain-text":"127.0.0.1:\(p)"]], options: [.localOnly: true])
                } label: { Label("复制本机地址", systemImage: "doc.on.doc") }
                if [80, 443, 3000, 8000, 8080, 8443].contains(rule.remotePort) {
                    Button {
                        let scheme = [443, 8443].contains(rule.remotePort) ? "https" : "http"
                        if let url = URL(string: "\(scheme)://127.0.0.1:\(p)/") { web = PortWebPage(url: url) }
                    } label: { Label("在这里打开网页", systemImage: "safari") }
                }
            }
        } else {
            HStack {
                Button { attempt { try model.start(rule.id, send: session.send) } } label: {
                    Label("启动", systemImage: "play.fill")
                }.disabled(model.phase != .ready).accessibilityLabel("启动 \(rule.name)")
                Spacer()
                Menu {
                    Button { editor = PortEditorRequest(draft: PortDraft(rule)) } label: { Label("编辑", systemImage: "pencil") }
                    Button(role: .destructive) { deleting = rule } label: { Label("删除", systemImage: "trash") }
                } label: { Image(systemName: "ellipsis.circle").frame(minWidth: 44, minHeight: 44) }
                .accessibilityLabel("管理 \(rule.name)")
            }.buttonStyle(.borderless)
        }
    }
    private func bytes(_ value: UInt64?) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(clamping: value ?? 0), countStyle: .file)
    }
    private func label(for id: String) -> String {
        if let p = model.pending[id] { return p == .starting ? "正在启动" : "正在停止" }
        switch model.states[id]?.status {
        case "running": return model.states[id]?.confirmedPort == nil ? "等待监听地址" : "运行中"
        case "authorizing": return "等待被控端确认"
        case "error": return "启动失败"
        case "disconnected": return "已断开"
        default: return "已停止"
        }
    }
    private func attempt(_ work: () throws -> Void) {
        do { try work() } catch { notice = error.localizedDescription }
    }
}

private struct PortEditorRequest: Identifiable { let id = UUID(); var draft: PortDraft }
private struct PortWebPage: Identifiable { var id: URL { url }; let url: URL }

@MainActor
private struct PortEditorView: View {
    @Environment(\.dismiss) var dismiss
    @State private var draft: PortDraft
    @State private var problem: String?
    let canStart: Bool
    var onSave: (PortDraft, Bool) throws -> Void
    init(draft: PortDraft, canStart: Bool, onSave: @escaping (PortDraft, Bool) throws -> Void) {
        self._draft = State(initialValue: draft); self.canStart = canStart; self.onSave = onSave
    }
    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Menu {
                        ForEach(Array(PortDraft.presets.enumerated()), id: \.offset) { _, p in
                            Button(p.name) {
                                let id = draft.id; draft = p; draft.id = id; problem = nil
                            }
                        }
                    } label: { Label("填入常用预设", systemImage: "list.bullet") }
                    TextField("名称（可选）", text: $draft.name).accessibilityIdentifier("ports.name")
                }
                Section {
                    TextField("本机端口（留空为自动）", text: $draft.local).keyboardType(.numberPad)
                } header: { Text("主控端 · 127.0.0.1") }
                Section {
                    TextField("主机名或 IP", text: $draft.host).keyboardType(.asciiCapable)
                    TextField("目标端口", text: $draft.remote).keyboardType(.numberPad)
                        .accessibilityIdentifier("ports.remotePort")
                } header: { Text("被控端可访问的服务") } footer: {
                    Text("127.0.0.1 表示被控电脑本身。其他目标须符合该电脑已有的访问策略。")
                }
                Section("映射方向") {
                    Label("监听 " + localPreview, systemImage: "iphone")
                    Label("目标 " + targetPreview, systemImage: "arrow.turn.down.right")
                }.font(.subheadline.monospacedDigit()).accessibilityElement(children: .combine)
                if let problem { Text(problem).foregroundStyle(.red).accessibilityIdentifier("ports.error") }
                Section {
                    Button("保存并启动") { save(start: true) }.disabled(!canStart)
                }
            }
            .textInputAutocapitalization(.never).autocorrectionDisabled()
            .navigationTitle(draft.id == nil ? "添加映射" : "编辑映射").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) { Button("保存") { save(start: false) } }
            }
        }
    }
    private var localPreview: String {
        let value = draft.local.trimmingCharacters(in: .whitespacesAndNewlines)
        return "127.0.0.1:" + (value.isEmpty || value == "0" ? "自动" : value)
    }
    private var targetPreview: String {
        let value = draft.host.trimmingCharacters(in: .whitespacesAndNewlines)
        let host = value.isEmpty ? "127.0.0.1" : value
        let address = host.contains(":") && !host.hasPrefix("[") ? "[" + host + "]" : host
        let port = draft.remote.trimmingCharacters(in: .whitespacesAndNewlines)
        return address + ":" + (port.isEmpty ? "待填写" : port)
    }
    private func save(start: Bool) {
        do { try onSave(draft, start); dismiss() }
        catch { problem = error.localizedDescription }
    }
}
