import Foundation
import SwiftUI
import UIKit
import UniformTypeIdentifiers

struct DeskNotice: Identifiable { let id=UUID(); let message:String; var remoteEndAt:Date? = nil }
struct AuthBrowser: Identifiable { let id=UUID(); let url:URL }
enum DeskPrompt: Identifiable { case replace, unlock; var id:Int { self == .replace ? 0:1 } }
enum DeskConnection { case idle, connecting, online, offline }

// Opt-in QA only. No entered text, host identifiers, account or credentials.
@MainActor enum DeskQATrace {
    static func event(_ message:String){
        guard ProcessInfo.processInfo.arguments.contains("--gdesk-qa-trace"),
              let url=FileManager.default.urls(for:.cachesDirectory,in:.userDomainMask).first?.appendingPathComponent("gdesk-qa-state.log") else{return}
        let line=Data("\(Date().timeIntervalSince1970) \(message)\n".utf8)
        if let size=(try? FileManager.default.attributesOfItem(atPath:url.path)[.size]) as? NSNumber,size.intValue>65536 {
            try? line.write(to:url,options:.atomic);return
        }
        if !FileManager.default.fileExists(atPath:url.path){try? line.write(to:url,options:.atomic);return}
        guard let h=try? FileHandle(forWritingTo:url) else{return}
        defer{try? h.close()}
        try? h.seekToEnd();try? h.write(contentsOf:line)
    }
}
struct DeskInputFocus:Equatable {
    let id:UInt64,generation:UInt64
    let rect:CGRect?
}
@MainActor
final class DeskStore: ObservableObject {
    @Published private(set) var inputFocus:DeskInputFocus?
    private var focusRequest:UInt64=0
    private var focusMisses=0
    private var focusPending:(id:UInt64,generation:UInt64,epoch:UInt64,session:UUID)?

    @Published private(set) var connection:DeskConnection = .idle
    @Published private(set) var localID=""
    @Published private(set) var peers=[DeskPeer]()
    @Published private(set) var account:DeskAccount?
    @Published private(set) var accountOps=DeskAccountOperations()
    @Published private(set) var removing:DeskRemoval?
    @Published private(set) var deletionOwner:UInt64?
    private var deletionSubmitted=false
    private var auditTimeout:Task<Void,Never>?,notificationTimeout:Task<Void,Never>?,removalTimeout:Task<Void,Never>?
    @Published private(set) var preferences:DeskPreferences
    @Published var session:DeskSession?
    @Published private(set) var retryStatus:String?
    @Published private(set) var disconnectToast:String?
    private var disconnectToastTask:Task<Void,Never>?
    // Presentation lifetime is longer than one authenticated transport.
    // Keep the existing full-screen Scene through a bounded retry.
    var remoteScreenVisible:Bool{session != nil || retryStatus != nil}
    func cancelRemoteRecovery(){
        if session != nil{endSession()}
        else{
            let wasRetrying=retryStatus != nil
            cancelRetry();interruptionDeadline=nil
            if wasRetrying{showDisconnectToast()}
        }
    }
    private func showDisconnectToast(){
        disconnectToastTask?.cancel()
        disconnectToast="会话已断开"
        if UIAccessibility.isVoiceOverRunning{UIAccessibility.post(notification:.announcement,argument:disconnectToast)}
        disconnectToastTask=Task{[weak self] in
            try? await Task.sleep(for:.seconds(2.5))
            guard !Task.isCancelled else{return}
            self?.disconnectToast=nil
        }
    }
    @Published var disconnectConfirmation=false
    private struct RetryPlan {
        let target:String,name:String,preferenceKey:String,account:UInt64
        let app:String?,viewOnly:Bool,earliest:Date,until:Date
    }
    private var retryPlan:RetryPlan?,retryTask:Task<Void,Never>?
    private var retryNextAttempt:Date?
    private var backgroundTask:UIBackgroundTaskIdentifier = .invalid
    private var backgroundAudio=false
    private var backgroundedAt:Date?
    private var backgroundDeadlineTask:Task<Void,Never>?
    private var mediaRecoveryAttempts=0,mediaRecoveryNeeded=false
    private var mediaRecoveryTimer:Task<Void,Never>?
    @Published private(set) var toolSession:DeskToolSession?
    @Published var toolVisible=false
    @Published var catalog:DeskCatalogState?
    @Published private(set) var shortcuts:DeskShortcutLibrary
    private var scanning=false
    private var scanTimeout:Task<Void,Never>?
    private var pendingOpen=false
    private var pendingOpenCode:String?
    private var toolOwner:UInt64?
    private var lastSentMode:String?

    @Published var notice:DeskNotice?
    @Published var browser:AuthBrowser?
    @Published var prompt:DeskPrompt?
    @Published var waitingForPin=false
    @Published var authBusy=false
    @Published var errorMessage=""
    @Published var pickerShown=false
    @Published var pickerLoading=false
    @Published var windows=[DeskWindow]()
    @Published var pickerApps=[DeskCatalogEntry]()
    @Published var pickerShowingApps=false
    @Published var art=[String:DeskArt]()
    @Published var pickerError=""
    @Published var clipBusy=false
    @Published var clipProgress:Int64=0
    @Published private var clipboardSessionChoice:(UUID,Bool)?
    @Published var sharedFiles=[URL]()
    @Published private(set) var crossAssist=false
    private var current:UInt64=0
    private var tearingDown=false, reconnectWhenReady=false, failed=false
    @Published private var foreground=true
    private var interruptionDeadline:Date?
    private var viewport:DeskViewport?, lastViewport:DeskViewport?, viewportTask:Task<Void,Never>?
    private var viewportMetrics:(size:CGSize,scale:CGFloat)?
    private var activeDisplayDensity:DeskDisplayDensity = .automatic
    enum PickerChoice { case application(DeskCatalogEntry), window(DeskWindow?) }
    private var pendingPickerChoice:(session:UUID,epoch:UInt64,choice:PickerChoice)?
    private var pickerEpoch:UInt64=0, pendingSwitch:UUID?
    private var authTimeout:Task<Void,Never>?, pendingClipboard:UUID?, incomingRoot:URL?, outgoingRoot:URL?, pasteStamp=0
    private var clipboardCancelled=false
    private var stagedFileTask:Task<Void,Never>?
    private var recentlyUsed=[String:[String]](), pickerTimeout:Task<Void,Never>?
    private let defaults:UserDefaults
    // Kept alive for session lifetime, NOT @Published. Rendering, audio and frame ACKs never
    // traverse the ObservableObject/MainActor update path.
    private(set) lazy var pipeline:GDeskMediaPipeline = {
        let c=transport
        return GDeskMediaPipeline(onDecoded:{ h,g in _=c.command(h,"ack \(g)") },
            onDisplayReady:{ [weak self] h,g in DispatchQueue.main.async {
                self?.reconcileDisplayReady(handle:h,generation:g)
            }},
            onFailure:{ [weak self] h,msg in DispatchQueue.main.async {
                // A queued failure from a superseded healthy generation
                // must not tear down the successor on the same coordinator.
                guard let self,self.current==h,self.pipeline.hasCurrentFailure(handle:h) else{return}
                self.recoverMedia("媒体播放失败：\(msg)")

            }})
    }()
    // The collector must be initialized before start(). Receivers are thread-safe; no
    // crossing MainActor for every access unit or audio datagram.
    private final class MediaRelay: @unchecked Sendable {
        private let lock=NSLock()
        private var target:GDeskMediaPipeline?
        func bind(_ p:GDeskMediaPipeline){lock.lock();target=p;lock.unlock()}
        func deliver(_ h:UInt64,_ g:UInt64,_ e:String,_ d:Data){lock.lock();let p=target;lock.unlock();p?.receive(handle:h,generation:g,event:e,payload:d)}
    }
    private let relay=MediaRelay()
    private(set) lazy var transport:DeskTransport = {
        let relay=self.relay
        return DeskTransport{[weak self] h,g,e,d in
            if e=="frame" || e=="audio" {relay.deliver(h,g,e,d);return}
            DispatchQueue.main.async {
                guard let self,self.current==h else{return}
                self.consumeBridgeEvent(h,e,d)
            }
            if e.hasPrefix("video ") || ["hot-app","hot-desktop","app-parked","app-unlock-desktop","app-locked"].contains(e) {relay.deliver(h,g,e,d)}
        }
    }()
    init(defaults:UserDefaults = .standard) {
        self.defaults=defaults
        preferences=defaults.data(forKey:"desk.preference.v1").flatMap{try? JSONDecoder().decode(DeskPreferences.self,from:$0)} ?? DeskPreferences()
        shortcuts=defaults.data(forKey:"desk.shortcuts.v1").flatMap{try? JSONDecoder().decode(DeskShortcutLibrary.self,from:$0)} ?? DeskShortcutLibrary()
        recentlyUsed=defaults.dictionary(forKey:"desk.mru.v1") as? [String:[String]] ?? [:]
        waitingForPin=defaults.double(forKey:"desk.auth.until")>Date().timeIntervalSince1970
    }
    var devices:[DeskDevice]{
        var result=DeskDevice.group(peers,localID:localID)
        // The roster may intentionally omit the requesting controller.
        // Present our local metadata without adding a fictitious remote peer.
        if !result.contains(where: \.local){
            let name=deviceDisplayName
            let peer=DeskPeer(id:localID,name:name,online:connected,machine:nil,role:"ios",number:nil,
                              app_version:Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String,
                              form_factor:deviceType == "iPad" ? "ipad":"iphone",last_seen:nil,last_ip:nil,
                              permissions:nil,controllerOnly:true,desktop_session:nil)
            result.append(DeskDevice(id:localID.nonEmpty ?? "local-device",peers:[peer],local:true))
        }
        return result
    }
    var isLoggedIn:Bool {(account?.user ?? 0)>0}
    var inputEnabled:Bool{
        guard foreground,!failed,let s=session,s.canControl(viewport:viewport),let v=s.video else{return false}
        // A newer media generation can supersede the displayed old header
        // before the main-actor reducer catches up. Never dispatch its stale
        // coordinates; current==0 is only an inert local UI fixture (cmd refuses it).
        return current==0 || pipeline.displayReady(handle:current,generation:v.gen) != nil
    }
    var deviceType:String {UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone"}
    var hardwareModelName:String{
        var info=utsname();uname(&info)
        let identifier=withUnsafeBytes(of:&info.machine){bytes in
            String(decoding:bytes.prefix(while:{$0 != 0}),as:UTF8.self)
        }
        #if targetEnvironment(simulator)
        let hardware=ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] ?? identifier
        #else
        let hardware=identifier
        #endif
        return DeskHardwareName.displayName(hardware,family:deviceType)
    }
    var deviceDisplayName:String{
        localID.count>=4 ? hardwareModelName+" · "+localID.suffix(4):hardwareModelName
    }
    var connected:Bool {connection == .online}
    private var busy:Bool {session != nil || toolSession != nil || scanning}
    var accountCanManage:Bool{connected && isLoggedIn && !busy && !authBusy && !waitingForPin && current != 0}
    func reconnectCoordinator(){
        cancelRetry()
        guard !busy else{show("请先断开当前远程会话。");return}
        if deletionOwner != nil{cancelPin()}
        if current != 0{teardown(reconnect:true);connection = .idle}else{connect()}
    }
    func requestAudit(){
        guard connected,let user=account?.user,accountOps.auditSupported==true,!accountOps.auditBusy,!accountOps.requiresFreshCoordinator,
              let command=DeskAccountCommand.audit(user:user) else{return}
        guard cmd(command) else{accountOps.auditProblem="连接记录请求未送出，请重新连接。";return}
        accountOps.auditBusy=true;accountOps.auditProblem=""
        let h=current
        auditTimeout?.cancel();auditTimeout=Task {
            try? await Task.sleep(nanoseconds:12_000_000_000)
            guard !Task.isCancelled,h==current,account?.user==user,accountOps.auditBusy else{return}
            // Keep an uncorrelated old-protocol reply from being mistaken for a
            // newly issued request; require reconnect rather than send another.
            accountOps.auditProblem="连接记录响应超时，请重新连接后刷新。"
        }
    }
    func requestNotificationState(){
        guard connected,let user=account?.user else{return}
        if !accountOps.modernFeishu{requestAudit();return}
        guard !accountOps.notificationBusy,let command=DeskAccountCommand.notificationRefresh(user:user),cmd(command) else{return}
        accountOps.notificationBusy=true;accountOps.notificationProblem=""
        notificationDeadline(user)
    }
    private func notificationDeadline(_ user:UInt64){
        let h=current
        notificationTimeout?.cancel();notificationTimeout=Task {
            try? await Task.sleep(nanoseconds:12_000_000_000)
            guard !Task.isCancelled,h==current,account?.user==user,accountOps.notificationBusy else{return}
            accountOps.notificationProblem="通知设置暂未收到服务器确认，请重新连接查看实际状态。"
        }
    }
    @discardableResult func changeNotification(user:UInt64,hook:String?=nil,enable:Bool?=nil,remove:Bool=false)->Bool{
        guard account?.user==user,accountCanManage,
              accountOps.auditSupported==true,!accountOps.notificationBusy,
              accountOps.modernFeishu || !accountOps.requiresFreshCoordinator,
              let command=DeskAccountCommand.change(user:user,modern:accountOps.modernFeishu,hook:hook,enable:enable,remove:remove)
        else{return false}
        if enable != nil,accountOps.feishu?.has_webhook != true{return false}
        // No Webhook value is retained beyond construction/sending of the request.
        guard cmd(command) else{accountOps.notificationProblem="通知设置请求未送出。";return false}
        accountOps.notificationBusy=true;accountOps.notificationProblem="";notificationDeadline(user)
        return true
    }
    func removeDevice(_ request:DeskRemoval){
        guard accountCanManage,account?.user==request.owner,removing==nil,
              request.id != localID,peers.contains(where:{$0.id==request.id}),
              let command=DeskAccountCommand.removeDevice(request.id) else{
            show("账号或设备状态已变化，请重新选择。");return
        }
        guard cmd(command) else{show("移除请求未送出。");return}
        removing=request
        let h=current
        removalTimeout?.cancel();removalTimeout=Task{
            try? await Task.sleep(nanoseconds:12_000_000_000)
            guard !Task.isCancelled,h==current,removing==request else{return}
            removing=nil;show("服务器尚未确认设备已移除，请刷新设备列表。")
        }
    }
    // Existing server-side deletion flow: reauthorize the selected linked provider,
    // then require the user to explicitly submit the site's confirmation code.
    func beginAccountDeletion(owner:UInt64,provider:String){
        guard accountCanManage,account?.user==owner,account?.providers.contains(provider)==true,
              let command=DeskAccountCommand.delete(provider:provider),cmd(command) else{show("账号状态已变化，未发起注销。");return}
        deletionOwner=owner;deletionSubmitted=false;authBusy=true
        timeoutAuth()
    }
    func cancelDeletion(){
        guard deletionOwner != nil else{return}
        cancelPin()
        // Closing the existing challenge's coordinator avoids accidentally using
        // the old destructive challenge for a future ordinary login PIN.
        if current != 0{teardown(reconnect:true);connection = .idle}
    }

