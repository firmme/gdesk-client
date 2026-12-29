import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// Hosted in the existing tool NavigationStack. Only Files-v2 events/commands
/// flow here; no desktop connection or clipboard is involved.
@MainActor
struct FilesToolView: View {
    @ObservedObject var session: DeskToolSession
    @StateObject private var model: FilesModel
    init(session:DeskToolSession) {
        self.session=session
        _model=StateObject(wrappedValue:FilesModel(sessionID:session.id,scope:session.resumeScope,
            send:{[weak session] line in session?.send(line) ?? false}))
    }
    var body: some View {
        FilesBrowserContent(model:model,peer:session.name,connection:session.status,onClose:{session.close()})
            .onAppear {
                let m=model,s=session
                s.attach {[weak m,weak s] e in
                    if ["closed","error","revoked"].contains(e.name){
                        m?.endedAfterDraining(e.payload.isEmpty ? (s?.status ?? "已断开"):e.payload)
                    }else{m?.ingest(e.name,e.payload)}
                }
                if session.ended {model.endedAfterDraining(session.status)}
            }
            .onDisappear {session.detach()}
            .onChange(of:session.ended) { _,ended in if ended {model.endedAfterDraining(session.status)} }
    }
}

private enum FileEditor: Identifiable {
    case mkdir, rename(RemoteFileEntry), go, conflict(RemoteFileJob), remove([RemoteFileEntry])
    var id:String { switch self {
        case .mkdir:"mkdir"; case .go:"go"; case .rename(let r):"rename:"+r.id
        case .conflict(let j):"conflict:"+String(j.id);case .remove:"delete" } }
}
private struct FileExportItem:Identifiable {let id=UUID();let urls:[URL];let sharing:Bool}

@MainActor
struct FilesBrowserContent: View {
    @ObservedObject var model:FilesModel
    let peer:String,connection:String,onClose:()->Void
    @State private var importer=false
    @State private var uploadFolder=false
    @State private var showQueue=false
    @State private var closing=false
    @State private var editor:FileEditor?
    @State private var export:FileExportItem?
    @AppStorage("gdesk.files.createdField") private var showCreated=false
    @AppStorage("gdesk.files.extField") private var showExtension=false
    @State private var queueJump=0
    init(model:FilesModel,peer:String,connection:String,onClose:@escaping()->Void){
        self.model=model;self.peer=peer;self.connection=connection;self.onClose=onClose
    }

