import Foundation

func check(_ ok: @autoclosure () -> Bool,_ name:String) {
    if !ok(){fputs("FAIL: \(name)\n",stderr);exit(1)};print("PASS \(name)")
}
let peersStr=#"[{"id":"01","name":"GUI7","role":"ctrl","machine":"gui","online":true,"controllerOnly":true},{"id":"02","name":"GUI7","role":"svc","machine":"gui","online":true,"controllerOnly":false},{"id":"03","name":"iPad","machine":"pad","online":true,"controllerOnly":true},{"id":"04","name":"Mac","online":false}]"#
let p=DeskWire.parse([DeskPeer].self,peersStr)!
let d=DeskDevice.group(p,localID:"03")
check(d.count==3,"controller + service grouped by machine")
check(d.first(where:{$0.id=="gui"})?.host?.id=="02","only service can receive incoming Win remote")
check(d.first(where:\.local)?.id=="pad","local controller grouped separately")
check(d.first(where:{$0.id=="04"})?.host==nil,"offline cannot be connected")
let present=DeskWire.parse([DeskPeer].self,#"[{"id":"ui","name":"GUI7","role":"ctrl","machine":"g","online":true},{"id":"host","name":"GUI7","role":"svc","machine":"g","online":true,"desktop_session":{"sid":"active","local":false}},{"id":"mac","name":"Mac","online":true,"desktop_session":{"sid":"local","local":true}},{"id":"offline","name":"Offline","online":false,"desktop_session":{"sid":"stale","local":true}}]"#)!
let groups=DeskDevice.group(present,localID:"")
check(groups.first(where:{$0.id=="g"})?.controlledPeer?.id=="host","grouped Windows status belongs to host endpoint")
check(groups.first(where:{$0.id=="g"})?.controlledPeer?.desktop_session?.caption=="其他设备已连接","other-controller caption")
check(groups.first(where:{$0.id=="mac"})?.controlledPeer?.desktop_session?.caption=="本机已连接","local-controller caption")
check(groups.first(where:{$0.id=="offline"})?.controlledPeer==nil && d.first(where:{$0.id=="gui"})?.controlledPeer==nil,"offline and legacy rosters do not show stale session")
let classifications=[("macbook","laptopcomputer"),("macmini","macmini"),("mac_desktop","desktopcomputer"),("iphone","iphone"),("ipad","ipad"),("win_laptop","laptopcomputer"),("win_desktop","desktopcomputer"),("android_phone","rectangle.portrait"),("android_tablet","rectangle.landscape")]
for (hardware,icon) in classifications {
    let data=try! JSONSerialization.data(withJSONObject:[["id":"generic","name":"arbitrary-identifier","role":"ctrl","online":true,"form_factor":hardware]])
    let peers=try! JSONDecoder().decode([DeskPeer].self,from:data)
    let device=DeskDevice.group(peers,localID:"").first!
    check(device.systemIcon==icon,"form factor uses hardware for "+hardware)
    check(device.deviceIconIndex==["macbook","macmini","mac_desktop","win_laptop","win_desktop","iphone","ipad","android_phone","android_tablet"].firstIndex(of:hardware),"shared icon atlas index for "+hardware)
    let platform=hardware.hasPrefix("win_") ? "windows":hardware.hasPrefix("android_") ? "android":"apple"
    check(device.iconPlatform==platform,"distinct platform badge for "+hardware)
}

let rosterData=try! JSONSerialization.data(withJSONObject:[
    ["id":"ctrl","name":"AAA 仅主控","role":"ios","online":true],
    ["id":"old","name":"BBB 离线","role":"mac","online":false],
    ["id":"host","name":"ZZZ 可远程","role":"mac","online":true]
])
let ordered=DeskDevice.group(try! JSONDecoder().decode([DeskPeer].self,from:rosterData),localID:"")
check(ordered.map(\.id)==["host","old","ctrl"],"remote-capable online devices rank before offline and controller-only")
let q=DeskViewport(pointsW:393,pointsH:810,scale:3)!
let r=DeskViewport(pointsW:810,pointsH:393,scale:3)!
check(q.widthPX==1179 && q.heightPX==2430 && q.width==393 && q.densityDPI==480,"Retina logical points == wire width")
check(r.widthPX==2430 && r.heightPX==1179 && r.densityDPI==q.densityDPI,"rotation swaps content axes not density")
check(DeskViewport(pointsW:0,pointsH:30,scale:3)==nil,"ignore transient empty rectangle")
check(DeskViewport(pointsW:.infinity,pointsH:450,scale:3)==nil,"invalid metrics rejected")
let video=DeskVideoInfo("video 7 1000 700 1179 2430 91 96 1179 2430 480")!
var sess=DeskSession(target:"02",name:"GUI7",preferencesKey:"gui",kind:.desktop)
sess.app=true;sess.appInteractive=true;sess.video=video
check(!sess.canControl(viewport:q),"decoder config alone cannot authorize input")
sess.presented=7
check(!sess.canControl(viewport:q),"drawable ready before control-ready cannot authorize input")
sess.controlReady=true
check(sess.canControl(viewport:q) && !sess.canControl(viewport:r),"ready control and active-generation canvas only")
sess.presented=6;check(!sess.canControl(viewport:q),"stale generation blocked")
sess.presented=7;sess.viewOnly=true;check(!sess.canControl(viewport:q),"view-only blocks input")
let picker=DeskWire.parse(DeskPicker.self,#"{"Windows":[{"id":9007199254740993,"pid":44,"title":"编辑器","width":1600,"height":900}]}"#)!
let id=picker.Windows![0].id
check(id==9007199254740993 && DeskWire.json(picker.Windows![0].selection)!.contains("9007199254740993"),"window id retained beyond IEEE-754 range")
check(DeskWire.authURL("https://gdeskapi.gblg.fun/auth/start/opaque") != nil,"official login challenge accepted")
for bad in ["https://x.example/auth/start/a","http://gdeskapi.gblg.fun/auth/start/a","https://gdeskapi.gblg.fun@x.example/auth/start/a","https://gdeskapi.gblg.fun:8000/auth/start/a","https://gdeskapi.gblg.fun/elsewhere","https://gdeskapi.gblg.fun/auth/start/"]{
    check(DeskWire.authURL(bad)==nil,"untrusted login address refused")
}
var prefs=DeskPreferences();prefs.defaults.quality = .smooth;prefs.defaults.audio=true;prefs.overrides["gui"] = .init(direct:true)
check(prefs.effective("gui").quality == .smooth && prefs.effective("gui").audio==true,"unset device fields follow global")
prefs.defaults.audio=false;check(prefs.effective("gui").audio==false && prefs.effective("gui").direct==true,"per-field override only")
check((DeskWire.parse(DeskAccount.self,#"{"user":null,"providers":[]}"#))?.user==nil,"server null account means logged out")
print("All Domain checks passed")

func object(_ command:String)->[Any]{
    try! JSONSerialization.jsonObject(with:Data(command.dropFirst(5).utf8)) as! [Any]
}
var newDefaults=DeskPreference(quality:.smooth,resolution:.p2160,matchDisplay:true,color:.gray)
let screenSettings=newDefaults.mode(viewport:q,allowDisplayMatch:true)
check(screenSettings["monitor"] as? [Int]==[1179,2430,300],"display matching uses physical pixels and percent, not 160-based DPI")
check(screenSettings["fps"] as? Int==60 && screenSettings["rate"] as? Int==12 && screenSettings["size"] as? Int==11,"4K transfer independent of smooth quality FPS/bitrate")
check((screenSettings["fit"] as? [String:Any])?["width"] as? Int==3840,"explicit transfer mode overrides encoder fit")
newDefaults.matchDisplay=false
check(newDefaults.mode(viewport:q,allowDisplayMatch:true)["monitor"]==nil,"keep remote display omits monitor")
newDefaults.matchDisplay=true
var parity=DeskPreferences();parity.defaults=newDefaults;parity.overrides["gui"] = .init(resolution:.p768)
check(parity.effective("gui").color == .gray && parity.effective("gui").resolution == .p768 && parity.effective("gui").matchDisplay==true,"new fields inherit independently")
let oldProfile=DeskWire.parse(DeskPreference.self,#"{"quality":"smooth","direct":true}"#)!
check(oldProfile.resolution==nil && oldProfile.matchDisplay==nil && oldProfile.color==nil && oldProfile.direct==true,"old persisted preferences migrate by inheriting new fields")
let appID=String(repeating:"a",count:64)
let launch=object(DeskOpenRequest.desktop(target:"peer",kind:.desktop,profile:newDefaults,viewport:r,app:appID)!)
let settings=launch[3] as! [String:Any]
check(settings["app_launch"] as? String==appID && settings["single_app"] as? Bool==true && settings["monitor"]==nil,"shortcut launch sends opaque catalog id with app-specific viewport, not monitor match")
check((settings["viewport"] as? [String:Int])?["width_px"]==2430,"shortcut starts with actual landscape viewport")
check(DeskOpenRequest.desktop(target:"peer",kind:.assist,profile:newDefaults,viewport:r,app:appID)==nil,"assist cannot launch app")
let scan=object(DeskOpenRequest.scan(target:"peer",profile:newDefaults)!)
let scanOptions=scan[3] as! [String:Any]
check(scanOptions["single_app"] as? Bool==true && scanOptions["app_catalog"] as? Bool==true && scanOptions["viewport"]==nil && scanOptions["monitor"]==nil,"catalog-only scan doesn't request display or launch")
for kind in DeskToolKind.allCases {
    let tool=object(DeskOpenRequest.tool(target:"peer",kind:kind,route:.direct)!)
    check(tool[2] as? String==kind.rawValue && tool[1] as? String=="direct" && (tool[3] as? [String:Any])?.isEmpty==true,"tool \(kind.rawValue) uses separate native protocol")
}
let first=DeskCatalogEntry(id:appID,name:"Editor",icon_png:nil)
let duplicate=DeskCatalogEntry(id:appID,name:"Duplicate",icon_png:nil)
let invalid=DeskCatalogEntry(id:"../unsafe",name:"Not an ID",icon_png:nil)
let sanitized=DeskCatalogEntry(id:String(repeating:"b",count:64),name:"Editor\u{202E}\u{0007}",icon_png:"not PNG")
check(DeskCatalogEntry.clean([first,duplicate,invalid,sanitized]).count==2,"deduplicate by opaque ID, reject invalid paths")
check(sanitized.normalized?.name=="Editor" && sanitized.normalized?.icon_png==nil,"catalog strips control/format text, invalid icon fallback")
var library=DeskShortcutLibrary()
library.add([first,duplicate,invalid],user:7,machine:"gui")
check(library.entries(user:7,machine:"gui")==[first] && library.entries(user:8,machine:"gui").isEmpty && library.entries(user:7,machine:"mac").isEmpty,"shortcuts scoped to authenticated account and physical machine")
library.remove(first.id,user:7,machine:"gui")
check(library.entries(user:7,machine:"gui").isEmpty,"remove shortcut locally")

var accountOps=DeskAccountOperations()
check(accountOps.receive("auditSupported","") && accountOps.auditSupported==true,"account audit capability from signed coordinator")
accountOps.accountChanged(123)
let auditFixture=#"{"records":[{"caller":"手机","target":"测试电脑","kind":"Desktop","started":1767225600,"opened":1767225601,"ended":null},{"caller":"电脑","target":"测试设备","kind":"Tcp","started":1767225602,"opened":null,"ended":1767225603}],"feishu":true}"#
_ = accountOps.receive("connection-audit",auditFixture)
check(accountOps.records==nil,"unsolicited legacy audit ignored")
accountOps.auditBusy=true
_ = accountOps.receive("connection-audit",auditFixture)
check(accountOps.records?.count==2 && accountOps.records?[0].status=="已打开" && accountOps.records?[1].status=="未确认打开","actual open acknowledgement distinguished from transport")
check(accountOps.legacyFeishu==true && accountOps.records?[0].date != nil,"audit timestamp and legacy notification state")
_ = accountOps.receive("feishuToggleSupported","")
_ = accountOps.receive("account-feishu",#"{"user":123,"state":{"has_webhook":true,"enabled":false}}"#)
check(accountOps.feishu?.enabled==false && accountOps.feishu?.has_webhook==true,"modern notification disabled retains configured hook")
_ = accountOps.receive("account-feishu",#"{"user":456,"state":{"has_webhook":false,"enabled":false}}"#)
check(accountOps.feishu?.has_webhook==true,"foreign account notification event ignored")
_ = accountOps.receive("account-feishu-error",#"{"user":123,"message":"SECRET-FIXTURE"}"#)
check(!accountOps.notificationProblem.contains("SECRET-FIXTURE"),"notification error never echoes submitted URL or token")
accountOps.auditBusy=true;accountOps.accountChanged(456)
_ = accountOps.receive("connection-audit",auditFixture)
check(accountOps.records==nil && accountOps.feishu==nil && accountOps.requiresFreshCoordinator,"account changes invalidate old unscoped audit replies and cached information")
let fakeHook="https://open.feishu.cn/open-apis/bot/v2/hook/fixture-only-never-send"
check(DeskAccountCommand.webhookValue(fakeHook) != nil,"official webhook syntax accepted offline")
for bad in ["http://open.feishu.cn/open-apis/bot/v2/hook/fixture-only-never-send","https://open.feishu.cn.evil.example/open-apis/bot/v2/hook/fixture-only-never-send","https://user@open.feishu.cn/open-apis/bot/v2/hook/fixture-only-never-send","https://open.feishu.cn/open-apis/bot/v2/hook/fixture-only-never-send?token=x"]{
    check(DeskAccountCommand.webhookValue(bad)==nil,"untrusted or malformed webhook rejected")
}
func payload(_ command:String)->[Any]{
    try! JSONSerialization.jsonObject(with:Data(command.split(separator:" ",maxSplits:1)[1].utf8)) as! [Any]
}
let enabledPayload=payload(DeskAccountCommand.change(user:123,modern:true,enable:false)!)
check(enabledPayload[0] as? UInt64==123 && (enabledPayload[1] as? [String:Bool])?["Enable"]==false,"modern toggle wire preserves hook")
let removedPayload=payload(DeskAccountCommand.change(user:123,modern:true,remove:true)!)
check(removedPayload[1] as? String=="Remove","modern explicit removal uses enum variant")
let legacyRemoved=payload(DeskAccountCommand.change(user:123,modern:false,remove:true)!)
check(legacyRemoved[1] is NSNull && DeskAccountCommand.change(user:123,modern:false,enable:false)==nil,"old server exact remove and no fake toggle")
let save=DeskAccountCommand.change(user:123,modern:true,hook:fakeHook)!
check((payload(save)[1] as? [String:String])?["Save"]==fakeHook,"save uses exact server enum without direct robot request")
check(DeskAccountCommand.removeDevice(appID)=="remove "+appID && DeskAccountCommand.removeDevice("../") == nil,"remove uses exact validated device key")
check(DeskAccountCommand.delete(provider:"github")=="delete github" && DeskAccountCommand.delete(provider:"x")==nil,"reauthorization provider allowlist")
let restricted=DeskWire.parse(DeskPeer.self,#"{"id":"test","name":"test","online":true,"role":"svc","permissions":{"files":false,"terminal":true,"tcp":false}}"#)!
check(!restricted.allows(.files) && restricted.allows(.terminal) && !restricted.allows(.ports) && restricted.allows(.benchmark),"server-advertised per-host permission gate")
let rate=DeskBenchmarkResult("123.45 Mbps  ·  8 ms")!
check(rate.megabits==123.45 && rate.delay==8 && DeskBenchmarkResult("NaN Mbps · 8 ms")==nil,"verified benchmark result parsing")
check(DeskVersion("0.6.10")!>DeskVersion("0.6.9")! && DeskVersion("0.06.1")==nil,"numeric version ordering")
check(DeskWire.parse(DeskReleaseMetadata.self,#"{"tag_name":"v0.7.0","draft":false,"prerelease":true}"#)?.stableVersion==nil,"prerelease is not a stable version")

// Retina controller default is adaptive; preserve every explicit selection.
let fresh=DeskPreferences().effective(nil)
check(fresh.quality == .adaptive && fresh.resolution == .quality,"fresh/unset profile inherits Retina-adaptive quality")
let legacyUnset=DeskWire.parse(DeskPreference.self,#"{"audio":true,"direct":true}"#)!
check(legacyUnset.filling(.standard).quality == .adaptive,"older unrelated preferences migrate without overwriting fields")
let legacyFixed=DeskWire.parse(DeskPreference.self,#"{"quality":"standard"}"#)!
let fixedMode=legacyFixed.filling(.standard).mode(viewport:q,allowDisplayMatch:false)
check(fixedMode["rate"] as? Int==3 && fixedMode["size"] as? Int==2,"explicit former 720p selection remains 720p/3Mbps")
let autoDensity=DeskViewport(pointsW:402,pointsH:874,scale:3,density:.automatic)!
let denseDensity=DeskViewport(pointsW:402,pointsH:874,scale:3,density:.p125)!
check(autoDensity.monitor == [1206,2622,200] && denseDensity.monitor == [1206,2622,125],"density changes logical workspace not the physical frame")
check(denseDensity.width>autoDensity.width && denseDensity.height>=autoDensity.height,"compact DPI increases visible workspace")
check(DeskViewport(pointsW:874,pointsH:402,scale:3,density:.p150)?.monitor == [2622,1206,150],"rotation keeps selected DPI")
check((DeskPreference(displayDensity:.p125).filling(.standard).displayDensity == .p125),"per-device density override persists")
let phone=DeskViewport(pointsW:402,pointsH:804,scale:3)!
let rotatedPhone=DeskViewport(pointsW:804,pointsH:381,scale:3)!
for v in [phone,rotatedPhone] {
    let mode=fresh.mode(viewport:v,allowDisplayMatch:false)
    let cap=mode["fit"] as! [String:Any]
    let w=cap["width"] as! Int,h=cap["height"] as! Int,rate=mode["rate"] as! Int
    check(h>=min(v.widthPX,v.heightPX) && h<2160 && w*h<=3840*2160,"iPhone Retina budget covers short axis without forcing 4K")
    check(rate>3 && rate<=8 && mode["fps"] as? Int==30 && cap["follow_source"] as? Bool==true && mode["monitor"]==nil,"adaptive uses bounded bitrate and orientation-aware fit without changing host resolution")
}
let pad=DeskViewport(pointsW:1180,pointsH:820,scale:2)!
let big=fresh.mode(viewport:pad,allowDisplayMatch:false)
let padCap=big["fit"] as! [String:Any]
check((padCap["height"] as! Int)>=1640 && (padCap["width"] as! Int)*(padCap["height"] as! Int)<=3840*2160,"iPad budget follows high-density viewport within host encoder limits")
check((big["rate"] as! Int)<=8,"iPad adaptive bitrate capped at 8 Mbps")
check(DeskAdaptiveVideoBudget.rate(width:1920,height:1080)==4,"1080p adaptive bitrate 4 Mbps")
for value in 1...100 { check(DeskBitrate.rate(at:DeskBitrate.position(value))==value,"bitrate slider integer \(value)") }
check(DeskBitrate.rate(at:500)==10 && DeskBitrate.rate(at:800)==30,"piecewise bitrate intervals")
check(DeskPreference(quality:.adaptive,bitrate:.m4).mode(viewport:pad,allowDisplayMatch:false)["rate"] as? Int==4,"manual bitrate independent of resolution")
check(DeskPreference(bitrate:.automatic).filling(DeskPreference(bitrate:.m6)).bitrate == .automatic,"explicit automatic bitrate overrides inherited manual limit")
let manual=DeskPreference(quality:.adaptive,resolution:.p768).mode(viewport:phone,allowDisplayMatch:false)
check((manual["fit"] as! [String:Any])["height"] as? Int==768 && manual["size"] as? Int==3,"explicit transmission resolution overrides adaptive native cap")
let launchAdaptive=object(DeskOpenRequest.desktop(target:"peer",kind:.desktop,profile:fresh,viewport:phone,app:appID)!)
let adaptiveWire=launchAdaptive[3] as! [String:Any]
check((adaptiveWire["fit"] as! [String:Any])["height"] as? Int ?? 0>=1206 && adaptiveWire["viewport"] != nil,"real single-app opening wire includes Retina budget and physical viewport")

check(fresh.matchDisplay==false,"ordinary mobile desktop defaults to keeping host resolution")
let defaultMonitor=fresh.mode(viewport:phone,allowDisplayMatch:true)["monitor"] as? [Int]
check(defaultMonitor==nil,"default does not change the remote physical monitor")
var explicitMatch=fresh;explicitMatch.matchDisplay=true
check(explicitMatch.mode(viewport:phone,allowDisplayMatch:true)["monitor"] as? [Int] == phone.monitor,"explicit match still sends physical monitor and DPI")
var noMatch=fresh
noMatch.matchDisplay=false;noMatch.coverCanvas=true
let coverBudget=noMatch.mode(viewport:phone,allowDisplayMatch:true)
let coverFit=coverBudget["fit"] as! [String:Any]
check((coverFit["height"] as! Int)==1800 && (coverFit["width"] as! Int)==3200 && (coverBudget["rate"] as! Int)<=8,"portrait desktop cover reserves detail but does not force 4K")
check((coverBudget["monitor"] as? [Int])==nil,"cover detail budget alone never modifies the remote monitor")
let horizontalCover=noMatch.mode(viewport:rotatedPhone,allowDisplayMatch:true)
check((horizontalCover["fit"] as! [String:Any])["height"] as? Int==1800,"normal phone rotation uses a stable orientation-following desktop cap")

var frameState=DeskSession(target:"fixture",name:"fixture",preferencesKey:"fixture",kind:.desktop)
let gen1=DeskVideoInfo("video 1 1204 2334 1204 2334")!
let gen2=DeskVideoInfo("video 2 1204 2334 1204 2334")!
check(frameState.acceptVideo(gen1),"first genuine header accepted")
frameState.presented=1
check(!frameState.acceptVideo(gen1) && frameState.presented==1,"duplicate video header cannot re-enter loading")
check(frameState.acceptVideo(gen2) && frameState.presented==nil,"a genuine new stream waits for a new drawable")
frameState.video=nil
check(!frameState.acceptVideo(gen1) && !frameState.acceptVideo(gen2),"late header after parking cannot revive discarded content")

// Android receiver is a separate advertised role, not an implicit elevation of all phones.
let androidRows=DeskWire.parse([DeskPeer].self,#"[{"id":"phone","name":"测试手机","role":"android-host","online":true},{"id":"old","name":"旧手机","role":"android","online":true,"controllerOnly":false},{"id":"no","name":"禁用共享","role":"android-host","online":true,"controllerOnly":true}]"#)!
check(androidRows[0].isAndroidHost && !androidRows[0].isController && DeskToolKind.allCases.allSatisfy{!androidRows[0].allows($0)},"Android host is screen-only; no files/terminal/tunnels")
check(androidRows[1].isController && androidRows[2].isController && !androidRows[2].isAndroidHost,"explicit role required; old mobile cannot be a host")
let androidOpen=object(DeskOpenRequest.desktop(target:"phone",kind:.desktop,profile:newDefaults,viewport:q,androidHost:true)!)
let controlOpen=object(DeskOpenRequest.desktop(target:"partnerNo",kind:.assist,profile:newDefaults,viewport:q,androidMode:.control)!)
let desktopOpen=object(DeskOpenRequest.desktop(target:"desktop",kind:.desktop,profile:newDefaults,viewport:q)!)
check((androidOpen[3] as? [String:Any])?["android_access"] as? String=="view" && (androidOpen[3] as? [String:Any])?["monitor"]==nil,"Android defaults view and never asks to change phone resolution")
check((controlOpen[3] as? [String:Any])?["android_access"] as? String=="control","unrostered Assist number carries explicit Android mode")
check((desktopOpen[3] as? [String:Any])?["android_access"]==nil && (desktopOpen[3] as? [String:Any])?["monitor"] != nil,"ordinary PC opening wire unchanged")
check(DeskOpenRequest.desktop(target:"phone",kind:.desktop,profile:newDefaults,viewport:q,app:appID,androidHost:true)==nil,"Android window launching not exposed")
let androidTap=#"{"Button":[0,true,{"seq":1,"x":6400,"y":3200}]}"#
var ac=DeskAndroidSessionAccess(.control)
check(ac.input(androidTap)==nil && ac.input(#""Release""#)==nil,"request alone cannot send input including release")
ac.receive("control");check(!ac.allowsInput,"premature status cannot arm input")
ac.handshake("view");check(!ac.allowsInput && ac.requested == .view && !ac.isPending,"host explicitly narrowed initial grant to view")
ac.request(.control);check(ac.isPending && ac.input(androidTap)==nil,"upgrade waits for host confirmation")
ac.receive("control");check(ac.input(androidTap)==androidTap && ac.allowsInput,"touch forwarded only with locally requested and host-granted control")
check(ac.input(#"{"AppText":"你好🌍"}"#) == #"{"AndroidText":"你好🌍"}"#,"confirmed IME text mapped without loss")
check(ac.input(#"{"Key":[8,true]}"#) != nil && ac.input(#"{"Key":[91,true]}"#)==nil && ac.input(#"{"Clipboard":"secret"}"#)==nil,"edit key allowed, PC shortcuts and clipboard unsupported")
ac.request(.view);ac.receive("control");ac.handshake("control")
check(!ac.allowsInput && ac.input(#"{"AppText":"stale"}"#)==nil,"late grant and repeated Screens cannot undo downgrade")
ac.request(.control);ac.receive("unexpected")
check(!ac.allowsInput && !ac.isPending,"unknown access value fails to view")

check(DeskHardwareName.displayName("iPhone18,3",family:"iPhone")=="iPhone 17","physical iPhone 17 identifier")
check(DeskHardwareName.displayName("iPad13,16",family:"iPad")=="iPad Air 5","physical iPad Air 5 identifier")
check(DeskHardwareName.displayName("iPad99,1",family:"iPad")=="iPad (iPad99,1)","unknown model uses hardware identifier")
check(DeskHardwareName.displayName("iPhone18,3",family:"iPad")=="iPad","malformed family cannot override local form")

let retryStart=Date(timeIntervalSince1970:1000)
check(DeskReconnectWindow.deadline(now:retryStart.addingTimeInterval(20),backgrounded:retryStart)==retryStart.addingTimeInterval(30),"late expiry callback keeps original 30 second deadline")
check(DeskReconnectWindow.expired(now:retryStart.addingTimeInterval(30),backgrounded:retryStart),"long background never resumes stale session")
check(!DeskReconnectWindow.expired(now:retryStart.addingTimeInterval(29),backgrounded:retryStart),"brief background keeps session")
check(DeskReconnectWindow.deadline(now:retryStart,backgrounded:nil)==retryStart.addingTimeInterval(30),"network and update use 30 second reconnect window")
check(!DeskReconnectWindow.suppressNotice(now:retryStart.addingTimeInterval(299),backgrounded:retryStart),"recent disconnect may notify")
check(DeskReconnectWindow.suppressNotice(now:retryStart.addingTimeInterval(300),backgrounded:retryStart),"five minute old background disconnect silently returns")
check(DeskReconnectWindow.suppressNotice(now:retryStart.addingTimeInterval(300),backgrounded:nil,posted:retryStart),"expired queued notice suppressed")
check(!DeskReconnectWindow.suppressNotice(now:retryStart.addingTimeInterval(600),backgrounded:nil),"fresh foreground errors remain visible")
var richer=DeskPreference(coverCanvas:true,keyboard:.computer,floatingKeyboard:true,privacyScreen:true,lockAfter:true)
let inherited=DeskPreference(direct:false).filling(richer).filling(.standard)
check(inherited.direct == false && inherited.coverCanvas == true && inherited.keyboard == .computer && inherited.floatingKeyboard == true,"device actual setting overrides default and inherits new defaults")
check(inherited.privacyScreen == true && inherited.lockAfter == true,"explicit privacy and lock settings inherit")
check(DeskPreference().filling(.standard).avoidDisplayObstructions == true && DeskPreference(avoidDisplayObstructions:false).filling(.standard).avoidDisplayObstructions == false,"safe area defaults on and explicit off survives inheritance")
check(DeskPreference().filling(.standard).performanceHUD == false && DeskPreference(performanceHUD:true).filling(.standard).performanceHUD == true,"HUD defaults off and explicit override survives inheritance")
check(DeskPreference(performanceHUD:false).filling(DeskPreference(performanceHUD:true)).performanceHUD == false,"explicit HUD off overrides enabled defaults")
check(DeskPreference().filling(.standard).effectiveNativeGPU == .autoIntel,"GPU defaults to Intel-only automatic selection")
check(DeskPreference(nativeGPU:true).filling(.standard).effectiveNativeGPU == .experimental,"legacy GPU opt-in preserved")
check(DeskPreference(nativeGPUPolicy:.compatible).filling(DeskPreference(nativeGPUPolicy:.experimental)).effectiveNativeGPU == .compatible,"explicit compatible GPU policy overrides experimental")
check(DeskPreference().mode["native_gpu"] as? Bool == false && DeskPreference().mode["native_gpu_policy"] as? String == "auto_intel","old host stays compatible with auto policy")
check(DeskPreference().mode["independent_cursor"] as? Bool == true && DeskPreference().mode["target_cursor"] as? Bool == false,"native Mac cursor shape delivery is preferred")
check(DeskPreference(rawCursor:true).mode["target_cursor"] as? Bool == true && DeskPreference().filling(DeskPreference(rawCursor:true)).rawCursor == true,"raw cursor explicitly overrides smart cursor and persists")
check(DeskPreference(nativeGPUPolicy:.experimental).mode["native_gpu"] as? Bool == true,"deliberate experimental opt-in reaches old host")
check(DeskPreference.standard.privacyScreen == false && DeskPreference.standard.lockAfter == false,"security defaults remain opt-in")
richer=DeskPreference()
check(richer.filling(.standard).keyboard == .system && richer.filling(.standard).coverCanvas == false,"reset restores factory default layout and keyboard")

let nativeModes = DeskWire.parse(DeskDisplayOptions.self,#"{"index":42,"current":[1920,1080,125],"modes":[[1920,1080,100],[1920,1080,125],[2560,1440,200],[0,1080,100],[1920]]}"#)!
precondition(nativeModes.index == 42 && nativeModes.validModes.count == 3 && nativeModes.current == [1920,1080,125])
print("PASS native display modes retain per-output resolution and scale; discard invalid options")
