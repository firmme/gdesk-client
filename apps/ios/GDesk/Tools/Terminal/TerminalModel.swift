import Combine
import Foundation

/// Coalesce screen snapshots, not input or protocol/state events. The main thread
/// never decodes large terminal grids; switching sessions/tabs invalidates pending work.
@MainActor final class TerminalViewport: ObservableObject {
    @Published private(set) var packet: TerminalScreenPacket?
    @Published private(set) var malformed=false
    private var epoch:UInt64=0, busy=false
    private var pending:Data?
    private let queue=DispatchQueue(label:"fun.gblg.gdesk.terminal.cells",qos:.userInteractive)
    func clear() { epoch &+= 1; pending=nil; packet=nil; malformed=false }
    func submit(_ data: Data) {
        if busy { pending=data; return }
        busy=true
        let token=epoch
        queue.async { [weak self] in
            let decoded=TerminalScreenPacket(data)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                if self.epoch==token {
                    if let decoded { self.packet=decoded }
                    if self.malformed != (decoded==nil) { self.malformed=decoded==nil }
                }
                self.busy=false
                if let p=self.pending { self.pending=nil; self.submit(p) }
            }
        }
    }
}

struct TerminalShell: Identifiable, Decodable { let id, label:String }
struct TerminalTab: Identifiable, Decodable {
    let id:UInt64, title,status:String
    let error:String?, exit_code:Int?
}
private struct TerminalWelcome:Decodable { let version:Int; let shells:[TerminalShell]; let default_shell:String }

@MainActor final class TerminalModel: ObservableObject {
    @Published private(set) var tabs=[TerminalTab]()
    @Published private(set) var shells=[TerminalShell]()
    @Published private(set) var active:UInt64?
    @Published private(set) var notice=""
    @Published private(set) var ready=false
    @Published private(set) var ended=false
    @Published var fontSize:CGFloat=14
    @Published var modifiers=TerminalModifiers()
    let viewport=TerminalViewport()
    private let write:(String)->Bool
    private var defaultShell="", retired=[UInt64](), newTabPending=false
    private var sizes=[UInt64:TerminalGeometry](), geometry:TerminalGeometry?
    private var recent=[UInt64:Data](), recentOrder=[UInt64]()
    var current:TerminalTab? { tabs.first { $0.id==active } }
    var canInput:Bool { ready && !ended && current?.status=="running" }
    var canOpen:Bool { ready && !ended && !newTabPending && tabs.count<12 }
    init(send:@escaping (String)->Bool) { write=send }

    func receive(_ event:DeskToolEvent) {
        switch event.name {
        case "termReady":
            guard !ended, let w=decode(TerminalWelcome.self,event.payload), w.version==2 else { return }
            shells=Array(w.shells.filter { !$0.id.isEmpty }.prefix(24))
            defaultShell=w.default_shell; ready=true; notice=""
        case "termIncompatible","termDisconnected","closed","error","revoked":
            end(event.payload)
        case "termNotice":
            if !ended { notice=event.payload }
        case "termTab":
            guard !ended, let tab=decode(TerminalTab.self,event.payload), tab.id>0,
                  !retired.contains(tab.id), ["connecting","running","closed","disconnected","exited"].contains(tab.status) else { return }
            if tab.status=="closed" { remove(tab.id); return }
            if let i=tabs.firstIndex(where:{ $0.id==tab.id }) { tabs[i]=tab }
            else {
                guard tabs.count<12 else { _=command(["op":"close","tab_id":tab.id]); return }
                tabs.append(tab); newTabPending=false; setActive(tab.id)
            }
            if active==tab.id {
                if tab.status=="running" { resizeIfNeeded() }
                else if tab.status != "connecting" { modifiers=[] }
            }
        case "termScreen":
            guard !ended, let id=UInt64(event.payload), tabs.contains(where:{$0.id==id}),
                  (11...TerminalScreenPacket.maxBytes).contains(event.data.count) else { return }
            cache(event.data,id:id)
            if id==active { viewport.submit(event.data) }
        default: break
        }
    }

