import SwiftUI
import SafariServices

@main
struct GDeskApp: App {
    @StateObject private var store=DeskStore()
    @Environment(\.scenePhase) private var phase
    var body:some Scene {
        WindowGroup {
            RootView().environmentObject(store)
                .task{store.launch()}
                .onChange(of:phase){_,phase in store.scene(phase)}
        }
    }
}
struct BrowserView: UIViewControllerRepresentable {
    let url:URL
    func makeUIViewController(context:Context)->SFSafariViewController {SFSafariViewController(url:url)}
    func updateUIViewController(_ controller:SFSafariViewController,context:Context){}
}
struct ExportSheet:UIViewControllerRepresentable{
    let items:[URL]
    func makeUIViewController(context:Context)->UIActivityViewController{UIActivityViewController(activityItems:items,applicationActivities:nil)}
    func updateUIViewController(_ vc:UIActivityViewController,context:Context){}
}
enum DeskRoutePage:String,CaseIterable,Identifiable{
    case devices,assist,settings,account
    var id:Self{self}
    var title:String{switch self{case .devices:"设备";case .assist:"协助";case .settings:"设置";case .account:"账号"}}
    var icon:String{switch self{case .devices:"desktopcomputer";case .assist:"person.2";case .settings:"slider.horizontal.3";case .account:"person.crop.circle"}}
}
struct RootView:View{
    @EnvironmentObject var store:DeskStore
    @Environment(\.horizontalSizeClass) var width
    @State private var page:DeskRoutePage = .devices
    @StateObject private var homeOrientation=DeskSessionOrientation()
    @StateObject private var sessionOrientation=DeskSessionOrientation(retainsSessionDirection:true)
    @Environment(\.scenePhase) private var phase
    @State private var pendingHomePortrait=false
    @State private var sessionCoverActive=false
    var body:some View{
        Group{
            if width == .regular{
                NavigationSplitView {
                    List(DeskRoutePage.allCases,selection:Binding<DeskRoutePage?>(get:{page},set:{if let p=$0{page=p}})) { p in
                        Label(p.title,systemImage:p.icon).tag(p).accessibilityIdentifier("nav."+p.rawValue)
                    }.navigationTitle("GDesk")
                } detail: {NavigationStack{content(page)}}
            }else{
                TabView(selection:$page) {
                    ForEach(DeskRoutePage.allCases){p in
                        NavigationStack{content(p)}
                            .tabItem{Label(p.title,systemImage:p.icon).accessibilityIdentifier("nav."+p.rawValue)}.tag(p)
                    }
                }
            }
        }
        .safeAreaInset(edge:.top,spacing:0){
            if let tool=store.toolSession,!store.toolVisible,tool.kind == .ports{
                HiddenPortsBanner(session:tool).environmentObject(store)
            }
        }
        .tint(.teal)
        .overlay(alignment:.top){
            if let toast=store.disconnectToast,!store.remoteScreenVisible,!store.toolVisible{
                Label(toast,systemImage:"checkmark.circle.fill")
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.primary)
                    .padding(.horizontal,16).padding(.vertical,10)
                    .background(.regularMaterial,in:Capsule())
                    .overlay{Capsule().strokeBorder(.primary.opacity(0.09),lineWidth:0.5)}
                    .shadow(color:.black.opacity(0.12),radius:9,y:3)
                    .padding(.top,8)
                    .allowsHitTesting(false)
                    .accessibilityIdentifier("home.disconnect.toast")
                    .transition(.opacity.combined(with:.move(edge:.top)))
            }
        }
        .animation(.easeInOut(duration:0.2),value:store.disconnectToast)
        .background{DeskOrientationAnchor(orientation:homeOrientation).allowsHitTesting(false).accessibilityHidden(true)}
        .onChange(of:store.remoteScreenVisible){_,visible in
            if visible{pendingHomePortrait=false;sessionOrientation.beginSession(preferred:homeOrientation.direction)}
        }
        .onChange(of:phase){_,value in
            if value == .active && pendingHomePortrait && !store.remoteScreenVisible {restoreHomePortrait()}
        }
        .fullScreenCover(isPresented:Binding(get:{store.remoteScreenVisible},set:{if !$0{store.cancelRemoteRecovery()}}),onDismiss:{
            sessionCoverActive=false
            guard !store.remoteScreenVisible else{return}
            sessionOrientation.endSession()
            pendingHomePortrait=true;restoreHomePortrait()
        }){
            SessionScreen(orientation:sessionOrientation).environmentObject(store).interactiveDismissDisabled().onAppear{sessionCoverActive=true}
        }
        .fullScreenCover(isPresented:$store.toolVisible,onDismiss:{
            // Tool views explicitly close or hide; no accidental swipe teardown.
            if let tool=store.toolSession,tool.kind != .ports {store.closeTool()}
        }){
            if let tool=store.toolSession {
                ToolScreen(session:tool).interactiveDismissDisabled().tint(.teal)
            }
        }
        .sheet(isPresented:Binding(get:{store.catalog != nil},set:{if !$0{store.cancelCatalog()}})){
            CatalogPage().environmentObject(store)
                .presentationDragIndicator(.visible)
        }
        .sheet(item:$store.browser){b in BrowserView(url:b.url).ignoresSafeArea()}
        .alert("GDesk",isPresented:Binding(get:{store.notice != nil && !sessionCoverActive && !store.remoteScreenVisible && !store.toolVisible},set:{if !$0{store.notice=nil}})){
            Button("知道了"){store.notice=nil}
        }message:{Text(store.notice?.message ?? "")}
    }
    private func restoreHomePortrait(){
        guard homeOrientation.manualRotationAvailable,!store.remoteScreenVisible,!store.toolVisible else{pendingHomePortrait=false;return}
        // The actual attached UIWindowScene, not SwiftUI's possibly stale
        // environment during dismissal, determines whether UIKit can rotate.
        homeOrientation.restoreHomePortrait(while:{ !store.remoteScreenVisible && !store.toolVisible },onRestored:{pendingHomePortrait=false})
    }
    @ViewBuilder func content(_ p:DeskRoutePage)->some View{
        switch p{case .devices:DeviceListPage(goAccount:{page = .account})
        case .assist:AssistPage()
        case .settings:DeskSettingsIndex().accessibilityIdentifier("settings.screen")
        case .account:AccountPage().accessibilityIdentifier("account.screen")}
    }
}

