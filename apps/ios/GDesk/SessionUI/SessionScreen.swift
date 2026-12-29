import SwiftUI
import UIKit
import UniformTypeIdentifiers
import ImageIO

private struct DeskGlass:ViewModifier {
    @Environment(\.accessibilityReduceTransparency) private var opaque
    @ViewBuilder func body(content:Content)->some View{
        if opaque{content.background(Color(uiColor:.secondarySystemBackground),in:Capsule())}
        else{
            #if compiler(>=6.2)
            if #available(iOS 26, *) {content.glassEffect(.regular,in:Capsule())}
            else {content.background(.regularMaterial,in:Capsule())}
            #else
            content.background(.regularMaterial,in:Capsule())
            #endif
        }
    }
}
private enum SessionPanel:String,Identifiable{case controls,clipboard,displays;var id:Self{self}}
struct SessionScreen:View {
    @EnvironmentObject var store:DeskStore
    @Environment(\.displayScale) var scale
    @Environment(\.scenePhase) var phase
    @StateObject private var input:GDeskInteractionController
    @StateObject private var orientation:DeskSessionOrientation
    @State private var panel:SessionPanel?
    @StateObject private var toolbar=DeskFloatingToolbarState()
    @State private var oldIdle=false
    init(input:GDeskInteractionController?=nil,orientation:DeskSessionOrientation?=nil){
        _input=StateObject(wrappedValue:input ?? GDeskInteractionController())
        _orientation=StateObject(wrappedValue:orientation ?? DeskSessionOrientation())
    }
    private func sendViewport(_ size:CGSize,scale:CGFloat){
        guard orientation.readyForViewport else{return}
        store.setViewport(size,scale:scale)
    }
    private var defaultCanvasLayout:GDeskCanvasLayout{
        guard let s=store.session else{return .fit}
        let pref=store.preferences.effective(s.preferencesKey)
        return pref.pixelExact == true ? .pixel:.fit
    }
    private var protectAppContent:Bool{
        guard let s=store.session,s.app,s.android==nil else{return false}
        return store.preferences.effective(s.preferencesKey).avoidDisplayObstructions != false
    }
    private var hideConflictingStatusBar:Bool{
        let c=input.cameraPresentation
        guard c.stage.width>0,c.stage.height>0,!c.rect.isEmpty else{return false}
        if orientation.localRotation{return true}
        if protectAppContent{return false}
        // Stable threshold even when hiding the status bar changes safe insets.
        let top=max(28,orientation.canvas?.chromeInsets.top ?? 0)
        return c.stage.height>=c.stage.width && c.rect.minY<top && c.rect.maxY>0
    }
    var body:some View{
        GeometryReader{outer in
            let canvas=orientation.canvas
            let fallback=orientation.localRotation ? CGSize(width:outer.size.height,height:outer.size.width):outer.size
            // Physical UIWindow geometry, not SwiftUI's temporarily keyboard-
            // reduced proposal, controls the stage, input and host resolution.
            let logical=canvas?.size ?? fallback
            let physical=orientation.localRotation ? CGSize(width:logical.height,height:logical.width):logical
            let insets=canvas?.safeChromeInsets(for:logical) ?? UIEdgeInsets(top:outer.safeAreaInsets.top,left:outer.safeAreaInsets.leading,bottom:outer.safeAreaInsets.bottom,right:outer.safeAreaInsets.trailing)
            let chrome=EdgeInsets(top:insets.top+6,leading:insets.left,bottom:insets.bottom,trailing:insets.right)
            let content=DeskSceneCanvas.contentInsets(insets,stage:logical,protected:protectAppContent)
            let remaining=UIEdgeInsets(top:max(0,insets.top-content.top),left:max(0,insets.left-content.left),bottom:max(0,insets.bottom-content.bottom),right:max(0,insets.right-content.right))
            ZStack{
            Color.black
            if let s=store.session{
                GeometryReader{geo in
                    // Use the laid-out full scene, never a stale UIWindow size.
                    // A docked keyboard only moves the local camera.
                    let stage=geo.size
                    let camera=input.cameraPresentation
                    // A scene may report its new direction before all UIView
                    // subviews finish laying out. Don't accept input against
                    // a stale crop during that one transition.
                    let currentCamera=abs(camera.stage.width-stage.width)<1 && abs(camera.stage.height-stage.height)<1
                    ZStack(alignment:.bottom){
                        GDeskVideoSurface(pipeline:store.pipeline,placement:GDeskDrawablePlacement(rect:camera.rect,stage:camera.stage,source:camera.source))
                        GDeskInteractionSurface(controller:input,
                            videoPixels:s.presented == s.video?.gen && s.displayPixels != .zero ? s.displayPixels : CGSize(width:s.video?.width ?? 0,height:s.video?.height ?? 0),
                            codedPixels:s.video.map{CGSize(width:$0.codedW,height:$0.codedH)},
                            hostIsMac:s.mac,enabled:store.inputEnabled && store.notice==nil && panel==nil && !store.pickerShown && !orientation.isRotating && orientation.activeScene && currentCamera,
                            singleApp:s.app,epoch:s.video?.epoch ?? 0,textInput:s.text && !s.lockedDesktop,
                            keyboardAllowed:s.controlReady && s.text && !s.lockedDesktop && !s.waitingUnlock && !s.parking && !s.viewOnly && s.android?.allowsInput != false,
                            remoteCursor:s.remoteCursor,nativeCursor:s.nativeCursor,send:{store.input($0)})
                        if s.presented==nil || s.parking {
                            VStack(spacing:10){ProgressView().tint(.white);Text(store.retryStatus ?? s.status).font(.footnote).foregroundStyle(.white)}
                            .padding(16).background(.black.opacity(0.75),in:RoundedRectangle(cornerRadius:15))
                            .frame(maxWidth:.infinity,maxHeight:.infinity).allowsHitTesting(false)
                        }else if s.blocked || s.paused{
                            VStack{Spacer();HStack{Text(s.blocked ? "输入已暂停" : "远端已暂停")
                                if s.recover && s.blocked{Button("恢复控制"){store.recover()}}}
                                .font(.footnote).padding(12).background(.regularMaterial,in:Capsule()).padding(.bottom,62)}
                        }
                        if input.needsDefaultFit && s.presented != nil && !s.parking {
                            Button("恢复默认屏幕比例"){input.restoreDefaultFit()}
                                .font(.footnote.weight(.semibold)).foregroundStyle(.blue)
                                .padding(.horizontal,14).padding(.vertical,9)
                                .background(.regularMaterial,in:Capsule())
                                .accessibilityIdentifier("session.reset.fit")
                                .padding(.bottom,max(remaining.bottom+12,input.engine.camera.bottomOcclusion+12))
                        }
                        GDeskInteractionAccessories(controller:input,safeInsets:remaining)
                        if store.preferences.effective(s.preferencesKey).performanceHUD == true {
                            DeskPerformanceHUD(pipeline:store.pipeline,route:s.route,ping:s.ping,video:s.video)
                                .padding(.trailing,max(8,remaining.right+8))
                                .padding(.bottom,max(8,remaining.bottom+8,input.engine.camera.bottomOcclusion+8))
                                .frame(maxWidth:.infinity,maxHeight:.infinity,alignment:.bottomTrailing)
                                .allowsHitTesting(false)
                        }
                    }.frame(width:stage.width,height:stage.height).clipped()
                    .onAppear {
                        sendViewport(stage,scale:scale)
                        input.pointerMode=s.direct ? .direct:.trackpad
                    }
                    .onChange(of:s.id){_,_ in
                        sendViewport(stage,scale:scale)
                        input.pointerMode=s.direct ? .direct:.trackpad
                    }
                    .onChange(of:geo.size){_,size in
                        orientation.refresh()
                        sendViewport(size,scale:scale)
                    }
                    .onChange(of:orientation.readyForViewport){_,ready in
                        if ready{sendViewport(stage,scale:scale)}
                    }
                    .onChange(of:scale){_,value in
                        orientation.refresh()
                        sendViewport(stage,scale:value)
                    }
                    .onChange(of:s.direct){_,value in input.pointerMode=value ? .direct:.trackpad}
                    .onChange(of:s.lockedDesktop){_,locked in
                        if locked && store.inputEnabled {input.floating=false;input.choose(.computer)}
                        else if !locked{input.closeKeyboard()}
                    }
                    .onChange(of:store.inputEnabled){_,enabled in
                        if enabled && s.lockedDesktop && !input.showing {input.floating=false;input.choose(.computer)}
                    }
                    .onChange(of:s.video?.gen){_,_ in input.releaseAll();input.clearInputFocus();store.clearInputFocus()}
                    .onChange(of:store.inputFocus){_,focus in input.applyInputFocus(focus)}
                    .task(id:input.showing && input.kind == .system && store.inputEnabled){
                        if input.showing && input.kind == .system && store.inputEnabled {
                            input.queryInputFocus={store.requestInputFocus()}
                            while !Task.isCancelled {
                                store.requestInputFocus()
                                try? await Task.sleep(nanoseconds:650_000_000)
                            }
                        } else {
                            input.queryInputFocus={};input.clearInputFocus();store.clearInputFocus()
                        }
                    }
                }
                .padding(EdgeInsets(top:content.top,leading:content.left,bottom:content.bottom,trailing:content.right))
                // Chrome overlays only its actual buttons. It does not change
                // the full stage or reserve remote pixels when collapsed.
                DeskFloatingToolbar(model:toolbar,
                    suspended:panel != nil || store.pickerShown || store.prompt != nil || store.notice != nil ||
                        orientation.isRotating || (input.showing && input.kind != .external) || input.choosing || !orientation.activeScene,
                    visibleHeight:input.engine.camera.bottomOcclusion>0 ? max(0,input.engine.camera.visibleBottom+content.top-insets.top-6):nil){width in
                    let showDisplays=s.android==nil && !s.app
                    let baseCount=6+(showDisplays ? 1:0)
                    let showRotate=orientation.manualRotationAvailable && width>=CGFloat(baseCount+1)*44+8
                    let showDock=s.mac && s.direct && s.ownerDesktop && width>=CGFloat(baseCount+(showRotate ? 1:0)+1)*44+8
                    let count=baseCount+(showDock ? 1:0)+(showRotate ? 1:0)
                    let slot=min(44,max(1,(width-8)/CGFloat(count)))
                    let availableTitle=max(0,min(96,width-8-CGFloat(count)*slot))
                    let titleRoom=s.android==nil && availableTitle>=40 ? availableTitle:0
                    let barWidth=CGFloat(count)*slot+titleRoom
                    let openHeader:()->Void = {
                        toolbar.interact()
                        if s.kind == .desktop && s.hotSwitch {input.closeKeyboard();store.openPicker()}
                        else {panel = .controls}
                    }
                    HStack(spacing:0){
                        if let android=s.android{
                            Menu{
                                Text(android.title)
                                if android.confirmedHost{
                                    Button(android.requested == .control ? "改为仅查看":"请求远程控制"){
                                        toolbar.interact();input.closeKeyboard()
                                        store.requestAndroid(android.requested == .control ? .view:.control)
                                    }
                                    if android.allowsInput{
                                        Divider()
                                        ForEach(DeskAndroidNavigation.allCases,id:\.self){action in
                                            Button{toolbar.interact();store.androidNavigation(action)}label:{Label(action.title,systemImage:action.icon)}
                                        }.disabled(!store.inputEnabled)
                                    }
                                }
                            }label:{
                                Image(systemName:android.allowsInput ? "hand.tap.fill":"eye").frame(width:slot,height:44)
                            }.accessibilityLabel("安卓屏幕共享："+android.title).accessibilityIdentifier("session.android.access")
                        }else{
                            DeskToolbarCommand(icon:s.kind == .desktop && s.hotSwitch ? "macwindow.on.rectangle":"display",label:s.kind == .desktop && s.hotSwitch ? "切换应用或窗口":"会话详情",identifier:"session.header",interaction:toolbar.interact,action:openHeader)
                                .frame(width:slot,height:44).clipped().contentShape(Rectangle())
                            if titleRoom>0 {
                                Button(action:{toolbar.interact();input.closeKeyboard();panel = .controls}){
                                    Text(s.appTitle?.nonEmpty ?? s.name).font(.system(size:13,weight:.medium))
                                        .lineLimit(1).truncationMode(.tail)
                                        .frame(width:max(0,titleRoom-4),height:44,alignment:.leading)
                                        .clipped().padding(.trailing,4).contentShape(Rectangle())
                                }.buttonStyle(.plain).frame(width:titleRoom,height:44).clipped()
                                    .accessibilityLabel("会话详情："+(s.appTitle?.nonEmpty ?? s.name))
                                    .accessibilityIdentifier("session.toolbar.title")
                            }
                        }
                        DeskToolbarCommand(icon:s.direct ? "hand.tap":"cursorarrow",label:s.direct ? "触屏模式，切换鼠标":"鼠标模式，切换触屏",identifier:"session.pointer.mode",enabled:store.inputEnabled,interaction:toolbar.interact,action:{
                            toolbar.interact();input.releaseAll();store.setDirect(!s.direct)
                        }).frame(width:slot,height:44)
                        if showDock{
                            DeskToolbarCommand(icon:"dock.rectangle",label:"Dock",enabled:store.inputEnabled,interaction:toolbar.interact,action:{toolbar.interact();input.engine.chord([18,91,68])}).frame(width:slot,height:44)
                        }
                        if s.android != nil{
                            Button{
                                toolbar.interact()
                                if input.showing{input.closeKeyboard()}else{input.choose(.system)}
                            }label:{Image(systemName:input.showing ? "keyboard.fill":"keyboard").frame(width:slot,height:44)}
                            .disabled(!store.inputEnabled || !s.text).accessibilityLabel("本机输入法")
                        }else{GDeskKeyboardButton(controller:input,onInteraction:toolbar.interact,onKeyboardPreference:store.rememberKeyboard,onFloatingPreference:store.rememberFloatingKeyboard,width:slot)
                            .frame(width:slot,height:44).clipped().disabled(!store.inputEnabled)}
                        if showDisplays{
                            DeskToolbarCommand(icon:"display.2",label:"切换显示器",identifier:"session.displays",enabled:!s.displays.isEmpty && !s.parking,interaction:toolbar.interact,action:{
                                toolbar.interact();input.closeKeyboard();panel = .displays
                            }).frame(width:slot,height:44).clipped().contentShape(Rectangle())
                        }
                        DeskToolbarCommand(icon:"ellipsis",label:"会话工具",identifier:"session.tools",interaction:toolbar.interact,action:{toolbar.interact();input.closeKeyboard();panel = .controls})
                            .frame(width:slot,height:44)
                        if showRotate {
                            DeskRotateButton(orientation:orientation){toolbar.interact();input.closeKeyboard()}.frame(width:slot,height:44)
                        }
                        DeskToolbarButton(role:.disconnect,action:{input.releaseAll();store.requestDisconnect()})
                            .frame(width:slot,height:44)
                        DeskToolbarButton(role:.fold,action:toolbar.fold).frame(width:slot,height:44)
                    }.frame(width:barWidth,height:44).clipped().buttonStyle(.plain).modifier(DeskGlass())
                }.padding(chrome)
                    .opacity(canvas == nil ? 0:1)
                    .allowsHitTesting(canvas != nil)
            }else if let retry=store.retryStatus{
                // Keep the original fullscreen window/orientation and toolbar
                // state while the transport is being recreated. Do not expose
                // any stale frame or send control until the new route is ready.
                VStack(spacing:16){
                    ProgressView().tint(.white)
                    Text(retry).foregroundStyle(.white).font(.callout)
                    Button("断开连接",role:.destructive,action:store.cancelRemoteRecovery)
                        .buttonStyle(.bordered)
                }
                .accessibilityIdentifier("session.reconnecting")
                .frame(maxWidth:.infinity,maxHeight:.infinity)
            }
            }.frame(width:logical.width,height:logical.height)
            .rotationEffect(.degrees(orientation.rotationDegrees))
            .frame(width:physical.width,height:physical.height)
            .clipped()
            .position(x:physical.width/2,y:physical.height/2)
        }
        .background{DeskOrientationAnchor(orientation:orientation).allowsHitTesting(false).accessibilityHidden(true)}
        .ignoresSafeArea(.container,edges:.all)
        .ignoresSafeArea(.keyboard)
        .background(Color.black.ignoresSafeArea())
        .presentationBackground(.black)
        .statusBarHidden(hideConflictingStatusBar)
        .onChange(of:defaultCanvasLayout){old,next in
            if input.canvasLayout == old{input.setCanvasLayout(next)}
        }
        .onChange(of:orientation.failure){_,failure in
            if let failure{store.show(failure);orientation.clearFailure()}
        }
        .onChange(of:store.retryStatus){_,status in
            DeskQATrace.event("session presentation retry=\(status != nil) logical=\(orientation.direction?.title ?? "unknown") local=\(orientation.localRotation)")
        }
        .onAppear{
            DeskQATrace.event("session screen mounted")
            oldIdle=UIApplication.shared.isIdleTimerDisabled;UIApplication.shared.isIdleTimerDisabled=true
            if let s=store.session{
                let pref=store.preferences.effective(s.preferencesKey)
                input.setCanvasLayout(pref.pixelExact == true ? .pixel:.fit)
                input.kind=GDeskInteractionController.KeyboardKind(rawValue:(pref.keyboard ?? .system).rawValue) ?? .system
                input.floating=pref.floatingKeyboard ?? false
            }
        }
        .onDisappear{DeskQATrace.event("session screen unmounted");input.releaseAll();UIApplication.shared.isIdleTimerDisabled=oldIdle}
        .onChange(of:phase){_,p in orientation.refresh();if p != .active{input.releaseAll()}}
        .onChange(of:store.inputEnabled){_,ok in if !ok{
            if store.session?.android != nil{input.closeKeyboard()};input.releaseAll()
        }}
        .sheet(item:$panel){p in
            NavigationStack{
                switch p{
                case .controls:SessionControls(input:input,orientation:orientation,clipboard:{panel = .clipboard},windows:{panel=nil;DispatchQueue.main.asyncAfter(deadline:.now()+0.3){store.openPicker()}})
                case .clipboard:ClipboardPanel()
                case .displays:
                    DeskDisplayPicker{panel=nil}.navigationTitle("远端显示器").toolbar{ToolbarItem(placement:.confirmationAction){Button("完成"){panel=nil}}}
                        .accessibilityIdentifier("session.displays.sheet")
                }
            }.presentationDragIndicator(.visible).presentationDetents([.medium,.large])
        }
        .sheet(isPresented:$store.pickerShown,onDismiss:{store.pickerDismissed(canvas:orientation.canvas)}){
            WindowPicker().presentationDragIndicator(.visible).presentationDetents([.large])
        }
        .confirmationDialog("结束远程协助？",isPresented:$store.disconnectConfirmation,titleVisibility:.visible){
            Button("断开连接",role:.destructive){input.releaseAll();store.endSession()}
            Button("继续协助",role:.cancel){}
        }message:{Text("断开后再次控制需要对方重新授权。")}
        .confirmationDialog(store.prompt == .replace ? "被控端已有桌面连接" : "被控电脑已锁屏",
            isPresented:Binding(get:{store.prompt != nil},set:{_ in}),titleVisibility:.visible){
                Button(store.prompt == .replace ? "断开原连接并继续":"进入系统解锁界面"){store.answerPrompt(true)}
                Button("取消",role:.cancel){store.answerPrompt(false)}
        }
        // Transport errors can be followed immediately by teardown. Keep
        // this notice in the view tree, outside UIKit presentation transitions.
        .overlay {
            if let notice=store.notice {
                ZStack {
                    Color.black.opacity(0.35).ignoresSafeArea()
                    VStack(spacing:16) {
                        Text("GDesk").font(.headline)
                        Text(notice.message).font(.subheadline).multilineTextAlignment(.center)
                        Button("知道了"){store.notice=nil}.buttonStyle(.borderedProminent)
                    }.padding(20).frame(maxWidth:320).background(.regularMaterial,in:RoundedRectangle(cornerRadius:20))
                }.accessibilityAddTraits(.isModal).accessibilityIdentifier("session.notice")
            }
        }
    }
}

