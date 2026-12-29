import Foundation
import CoreGraphics

/// Public mobile-controller wire values. Keep UIKit and captured frame data out of the state model.
enum DeskWire {
    static func json(_ value: Any) -> String? {
        guard JSONSerialization.isValidJSONObject(value),
              let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]),
              let string = String(data: data, encoding: .utf8) else { return nil }
        return string
    }

    static func parse<T: Decodable>(_ type: T.Type, _ text: String) -> T? {
        try? JSONDecoder().decode(type, from: Data(text.utf8))
    }

    static func authURL(_ string: String) -> URL? {
        guard let parts = URLComponents(string: string), parts.scheme == "https",
              parts.host?.lowercased() == "gdeskapi.gblg.fun", parts.user == nil,
              parts.password == nil, parts.port == nil || parts.port == 443,
              parts.path.hasPrefix("/auth/start/"), parts.path.count > "/auth/start/".count else { return nil }
        return parts.url
    }
}

/// One deadline per interruption, measured from the first background/network
/// transition rather than from a delayed callback after iOS suspension.
enum DeskReconnectWindow {
    static let seconds:TimeInterval = 30
    static func deadline(now:Date,backgrounded:Date?)->Date {
        min(now,backgrounded ?? now).addingTimeInterval(seconds)
    }
    static func expired(now:Date,backgrounded:Date?)->Bool {
        backgrounded.map{now >= $0.addingTimeInterval(seconds)} ?? false
    }
    static let noticeLifetime:TimeInterval = 300
    static func suppressNotice(now:Date,backgrounded:Date?,posted:Date?=nil)->Bool {
        [backgrounded,posted].compactMap{$0}.contains{now.timeIntervalSince($0)>=noticeLifetime}
    }
}

struct DeskAccount: Decodable, Equatable {
    var user: UInt64?
    var providers: [String]
}
struct DeskFeaturePermissions:Decodable,Hashable {
    let files:Bool?,terminal:Bool?,tcp:Bool?
    func allows(_ kind:DeskToolKind)->Bool{switch kind{
    case .files:files ?? true;case .terminal:terminal ?? true;case .ports:tcp ?? true;case .benchmark:true
    }}
}
/// Apple exposes the hardware product identifier, not a guaranteed
/// marketing name. Known identifiers get a compact friendly model name;
/// future/unknown identifiers remain distinguishable rather than guessed.
enum DeskHardwareName {
    static func displayName(_ identifier:String,family:String)->String{
        let names:[String:String] = [
            "iPhone18,3":"iPhone 17", "iPhone18,1":"iPhone 17 Pro", "iPhone18,2":"iPhone 17 Pro Max",
            "iPhone17,1":"iPhone 16 Pro", "iPhone17,2":"iPhone 16 Pro Max",
            "iPhone17,3":"iPhone 16", "iPhone17,4":"iPhone 16 Plus",
            "iPhone16,1":"iPhone 15 Pro", "iPhone16,2":"iPhone 15 Pro Max",
            "iPhone15,4":"iPhone 15", "iPhone15,5":"iPhone 15 Plus",
            "iPad13,16":"iPad Air 5", "iPad13,17":"iPad Air 5",
            "iPad14,8":"iPad Air 11 (M2)", "iPad14,9":"iPad Air 11 (M2)",
            "iPad14,10":"iPad Air 13 (M2)", "iPad14,11":"iPad Air 13 (M2)",
            "iPad14,1":"iPad mini 6", "iPad14,2":"iPad mini 6",
            "iPad15,7":"iPad (A16)", "iPad15,8":"iPad (A16)"
        ]
        if let name=names[identifier],name.hasPrefix(family){return name}
        guard identifier.hasPrefix(family),identifier.utf8.count<=24,
              identifier.utf8.allSatisfy({($0>=48 && $0<=57)||($0>=65 && $0<=90)||($0>=97 && $0<=122)||$0==44}) else{return family}
        return family+" ("+identifier+")"
    }
}
struct DeskDesktopPresence: Decodable, Hashable {
    let sid: String
    let local: Bool
    var caption: String { local ? "本机已连接" : "其他设备已连接" }
}
struct DeskPeer: Decodable, Identifiable, Hashable {
    let id: String
    let name: String
    let online: Bool
    let machine: String?
    let role: String?
    let number: String?
    let app_version: String?
    let form_factor: String?
    let last_seen: Int64?
    let last_ip:String?
    let permissions:DeskFeaturePermissions?
    let controllerOnly: Bool?
    let desktop_session: DeskDesktopPresence?
    var isAndroidHost:Bool { role == "android-host" && controllerOnly != true }
    var isWindowsHost:Bool { !isController && ["svc","host","windows"].contains(role ?? "") }
    var isController:Bool {
        if ["ios","android","mobile"].contains(role ?? ""){return true}
        return controllerOnly ?? ["ctrl","win","ui"].contains(role ?? "")
    }
    var roleTitle:String{isAndroidHost ? "Android 屏幕共享":role=="svc" ? "后台服务":isController ? "主控客户端":"被控客户端"}
    var title:String{name.components(separatedBy:"|").first?.trimmingCharacters(in:.whitespacesAndNewlines).nonEmpty ?? "未命名设备"}
    func allows(_ kind:DeskToolKind)->Bool{!isAndroidHost && !isController && (permissions?.allows(kind) ?? true)}
}
struct DeskDevice: Identifiable, Hashable {
    let id: String
    let peers: [DeskPeer]
    let local: Bool
    var online: Bool { peers.contains(where: \.online) }
    var controlledPeer: DeskPeer? { peers.first { $0.online && $0.desktop_session != nil } }
    var host: DeskPeer? {
        peers.filter { !$0.isController && $0.online }.sorted {
            if ($0.role == "svc") != ($1.role == "svc") { return $0.role == "svc" }
            return $0.id < $1.id
        }.first
    }
    var representative: DeskPeer { host ?? peers.first(where: \.online) ?? peers[0] }
    var name: String { representative.name.components(separatedBy: "|").first?.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty ?? "未命名设备" }
    var hardwareForm:String {
        if let form=peers.compactMap(\.form_factor).first, !form.isEmpty{return form}
        let s=(name+" "+(representative.role ?? "")).lowercased()
        if s.contains("ipad"){return "ipad"}
        if s.contains("iphone"){return "iphone"}
        if s.contains("macbook"){return "macbook"}
        if s.contains("macmini") || s.contains("mac mini"){return "macmini"}
        if s.contains("android"){return s.contains("tablet") ? "android_tablet":"android_phone"}
        if s.contains("laptop") || s.contains("notebook"){return "win_laptop"}
        if s.contains("mac"){return "mac_desktop"}
        if peers.contains(where:{["svc","win","ctrl","host","ui"].contains($0.role ?? "")}){return "win_desktop"}
        if local{return "ios_unknown"}
        return "unknown"
    }
    var iconPlatform:String {
        if hardwareForm.hasPrefix("win_"){return "windows"}
        if hardwareForm.hasPrefix("android_"){return "android"}
        if hardwareForm.hasPrefix("mac") || ["iphone","ipad","ios_unknown"].contains(hardwareForm){return "apple"}
        return "unknown"
    }
    var deviceIconIndex:Int? {
        ["macbook","macmini","mac_desktop","win_laptop","win_desktop","iphone","ipad","android_phone","android_tablet"].firstIndex(of:hardwareForm)
    }
    var systemIcon: String {switch hardwareForm {
        case "ipad":return "ipad"
        case "iphone":return "iphone"
        case "android_tablet":return "rectangle.landscape"
        case "android_phone":return "rectangle.portrait"
        case "macbook","win_laptop":return "laptopcomputer"
        case "macmini":return "macmini"
        case "mac_desktop","win_desktop":return "desktopcomputer"
        case "ios_unknown":return "iphone.and.ipad"
        default:return "display"
    }}
    static func group(_ peers: [DeskPeer], localID: String) -> [DeskDevice] {
        let groups = Dictionary(grouping: peers) { $0.machine?.nonEmpty ?? $0.id }
        return groups.map { key, members in
            DeskDevice(id: key, peers: members.sorted { $0.id < $1.id }, local: members.contains { $0.id == localID })
        }.sorted {
            let a=$0.host != nil,b=$1.host != nil
            if a != b{return a}
            let aHost=$0.peers.contains{!$0.isController},bHost=$1.peers.contains{!$0.isController}
            if aHost != bHost{return aHost}
            let n = $0.name.localizedStandardCompare($1.name)
            return n == .orderedSame ? $0.id < $1.id : n == .orderedAscending
        }
    }
}
extension String { var nonEmpty: String? { isEmpty ? nil : self } }