private func desktopPresenceColor(_ local:Bool,_ scheme:ColorScheme)->Color {
    if local {
        return scheme == .dark ? Color(red:0.47,green:0.73,blue:1) : Color(red:0.06,green:0.35,blue:0.73)
    }
    return scheme == .dark ? Color(red:1,green:0.70,blue:0.40) : Color(red:0.63,green:0.32,blue:0.04)
}
struct DeviceListPage:View{
    @Environment(\.colorScheme) private var colorScheme
    @EnvironmentObject var store:DeskStore
    @State private var search=""
    let goAccount:()->Void
    private var rows:[DeskDevice]{store.devices.filter{search.isEmpty || $0.name.localizedCaseInsensitiveContains(search)}}
    var body:some View{
        List{
            if !store.connected || !store.isLoggedIn {
                Section{
                    switch store.connection {
                    case .idle:Label("在这里连接你的电脑",systemImage:"personalhotspot")
                        Text("先连接账号服务，再登录与电脑相同的账号。").font(.subheadline).foregroundStyle(.secondary)
                        Button("连接账号服务"){store.connect()}.accessibilityIdentifier("account.connect")
                    case .connecting:HStack{ProgressView();Text("正在连接账号服务…")}
                    case .offline:
                        Label("账号服务未连接",systemImage:"wifi.slash")
                        if !store.errorMessage.isEmpty{Text(store.errorMessage).font(.footnote).foregroundStyle(.secondary)}
                        Button("重新连接"){store.connect()}.accessibilityIdentifier("account.connect")
                    case .online:Button("登录 GDesk 账号",action:goAccount)
                    }
                }
            }
            if store.isLoggedIn || !store.localID.isEmpty {
                group("可远程连接",rows.filter{!$0.local && $0.host != nil})
            }
            group("本设备",rows.filter(\.local))
            if store.isLoggedIn || !store.localID.isEmpty {
                group("离线或服务未上线",rows.filter{!$0.local && $0.host==nil && $0.peers.contains{!$0.isController}})
                group("不支持远程设备",rows.filter{!$0.local && !$0.peers.contains{!$0.isController}})
            }
            if rows.isEmpty && !search.isEmpty{Text("没有匹配的设备。").foregroundStyle(.secondary)}
        }.navigationTitle("设备").searchable(text:$search,prompt:"搜索设备")
        .accessibilityIdentifier("app.home")
    }
    @ViewBuilder private func group(_ title:String,_ devices:[DeskDevice])->some View{
        if !devices.isEmpty{Section(title){
            ForEach(devices){d in HStack(spacing:14) {
                Group{
                    if d.local{deviceIcon(d).accessibilityLabel("本设备 "+d.name)}
                    else if d.representative.isAndroidHost{
                        Menu{androidOpenButtons(d,store)}label:{deviceIcon(d)}
                            .accessibilityLabel("连接安卓设备 "+d.name)
                    }else{
                        Button{store.start(d)}label:{deviceIcon(d)}.accessibilityLabel("连接 \(d.name) 的远程桌面")
                    }
                }.buttonStyle(.plain).disabled(d.host==nil || d.local || !store.isLoggedIn)
                NavigationLink{DeviceDetails(deviceID:d.id)}label:{VStack(alignment:.leading,spacing:4){
                    Text(d.name).font(.headline)
                    if let status=d.controlledPeer?.desktop_session {
                        Text(status.caption).font(.caption).foregroundStyle(desktopPresenceColor(status.local,colorScheme))
                    }else if let active=store.session,active.target==d.host?.id,active.controlReady {
                        Text("本机已连接").font(.caption).foregroundStyle(desktopPresenceColor(true,colorScheme))
                    }else if d.host?.isAndroidHost == true{Text("需对方确认").font(.caption).foregroundStyle(.secondary)}
                    else if (d.local || d.peers.allSatisfy(\.isController)) && !d.online{Text("未连接").font(.caption).foregroundStyle(.secondary)}
                }.frame(maxWidth:.infinity,alignment:.leading)}
            }}
        }}
    }
}