private struct DeskDisplayPicker:View {
    @EnvironmentObject var store:DeskStore
    let close:()->Void
    @State private var expanded:UInt32?
    var body:some View{
        List(store.session?.displays ?? []){display in
            VStack(alignment:.leading,spacing:8){
                HStack {
                    Button{store.screen(display.id)}label:{
                        HStack {
                            Label(display.title,systemImage:"display")
                            Spacer(minLength:4)
                            if store.session?.currentScreen==display.id {
                                Image(systemName:"checkmark").foregroundStyle(Color.accentColor).accessibilityLabel("当前显示器")
                            } else if store.session?.requestedScreen==display.id {
                                Text("已请求").font(.caption).foregroundStyle(.secondary)
                            }
                        }.contentShape(Rectangle())
                    }
                        .buttonStyle(.borderless)
                    Spacer()
                    if let s=store.session,s.displayOptionsSupported,s.ownerDesktop,!s.viewOnly,!s.parking {
                        Button {
                            if expanded==display.id{expanded=nil}
                            else{expanded=display.id;store.queryDisplayOptions(display.id)}
                        }label:{Image(systemName:expanded==display.id ? "chevron.down":"chevron.right").frame(width:44,height:44)}
                        .buttonStyle(.borderless).accessibilityLabel("展开 \(display.title) 设置")
                    }
                }
                if expanded==display.id {
                    DeskDisplayEditor(id:display.id).id(display.id)
                }
            }
        }
    }
}
private struct DeskDisplayEditor:View {
    @EnvironmentObject var store:DeskStore
    let id:UInt32
    @State private var resolution=""
    @State private var scale=100
    @State private var timedOut=false
    @State private var retryID=0
    @State private var lastKnown:DeskDisplayOptions?
    var fresh:DeskDisplayOptions?{store.session?.displayOptions[id]}
    var options:DeskDisplayOptions?{fresh ?? lastKnown}
    private func key(_ m:[Int])->String{"\(m[0])×\(m[1])"}
    private var resolutions:[String]{Array(Set((options?.validModes ?? []).map(key))).sorted{
        let a=$0.split(separator:"×").compactMap{Int($0)},b=$1.split(separator:"×").compactMap{Int($0)}
        return a.lexicographicallyPrecedes(b)
    }}
    private var scales:[Int]{Array(Set((options?.validModes ?? []).filter{key($0)==resolution}.map{$0[2]})).sorted()}
    private func selectScale(){if !scales.contains(scale){scale=scales.min(by:{abs($0-scale)<abs($1-scale)}) ?? 100}}
    private func sync(){
        if let current=options?.current,current.count==3{resolution=key(current);scale=current[2]}
        if !resolutions.contains(resolution){resolution=resolutions.first ?? ""}
        selectScale()
    }
    var body:some View{
        Group{
            if let o=options {
                if let c=o.current,c.count==3{Text("当前 \(key(c)) · \(c[2])%").font(.footnote).foregroundStyle(.secondary)}
                if let initial=o.initial,initial.count==3{Text("会话前 \(key(initial)) · \(initial[2])%").font(.footnote).foregroundStyle(.secondary)}
                if let message=o.message{Text(message).font(.footnote).foregroundStyle(.secondary)}
                if !resolutions.isEmpty {
                    Group {
                    Picker("分辨率",selection:$resolution){ForEach(resolutions,id:\.self){Text($0).tag($0)}}
                    Picker("缩放比例",selection:$scale){ForEach(scales,id:\.self){Text("\($0)%").tag($0)}}
                    HStack{
                        Button("应用"){if let mode=o.validModes.first(where:{key($0)==resolution && $0[2]==scale}){store.applyDisplayOptions(id,mode)}}
                            .buttonStyle(.borderedProminent).disabled(o.current==nil)
                        Button("恢复会话前"){store.applyDisplayOptions(id,nil)}.buttonStyle(.bordered).disabled(o.current==nil)
                    }
                    }.disabled(fresh == nil)
                }else if fresh != nil{Button("重新查询"){store.queryDisplayOptions(id)}.buttonStyle(.bordered)}
            }
            if fresh==nil {
                if timedOut{Button("查询超时 · 重试"){timedOut=false;retryID+=1;store.queryDisplayOptions(id)}.buttonStyle(.bordered)}
                else{ProgressView("正在读取或应用显示模式…")}
            }
        }
        .onAppear{if let fresh {lastKnown=fresh};sync()}
        .onChange(of:resolution){_,_ in selectScale()}
        .onChange(of:fresh){_,value in
            if let value{lastKnown=value;timedOut=false;sync()}
        }
        .task(id:"\(fresh == nil)-\(retryID)"){if fresh==nil{try? await Task.sleep(for:.seconds(6));if !Task.isCancelled && fresh==nil{timedOut=true}}}
    }
}

