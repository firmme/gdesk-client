import SwiftUI

struct DeskToolEvent {
    let name:String
    let payload:String
    let data:Data
    init(name:String,payload:String="",data:Data=Data()){
        self.name=name;self.payload=payload;self.data=data
    }
    init(_ event:String,_ data:Data){
        if let separator=event.firstIndex(of:" "){
            name=String(event[..<separator])
            payload=String(event[event.index(after:separator)...])
        }else{name=event;payload=""}
        self.data=data
    }
}

/// Tools reuse the authenticated controller transport, but never the remote-desktop
/// input/media pipeline. Every callback belongs to exactly one live session handle.
@MainActor
final class DeskToolSession:ObservableObject,Identifiable {
    let id=UUID()
    let name:String
    let kind:DeskToolKind
    let machine:String
    let resumeScope:String
    @Published private(set) var status="正在建立连接…"
    @Published private(set) var connected=false
    @Published private(set) var ended=false
    let ports=PortsToolModel()
    private let sender:(String)->Bool
    private let hideAction:()->Void
    private let closeAction:()->Void
    private var receiver:((DeskToolEvent)->Void)?
    private var pending=[DeskToolEvent]()
    private var pendingBytes=0
    init(name:String,machine:String,kind:DeskToolKind,resumeScope:String="",
         send:@escaping(String)->Bool,hide:@escaping()->Void,close:@escaping()->Void){
        self.name=name;self.machine=machine;self.kind=kind;self.resumeScope=resumeScope
        sender=send;hideAction=hide;closeAction=close
    }
    func attach(_ receiver:@escaping(DeskToolEvent)->Void){
        self.receiver=receiver
        // Events may arrive before the SwiftUI view completes its transition.
        let initial=pending;pending=[];pendingBytes=0
        initial.forEach(receiver)
    }
    func detach(){receiver=nil}
    @discardableResult func send(_ command:String)->Bool {
        guard connected,!ended,!command.isEmpty else{return false}
        return sender(command)
    }
    func hide(){hideAction()}
    func close(){closeAction()}
    func receive(_ event:DeskToolEvent){
        guard !ended else{return}
        switch event.name {
        case "path":connected=true;status="已连接 · "+event.payload
        case "error","revoked":connected=false;status="连接失败："+(event.payload.nonEmpty ?? "对端连接已结束")
        case "closed":connected=false;ended=true
            if !status.hasPrefix("连接失败"),!status.hasPrefix("错误："){status=event.payload.nonEmpty ?? "连接已断开"}
        default:break
        }
        if kind == .ports {
            ports.receive(event)
            if ended{ports.disconnected()}
        }
        if let receiver{receiver(event);return}
        // Only startup is buffered. TCP's persistent model already consumes its
        // own events; do not accumulate hidden-panel events for the life of a tunnel.
        if kind == .ports{return}
        let bytes=event.payload.utf8.count+event.data.count
        if event.name=="termScreen",let index=pending.lastIndex(where:{$0.name==event.name && $0.payload==event.payload}){
            let previous=pending.remove(at:index)
            pendingBytes-=previous.payload.utf8.count+previous.data.count
        }
        if pending.count>=64 || pendingBytes+bytes>8*1024*1024 {
            pending=[];pendingBytes=0
            connected=false;ended=true
            status="工具启动事件积压，请关闭后重新连接。"
            pending=[DeskToolEvent(name:"error",payload:status),DeskToolEvent(name:"closed",payload:status)]
            return
        }
        pending.append(event);pendingBytes+=bytes
    }
    func disconnected(_ reason:String){
        guard !ended else{return}
        receive(DeskToolEvent(name:"closed",payload:reason))
    }
}