// The reviewed 3x3 atlas is shared by Apple, Android and desktop clients.
@MainActor enum DeskDeviceArtwork {
    static let tiles:[UIImage]={
        guard let atlas=UIImage(named:"DeviceIcons")?.cgImage,
              atlas.width==576,atlas.height==576 else{return []}
        return (0..<9).compactMap { i in
            atlas.cropping(to:CGRect(x:(i%3)*192,y:(i/3)*192,width:192,height:192))
                .map{UIImage(cgImage:$0,scale:3,orientation:.up)}
        }
    }()
    static func image(_ index:Int?)->UIImage?{
        guard let index,tiles.indices.contains(index) else{return nil}
        return tiles[index]
    }
}
@MainActor private func deviceIcon(_ d:DeskDevice)->some View{
    Group{
        if let art=DeskDeviceArtwork.image(d.deviceIconIndex){
            Image(uiImage:art).renderingMode(.original).resizable().scaledToFit()
                .frame(width:40,height:40).opacity(d.online ? 1:0.55)
        }else{
            Image(systemName:d.systemIcon).font(.title2).foregroundStyle(.secondary)
        }
    }
    .frame(width:48,height:48)
    .background(.thinMaterial,in:RoundedRectangle(cornerRadius:12))
}
@MainActor @ViewBuilder private func androidOpenButtons(_ device:DeskDevice,_ store:DeskStore)->some View{
    Button{store.start(device,androidMode:.view)}label:{Label("仅查看屏幕",systemImage:"eye")}
        .accessibilityIdentifier("android.view")
    Button{store.start(device,androidMode:.control)}label:{Label("请求远程控制",systemImage:"hand.tap")}
        .accessibilityIdentifier("android.control")
}
struct DeviceDetails:View{
    @Environment(\.colorScheme) private var colorScheme
    @EnvironmentObject var store:DeskStore
    let deviceID:String
    @State private var disconnectPeer:DeskPeer?
    var body:some View{
        if let d=store.devices.first(where:{$0.id==deviceID}){
            List{
                if let peer=d.controlledPeer,let status=peer.desktop_session,store.isLoggedIn{
                    Section("当前远程连接"){
                        Text(status.caption).foregroundStyle(desktopPresenceColor(status.local,colorScheme))
                        Button("断开连接",role:.destructive){disconnectPeer=peer}
                    }
                }
                if !d.local,d.host != nil,store.isLoggedIn,d.representative.isAndroidHost{
                    Section{androidOpenButtons(d,store).disabled(d.host==nil || !store.isLoggedIn)}
                    header:{Text("安卓屏幕共享")}
                    footer:{Text("每次连接由对方在手机上同意。仅查看不会发送触控或文字。")}
                }else if !d.local,d.host != nil,store.isLoggedIn{Section("远程工具"){
                    Button{store.start(d)}label:{Label("远程桌面",systemImage:"display")}
                    ForEach(DeskToolKind.allCases.filter{$0 != .benchmark && d.host?.allows($0)==true}){kind in
                        let permitted=d.host?.allows(kind)==true
                        Button{store.startTool(d,kind:kind)}label:{
                            if kind == .ports,let active=store.toolSession,active.machine==d.id,active.kind == .ports {
                                PortToolLabel(session:active)
                            }else{HStack{
                                Label(kind.title,systemImage:kind.icon)
                                if d.host != nil,!permitted{Spacer();Text("未授权").font(.caption).foregroundStyle(.secondary)}
                            }}
                        }.accessibilityIdentifier("tool."+kind.rawValue.lowercased()).disabled(!permitted)
                    }
                }.disabled(d.host==nil || !store.isLoggedIn)}
                if !d.local,d.host != nil,store.isLoggedIn,!d.representative.isAndroidHost{
                    Section("应用"){
                        ShortcutGrid(device:d).disabled(d.host==nil || !store.isLoggedIn)
                    }
                }
                Section("设备信息"){
                    LabeledContent("状态",value:d.local ? "本机" : d.online ? "在线" : "离线")
                    if let number=d.representative.number{LabeledContent("设备 ID"){Text(number).monospaced().textSelection(.enabled)}}
                    if !d.online,let t=d.representative.last_seen,t>0,t<=253402300799{
                        LabeledContent("最后活动"){Text(Date(timeIntervalSince1970:TimeInterval(t)),format:.dateTime.year().month().day().hour().minute())}
                    }
                    if !d.online,let ip=d.representative.last_ip?.nonEmpty{LabeledContent("最后 IP"){Text(ip).textSelection(.enabled)}}
                    ForEach(d.peers){peer in
                        VStack(alignment:.leading,spacing:4){
                            HStack{Text(peer.roleTitle);Spacer();Text(peer.online ? "在线":"离线").foregroundStyle(.secondary)}
                            LabeledContent("版本",value:peer.app_version ?? "未知").font(.caption)
                            if !peer.id.isEmpty{
                                Text("设备公钥").font(.caption).foregroundStyle(.secondary)
                                Text(peer.id).font(.caption.monospaced()).textSelection(.enabled).lineLimit(3)
                            }
                        }.padding(.vertical,3)
                    }
                }
                if !d.local,d.host != nil,store.isLoggedIn{Section{NavigationLink("此设备的连接设置"){PreferencesPage(device:d.id,name:d.name)}}}
                if !d.local,d.host != nil,store.isLoggedIn,!d.representative.isAndroidHost{
                    Section{
                        NavigationLink{BenchmarkEntry(device:d)}label:{Label("上传测速",systemImage:"speedometer")}
                            .disabled(d.host==nil || !store.isLoggedIn)
                    }header:{Text("高级工具")}
                }
            }.navigationTitle(d.name)
                .alert(item:$disconnectPeer){peer in
                    Alert(title:Text("断开 \(peer.title) 的连接？"),
                          primaryButton:.destructive(Text("断开")){store.disconnectDesktop(peer)},
                          secondaryButton:.cancel())
                }
        }else{ContentUnavailableView("设备暂不可用",systemImage:"desktopcomputer.trianglebadge.exclamationmark")}
    }
}

