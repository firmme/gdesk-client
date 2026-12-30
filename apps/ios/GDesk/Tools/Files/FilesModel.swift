import Combine
import Foundation

@MainActor
final class FilesModel: ObservableObject {
    @Published private(set) var ready=false
    @Published private(set) var loading=false
    @Published private(set) var preparing=false
    @Published private(set) var message=""
    @Published private(set) var error=""
    @Published private(set) var home=""
    @Published private(set) var roots=[String]()
    @Published private(set) var locations=[RemoteFileLocation]()
    @Published private(set) var dir=""
    @Published private(set) var path=RemoteFilePath(windows:false)
    @Published private(set) var entries=[RemoteFileEntry]()
    @Published private(set) var jobs=[RemoteFileJob]()
    private var jobIndex=[UInt64:Int]()
    private var uploadCount=0, uploadsNeedingStage=0
    @Published private(set) var exports=[UInt64:URL]()
    @Published private(set) var total=0
    @Published private(set) var offset=0
    @Published private(set) var more=false
    @Published var selected=Set<String>()
    @Published var selecting=false
    @Published var query=""
    @Published private(set) var column=RemoteFileSort.name
    @Published private(set) var ascending=true
    @Published private(set) var back=[String]()
    @Published private(set) var forward=[String]()
    @Published private(set) var downloadLocations=[URL]()