    func shortcutsFor(_ machine:String)->[DeskCatalogEntry] {
        guard let user=account?.user else{return []}
        return shortcuts.entries(user:user,machine:machine)
    }
    private func persistShortcuts(){
        if let data=try? JSONEncoder().encode(shortcuts){defaults.set(data,forKey:"desk.shortcuts.v1")}
    }
    func removeShortcut(_ id:String,machine:String) {
        guard let user=account?.user else{return}
        shortcuts.remove(id,user:user,machine:machine);persistShortcuts()
    }
    func addShortcuts(_ ids:Set<String>,catalogID:UUID){
        // Explicit scan and save are linked to the account which produced the result.
        // The scan's transport is closed before save; reconnect may briefly have no account.
        guard let c=catalog,c.id==catalogID,!c.loading,c.error.isEmpty,
              account?.user == c.user else{show("请等待账号重新连接后再添加，或重新扫描。");return}
        shortcuts.add(c.entries.filter{ids.contains($0.id)},user:c.user,machine:c.machine)
        persistShortcuts();catalog=nil
    }
    private func permitNewOperation(recovering:Bool=false)->Bool{
        if retryPlan != nil && !recovering {cancelRetry()}
        guard !busy else{show("已有远程会话，请先返回或断开当前连接。");return false}
        guard deletionOwner==nil else{show("请先完成或取消账号注销授权。");return false}
        guard connected,isLoggedIn,current != 0 else{show("请先登录 GDesk。");return false}
        return true
    }
    func scanApps(_ device:DeskDevice) {
        guard permitNewOperation(),let user=account?.user,
              let currentDevice=devices.first(where:{$0.id==device.id}),let host=currentDevice.host,!host.isAndroidHost,!currentDevice.local else{return}
        catalog=DeskCatalogState(machine:device.id,target:host.id,deviceName:device.name,user:user)
        guard let command=DeskOpenRequest.scan(target:host.id,profile:preferences.effective(device.id)),cmd(command) else{
            catalog?.loading=false;catalog?.error="应用扫描请求未送出。";return
        }
        scanning=true
        let id=catalog?.id
        scanTimeout?.cancel();scanTimeout=Task {
            try? await Task.sleep(nanoseconds:85_000_000_000)
            guard !Task.isCancelled,scanning,catalog?.id==id else{return}
            catalog?.loading=false;catalog?.error="获取远端应用超时。";finishScan()
        }
    }
    func retryScan(_ machine:String){
        guard let device=devices.first(where:{$0.id==machine}),!busy else{return}
        scanApps(device)
    }
    func cancelCatalog(){
        if scanning{finishScan()}
        catalog=nil
    }
    private func finishScan(){
        scanTimeout?.cancel();scanning=false
        teardown(reconnect:true);connection = .idle
    }
    func startTool(_ device:DeskDevice,kind:DeskToolKind){
        if let t=toolSession,t.machine==device.id,t.kind==kind,!t.ended {toolVisible=true;return}
        guard permitNewOperation(),let currentDevice=devices.first(where:{$0.id==device.id}),
              let peer=currentDevice.host,!currentDevice.local,let owner=account?.user else{return}
        guard peer.allows(kind) else{show("该设备未开放"+kind.title+"权限。");return}
        guard let command=DeskOpenRequest.tool(target:peer.id,kind:kind,route:preferences.effective(device.id).route),cmd(command) else {show("未能发起远程工具连接。");return}
        let h=current
        let scope="\(owner):\(peer.id)"
        let session=DeskToolSession(name:device.name,machine:device.id,kind:kind,resumeScope:scope,send:{[weak self] command in
            guard let self,self.current==h,self.foreground,self.toolSession != nil else{return false}
            return self.cmd(command)
        },hide:{[weak self] in self?.hideTool()},close:{[weak self] in self?.closeTool()})
        if kind == .ports{session.ports.configure(peerID:scope)}
        toolOwner=owner;toolSession=session;toolVisible=true
    }
    func restoreTool(){if toolSession != nil{toolVisible=true}}
    func hideTool(){
        guard let t=toolSession else{return}
        if t.kind == .ports && t.ports.needsSession && !t.ended{toolVisible=false}
        else{closeTool()}
    }
    func closeTool(_ reason:String="远程工具已断开。",remoteTermination:Bool=false){
        guard let tool=toolSession else{return}
        tool.disconnected(reason)
        toolSession=nil;toolOwner=nil;toolVisible=false
        if current != 0{teardown(reconnect:foreground);connection = .idle}
        else if foreground{connect()}
        if remoteTermination{showRemoteEnd(reason)}else{show(reason)}
    }

