import SwiftUI

struct BenchmarkEntry:View{
    @EnvironmentObject var store:DeskStore
    let device:DeskDevice
    var body:some View{
        Form{
            Section{
                LabeledContent("目标设备",value:device.name)
                LabeledContent("流量",value:"约 4 MiB")
                LabeledContent("超时",value:"60 秒（测速阶段）")
                Button{store.startTool(device,kind:.benchmark)}label:{Label("开始上传测速",systemImage:"speedometer")}
                    .disabled(!store.connected || !store.isLoggedIn || device.host==nil)
                    .accessibilityIdentifier("benchmark.start")
            }footer:{Text("通过 GDesk 的实际连接线路发送固定测试数据，并校验电脑返回的哈希。测试占用少量网络带宽，仅点击后执行；结果不是公网线路的最大带宽。")}
        }.navigationTitle("上传测速")
    }
}
struct BenchmarkToolView:View{
    @ObservedObject var session:DeskToolSession
    @State private var result:DeskBenchmarkResult?
    @State private var route=""
    @State private var failed=false
    var body:some View{
        Form{
            Section("本次测试"){
                LabeledContent("设备",value:session.name)
                if !route.isEmpty{LabeledContent("线路",value:route)}
                if let result {
                    LabeledContent("上传速率",value:String(format:"%.2f Mbps",result.megabits))
                    LabeledContent("往返延迟",value:"\(result.delay) ms")
                    Text("对端返回的测试数据校验已通过。").font(.footnote).foregroundStyle(.secondary)
                }else if session.ended || failed {
                    Label("没有取得有效测速结果",systemImage:"exclamationmark.triangle")
                    Text(session.status).font(.footnote).foregroundStyle(.secondary)
                }else{ProgressView(session.connected ? "正在上传并验证测试数据…":"正在连接电脑…")}
            }
        }.navigationTitle("上传测速")
        .toolbar{ToolbarItem(placement:.cancellationAction){Button(session.ended ? "完成":"断开"){session.close()}}}
        .onAppear{session.attach{event in
            if event.name=="path"{route=event.payload}
            else if event.name=="speed"{result=DeskBenchmarkResult(event.payload);failed=result==nil}
            else if event.name=="error" || event.name=="revoked"{failed=true}
        }}.onDisappear{session.detach()}
    }
}