enum DeskQuality: String, Codable, CaseIterable, Identifiable {
    case adaptive, saver, standard, sharp, smooth, ultra
    var id: Self { self }
    var title: String { switch self {
    case .adaptive: "清晰自适应 · 30 FPS"; case .saver: "流畅 · 540p / 24"; case .standard: "标准 · 720p / 30"; case .sharp: "高清 · 1080p / 30"
    case .smooth: "高帧率 · 1080p / 60"; case .ultra: "超清 · 1440p / 30" } }
    var parameters: (Int, Int, Int, Int, Int) { switch self {
    case .adaptive: (5,30,6,1920,1080); case .saver: (1,24,2,960,540); case .standard: (2,30,3,1280,720); case .sharp: (5,30,6,1920,1080)
    case .smooth: (5,60,12,1920,1080); case .ultra: (8,30,16,2560,1440) } }
}
struct DeskBitrate: Codable, Equatable, Identifiable {
    let rawValue:Int
    init(_ value:Int){rawValue=min(100,max(0,value))}
    init(from decoder:Decoder)throws{self.init(try decoder.singleValueContainer().decode(Int.self))}
    func encode(to encoder:Encoder)throws{var c=encoder.singleValueContainer();try c.encode(rawValue)}
    static let automatic=Self(0),m4=Self(4),m6=Self(6)
    var id:Int{rawValue}
    var title:String{self == .automatic ? "自动" : "\(rawValue) Mbps"}
    func limit(_ recommended:Int)->Int {self == .automatic ? recommended : rawValue}
    static func rate(at position:Double)->Int{
        let p=min(1000,max(0,position))
        if p<=500{return 1+Int((p*9/500).rounded())}
        if p<=800{return 10+Int(((p-500)*20/300).rounded())}
        return 30+Int(((p-800)*70/200).rounded())
    }
    static func position(_ rate:Int)->Double{
        let r=Double(min(100,max(1,rate)))
        if r<=10{return ((r-1)*500/9).rounded()}
        if r<=30{return (500+(r-10)*300/20).rounded()}
        return (800+(r-30)*200/70).rounded()
    }
}
enum DeskNativeGPUPolicy: String, Codable, CaseIterable, Identifiable {
    case autoIntel = "auto_intel", compatible, experimental
    var id: Self { self }
    var title: String { switch self {
    case .autoIntel: "自动（Intel）"; case .compatible: "兼容"; case .experimental: "实验"
    }}
}
enum DeskRoute: String, Codable, CaseIterable, Identifiable {
    case auto, direct, udp, ws
    var id: Self { self }
    var title: String { switch self { case .auto: "自动"; case .direct: "LAN/P2P"; case .udp: "UDP Relay"; case .ws: "WebSocket Relay" } }
}
/// Encoder preset and system display mode are independent, as on Android/desktop.
enum DeskResolution:String,Codable,CaseIterable,Identifiable {
    case quality, p768, p1080, p1440, p2160
    var id:Self{self}
    var title:String{switch self {
    case .quality:"跟随画质"; case .p768:"768p"; case .p1080:"1080p"
    case .p1440:"2K（1440p）"; case .p2160:"4K（2160p）"
    }}
    var parameters:(Int,Int,Int)?{switch self {
    case .quality:nil; case .p768:(3,1360,768); case .p1080:(5,1920,1080)
    case .p1440:(8,2560,1440); case .p2160:(11,3840,2160)
    }}
}
enum DeskColor:String,Codable,CaseIterable,Identifiable {
    case trueColor="True", high="High", indexed="Indexed", gray="Gray"
    var id:Self{self}
    var title:String{switch self{case .trueColor:"真彩";case .high:"高彩";case .indexed:"256 色";case .gray:"黑白"}}
}
enum DeskKeyboardPreference:String,Codable,CaseIterable,Identifiable{
    case system,computer,external
    var id:String{rawValue}
    var title:String{switch self{case .system:"系统输入法";case .computer:"电脑键盘";case .external:"外接键盘直通"}}
}
enum DeskDisplayDensity:Int,Codable,CaseIterable,Identifiable {
    case automatic=0,p100=100,p125=125,p150=150,p175=175,p200=200,p250=250,p300=300
    var id:Self{self}
    var title:String{self == .automatic ? "自动（适合本机）":"\(rawValue)%"}
    // PC desktops cannot reliably scale below 100%. Auto caps a phone's
    // 3x backing factor at 2x to leave a usable logical workspace.
    func dpi(scale:Double)->Int{
        self == .automatic ? min(320,max(160,Int((scale*160).rounded()))) : (rawValue*160+50)/100
    }
}
struct DeskPreference: Codable, Equatable {
    var quality: DeskQuality?
    var route: DeskRoute?
    var audio: Bool?
    var audioBoth: Bool?
    var direct: Bool?
    var clipboard: Bool?
    var viewOnly: Bool?
    var resolution:DeskResolution?
    var matchDisplay:Bool?
    var displayDensity:DeskDisplayDensity?
    var color:DeskColor?
    var coverCanvas:Bool?
    var avoidDisplayObstructions:Bool?
    var keyboard:DeskKeyboardPreference?
    var floatingKeyboard:Bool?
    var privacyScreen:Bool?
    var lockAfter:Bool?
    var performanceHUD:Bool?
    var bitrate:DeskBitrate?
    var pixelExact:Bool?
    var nativeGPU:Bool?
    var nativeGPUPolicy:DeskNativeGPUPolicy?
    var rawCursor:Bool?
    var effectiveNativeGPU:DeskNativeGPUPolicy {nativeGPUPolicy ?? (nativeGPU == true ? .experimental : .autoIntel)}
    // Missing new fields in older persisted profiles decode as nil: inherit, don't pin them.
    static let standard = Self(quality: .adaptive, route: .auto, audio: true, audioBoth: false, direct: true, clipboard: true, viewOnly: false,
        resolution:.quality,matchDisplay:false,displayDensity:.automatic,color:.trueColor,coverCanvas:false,avoidDisplayObstructions:true,keyboard:.system,
        floatingKeyboard:false,privacyScreen:false,lockAfter:false,performanceHUD:false,bitrate:.automatic,pixelExact:false,nativeGPU:false,nativeGPUPolicy:.autoIntel,rawCursor:false)
    func filling(_ base: Self) -> Self {
        Self(quality: quality ?? base.quality, route: route ?? base.route, audio: audio ?? base.audio, audioBoth: audioBoth ?? base.audioBoth,
             direct: direct ?? base.direct, clipboard: clipboard ?? base.clipboard, viewOnly: viewOnly ?? base.viewOnly,
             resolution:resolution ?? base.resolution,matchDisplay:matchDisplay ?? base.matchDisplay,displayDensity:displayDensity ?? base.displayDensity,color:color ?? base.color,
             coverCanvas:coverCanvas ?? base.coverCanvas,avoidDisplayObstructions:avoidDisplayObstructions ?? base.avoidDisplayObstructions,keyboard:keyboard ?? base.keyboard,
             floatingKeyboard:floatingKeyboard ?? base.floatingKeyboard,privacyScreen:privacyScreen ?? base.privacyScreen,
             lockAfter:lockAfter ?? base.lockAfter,performanceHUD:performanceHUD ?? base.performanceHUD,bitrate:bitrate ?? base.bitrate,pixelExact:pixelExact ?? base.pixelExact,nativeGPU:nativeGPU ?? base.nativeGPU,
             nativeGPUPolicy:nativeGPUPolicy ?? (nativeGPU == true ? .experimental : nil) ?? base.nativeGPUPolicy,rawCursor:rawCursor ?? base.rawCursor)
    }
    var mode:[String:Any]{mode(viewport:nil,allowDisplayMatch:false)}
    func mode(viewport:DeskViewport?,allowDisplayMatch:Bool)->[String:Any] {
        let selectedQuality = quality ?? .adaptive
        let (size,fps,fixedRate,w,h)=selectedQuality.parameters
        let explicitResolution=(resolution ?? .quality).parameters
        let (index,width,height)=explicitResolution ?? (selectedQuality == .adaptive ? DeskAdaptiveVideoBudget.fit(viewport,coverDesktop:allowDisplayMatch && coverCanvas==true): (size,w,h))
        // A larger manual resolution must not silently inherit the adaptive
        // 1080p fallback bitrate. Fixed quality presets stay exactly as chosen.
        let recommended = selectedQuality == .adaptive ? DeskAdaptiveVideoBudget.rate(width:width,height:height) : fixedRate
        let rate = (bitrate ?? .automatic).limit(recommended)
        var settings:[String:Any]=["size":index,"fps":fps,"rate":rate,"hevc":false,
            "fit":["width":width,"height":height,"follow_source":true] as [String:Any],"cursor_updates":true,"relative_input":false,"independent_cursor":true,"target_cursor":rawCursor == true,"native_gpu":effectiveNativeGPU == .experimental,"native_gpu_policy":effectiveNativeGPU.rawValue]
        if allowDisplayMatch,matchDisplay==true,let viewport {settings["monitor"]=viewport.monitor}
        return settings
    }
}
/// A Retina-aware default on the controller only. The existing host Fit
/// uses the short edge and follows source orientation, and additionally
/// caps single-app capture to the actual supplied physical viewport.
enum DeskAdaptiveVideoBudget {
    private static let maxPixels = 3840 * 2160
    // Matches the existing host's indexed presets; old hosts may ignore Fit.
    private static let presets = [(640,360),(960,540),(1280,720),(1360,768),(1600,900),
        (1920,1080),(2048,1152),(2304,1296),(2560,1440),(2880,1620),(3200,1800),(3840,2160)]
    static func fit(_ viewport:DeskViewport?,coverDesktop:Bool=false) -> (Int,Int,Int) {
        guard let v=viewport else{return (5,1920,1080)}
        let nativeShort=min(v.widthPX,v.heightPX), nativeLong=max(v.widthPX,v.heightPX)
        // Small headroom plus stable 120-pixel buckets accommodates the
        // different safe-area insets in portrait and landscape without
        // defaulting every Retina phone to a 4K encoder.
        let nativeCap=min(2160,max(540,((nativeShort*105+11999)/12000)*120))
        // Full desktop defaults to proportional cover. A portrait phone
        // may crop an ordinary 16:9 desktop to its tall canvas; reserve
        // moderate extra short-edge detail rather than stretching 720p.
        // Never force a 4K default just because a phone is Retina.
        let coverCap=coverDesktop ? min(1800,((nativeLong*3/4+119)/120)*120):0
        let short=max(nativeCap,coverCap)
        let typicalLandscape=coverDesktop ? (short*16+8)/9:0
        let long=(min(4096,max(short,nativeLong,typicalLandscape),maxPixels/short)/4)*4
        let index=presets.lastIndex(where:{$0.0<=long && $0.1<=short}) ?? 0
        return (index,long,short)
    }
    static func rate(width:Int,height:Int)->Int{
        // Mobile Retina targets need detail, not a linear pixel-area bitrate.
        // Approximately 4 Mbps at 1080p, 6 Mbps at 1440p and at most 8 Mbps.
        min(8,max(3,Int(ceil(4 * sqrt(Double(width*height) / Double(1920*1080))))))
    }
}
struct DeskPreferences: Codable, Equatable {
    var defaults = DeskPreference()
    var overrides = [String: DeskPreference]()
    func effective(_ id: String?) -> DeskPreference {
        (id.flatMap { overrides[$0] } ?? .init()).filling(defaults).filling(.standard)
    }
}