    func launch() {
        Task.detached(priority:.utility){DeskTransfer.reapOld()}
        if defaults.bool(forKey:"desk.auto.connect") {connect()}
    }
    func show(_ text:String){notice=DeskNotice(message:text)}
    private func showRemoteEnd(_ text:String){
        let now=Date()
        guard !DeskReconnectWindow.suppressNotice(now:now,backgrounded:backgroundedAt) else{return}
        notice=DeskNotice(message:text,remoteEndAt:now)
    }
    private func discardStaleRemoteEnd(){
        guard let posted=notice?.remoteEndAt,
              DeskReconnectWindow.suppressNotice(now:Date(),backgrounded:backgroundedAt,posted:posted) else{return}
        notice=nil
    }
    func connect() {
        guard current==0,foreground,toolSession==nil else{return}
        if tearingDown{reconnectWhenReady=true;return}
        do {
            let h=try transport.prepare(device:deviceType+"\n"+hardwareModelName)
            beginPreparedTransport(h)
            guard transport.start(h) else{throw DeskTransport.Failure(reason:"无法启动连接组件。")}
            defaults.set(true,forKey:"desk.auto.connect")
        } catch {
            let reason=error.localizedDescription
            teardown(reconnect:false); connection = .offline; errorMessage=reason
        }
    }
    private func beginPreparedTransport(_ h:UInt64){
        current=h;failed=false;connection = .connecting;errorMessage="";crossAssist=false
        relay.bind(pipeline);pipeline.begin(handle:h)
    }
    #if DEBUG
    /// Real but unstarted C handle for app-hosted tests. An isolated random
    /// identity, no production Keychain read and no coordinator request.
    func prepareOfflineMediaFixture()throws->UInt64{
        guard current==0,!tearingDown else{throw DeskTransport.Failure(reason:"上一测试连接尚未关闭")}
        let h=try transport.prepareOfflineFixture(device:deviceType)
        beginPreparedTransport(h);return h
    }
    #endif
    private func teardown(reconnect:Bool){
        pendingOpen=false;pendingOpenCode=nil;lastSentMode=nil
        mediaRecoveryTimer?.cancel();mediaRecoveryAttempts=0;mediaRecoveryNeeded=false
        scanTimeout?.cancel();scanning=false
        auditTimeout?.cancel();notificationTimeout?.cancel();removalTimeout?.cancel()
        accountOps=DeskAccountOperations();removing=nil
        if deletionOwner != nil{cancelPin()}
        viewportTask?.cancel(); pickerTimeout?.cancel(); authTimeout?.cancel()
        let h=current; current=0
        if h != 0 {
            if pendingClipboard != nil {_=transport.command(h,"clip-cancel")}
            pipeline.end(handle:h)
        }
        pendingPickerChoice=nil;pendingSwitch=nil; cancelLocalClipboard(); session=nil; pickerShown=false; prompt=nil
        pickerLoading=false; windows=[];art=[:]; peers=[];account=nil;crossAssist=false; localID=""
        viewport=nil; lastViewport=nil;viewportMetrics=nil
        // A callback from the old handle cannot update the new session; the Rust mobile
        // engine owns one coordinator at a time, so only restart after destroy returns.
        guard h != 0 else {return}
        tearingDown=true;reconnectWhenReady=reconnect
        transport.close(h){[weak self] in DispatchQueue.main.async {
            guard let self else{return}
            self.tearingDown=false
            let again=self.reconnectWhenReady;self.reconnectWhenReady=false
            if again && self.foreground {self.connect()}
        }}
    }
    func recoverMedia(_ reason:String="正在恢复画面…"){
        guard session != nil,current != 0,!failed else{return}
        session?.presented=nil
        if !foreground{mediaRecoveryNeeded=true;return}
        session?.status=reason
        guard mediaRecoveryAttempts<2 else{
            if let deadline=interruptionDeadline,Date()<deadline,
               queueRetry("原连接未恢复，正在重新连接",updating:false){
                teardown(reconnect:true);connection = .idle
            }else{session?.status="画面暂未恢复，可在会话工具刷新或断开。"}
            return
        }
        mediaRecoveryAttempts+=1;mediaRecoveryNeeded=false
        let sent=cmd("\"Refresh\"")
        DeskQATrace.event("refresh sent=\(sent) attempt=\(mediaRecoveryAttempts)")
        if !sent,let deadline=interruptionDeadline,Date()<deadline,
           queueRetry("原连接不可用，正在重新连接",updating:false){
            teardown(reconnect:true);connection = .idle;return
        }
        let h=current
        mediaRecoveryTimer?.cancel()
        mediaRecoveryTimer=Task{[weak self] in
            try? await Task.sleep(nanoseconds:5_000_000_000)
            guard !Task.isCancelled,let self,self.current==h,self.session?.presented==nil else{return}
            self.recoverMedia("正在再次尝试恢复画面…")
        }
    }
    func refreshMedia(){
        mediaRecoveryAttempts=0;recoverMedia()
    }
    func cancelRetry(){
        retryTask?.cancel();retryTask=nil;retryPlan=nil;retryStatus=nil;retryNextAttempt=nil
    }
    @discardableResult private func queueRetry(_ status:String,updating:Bool)->Bool{
        DeskQATrace.event("retry requested existing=\(retryPlan != nil) session=\(session != nil) presented=\(session?.presented != nil) control=\(session?.controlReady ?? false) foreground=\(foreground)")
        if let plan=retryPlan {
            guard Date()<plan.until,session?.target==plan.target || session==nil else{return false}
            retryNextAttempt=Date().addingTimeInterval(1);retryStatus=status
            return true
        }
        guard let s=session,s.kind == .desktop,s.android==nil,
              (s.presented != nil || (s.highestVideoGeneration>0 && s.controlReady)),!s.privacy,!s.pendingPrivacy,!s.lock,!s.pendingLock,!clipBusy,
              let owner=account?.user,owner>0 else{return false}
        let now=Date()
        let until=min(interruptionDeadline ?? .distantFuture,DeskReconnectWindow.deadline(now:now,backgrounded:backgroundedAt))
        guard now < until else{return false}
        retryPlan=RetryPlan(target:s.target,name:s.name,preferenceKey:s.preferencesKey,account:owner,
                            app:s.app ? s.appLaunch:nil,viewOnly:s.viewOnly,
                            earliest:now.addingTimeInterval(updating ? 10:1),until:until)
        retryStatus=status
        DeskQATrace.event("retry queued until=\(until.timeIntervalSince1970)")
        retryTask?.cancel()
        retryTask=Task{[weak self] in
            while !Task.isCancelled {
                guard let self,self.retryPlan != nil else{return}
                self.resumeRetry()
                try? await Task.sleep(nanoseconds:1_000_000_000)
            }
        }
        return true
    }
    private func resumeRetry(){
        guard let plan=retryPlan else{return}
        guard Date()<plan.until else{
            let opening=session?.target==plan.target
            cancelRetry()
            if opening{endSession("等待重连超时，请重新连接。",remoteTermination:true)}
            else{showRemoteEnd("等待重连超时，请重新连接。")}
            return
        }
        if let owner=account?.user,owner != plan.account {cancelRetry();return}
        guard foreground,session==nil,toolSession==nil,Date()>=plan.earliest,
              Date()>=(retryNextAttempt ?? .distantPast) else{return}
        if current==0 && !tearingDown {connect();return}
        guard connected,account?.user==plan.account,peers.contains(where:{$0.id==plan.target && $0.online && !$0.isController && !$0.isAndroidHost}) else{return}
        DeskQATrace.event("retry opening")
        retryNextAttempt=Date().addingTimeInterval(1)
        // Restore only the same-account destination through the usual authenticated open.
        // A hot-switched arbitrary window ID is not reusable after host restart;
        // if no saved application ID exists, reopen its desktop.
        open(target:plan.target,name:plan.name,preferenceKey:plan.preferenceKey,kind:.desktop,appLaunch:plan.app,recovering:true)
        session?.viewOnly=plan.viewOnly
    }
    private func endBackgroundTask(){
        backgroundDeadlineTask?.cancel();backgroundDeadlineTask=nil
        if backgroundTask != .invalid {
            let task=backgroundTask;backgroundTask = .invalid
            UIApplication.shared.endBackgroundTask(task)
        }
    }
    private func backgroundExpired(){
        if !foreground {
            if DeskReconnectWindow.expired(now:Date(),backgrounded:backgroundedAt) {
                cancelRetry()
                if session != nil {endSession("后台停留超时，远程会话已结束。",reconnect:false,remoteTermination:true)}
                else if let tool=toolSession {closeTool(tool.kind == .ports ? "后台执行时间已到，端口映射已停止。":"后台执行时间已到，远程工具已断开。",remoteTermination:true)}
                else if current != 0 {teardown(reconnect:false);connection = .idle}
                endBackgroundTask();return
            }
            if session != nil {
                if queueRetry("后台已暂停，返回后等待恢复",updating:false){
                    teardown(reconnect:false);connection = .idle
                }else{endSession("后台停留超时，远程会话已结束。",reconnect:false,remoteTermination:true)}
            }else if let tool=toolSession{
                closeTool(tool.kind == .ports ? "后台执行时间已到，端口映射已停止。" : "后台执行时间已到，远程工具已断开。",remoteTermination:true)
            }else if current != 0{teardown(reconnect:false);connection = .idle}
        }
        endBackgroundTask()
    }
    func scene(_ phase:ScenePhase) {
        DeskQATrace.event("scene \(phase) session=\(session != nil) retry=\(retryPlan != nil)")
        switch phase {
        case .background:
            foreground=false
            if backgroundedAt==nil{backgroundedAt=Date()}
            if let backgroundedAt,session != nil {interruptionDeadline=backgroundedAt.addingTimeInterval(DeskReconnectWindow.seconds)}
            backgroundDeadlineTask?.cancel()
            if session != nil || retryPlan != nil {
                let remaining=max(0,DeskReconnectWindow.deadline(now:Date(),backgrounded:backgroundedAt).timeIntervalSinceNow)
                backgroundDeadlineTask=Task{[weak self] in
                    try? await Task.sleep(for:.seconds(remaining))
                    guard !Task.isCancelled,let self,!self.foreground else{return}
                    self.backgroundExpired()
                }
            }
            if deletionOwner != nil{cancelPin()}
            if session != nil || toolSession != nil || scanning {
                // Retain the existing approved session for the OS-granted
                // background interval, never acquire video/control silently.
                if backgroundTask == .invalid {
                    backgroundTask=UIApplication.shared.beginBackgroundTask(withName:"GDesk connection continuity"){[weak self] in
                        Task{@MainActor in self?.backgroundExpired()}
                    }
                }
                if let s=session,s.audio && (!s.app || s.audioPlayback) && s.android==nil{
                    backgroundAudio=true;_=sendAudio(false);pipeline.setAudioEnabled(false)
                }
            }else if current != 0 && retryPlan==nil{teardown(reconnect:false);connection = .idle}
        case .inactive:
            if let s=session, s.video != nil {
                if s.app,let epoch=s.video?.epoch,epoch != 0 {_=sendJSON(["AppScoped":["epoch":epoch,"action":"Release"] as [String:Any]])}
                else if session?.android?.allowsInput != false {_=cmd("\"Release\"")}
            }
            foreground=false
        case .active:
            discardStaleRemoteEnd()
            let wasBackgrounded=backgroundedAt != nil
            if DeskReconnectWindow.expired(now:Date(),backgrounded:backgroundedAt) {
                cancelRetry()
                if session != nil {endSession("后台停留超时，远程会话已结束。",reconnect:false,remoteTermination:true)}
            }
            backgroundedAt=nil
            foreground=true;endBackgroundTask()
            if backgroundAudio {
                backgroundAudio=false
                if session?.audio==true{_=sendAudio(true);pipeline.setAudioEnabled(true)}
            }
            if current==0 && defaults.bool(forKey:"desk.auto.connect"){connect()}
            if wasBackgrounded,session != nil,!failed{
                // The old QUIC socket can still exist while the video drawable
                // was suspended. Ask once for a fresh frame on the same session.
                mediaRecoveryAttempts=0;recoverMedia("正在恢复画面…")
            }else if mediaRecoveryNeeded{recoverMedia()}
            resumeRetry()
        default: break
        }
    }
    #if DEBUG
    var offlineCommand:((String)->Bool)?
    #endif
    @discardableResult func cmd(_ value:String)->Bool {
        #if DEBUG
        if current==0,let offlineCommand{return offlineCommand(value)}
        #endif
        return current != 0 && transport.command(current,value)
    }
    func disconnectDesktop(_ peer:DeskPeer) {
        guard isLoggedIn,connected,let presence=peer.desktop_session,
              peers.contains(where:{$0.id==peer.id && $0.online && $0.desktop_session?.sid==presence.sid}),
              let payload=DeskWire.json([peer.id,presence.sid]) else{return}
        _=cmd("disconnect-desktop "+payload)
    }
    private func sendJSON(_ object:[String:Any])->Bool {DeskWire.json(object).map{cmd($0)} ?? false}
    func requestInputFocus(){
        guard inputEnabled,let s=session,s.android==nil,!s.lockedDesktop,let video=s.video else{return}
        focusRequest &+= 1
        if focusRequest==0{focusRequest=1}
        if cmd("focus-query \(focusRequest)") {focusPending=(focusRequest,video.gen,video.epoch,s.id)}
    }
    func clearInputFocus(){focusPending=nil;inputFocus=nil;focusMisses=0}
    func input(_ command:String) {
        guard let active=session,foreground else{return}
        if let android=active.android {
            guard inputEnabled,let allowed=android.input(command) else{return}
            _=cmd(allowed);return
        }
        // Explicit release is safe even if the active viewport has disappeared.
        guard inputEnabled || command.contains("\"Release\"") || command.contains(",false]") else{return}
        _=cmd(command)
    }
    func login(_ provider:String){
        guard connected,!authBusy,!busy,deletionOwner==nil,["github","microsoft"].contains(provider) else{return}
        authBusy=cmd("login "+provider)
        if !authBusy{show("授权请求未送出，请重新连接。")}
        timeoutAuth()
    }
    func submitPIN(_ code:String){
        let value=code.trimmingCharacters(in:.whitespacesAndNewlines)
        guard waitingForPin,value.utf8.count==8,value.utf8.allSatisfy({(48...57).contains($0)}),connected else{show("请输入浏览器显示的 8 位数字确认码。");return}
        guard deletionOwner==nil else{show("请使用专用的确认注销按钮。");return}
        authBusy=cmd("pin "+value)
        if !authBusy{show("确认码未送出，请检查连接。")}
        timeoutAuth()
    }
    func submitDeletionPIN(_ code:String,owner:UInt64){
        let value=code.trimmingCharacters(in:.whitespacesAndNewlines)
        guard waitingForPin,deletionOwner==owner,account?.user==owner,connected,!authBusy,
              value.utf8.count==8,value.utf8.allSatisfy({(48...57).contains($0)}) else{show("授权已变化或确认码无效，请重新发起。");return}
        authBusy=cmd("pin "+value);deletionSubmitted=authBusy
        if !authBusy{show("注销确认码未送出。")}
        timeoutAuth()
    }
    private func timeoutAuth(){
        authTimeout?.cancel()
        authTimeout=Task {try? await Task.sleep(nanoseconds:20_000_000_000);guard !Task.isCancelled,authBusy else{return};authBusy=false;show("账号服务没有响应，请重新连接后确认状态。")}
    }
    func logout(){cancelRetry();guard !busy,deletionOwner==nil else{show("请先断开当前会话或取消注销授权。");return};guard connected,cmd("logout") else{return};authBusy=true;timeoutAuth()}
    func cancelPin(){
        waitingForPin=false;authBusy=false;deletionOwner=nil;deletionSubmitted=false
        defaults.removeObject(forKey:"desk.auth.until");browser=nil
    }
    func persist(_ value:DeskPreference, device:String?) {
        if let device {if value == DeskPreference(){preferences.overrides.removeValue(forKey:device)}else{preferences.overrides[device]=value}}
        else {preferences.defaults=value}
        if let bytes=try? JSONEncoder().encode(preferences){defaults.set(bytes,forKey:"desk.preference.v1")}
    }
    func start(_ device:DeskDevice,windows:Bool=false,app:DeskCatalogEntry?=nil,androidMode:DeskAndroidMode = .view){
        guard let currentDevice=devices.first(where:{$0.id==device.id}),let peer=currentDevice.host,!currentDevice.local else{show("这台设备当前不能接受远程连接。");return}
        guard isLoggedIn,connected else{show("请先登录 GDesk。");return}
        guard !peer.isAndroidHost || (!windows && app==nil) else{show("安卓设备仅支持屏幕共享。");return}
        if let app {
            guard shortcutsFor(device.id).contains(where:{$0.id==app.id}) else{show("快捷入口已失效，请重新添加。");return}
        }
        open(target:peer.id,name:device.name,preferenceKey:device.id,kind:.desktop,windows:windows,appLaunch:app?.id,androidMode:peer.isAndroidHost ? androidMode:nil)
    }
    func assist(number:String,code:String,androidMode:DeskAndroidMode = .view){
        let n=number.replacingOccurrences(of:" ",with:"").uppercased()
        guard n.utf8.count==12,n.utf8.allSatisfy({(48...57).contains($0)||(65...70).contains($0)}) else{show("设备 ID 为 12 位数字或 A–F 字母。");return}
        guard connected,isLoggedIn else{show("请先登录后发起协助。");return}
        let matches=peers.filter{$0.number==n && !$0.isController && $0.role != "svc"}
        if matches.count==1,let p=matches.first {
            guard p.online else{show("对方设备离线。");return}
            guard !p.isAndroidHost || code.isEmpty else{show("请清空验证码，安卓屏幕共享由对方在手机上确认。");return}
            guard code.isEmpty || ((8...64).contains(code.utf8.count) && code.utf8.allSatisfy({(33...126).contains($0)})) else{show("验证码为 8 至 64 位英文字符。");return}
            open(target:p.id,name:p.name,preferenceKey:p.machine ?? p.id,kind:.assist,code:p.isAndroidHost ? nil:code,androidMode:p.isAndroidHost ? androidMode:nil)
        } else if matches.isEmpty && crossAssist {
            guard code.isEmpty else{show("跨账号协助由对方确认，无需输入验证码。");return}
            open(target:n,name:n,preferenceKey:n,kind:.assist,androidMode:androidMode)
        } else {show(matches.isEmpty ? "未找到设备，当前协调服务不支持跨账号协助。":"设备 ID 不唯一，请核对。")}
    }
    private func open(target:String,name:String,preferenceKey:String,kind:DeskSessionKind,windows:Bool=false,code:String?=nil,appLaunch:String?=nil,androidMode:DeskAndroidMode?=nil,recovering:Bool=false) {
        guard permitNewOperation(recovering:recovering) else{return}
        let p=preferences.effective(preferenceKey)
        var s=DeskSession(target:target,name:name,preferencesKey:preferenceKey,kind:kind)
        s.viewOnly=p.viewOnly ?? false;s.audio=p.audio ?? false;s.audioBoth=p.audioBoth ?? false;s.direct=p.direct ?? false
        s.requestedAndroid=androidMode
        if peers.first(where:{$0.id==target})?.isAndroidHost==true{
            s.android=DeskAndroidSessionAccess(androidMode ?? .view);s.status=s.android!.title
            s.viewOnly=false;s.audio=false;s.direct=preferences.overrides[preferenceKey]?.direct ?? true
        }
        s.requestedWindows=windows;s.initialApp=appLaunch != nil;s.appLaunch=appLaunch
        // Initial app Ready has no platform field; canonical Mac host role is "mac".
        // A later desktop Screens response provides the negotiated platform.
        let targetPeer=peers.first(where:{$0.id==target})
        s.mac=targetPeer?.role == "mac"
        s.windowsHost=targetPeer?.isWindowsHost == true
        if s.initialApp{s.app=true;s.status="正在获取应用显示区域…"}
        sharedFiles=[];viewport=nil;lastViewport=nil;viewportMetrics=nil;lastSentMode=nil
        activeDisplayDensity=p.displayDensity ?? .automatic
        pendingOpen=true
        pendingOpenCode=code
        session=s
    }
    private func openIfReady(_ v:DeskViewport){
        guard let s=session,pendingOpen else{return}
        var p=preferences.effective(s.preferencesKey);p.viewOnly=s.viewOnly
        let app=s.initialApp ? s.appLaunch:nil
        if app != nil{lastViewport=v}
        let request=DeskOpenRequest.desktop(target:s.target,kind:s.kind,profile:p,viewport:v,app:app,code:pendingOpenCode,androidMode:s.requestedAndroid,androidHost:s.android != nil)
        pipeline.markConnectRequested(handle:current)
        pendingOpen=false;pendingOpenCode=nil
        guard let request,cmd(request) else{endSession("未能发起连接，请重试。");return}
        lastSentMode=DeskWire.json(p.mode(viewport:v,allowDisplayMatch:!s.initialApp))
    }
    func requestDisconnect(){
        guard let s=session else{return}
        if s.kind == .assist{disconnectConfirmation=true}else{endSession()}
    }
    func endSession(_ reason:String?=nil,reconnect:Bool=true,remoteTermination:Bool=false){
        guard session != nil else{return}
        cancelRetry();disconnectConfirmation=false;interruptionDeadline=nil
        // An intentional disconnect is a successful navigation, not an error.
        // Do not show a modal over the home screen while restoring portrait.
        if let reason{if remoteTermination{showRemoteEnd(reason)}else{show(reason)}}
        teardown(reconnect:reconnect);connection = .idle
        if reason==nil{showDisconnectToast()}
    }
    var currentViewport:DeskViewport?{viewport}
    func setViewport(_ size:CGSize,scale:CGFloat){
        guard session != nil else{return}
        guard let v=DeskViewport(pointsW:Double(size.width),pointsH:Double(size.height),scale:Double(scale),density:activeDisplayDensity) else{return}
        viewportMetrics=(size,scale)
        guard v != viewport else{return}
        viewport=v;viewportTask?.cancel()
        let h=current
        let initial=pendingOpen
        viewportTask=Task{try? await Task.sleep(nanoseconds:initial ? 80_000_000:250_000_000)
            guard !Task.isCancelled,h==current,viewport==v,let s=session,!s.parking else{return}
            // First layout can report an intermediate safe area before the
            // owning scene settles. Coalesce it briefly rather than create
            // a remote virtual display from an obsolete initial frame.
            if initial,pendingOpen{openIfReady(v);return}
            if s.app {
                guard s.viewportUpdates,lastViewport != v,let json=DeskWire.json(v.dictionary),cmd("app-viewport "+json) else{return}
                lastViewport=v
            }else if s.android==nil,s.controlReady,preferences.effective(s.preferencesKey).matchDisplay==true{
                _=applyMode(preferences.effective(s.preferencesKey))
            }
        }
    }
    @discardableResult private func applyMode(_ profile:DeskPreference)->Bool{
        guard let s=session,s.android==nil,(!s.app || s.liveAppMode),!s.parking,s.controlReady,let json=DeskWire.json(profile.mode(viewport:viewport,allowDisplayMatch:!s.app)) else{return false}
        if lastSentMode==json{return true}
        guard cmd("{\"Mode\":"+json+"}") else{return false}
        noteModeSent(json)
        return true
    }
    /// Sending a preference is NOT a new stream acknowledgment. Older hosts
    /// may reuse identical encoder settings; keep a usable picture until the
    /// actual newer video header arrives.
    func noteModeSent(_ json:String){
        lastSentMode=json
        if session?.presented != nil{session?.status="已请求调整远端画面"}
    }
    private func changeMode(forNextApp:Bool=false,_ change:(inout DeskPreference)->Void){
        guard let s=session,!s.parking,!s.waitingUnlock else{return}
        var p=preferences.overrides[s.preferencesKey] ?? .init()
        change(&p)
        if s.app && (!s.liveAppMode || !forNextApp) {
            if forNextApp {persist(p,device:s.preferencesKey)}
            return
        }
        guard s.controlReady else{return}
        if applyMode(p.filling(preferences.effective(s.preferencesKey))){persist(p,device:s.preferencesKey)}
        else{show("画面设置请求未送出。")}
    }
    func setNativeGPU(_ policy:DeskNativeGPUPolicy){guard session?.windowsHost == true,session?.app == false,session?.android == nil else{return};changeMode(forNextApp:true){$0.nativeGPUPolicy=policy;$0.nativeGPU=policy == .experimental}}
    func setRawCursor(_ enabled:Bool){changeMode(forNextApp:true){$0.rawCursor=enabled}}
    func setBitrate(_ rate:DeskBitrate){changeMode(forNextApp:true){$0.bitrate=rate}}
    func setPixelExact(_ enabled:Bool){
        guard let s=session else{return};var p=preferences.overrides[s.preferencesKey] ?? .init()
        p.pixelExact=enabled;p.coverCanvas=false;persist(p,device:s.preferencesKey)
    }
    /// Apply the user's changed picture fields together, preserving inherited fields.
    func setQualitySettings(quality:DeskQuality?,resolution:DeskResolution?,bitrate:DeskBitrate?,gpu:DeskNativeGPUPolicy?){
        guard quality != nil || resolution != nil || bitrate != nil || gpu != nil else{return}
        let windows=session?.windowsHost == true && session?.app == false && session?.android == nil
        changeMode(forNextApp:true){p in
            if let quality{p.quality=quality}
            if let resolution{p.resolution=resolution}
            if let bitrate{p.bitrate=bitrate}
            if let gpu,windows{p.nativeGPUPolicy=gpu;p.nativeGPU=gpu == .experimental}
        }
    }
    func setQuality(_ q:DeskQuality){changeMode(forNextApp:true){$0.quality=q}}
    func setResolution(_ r:DeskResolution){changeMode(forNextApp:true){$0.resolution=r}}
    func setMatchDisplay(_ match:Bool){changeMode{$0.matchDisplay=match}}
    func setPerformanceHUD(_ enabled:Bool){
        guard let s=session else{return}
        var p=preferences.overrides[s.preferencesKey] ?? .init()
        p.performanceHUD=enabled;persist(p,device:s.preferencesKey)
    }
    func setAvoidDisplayObstructions(_ enabled:Bool){
        guard let s=session else{return}
        var p=preferences.overrides[s.preferencesKey] ?? .init()
        p.avoidDisplayObstructions=enabled;persist(p,device:s.preferencesKey)
    }
    func setDisplayDensity(_ density:DeskDisplayDensity){
        guard let s=session,s.android==nil,!s.parking,!s.waitingUnlock else{return}
        var p=preferences.overrides[s.preferencesKey] ?? .init()
        p.displayDensity=density;persist(p,device:s.preferencesKey)
        // A legacy app host cannot acknowledge live viewport changes. Save
        // for its next connection instead of invalidating the active frame.
        guard !s.app || s.viewportUpdates else{return}
        activeDisplayDensity=density
        if let metrics=viewportMetrics{setViewport(metrics.size,scale:metrics.scale)}
    }
    func setColor(_ color:DeskColor){
        guard let s=session,s.android==nil,!s.app,!s.parking,s.controlReady else{return}
        guard sendJSON(["Color":color.rawValue]) else{show("色彩请求未送出。");return}
        if s.presented != nil {session?.status="已请求切换色彩"}
        var p=preferences.overrides[s.preferencesKey] ?? .init();p.color=color;persist(p,device:s.preferencesKey)
    }
    func requestAndroid(_ mode:DeskAndroidMode){
        guard let s=session,var access=s.android,access.confirmedHost,s.controlReady,foreground else{return}
        guard mode != access.requested || (mode == .control && !access.isPending && !access.allowsInput) else{return}
        // Local input is revoked before the network request; a failed downgrade ends the session.
        let previous=access;access.request(mode);session?.android=access
        guard sendJSON(["AndroidAccess":mode.rawValue]) else{
            if mode == .view{endSession("仅查看请求未送达，已结束连接。")}
            else{session?.android=previous;show("控制请求未送出，请重试。")}
            return
        }
    }
    func androidNavigation(_ action:DeskAndroidNavigation){
        guard inputEnabled,session?.android?.allowsInput==true else{return}
        _=sendJSON(["AndroidNavigation":action.rawValue])
    }
    private func rememberSessionPreference(_ change:(inout DeskPreference)->Void){
        guard let s=session,s.kind == .desktop else{return}
        var p=preferences.overrides[s.preferencesKey] ?? .init()
        change(&p);persist(p,device:s.preferencesKey)
    }
    func setWatch(_ value:Bool){
        guard session?.android==nil,session != nil else{return}
        if value{_=cmd("\"Release\"");cancelClipboard()}
        session?.viewOnly=value
        rememberSessionPreference{$0.viewOnly=value}
    }
    func rememberKeyboard(_ kind:GDeskInteractionController.KeyboardKind){
        guard let preference=DeskKeyboardPreference(rawValue:kind.rawValue) else{return}
        rememberSessionPreference{$0.keyboard=preference}
    }
    func rememberFloatingKeyboard(_ floating:Bool){
        rememberSessionPreference{$0.floatingKeyboard=floating}
    }
    func setDirect(_ value:Bool){guard let s=session else{return};session?.direct=value;var p=preferences.overrides[s.preferencesKey] ?? .init();p.direct=value;persist(p,device:s.preferencesKey)}
    @discardableResult private func sendAudio(_ value:Bool)->Bool{
        guard let s=session,s.android==nil,(!s.app || s.audioPlayback) else{return false}
        return s.audioPlayback ? sendJSON(["SoundMode":["enabled":value,"both":s.audioBoth]]) : sendJSON(["Sound":value])
    }
    func setAudio(_ value:Bool){
        if sendAudio(value){session?.audio=value;pipeline.setAudioEnabled(value)}else{show("声音请求未送出。")}
    }
    func setAudioMode(_ mode:Int){
        guard let s=session,s.android==nil,(!s.app || s.audioPlayback),mode != 2 || s.audioPlayback else{return}
        let enabled=mode != 0,both=mode == 2
        session?.audioBoth=both
        guard sendAudio(enabled) else{session?.audioBoth=s.audioBoth;show("声音请求未送出。");return}
        session?.audio=enabled;pipeline.setAudioEnabled(enabled)
        var p=preferences.overrides[s.preferencesKey] ?? .init();p.audio=enabled;p.audioBoth=both;persist(p,device:s.preferencesKey)
    }
    func setAudioBoth(_ both:Bool){
        guard let s=session,s.audioPlayback else{return}
        session?.audioBoth=both
        if s.audio && !sendAudio(true){session?.audioBoth=s.audioBoth;return}
        var p=preferences.overrides[s.preferencesKey] ?? .init();p.audioBoth=both;persist(p,device:s.preferencesKey)
    }
    func queryDisplayOptions(_ id:UInt32){
        guard let s=session,s.ownerDesktop,s.displayOptionsSupported,!s.viewOnly,!s.parking,!s.waitingUnlock,s.displays.contains(where:{$0.id==id}) else{return}
        if sendJSON(["DisplayOptions":id]){session?.displayOptions.removeValue(forKey:id)}
        else{show("显示器查询未送出")}
    }
    func applyDisplayOptions(_ id:UInt32,_ target:[Int]?){
        guard let s=session,s.ownerDesktop,s.displayOptionsSupported,!s.viewOnly,!s.parking,!s.waitingUnlock,
              s.displayOptions[id]?.current != nil,target==nil || s.displayOptions[id]?.validModes.contains(target!)==true else{return}
        let value:Any=target.map{$0 as Any} ?? NSNull()
        if sendJSON(["SetDisplayMode":["index":id,"target":value]]) {
            session?.displayOptions.removeValue(forKey:id)
            session?.requestedScreen=id
            // The host keeps a per-screen override for this session. Do
            // not mutate the persisted display-match preference.
            session?.manualDisplayIDs.insert(id)
        } else{show("显示设置请求未送出")}
    }
    func screen(_ id:UInt32){
        guard let s=session,s.displays.contains(where:{$0.id==id}),s.currentScreen != id else{return}
        if sendJSON(["Screen":id]){session?.requestedScreen=id}
    }
    func security(privacy:Bool,remember:Bool=true){
        guard let s=session,s.ownerDesktop,inputEnabled else{return}
        if privacy,s.privacyAllowed,!s.pendingPrivacy,sendJSON(["PrivacyScreen":!s.privacy]){
            session?.pendingPrivacy=true
            if remember{rememberSessionPreference{$0.privacyScreen = !s.privacy}}
        }
        else if !privacy,s.lockAllowed,!s.pendingLock,sendJSON(["LockOnDisconnect":!s.lock]){
            session?.pendingLock=true
            if remember{rememberSessionPreference{$0.lockAfter = !s.lock}}
        }else{return}
        let key=s.id
        Task {try? await Task.sleep(nanoseconds:privacy ? 15_000_000_000 : 6_000_000_000);guard session?.id==key else{return}
            if (privacy ? session?.pendingPrivacy : session?.pendingLock)==true && !(privacy && session?.privacyDeferred==true){
                if privacy{session?.pendingPrivacy=false}else{session?.pendingLock=false};show("对端尚未确认设置，请重试。")
            }}
    }
    func recover(){guard let s=session,s.app,s.recover,s.blocked,!s.viewOnly else{return};_=cmd("app-recover "+String(UInt64(Date().timeIntervalSince1970*1000)))}
    func openPicker(){
        guard let s=session,s.kind == .desktop,s.android==nil,s.hotSwitch,!s.parking,!s.viewOnly else{return}
        pickerEpoch=(pickerEpoch &+ 1) & ~(UInt64(1)<<63);let id=pickerEpoch
        pickerShowingApps=false;pickerApps=[];windows=[];art=[:];pickerError="";pickerLoading=true;pickerShown=true
        guard cmd("list-windows \(id)") else{pickerLoading=false;pickerError="窗口请求未送出。";return}
        pickerTimeout?.cancel();pickerTimeout=Task{
            try? await Task.sleep(nanoseconds:8_000_000_000)
            guard !Task.isCancelled,pickerEpoch==id,pickerLoading else{return};pickerLoading=false;pickerError="获取窗口超时，请重试。"
        }
    }
    func openPickerApps(){
        guard let s=session,s.hotSwitch,!s.viewOnly,!s.parking,!s.firstWindowOffer else{return}
        pickerEpoch=(pickerEpoch &+ 1) | (UInt64(1)<<63)
        let id=pickerEpoch
        pickerShowingApps=true;pickerApps=[];pickerError="";pickerLoading=true
        guard cmd("list-windows \(id)") else{pickerLoading=false;pickerError="APP 列表请求未送出，请重试。";return}
        pickerTimeout?.cancel();pickerTimeout=Task{
            try? await Task.sleep(nanoseconds:12_000_000_000)
            guard !Task.isCancelled,pickerEpoch==id,pickerLoading else{return}
            pickerLoading=false;pickerError="获取 APP 列表超时。请确认被控端为最新版本后重试。"
        }
    }
    // A fast reply (including a second window offer) must not present over
    // the dismissing sheet or be cancelled by that sheet's onDismiss.
    func chooseFromPicker(_ choice:PickerChoice){
        guard pickerShown,let s=session,pendingPickerChoice==nil else{return}
        pendingPickerChoice=(s.id,pickerEpoch,choice)
        pickerShown=false
    }
    // The desktop fills the scene, while the app canvas can exclude the
    // notch. Negotiate the destination once, before the first host layout.
    func pickerDismissed(canvas:DeskSceneCanvas?=nil){
        let pending=pendingPickerChoice
        pendingPickerChoice=nil
        guard !pickerShown,let s=session else{return}
        guard let pending else{
            if s.firstWindowOffer || pickerLoading || !windows.isEmpty || pickerShowingApps {closePicker()}
            return
        }
        guard pending.session==s.id,pending.epoch==pickerEpoch else{return}
        var destination=viewport
        if !s.app,let canvas{
            let protect=preferences.effective(s.preferencesKey).avoidDisplayObstructions != false
            let edges=DeskSceneCanvas.contentInsets(canvas.safeChromeInsets(for:canvas.size),stage:canvas.size,protected:protect)
            destination=DeskViewport(pointsW:canvas.size.width-edges.left-edges.right,
                pointsH:canvas.size.height-edges.top-edges.bottom,scale:canvas.scale,density:activeDisplayDensity) ?? viewport
        }
        switch pending.choice{
        case .application(let entry):launchPickerApp(entry,viewport:destination)
        case .window(let window):select(window,viewport:destination)
        }
    }
    private func launchPickerApp(_ entry:DeskCatalogEntry,viewport:DeskViewport?){
        guard let s=session,s.kind == .desktop,s.android==nil,s.hotSwitch,!s.viewOnly,!s.parking,
              let v=viewport,pickerApps.contains(where:{$0.id==entry.id}),
              let data=DeskWire.json(["app_launch":entry.id,"viewport":v.dictionary,"privacy":s.privacy,"lock_after":s.lock]) else{return}
        guard !s.app || s.catalogSwitch else{show("请更新被控端以支持单应用之间直接切换。");return}
        closePicker();_=cmd("\"Release\"");cancelClipboard()
        guard cmd("switch-app "+data) else{show("应用启动请求未送出。");return}
        pipeline.markSwitchRequested(handle:current)
        session?.initialApp=true;session?.appLaunch=entry.id;session?.parking=true;session?.status=entry.name;lastViewport=v
        let token=UUID();pendingSwitch=token
        Task{try? await Task.sleep(nanoseconds:12_000_000_000)
            guard pendingSwitch==token,session?.id==s.id else{return}
            show("对端未确认应用启动")
        }
    }
    func closePicker(){
        if session?.firstWindowOffer==true{endSession("已取消窗口选择。");return}
        pickerTimeout?.cancel();pickerEpoch &+= 1;pickerShown=false;pickerLoading=false;pickerApps=[];pickerShowingApps=false;windows=[];art=[:];if session != nil{_=cmd("list-windows 0")}
    }
    private func select(_ window:DeskWindow?,viewport:DeskViewport?){
        if session?.firstWindowOffer==true{
            guard let window,windows.contains(where:{$0.key==window.key}),
                  let json=DeskWire.json(window.selection),cmd("app-select "+json) else{
                pickerError="窗口选择请求未送出，请重试。";pickerShown=true;return
            }
            session?.firstWindowOffer=false;pickerShown=false;windows=[];art=[:]
            session?.status="正在打开应用窗口…"
            return
        }
        guard let s=session,s.kind == .desktop,s.hotSwitch,!s.viewOnly,!s.parking,let v=viewport else{show("正在等待可用画面尺寸。");return}
        guard window != nil || s.app else{closePicker();return}
        let selected:Any=window.map{$0.selection as Any} ?? NSNull()
        let data:[String:Any]=["selection":selected,"viewport":v.dictionary,"privacy":s.privacy,"lock_after":s.lock]
        closePicker();_=cmd("\"Release\"");cancelClipboard()
        guard let string=DeskWire.json(data),cmd("switch-window "+string) else{show("切换请求未送出。");return}
        pipeline.markSwitchRequested(handle:current)
        if let window {
            var ids=recentlyUsed[s.preferencesKey] ?? [];ids.removeAll{$0==window.key};ids.insert(window.key,at:0)
            recentlyUsed[s.preferencesKey]=Array(ids.prefix(64));defaults.set(recentlyUsed,forKey:"desk.mru.v1")
        }
        session?.parking=true;session?.status="正在切换画面…";lastViewport=v
        let token=UUID();pendingSwitch=token
        Task{try? await Task.sleep(nanoseconds:10_000_000_000)
            guard pendingSwitch==token,session?.id==s.id else{return}
            // Unknown host surface: never resume sending input to possibly stale content.
            show("对端没有确认切换，已暂停输入。请断开后重连。")
        }
    }
    /// Reconcile both directions: the UI reducer can receive the header or
    /// control-ready event before OR after GPU completion. A latched stamp
    /// for the exact live handle and video generation is authoritative.
    private func reconcileDisplayReady(handle h:UInt64,generation g:UInt64?=nil){
        guard h != 0,h==current,!failed,let s=session,let v=s.video else{return}
        if let g,g>v.gen,pipeline.displayReady(handle:h,generation:g) != nil{
            // An actual newer rendered generation superseded the previous
            // picture. Wait for its header to supply correct input geometry.
            session?.presented=nil;session?.status="正在同步新画面…";return
        }
        guard (g==nil || g==v.gen),let ready=pipeline.displayReady(handle:h,generation:v.gen) else{return}
        if s.presented != v.gen {
            DeskQATrace.event("fresh drawable gen=\(v.gen) foreground=\(foreground)")
            if foreground{interruptionDeadline=nil}
            if retryPlan != nil,s.controlReady{cancelRetry()}
            session?.displayPixels=ready.displaySize;session?.presented=v.gen
            mediaRecoveryAttempts=0;mediaRecoveryNeeded=false;mediaRecoveryTimer?.cancel()
        }
        if !s.parking && !s.waitingUnlock {
            if retryPlan != nil,s.controlReady,session?.presented==v.gen{cancelRetry()}
            session?.status=s.controlReady ? "已连接":"已收到画面，等待控制状态…"
        }
        applyInitialSecurityPreferences()
        continuePickerIfRequested()
    }
    private func applyInitialSecurityPreferences(){
        guard let s=session,s.ownerDesktop,s.android==nil,!s.app,!s.parking,!s.waitingUnlock,
              s.controlReady,inputEnabled,!s.initialSecurityApplied else{return}
        session?.initialSecurityApplied=true
        let p=preferences.effective(s.preferencesKey)
        if p.privacyScreen == true && s.privacyAllowed && !s.privacy{security(privacy:true,remember:false)}
        if p.lockAfter == true && s.lockAllowed && !s.lock{security(privacy:false,remember:false)}
    }
    private func continuePickerIfRequested(){
        guard let s=session,s.requestedWindows,s.controlReady,!s.parking,!s.waitingUnlock,
              let v=s.video,s.presented==v.gen else{return}
        session?.requestedWindows=false
        if s.hotSwitch{openPicker()}else{show("此被控端尚未提供应用切换。当前为完整桌面。")}
    }
    func answerPrompt(_ yes:Bool){
        let p=prompt;prompt=nil
        guard yes else { if p == .replace || p == .unlock{endSession("已取消连接。")};return }
        if p == .replace{_=cmd("confirm")}else if p == .unlock{_=cmd("app-unlock")}
    }
    // Called only by the validated, live transport sink. Internal visibility also
    // lets app-hosted unit tests exercise the real reducer using offline protocol fixtures.
    func consumeBridgeEvent(_ h:UInt64,_ s:String,_ bytes:Data){
        guard h==current else{return}
        let parts=s.split(separator:" ",maxSplits:1,omittingEmptySubsequences:false)
        let key=String(parts.first ?? ""),arg=parts.count>1 ? String(parts[1]):""
        // The signed coordinator also delivers account updates while a non-display
        // session is active. Consume them before forwarding tool-specific events.
        if ["auditSupported","auditUnsupported","feishuToggleSupported","permsSupported","connection-audit","account-feishu","account-feishu-error","feishu-status"].contains(key){
            _=accountOps.receive(key,arg)
            if !accountOps.auditBusy{auditTimeout?.cancel()}
            if !accountOps.notificationBusy{notificationTimeout?.cancel()}
            return
        }
        // Route non-display tools directly, independently of video state. Account and
        // peer updates still feed the same signed coordinator connection.
        if let tool=toolSession,!["id","peers","account","crossAssistSupported","auth","authError"].contains(key){
            if key=="error" || key=="revoked"{failed=true;errorMessage=arg.nonEmpty ?? "远程工具连接已结束。"}
            if key=="closed"{
                let reason=errorMessage.nonEmpty ?? "远程工具已断开。"
                tool.disconnected(reason)
                let wasVisible=toolVisible
                // Keep an ended visible page readable until the user closes it.
                if !wasVisible{toolSession=nil;toolOwner=nil;show(reason)}
                teardown(reconnect:!wasVisible && foreground);connection = .idle
            }else{
                tool.receive(DeskToolEvent(s,bytes))
                if !toolVisible,tool.kind == .ports,key=="portState",!tool.ports.needsSession{
                    closeTool("端口映射已全部停止。")
                }
            }
            return
        }
        if scanning {
            switch key {
            case "app-catalog":
                guard let result=DeskWire.parse(DeskCatalog.self,arg),result.single_app==1 else{
                    catalog?.loading=false;catalog?.error="远端返回了无效的应用目录。";finishScan();return
                }
                catalog?.entries=DeskCatalogEntry.clean(result.apps).sorted {
                    let order=$0.name.localizedStandardCompare($1.name)
                    return order == .orderedSame ? $0.id<$1.id : order == .orderedAscending
                }
                catalog?.truncated=result.truncated ?? false;catalog?.loading=false
                finishScan();return
            case "error","revoked","conflict","closed":
                catalog?.loading=false;catalog?.error=arg.nonEmpty ?? "远端未返回应用目录。请稍后重试。"
                finishScan();return
            default:break
            }
        }
        switch key {
        case "id": localID=arg
        case "peers":
            if let rows=DeskWire.parse([DeskPeer].self,arg){
                peers=rows;connection = .online;errorMessage="";resumeRetry()
                if let request=removing,request.owner==account?.user,!rows.contains(where:{$0.id==request.id}){
                    removing=nil;removalTimeout?.cancel();show("设备授权已移除。")
                }
            }
        case "account":
            guard let a=DeskWire.parse(DeskAccount.self,arg) else{return}
            let wasConfirming=authBusy,oldUser=account?.user
            account=a;accountOps.accountChanged(a.user);connection = .online;resumeRetry()
            if oldUser != a.user{removing=nil;removalTimeout?.cancel()}
            if let owner=toolOwner,owner != a.user{closeTool("账号已变化，远程工具已关闭。");return}
            if let c=catalog,c.user != a.user{cancelCatalog()}
            if let owner=deletionOwner {
                if a.user==nil,deletionSubmitted{
                    authTimeout?.cancel();cancelPin();show("账号已注销，设备授权已解除。")
                }else if a.user != owner {
                    authTimeout?.cancel();cancelPin();show("账号已变化，已取消注销流程。")
                }else if deletionSubmitted {
                    authTimeout?.cancel();authBusy=false;deletionSubmitted=false
                    show("服务器未确认账号注销，请检查授权后重试。")
                }
            }else{
                authBusy=false;authTimeout?.cancel()
                if a.user != nil || (wasConfirming && !waitingForPin){cancelPin()}
            }
        case "crossAssistSupported":crossAssist=true
        case "auth":
            guard authBusy else{return}
            authBusy=false;authTimeout?.cancel()
            guard let url=DeskWire.authURL(arg),foreground else{show("账号服务未提供可信的授权地址。");return}
            // A destructive authorization is never restored from defaults after a restart.
            if deletionOwner==nil {defaults.set(Date().timeIntervalSince1970+600,forKey:"desk.auth.until")}
            else {defaults.removeObject(forKey:"desk.auth.until")}
            waitingForPin=true;browser=AuthBrowser(url:url)
        case "authError":authBusy=false;authTimeout?.cancel()
            if deletionOwner != nil{deletionSubmitted=false;show("注销授权尚未完成，请重新授权。")}
            else{show(arg)}
        case "error","revoked":failed=true;authBusy=false
            if key=="revoked"{cancelRetry()}
            let planned=key=="error" && arg=="被控端正在更新，等待重新连接"
            let network=key=="error" && ["网络中断，远程连接超时","协调连接已关闭","协调服务超时","与服务器的连接已中断","当前网络不可用，请检查 Wi-Fi 或移动数据","连接服务器超时，请稍后重试"].contains(arg)
            let interrupted=key=="error" && (interruptionDeadline.map{Date()<$0} ?? false) && ["对端已断开","会话已结束"].contains(arg)
            DeskQATrace.event("error planned=\(planned) network=\(network) peerClosed=\(arg=="对端已断开" || arg=="会话已结束") timeout=\(arg.contains("超时"))")
            let waiting=(planned || network || interrupted) && queueRetry(planned ? arg:"网络中断，等待恢复",updating:planned)
            if !waiting && retryPlan != nil{cancelRetry()}
            let secretRequest=accountOps.notificationBusy
            errorMessage=key=="revoked" ? "本机授权已撤销。":secretRequest ? "通知设置请求失败。":arg
            if secretRequest {
                accountOps.notificationBusy=false
                accountOps.notificationProblem="通知设置请求失败，请重新连接查看实际状态。"
            }
            if session != nil {
                // The bridge follows terminal errors with closed. Disarm and
                // discard pending render callbacks immediately in that gap.
                session?.controlReady=false;session?.blocked=true;session?.presented=nil
                session?.status=errorMessage;pipeline.end(handle:h)
                if !waiting{if key=="revoked"{show(errorMessage)}else{showRemoteEnd(errorMessage)}}
            };connection = .offline
        case "closed":
            DeskQATrace.event("closed session=\(session != nil) retry=\(retryPlan != nil) foreground=\(foreground)")
            let hadSession=session != nil,msg=errorMessage
            if hadSession && !failed && retryPlan==nil {
                if interruptionDeadline.map({Date()<$0}) == true{_=queueRetry("网络中断，等待恢复",updating:false)}
                if retryPlan==nil{showRemoteEnd("对端已断开。")}
            }
            teardown(reconnect:(hadSession || retryPlan != nil) && foreground);connection = .offline;errorMessage=msg.nonEmpty ?? "连接已结束。"
        case "path":session?.route=arg;if session?.presented==nil{session?.status="已建立连接，等待画面…"}
        case "conflict":if session?.kind == .desktop {prompt = .replace}
        case "app-wait-unlock","app-locked":if session?.kind == .desktop {
            if key=="app-locked"{session?.video=nil;session?.presented=nil;session?.controlReady=false}
            session?.waitingUnlock=true;session?.blocked=true;session?.status="被控电脑已锁屏。";prompt = .unlock}
        case "app-unlocked":prompt=nil;session?.status="已解锁，正在恢复应用…"
        case "app-unlock-desktop":prompt=nil;session?.app=false;session?.waitingUnlock=true
            session?.video=nil;session?.presented=nil;session?.controlReady=false;session?.status="请通过系统界面解锁。"
        case "hot-app","hot-desktop","app-parked":
            session?.remoteCursor = .arrow;session?.nativeCursor=false
            // On switching streams reject further input until the correct new frame actually displays.
            cancelClipboard();session?.video=nil;session?.presented=nil;session?.parking=true
            lastSentMode=nil
            if key=="hot-desktop"{
                session?.waitingUnlock=false;session?.initialApp=false;session?.appLaunch=nil
                session?.firstWindowOffer=false;pendingSwitch=nil
            }
            session?.controlReady=false
            session?.app=key != "hot-desktop";session?.catalogSwitch=false;session?.status="正在接收新画面…"
            session?.appTitle=nil;session?.blocked=false;session?.paused=false;session?.displays=[];session?.currentScreen=nil;session?.requestedScreen=nil;session?.text=false
            session?.privacyAllowed=false;session?.lockAllowed=false;session?.clipBulk=false;session?.clipLegacy=false
            session?.recover=false;session?.appInteractive=false;session?.viewportUpdates=false
        case "app-windows":
            guard let active=session,active.initialApp || active.waitingUnlock,
                  let rows=DeskWire.parse([DeskWindow].self,arg) else{return}
            let valid=rows.filter{$0.id != 0 && $0.width>0 && $0.height>0}
            guard !valid.isEmpty else{endSession("未找到可用的应用窗口。");return}
            pendingSwitch=nil;session?.firstWindowOffer=true;pickerShowingApps=false;pickerApps=[];pickerLoading=false;pickerError="";windows=Array(valid.prefix(128));art=[:]
            if let inline=DeskWire.parse([DeskArt].self,arg){for image in inline.prefix(128){art[image.key]=image}}
            pickerShown=true
        case "app-art":
            guard session?.firstWindowOffer==true,pickerShown,let items=DeskWire.parse([DeskArt].self,arg) else{return}
            let keys=Set(windows.map(\.key))
            for item in items.prefix(8) where keys.contains(item.key){art[item.key]=item}
        case "app-ready":
            guard session?.android==nil,session?.kind == .desktop,let info=DeskWire.parse(DeskAppInfo.self,arg) else{return}
            // Control and video use independent streams. A new window can
            // arrive before its header, or after its first frame is visible.
            if let epoch=info.epoch,(session?.video?.epoch ?? 0)<epoch {
                session?.video=nil;session?.presented=nil;session?.displayPixels = .zero
            }
            session?.app=true;session?.blocked=info.focus_recovery==true;session?.waitingUnlock=false;session?.controlReady=true
            session?.appTitle=info.title;session?.appInteractive=info.interactive
            DeskQATrace.event("app text=\(info.text_input ?? false) interactive=\(info.interactive)")
            session?.text=(info.text_input ?? false) && info.interactive;session?.hotSwitch=info.hot_switch ?? false;session?.catalogSwitch=info.catalog_switch ?? false
            session?.recover=info.focus_recovery ?? false;session?.viewportUpdates=info.viewport_updates ?? false;session?.liveAppMode=info.live_mode ?? false;session?.audioPlayback=info.audio_playback ?? false
            session?.parking=false;pendingSwitch=nil
            // Let the safe-area layout settle before sending any correction.
            // A fast response may still see the previous desktop's full bounds.
            if info.viewport_updates==true,let v=viewport,lastViewport != v,let id=session?.id {
                viewportTask?.cancel()
                viewportTask=Task {
                    try? await Task.sleep(nanoseconds:250_000_000)
                    guard !Task.isCancelled,session?.id==id,session?.app==true,session?.parking==false,
                          viewport==v,lastViewport != v,let json=DeskWire.json(v.dictionary),cmd("app-viewport "+json) else{return}
                    lastViewport=v
                }
            }
            if session?.audioPlayback==true && session?.audio==true{setAudio(true)}
            reconcileDisplayReady(handle:h)
        case "screens":
            guard let active=session else{return}
            let info=DeskWire.parse(DeskScreenInfo.self,arg)
            guard let displays=info?.screens ?? DeskWire.parse([DeskDisplay].self,arg) else{return}
            session?.parking=false;session?.app=false;session?.controlReady=true;session?.blocked=false;session?.displays=displays;session?.currentScreen=nil;session?.requestedScreen=nil;session?.manualDisplayIDs=[];session?.displayOptionsSupported=active.ownerDesktop && info?.display_options==true;session?.displayOptions=[:];pendingSwitch=nil
            if active.android != nil || info?.android_host==true {
                var state=active.android ?? DeskAndroidSessionAccess(active.requestedAndroid ?? .view)
                if info?.android_host==true { state.handshake(info?.android_access) }
                session?.android=state
                session?.viewOnly=false;session?.audio=false;session?.mac=false;session?.windowsHost=false;session?.hotSwitch=false
                session?.text=info?.android_host==true && info?.desktop_text_input==true
                if active.android==nil{session?.direct=preferences.overrides[active.preferencesKey]?.direct ?? true}
                session?.clipBulk=false;session?.clipLegacy=false;session?.privacyAllowed=false;session?.lockAllowed=false
                reconcileDisplayReady(handle:h)
                if info?.android_host != true{session?.status="安卓端未确认共享权限，请更新对端后重连。"}
                break
            }
            if let mac=info?.mac{session?.mac=mac;session?.windowsHost = !mac}
            session?.hotSwitch=active.kind == .desktop && (info?.hot_switch ?? false)
            DeskQATrace.event("screens mac=\(info?.mac ?? false) text=\(info?.desktop_text_input ?? false)")
            session?.text=info?.desktop_text_input ?? false;session?.clipBulk=info?.clipboard_bulk ?? false
            session?.clipLegacy=info?.clip_files ?? false
            session?.privacyAllowed=active.ownerDesktop && info?.privacy_screen_allowed==true && info?.privacy_screen_supported==true
            session?.lockAllowed=active.ownerDesktop && info?.lock_on_disconnect_supported==true
            // Returning from app mode may re-open the desktop encoder using the
            // initial preferences. Apply current live settings again, except during unlock.
            if !active.waitingUnlock{
                let pref=preferences.effective(active.preferencesKey)
                _=applyMode(pref)
                if let color=pref.color,color != .trueColor{_=sendJSON(["Color":color.rawValue])}
            }
            session?.audioPlayback=info?.audio_playback ?? false
            if active.audio{setAudio(true)}
            reconcileDisplayReady(handle:h)
        case "switch-failed":
            pendingSwitch=nil
            show("未能切换到单应用，正在返回完整桌面。"+arg)
        case "switch-denied":session?.parking=false;session?.initialApp=false;pendingSwitch=nil;reconcileDisplayReady(handle:h);show("对方无法切到这个窗口，请重新选择。")
        case "picker":
            let pair=arg.split(separator:" ",maxSplits:1)
            guard pair.count==2,UInt64(pair[0])==pickerEpoch,pickerShown else{return}
            if pair[1]=="\"Unavailable\"" {
                pickerLoading=false;pickerTimeout?.cancel()
                pickerError=pickerShowingApps ? "暂时无法获取 APP 列表，请确认被控端已解锁且已更新。":"当前无法列出窗口，请先解锁被控电脑。"
                return
            }
            guard let packet=DeskWire.parse(DeskPicker.self,String(pair[1])) else{return}
            if let apps=packet.Catalog,pickerShowingApps{pickerApps=DeskCatalogEntry.clean(apps);pickerLoading=false;pickerTimeout?.cancel()}
            // Legacy hosts respond to a catalog request with a Windows packet
            // rather than Catalog. Don't wait for a timeout or disguise it as
            // a locked desktop; the user can still switch existing windows.
            if packet.Windows != nil && pickerShowingApps{
                pickerLoading=false;pickerTimeout?.cancel()
                pickerError="被控端版本不支持会话内 APP 列表，请升级被控端；当前仍可切换已打开的窗口。"
                return
            }
            if let rows=packet.Windows,!pickerShowingApps{
                pickerLoading=false;pickerTimeout?.cancel()
                let mru=recentlyUsed[session?.preferencesKey ?? ""] ?? []
                windows=Array(rows.prefix(128)).enumerated().sorted {
                    let a=mru.firstIndex(of:$0.element.key) ?? Int.max,b=mru.firstIndex(of:$1.element.key) ?? Int.max
                    return a==b ? $0.offset<$1.offset : a<b
                }.map(\.element)
            }
            if let pieces=packet.Art {let keys=Set(windows.map(\.key));for item in pieces.prefix(8) where keys.contains(item.key) {art[item.key]=item}}
        case "video":
            guard !failed,let v=DeskVideoInfo(s),var active=session else{return}
            if active.acceptVideo(v){session=active}
            // Even if the one-shot render callback reached the main actor
            // before this header, the matching pipeline stamp is retained.
            // Duplicates of the current header leave readiness intact.
            reconcileDisplayReady(handle:h,generation:v.gen)
        case "current-screen":
            let parts=arg.split(separator:" ")
            if parts.count==2,let gen=UInt64(parts[0]),gen==session?.video?.gen,
               let id=UInt32(parts[1]),session?.displays.contains(where:{$0.id==id})==true {
                session?.currentScreen=id;session?.requestedScreen=nil
            }
        case "cursor-media":
            let parts=arg.split(separator:" ")
            if parts.count==2,let g=UInt64(parts[0]),g==session?.video?.gen {session?.nativeCursor=parts[1]=="1"}
        case "status":
            guard let status=(try? JSONSerialization.jsonObject(with:Data(arg.utf8))) as? [String:Any] else{return}
            if let raw=status["DisplayOptions"],session?.ownerDesktop==true,
               let data=try? JSONSerialization.data(withJSONObject:raw),
               let display=try? JSONDecoder().decode(DeskDisplayOptions.self,from:data),
               session?.displays.contains(where:{$0.id==display.index})==true {
                session?.displayOptions[display.index]=display
            }
            if status["AndroidAccess"] != nil,session?.android != nil{
                session?.android?.receive(status["AndroidAccess"] as? String)
            }
            if let raw=status["InputFocus"] as? [String:Any],let pending=focusPending,
               let id=(raw["id"] as? NSNumber)?.uint64Value,id==pending.id,
               let epoch=(raw["epoch"] as? NSNumber)?.uint64Value,epoch==pending.epoch,
               let current=session,current.id==pending.session,current.video?.gen==pending.generation {
                var rect:CGRect?
                if let values=raw["rect"] as? [NSNumber],values.count==4 {
                    let a=values.map{$0.doubleValue/65535}
                    if a.allSatisfy({$0.isFinite && $0>=0 && $0<=1}) && a[2]>a[0] && a[3]>a[1] {
                        rect=CGRect(x:a[0],y:a[1],width:a[2]-a[0],height:a[3]-a[1])
                    }
                }
                focusPending=nil
                focusMisses=rect==nil ? min(2,focusMisses+1):0
                // A single slow/unavailable accessibility reply is not a
                // good reason to jump away from an already revealed field.
                if rect == nil && inputFocus?.rect != nil && focusMisses<2 {return}
                if inputFocus?.generation != pending.generation || inputFocus?.rect != rect {
                    inputFocus=DeskInputFocus(id:id,generation:pending.generation,rect:rect)
                }
            }
            if let raw=status["Cursor"] as? String,let shape=DeskRemoteCursor(rawValue:raw){session?.remoteCursor=shape}
            if let b=status["Blocked"] as? Bool{session?.blocked=b}
            if let b=status["Paused"] as? Bool{session?.paused=b}
            if let ms=status["Delay"] as? Int{session?.ping=ms}
            if let p=status["PrivacyScreen"] as? [String:Any],session?.ownerDesktop==true{
                let deferred=p["pending"] as? Bool ?? false
                session?.privacyDeferred=deferred;session?.pendingPrivacy=deferred;session?.privacy=p["active"] as? Bool ?? false;session?.privacyAllowed=p["allowed"] as? Bool ?? false
                // Pending protection is an expected state while the desktop is locked
                // (or the capture path is being prepared), not a dismissible alert.
                if let error=p["error"] as? String,!error.isEmpty{show(error)}
            }
            if let value=status["LockOnDisconnect"] as? Bool,session?.ownerDesktop==true{session?.pendingLock=false;session?.lock=value}
            if let text=status["Clipboard"] as? String,pendingClipboard != nil{receiveClipboard(kind:9,data:Data(text.utf8))}
            if let state=status["DesktopState"] as? String,session?.ownerDesktop==true{session?.lockedDesktop=state=="locked"}
            if let state=status["DesktopState"] as? String,state=="ready",session?.waitingUnlock==true,session?.app==false,session?.parking==false{
                if cmd("app-continue"){session?.parking=true;session?.status="已解锁，正在恢复应用…"}
            }
            if let issue=status["CaptureIssue"] as? String{session?.status=issue=="DesktopAccess" ? "暂时不能读取远端桌面。":"正在恢复远端画面…"}
        case "clip-progress":if clipBusy {clipProgress=Int64(arg) ?? 0}
        case "clip-written":if pendingClipboard != nil {let report = !clipboardCancelled;finishClipboard();if report{show("已写入电脑剪贴板。")}}
        case "media":if let kind=Int(arg) {receiveClipboard(kind:kind,data:bytes)}
        default:break
        }
    }
}