struct AccountPage:View{
    @EnvironmentObject var store:DeskStore
    @State private var pin=""
    @State private var confirmLogout=false
    @State private var deletionCandidate:DeskAccount?
    @State private var confirmDeletionStart=false
    @State private var confirmationOwner:UInt64?
    @State private var confirmDeletionPIN=false
    var body:some View{
        Form {
            Section("GDesk 账号"){
                if let id=store.account?.user{LabeledContent("已登录",value:"#\(id)")}
                if !store.connected{
                    Text(store.connection == .connecting ? "正在连接账号服务…" : "连接账号服务后可登录。")
                    Button("连接账号服务"){store.connect()}.disabled(store.connection == .connecting).accessibilityIdentifier("account.connect")
                }else{
                    ForEach(["github","microsoft"],id:\.self){provider in
                        let name=provider=="github" ? "GitHub":"Microsoft"
                        if store.account?.providers.contains(provider)==true{Label("已关联 \(name)",systemImage:"checkmark.circle")}
                        else{Button((store.isLoggedIn ? "关联 " : "使用 ")+name+(store.isLoggedIn ? "" : " 登录")){store.login(provider)}
                            .disabled(store.authBusy || store.deletionOwner != nil).accessibilityIdentifier("login."+provider)}
                    }
                    if store.waitingForPin {
                        if store.deletionOwner != nil{
                            Text("注销账号授权：输入浏览器显示的 8 位确认码后，需再次确认永久注销。")
                                .font(.footnote).foregroundStyle(.red)
                            SecureField("注销确认码",text:$pin).keyboardType(.numberPad).textContentType(.oneTimeCode)
                            Button("确认注销账号",role:.destructive){confirmationOwner=store.deletionOwner;confirmDeletionPIN=true}.disabled(store.authBusy || pin.count != 8)
                            Button("取消注销",role:.cancel){store.cancelDeletion();pin=""}
                        }else{
                            TextField("浏览器显示的 8 位确认码",text:$pin).keyboardType(.numberPad).textContentType(.oneTimeCode)
                            Button("确认登录"){store.submitPIN(pin);pin=""}.disabled(store.authBusy || pin.count != 8)
                            Button("取消授权",role:.cancel){store.cancelPin();pin=""}
                        }
                    }else if store.deletionOwner != nil{
                        if store.authBusy{HStack{ProgressView();Text("等待注销授权…")}}
                        else{Text("授权未完成，请取消后重试。").font(.footnote).foregroundStyle(.secondary)}
                        Button("取消注销",role:.cancel){store.cancelDeletion();pin=""}
                    }
                }
            }
            Section("账号与设备"){
                NavigationLink{AccountAuditPage()}label:{Label("连接日志与通知",systemImage:"clock.arrow.circlepath")}
                    .accessibilityIdentifier("account.audit")
                NavigationLink{AccountDevicesPage()}label:{Label("管理设备",systemImage:"desktopcomputer.and.arrow.down")}
                    .accessibilityIdentifier("account.devices")
                Button{store.reconnectCoordinator()}label:{Label("重新连接服务器",systemImage:"arrow.clockwise")}
                    .accessibilityIdentifier("account.reconnect")
            }
            Section("本机身份"){
                LabeledContent("设备",value:store.deviceDisplayName)
                LabeledContent("角色",value:"仅主控")
                if !store.localID.isEmpty{Text(store.localID).font(.caption.monospaced()).textSelection(.enabled)}
            }
            if store.isLoggedIn{
                Section{
                    Button("退出登录",role:.destructive){confirmLogout=true}
                    Button("永久注销账号…",role:.destructive){deletionCandidate=store.account;confirmDeletionStart=true}
                        .disabled(!store.accountCanManage)
                }
            }
            Section{
                NavigationLink{AboutDeskPage()}label:{Label("关于与软件更新",systemImage:"info.circle")}.accessibilityIdentifier("about.entry")
                NavigationLink{DeskHelpPage()}label:{Label("手势和键盘指南",systemImage:"hand.tap")}
            }
        }.navigationTitle("账号")
        .confirmationDialog("退出本机的 GDesk 账号？",isPresented:$confirmLogout,titleVisibility:.visible){
            Button("退出登录",role:.destructive){store.logout()};Button("取消",role:.cancel){}
        }
        .confirmationDialog("永久注销此 GDesk 账号？",isPresented:$confirmDeletionStart,titleVisibility:.visible,presenting:deletionCandidate){account in
            if let owner=account.user{
                ForEach(account.providers.filter{["github","microsoft"].contains($0)},id:\.self){provider in
                    Button("通过 "+(provider=="github" ? "GitHub":"Microsoft")+" 重新授权",role:.destructive){
                        pin="";store.beginAccountDeletion(owner:owner,provider:provider)
                    }
                }
            }
            Button("取消",role:.cancel){}
        }message:{_ in Text("注销会解除该账号所有登录关联及设备授权。接下来还需重新授权并输入确认码。")}
        .confirmationDialog("确认永久注销账号，断开所有设备？",isPresented:$confirmDeletionPIN,titleVisibility:.visible,presenting:confirmationOwner){owner in
            Button("永久注销",role:.destructive){store.submitDeletionPIN(pin,owner:owner);pin=""}
            Button("取消",role:.cancel){}
        }message:{_ in Text("此操作不可撤销。")}
        .onChange(of:store.deletionOwner){_,_ in pin="";confirmationOwner=nil;confirmDeletionPIN=false}
        .onChange(of:store.account?.user){_,_ in deletionCandidate=nil;confirmDeletionStart=false;confirmationOwner=nil;confirmDeletionPIN=false}
    }
}