    @Published private(set) var folders=[ReadyDirectory]()
    private var awaitingGroups=[UUID:(base:URL,names:Set<String>)]()
    private let send:(String)->Bool
    let vault:FileVault
    private var waiting:(id:UUID,path:String,start:Int)?, nextPath:String?
    private var timeout:Task<Void,Never>?, staged:Task<Void,Never>?
    private var mutationTimeout:Task<Void,Never>?
    private var pendingMutation=false, refreshWhenFree=false
    private var preparedBatches=[PreparedFileBatch]()
    private var shownError=false, issuedFileIO=false
    init(sessionID:UUID=UUID(),scope:String?=nil,base:URL?=nil,send:@escaping(String)->Bool) {
        self.send=send;vault=FileVault(sessionID:sessionID,resumeScope:scope,base:base)
    }
    deinit {
        staged?.cancel();timeout?.cancel()
        // A tool close stops Rust asynchronously. If a worker might still have a
        // file open, leave its private stage for age-based cleanup after the next
        // launch; never race Rust by deleting active paths.
        let cache=vault
        if !issuedFileIO {Task.detached(priority:.utility) {cache.releaseSession()}}
    }
    var filtered:[RemoteFileEntry] {query.isEmpty ? entries : entries.filter{$0.name.localizedCaseInsensitiveContains(query)}}
    var selectedRows:[RemoteFileEntry] {entries.filter{selected.contains($0.id)}}
    func report(_ text:String) {error=text}
    func dismissError() {error=""}
    @discardableResult
    private func command(_ value:[String:Any]) -> Bool {
        guard ready else {error="文件会话尚未就绪。";return false}
        do {
            let data=try JSONSerialization.data(withJSONObject:value)
            guard data.count<=1_048_576 else{throw FileUIError.tooMany}
            guard let command=String(data:data,encoding:.utf8),send(command) else {
                error="请求没有发出，请检查连接后重试。";return false
            }
            return true
        }catch{self.error=error.localizedDescription;return false}
    }
    private let decodeQueue=DispatchQueue(label:"fun.gblg.gdesk.files.metadata",qos:.userInitiated)
    private var eventEpoch:UInt64=0
    func ingest(_ name:String,_ payload:String) {
        guard name.hasPrefix("file") else{return}
        let epoch=eventEpoch
        decodeQueue.async {[weak self] in
            let result=RemoteFileEvent.parse(name,payload)
            DispatchQueue.main.async {[weak self] in
                guard let self,self.eventEpoch==epoch else{return};self.apply(result)
            }
        }
    }
    func endedAfterDraining(_ reason:String){
        decodeQueue.async {[weak self] in DispatchQueue.main.async {[weak self] in self?.disconnected(reason)}}
    }
    func disconnected(_ reason:String) {
        eventEpoch &+= 1;ready=false;waiting=nil;nextPath=nil;loading=false;pendingMutation=false;refreshWhenFree=false
        timeout?.cancel();staged?.cancel();preparing=false
        if !shownError {error=reason};message="已断开"
    }
    func event(_ name:String,_ payload:String) {
        apply(.parse(name,payload))
    }
    private func needsStage(_ job:RemoteFileJob) -> Bool {
        job.direction=="upload" && job.status != "completed" && job.status != "skipped"
    }
    private func uploadsChanged(completed:Bool) {
        if !preparing && uploadCount>0 && uploadsNeedingStage==0 {
            collectStaging(ifCountAtLeast:uploadCount)
        }
        if completed && ready { if waiting != nil {refreshWhenFree=true} else {refresh()} }
    }
    private func apply(_ event:RemoteFileEvent) {
        do {
            switch event {
            case .hello(let hello):
                path = .init(windows:hello.platform.lowercased()=="windows")
                guard hello.version==2, let start=path.canonical(hello.home) else {
                    shownError=true;error="对端没有提供可用的文件协议或用户目录。";disconnected(error);return
                }
                ready=true;shownError=false;message="已连接";home=start;roots=hello.roots.compactMap(path.canonical);locations=hello.shortcuts(windows:path.windows)
                track(start,0) // Rust starts the user's home listing as part of the handshake.
            case .text("fileIncompatible",let payload),.text("fileDisconnected",let payload):
                shownError=true;error=payload.isEmpty ? "文件服务不可用。" : payload;disconnected(error)
            case .page(let page):
                guard ready,let w=waiting,let target=path.canonical(page.dir),w.path==target else{return}
                guard page.offset>=0,page.total>=0,page.entries.count<=2000,
                      page.offset==w.start || (page.entries.isEmpty && page.offset<=w.start),
                      (page.append ?? false)==(w.start>0) else{return}
                endWait()
                if let next=nextPath {nextPath=nil;request(next);return}
                if w.start==0 || dir != target {
                    entries=[];selected=[];offset=0
                    if dir != target {query=""};dir=target
                }
                var names=Set(entries.map(\.id))
                for row in page.entries where names.insert(row.id).inserted { entries.append(row) }
                total=page.total;offset=page.offset+page.entries.count;more=page.has_more && !page.entries.isEmpty
                message="已加载 \(offset) / \(total) 项"
                if refreshWhenFree {refreshWhenFree=false;refresh()}
            case .job(let job):
                guard let index=jobIndex[job.id],jobs[index].direction==job.direction else{return}
                let old=jobs[index]
                jobs[index]=job
                if job.direction=="upload" && old.status != job.status {
                    uploadsNeedingStage += (needsStage(job) ? 1 : 0) - (needsStage(old) ? 1 : 0)
                    uploadsChanged(completed:job.status=="completed")
                }
            case .jobs(let new):
                var finishedUpload=false
                var indices=[UInt64:Int]()
                uploadCount=0
                uploadsNeedingStage=0
                for (index,job) in new.enumerated() {
                    indices[job.id]=index
                    guard job.direction=="upload" else{continue}
                    uploadCount+=1
                    if needsStage(job) {uploadsNeedingStage+=1}
                    if job.status=="completed" && jobIndex[job.id].map({jobs[$0].status}) != "completed" {
                        finishedUpload=true
                    }
                }
                jobIndex=indices
                jobs=new
                uploadsChanged(completed:finishedUpload)
            case .group(let group):
                guard var expected=awaitingGroups[group.request], expected.names.remove(group.name) != nil else{return}
                if expected.names.isEmpty {awaitingGroups.removeValue(forKey:group.request)}
                else {awaitingGroups[group.request]=expected}
                guard !group.failed,RemoteFilePath.safeLeaf(group.name),group.ids.count<=250_000,
                      group.directories.allSatisfy({$0.allSatisfy(RemoteFilePath.safeLeaf)}) else {
                    error="文件夹未能完整展开，可以单独保存已完成的文件。";return
                }
                folders.append(.init(id:UUID(),name:group.name,localRoot:expected.base.appendingPathComponent(group.name,isDirectory:true),
                                     directories:group.directories,ids:group.ids))
            case .done(let done):
                let url=URL(fileURLWithPath:done.local_path), v=vault, allowed=downloadLocations
                Task { [weak self] in
                    let ok=await Task.detached(priority:.utility){
                        allowed.contains(where:{FileVault.confined(url,to:$0)}) && v.exportable(url)
                    }.value
                    if ok {self?.exports[done.job_id]=url} else {self?.report(FileUIError.invalidLocation.localizedDescription)}
                }
            case .text("fileNotice",let payload):
                pendingMutation=false;message=payload
                if waiting != nil {refreshWhenFree=true} else {refresh()}
            case .text("fileError",let payload):
                error=payload;pendingMutation=false
                // FileV2 errors have no request ID. Serialize directory navigation;
                // an unrelated transfer error must never cause a stale page to open.
                if waiting != nil {
                    endWait()
                    if let n=nextPath {nextPath=nil;request(n)}
                }
            case .invalid(let name,let text):self.error="文件服务返回的数据格式有误："+text;if name=="filePage"{endWait()}
            default:break
            }
        }
    }

