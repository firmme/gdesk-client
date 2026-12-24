import CryptoKit
import Foundation

struct UploadSource: Equatable { let local: URL, remote: String, name: String }
struct PreparedFileBatch {
    let folder: URL, items: [UploadSource], mkdirs: [String]
}

/// Only user-picked documents are staged. Rust sees private sandbox paths, not
/// security-scoped provider URLs. All operations on this object run off the main actor.
private final class VaultFirstUse:@unchecked Sendable {
    private let lock=NSLock();private var first=true
    func claim()->Bool{lock.lock();defer{lock.unlock()};let result=first;first=false;return result}
}
struct FileVault {
    private let firstUse=VaultFirstUse()
    let uploadRoot: URL, downloadRoot: URL
    let resumable: Bool
    private let cacheRoot: URL
    static func hash(_ s: String) -> String { SHA256.hash(data: Data(s.utf8)).map { String(format:"%02x",$0) }.joined() }
    init(sessionID: UUID, resumeScope: String?, base: URL? = nil) {
        let parent = base ?? FileManager.default.urls(for:.cachesDirectory,in:.userDomainMask)[0]
        cacheRoot = parent.appendingPathComponent("GDesk-RemoteFiles-v2", isDirectory:true)
        uploadRoot = cacheRoot.appendingPathComponent("upload-"+sessionID.uuidString,isDirectory:true)
        resumable = !(resumeScope ?? "").isEmpty
        let key = resumeScope.flatMap { $0.isEmpty ? nil : FileVault.hash($0) } ?? sessionID.uuidString
        downloadRoot = cacheRoot.appendingPathComponent("receive-"+key,isDirectory:true)
    }
    private func makeDir(_ url: URL) throws {
        let fm = FileManager.default
        #if os(iOS)
        try fm.createDirectory(at:url,withIntermediateDirectories:true,attributes:[.protectionKey:FileProtectionType.complete])
        #else
        try fm.createDirectory(at:url,withIntermediateDirectories:true)
        #endif
    }
    func prepare() throws {
        try makeDir(uploadRoot); try makeDir(downloadRoot)
        let fm = FileManager.default
        // The shell permits one file session; active roots are excluded. Only our
        // private cache is trimmed, never user exports / security-scoped files.
        let cutoff = Date().addingTimeInterval(-24*60*60)
        if firstUse.claim() {
            let buckets=(try? fm.contentsOfDirectory(at:downloadRoot,includingPropertiesForKeys:[.contentModificationDateKey,.isDirectoryKey,.isSymbolicLinkKey])) ?? []
            for dir in buckets {
                guard dir.lastPathComponent.range(of:"^[0-9a-f]{64}$",options:.regularExpression) != nil,
                      let v=try? dir.resourceValues(forKeys:[.contentModificationDateKey,.isDirectoryKey,.isSymbolicLinkKey]),
                      v.isDirectory==true,v.isSymbolicLink != true,(v.contentModificationDate ?? .distantFuture)<cutoff else{continue}
                try? fm.removeItem(at:dir)
            }
        }
        let old = (try? fm.contentsOfDirectory(at:cacheRoot,includingPropertiesForKeys:[.contentModificationDateKey,.isDirectoryKey,.isSymbolicLinkKey])) ?? []
        for dir in old where dir != uploadRoot && dir != downloadRoot {
            let name=dir.lastPathComponent
            guard name.range(of:#"^(upload-[0-9A-Fa-f-]{36}|receive-([0-9a-f]{64}|[0-9A-Fa-f-]{36}))$"#,options:.regularExpression) != nil,
                  let v = try? dir.resourceValues(forKeys:[.contentModificationDateKey,.isDirectoryKey,.isSymbolicLinkKey]),
                  v.isDirectory == true, v.isSymbolicLink != true, (v.contentModificationDate ?? .distantFuture)<cutoff else { continue }
            try? fm.removeItem(at:dir)
        }
        try? fm.setAttributes([.modificationDate:Date()],ofItemAtPath:downloadRoot.path)
    }
    func destination(_ dir: String) throws -> URL {
        let target = downloadRoot.appendingPathComponent(Self.hash(dir), isDirectory:true)
        try makeDir(target)
        try? FileManager.default.setAttributes([.modificationDate:Date()],ofItemAtPath:target.path)
        guard Self.confined(target, to:downloadRoot) else { throw FileUIError.invalidLocation }
        return target
    }
    /// Resolves the container's /var → /private/var alias, then rejects *each*
    /// symlink beneath the root, even one pointing back into it.
    static func confined(_ url: URL, to root: URL) -> Bool {
        let rootComponents = root.standardizedFileURL.pathComponents
        let input = url.standardizedFileURL
        let parts = input.pathComponents
        let realRoot = root.resolvingSymlinksInPath().standardizedFileURL
        let realParts = realRoot.pathComponents
        let relative: ArraySlice<String>
        if parts.starts(with:rootComponents) { relative=parts.dropFirst(rootComponents.count) }
        else if parts.starts(with:realParts) { relative=parts.dropFirst(realParts.count) }
        else { return false }
        guard !relative.isEmpty else {return false}
        var check=realRoot
        for component in relative {
            guard component != "..", component != "." else { return false }
            check.appendPathComponent(component)
            if (try? check.resourceValues(forKeys:[.isSymbolicLinkKey]).isSymbolicLink) == true { return false }
        }
        return check.resolvingSymlinksInPath().standardizedFileURL.pathComponents.starts(with:realParts)
    }
    func exportable(_ url: URL) -> Bool {
        guard Self.confined(url,to:downloadRoot),
              RemoteFilePath.safeLeaf(url.lastPathComponent),
              let type = try? url.resourceValues(forKeys:[.isRegularFileKey,.isDirectoryKey,.isSymbolicLinkKey]),
              type.isSymbolicLink != true else { return false }
        return type.isRegularFile == true || type.isDirectory == true
    }
    /// Materialize only this transfer's completed manifest, never an old sibling
    /// left by a previous download. Hard links avoid a second large file copy.
    func snapshot(name:String,root:URL,directories:[[String]],files:[URL]) throws -> URL {
        guard RemoteFilePath.safeLeaf(name), Self.confined(root,to:downloadRoot) else {throw FileUIError.invalidLocation}
        let area=uploadRoot.appendingPathComponent("export-"+UUID().uuidString,isDirectory:true)
        let out=area.appendingPathComponent(name,isDirectory:true), fm=FileManager.default
        try makeDir(out)
        do {
            for rel in directories {
                guard rel.allSatisfy(RemoteFilePath.safeLeaf) else{throw FileUIError.invalidName}
                let url=rel.reduce(out){$0.appendingPathComponent($1,isDirectory:true)}
                try makeDir(url)
            }
            let rp=root.resolvingSymlinksInPath().standardizedFileURL.pathComponents
            for file in files {
                guard exportable(file),Self.confined(file,to:root),
                      (try file.resourceValues(forKeys:[.isRegularFileKey])).isRegularFile==true else{throw FileUIError.invalidLocation}
                let rel=file.resolvingSymlinksInPath().standardizedFileURL.pathComponents.dropFirst(rp.count)
                guard !rel.isEmpty,rel.allSatisfy(RemoteFilePath.safeLeaf) else{throw FileUIError.invalidName}
                let dst=rel.reduce(out){$0.appendingPathComponent($1)}
                try makeDir(dst.deletingLastPathComponent())
                do{try fm.linkItem(at:file,to:dst)}catch{try fm.copyItem(at:file,to:dst)}
            }
            return out
        }catch{releaseBatch(area);throw error}
    }
    func releaseSession() {
        try? FileManager.default.removeItem(at:uploadRoot)
        if !resumable { try? FileManager.default.removeItem(at:downloadRoot) }
    }
    func releaseBatch(_ url: URL) { if Self.confined(url, to:uploadRoot) {try? FileManager.default.removeItem(at:url)} }

    func stage(_ sources:[URL], directory:String, remote:RemoteFilePath) throws -> PreparedFileBatch {
        try makeDir(uploadRoot)
        let folder=uploadRoot.appendingPathComponent(UUID().uuidString,isDirectory:true)
        try makeDir(folder)
        var items=[UploadSource](), directories=[String](), count=0
        do {
            for (index,source) in sources.enumerated() {
                try Task.checkCancellation()
                let name=source.lastPathComponent
                guard let root=remote.joined(directory,name), source.isFileURL else {throw FileUIError.invalidName}
                let scope=source.startAccessingSecurityScopedResource()
                defer {if scope {source.stopAccessingSecurityScopedResource()}}
                // NSFileCoordinator materializes provider/iCloud items and synchronizes
                // reads with changes by their owner; never pass provider URLs to Rust.
                var coordinationError:NSError?, copied:Result<Void,Error>?
                NSFileCoordinator().coordinate(readingItemAt:source,options:[.withoutChanges],error:&coordinationError) { readable in
                    copied=Result {
                        func copy(_ src:URL,_ remotePath:String,_ depth:Int) throws {
                            try Task.checkCancellation()
                            count += 1
                            guard count <= 10_000,depth <= 64 else {throw FileUIError.tooMany}
                            let v=try src.resourceValues(forKeys:[.isDirectoryKey,.isRegularFileKey,.isSymbolicLinkKey])
                            guard v.isSymbolicLink != true else {throw FileUIError.invalidItem}
                            if v.isDirectory == true {
                                directories.append(remotePath)
                                for child in try FileManager.default.contentsOfDirectory(at:src,includingPropertiesForKeys:[.isDirectoryKey,.isRegularFileKey,.isSymbolicLinkKey]) {
                                    guard let p=remote.joined(remotePath,child.lastPathComponent) else {throw FileUIError.invalidName}
                                    try copy(child,p,depth+1)
                                }
                            } else if v.isRegularFile == true {
                                let out=folder.appendingPathComponent("\(index)-\(items.count)")
                                guard FileManager.default.createFile(atPath:out.path,contents:nil) else {throw CocoaError(.fileWriteUnknown)}
                                let reader=try FileHandle(forReadingFrom:src); defer{try? reader.close()}
                                let writer=try FileHandle(forWritingTo:out); defer{try? writer.close()}
                                while true {
                                    try Task.checkCancellation()
                                    guard let data=try reader.read(upToCount:1024*1024), !data.isEmpty else {break}
                                    try writer.write(contentsOf:data)
                                }
                                // Rust's verified resume compares source length, timestamp and hash.
                                if let stamp=(try? src.resourceValues(forKeys:[.contentModificationDateKey]))?.contentModificationDate {
                                    try? FileManager.default.setAttributes([.modificationDate:stamp],ofItemAtPath:out.path)
                                }
                                let friendly=depth==0 ? name : src.lastPathComponent
                                items.append(.init(local:out,remote:remotePath,name:friendly))
                            } else { throw FileUIError.invalidItem }
                        }
                        try copy(readable,root,0)
                    }
                }
                if let e=coordinationError {throw e}; guard let result=copied else {throw FileUIError.invalidItem}
                try result.get()
            }
            return .init(folder:folder,items:items,mkdirs:directories)
        } catch {releaseBatch(folder);throw error}
    }
}