private struct DeskPerformanceHUD:View {
    let pipeline:GDeskMediaPipeline
    let route:String
    let ping:Int?
    let video:DeskVideoInfo?
    var body:some View {
        TimelineView(.periodic(from:.now,by:1.0)) { _ in
            let t=pipeline.snapshot()
            let size=t.decodedPixelSize.width>0 ? t.decodedPixelSize : CGSize(width:video?.codedW ?? 0,height:video?.codedH ?? 0)
            let resolution=size.width>0 ? "\(Int(size.width))×\(Int(size.height))" : "—"
            VStack(alignment:.trailing,spacing:2) {
                Text("\(route.isEmpty ? "连接中" : route) · \(resolution) · \(ping.map{String($0)+" ms"} ?? "— ms")")
                Text(String(format:"%.0f FPS · %@",t.presentedFPS,t.videoMbps < 1 ? String(format:"%.0f Kbps",t.videoMbps*1000) : String(format:"%.1f Mbps",t.videoMbps)))
            }.font(.system(size:10,weight:.medium,design:.monospaced)).foregroundStyle(.white.opacity(0.9))
                .padding(.horizontal,6).padding(.vertical,3)
                .background(.black.opacity(0.58),in:RoundedRectangle(cornerRadius:6))
                .accessibilityIdentifier("session.performance.hud")
        }
    }
}