struct AssistPage:View{
    @EnvironmentObject var store:DeskStore
    @State private var number=""
    @State private var code=""
    @State private var androidMode:DeskAndroidMode = .view
    private var partner:DeskPeer? {
        let n=number.replacingOccurrences(of:" ",with:"").uppercased()
        return store.peers.first{$0.number==n && !$0.isController && $0.role != "svc"}
    }
    var body:some View{
        Form{
            Section{
                TextField("12 位设备 ID",text:$number).textInputAutocapitalization(.characters).autocorrectionDisabled()
                if partner?.isAndroidHost != true{
                    SecureField("同账号协助验证码（可选）",text:$code).textInputAutocapitalization(.never).autocorrectionDisabled()
                }
                if number.replacingOccurrences(of:" ",with:"").count==12,(partner?.isAndroidHost ?? true){
                    Picker("连接安卓时",selection:$androidMode){
                        ForEach(DeskAndroidMode.allCases,id:\.self){mode in Text(mode.title).tag(mode)}
                    }
                }
                Button("发起远程协助"){store.assist(number:number,code:partner?.isAndroidHost==true ? "":code,androidMode:androidMode);code="";androidMode = .view}
                    .disabled(!store.connected || !store.isLoggedIn || number.trimmingCharacters(in:.whitespacesAndNewlines).count != 12)
            } header: { Text("伙伴设备") } footer:{Text("安卓共享及跨账号协助需对方确认。不支持隐私屏、断开锁屏和单应用。")}
        }.navigationTitle("远程协助")
    }
}

