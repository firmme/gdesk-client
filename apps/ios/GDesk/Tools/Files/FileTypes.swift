import Foundation

/// The platform is the host's platform, never that of the iOS viewer.
struct RemoteFilePath: Equatable {
    let windows: Bool
    var separator: String { windows ? "\\" : "/" }

    static func safeLeaf(_ s: String) -> Bool {
        !s.isEmpty && s != "." && s != ".." && s.utf8.count <= 255 &&
        !s.contains("/") && !s.contains("\\") && !s.contains(":") &&
        !s.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) &&
        !s.hasSuffix(".gdesk-part") && !s.hasSuffix(".gdesk-part.meta")
    }

    /// Splits drive roots and UNC share roots as indivisible breadcrumbs.
    func crumbs(_ path: String) -> [RemoteCrumb] {
        guard !path.isEmpty, !path.contains("\0") else { return [] }
        let p = windows ? path.replacingOccurrences(of: "/", with: "\\") : path
        var parts = p.split(separator: Character(separator), omittingEmptySubsequences: true).map(String.init)
        let root: String
        if !windows && p.hasPrefix("/") { root = "/" }
        else if windows && p.hasPrefix("\\\\") && parts.count >= 2 {
            guard ![".", "..", "?"].contains(parts[0]), ![".", ".."].contains(parts[1]) else { return [] }
            root = "\\\\" + parts.removeFirst() + "\\" + parts.removeFirst() + "\\"
        } else if windows, let first = parts.first,
                  first.range(of: "^[A-Za-z]:$", options: .regularExpression) != nil,
                  p.count == 2 || p.dropFirst(2).first == "\\" {
            root = parts.removeFirst() + "\\"
        } else { return [] }
        guard !parts.contains("."), !parts.contains("..") else { return [] }
        var all = [RemoteCrumb(title: root, path: root)]
        var built = root
        for component in parts {
            built += (built.hasSuffix(separator) ? "" : separator) + component
            all.append(.init(title: component, path: built))
        }
        return all
    }
    func canonical(_ path: String) -> String? { crumbs(path).last?.path }
    func joined(_ dir: String, _ leaf: String) -> String? {
        guard Self.safeLeaf(leaf), let d = canonical(dir) else { return nil }
        return d + (d.hasSuffix(separator) ? "" : separator) + leaf
    }
}
struct RemoteCrumb: Hashable, Identifiable {
    let title: String, path: String
    var id: String { path }
}

enum RemoteFileSort: String, CaseIterable, Identifiable {
    case name = "Name", size = "Size", kind = "Kind", modified = "Modified",
         ext = "Extension", created = "Created"
    var id: Self { self }
    var label: String {
        switch self { case .name: "名称"; case .size: "大小"; case .kind: "类型"
        case .modified: "修改时间"; case .ext: "扩展名"; case .created: "创建时间" }
    }
    var defaultAscending: Bool { self != .size && self != .modified && self != .created }
}

struct RemoteFileEntry: Decodable, Identifiable, Hashable {
    let name: String
    let is_dir: Bool
    let is_symlink: Bool?
    let size: UInt64?
    let modified: Int64?
    let created: Int64?
    var id: String { name }
    var accessible: Bool { RemoteFilePath.safeLeaf(name) }
    var icon: String { is_symlink == true ? "link" : (is_dir ? "folder" : "doc") }
}

struct RemoteFilePage: Decodable {
    let dir: String, total: Int, offset: Int, has_more: Bool, entries: [RemoteFileEntry]
    let append: Bool?
}
struct RemoteFileLocation: Decodable, Equatable, Identifiable {
    let label: String, path: String
    let volume: Bool?
    var id: String { path }
    var icon: String { volume == true ? "externaldrive" : "folder" }
}
struct RemoteFileHello: Decodable {
    let version: Int, platform: String, home: String, roots: [String]
    let locations: [RemoteFileLocation]?
    /// Use host-resolved paths; never guess a redirected user folder.
    func shortcuts(windows: Bool) -> [RemoteFileLocation] {
        let canonical = RemoteFilePath(windows: windows).canonical
        var seen = Set<String>()
        let legacy = [RemoteFileLocation(label: "主目录", path: home, volume: false)]
            + roots.map { RemoteFileLocation(label: $0, path: $0, volume: true) }
        return ((locations ?? []) + legacy).compactMap { item in
            guard !item.label.isEmpty, let p = canonical(item.path), seen.insert(p).inserted else { return nil }
            return RemoteFileLocation(label: item.label, path: p, volume: item.volume)
        }
    }
}
struct FileConflict: Decodable, Equatable { let existing_size: UInt64?, existing_modified: Int64?, suggested_name: String? }
struct RemoteFileJob: Decodable, Identifiable, Equatable {
    let id: UInt64, direction: String, display_name: String, total_bytes: UInt64, done_bytes: UInt64
    let speed_bps: Double, status: String, error: String?, note: String?, conflict: FileConflict?
    var active: Bool { ["queued", "running", "conflict"].contains(status) }
    var statusLabel: String {
        ["queued":"排队中", "running":"传输中", "conflict":"存在同名文件", "completed":"已完成",
         "skipped":"已跳过", "cancelled":"已取消", "failed":"失败"][status] ?? status
    }
}
struct RemoteFileDone: Decodable { let job_id: UInt64, local_path: String }

enum FileUIError: Error, LocalizedError {
    case invalidName, invalidLocation, invalidItem, tooMany, busy
    var errorDescription: String? {
        switch self {
        case .invalidName: "文件名包含无效字符或使用了传输保留名称。"
        case .invalidLocation: "已拒绝位于导出暂存区之外的文件。"
        case .invalidItem: "只能传输普通文件和文件夹，不能跟随替身、符号链接或设备文件。"
        case .tooMany: "所选目录过大，请分批选择文件。"
        case .busy: "已有请求正在处理，请稍后重试。"
        }
    }
}


struct DirectoryQueueReply: Decodable {
    let request: UUID, name:String, ids:[UInt64], directories:[[String]], failed:Bool
}
struct ReadyDirectory: Identifiable {
    let id:UUID, name:String, localRoot:URL, directories:[[String]], ids:[UInt64]
}

/// Strip transfer metadata from the UI thread (a large folder queue can exceed 1 MB).
enum RemoteFileEvent {
    case job(RemoteFileJob)
    case hello(RemoteFileHello), page(RemoteFilePage), jobs([RemoteFileJob]), group(DirectoryQueueReply), done(RemoteFileDone)
    case text(String,String), invalid(String,String)
    static func parse(_ name:String,_ payload:String)->Self {
        let decoder=JSONDecoder()
        func decode<T:Decodable>(_ t:T.Type)throws->T {try decoder.decode(t,from:Data(payload.utf8))}
        do {
            switch name {
            case "fileReady":return .hello(try decode(RemoteFileHello.self))
            case "filePage":return .page(try decode(RemoteFilePage.self))
            case "fileJob":return .job(try decode(RemoteFileJob.self))
            case "fileTransfers":return .jobs(try decode([RemoteFileJob].self))
            case "fileDownloadQueued":return .group(try decode(DirectoryQueueReply.self))
            case "fileDownloadReady":return .done(try decode(RemoteFileDone.self))
            default:return .text(name,payload)
            }
        }catch{return .invalid(name,error.localizedDescription)}
    }
}