    var body:some View {
        ScrollViewReader { proxy in
        List {
            Section {
                HStack(spacing:12){
                    Image(systemName:"externaldrive.connected.to.line.below").font(.title3).foregroundStyle(.tint)
                    VStack(alignment:.leading,spacing:2){
                        Text(peer).font(.headline).lineLimit(1)
                        Text(model.message.isEmpty ? connection : model.message).font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    if model.loading || model.preparing {ProgressView().accessibilityLabel(model.preparing ? "准备上传中":"正在读取目录")}
                }
                if !model.home.isEmpty {navigation}
                if model.preparing {HStack{Text("正在准备所选文件…").font(.footnote);Spacer();Button("取消"){model.stopPreparing()}}}
                if !model.error.isEmpty {
                    HStack(alignment:.top){
                        Label(model.error,systemImage:"exclamationmark.triangle").foregroundStyle(.primary).font(.footnote)
                        Spacer()
                        Button{model.dismissError()}label:{Image(systemName:"xmark.circle.fill")}
                            .accessibilityLabel("关闭提示").buttonStyle(.borderless)
                    }
                }
            }
            if !model.dir.isEmpty {
                Section {
                    if model.selecting {selectionBar}
                    if model.filtered.isEmpty {
                        ContentUnavailableView(model.query.isEmpty ? (model.loading ? "正在读取" : "空文件夹"):"没有匹配的项目",
                            systemImage:model.query.isEmpty ? "folder" : "magnifyingglass",
                            description:Text(model.query.isEmpty ? "下拉刷新，或从右上角添加文件。" : "筛选当前已加载的项目。"))
                    } else {ForEach(model.filtered) {row in rowView(row)}}
                    if model.more {
                        Button("加载更多（\(model.offset) / \(model.total)）"){model.loadMore()}
                            .disabled(!model.ready || model.loading).accessibilityIdentifier("files-more")
                    }
                }header:{
                    HStack{
                        Text("远端文件");Spacer()
                        Text(model.column.label+(model.ascending ? " ↑":" ↓"))
                    }
                }
            }
            if !model.jobs.isEmpty || !model.exports.isEmpty || !model.folders.isEmpty || model.preparing {
                Section {queue.id("files.queue")} header:{Text("文件传输")}
            }
        }
        .navigationTitle("文件管理").navigationBarTitleDisplayMode(.inline)
        .searchable(text:$model.query,placement:.navigationBarDrawer(displayMode:.automatic),prompt:"筛选已加载项目")
        .refreshable {model.refresh()}
        .toolbar {
            ToolbarItem(placement:.cancellationAction) {
                Button{if model.preparing || model.jobs.contains(where:\.active){closing=true}else{onClose()}}
                    label:{Image(systemName:"xmark")}.accessibilityLabel("关闭文件管理")
            }
            ToolbarItemGroup(placement:.topBarTrailing) {
                if !model.jobs.isEmpty || !model.folders.isEmpty {
                    Button{showQueue=true;queueJump+=1}label:{Image(systemName:"arrow.up.arrow.down.circle")}
                        .accessibilityLabel("显示传输任务")
                }
                Menu {
                    Button {uploadFolder=false;importer=true} label:{Label("上传文件",systemImage:"doc.badge.arrow.up")}
                    Button {uploadFolder=true;importer=true} label:{Label("上传文件夹",systemImage:"folder.badge.plus")}
                    Button {editor = .mkdir} label:{Label("新建文件夹",systemImage:"folder.badge.plus")}
                }label:{Image(systemName:"plus")}.accessibilityLabel("添加文件").disabled(!model.ready || model.dir.isEmpty || model.preparing)
                Menu {
                    Button(model.selecting ? "完成多选" : "选择多个项目"){model.setSelecting(!model.selecting)}
                    Button{editor = .go}label:{Label("前往目录",systemImage:"arrow.turn.down.right")}
                    Menu("排序方式"){
                        ForEach(RemoteFileSort.allCases){key in
                            Button(key.label+(model.column==key ? (model.ascending ? " ↑":" ↓"):"")){model.sort(key)}
                        }
                    }
                    Toggle("显示创建时间",isOn:$showCreated)
                    Toggle("单独显示扩展名",isOn:$showExtension)
                    Button {model.refresh()} label:{Label("刷新",systemImage:"arrow.clockwise")}
                } label:{Image(systemName:"ellipsis.circle")}.accessibilityLabel("文件选项").disabled(!model.ready)
            }
        }
        .onChange(of:queueJump){_,_ in withAnimation{proxy.scrollTo("files.queue",anchor:.top)}}
        }
        .fileImporter(isPresented:$importer,allowedContentTypes:uploadFolder ? [.folder]:[.item],allowsMultipleSelection:true) {result in
            switch result {case .success(let urls):model.upload(urls)
            case .failure(let e):if (e as NSError).code != NSUserCancelledError {model.report(e.localizedDescription)}}
        }
        .sheet(item:$editor){kind in editorView(kind).presentationDetents([.medium,.large])}
        .sheet(item:$export){item in
            if item.sharing {FileShareSheet(urls:item.urls)}
            else {FileExportPicker(urls:item.urls,done:{export=nil})}
        }
        .confirmationDialog("关闭后会停止本次传输",isPresented:$closing,titleVisibility:.visible){
            Button("停止并关闭",role:.destructive){model.stopPreparing();onClose()}
            Button("继续传输",role:.cancel){}
        }message:{Text("未完成的下载不会覆盖正式文件。同一账号重新连接后可重新下载并校验断点。")}
    }

    private var navigation:some View {
        VStack(alignment:.leading,spacing:9) {
            HStack(spacing:17) {
                Button{model.go(model.home)}label:{Image(systemName:"house")}.accessibilityLabel("返回远端用户目录").accessibilityIdentifier("files-home")
                Button{model.goBack()}label:{Image(systemName:"chevron.left")}.disabled(model.back.isEmpty || model.loading).accessibilityLabel("返回上个目录")
                Button{model.goForward()}label:{Image(systemName:"chevron.right")}.disabled(model.forward.isEmpty || model.loading).accessibilityLabel("前往下个目录")
                Button{let c=model.path.crumbs(model.dir);if c.count>1{model.go(c[c.count-2].path)}}label:{Image(systemName:"arrow.up")}.disabled(model.path.crumbs(model.dir).count<2).accessibilityLabel("上一级")
                Spacer()
                Menu {
                    Section("常用位置") {
                        ForEach(model.locations.filter { $0.volume != true }) { location in
                            Button { model.go(location.path) } label: { Label(location.label,systemImage:location.icon) }
                        }
                    }
                    Section("磁盘") {
                        ForEach(model.locations.filter { $0.volume == true }) { location in
                            Button { model.go(location.path) } label: { Label(location.label,systemImage:location.icon) }
                        }
                    }
                }label:{Label("位置",systemImage:"externaldrive")}
            }.buttonStyle(.borderless).disabled(!model.ready)
            ScrollViewReader {proxy in
                ScrollView(.horizontal,showsIndicators:false) {
                    HStack(spacing:5) {
                        ForEach(model.path.crumbs(model.dir)){crumb in
                            if crumb.path != model.path.crumbs(model.dir).first?.path{Image(systemName:"chevron.right").font(.caption2).foregroundStyle(.tertiary)}
                            Button(crumb.title){model.go(crumb.path)}.lineLimit(1)
                                .disabled(!model.ready || crumb.path==model.dir).id(crumb.path)
                        }
                    }.font(.footnote).buttonStyle(.borderless)
                }.onChange(of:model.dir){_,new in proxy.scrollTo(new,anchor:.trailing)}
            }
        }.padding(.vertical,3)
    }

    private var selectionBar:some View {
        HStack{
            Text("已选 \(model.selected.count)").font(.footnote)
            Button("全选"){model.selectAll()}
            Spacer()
            Button{model.download(model.selectedRows);showQueue=true}label:{Image(systemName:"arrow.down.circle")}.disabled(model.selected.isEmpty).accessibilityLabel("下载选中项目")
            Button{UIPasteboard.general.string=model.selectedRows.compactMap(model.fullPath).joined(separator:"\n")}
                label:{Image(systemName:"doc.on.doc")}.disabled(model.selected.isEmpty).accessibilityLabel("复制所选路径")
            Button(role:.destructive){editor = .remove(model.selectedRows)}label:{Image(systemName:"trash")}.disabled(model.selected.isEmpty).accessibilityLabel("删除选中项目")
        }.buttonStyle(.borderless).disabled(!model.ready)
    }
    @ViewBuilder private func options(_ r:RemoteFileEntry)->some View {
        if r.is_dir { Button{model.open(r)}label:{Label("进入目录",systemImage:"folder")} }
        Button{model.download([r]);showQueue=true}label:{Label(r.is_dir ? "下载整个目录":"下载文件",systemImage:"arrow.down.circle")}.disabled(r.is_symlink==true)
        Button{editor = .rename(r)}label:{Label("重命名",systemImage:"pencil")}
        Button{if let p=model.fullPath(r){UIPasteboard.general.string=p}}label:{Label("复制路径",systemImage:"doc.on.doc")}
        Button(role:.destructive){editor = .remove([r])}label:{Label("删除",systemImage:"trash")}
    }
    @ViewBuilder private func rowView(_ row:RemoteFileEntry)->some View {
        HStack(spacing:12) {
            Button {
                if model.selecting {model.toggle(row.id)}
                else if row.is_dir {model.open(row)}
                else {model.download([row]);showQueue=true}
            }label:{
                HStack(spacing:12) {
                    if model.selecting {Image(systemName:model.selected.contains(row.id) ? "checkmark.circle.fill":"circle")}
                    Image(systemName:row.icon).font(.title3).foregroundStyle(row.is_dir ? Color.accentColor:.secondary).frame(width:24)
                    VStack(alignment:.leading,spacing:3) {
                        Text(verbatim:row.name).lineLimit(2).foregroundStyle(.primary)
                        Text(details(row)).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                    };Spacer(minLength:0)
                }.contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityIdentifier("files-row-"+row.name)
            Menu {options(row)}label:{Image(systemName:"ellipsis").frame(minWidth:44,minHeight:44)}
                .accessibilityLabel(row.name+"，更多操作").disabled(model.selecting)
        }.disabled(!model.ready || !row.accessible)
        .contextMenu {if model.ready && row.accessible {options(row)}}
    }
    private func details(_ r:RemoteFileEntry)->String {
        var s=[String]()
        if r.is_symlink==true{s.append("链接")}else if r.is_dir {s.append("文件夹")}else if let n=r.size{s.append(bytes(n))}
        if showExtension,!r.is_dir {let ext=(r.name as NSString).pathExtension;if !ext.isEmpty{s.append(ext.uppercased())}}
        if let t=r.modified{s.append(Date(timeIntervalSince1970:Double(t)).formatted(date:.abbreviated,time:.shortened))}
        if showCreated,let t=r.created{s.append("创建于 "+Date(timeIntervalSince1970:Double(t)).formatted(date:.abbreviated,time:.shortened))}
        if !r.accessible{s.append("此名称无法传输")}
        return s.joined(separator:" · ")
    }
    private func bytes(_ n:UInt64)->String {ByteCountFormatter.string(fromByteCount:Int64(clamping:n),countStyle:.file)}
    private var queue:some View {
        DisclosureGroup(isExpanded:$showQueue){
            if model.jobs.isEmpty {Text("暂无任务").foregroundStyle(.secondary)}
            ForEach(model.jobs){job in
                VStack(alignment:.leading,spacing:5) {
                    HStack{
                        Image(systemName:job.direction=="upload" ? "arrow.up.circle":"arrow.down.circle").foregroundStyle(.tint)
                        Text(verbatim:job.display_name).lineLimit(2);Spacer();Text(job.statusLabel).font(.caption).foregroundStyle(.secondary)
                    }
                    if job.status=="running" {
                        ProgressView(value:Double(min(job.done_bytes,job.total_bytes)),total:Double(max(1,job.total_bytes)))
                        Text(bytes(job.done_bytes)+" / "+bytes(job.total_bytes)+" · "+bytes(UInt64(max(0,min(job.speed_bps,1e16))))+"/s").font(.caption)
                    }
                    if let text=job.error ?? job.note,!text.isEmpty {Text(text).font(.caption).foregroundStyle(.secondary)}
                    HStack{
                        if model.ready{
                            if job.status=="conflict"{Button("处理重名"){editor = .conflict(job)}}
                            if job.active {Button("取消"){model.cancel(job)}}
                            if job.status=="failed" || job.status=="cancelled" {Button("重试"){model.retry(job)}}
                        }
                        if let file=model.exports[job.id] {
                            Button("存到文件"){export = .init(urls:[file],sharing:false)}
                            Button("分享"){export = .init(urls:[file],sharing:true)}
                        }
                    }.buttonStyle(.borderless).font(.subheadline)
                }.padding(.vertical,3)
            }
            ForEach(model.folders){folder in
                Button{
                    Task{
                        do{let dir=try await model.snapshot(folder);export = .init(urls:[dir],sharing:false)}
                        catch{model.report(error.localizedDescription)}
                    }
                }label:{Label("导出文件夹「"+folder.name+"」",systemImage:"folder")}
                .disabled(!model.folderCanExport(folder))
            }
            if !model.exports.isEmpty {
                Button("将已完成文件批量导出"){export = .init(urls:Array(Set(model.exports.values)).sorted{$0.path<$1.path},sharing:false)}
            }
            if model.ready{Button("清除已结束任务"){model.clearFinished()}}
        }label:{Label("传输任务（\(model.jobs.filter(\.active).count) 进行中）",systemImage:"arrow.up.arrow.down.circle")}
        .onChange(of:model.jobs.contains{$0.status=="conflict"}){_,has in if has{showQueue=true}}
    }

    @ViewBuilder private func editorView(_ editor:FileEditor)->some View {
        switch editor {
        case .mkdir:
            FileNameForm(title:"新建文件夹",initial:"",prompt:"文件夹名称",allowed:RemoteFilePath.safeLeaf){model.mkdir($0);self.editor=nil}
        case .rename(let r):
            FileNameForm(title:"重命名",initial:r.name,prompt:"新名称",allowed:{RemoteFilePath.safeLeaf($0) && $0 != r.name}) {model.rename(r,to:$0);self.editor=nil}
        case .go:
            FileNameForm(title:"前往远端目录",initial:model.dir,prompt:"完整路径",allowed:{model.path.canonical($0) != nil}) {model.go($0);self.editor=nil}
        case .conflict(let j):
            FileConflictForm(job:j){choice,name,all in model.resolve(j,choice,as:name,all:all);self.editor=nil}
        case .remove(let rows):
            NavigationStack{List{
                Text("将从 \(peer) 删除 \(rows.count) 项。所选文件夹中的内容也会被删除。")
                ForEach(rows.prefix(12)){r in Label(r.name,systemImage:r.icon)}
                Button("确认删除",role:.destructive){model.delete(rows);self.editor=nil}
            }.navigationTitle("删除远端项目？").navigationBarTitleDisplayMode(.inline)
             .toolbar{ToolbarItem(placement:.cancellationAction){Button("取消"){self.editor=nil}}}}
        }
    }
}

private struct FileNameForm:View {
    let title:String,prompt:String,allowed:(String)->Bool,done:(String)->Void
    @State private var name:String
    @Environment(\.dismiss) var dismiss
    init(title:String,initial:String,prompt:String,allowed:@escaping(String)->Bool,done:@escaping(String)->Void){
        self.title=title;self.prompt=prompt;self.allowed=allowed;self.done=done;_name=State(initialValue:initial)
    }
    var body:some View{NavigationStack{
        Form{TextField(prompt,text:$name).autocorrectionDisabled().textInputAutocapitalization(.never)}
        .navigationTitle(title).navigationBarTitleDisplayMode(.inline).toolbar{
            ToolbarItem(placement:.cancellationAction){Button("取消"){dismiss()}}
            ToolbarItem(placement:.confirmationAction){Button("确定"){done(name)}.disabled(!allowed(name))}
        }
    }}
}
private struct FileConflictForm:View {
    let job:RemoteFileJob,decision:(String,String?,Bool)->Void
    @State private var name=""
    @State private var apply=false
    @Environment(\.dismiss) var dismiss
    var body:some View{NavigationStack{Form{
        Section {Text(job.display_name);if let n=job.conflict?.existing_size{Text("现有大小："+ByteCountFormatter.string(fromByteCount:Int64(clamping:n),countStyle:.file))}}
        Toggle("对本批次后续冲突使用相同策略",isOn:$apply)
        Section("保留两份"){
            TextField(job.conflict?.suggested_name ?? "自动生成名称",text:$name)
            Button("另存为"){decision("SaveAs",name.isEmpty ? nil:name,apply)}.disabled(!name.isEmpty && !RemoteFilePath.safeLeaf(name))
        }
        Button("跳过此项"){decision("Skip",nil,apply)}
        Button("替换已有文件",role:.destructive){decision("Overwrite",nil,apply)}
    }.navigationTitle("同名文件").navigationBarTitleDisplayMode(.inline)
     .toolbar{ToolbarItem(placement:.cancellationAction){Button("稍后处理"){dismiss()}}}
    }}
}

/// UIDocumentPicker/Share sheet use file URLs (no in-memory FileDocument Data
/// conversion, preserving support for very large files).
private struct FileExportPicker:UIViewControllerRepresentable {
    let urls:[URL],done:()->Void
    func makeCoordinator()->Delegate{Delegate(done)}
    func makeUIViewController(context:Context)->UIDocumentPickerViewController{
        let p=UIDocumentPickerViewController(forExporting:urls,asCopy:true);p.delegate=context.coordinator;return p
    }
    func updateUIViewController(_ c:UIDocumentPickerViewController,context:Context){}
    final class Delegate:NSObject,UIDocumentPickerDelegate{
        let done:()->Void;init(_ done:@escaping()->Void){self.done=done}
        func documentPicker(_ controller:UIDocumentPickerViewController,didPickDocumentsAt urls:[URL]){done()}
        func documentPickerWasCancelled(_ controller:UIDocumentPickerViewController){done()}
    }
}
private struct FileShareSheet:UIViewControllerRepresentable{
    let urls:[URL]
    func makeUIViewController(context:Context)->UIActivityViewController{UIActivityViewController(activityItems:urls,applicationActivities:nil)}
    func updateUIViewController(_ c:UIActivityViewController,context:Context){}
}