// Keep the drag local until editing ends. The transport may restart its
// encoder when the bitrate changes, so never send one Mode per slider tick.
struct DeskBitrateSlider:View {
    @Binding var value:DeskBitrate
    var label:String="码率上限"
    @State private var position=DeskBitrate.position(6)
    @State private var dragging=false
    var body:some View {
        VStack(alignment:.leading,spacing:6){
            Toggle("自动码率",isOn:Binding(get:{value == .automatic},set:{automatic in
                value=automatic ? .automatic:DeskBitrate(DeskBitrate.rate(at:position))
            }))
            HStack{Text(label);Spacer();Text(value == .automatic ? "自动" : "\(DeskBitrate.rate(at:position)) Mbps").monospacedDigit().foregroundStyle(.secondary)}
            Slider(value:$position,in:0...1000,step:1,onEditingChanged:{editing in
                dragging=editing
                if !editing && value != .automatic {value=DeskBitrate(DeskBitrate.rate(at:position))}
            }).disabled(value == .automatic).accessibilityLabel("码率上限，1 至 100 Mbps")
        }.onAppear{position=DeskBitrate.position(value.rawValue==0 ? 6:value.rawValue)}
        .onChange(of:value){_,newValue in if !dragging && newValue != .automatic {position=DeskBitrate.position(newValue.rawValue)}}
    }
}