    private func endWait(){timeout?.cancel();waiting=nil;loading=false}
    private func track(_ p:String,_ start:Int){
        let id=UUID();waiting=(id,p,start);loading=true;timeout?.cancel()
        timeout=Task{[weak self] in
            do{try await Task.sleep(nanoseconds:15_000_000_000)}catch{return}
            guard let self,self.waiting?.id==id else{return}
            self.endWait();self.error="目录读取超时，可以刷新重试。"
            if let n=self.nextPath{self.nextPath=nil;self.request(n)}
        }
    }
    private func request(_ p:String,_ start:Int=0){
        guard ready,let p=path.canonical(p) else{return}
        if waiting != nil {if start==0{nextPath=p};return}
        track(p,start)
        if !command(["op":"list","dir":p,"column":column.rawValue,"ascending":ascending,"offset":start,
                     "limit":200,"append":start>0]){endWait()}
    }
    func go(_ p:String){
        guard let p=path.canonical(p) else {error="请输入远端的完整目录路径。";return}
        if p != dir, !dir.isEmpty, back.last != dir {back.append(dir);if back.count>100{back.removeFirst()};forward=[]}
        request(p)
    }
    func goBack(){guard !loading,let p=back.popLast() else{return};if !dir.isEmpty{forward.append(dir)};request(p)}
    func goForward(){guard !loading,let p=forward.popLast() else{return};if !dir.isEmpty{back.append(dir)};request(p)}
    func refresh(){let target=dir.isEmpty ? home:dir;if !target.isEmpty{request(target)}}
    func loadMore(){if more && !loading {request(dir,offset)}}
    func sort(_ key:RemoteFileSort){
        if column==key{ascending.toggle()}else{column=key;ascending=key.defaultAscending}
        refresh()
    }
    func open(_ row:RemoteFileEntry){if row.is_dir,let p=path.joined(dir,row.name){go(p)}}
    func toggle(_ id:String){if selected.contains(id){selected.remove(id)}else{selected.insert(id)}}
    func fullPath(_ row:RemoteFileEntry)->String?{path.joined(dir,row.name)}
    func selectAll(){selected=Set(filtered.filter(\.accessible).map(\.id))}
    func setSelecting(_ flag:Bool){selecting=flag;if !flag{selected=[]}}
    func mkdir(_ name:String){
        guard let dst=path.joined(dir,name) else {error=FileUIError.invalidName.localizedDescription;return}
        mutate(["op":"mkdir","path":dst])
    }
    func rename(_ row:RemoteFileEntry,to name:String){
        guard let src=fullPath(row),let dst=path.joined(dir,name) else {error=FileUIError.invalidName.localizedDescription;return}
        if src != dst {mutate(["op":"rename","src":src,"dst":dst])}
    }
    func delete(_ rows:[RemoteFileEntry]){
        guard !rows.isEmpty else{return}
        let items=rows.compactMap(fullPath);guard items.count==rows.count else{error=FileUIError.invalidName.localizedDescription;return}
        mutate(["op":"delete","paths":items])
    }
    private func mutate(_ cmd:[String:Any]){
        guard !pendingMutation else{error=FileUIError.busy.localizedDescription;return}
        pendingMutation=true
        if !command(cmd){pendingMutation=false;return}
        mutationTimeout?.cancel()
        mutationTimeout=Task{[weak self] in
            do{try await Task.sleep(nanoseconds:15_000_000_000)}catch{return}
            guard let self,self.pendingMutation else{return}
            self.pendingMutation=false;self.error="未收到操作结果，请刷新目录确认后再重试。"
        }
    }