// Rust Viewport uses a 160-based logical density, NOT the iOS marketing PPI. Match the
// protocol's ratio and clamp rules; UIKit points retain their meaning on Retina displays.
struct DeskViewport: Equatable {
    let width, height, widthPX, heightPX, densityDPI: Int
    init?(pointsW: Double, pointsH: Double, scale: Double, density:DeskDisplayDensity?=nil) {
        guard pointsW.isFinite, pointsH.isFinite, scale.isFinite, (0.45...6).contains(scale),
              pointsW > 0, pointsH > 0, pointsW * scale <= 8192, pointsH * scale <= 8192 else { return nil }
        let w = Int((pointsW*scale).rounded()), h = Int((pointsH*scale).rounded()), dpi = density?.dpi(scale:scale) ?? Int((scale*160).rounded())
        guard w >= 160, h >= 120 else { return nil }
        widthPX=w; heightPX=h; densityDPI=dpi
        width=min(2048,max(160,(w*160+dpi/2)/dpi)); height=min(2048,max(120,(h*160+dpi/2)/dpi))
    }
    /// Host monitor matching uses percent, unlike app_window::Viewport's 160-based density.
    var monitor:[Int]{[widthPX,heightPX,Int((Double(densityDPI)*100/160).rounded())]}
    var dictionary: [String:Int] { ["width":width,"height":height,"width_px":widthPX,"height_px":heightPX,"density_dpi":densityDPI] }
}
struct DeskWindow: Decodable, Identifiable, Hashable {
    let id: UInt64
    let pid: UInt32
    let title: String
    let width, height: UInt32
    var key: String { "\(pid):\(id)" }
    var selection: [String: Any] { ["id":id,"pid":pid] }
}
struct DeskArt: Decodable { let id: UInt64; let pid: UInt32; let icon_png, preview_png: String?; var key: String { "\(pid):\(id)" } }
struct DeskPicker: Decodable { let Windows: [DeskWindow]?; let Art: [DeskArt]?; let Catalog:[DeskCatalogEntry]? }
struct DeskDisplay: Decodable, Identifiable, Equatable {
    var id: UInt32; var title: String
    init(from decoder: Decoder) throws { var c = try decoder.unkeyedContainer(); id = try c.decode(UInt32.self); title = try c.decode(String.self) }
}
struct DeskDisplayOptions: Decodable, Equatable {
    var index:UInt32
    var current:[Int]?
    var initial:[Int]?
    var modes:[[Int]]
    var message:String?
    var validModes:[[Int]] {modes.filter{$0.count==3 && $0[0]>=320 && $0[1]>=240 && $0[2]>0}}
}
struct DeskScreenInfo: Decodable {
    var screens: [DeskDisplay]
    var display_options:Bool?
    var android_host:Bool?
    var android_access:String?
    var mac, hot_switch, desktop_text_input, clip_files, clipboard_bulk, privacy_screen_supported, privacy_screen_allowed, lock_on_disconnect_supported, audio_playback: Bool?
}
struct DeskAppInfo: Decodable {
    var epoch: UInt64?
    var title: String
    var interactive: Bool
    var hot_switch, text_input, viewport_updates, focus_recovery, virtual_display, catalog_switch, live_mode, audio_playback: Bool?
}
enum DeskRemoteCursor: String, Equatable {
    case arrow="Default", hidden="Hidden", hand="PointingHand", text="Text", wait="Wait", crosshair="Crosshair", progress="Progress", help="Help", forbidden="NotAllowed", move="Move", vertical="ResizeVertical", horizontal="ResizeHorizontal", nwse="ResizeNwSe", nesw="ResizeNeSw"
    var symbol:String? {switch self {
        case .arrow,.hidden,.text,.crosshair:return nil
        case .hand:return "hand.point.up.left.fill"
        case .wait,.progress:return "clock.fill"
        case .help:return "questionmark.circle.fill"
        case .forbidden:return "nosign"
        case .move:return "arrow.up.and.down.and.arrow.left.and.right"
        case .vertical:return "arrow.up.and.down"
        case .horizontal:return "arrow.left.and.right"
        case .nwse:return "arrow.up.left.and.arrow.down.right"
        case .nesw:return "arrow.up.right.and.arrow.down.left"
    }}
}

