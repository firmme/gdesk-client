import SwiftUI
import UIKit

struct TerminalToolView:View {
    @ObservedObject var session:DeskToolSession
    @StateObject private var model:TerminalModel
    @State private var keyboardToken:UInt=0
    @State private var keyboardUp=false
    @State private var selected:TerminalSelection?
    @State private var confirmPaste:TerminalPaste?
    @State private var confirmClose:UInt64?
    @Environment(\.scenePhase) private var scenePhase
    init(session:DeskToolSession) {
        self.session=session
        _model=StateObject(wrappedValue:TerminalModel(send:{[weak session] in session?.send($0)==true}))
    }

    var body:some View {
        VStack(spacing:0) {
            HStack(spacing:8) {
                ScrollView(.horizontal,showsIndicators:false) {
                    HStack(spacing:6) {
                        ForEach(model.tabs) { tab in
                            Button { model.select(tab.id) } label:{
                                Label(tab.title.isEmpty ? "终端" : tab.title,
                                    systemImage:tab.status=="running" ? "terminal.fill" : "terminal")
                                    .lineLimit(1).padding(.horizontal,9).frame(minHeight:44)
                            }
                            .buttonStyle(.plain)
                            .background(model.active==tab.id ? Color.accentColor.opacity(0.16) : Color.clear,in:Capsule())
                            .accessibilityLabel(tab.title.isEmpty ? "终端" : tab.title)
                            .accessibilityValue(tab.status=="running" ? "运行中" : tab.status=="connecting" ? "连接中" : tab.status=="exited" ? "已退出" : "已断开")
                            .accessibilityAddTraits(model.active==tab.id ? .isSelected : [])
                            .contextMenu {
                                Button("关闭这个终端",role:.destructive) { confirmClose=tab.id }
                            }
                        }
                        if model.tabs.isEmpty {
                            Text(model.ready && !model.ended ? "从右侧新建终端" : "终端")
                                .font(.subheadline).foregroundStyle(.secondary).padding(.horizontal,4)
                        }
                    }
                }
                Menu {
                    if model.shells.isEmpty { Button("默认 Shell"){model.open(nil)} }
                    else { ForEach(model.shells) { s in Button(s.label.isEmpty ? s.id : s.label){model.open(s.id)} } }
                } label:{Image(systemName:"plus").frame(minWidth:44,minHeight:44)}
                    .accessibilityLabel("新建终端").accessibilityHint("选择远端 Shell").disabled(!model.canOpen)
                Menu {
                    Button("放大字体",systemImage:"plus.magnifyingglass"){model.fontSize=min(24,model.fontSize+1)}
                    Button("缩小字体",systemImage:"minus.magnifyingglass"){model.fontSize=max(10,model.fontSize-1)}
                    Button("选择或复制当前屏",systemImage:"selection.pin.in.out") {
                        if let value=model.viewport.packet?.visibleText, !value.isEmpty { selected = .init(text:value) }
                    }.disabled(model.active==nil)
                    if let id=model.active {
                        Button("关闭当前终端",systemImage:"xmark.circle",role:.destructive){confirmClose=id}
                    }
                } label:{Image(systemName:"ellipsis.circle").frame(minWidth:44,minHeight:44)}.accessibilityLabel("终端选项")
            }
            .padding(.horizontal,8)
            if !statusLine.isEmpty {
                Text(statusLine).font(.caption).foregroundStyle(.secondary)
                    .frame(maxWidth:.infinity,alignment:.leading).padding(.horizontal,12).padding(.bottom,5)
            }
            TerminalCanvasStack(model:model,tab:model.active,canInput:model.canInput,fontSize:model.fontSize,
                keyboardToken:keyboardToken,onKeyboard:{keyboardUp=$0},
                onSelect:{selected = .init(text:$0)},onPaste:offerPaste)
                .frame(maxWidth:.infinity,maxHeight:.infinity)
            HStack(spacing:4) {
                Button {keyboardToken &+= 1} label:{
                    Image(systemName:keyboardUp ? "keyboard.chevron.compact.down":"keyboard").frame(minWidth:44,minHeight:44)
                }.accessibilityLabel(keyboardUp ? "收起输入法":"打开输入法")
                ScrollView(.horizontal,showsIndicators:false) {
                    HStack(spacing:4) {
                        modifier("Ctrl",.control); modifier("Alt",.alt); modifier("⇧",.shift)
                        shortcut("^C","中断") { if let id=model.active { model.modifiers=[]; _=model.input(Data([3]),to:id) } }
                        terminalKey("Esc",.escape); terminalKey("Tab",.tab)
                        terminalKey("←",.left,"向左");terminalKey("↑",.up,"向上")
                        terminalKey("↓",.down,"向下");terminalKey("→",.right,"向右")
                        terminalKey("Home",.home);terminalKey("End",.end)
                        terminalKey("PgUp",.pageUp);terminalKey("PgDn",.pageDown)
                        terminalKey("Del",.delete)
                    }
                }
                // Native paste affordance supplies only the user's explicitly pasted data.
                PasteButton(payloadType:String.self){ values in
                    if let t=values.first,let id=model.active { offerPaste(t,id) }
                }.labelStyle(.iconOnly).accessibilityLabel("粘贴到当前终端")
            }
            .padding(.horizontal,4).background(.bar).disabled(!model.canInput)
        }
        .navigationTitle(session.name.isEmpty ? "远程终端" : session.name+" · 终端")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement:.cancellationAction) {
                Button(model.ended || session.ended ? "返回" : "断开",role:.destructive) { session.close() }
                    .accessibilityIdentifier("terminal.disconnect")
            }
        }
        .onAppear {
            session.attach { [weak target = model] event in target?.receive(event) }
            if session.ended {model.end(session.status)}
        }
        .onChange(of:session.ended) { _,done in if done { model.end(session.status); confirmPaste=nil } }
        .onChange(of:model.active) { _,_ in confirmPaste=nil }
        .onChange(of:scenePhase) { _,phase in if phase != .active { confirmPaste=nil; model.modifiers=[] } }
        .onDisappear { session.detach(); confirmPaste=nil; model.modifiers=[] }
        .sheet(item:$selected) { selection in
            NavigationStack {
                TerminalSelectableText(value:selection.text).navigationTitle("选择终端文本")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement:.topBarLeading){Button("完成"){selected=nil}}
                        ToolbarItem(placement:.topBarTrailing){Button("复制全部"){UIPasteboard.general.string=selection.text;selected=nil}}
                    }
            }.presentationDetents([.medium,.large])
        }
        .alert("粘贴多行或含控制字符的文本？",isPresented:Binding(
            get:{confirmPaste != nil},set:{if !$0 {confirmPaste=nil}}),presenting:confirmPaste) { item in
                Button("取消",role:.cancel) {}
                Button("粘贴到终端"){ deliverPaste(item) }
        } message:{ item in Text("共 \(item.text.utf8.count) 字节。换行可能直接执行命令。") }
        .alert("关闭这个终端？",isPresented:Binding(
            get:{confirmClose != nil},set:{if !$0 {confirmClose=nil}}),presenting:confirmClose) { id in
                Button("取消",role:.cancel){}
                Button("关闭终端",role:.destructive){model.close(id)}
        } message:{ _ in Text("这个标签中的远端进程会收到关闭请求，其他标签不受影响。") }
    }

    private var statusLine:String {
        if !model.notice.isEmpty { return model.notice }
        if model.ended {return "终端已断开"}
        if !model.ready {return session.status.isEmpty ? "正在协商终端协议…" : session.status}
        guard let t=model.current else{return ""}
        switch t.status {
        case "connecting":return "正在启动 \(t.title.isEmpty ? "远端 Shell" : t.title)…"
        case "disconnected":return t.error ?? "这个终端连接已断开"
        case "exited":return "进程已退出（\(t.exit_code ?? 0)），可查看或复制最后一屏。"
        default:return ""
        }
    }
    private func offerPaste(_ value:String,_ id:UInt64) {
        guard model.canInput,model.active==id,!value.isEmpty else{return}
        guard value.utf8.count<=256*1024 else{model.warn("单次粘贴最多 256 KiB。");return}
        let item=TerminalPaste(tab:id,text:value)
        if value.unicodeScalars.contains(where:{$0.value<32 || (127...159).contains($0.value)}) {confirmPaste=item}
        else {deliverPaste(item)}
    }
    private func deliverPaste(_ item:TerminalPaste) {
        guard model.canInput,model.active==item.tab,
              let bytes=TerminalInput.paste(item.text,bracketed:model.viewport.packet?.bracketedPaste==true) else{return}
        model.modifiers=[]; _=model.input(bytes,to:item.tab)
    }
    private func modifier(_ label:String,_ m:TerminalModifiers)->some View {
        let on=model.modifiers.contains(m)
        return Button(label) {
            if on {model.modifiers.remove(m)} else {model.modifiers.insert(m)}
        }.buttonStyle(.bordered).tint(on ? .accentColor : .secondary)
            .accessibilityAddTraits(on ? .isSelected:[]).accessibilityHint("对下一个按键生效")
    }
    private func shortcut(_ label:String,_ name:String,_ action:@escaping ()->Void)->some View {
        Button(label,action:action).buttonStyle(.bordered).accessibilityLabel(name)
    }
    private func terminalKey(_ label:String,_ key:TerminalKey,_ name:String?=nil)->some View {
        shortcut(label,name ?? label){if let id=model.active {model.key(key,tab:id)}}
    }
}