private struct SessionControls:View {
    @EnvironmentObject var store:DeskStore
    @Environment(\.dismiss) var dismiss
    @ObservedObject var input:GDeskInteractionController
    @ObservedObject var orientation:DeskSessionOrientation
    let clipboard:()->Void,windows:()->Void
    private func pixelTitle(_ size:CGSize)->String{"\(Int(size.width)) × \(Int(size.height))"}
    var body:some View{
        List{if let s=store.session{
            let pref=store.preferences.effective(s.preferencesKey)
            Section("画面"){
                Picker("画面布局",selection:Binding(get:{input.canvasLayout == .pixel ? GDeskCanvasLayout.pixel:.fit},set:{layout in
                    input.setCanvasLayout(layout);store.setPixelExact(layout == .pixel)
                })){
                    ForEach(GDeskCanvasLayout.visibleCases){mode in Text(mode.title).tag(mode)}
                }.pickerStyle(.segmented).accessibilityIdentifier("session.canvas.layout")
                if s.android==nil && !s.parking && !s.waitingUnlock && (s.controlReady || s.app) {
                    Picker(s.app && !s.liveAppMode ? "画质（下次连接）":"画质",selection:Binding(get:{pref.quality ?? .adaptive},set:store.setQuality)){
                        ForEach(DeskQuality.allCases){Text($0.title).tag($0)}
                    }
                    if s.mac{
                        Picker("鼠标指针",selection:Binding(get:{store.preferences.effective(s.preferencesKey).rawCursor == true},set:store.setRawCursor)){
                            Text("智能").tag(false);Text("原始").tag(true)
                        }.pickerStyle(.segmented).accessibilityIdentifier("session.cursor.mode")
                    }
                    DisclosureGroup("高级画质"){
                        DeskBitrateSlider(value:Binding(get:{store.preferences.effective(s.preferencesKey).bitrate ?? .automatic},set:store.setBitrate),label:s.app && !s.liveAppMode ? "码率上限（下次连接）":"码率上限")
                            .accessibilityIdentifier("session.bitrate")
                        Picker(s.app && !s.liveAppMode ? "传输分辨率（下次连接）":"传输分辨率",selection:Binding(get:{store.preferences.effective(s.preferencesKey).resolution ?? .quality},set:store.setResolution)){
                            ForEach(DeskResolution.allCases){Text($0.title).tag($0)}
                        }
                        if !s.app{
                            Toggle("匹配本机分辨率",isOn:Binding(get:{store.preferences.effective(s.preferencesKey).matchDisplay ?? false},set:store.setMatchDisplay))
                            if !s.manualDisplayIDs.isEmpty {
                                Text("本次手动显示模式优先，下次连接恢复匹配设置。").font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        if s.app || pref.matchDisplay == true{
                            Picker("远端显示缩放",selection:Binding(get:{store.preferences.effective(s.preferencesKey).displayDensity ?? .automatic},set:store.setDisplayDensity)){
                                ForEach(DeskDisplayDensity.allCases){Text($0.title).tag($0)}
                            }.accessibilityIdentifier("session.displayDensity")
                        }
                        if !s.app{
                            Picker("色彩",selection:Binding(get:{store.preferences.effective(s.preferencesKey).color ?? .trueColor},set:store.setColor)){
                                ForEach(DeskColor.allCases){Text($0.title).tag($0)}
                            }
                        }else{
                            Toggle("单应用防遮挡",isOn:Binding(get:{store.preferences.effective(s.preferencesKey).avoidDisplayObstructions != false},set:store.setAvoidDisplayObstructions)).accessibilityIdentifier("session.avoidDisplayObstructions")
                        }
                    }
                }
            }
            if let android=s.android{
                Section("屏幕共享"){
                    LabeledContent("当前权限",value:android.title)
                    if android.confirmedHost{
                        Button(android.requested == .control ? "改为仅查看":"请求远程控制"){
                            store.requestAndroid(android.requested == .control ? .view:.control)
                        }
                    }
                }
            }else{
                Section("操作"){
                    Picker("操作权限",selection:Binding(get:{s.viewOnly},set:store.setWatch)){
                        Text("远程控制").tag(false);Text("仅观看").tag(true)
                    }.pickerStyle(.segmented)
                    if !s.app {
                        Button(action:clipboard){Label("剪贴板与文件",systemImage:"doc.on.clipboard")}.disabled(!store.clipboardAvailable)
                    }
                    if s.blocked && s.recover{Button("恢复窗口控制"){store.recover()}}
                    if s.mac && s.direct && s.ownerDesktop{
                        Button{input.engine.chord([18,91,68])}label:{Label("显示/隐藏 Dock",systemImage:"dock.rectangle")}.disabled(!store.inputEnabled)
                    }
                }
                if !s.app || s.audioPlayback{
                    Section("声音"){
                        Picker("播放位置",selection:Binding(get:{!s.audio ? 0:(s.audioPlayback && s.audioBoth ? 2:1)},set:store.setAudioMode)){
                            Text("关闭").tag(0);Text("仅主控").tag(1);if s.audioPlayback{Text("两端播放").tag(2)}
                        }.pickerStyle(.segmented)
                    }
                }
            }
            if s.ownerDesktop && (s.privacyAllowed || s.lockAllowed) {
                Section("隐私与安全"){
                    if s.privacyAllowed {
                        Toggle(s.pendingPrivacy ? (s.lockedDesktop ? "隐私屏 · 等待解锁":"隐私屏 · 正在准备"):"隐私屏",isOn:Binding(get:{s.privacy},set:{value in if value != s.privacy{store.security(privacy:true)}})).disabled(s.pendingPrivacy || !store.inputEnabled)
                    }
                    if s.lockAllowed {
                        Toggle(s.pendingLock ? "锁屏 · 等待确认":"断开时锁屏",isOn:Binding(get:{s.lock},set:{value in if value != s.lock{store.security(privacy:false)}})).disabled(s.pendingLock || !store.inputEnabled)
                    }
                }
            }
            if orientation.manualRotationAvailable {
                Section("屏幕方向"){
                    Button{
                        input.closeKeyboard();dismiss()
                        DispatchQueue.main.asyncAfter(deadline:.now()+0.3){_ = orientation.toggle()}
                    }label:{Label("旋转屏幕",systemImage:"rotate.right")}
                }
            }
            Section("诊断"){
                if s.android == nil && s.ownerDesktop && !s.app && s.windowsHost {
                    Picker("Windows GPU 编码",selection:Binding(get:{store.preferences.effective(s.preferencesKey).effectiveNativeGPU},set:store.setNativeGPU)){
                        ForEach(DeskNativeGPUPolicy.allCases){Text($0.title).tag($0)}
                    }.accessibilityIdentifier("session.nativeGPU")
                }
                Toggle("性能浮窗",isOn:Binding(get:{store.preferences.effective(s.preferencesKey).performanceHUD == true},set:store.setPerformanceHUD))
                    .accessibilityIdentifier("session.performance.hud.toggle")
                Button{store.refreshMedia()}label:{Label("刷新画面",systemImage:"arrow.clockwise")}
                                DisclosureGroup("连接详情"){
                    LabeledContent("连接",value:s.route.nonEmpty ?? s.status)
                    if let v=s.video{LabeledContent("传输画面",value:"\(v.codedW) × \(v.codedH)")}
                    if let ms=s.ping{LabeledContent("往返延迟",value:"\(ms) ms")}
                    TimelineView(.periodic(from:.now,by:1.0)){_ in
                        let t=store.pipeline.snapshot()
                        LabeledContent(t.presentationMetricLabel,value:String(format:"%.0f FPS · P95 %.1f ms",t.presentedFPS,t.presentedIntervalP95MS))
                        LabeledContent("解码",value:String(format:"%.0f FPS",t.decodeFPS))
                        LabeledContent("流重建",value:String(max(0,Int(clamping:t.generation)-1)))
                        LabeledContent("码率",value:String(format:"%.2f Mbps",t.videoMbps))
                    }
                }
            }
        }}.navigationTitle("会话设置").toolbar{ToolbarItem(placement:.confirmationAction){Button("完成"){dismiss()}}}
    }
}

private struct WindowPicker:View{
    @EnvironmentObject var store:DeskStore
    @State private var query=""
    var body:some View{
        NavigationStack{ScrollView{
            HStack(spacing:8){
                Image(systemName:"magnifyingglass").foregroundStyle(.secondary)
                TextField(store.pickerShowingApps ? "搜索应用名称":"搜索窗口名称",text:$query)
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                    .accessibilityIdentifier("picker.search")
                if !query.isEmpty{Button{query=""}label:{Image(systemName:"xmark.circle.fill").foregroundStyle(.secondary)}.accessibilityLabel("清空搜索")}
            }.padding(10).background(.thinMaterial,in:RoundedRectangle(cornerRadius:10)).padding(.horizontal).padding(.top,6)
            if store.session?.firstWindowOffer != true{
                Picker("选择类型",selection:Binding(get:{store.pickerShowingApps},set:{if $0{store.openPickerApps()}else{store.openPicker()}})){
                    Text("窗口").tag(false);Text("APP列表").tag(true)
                }.pickerStyle(.segmented).padding(.horizontal)
            }
            if store.pickerLoading {ProgressView(store.pickerShowingApps ? "正在获取 APP 列表…":"正在获取窗口…").padding(.vertical,40)}
            else if !store.pickerError.isEmpty {VStack{Text(store.pickerError);Button("重试"){
                if store.session?.firstWindowOffer==true{store.pickerError=""}
                else if store.pickerShowingApps{store.openPickerApps()}else{store.openPicker()}
            }}.padding()}
            else if store.pickerShowingApps{
                let rows=store.pickerApps.filter{query.isEmpty || $0.name.localizedCaseInsensitiveContains(query)}
                if rows.isEmpty{ContentUnavailableView(query.isEmpty ? "没有可用的 APP":"没有匹配的 APP",systemImage:"app.dashed")}
                LazyVGrid(columns:[GridItem(.adaptive(minimum:120),spacing:12)],spacing:12){
                    ForEach(rows){entry in Button{store.chooseFromPicker(.application(entry))}label:{
                        VStack{ArtPreview(art:entry.icon_png,small:true).frame(width:30,height:30);Text(entry.name).lineLimit(2).font(.subheadline)}
                            .frame(maxWidth:.infinity,minHeight:72)
                            .background(.thinMaterial,in:RoundedRectangle(cornerRadius:12))
                    }.buttonStyle(.plain)}
                }.padding()
            }else{
                let rows=store.windows.filter{query.isEmpty || $0.title.localizedCaseInsensitiveContains(query)}
                if rows.isEmpty{ContentUnavailableView("没有匹配的窗口",systemImage:"macwindow")}
                LazyVGrid(columns:[GridItem(.adaptive(minimum:155),spacing:12)],spacing:12){
                    ForEach(rows,id:\.key){w in Button{store.chooseFromPicker(.window(w))}label:{
                        VStack(alignment:.leading,spacing:6){
                            ArtPreview(art:store.art[w.key]?.preview_png,small:false).frame(maxWidth:.infinity).frame(height:76)
                            HStack{ArtPreview(art:store.art[w.key]?.icon_png,small:true).frame(width:19,height:19)
                                Text(w.title.nonEmpty ?? "无标题窗口").font(.subheadline).lineLimit(2);Spacer(minLength:0)}
                        }.padding(9).frame(maxWidth:.infinity,alignment:.leading)
                        .background(.thinMaterial,in:RoundedRectangle(cornerRadius:12))
                    }.buttonStyle(.plain).accessibilityLabel(w.title)}
                }.padding(.horizontal)
            }
        }.navigationTitle("切换窗口")
        .toolbar{
            ToolbarItem(placement:.cancellationAction){Button("关闭"){store.closePicker()}}
            if store.session?.app==true,store.session?.firstWindowOffer != true,store.session?.hotSwitch==true{ToolbarItem(placement:.confirmationAction){Button("返回桌面"){store.chooseFromPicker(.window(nil))}}}
        }}
    }
}
struct ArtPreview:View {
    let art:String?,small:Bool
    @State private var image:UIImage?
    var body:some View{
        Group{if let img=image{Image(uiImage:img).resizable().scaledToFit()}
            else{Image(systemName:small ? "app.dashed":"macwindow").font(small ? .caption:.title2).foregroundStyle(.secondary)}}
        .task(id:art){
            image=nil
            guard let raw=art else{return}
            let small=self.small
            let result=await Task.detached(priority:.utility){()->Data? in
                let bytes=Array(raw.utf8),limit=small ? 2048:49152
                guard (2...limit*2).contains(bytes.count),bytes.count%2==0 else{return nil}
                func nibble(_ a:UInt8)->UInt8?{switch a{case 48...57:return a-48;case 97...102:return a-87;case 65...70:return a-55;default:return nil}}
                var data=Data();data.reserveCapacity(bytes.count/2)
                for i in stride(from:0,to:bytes.count,by:2){guard let h=nibble(bytes[i]),let l=nibble(bytes[i+1]) else{return nil};data.append(h*16+l)}
                return DeskTransfer.safePNG(data,maxBytes:limit,maxPixels:small ? 512*512:1024*1024) ? data:nil
            }.value
            if !Task.isCancelled,let result{image=UIImage(data:result)}
        }
    }
}

private struct ClipboardPanel:View{
    @EnvironmentObject var store:DeskStore
    @Environment(\.dismiss) var dismiss
    @State private var importing=false
    @State private var importSession:UUID?
    var body:some View{
        List{
            if store.clipBusy{Section{ProgressView();Text("已传输 \(ByteCountFormatter.string(fromByteCount:store.clipProgress,countStyle:.file))")
                Button("取消传输",role:.cancel){store.cancelClipboard()}}}
            else{
                Section{
                    PasteButton(supportedContentTypes:store.session?.clipBulk==true ? [.png,.plainText]:[.plainText]){items in
                        guard let p=items.first,let target=store.session?.id else{return}
                        if p.hasItemConformingToTypeIdentifier(UTType.png.identifier),store.session?.clipBulk==true{
                            p.loadDataRepresentation(forTypeIdentifier:UTType.png.identifier){data,_ in
                                if let data{DispatchQueue.main.async{if store.session?.id==target{store.sendClipboard(image:data)}}}
                            }
                        }else if p.canLoadObject(ofClass:NSString.self){
                            p.loadObject(ofClass:NSString.self){object,_ in if let text=object as? String{DispatchQueue.main.async{if store.session?.id==target{store.sendClipboard(text:text)}}}}
                        }
                    }.accessibilityLabel("将本机剪贴板发送到电脑")
                    if store.session?.clipBulk==true{Button("选择文件发送…"){importSession=store.session?.id;importing=true}}
                } header: { Text("发送到电脑") } footer:{Text("只在你点击时读取；发送后在目标应用中粘贴。")}
                Section("从电脑取回"){
                    Button("取回电脑剪贴板"){store.fetchClipboard()}
                    if !store.sharedFiles.isEmpty{ShareLink(items:store.sharedFiles){Label("导出收到的文件（\(store.sharedFiles.count)）",systemImage:"square.and.arrow.up")}}
                }
            }
        }.navigationTitle("剪贴板").toolbar{ToolbarItem(placement:.confirmationAction){Button("完成"){dismiss()}}}
        .fileImporter(isPresented:$importing,allowedContentTypes:[.item],allowsMultipleSelection:true){r in
            if importSession != nil,importSession==store.session?.id,case .success(let urls)=r{store.importFiles(urls)};importSession=nil
        }
    }
}