    private var postedUploadCount=0
    private func collectStaging(ifCountAtLeast count:Int) {
        guard count>=postedUploadCount,!preparedBatches.isEmpty else{return}
        let arr=preparedBatches,cache=vault;preparedBatches=[]
        Task.detached(priority:.utility){for b in arr{cache.releaseBatch(b.folder)}}
    }
    func upload(_ sources:[URL]){
        guard ready,!dir.isEmpty,!sources.isEmpty else{return}
        guard !preparing else{error=FileUIError.busy.localizedDescription;return}
        issuedFileIO=true;preparing=true;let target=dir,p=path,v=vault
        let worker=Task.detached(priority:.userInitiated){try v.prepare();return try v.stage(sources,directory:target,remote:p)}
        staged=Task{[weak self] in
            do {
                let batch=try await withTaskCancellationHandler(operation:{try await worker.value},onCancel:{worker.cancel()})
                guard let self,self.ready,!Task.isCancelled else{Task.detached{v.releaseBatch(batch.folder)};return}
                self.preparing=false
                let items=batch.items.map{["local":$0.local.path,"remote":$0.remote,"name":$0.name]}
                if items.isEmpty && batch.mkdirs.isEmpty {Task.detached{v.releaseBatch(batch.folder)};return}
                let ok=self.command(["op":"upload","items":items,"mkdirs":batch.mkdirs,"conflict":"Ask"])
                if ok && !items.isEmpty {self.preparedBatches.append(batch);self.postedUploadCount+=items.count}
                else {Task.detached{v.releaseBatch(batch.folder)}}
                if ok && items.isEmpty {self.message="已提交创建目录，可刷新查看。"}
            }catch{self?.preparing=false;if !(error is CancellationError){self?.report(error.localizedDescription)}}
        }
    }
    func stopPreparing(){staged?.cancel()}
    func download(_ rows:[RemoteFileEntry]) {
        guard ready,!rows.isEmpty,!dir.isEmpty else{return}
        issuedFileIO=true;let d=dir,v=vault
        var items=[[String:Any]]()
        for row in rows {
            guard row.is_symlink != true,let p=fullPath(row) else{error=FileUIError.invalidItem.localizedDescription;return}
            items.append(["remote":p,"name":row.name,"is_dir":row.is_dir,"size":row.size ?? 0])
        }
        Task{[weak self] in
            do{
                let url=try await Task.detached(priority:.utility){try v.prepare();return try v.destination(d)}.value
                guard let self,self.ready else{return}
                if !self.downloadLocations.contains(url){self.downloadLocations.append(url)}
                let req=UUID(), directoryNames=Set(rows.filter(\.is_dir).map(\.name))
                if !directoryNames.isEmpty{self.awaitingGroups[req]=(url,directoryNames)}
                if !self.command(["op":"download","request":req.uuidString,"local_dir":url.path,"items":items,"conflict":"Ask","is_batch":rows.count>1 || rows.contains(where:\.is_dir)]){
                    self.awaitingGroups.removeValue(forKey:req)
                }
            }catch{self?.report(error.localizedDescription)}
        }
    }
    func cancel(_ job:RemoteFileJob){_ = command(["op":"cancel","job_id":job.id])}
    func retry(_ job:RemoteFileJob){_ = command(["op":"retry","job_id":job.id])}
    func resolve(_ job:RemoteFileJob,_ decision:String,as name:String?=nil,all:Bool=false){
        guard job.status=="conflict",["Skip","Overwrite","SaveAs","Cancel"].contains(decision) else{return}
        var cmd:[String:Any]=["op":"conflict","job_id":job.id,"decision":decision,"apply_all":all]
        if let name,!name.isEmpty {guard RemoteFilePath.safeLeaf(name) else{error=FileUIError.invalidName.localizedDescription;return};cmd["save_as"]=name}
        _=command(cmd)
    }
    func folderCanExport(_ f:ReadyDirectory) -> Bool {
        f.ids.allSatisfy{exports[$0] != nil}
    }
    func snapshot(_ f:ReadyDirectory) async throws -> URL {
        guard folderCanExport(f) else{throw FileUIError.busy}
        let files=f.ids.compactMap{exports[$0]},v=vault
        return try await Task.detached(priority:.utility){
            try v.snapshot(name:f.name,root:f.localRoot,directories:f.directories,files:files)
        }.value
    }
    func clearFinished(){
        guard !preparing else{return}
        // Drop sources only when none of their uploads can still be read by Rust.
        if !jobs.contains(where:{$0.direction=="upload" && $0.active}) &&
            jobs.filter({$0.direction=="upload"}).count>=postedUploadCount {
            collectStaging(ifCountAtLeast:postedUploadCount)
        }
        if command(["op":"clear_finished"]){
            postedUploadCount=max(0,postedUploadCount-jobs.filter({$0.direction=="upload" && !$0.active}).count)
            folders.removeAll{f in f.ids.isEmpty || !f.ids.contains(where:{id in jobs.contains{j in j.id==id && j.active}})}
            exports=exports.filter{ key,_ in jobs.contains{$0.id==key && $0.active} }
        }
    }
}