private struct TerminalCanvasStack:View {
    let model:TerminalModel
    @ObservedObject var screen:TerminalViewport
    let tab:UInt64?,canInput:Bool,fontSize:CGFloat,keyboardToken:UInt
    let onKeyboard:(Bool)->Void,onSelect:(String)->Void,onPaste:(String,UInt64)->Void
    init(model:TerminalModel,tab:UInt64?,canInput:Bool,fontSize:CGFloat,keyboardToken:UInt,
         onKeyboard:@escaping(Bool)->Void,onSelect:@escaping(String)->Void,onPaste:@escaping(String,UInt64)->Void) {
        self.model=model; screen=model.viewport; self.tab=tab; self.canInput=canInput; self.fontSize=fontSize
        self.keyboardToken=keyboardToken; self.onKeyboard=onKeyboard;self.onSelect=onSelect;self.onPaste=onPaste
    }
    var body:some View {
        ZStack(alignment:.topTrailing) {
            TerminalCanvas(viewport:screen,model:model,tab:tab,interactive:canInput,fontSize:fontSize,keyboardToken:keyboardToken,
                           onKeyboard:onKeyboard,onSelect:onSelect,onPaste:onPaste)
            if screen.malformed {
                Text("终端画面数据无效，正在等待下一帧").font(.caption).padding(6).background(.thinMaterial,in:Capsule()).padding(6)
            } else if let back=screen.packet?.scrollback,back>0,let tab,canInput {
                Button("回到最新（\(back)）"){model.scroll(0,to:tab)}
                    .font(.caption).buttonStyle(.borderedProminent).padding(8)
            }
        }
    }
}
private struct TerminalPaste:Identifiable { let id=UUID(),tab:UInt64,text:String }
private struct TerminalSelection:Identifiable {let id=UUID(),text:String}
private struct TerminalSelectableText:UIViewRepresentable {
    let value:String
    func makeUIView(context:Context)->UITextView {
        let v=UITextView();v.isEditable=false;v.isSelectable=true;v.alwaysBounceVertical=true
        v.font = .monospacedSystemFont(ofSize:14,weight:.regular);v.text=value
        v.textContainerInset=UIEdgeInsets(top:12,left:12,bottom:12,right:12)
        v.accessibilityLabel="可选择的终端文本";return v
    }
    func updateUIView(_ uiView:UITextView,context:Context) {}
}