struct DeskVideoInfo: Equatable {
    let gen: UInt64, epoch: UInt64
    let codedW, codedH, width, height: Int
    let viewportW, viewportH, dpi: Int?
    init?(_ event: String) {
        let p = event.split(separator:" ")
        guard p.count >= 4, p[0] == "video", let gen = UInt64(p[1]), let w = Int(p[2]), let h = Int(p[3]),
              (1...16384).contains(w), (1...16384).contains(h) else { return nil }
        self.gen=gen; self.codedW=w; self.codedH=h
        let dw = p.count >= 6 ? Int(p[4]) ?? w : w, dh = p.count >= 6 ? Int(p[5]) ?? h : h
        width = max(1,min(16384,dw)); height=max(1,min(16384,dh))
        epoch=p.count >= 7 ? UInt64(p[6]) ?? 0 : 0
        viewportW=p.count >= 11 ? Int(p[8]) : nil; viewportH=p.count >= 11 ? Int(p[9]) : nil; dpi=p.count >= 11 ? Int(p[10]) : nil
    }
    func fits(_ viewport: DeskViewport?) -> Bool {
        guard let w=viewportW, let h=viewportH, let d=dpi, w>0,h>0,d>0 else {return true}
        return viewport?.widthPX == w && viewport?.heightPX == h && viewport?.densityDPI == d
    }
}
enum DeskToolKind:String,Identifiable,CaseIterable {
    case files="Files", terminal="Terminal", ports="Tcp", benchmark="Benchmark"
    var id:Self{self}
    var title:String{switch self{case .files:"文件管理";case .terminal:"终端";case .ports:"端口映射";case .benchmark:"上传测速"}}
    var icon:String{switch self{case .files:"folder";case .terminal:"terminal";case .ports:"point.3.connected.trianglepath.dotted";case .benchmark:"speedometer"}}
}
/// Paths never travel in a shortcut; the host validates an opaque catalog id on launch.
struct DeskCatalogEntry:Codable,Hashable,Identifiable {
    let id:String
    let name:String
    let icon_png:String?
    static func validID(_ id:String)->Bool{id.utf8.count==64 && id.utf8.allSatisfy{(48...57).contains($0)||(97...102).contains($0)}}
    var normalized:Self?{
        guard Self.validID(id) else{return nil}
        let title=String(name.unicodeScalars.filter{!CharacterSet.controlCharacters.contains($0) && $0.properties.generalCategory != .format}).trimmingCharacters(in:.whitespacesAndNewlines)
        guard !title.isEmpty else{return nil}
        let icon=icon_png.flatMap{value -> String? in
            guard value.utf8.count<=4096,value.utf8.count%2==0,value.hasPrefix("89504e470d0a1a0a"),
                  value.utf8.allSatisfy({(48...57).contains($0)||(65...70).contains($0)||(97...102).contains($0)}) else{return nil}
            return value
        }
        return Self(id:id,name:String(title.prefix(128)),icon_png:icon)
    }
    static func clean(_ entries:[Self],limit:Int=1024)->[Self] {
        var ids=Set<String>()
        return Array(entries.prefix(limit)).compactMap{$0.normalized}.filter{ids.insert($0.id).inserted}
    }
}
struct DeskCatalog:Decodable {
    let single_app:Int
    let apps:[DeskCatalogEntry]
    let truncated:Bool?
}
struct DeskCatalogState:Identifiable {
    let id=UUID()
    let machine:String,target:String,deviceName:String,user:UInt64
    var loading=true, truncated=false
    var entries=[DeskCatalogEntry](), error=""
}
struct DeskShortcutLibrary:Codable,Equatable {
    var pins=[String:[DeskCatalogEntry]]()
    static func key(user:UInt64,machine:String)->String{"\(user):\(machine)"}
    func entries(user:UInt64,machine:String)->[DeskCatalogEntry]{
        DeskCatalogEntry.clean(pins[Self.key(user:user,machine:machine)] ?? [],limit:96)
    }
    mutating func add(_ items:[DeskCatalogEntry],user:UInt64,machine:String){
        let key=Self.key(user:user,machine:machine)
        pins[key]=Array(DeskCatalogEntry.clean(entries(user:user,machine:machine)+items).prefix(96))
    }
    mutating func remove(_ id:String,user:UInt64,machine:String){
        let key=Self.key(user:user,machine:machine)
        pins[key]=entries(user:user,machine:machine).filter{$0.id != id}
    }
}
enum DeskAndroidMode:String,CaseIterable { case view,control
    var title:String { self == .view ? "仅查看" : "请求控制" }
}
enum DeskAndroidNavigation:String,CaseIterable { case back,home,recents
    var title:String { switch self { case .back:"返回";case .home:"主屏幕";case .recents:"最近任务" } }
    var icon:String { switch self { case .back:"chevron.backward";case .home:"house";case .recents:"rectangle.stack" } }
}
/// Intent and acknowledged capability are deliberately separate. A late grant cannot undo a downgrade.
/// This state belongs to exactly one connection; neither the grant nor an upgrade request is persisted.
struct DeskAndroidSessionAccess:Equatable {
    private(set) var requested:DeskAndroidMode
    private(set) var acknowledged:DeskAndroidMode?
    private(set) var confirmedHost=false
    init(_ mode:DeskAndroidMode = .view) {requested=mode}
    var allowsInput:Bool {confirmedHost && requested == .control && acknowledged == .control}
    var isPending:Bool {acknowledged==nil}
    var title:String { if isPending { return requested == .control ? "等待安卓端同意控制" : "等待安卓端同意共享" };return allowsInput ? "已获准控制":"仅查看" }
    mutating func request(_ mode:DeskAndroidMode){
        requested=mode;acknowledged=mode == .view ? .view:nil
    }
    mutating func handshake(_ value:String?){
        guard !confirmedHost else {return} // repeated Screens on rotation isn't a fresh authorization
        confirmedHost=true;receive(value)
    }
    mutating func receive(_ value:String?){
        guard confirmedHost else{return}
        if value=="control",requested == .control{acknowledged = .control}
        else{acknowledged = .view;requested = .view}
    }
    /// Inputs originate in the interaction engine, never in a received peer payload. Fail closed on unknown
    /// actions, and translate committed UIKit IME text without subjecting high-frequency moves to JSON parsing.
    func input(_ raw:String)->String? {
        guard allowsInput else{return nil}
        if raw.hasPrefix(#"{"AppText":"#){return #"{"AndroidText":"# + raw.dropFirst(#"{"AppText":"#.count)}
        if raw == #""Release""# {return raw}
        if raw.hasPrefix(#"{"Key":"#),let packet=(try? JSONSerialization.jsonObject(with:Data(raw.utf8))) as? [String:Any],
           let pair=packet["Key"] as? [Any],pair.count==2,let key=pair[0] as? Int,[8,13,46].contains(key){return raw}
        if raw.hasPrefix(#"{"Move":"#) || raw.hasPrefix(#"{"Button":"#) || raw.hasPrefix(#"{"Scroll":"#) {return raw}
        return nil
    }
}
enum DeskSessionKind: String, Identifiable { case desktop = "Desktop", assist = "Assist"; var id: Self { self } }
/// Canonical wire builder shared by the actual connection entry points and offline
/// tests. The host alone decides whether the requested peer and capability are allowed.
enum DeskOpenRequest {
    static func desktop(target:String,kind:DeskSessionKind,profile:DeskPreference,viewport:DeskViewport,app:String?=nil,code:String?=nil,androidMode:DeskAndroidMode?=nil,androidHost:Bool=false)->String?{
        guard !androidHost || app==nil else{return nil}
        var settings=profile.mode(viewport:viewport,allowDisplayMatch:app==nil && !androidHost)
        if let mode=androidMode ?? (androidHost ? .view:nil){settings["android_access"]=mode.rawValue}
        if let code{settings["code"]=code}
        if let app{
            guard kind == .desktop,DeskCatalogEntry.validID(app) else{return nil}
            settings["single_app"]=true;settings["app_launch"]=app;settings["viewport"]=viewport.dictionary
        }
        return wire(target:target,route:profile.route,kind:kind.rawValue,settings:settings)
    }
    static func scan(target:String,profile:DeskPreference)->String?{
        var settings=profile.mode
        settings["single_app"]=true;settings["app_catalog"]=true
        return wire(target:target,route:profile.route,kind:DeskSessionKind.desktop.rawValue,settings:settings)
    }
    static func tool(target:String,kind:DeskToolKind,route:DeskRoute?)->String?{
        wire(target:target,route:route,kind:kind.rawValue,settings:[:])
    }
    private static func wire(target:String,route:DeskRoute?,kind:String,settings:[String:Any])->String?{
        DeskWire.json([target,(route ?? .auto).rawValue,kind,settings] as [Any]).map{"open "+$0}
    }
}
struct DeskSession: Identifiable {
    let id = UUID()
    let target: String, name: String, preferencesKey: String
    let kind: DeskSessionKind
    var requestedWindows = false
    var initialApp = false, firstWindowOffer = false, waitingUnlock = false
    var appLaunch: String?
    var controlReady = false
    var route = "", status = "正在请求连接…", appTitle: String?, video: DeskVideoInfo?, presented: UInt64?
    // Highest header survives a hot-switch parking state. Replayed headers
    // cannot revoke display readiness or resurrect a discarded capture.
    var highestVideoGeneration:UInt64=0
    var displayPixels = CGSize.zero
    var displays: [DeskDisplay] = []
    var currentScreen: UInt32?
    var requestedScreen: UInt32?
    var manualDisplayIDs = Set<UInt32>()
    var displayOptionsSupported=false
    var displayOptions:[UInt32:DeskDisplayOptions]=[:]
    var remoteCursor:DeskRemoteCursor = .arrow
    var nativeCursor=false
    var windowsHost=false
    var mac = false, hotSwitch = false, catalogSwitch = false, initialSecurityApplied=false, app = false, blocked = false, paused = false, parking = false
    var lockedDesktop=false
    var appInteractive = false, text = false, viewportUpdates = false, recover = false, liveAppMode = false
    var clipBulk = false, clipLegacy = false, privacy = false, privacyAllowed = false, lock = false, lockAllowed = false
    var audioPlayback = false, audioBoth = false
    var viewOnly = false, audio = false, direct = false, pendingPrivacy = false, privacyDeferred = false, pendingLock = false
    var ping: Int?
    var requestedAndroid:DeskAndroidMode? // transmitted also when the platform of an Assist-number peer is unknown
    var android:DeskAndroidSessionAccess?
    var ownerDesktop: Bool { kind == .desktop && !app && android==nil }
    mutating func acceptVideo(_ info:DeskVideoInfo)->Bool{
        guard info.gen>max(highestVideoGeneration,video?.gen ?? 0) else{return false}
        highestVideoGeneration=info.gen;video=info;presented=nil;displayPixels = .zero;nativeCursor=false
        return true
    }
    func canControl(viewport: DeskViewport?) -> Bool {
        guard controlReady,let video, presented == video.gen, !blocked, !paused, !parking, !viewOnly, android?.allowsInput != false else { return false }
        return !app || (appInteractive && video.epoch != 0 && video.fits(viewport))
    }
    func scoped(_ object: [String: Any]) -> [String: Any]? {
        guard app else { return object }
        guard let epoch = video?.epoch, epoch != 0 else {return nil}
        return ["AppScoped":["epoch":epoch,"action":object] as [String:Any]]
    }
}

// MARK: Account management, signed coordinator protocol
struct DeskAuditRecord:Decodable,Equatable {
    let caller:String,target:String,kind:String
    let started:Int64,opened:Int64?,ended:Int64?
    var kindTitle:String{switch kind{
    case "Desktop":"远程桌面";case "Assist":"远程协助";case "Files":"文件管理";case "Terminal":"终端"
    case "Tcp":"端口映射";case "Benchmark":"上传测速";default:"连接"
    }}
    var status:String{
        opened != nil ? (ended==nil ? "已打开":"已结束"):(ended==nil ? "连接中":"未确认打开")
    }
    var date:Date?{started>0 && started<=253402300799 ? Date(timeIntervalSince1970:Double(started)):nil}
}
struct DeskAuditReply:Decodable{let records:[DeskAuditRecord];let feishu:Bool}
struct DeskFeishuState:Decodable,Equatable {
    let has_webhook:Bool,enabled:Bool
}
struct DeskFeishuReply:Decodable {let user:UInt64;let state:DeskFeishuState}
struct DeskFeishuError:Decodable {let user:UInt64}
struct DeskLegacyFeishuReply:Decodable {
    let configured:Bool?
    let error:String?
}
/// All state is ephemeral and scoped to the authenticated account and live coordinator.
/// No Webhook string is stored here, echoed to UI, logged or persisted on disk.
struct DeskAccountOperations {
    private(set) var owner:UInt64?
    private(set) var auditSupported:Bool?
    private(set) var modernFeishu=false
    private(set) var records:[DeskAuditRecord]?
    private(set) var feishu:DeskFeishuState?
    private(set) var legacyFeishu:Bool?
    var auditBusy=false,notificationBusy=false
    private(set) var requiresFreshCoordinator=false
    var auditProblem="",notificationProblem=""
    mutating func accountChanged(_ user:UInt64?){
        guard user != owner else{return}
        // Old legacy replies carry no user scope. A new account on the same
        // coordinator must not start a replacement request until that link is reset.
        if auditBusy || (!modernFeishu && notificationBusy){requiresFreshCoordinator=true}
        owner=user;records=nil;feishu=nil;legacyFeishu=nil
        auditBusy=false;notificationBusy=false;auditProblem="";notificationProblem=""
        if requiresFreshCoordinator{auditProblem="账号已变化，请重新连接后读取连接记录。"}
    }
    /// The traditional audit response has no user ID: accept only while a request for
    /// the current account is in flight, and clear it upon account changes/teardown.
    mutating func receive(_ key:String,_ argument:String)->Bool{
        switch key{
        case "auditSupported","auditUnsupported":
            auditSupported=key=="auditSupported";modernFeishu=false
            records=nil;feishu=nil;legacyFeishu=nil;auditBusy=false;notificationBusy=false
        case "feishuToggleSupported":modernFeishu=true
        case "permsSupported":break // host device permissions arrive in authenticated peer roster
        case "connection-audit":
            guard owner != nil,auditSupported==true,auditBusy,!requiresFreshCoordinator else{return true}
            auditBusy=false
            guard let reply=DeskWire.parse(DeskAuditReply.self,argument) else{auditProblem="无法读取连接记录。";return true}
            records=Array(reply.records.prefix(500));legacyFeishu=reply.feishu;auditProblem=""
        case "account-feishu":
            guard modernFeishu,let reply=DeskWire.parse(DeskFeishuReply.self,argument),owner==reply.user else{return true}
            feishu=reply.state;notificationBusy=false;notificationProblem=""
        case "account-feishu-error":
            guard modernFeishu,let reply=DeskWire.parse(DeskFeishuError.self,argument),owner==reply.user else{return true}
            notificationBusy=false
            // Backend error strings may include a submitted URL. Keep them out of UI.
            notificationProblem="通知设置被拒绝或保存失败，请检查链接和账号状态。"
        case "feishu-status":
            guard owner != nil,auditSupported==true,!modernFeishu,notificationBusy,!requiresFreshCoordinator else{return true}
            notificationBusy=false
            guard let reply=DeskWire.parse(DeskLegacyFeishuReply.self,argument) else{notificationProblem="未能读取通知结果。";return true}
            if let configured=reply.configured{legacyFeishu=configured}
            notificationProblem=reply.error==nil ? "":"通知设置保存失败，请检查链接和账号状态。"
        default:return false
        }
        return true
    }
}
enum DeskAccountCommand {
    static func audit(user:UInt64)->String?{user>0 && user<=UInt64(Int64.max) ? "connection-audit":nil}
    static func notificationRefresh(user:UInt64)->String?{
        guard user>0,user<=UInt64(Int64.max) else{return nil};return "feishu-subscribe "+String(user)
    }
    /// Accept official bot URLs only; actual configuration is sent to GDesk's account
    /// server via its already-authorized protocol, never to the webhook itself.
    static func webhookValue(_ value:String)->String?{
        let raw=value.trimmingCharacters(in:.whitespacesAndNewlines)
        guard raw.utf8.count<=1024,let url=URLComponents(string:raw),url.scheme=="https",
              ["open.feishu.cn","open.larksuite.com"].contains(url.host?.lowercased() ?? ""),
              url.user==nil,url.password==nil,url.port==nil || url.port==443,
              url.query==nil,url.fragment==nil,url.path.hasPrefix("/open-apis/bot/v2/hook/") else{return nil}
        let token=url.path.dropFirst("/open-apis/bot/v2/hook/".count)
        guard (8...256).contains(token.utf8.count),token.utf8.allSatisfy({(48...57).contains($0)||(65...90).contains($0)||(97...122).contains($0)||$0==45||$0==95}) else{return nil}
        return raw
    }
    static func change(user:UInt64,modern:Bool,hook:String?=nil,enable:Bool?=nil,remove:Bool=false)->String?{
        guard user>0,user<=UInt64(Int64.max),
              [hook != nil,enable != nil,remove].filter({$0}).count==1 else{return nil}
        if let hook{
            guard let value=webhookValue(hook) else{return nil}
            return modern ? command("feishu-change",user,["Save":value]):command("feishu-webhook",user,value)
        }
        if let enable{return modern ? command("feishu-change",user,["Enable":enable]):nil}
        return modern ? command("feishu-change",user,"Remove"):command("feishu-webhook",user,NSNull())
    }
    private static func command(_ name:String,_ user:UInt64,_ value:Any)->String?{
        DeskWire.json([user,value] as [Any]).map{name+" "+$0}
    }
    static func removeDevice(_ id:String)->String?{DeskCatalogEntry.validID(id) ? "remove "+id:nil}
    static func delete(provider:String)->String?{["github","microsoft"].contains(provider) ? "delete "+provider:nil}
}
struct DeskRemoval:Identifiable,Equatable{
    let id:String
    let owner:UInt64
    let name:String
    let role:String
}
struct DeskBenchmarkResult:Equatable{
    let megabits:Double,delay:Int
    init?(_ value:String){
        let pieces=value.split(whereSeparator:{$0.isWhitespace})
        guard pieces.count==5,pieces[1]=="Mbps",pieces[2]=="·",pieces[4]=="ms",
              let rate=Double(pieces[0]),rate.isFinite,rate>0,let latency=Int(pieces[3]),latency>=0 else{return nil}
        megabits=rate;delay=latency
    }
}
struct DeskVersion:Comparable,Equatable,CustomStringConvertible {
    let major:Int,minor:Int,patch:Int
    init?(_ value:String) {
        let pieces=value.split(separator:".",omittingEmptySubsequences:false)
        guard pieces.count==3,pieces.allSatisfy({part in !part.isEmpty && part.utf8.allSatisfy{(48...57).contains($0)} && (part=="0" || part.first != "0")}),
              let a=Int(pieces[0]),let b=Int(pieces[1]),let c=Int(pieces[2]) else{return nil}
        major=a;minor=b;patch=c
    }
    var description:String{"\(major).\(minor).\(patch)"}
    static func <(l:Self,r:Self)->Bool{(l.major,l.minor,l.patch)<(r.major,r.minor,r.patch)}
}
struct DeskReleaseMetadata:Decodable {
    let tag_name:String,draft:Bool,prerelease:Bool
    var stableVersion:DeskVersion?{
        guard !draft,!prerelease,tag_name.hasPrefix("v") else{return nil}
        return DeskVersion(String(tag_name.dropFirst()))
    }
}