    private func decode<T:Decodable>(_ type:T.Type,_ json:String)->T? {
        guard json.utf8.count<=65_536 else { return nil }
        return try? JSONDecoder().decode(type,from:Data(json.utf8))
    }
    private func cache(_ p:Data,id:UInt64) {
        recent[id]=p; recentOrder.removeAll { $0==id }; recentOrder.append(id)
        var total=recent.values.reduce(0){$0+$1.count}
        while total>8*1024*1024 && recentOrder.count>1 {
            let removed=recentOrder.removeFirst()
            if let old=recent.removeValue(forKey:removed) { total-=old.count }
        }
    }
    private func command(_ dict:[String:Any])->Bool {
        guard !ended, JSONSerialization.isValidJSONObject(dict),
              let b=try? JSONSerialization.data(withJSONObject:dict),
              let s=String(data:b,encoding:.utf8), write(s) else {
            if !ended { warn("操作未发送，请检查连接后重试。") }
            return false
        }
        return true
    }
    func warn(_ text:String) {
        notice=text
    }
    func end(_ reason:String) {
        if ended { return }
        ended=true; ready=false; newTabPending=false; modifiers=[]
        notice=reason.isEmpty ? "终端已断开。未发送的输入不会自动重放。" : reason
    }
    private func setActive(_ id:UInt64?) {
        guard active != id else { return }
        active=id; modifiers=[]; viewport.clear()
        if let id, let packet=recent[id] { viewport.submit(packet) }
    }
    func select(_ id:UInt64) {
        guard tabs.contains(where:{$0.id==id}) else { return }
        if !ended && !command(["op":"active","tab_id":id]) { return }
        setActive(id); resizeIfNeeded()
    }
    func open(_ shell:String?) {
        guard canOpen else { return }
        let id=shell ?? defaultShell
        guard shell==nil || shells.contains(where:{$0.id==id}) else { return }
        let fit=geometry ?? TerminalGeometry(rows:28,columns:64)
        if command(["op":"open","shell_id":id,"rows":fit.rows,"cols":fit.columns]) {
            newTabPending=true; objectWillChange.send()
        }
    }
    func close(_ id:UInt64) {
        guard let tab=tabs.first(where:{$0.id==id}) else { return }
        if !ended && ["connecting","running"].contains(tab.status) && !command(["op":"close","tab_id":id]) { return }
        remove(id)
    }
    private func remove(_ id:UInt64) {
        retired.append(id); if retired.count>32 { retired.removeFirst() }
        tabs.removeAll { $0.id==id }; recent[id]=nil; sizes[id]=nil
        recentOrder.removeAll { $0==id }
        if active==id {
            let next=tabs.last?.id; setActive(next)
            if !ended, let next { _=command(["op":"active","tab_id":next]); resizeIfNeeded() }
        }
    }
    func fit(_ fit:TerminalGeometry) { geometry=fit; resizeIfNeeded() }
    private func resizeIfNeeded() {
        guard let id=active, let fit=geometry, canInput, sizes[id] != fit else { return }
        if command(["op":"resize","tab_id":id,"rows":fit.rows,"cols":fit.columns]) { sizes[id]=fit }
    }
    func scroll(_ offset:Int,to id:UInt64) {
        guard canInput, active==id else { return }
        _=command(["op":"scroll","tab_id":id,"offset":max(0,min(4000,offset))])
    }
    @discardableResult func input(_ data:Data, to id:UInt64)->Bool {
        guard canInput, active==id, !data.isEmpty, data.count<=256*1024+12 else { return false }
        let alphabet=Array("0123456789abcdef".utf8)
        var hex=[UInt8](); hex.reserveCapacity(data.count*2)
        for b in data { hex.append(alphabet[Int(b>>4)]); hex.append(alphabet[Int(b&15)]) }
        // One bounded envelope: no half-paste if enqueueing fails. The core chunks it into 64 KiB wire frames.
        return command(["op":"input","tab_id":id,"hex":String(decoding:hex,as:UTF8.self)])
    }
    func typed(_ text:String,tab:UInt64,hardware:TerminalModifiers=[]) {
        guard active==tab, canInput else { return }
        let mods=modifiers.union(hardware); modifiers=[]
        if let bytes=TerminalInput.typed(text,mods) { _=input(bytes,to:tab) }
    }
    func key(_ key:TerminalKey,tab:UInt64,hardware:TerminalModifiers=[]) {
        guard active==tab, canInput else { return }
        let mods=modifiers.union(hardware); modifiers=[]
        _=input(TerminalInput.key(key,mods,applicationCursor:viewport.packet?.applicationCursor==true),to:tab)
    }
}
struct TerminalGeometry:Equatable {
    let rows,columns:Int
    init(rows:Int,columns:Int) {
        self.rows=min(200,max(6,rows)); self.columns=min(400,max(20,columns))
    }
    init(size:CGSize,cell:CGSize,padding:CGFloat) {
        let h=min(200,max(0,floor((size.height-2*padding)/max(1,cell.height))))
        let w=min(400,max(0,floor((size.width-2*padding)/max(1,cell.width))))
        self.init(rows:Int(h),columns:Int(w))
    }
}
