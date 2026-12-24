import SwiftUI

struct ToolScreen:View {
    @ObservedObject var session:DeskToolSession
    var body:some View{
        NavigationStack{
            switch session.kind {
            case .files:FilesToolView(session:session)
            case .terminal:TerminalToolView(session:session)
            case .ports:PortsToolView(session:session)
            case .benchmark:BenchmarkToolView(session:session)
            }
        }
    }
}
struct PortToolLabel:View {
    @ObservedObject var session:DeskToolSession
    var body:some View{
        PortActivityLabel(model:session.ports)
    }
}
private struct PortActivityLabel:View{
    @ObservedObject var model:PortsToolModel
    var body:some View{
        HStack{
            Label("端口映射",systemImage:DeskToolKind.ports.icon)
            Spacer()
            if model.activeCount>0{
                Circle().fill(.green).frame(width:8,height:8)
                Text("\(model.activeCount)").font(.caption).foregroundStyle(.secondary)
            }
        }.accessibilityLabel(model.activeCount>0 ? "端口映射，\(model.activeCount) 个正在运行":"端口映射")
    }
}
struct HiddenPortsBanner:View{
    @ObservedObject var session:DeskToolSession
    @EnvironmentObject var store:DeskStore
    var body:some View{
        HStack{
            Button{store.restoreTool()}label:{
                VStack(alignment:.leading,spacing:2){
                    PortToolLabel(session:session)
                    Text(session.name+" · 点此返回").font(.caption).foregroundStyle(.secondary)
                }
            }.buttonStyle(.plain)
            Button("断开",role:.destructive){store.closeTool()}.font(.subheadline)
        }.padding(.horizontal,16).padding(.vertical,8).background(.regularMaterial)
        .accessibilityIdentifier("tool.hiddenPorts")
    }
}