extension DeskStore {
    var clipboardConfigurable:Bool {
        guard let s=session,s.android==nil,inputEnabled,!s.app,!s.viewOnly else{return false}
        return !s.parking
    }
    var clipboardAvailable:Bool {
        guard clipboardConfigurable,let s=session else{return false}
        if let (id,enabled)=clipboardSessionChoice,id==s.id{return enabled}
        return preferences.effective(s.preferencesKey).clipboard==true
    }
    func setClipboardEnabled(_ enabled:Bool){
        guard clipboardConfigurable,let s=session else{return}
        if !enabled{cancelClipboard()}
        if s.kind == .desktop{
            rememberSessionPreference{$0.clipboard=enabled}
        }else{clipboardSessionChoice=(s.id,enabled)}
    }
    private func beginClipboard()->UUID? {
        guard clipboardAvailable,!clipBusy else{return nil}
        let token=UUID();pendingClipboard=token;clipBusy=true;clipProgress=0;clipboardCancelled=false
        pasteStamp=UIPasteboard.general.changeCount
        return token
    }
    private func cancelLocalClipboard(){
        stagedFileTask?.cancel();stagedFileTask=nil;pendingClipboard=nil;clipboardCancelled=false;clipBusy=false;clipProgress=0
        let incoming=incomingRoot,outgoing=outgoingRoot;incomingRoot=nil;outgoingRoot=nil
        // Never remove externally selected file paths. The cache directories were created by this controller.
        Task.detached(priority:.utility) {
            for dir in [incoming,outgoing].compactMap({$0}) where dir.deletingLastPathComponent().standardizedFileURL == DeskTransfer.root.standardizedFileURL {
                try? FileManager.default.removeItem(at:dir)
            }
        }
    }
    private func finishClipboard(){cancelLocalClipboard()}
    func cancelClipboard(){
        guard clipBusy,!clipboardCancelled else{return}
        if stagedFileTask != nil && outgoingRoot != nil { stagedFileTask?.cancel() }
        guard session?.clipBulk==true, outgoingRoot != nil || incomingRoot != nil || pendingClipboard != nil else {cancelLocalClipboard();return}
        clipboardCancelled=true
        _=cmd("clip-cancel")
        let id=pendingClipboard
        Task{try? await Task.sleep(nanoseconds:6_000_000_000)
            if clipboardCancelled && pendingClipboard==id {
                // Old untagged clipboard replies must never be attributed to a new transfer.
                // If the peer does not ACK cancellation, keep transfers disabled for this session.
                if session?.app==false{show("已取消本次传输。对端未确认结束；重连后可重新传输。")}
            }}
    }
    func fetchClipboard(){
        guard let s=session,let token=beginClipboard() else{return}
        do{
            if s.clipBulk{
                let dir=try DeskTransfer.directory("incoming");incomingRoot=dir
                guard transport.clipboard(current,0,Data(dir.path.utf8)) else{throw DeskTransferError.invalid("对端未接受剪贴板请求。")}
            }else{
                guard cmd("\"Copy\"") else {throw DeskTransferError.invalid("无法读取电脑剪贴板。")}
                Task{try? await Task.sleep(nanoseconds:5_000_000_000)
                    if pendingClipboard==token{finishClipboard();show("未收到远端文本。")}}
            }
        }catch{finishClipboard();show(error.localizedDescription)}
    }
    // Invoke only from the user's explicit PasteButton result (system paste authorization),
    // or a text composer the user submitted. Passive pasteboard monitoring is never enabled.
    func sendClipboard(text:String){
        let data=Data(text.utf8)
        guard !data.isEmpty,data.count<=256*1024,let s=session,beginClipboard() != nil else{show("请提供 1 至 256 KiB 的文本并确认会话可操作。");return}
        if s.clipBulk{
            if !transport.clipboard(current,1,data){finishClipboard();show("未能发送剪贴板数据。")}
        }else{
            guard text.count<=100000,sendJSON(["Clipboard":text]) else{finishClipboard();show("旧版对端只支持不超过 10 万字的文本。");return}
            finishClipboard();show("文本已发送。")
        }
    }
    func sendClipboard(image data:Data){
        guard session?.clipBulk==true,DeskTransfer.safePNG(data),beginClipboard() != nil else{show("图片需为不超过 8 MiB 的 PNG，也可以选择作为文件发送。");return}
        if !transport.clipboard(current,2,data){finishClipboard();show("未能发送图片。")}
    }
    func importFiles(_ urls:[URL]){
        guard session?.clipBulk==true,let token=beginClipboard() else{return}
        do{
            let dir=try DeskTransfer.directory("outgoing");outgoingRoot=dir
            let h=current
            let job=Task.detached(priority:.userInitiated){try DeskTransfer.stage(urls,in:dir)}
            stagedFileTask=Task {
                do {
                    let payload=try await withTaskCancellationHandler(operation:{try await job.value},onCancel:{job.cancel()})
                    guard pendingClipboard==token,current==h,!Task.isCancelled else{return}
                    guard transport.clipboard(h,32,payload) else{throw DeskTransferError.invalid("对端未接受文件。")}
                }catch{if pendingClipboard==token{finishClipboard();show(error.localizedDescription)}}
            }
        }catch{finishClipboard();show(error.localizedDescription)}
    }
    private func receiveClipboard(kind:Int,data:Data){
        guard pendingClipboard != nil,clipBusy else{return}
        if clipboardCancelled {finishClipboard();return}
        guard foreground,clipboardAvailable else {finishClipboard();return}
        if kind==6{finishClipboard();show(String(decoding:data.prefix(512),as:UTF8.self));return}
        guard pasteStamp==UIPasteboard.general.changeCount else{finishClipboard();show("本机剪贴板已改变，未覆盖。");return}
        switch kind{
        case 9:
            guard data.count<=300000,let value=String(data:data,encoding:.utf8),!value.isEmpty else{finishClipboard();show("远端没有有效文本。");return}
            UIPasteboard.general.setItems([[UTType.utf8PlainText.identifier:value]],options:[.localOnly:true]);finishClipboard();show("已复制电脑文本。")
        case 10:
            guard DeskTransfer.safePNG(data,maxBytes:32*1024*1024) else{finishClipboard();show("远端图片无效或超过限制。");return}
            UIPasteboard.general.setItems([[UTType.png.identifier:data]],options:[.localOnly:true]);finishClipboard();show("已复制电脑图片。")
        case 41:
            guard let root=incomingRoot else{finishClipboard();return}
            do{
                let urls=try DeskTransfer.received(data,in:root)
                // Keep private files until exported via system share sheet; cleanup after one day.
                incomingRoot=nil;finishClipboard();sharedFiles=urls
            }catch{finishClipboard();show(error.localizedDescription)}
        default:finishClipboard();show("对端返回了不支持的剪贴板格式。")
        }
    }
}