enum DeskPreferenceSection: String {
    case all = "设备偏好", picture = "默认画面", input = "默认输入与声音", privacy = "默认连接与隐私"
}
struct DeskSettingsIndex:View{
    @EnvironmentObject var store:DeskStore
    @State private var resetConfirmation=false
    var body:some View{
        List{
            Section("会话默认偏好"){
                NavigationLink{PreferencesPage(device:nil,name:"默认画面",section:.picture)}label:{Label("画面与显示",systemImage:"display")}
                NavigationLink{PreferencesPage(device:nil,name:"默认输入与声音",section:.input)}label:{Label("输入与声音",systemImage:"keyboard")}
                NavigationLink{PreferencesPage(device:nil,name:"默认连接与隐私",section:.privacy)}label:{Label("连接与隐私",systemImage:"lock.shield")}
            }
            Section("应用"){
                NavigationLink{DeskToolbarPreferences()}label:{Label("远控工具栏",systemImage:"slider.horizontal.2.square")}
                NavigationLink{DeskHelpPage()}label:{Label("使用帮助",systemImage:"questionmark.circle")}
                NavigationLink{AboutDeskPage()}label:{Label("关于与更新",systemImage:"arrow.down.circle")}
            }
            Section{Button("重置会话默认偏好",role:.destructive){resetConfirmation=true}}
        }.navigationTitle("设置")
            .confirmationDialog("重置会话默认偏好？",isPresented:$resetConfirmation,titleVisibility:.visible){
                Button("重置",role:.destructive){store.persist(.init(),device:nil)}
                Button("取消",role:.cancel){}
            }message:{Text("保留各设备的独立偏好及账号。")}
    }
}
struct PreferencesPage:View{
    @EnvironmentObject var store:DeskStore
    let device:String?,name:String
    var section:DeskPreferenceSection = .all
    @State private var resetConfirmation=false
    private var value:DeskPreference{device.flatMap{store.preferences.overrides[$0]} ?? (device==nil ? store.preferences.defaults:DeskPreference())}
    private var effective:DeskPreference{store.preferences.effective(device)}
    private var target: DeskDevice? { store.devices.first { $0.id == device } }
    private var androidHost: Bool { target?.representative.isAndroidHost == true }
    private var macHost: Bool { target?.hardwareForm.hasPrefix("mac") == true }
    private var desktopPreferences: Bool { !androidHost }
    // Display the inherited effective value, not a third "default" state.
    // Editing a device creates only that field's explicit override.
    private func pick<T>(_ key:WritableKeyPath<DeskPreference,T?>,_ fallback:T)->Binding<T>{
        Binding(get:{effective[keyPath:key] ?? fallback},set:{newValue in
            var v=value;v[keyPath:key]=newValue;store.persist(v,device:device)
        })
    }
    var body:some View{
        Form{
            if section == .all || section == .picture {
                Section("传输画质"){
                    DeskChoiceTiles(title:"画质预设",choices:DeskQuality.allCases.map{($0,$0.title)},selection:pick(\.quality,.adaptive))
                    DeskBitrateSlider(value:pick(\.bitrate,.automatic)).accessibilityIdentifier("preference.bitrate")
                    DeskChoiceTiles(title:"传输分辨率",choices:DeskResolution.allCases.map{($0,$0.title)},selection:pick(\.resolution,.quality)).accessibilityIdentifier("preference.resolution")
                    if desktopPreferences {
                        Picker("色彩",selection:pick(\.color,.trueColor)){
                            ForEach(DeskColor.allCases){color in Text(color.title).tag(color)}
                        }.accessibilityIdentifier("preference.color")
                    }
                    if device==nil || target?.peers.contains(where:{$0.isWindowsHost}) == true {
                        Picker("Windows GPU 编码",selection:pick(\.nativeGPUPolicy,.autoIntel)){
                            ForEach(DeskNativeGPUPolicy.allCases){Text($0.title).tag($0)}
                        }.accessibilityIdentifier("preference.nativeGPU")
                    }
                }
                Section("本地布局"){
                    Picker("画面布局",selection:pick(\.pixelExact,false)){
                        Text("1:1").tag(true);Text("适应屏幕").tag(false)
                    }.pickerStyle(.segmented)
                    if desktopPreferences {flag("单应用防遮挡",\.avoidDisplayObstructions,true)}
                }
                if desktopPreferences {
                    Section("远端显示器"){
                        flag("匹配本机分辨率",\.matchDisplay,false).accessibilityIdentifier("preference.matchDisplay")
                        Picker("远端显示缩放",selection:pick(\.displayDensity,.automatic)){
                            ForEach(DeskDisplayDensity.allCases){Text($0.title).tag($0)}
                        }.accessibilityIdentifier("preference.displayDensity")
                    }
                }
            }
            if section == .all || section == .input {
                Section("输入方式"){
                    Picker("输入方式",selection:pick(\.direct,true)){Text("触控").tag(true);Text("鼠标").tag(false)}.pickerStyle(.segmented)
                    if desktopPreferences {
                        Picker("默认键盘类型",selection:pick(\.keyboard,.system)){
                            ForEach(DeskKeyboardPreference.allCases){Text($0.title).tag($0)}
                        }
                        flag("电脑键盘悬浮",\.floatingKeyboard,false)
                        flag("同步剪贴板",\.clipboard,true)
                        if device == nil || macHost {
                            Picker("鼠标指针",selection:pick(\.rawCursor,false)){
                                Text("智能").tag(false);Text("原始").tag(true)
                            }.pickerStyle(.segmented)
                        }
                    }
                }
                if desktopPreferences {
                    Section("声音"){
                        Picker("声音",selection:Binding(get:{
                            (effective.audio ?? true) ? ((effective.audioBoth ?? false) ? 2 : 1) : 0
                        },set:{mode in
                            var v=value;v.audio=mode != 0;v.audioBoth=mode == 2;store.persist(v,device:device)
                        })){
                            Text("关闭").tag(0);Text("主控播放").tag(1);Text("双方播放").tag(2)
                        }.pickerStyle(.segmented)
                    }
                }
            }
            if section == .all || section == .privacy {
                Section("连接"){
                    Picker("连接线路",selection:pick(\.route,.auto)){
                        ForEach(DeskRoute.allCases){r in Text(r.title).tag(r)}
                    }
                    if desktopPreferences {flag("仅观看",\.viewOnly,false)}
                    flag("性能浮窗",\.performanceHUD,false).accessibilityIdentifier("preference.performanceHUD")
                }
                if desktopPreferences{
                    Section("隐私"){
                        flag("连接时开启隐私屏",\.privacyScreen,false)
                        flag("断开时锁屏",\.lockAfter,false)
                    }
                }
            }
            if device != nil{
                Section{Button("恢复为全局默认值",role:.destructive){resetConfirmation=true}}
            }else if section == .all {
                Section{Button("重置会话默认偏好",role:.destructive){resetConfirmation=true}}
            }
        }.navigationTitle(device == nil && section == .all ? "默认会话设置":name)
        .confirmationDialog(device==nil ? "重置会话默认偏好？":"恢复此设备的全局默认偏好？",isPresented:$resetConfirmation,titleVisibility:.visible){
            Button("重置",role:.destructive){store.persist(.init(),device:device)}
            Button("取消",role:.cancel){}
        }message:{Text(device==nil ? "仅重置全局会话偏好，保留各设备的独立设置及账号。":"清除此设备的独立会话设置，重新使用全局生效值。")}
    }
    private func flag(_ label:String,_ key:WritableKeyPath<DeskPreference,Bool?>,_ fallback:Bool)->some View{
        Toggle(label,isOn:pick(key,fallback)).toggleStyle(.switch).tint(.teal)
    }
}