@MainActor final class DeskReleaseCheck:ObservableObject {
    enum State:Equatable{
        case idle,loading,result(DeskVersion),failed
    }
    @Published private(set) var state:State = .idle
    // Only explicit user checks fetch official public metadata. No account token,
    // local identity, cookies, device credentials, automatic download or execution.
    func reset(){ if state != .loading {state = .idle} }
    func check(mirror:Bool=false)async{
        guard state != .loading else{return}
        state = .loading
        let config=URLSessionConfiguration.ephemeral
        config.httpShouldSetCookies=false;config.httpCookieStorage=nil;config.urlCredentialStorage=nil
        config.timeoutIntervalForRequest=12;config.timeoutIntervalForResource=25
        let session=URLSession(configuration:config,delegate:ReleaseRedirectPolicy(),delegateQueue:nil)
        defer{session.finishTasksAndInvalidate()}
        do{
            let url=URL(string:mirror ? "https://github.212900.xyz/repos/firmme/gdesk-client/releases/latest" : "https://api.github.com/repos/firmme/gdesk-client/releases/latest")!
            var request=URLRequest(url:url)
            request.setValue("application/vnd.github+json",forHTTPHeaderField:"Accept")
            request.setValue("GDesk-iOS",forHTTPHeaderField:"User-Agent")
            let (bytes,response)=try await session.bytes(for:request)
            guard let http=response as? HTTPURLResponse,http.statusCode==200,
                  http.expectedContentLength<=2*1024*1024 else{state = .failed;return}
            var data=Data()
            for try await b in bytes{
                try Task.checkCancellation()
                guard data.count<2*1024*1024 else{session.invalidateAndCancel();state = .failed;return}
                data.append(b)
            }
            guard let release=try? JSONDecoder().decode(DeskReleaseMetadata.self,from:data),
                  let latest=release.stableVersion else{state = .failed;return}
            state = .result(latest)
        }catch{
            state=Task.isCancelled ? .idle:.failed
        }
    }
}
private final class ReleaseRedirectPolicy:NSObject,URLSessionTaskDelegate {
    func urlSession(_ session:URLSession,task:URLSessionTask,willPerformHTTPRedirection response:HTTPURLResponse,
                    newRequest request:URLRequest,completionHandler:@escaping(URLRequest?)->Void){
        // The documented latest-release endpoint needs no redirect. Reject all
        // redirects rather than trust a metadata-provided or cross-origin URL.
        completionHandler(nil)
    }
}
struct AboutDeskPage:View {
    @StateObject private var release=DeskReleaseCheck()
    @AppStorage("gdesk.updateViaCloudflare") private var mirror=false
    private var current:String{Bundle.main.object(forInfoDictionaryKey:"CFBundleShortVersionString") as? String ?? "未知"}
    private var build:String{Bundle.main.object(forInfoDictionaryKey:"CFBundleVersion") as? String ?? "未知"}
    var body:some View{
        Form{
            Section{
                VStack(alignment:.leading,spacing:6){
                    Text("GDesk").font(.title2.weight(.semibold))
                    Text("iPhone / iPad 主控客户端").font(.subheadline).foregroundStyle(.secondary)
                }.padding(.vertical,8)
                LabeledContent("当前版本",value:current)
                LabeledContent("构建编号",value:build)
                LabeledContent("系统要求",value:"iOS / iPadOS 17+")
            }
            Section{
                Picker("更新渠道",selection:$mirror){Text("GitHub").tag(false);Text("Cloudflare").tag(true)}
                    .pickerStyle(.segmented).disabled(release.state == .loading)
                    .accessibilityIdentifier("about.updateChannel")
                    .onChange(of:mirror){_,_ in release.reset()}
                Button("检查项目版本"){Task{await release.check(mirror:mirror)}}.disabled(release.state == .loading)
                    .accessibilityIdentifier("about.check")
                switch release.state{
                case .idle:Text("可查看 GDesk 最新公开稳定版本。").font(.footnote).foregroundStyle(.secondary)
                case .loading:ProgressView("正在读取公开版本…")
                case .failed:Text("无法读取公开版本，请稍后重试。").foregroundStyle(.secondary)
                case .result(let latest):
                    LabeledContent("项目最新稳定版本",value:latest.description)
                    if let installed=DeskVersion(current){
                        Text(latest>installed ? "项目有较新版本。请确认是否已有适用的 iOS 构建。": "当前构建版本号不低于项目公开稳定版本。").font(.subheadline)
                    }
                    Link("查看此版本发行说明",destination:URL(string:"https://github.com/firmme/gdesk-client/releases/tag/v"+latest.description)!)
                }
                Link("GDesk 公开发行记录",destination:URL(string:"https://github.com/firmme/gdesk-client/releases")!)
            }header:{Text("软件更新")}footer:{
                Text("iOS 不能像 Android 那样下载 APK 覆盖安装。若使用 Xcode / Personal Team 安装，请重新构建并签名；通过 App Store 或 TestFlight 分发的版本，使用其系统更新流程。公开项目版本并不代表已经提供 iOS 安装包。")
            }
            Section{
                Link("项目源码",destination:URL(string:"https://github.com/firmme/gdesk-client")!)
            }
        }.navigationTitle("关于与软件更新").accessibilityIdentifier("about.screen")
    }
}

struct DeskHelpPage:View{
    var body:some View{
        List{
            Section("鼠标与触控"){
                LabeledContent("鼠标指针",value:"单指滑动移动指针，轻点左击")
                LabeledContent("直接触控",value:"单指定位点击或拖动")
                LabeledContent("双指",value:"轻点右击、横向或纵向滚动，捏合缩放")
                LabeledContent("三指",value:"左右滑动前进或后退；完整桌面下捏合打开任务窗口")
            }
            Section("键盘"){
                Text("单击工具栏键盘按钮展开或收起；双击或长按打开键盘类型菜单。可选系统输入法、电脑键盘、快捷键或外接键盘直通。")
                Text("支持直接文本输入时，在本机完成选词即可上屏。电脑键盘支持悬浮和贴底；切换输入模式或断开连接时释放已按下的键。")
            }
            Section("应用切换"){
                Text("在自己的电脑上进入远程桌面后，点工具栏的应用图标可以列出运行窗口；选中后在同一会话内切换。设备详情中也可扫描和保存常用应用。")
            }
            Section("端口映射"){
                Text("活跃映射可以收起窗口，通过顶部状态条返回；iOS 进入后台时会断开，确保实际监听状态准确。")
            }
        }.navigationTitle("手势和键盘指南")
    }
}
